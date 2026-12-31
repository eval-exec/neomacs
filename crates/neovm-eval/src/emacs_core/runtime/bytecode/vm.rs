//! Bytecode virtual machine — stack-based interpreter.

use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::function_slots::ArgTemplateExt as _;
use crate::emacs_core::bytecode::function_slots::DynamicArglistExt as _;
use crate::emacs_core::bytecode::function_slots::FunctionParamsExt as _;
use crate::emacs_core::bytecode::function_slots::StackParamShapeExt as _;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use crate::emacs_core::eval::subr_abi::SubrValueExt;
use std::sync::OnceLock;

use crate::emacs_core::jit::NumericFeedbackExt;
use crate::emacs_core::jit::RuntimeStateTieringExt;
use crate::emacs_core::jit::feedback::RuntimeFeedbackExt;
use smallvec::SmallVec;

#[path = "frame_bindings.rs"]
mod frame_bindings;
use frame_bindings::BindStack;

use super::arith_kind::ArithGenericKind;
use super::chunk::ByteCodeFunction;
use super::opcode::Op;
use crate::emacs_core::builtins;
use crate::emacs_core::builtins::IntegerOp;
use crate::emacs_core::eval::{
    BytecodeBacktraceFrame, BytecodeStackCallDispatch, CallableRoot, ConditionFrame, LispArgVec,
    ResumeTarget, RootedCallable, lookup_global_subr_entry, subr_call_entry_from_value,
};
use neovm_value::error::*;
use neovm_value::intern::{SymId, intern, lookup_interned, resolve_sym};
use neovm_value::tagged::bytecode::opcode::ObsoleteOp;
// storage_char_len and storage_substring no longer needed here — using emacs_char + LispString
use crate::emacs_core::eval::subr_abi::{SubrFn, SubrObj};
use neovm_value::display_vocab::FrameId;
use neovm_value::tagged::header::SubrDispatchKind;
use neovm_value::tagged::value::{FIXNUM_CHECK_MASK, FIXNUM_CHECK_VALUE, FIXNUM_SHIFT};
use neovm_value::value::*;

/// Dynamic, execution-weighted opcode histogram for the Tier-0 interpreter
/// dispatch loop. Compiled in ONLY under the `vm-profile` feature, so the
/// production loop's bump site vanishes entirely — zero cost when off (no env
/// check, no branch). This is the EXECUTION-weighted op-mix the deferred JIT
/// work (tier-0 ICs / quickening) needs to size itself; distinct from the
/// STATIC per-compiled-function op-mix behind `NEOVM_JIT_PROFILE`
/// (jit/compile.rs), which counts a function's ops once at compile time.
#[cfg(feature = "vm-profile")]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) mod vm_profile {
    use super::Op;
    use neovm_value::intern::SymId;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::fmt::Write as _;

    /// Entry-kind tags for the bytecode call-op that dispatched a builtin.
    /// Round-2 intrinsics enter the JIT through DIFFERENT lowerings, so the
    /// adjudication needs to know, per builtin, which op population it comes
    /// from: `Op::Call` (generic funcall — the `find_spec_sites` speculation
    /// path from round 1) vs `Op::CallBuiltinSym` (buffer/point ops, the
    /// `neovm_jit_named_builtin` lowering that would need a NEW spec-site
    /// extension) vs `Op::CallBuiltin` (constant-pool primitive name).
    pub(crate) const ENTRY_CALL: u8 = 1;
    pub(crate) const ENTRY_CALLBUILTINSYM: u8 = 2;
    pub(crate) const ENTRY_CALLBUILTIN: u8 = 3;

    /// `Op::Call` callee resolution-kind classes (Task-4 counters): what the
    /// current dispatch path does with the callee value, classified BEFORE the
    /// call so the closure-vs-builtin split of the `Op::Call` population is
    /// measured directly instead of derived by subtraction.
    pub(crate) const CK_BUILTIN_SYM: u8 = 0; // symbol -> subr cell / global subr entry
    pub(crate) const CK_CLOSURE_SYM: u8 = 1; // symbol -> bytecode cell (re-resolved per call)
    pub(crate) const CK_OTHER_SYM: u8 = 2; // symbol -> lambda/advice/alias/autoload/void/overrides
    pub(crate) const CK_CLOSURE_VAL: u8 = 3; // bytecode object callee (no resolution to cache)
    pub(crate) const CK_SUBR_VAL: u8 = 4; // subr object callee
    pub(crate) const CK_OTHER_VAL: u8 = 5; // any other callee value
    pub(crate) const CK_COUNT: usize = 6;
    const CK_NAMES: [&str; CK_COUNT] = [
        "builtin-sym (symbol -> subr cell/global entry)",
        "closure-sym (symbol -> bytecode cell; re-resolved per call)",
        "other-sym   (lambda/advice/alias/autoload/void/overrides)",
        "closure-val (bytecode object callee; no resolution)",
        "subr-val    (subr object callee)",
        "other-val   (any other callee value)",
    ];

    /// Per-site callee keys: symbols carry their SymId (tag 1 in the low
    /// bits); non-symbol callees collapse into one bucket per value class —
    /// a symbol-keyed call IC cannot cache them, so per-value identity churn
    /// (fresh closures per iteration) must not masquerade as polymorphism.
    pub(crate) const SITE_KEY_CLOSURE_VAL: u64 = 2;
    pub(crate) const SITE_KEY_SUBR_VAL: u64 = 3;
    pub(crate) const SITE_KEY_OTHER_VAL: u64 = 4;
    pub(crate) fn site_key_for_symbol(id: SymId) -> u64 {
        ((id.to_raw() as u64) << 3) | 1
    }
    fn site_key_name(key: u64) -> String {
        if key & 7 == 1 {
            // SAFETY: round-trip of an interned id stored in a packed site/var-read stats key (peer seal N8).
            neovm_value::intern::resolve_sym(unsafe { SymId::from_raw((key >> 3) as u32) })
                .to_string()
        } else {
            match key {
                SITE_KEY_CLOSURE_VAL => "#<closure-val>".to_string(),
                SITE_KEY_SUBR_VAL => "#<subr-val>".to_string(),
                _ => "#<other-val>".to_string(),
            }
        }
    }

    /// `Op::VarRef` resolution classes (Task-4 BLV sizing): which branch of
    /// `fast_path_var_ref`/`lookup_var_id` the read takes. `PLAIN_NIL` is
    /// interesting on its own: a nil-valued Plainval read still pays a
    /// buffer-local probe (the buffer-undo-list compat shim), win or lose.
    pub(crate) const VR_PLAIN: u8 = 0; // Plainval, non-nil, direct return
    pub(crate) const VR_PLAIN_NIL: u8 = 1; // Plainval nil; buffer-local probe MISSED
    pub(crate) const VR_PLAIN_NIL_BLV: u8 = 2; // Plainval nil; buffer-local probe HIT
    pub(crate) const VR_LOCALIZED: u8 = 3; // SYMBOL_LOCALIZED (true BLV machinery)
    pub(crate) const VR_FORWARDED: u8 = 4; // SYMBOL_FORWARDED (per-buffer/C slot)
    pub(crate) const VR_SLOW_OTHER: u8 = 5; // unbound/alias-to-plain/error paths
    pub(crate) const VR_COUNT: usize = 6;
    const VR_NAMES: [&str; VR_COUNT] = [
        "plain         (Plainval non-nil, direct)",
        "plain-nil     (Plainval nil; BLV probe MISS — probe still paid)",
        "plain-nil-blv (Plainval nil; BLV probe HIT — buffer-local value)",
        "localized     (SYMBOL_LOCALIZED — true BLV machinery)",
        "forwarded     (SYMBOL_FORWARDED — per-buffer/C slot)",
        "slow-other    (unbound / alias-to-plain / error paths)",
    ];

    /// (function identity, call-site pc) — one bytecode `Op::Call` site.
    type SiteId = (usize, u32);
    /// Per-site callee histogram rows: (callee key, execution count).
    type SiteRows = Vec<(u64, u64)>;

    thread_local! {
        static OP_COUNTS: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
        /// Adjacent executed-opcode PAIRS, and the previous op's name.
        ///
        /// Single-op frequencies say which arms are hot; they do not say which
        /// FUSIONS are worth writing. A superinstruction (the existing
        /// `Dup`/`StackRef`/`Lss`/`GotoIfNil` arm is one) removes a dispatch
        /// only for the pair it matches, so the pair distribution is what
        /// justifies adding another.
        static OP_PAIR_COUNTS: RefCell<HashMap<(String, String), u64>> =
            RefCell::new(HashMap::new());
        static PREV_OP: RefCell<Option<String>> = const { RefCell::new(None) };
        static SUBR_COUNTS: RefCell<HashMap<SymId, u64>> = RefCell::new(HashMap::new());
        /// (callee SymId, ENTRY_* tag) -> count of bytecode call-ops that
        /// dispatched that callee through that op. Populated at the run_loop
        /// call arms (not `subr_entry_from_value`), so each count attributes to
        /// the STATIC callee symbol of the exact op that issued the call — the
        /// Op::Call-vs-CallBuiltinSym entry split the round-2 report needs.
        static ENTRY_COUNTS: RefCell<HashMap<(u32, u8), u64>> = RefCell::new(HashMap::new());
        /// Execution counts per CK_* resolution kind at the Op::Call arm.
        static CALL_KIND_COUNTS: RefCell<[u64; CK_COUNT]> = const { RefCell::new([0; CK_COUNT]) };
        /// (function identity, call-site pc) -> per-site callee histogram.
        /// Identity is the `&ByteCodeFunction` address: stable while alive
        /// (non-moving GC); free-then-reuse ABA is acceptable measurement
        /// noise. Execution-WEIGHTED, unlike the JIT `FeedbackVec` (a 3-state
        /// lattice, per-instance, not enumerable without a heap walk) — this
        /// is the per-site polymorphism table the T1 report flagged missing.
        static CALL_SITES: RefCell<HashMap<SiteId, SiteRows>> = RefCell::new(HashMap::new());
        /// (symbol, VR_* class) -> Op::VarRef read count.
        static VARREF_COUNTS: RefCell<HashMap<(u32, u8), u64>> = RefCell::new(HashMap::new());
        /// Reads whose resolution crossed a variable alias (any class).
        static VARREF_ALIAS: RefCell<u64> = const { RefCell::new(0) };
    }

    /// Bump the per-builtin call histogram. Hooked at `subr_entry_from_value`
    /// (eval.rs), the single resolver every subr dispatch path funnels through
    /// (tree-walk eval, Op::Call funcall, and CallBuiltinSym via
    /// funcall_general), so this ranks WHICH builtins a workload actually
    /// calls — the input the JIT builtin-intrinsics work needs (the op
    /// histogram above strips the callee).
    pub(crate) fn bump_subr(id: SymId) {
        SUBR_COUNTS.with(|c| {
            *c.borrow_mut().entry(id).or_insert(0) += 1;
        });
    }

    /// Record a bytecode call-op targeting `sym`, split by the dispatching op
    /// (`ENTRY_*`). Hooked in `run_loop`'s `Op::Call`/`Op::CallBuiltin`/
    /// `Op::CallBuiltinSym` arms so the round-2 report can show, per builtin,
    /// the Op::Call-vs-CallBuiltinSym entry split (the two lowerings).
    ///
    /// This is a superset denominator of `bump_subr`: an `Op::Call` whose
    /// callee is a bytecode object (not a subr) also lands here, but such rows
    /// are filtered out of the ranking, which is keyed by the SUBR-MIX totals.
    /// Conversely, calls that never traverse `run_loop` (tree-walked eval,
    /// direct `funcall`/`apply`) are counted only in the SUBR-MIX total and
    /// show up as the report's "other" column.
    pub(crate) fn bump_entry(sym: SymId, kind: u8) {
        ENTRY_COUNTS.with(|c| {
            *c.borrow_mut().entry((sym.to_raw(), kind)).or_insert(0) += 1;
        });
    }

    /// Bump the executed-op histogram (once per dispatched op while profiling).
    /// Keyed by the variant name without operands ("StackRef(3)" -> "StackRef").
    pub(crate) fn bump(op: &Op) {
        let dbg = format!("{op:?}");
        let name = dbg.split(['(', ' ', '{']).next().unwrap_or(dbg.as_str());
        OP_COUNTS.with(|c| {
            let mut m = c.borrow_mut();
            if let Some(v) = m.get_mut(name) {
                *v += 1;
            } else {
                m.insert(name.to_string(), 1);
            }
        });
        PREV_OP.with(|prev| {
            let mut prev = prev.borrow_mut();
            if let Some(prev_name) = prev.as_deref() {
                OP_PAIR_COUNTS.with(|c| {
                    let mut m = c.borrow_mut();
                    if let Some(v) = m.get_mut(&(prev_name.to_string(), name.to_string())) {
                        *v += 1;
                    } else {
                        m.insert((prev_name.to_string(), name.to_string()), 1);
                    }
                });
            }
            *prev = Some(name.to_string());
        });
    }

    /// Record one `Op::Call` execution: its CK_* resolution kind plus the
    /// callee key under its call site (function identity, pc).
    pub(crate) fn bump_call_site(func_ident: usize, pc: u32, key: u64, kind: u8) {
        CALL_KIND_COUNTS.with(|c| c.borrow_mut()[kind as usize] += 1);
        CALL_SITES.with(|c| {
            let mut m = c.borrow_mut();
            let per_site = m.entry((func_ident, pc)).or_default();
            if let Some(row) = per_site.iter_mut().find(|row| row.0 == key) {
                row.1 += 1;
            } else {
                per_site.push((key, 1));
            }
        });
    }

    /// Record one `Op::VarRef` execution under its symbol + VR_* class.
    pub(crate) fn bump_varref(sym: SymId, class: u8, via_alias: bool) {
        VARREF_COUNTS.with(|c| {
            *c.borrow_mut().entry((sym.to_raw(), class)).or_insert(0) += 1;
        });
        if via_alias {
            VARREF_ALIAS.with(|c| *c.borrow_mut() += 1);
        }
    }

    /// Clear the histograms (call before a measured workload).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn reset() {
        OP_COUNTS.with(|c| c.borrow_mut().clear());
        OP_PAIR_COUNTS.with(|c| c.borrow_mut().clear());
        PREV_OP.with(|c| *c.borrow_mut() = None);
        SUBR_COUNTS.with(|c| c.borrow_mut().clear());
        ENTRY_COUNTS.with(|c| c.borrow_mut().clear());
        CALL_KIND_COUNTS.with(|c| *c.borrow_mut() = [0; CK_COUNT]);
        CALL_SITES.with(|c| c.borrow_mut().clear());
        VARREF_COUNTS.with(|c| c.borrow_mut().clear());
        VARREF_ALIAS.with(|c| *c.borrow_mut() = 0);
        crate::emacs_core::eval::reset_var_cache_events();
    }

    /// Format the OP-MIX + SUBR-MIX (with the per-builtin entry split) into a
    /// String. Shared by [`dump`] and the `neovm--vm-profile-dump` debug subr.
    pub(crate) fn report(label: &str) -> String {
        let mut out = String::new();
        let mut rows: Vec<(String, u64)> =
            OP_COUNTS.with(|c| c.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect());
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let total: u64 = rows.iter().map(|r| r.1).sum();
        let _ = writeln!(
            out,
            "=== OP-MIX [{label}]: {total} ops executed, {} distinct ===",
            rows.len()
        );
        for (name, count) in &rows {
            let pct = 100.0 * *count as f64 / total.max(1) as f64;
            let _ = writeln!(out, "  {name:<16} {count:>12}  {pct:5.2}%");
        }

        // Adjacent pairs: which superinstruction would actually pay.
        let mut pair_rows: Vec<((String, String), u64)> =
            OP_PAIR_COUNTS.with(|c| c.borrow().iter().map(|(k, v)| (k.clone(), *v)).collect());
        pair_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let pair_total: u64 = pair_rows.iter().map(|r| r.1).sum();
        let _ = writeln!(
            out,
            "=== OP-PAIRS [{label}]: {pair_total} transitions, {} distinct ===",
            pair_rows.len()
        );
        for ((a, b), count) in pair_rows.iter().take(25) {
            let pct = 100.0 * *count as f64 / pair_total.max(1) as f64;
            let _ = writeln!(out, "  {a:<16} -> {b:<16} {count:>12}  {pct:5.2}%");
        }

        let entry: HashMap<(u32, u8), u64> = ENTRY_COUNTS.with(|c| c.borrow().clone());
        let mut subr_rows: Vec<(SymId, u64)> =
            SUBR_COUNTS.with(|c| c.borrow().iter().map(|(k, v)| (*k, *v)).collect());
        subr_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_raw().cmp(&b.0.to_raw())));
        let subr_total: u64 = subr_rows.iter().map(|r| r.1).sum();
        let _ = writeln!(
            out,
            "=== SUBR-MIX [{label}]: {subr_total} builtin calls, {} distinct ===",
            subr_rows.len()
        );
        let _ = writeln!(
            out,
            "  (entry split: Op::Call | CBSym=CallBuiltinSym | CBtin=CallBuiltin | other=tree-walk/funcall)"
        );
        let _ = writeln!(
            out,
            "  {:<28} {:>12} {:>6}  {:>11} {:>11} {:>8} {:>11}",
            "builtin", "calls", "%", "Op::Call", "CBSym", "CBtin", "other"
        );
        for (id, count) in subr_rows.iter().take(120) {
            let name = neovm_value::intern::resolve_sym(*id);
            let pct = 100.0 * *count as f64 / subr_total.max(1) as f64;
            let opcall = entry.get(&(id.to_raw(), ENTRY_CALL)).copied().unwrap_or(0);
            let cbsym = entry
                .get(&(id.to_raw(), ENTRY_CALLBUILTINSYM))
                .copied()
                .unwrap_or(0);
            let cbtin = entry
                .get(&(id.to_raw(), ENTRY_CALLBUILTIN))
                .copied()
                .unwrap_or(0);
            let other = count.saturating_sub(opcall + cbsym + cbtin);
            let _ = writeln!(
                out,
                "  {name:<28} {count:>12} {pct:5.2}%  {opcall:>11} {cbsym:>11} {cbtin:>8} {other:>11}"
            );
        }

        // --- CALL-KIND: closure-vs-builtin split of the Op::Call population ---
        let kinds = CALL_KIND_COUNTS.with(|c| *c.borrow());
        let kind_total: u64 = kinds.iter().sum();
        let _ = writeln!(
            out,
            "=== CALL-KIND [{label}]: {kind_total} Op::Call executions ==="
        );
        for (i, name) in CK_NAMES.iter().enumerate() {
            let count = kinds[i];
            let pct = 100.0 * count as f64 / kind_total.max(1) as f64;
            let _ = writeln!(out, "  {name:<60} {count:>12}  {pct:5.2}%");
        }

        // --- CALL-SITES: execution-weighted per-site polymorphism ---
        let sites: Vec<(SiteId, SiteRows)> =
            CALL_SITES.with(|c| c.borrow().iter().map(|(k, v)| (*k, v.clone())).collect());
        let site_total_execs: u64 = sites.iter().flat_map(|s| s.1.iter().map(|r| r.1)).sum();
        let _ = writeln!(
            out,
            "=== CALL-SITES [{label}]: {} sites, {site_total_execs} executions ===",
            sites.len()
        );
        let mut by_arity = [(0u64, 0u64); 3]; // [1, 2, >=3] -> (sites, execs)
        let mut nonsym = (0u64, 0u64); // sites with any non-symbol callee key
        for (_, rows) in &sites {
            let execs: u64 = rows.iter().map(|r| r.1).sum();
            let bucket = (rows.len().min(3)) - 1;
            by_arity[bucket].0 += 1;
            by_arity[bucket].1 += execs;
            if rows.iter().any(|r| r.0 & 7 != 1) {
                nonsym.0 += 1;
                nonsym.1 += rows
                    .iter()
                    .filter(|r| r.0 & 7 != 1)
                    .map(|r| r.1)
                    .sum::<u64>();
            }
        }
        for (i, label_txt) in ["1 callee (monomorphic)", "2 callees", ">=3 callees"]
            .iter()
            .enumerate()
        {
            let (s, e) = by_arity[i];
            let spct = 100.0 * s as f64 / (sites.len().max(1)) as f64;
            let epct = 100.0 * e as f64 / site_total_execs.max(1) as f64;
            let _ = writeln!(
                out,
                "  {label_txt:<24} {s:>8} sites {spct:5.2}%  |  {e:>12} execs {epct:5.2}%"
            );
        }
        let _ = writeln!(
            out,
            "  non-symbol-callee execs: {} (at {} sites) — not symbol-IC-cacheable",
            nonsym.1, nonsym.0
        );
        let mut poly: Vec<&(SiteId, SiteRows)> = sites.iter().filter(|s| s.1.len() > 1).collect();
        poly.sort_by_key(|s| std::cmp::Reverse(s.1.iter().map(|r| r.1).sum::<u64>()));
        for ((func_ident, pc), rows) in poly.iter().take(12) {
            let execs: u64 = rows.iter().map(|r| r.1).sum();
            let mut rows = rows.clone();
            rows.sort_by_key(|r| std::cmp::Reverse(r.1));
            let callees = rows
                .iter()
                .map(|(k, n)| format!("{}({n})", site_key_name(*k)))
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "  poly site fn@{func_ident:#x} pc={pc} execs={execs}: {callees}"
            );
        }

        // --- VARREF-MIX: per-class + per-symbol Op::VarRef breakdown ---
        let varrefs: Vec<((u32, u8), u64)> =
            VARREF_COUNTS.with(|c| c.borrow().iter().map(|(k, v)| (*k, *v)).collect());
        let vr_total: u64 = varrefs.iter().map(|r| r.1).sum();
        let mut vr_class = [0u64; VR_COUNT];
        let mut per_sym: HashMap<u32, [u64; VR_COUNT]> = HashMap::new();
        for ((sym, class), count) in &varrefs {
            vr_class[*class as usize] += count;
            per_sym.entry(*sym).or_default()[*class as usize] += count;
        }
        let _ = writeln!(
            out,
            "=== VARREF-MIX [{label}]: {vr_total} reads, {} distinct symbols ===",
            per_sym.len()
        );
        for (i, name) in VR_NAMES.iter().enumerate() {
            let count = vr_class[i];
            let pct = 100.0 * count as f64 / vr_total.max(1) as f64;
            let _ = writeln!(out, "  {name:<64} {count:>12}  {pct:5.2}%");
        }
        let alias = VARREF_ALIAS.with(|c| *c.borrow());
        let _ = writeln!(out, "  via-alias (any class): {alias}");
        let blv_value = vr_class[VR_PLAIN_NIL_BLV as usize] + vr_class[VR_LOCALIZED as usize];
        let buffer_consulting =
            blv_value + vr_class[VR_PLAIN_NIL as usize] + vr_class[VR_FORWARDED as usize];
        let _ = writeln!(
            out,
            "  buffer-local VALUE reads (plain-nil-blv+localized): {blv_value} ({:.2}%)",
            100.0 * blv_value as f64 / vr_total.max(1) as f64
        );
        let _ = writeln!(
            out,
            "  buffer-CONSULTING reads (+plain-nil probes+forwarded): {buffer_consulting} ({:.2}%)",
            100.0 * buffer_consulting as f64 / vr_total.max(1) as f64
        );
        let mut sym_rows: Vec<(u32, [u64; VR_COUNT], u64)> = per_sym
            .into_iter()
            .map(|(sym, classes)| (sym, classes, classes.iter().sum::<u64>()))
            .collect();
        sym_rows.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let _ = writeln!(
            out,
            "  {:<36} {:>11} {:>6} | {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}",
            "symbol", "reads", "%", "plain", "pl-nil", "nil-blv", "localizd", "forward", "slow"
        );
        for (sym, classes, total) in sym_rows.iter().take(40) {
            // SAFETY: round-trip of an interned id stored in a packed site/var-read stats key (peer seal N8).
            let name = neovm_value::intern::resolve_sym(unsafe { SymId::from_raw(*sym) });
            let pct = 100.0 * *total as f64 / vr_total.max(1) as f64;
            let _ = writeln!(
                out,
                "  {name:<36} {total:>11} {pct:5.2}% | {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}",
                classes[0], classes[1], classes[2], classes[3], classes[4], classes[5]
            );
        }
        // --- VAR-CACHE: the P1.4 Stage A cached variable tiers ---
        out.push_str(&crate::emacs_core::eval::var_cache_census_report(label));
        out
    }

    /// Print the OP-MIX + SUBR-MIX (with entry split) to stderr.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dump(label: &str) {
        eprint!("{}", report(label));
    }
}

/// Local marker for catch/condition-case frames mirrored into the shared
/// condition runtime.
#[derive(Clone, Debug)]
pub(super) enum Handler {
    /// Local marker corresponding to a catch/condition-case frame already
    /// stored in `Context.condition_stack`.
    Condition,
}

pub(super) type HandlerStack = SmallVec<[Handler; 4]>;
#[cfg(test)]
thread_local! {
    static RUN_LOOP_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static RUN_LOOP_MAX_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ITERATIVE_CONTEXT_BC_FRAMES_MAX: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static GENERIC_BYTECODE_CLEANUP_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static OPCODE_DISPATCH_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static INLINE_BUILTIN_DIRECT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

// Widening-hub read (#1888): the arithmetic engagement counter also exists in
// the test-support build, where the moved tests read it. It stays out of the
// shipped binary because neovm-eval/test-support is absent from the product
// feature graph (see the batch commit's unification proof).
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static ARITH_INTEGER_FAST_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// TEST-ONLY: direct all-integer answers `Vm::arith_integer_fast` has given
/// on this thread (engagement evidence for the interpreter and JIT tests).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn arith_integer_fast_count() -> usize {
    ARITH_INTEGER_FAST_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
struct RunLoopDepthGuard;

#[cfg(test)]
impl RunLoopDepthGuard {
    #[doc(hidden)]
    pub fn enter() -> Self {
        RUN_LOOP_DEPTH.with(|depth| {
            let current = depth.get() + 1;
            depth.set(current);
            RUN_LOOP_MAX_DEPTH.with(|maximum| maximum.set(maximum.get().max(current)));
        });
        Self
    }
}

#[cfg(test)]
impl Drop for RunLoopDepthGuard {
    fn drop(&mut self) {
        RUN_LOOP_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

#[cfg(test)]
pub(crate) fn reset_run_loop_max_depth() {
    RUN_LOOP_DEPTH.with(|depth| depth.set(0));
    RUN_LOOP_MAX_DEPTH.with(|maximum| maximum.set(0));
}

#[cfg(test)]
pub(crate) fn run_loop_max_depth() -> usize {
    RUN_LOOP_MAX_DEPTH.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_iterative_context_bc_frames_max() {
    ITERATIVE_CONTEXT_BC_FRAMES_MAX.with(|maximum| maximum.set(0));
}

#[cfg(test)]
fn observe_iterative_context_bc_frames_len(len: usize) {
    ITERATIVE_CONTEXT_BC_FRAMES_MAX.with(|maximum| maximum.set(maximum.get().max(len)));
}

#[cfg(test)]
fn iterative_context_bc_frames_max() -> usize {
    ITERATIVE_CONTEXT_BC_FRAMES_MAX.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_generic_bytecode_cleanup_count() {
    GENERIC_BYTECODE_CLEANUP_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn generic_bytecode_cleanup_count() -> usize {
    GENERIC_BYTECODE_CLEANUP_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_opcode_dispatch_count() {
    OPCODE_DISPATCH_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn opcode_dispatch_count() -> usize {
    OPCODE_DISPATCH_COUNT.with(std::cell::Cell::get)
}

#[cfg(test)]
fn reset_inline_builtin_direct_count() {
    INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn inline_builtin_direct_count() -> usize {
    INLINE_BUILTIN_DIRECT_COUNT.with(std::cell::Cell::get)
}

use crate::emacs_core::eval::SpecBinding;

/// GNU's `Invalid byte-code` signal (built only by a thread that holds its
/// heap).
#[cold]
#[inline(never)]
pub(crate) fn invalid_bytecode_flow() -> Flow {
    signal("error", vec![Value::string("Invalid byte-code")])
}

/// GNU `exec_byte_code`'s `insn_default` (src/bytecode.c:1687-1693): a byte
/// with no `CASE` signals when it runs, never when the function is made.
#[cold]
#[inline(never)]
fn invalid_opcode_flow(opcode: u8, byte_offset: u32) -> Flow {
    signal(
        "error",
        vec![Value::string(format!(
            "Invalid byte opcode: op={opcode}, ptr={byte_offset}"
        ))],
    )
}

/// GNU bytecode.c:538-541 signals the raw descriptor pair (mandatory .
/// nonrest), even when the `&rest` bit is set; a frame the host cannot
/// represent is invalid byte-code.
#[cold]
#[inline(never)]
fn stack_call_shape_flow(
    template: super::ArgTemplate,
    nargs: usize,
    error: super::function_slots::CallShapeError,
) -> Flow {
    match error {
        super::function_slots::CallShapeError::Arity => signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::cons(
                    Value::fixnum(template.mandatory() as i64),
                    Value::fixnum(template.nonrest()),
                ),
                Value::fixnum(nargs as i64),
            ],
        ),
        super::function_slots::CallShapeError::Shape(_) => invalid_bytecode_flow(),
    }
}

#[cold]
#[inline(never)]
fn trace_invalid_bytecode_site(
    func: &ByteCodeFunction,
    reason: &str,
    pc: usize,
    frame_base: usize,
    frame_limit: usize,
    stack_len: usize,
    op: Option<&Op>,
) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| std::env::var_os("NEOMACS_TRACE_INVALID_BYTECODE").is_some()) {
        return;
    }

    let ops = func.executable_ops();
    let gnu_byte_offset = func.executable_gnu_byte_offset_map().and_then(|map| {
        map.iter()
            .find_map(|entry| (entry.instruction_index == pc).then_some(entry.byte_offset))
    });
    let op_window_start = pc.saturating_sub(8);
    let op_window_end = (pc + 8).min(ops.len());
    let op_window = ops[op_window_start..op_window_end]
        .iter()
        .enumerate()
        .map(|(idx, op)| format!("{}:{:?}", op_window_start + idx, op))
        .collect::<Vec<_>>()
        .join(" ");
    let raw_bytes = func.gnu_bytecode_bytes().map(|bytes| {
        let start = gnu_byte_offset.unwrap_or(0).saturating_sub(12);
        let end = (gnu_byte_offset.unwrap_or(0) + 24).min(bytes.len());
        bytes[start..end]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ")
    });
    tracing::error!(
        reason,
        pc,
        gnu_byte_offset,
        ?op,
        op_window,
        raw_bytes,
        stack_len,
        frame_base,
        frame_limit,
        max_stack = func.max_stack().get(),
        ops_len = ops.len(),
        constants_len = func.constants().len(),
        lexical = func.lexical(),
        "Invalid byte-code"
    );
}

/// A6: register-resident operand-stack cursor for `run_loop`.
///
/// Holds the operand stack's base pointer and logical length in locals so
/// per-opcode stack traffic is plain pointer arithmetic instead of a
/// `self.ctx.bc_buf` pointer/len load chain plus a len store per op. GNU
/// Emacs keeps `top` and `pc` in registers the same way (bytecode.c, "The
/// interpreter can be compiled one of two ways" / exec_byte_code locals).
///
/// GNU can leave `top` unpublished across calls because its GC marks the
/// whole `maxdepth` region of each bytecode frame conservatively. Our GC is
/// precise — the roots are exactly `bc_buf[..len]` at a safe point — so this
/// cursor imposes a publication discipline instead:
///
/// - `publish` (which takes `self` BY VALUE) writes the logical length back
///   into `bc_buf` before any escape into `Context`/eval that could reach a
///   GC safe point, run Lisp, or push/truncate `bc_buf`. Because `publish`
///   moves the cursor, any stale use after an escape is a borrow-check error,
///   and `acquire` must re-derive base+len afterwards (the Vec may have
///   reallocated).
/// - The cursor itself never grows the Vec: pushes are bounded by
///   `frame_limit`, whose capacity `run_frame` reserved up front. Vec-growing
///   operations (e.g. Op::Apply's list spread) run published.
/// - In debug builds a thread-local flag turns a missed publication before GC
///   into a deterministic panic instead of silent heap corruption; GC entry
///   asserts it via `debug_assert_no_live_stack_cursor`.
pub(crate) struct StackCursor {
    base: *mut Value,
    /// One-past-the-top pointer (`base.add(len)`), mirroring GNU `bytecode.c`'s
    /// `top` register so hot operand-stack ops address slots relative to `top`
    /// without keeping `base` in a register.
    top: *mut Value,
}

/// Sole-owner interpreter phase, coupled to the existing operand cursor.
///
/// The witness contains no manager pointer. The closed World builder proves
/// exactly one Context owns the views; Vm.ctx remains the actual owner borrow.
/// Publication consumes both parts before synchronous callbacks/GC. Private
/// driver code must rejoin the original VM; the ZST proves construction policy
/// and phase consumption, not owner identity. This permits no second facade or yield.
#[must_use = "publish this phase before an operation that can run Lisp or collect"]
struct RunLoopCursor {
    operands: StackCursor,
    phase: crate::emacs_core::eval::world::SoleOwnerDriver,
}

/// Published operands have no usable cursor or manager projection.
#[derive(Debug)]
#[must_use = "consume this return capability when the original VM rejoins"]
struct PublishedSolePhase {
    phase: crate::emacs_core::eval::world::PublishedSoleOwnerDriver,
}
static_assertions::assert_not_impl_any!(RunLoopCursor: Send, Sync, Copy, Clone);
static_assertions::assert_not_impl_any!(PublishedSolePhase: Send, Sync, Copy, Clone);
static_assertions::assert_eq_size!(RunLoopCursor, StackCursor);
static_assertions::const_assert_eq!(
    std::mem::align_of::<RunLoopCursor>(),
    std::mem::align_of::<StackCursor>()
);
static_assertions::const_assert_eq!(std::mem::size_of::<PublishedSolePhase>(), 0);

impl std::fmt::Debug for RunLoopCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunLoopCursor")
            .field("operand_base", &self.operands.base)
            .field("operand_len", &self.operands.len_slots())
            .field("phase", &self.phase)
            .finish()
    }
}

impl RunLoopCursor {
    /// Acquire the operand-stack cursor for the active VM driver.
    ///
    /// # Safety
    /// Same contract as [`StackCursor::acquire`]: `vm.ctx.bc_buf` must not be
    /// reallocated, mutated externally, or observed by GC until published back
    /// to the same `vm`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn acquire(
        vm: &mut Vm<'_>,
        phase: crate::emacs_core::eval::world::SoleOwnerDriver,
    ) -> Self {
        Self {
            // SAFETY: caller upholds `StackCursor::acquire`'s exclusivity and
            // publish-before-GC contract on `vm.ctx.bc_buf`.
            operands: unsafe { StackCursor::acquire(vm.ctx) },
            phase,
        }
    }

    /// The private driver keeps the existing two operand words in locals.
    /// The affine policy witness must move back with them before every escape.
    #[inline(always)]
    #[doc(hidden)]
    pub fn into_parts(self) -> (StackCursor, crate::emacs_core::eval::world::SoleOwnerDriver) {
        (self.operands, self.phase)
    }

    /// Publish the operand-stack cursor back to `vm.ctx.bc_buf` and transition
    /// the sole-owner phase to published.
    ///
    /// # Safety
    /// Same contract as [`StackCursor::publish`]: `vm.ctx` must be the same
    /// `Context` from which `self` was acquired, and `vm.ctx.bc_buf` must not
    /// have been reallocated or mutated externally since acquisition.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn publish(self, vm: &mut Vm<'_>) -> PublishedSolePhase {
        // SAFETY: caller upholds `StackCursor::publish`'s contract on `vm.ctx`.
        unsafe { self.operands.publish(vm.ctx) };
        PublishedSolePhase {
            phase: self.phase.into_published(),
        }
    }
}

impl PublishedSolePhase {
    /// Rejoin through the original VM receiver retained by the private driver.
    /// No identity is encoded in the ZST; this receiver policy remains audited.
    ///
    /// # Safety
    /// `vm` must be the same VM receiver whose phase was published, and the
    /// caller must uphold [`RunLoopCursor::acquire`]'s contract until the
    /// returned cursor is published.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn rejoin(self, vm: &mut Vm<'_>) -> RunLoopCursor {
        // SAFETY: caller upholds `RunLoopCursor::acquire`'s contract on `vm`.
        unsafe { RunLoopCursor::acquire(vm, self.phase.into_running()) }
    }

    /// Retire a published activation on a normal or nonlocal final exit.
    #[inline(always)]
    #[doc(hidden)]
    pub fn finish(self) {}
}

#[cfg(debug_assertions)]
thread_local! {
    static STACK_CURSOR_LIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Debug hook for GC entry points: a collection must never observe a live
/// (unpublished) operand-stack cursor — it would mark a stale stack length.
#[cfg(debug_assertions)]
pub(crate) fn debug_assert_no_live_stack_cursor() {
    STACK_CURSOR_LIVE.with(|flag| {
        assert!(
            !flag.get(),
            "GC entered while a bytecode StackCursor held unpublished stack state"
        );
    });
}

impl StackCursor {
    /// Snapshot `ctx.bc_buf`'s raw pointer and length into a register-friendly
    /// cursor, releasing the `&mut Context` borrow.
    ///
    /// # Safety
    /// While this `StackCursor` is live (until [`Self::publish`] on the SAME
    /// `ctx`), nothing may reallocate or externally mutate `ctx.bc_buf`, no
    /// other `StackCursor` may be acquired on this thread, and no GC may
    /// observe `ctx.bc_buf`'s stale length.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn acquire(ctx: &mut crate::emacs_core::eval::Context) -> Self {
        #[cfg(debug_assertions)]
        STACK_CURSOR_LIVE.with(|flag| {
            assert!(!flag.get(), "acquired a StackCursor while another is live");
            flag.set(true);
        });
        let base = ctx.bc_buf.as_mut_ptr();
        // SAFETY: `ctx.bc_buf.len() <= ctx.bc_buf.capacity()`, so `base.add(len)`
        // stays within (or one-past-the-end of) the live `bc_buf` allocation.
        let top = unsafe { base.add(ctx.bc_buf.len()) };
        Self { base, top }
    }

    /// Number of initialized operand slots currently on the stack.
    #[inline(always)]
    #[doc(hidden)]
    pub fn len_slots(&self) -> usize {
        // SAFETY: `self.top >= self.base` within the same `bc_buf` allocation.
        unsafe { self.top.offset_from_unsigned(self.base) }
    }

    /// Rebind both `base` and `top` atomically after `bc_buf` reallocates.
    ///
    /// # Safety
    /// `new_base` must be the new `bc_buf.as_mut_ptr()` and `len <= bc_buf.capacity()`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn rebind_base(&mut self, new_base: *mut Value, len: usize) {
        self.base = new_base;
        self.top = unsafe { new_base.add(len) };
    }

    /// Set the cursor length directly without checking against the previous length.
    ///
    /// # Safety
    /// `new_len <= bc_buf.capacity()`, and all slots below `new_len` are initialized.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn set_len_unchecked(&mut self, new_len: usize) {
        self.top = unsafe { self.base.add(new_len) };
    }

    /// Write the cursor's live length back into `ctx.bc_buf`.
    ///
    /// # Safety
    /// `ctx` must be the same [`Context`] passed to [`Self::acquire`], its
    /// `bc_buf` backing allocation must not have moved (`self.base == ctx.bc_buf.as_mut_ptr()`),
    /// `self.len_slots() <= ctx.bc_buf.capacity()`, and every slot below `self.len_slots()`
    /// must be initialized.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn publish(self, ctx: &mut crate::emacs_core::eval::Context) {
        #[cfg(debug_assertions)]
        STACK_CURSOR_LIVE.with(|flag| flag.set(false));
        let len = self.len_slots();
        debug_assert_eq!(
            self.base,
            ctx.bc_buf.as_mut_ptr(),
            "StackCursor::publish called with a different or reallocated bc_buf"
        );
        debug_assert!(
            len <= ctx.bc_buf.capacity(),
            "StackCursor::publish len {} exceeds bc_buf capacity {}",
            len,
            ctx.bc_buf.capacity()
        );
        // SAFETY: caller guarantees `self.base == ctx.bc_buf.as_mut_ptr()`,
        // `len <= ctx.bc_buf.capacity()`, and every slot below `len`
        // was already initialized in `bc_buf` or written through the cursor;
        // `Value` is `Copy` with no `Drop`.
        unsafe { ctx.bc_buf.set_len(len) }
    }

    /// Debug-only: mirror the live length into the context so
    /// Context-side debug assertions (which cannot see the cursor) stay
    /// accurate while the cursor remains live across the iterative call
    /// transition. Release builds never observe the stale length on this
    /// path.
    #[cfg(debug_assertions)]
    #[doc(hidden)]
    pub fn debug_sync_len(&self, ctx: &mut crate::emacs_core::eval::Context) {
        let len = self.len_slots();
        debug_assert!(len <= ctx.bc_buf.capacity());
        // SAFETY: same initialization argument as `publish`.
        unsafe { ctx.bc_buf.set_len(len) }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn pop(&mut self) -> Option<Value> {
        if self.top == self.base {
            return None;
        }
        // SAFETY: `self.top > self.base`, so `self.top.sub(1)` points to an
        // initialized slot inside `bc_buf`.
        unsafe {
            self.top = self.top.sub(1);
            Some(self.top.read())
        }
    }

    /// Pop the top operand without checking for empty stack.
    ///
    /// # Safety
    /// Caller must have proven `self.len_slots() >= 1`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn pop_unchecked(&mut self) -> Value {
        debug_assert!(self.top > self.base);
        unsafe {
            self.top = self.top.sub(1);
            self.top.read()
        }
    }

    /// Drop `n` operands from the top of the stack.
    ///
    /// # Safety
    /// Caller must have proven `self.len_slots() >= n`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn shrink_by(&mut self, n: usize) {
        debug_assert!(self.len_slots() >= n);
        self.top = unsafe { self.top.sub(n) };
    }

    /// Read the operand `offset` slots below the top (`1` = TOS, `2` = below TOS).
    ///
    /// # Safety
    /// Caller must have proven `offset >= 1 && offset <= self.len_slots()`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn peek_back(&self, offset: usize) -> Value {
        debug_assert!(offset >= 1 && offset <= self.len_slots());
        unsafe { self.top.sub(offset).read() }
    }

    /// Borrow the operand `offset` slots below the top mutably (`1` = TOS).
    ///
    /// # Safety
    /// Caller must have proven `offset >= 1 && offset <= self.len_slots()`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn peek_back_mut(&mut self, offset: usize) -> &mut Value {
        debug_assert!(offset >= 1 && offset <= self.len_slots());
        unsafe { &mut *self.top.sub(offset) }
    }

    /// Borrow the top operand (`offset = 1`).
    ///
    /// # Safety
    /// Caller must have proven `self.len_slots() >= 1`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn top_ref(&self) -> &Value {
        debug_assert!(self.top > self.base);
        unsafe { &*self.top.sub(1) }
    }

    /// Borrow the top operand mutably (`offset = 1`).
    ///
    /// # Safety
    /// Caller must have proven `self.len_slots() >= 1`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn top_mut(&mut self) -> &mut Value {
        debug_assert!(self.top > self.base);
        unsafe { &mut *self.top.sub(1) }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.len_slots() {
            // SAFETY: `new_len < self.len_slots() <= capacity`.
            self.top = unsafe { self.base.add(new_len) };
        }
    }

    /// SAFETY: caller must have checked `self.len_slots() < frame_limit`, and
    /// `frame_limit <= bc_buf.capacity()` (reserved by run_frame).
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn push_unchecked(&mut self, value: Value) {
        unsafe {
            self.top.write(value);
            self.top = self.top.add(1);
        }
    }
}

impl std::ops::Deref for StackCursor {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        // SAFETY: base..top describes the initialized prefix of bc_buf, which
        // cannot move while the cursor is live (no Vec growth unpublished).
        unsafe { std::slice::from_raw_parts(self.base, self.len_slots()) }
    }
}

impl std::ops::DerefMut for StackCursor {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as Deref, and the cursor has exclusive access to the frame.
        unsafe { std::slice::from_raw_parts_mut(self.base, self.len_slots()) }
    }
}

/// One-word proof that a call target resolved to an ordinary builtin subr.
///
/// A symbol value denotes the legacy static-table fallback; a subr value is
/// the exact live function-cell object read by Bcall. Constructors validate
/// the corresponding metadata before creating the token, so dispatch can
/// materialize the relatively large [`SubrEntry`] only after selecting the
/// builtin branch.
/// A builtin resolved for a stack call: the subr `Value` itself. The call
/// reads arity and the function pointer straight off the `SubrObj` it points
/// at (`dispatch_parts`) -- GNU's `Lisp_Subr *` in hand -- instead of copying
/// a 56-byte registry entry out of a thread-local per call. One word, so the
/// classification stays register-sized through every Bcall.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct ResolvedBuiltinCallee(Value);

#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
pub(crate) enum JitBareSymbolTarget {
    ByteCode(Value),
    Builtin(ResolvedBuiltinCallee),
    Generic,
}

/// One-word proof that a value is the bytecode object read from a symbol's
/// live function cell.
///
/// The wrapper is deliberately distinct from an arbitrary [`Value`]: only a
/// successfully classified function-cell read can populate the symbol-call
/// cache, so a cache hit can skip both the paged symbol lookup and the heap
/// kind check without making an unchecked value callable.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct ResolvedByteCodeCallee(Value);

/// Proof that a resolved bytecode callee may enter the current Tier-0 driver
/// directly for the exact argument count carried by its cache key.
///
/// Construction is private to [`Vm::resolve_interpreter_stack_call_target`]:
/// it requires both an interpreter-only execution policy and GNU
/// `setup_frame` eligibility.  Keeping this distinct from a merely resolved
/// bytecode object makes accidentally bypassing adaptive tier dispatch or
/// arity handling unrepresentable at the call site.
#[derive(Clone, Copy)]
struct PreparedInterpreterCall {
    callee: ResolvedByteCodeCallee,
    /// Resolved once, when this cache entry was filled.
    code: ActiveCodeView,
}

/// Result of GNU `Bcall`'s single live function-cell read.
///
/// Keeping this closed prevents the bytecode call path from first probing one
/// target class and then re-resolving the same mutable symbol cell in a second
/// helper.  Every direct branch carries the exact live callee it classified;
/// aliases, autoloads, advice and compiler overrides remain on `Generic`.
#[derive(Clone, Copy)]
enum ResolvedStackCallTarget {
    Interpreter {
        call: PreparedInterpreterCall,
    },
    ByteCode {
        callee: ResolvedByteCodeCallee,
    },
    Builtin {
        callee: ResolvedBuiltinCallee,
    },
    /// A builtin with a Bcall leaf, resolved under `NEOVM_VM_LEAF`
    /// (`vm_leaf`): the call runs the leaf and pushes GNU's frame only when
    /// it signals.
    BuiltinLeaf {
        callee: ResolvedBuiltinCallee,
        leaf: crate::emacs_core::subr::leaf::LeafId,
    },
    Generic,
}

/// The dynamic-state frontiers an iterative frame restores when it finishes.
///
/// Both are stack indices read only at frame finish/cleanup, never in the op
/// loop, so packing them into one word costs no hot-path work and frees the
/// word [`InterpreterFrame::bytecode_position`] needs: the release frame then
/// stays one 64-byte cache line. A 32-bit base is unrepresentable in any real
/// run (a specpdl entry alone is tens of bytes, so 2^32 entries would need
/// more than the process can address); a checked conversion in every build
/// pins the invariant on every construction.
#[derive(Clone, Copy)]
struct InterpreterFrameCleanup {
    condition_stack_base: u32,
    specpdl_base: u32,
}

impl InterpreterFrameCleanup {
    /// The driver's entry frame has no caller cleanup frontiers.
    ///
    /// Both fields are the typed zero values `new(0, 0)` would compute: the
    /// checked conversions of literal zero always succeed, and the entry
    /// frame is a placeholder whose cleanup is never read (frame finish
    /// returns immediately for `is_entry`). The underflow backstop must not
    /// read them either: base 0 would drop every outer catch. Using the
    /// constant keeps the outlined, checked constructor for every variable
    /// caller frame while removing its call from every driver entry.
    const ENTRY: Self = Self {
        condition_stack_base: 0,
        specpdl_base: 0,
    };

    /// Checked in every build via one combined overflow check against a shared
    /// `#[cold]` trap so the hot `Bcall` frame install avoids an out-of-line
    /// call and caller-saved register spills while keeping the exact invariant.
    #[inline(always)]
    #[doc(hidden)]
    fn new(condition_stack_base: usize, specpdl_base: usize) -> Self {
        if ((condition_stack_base | specpdl_base) >> u32::BITS) != 0 {
            interpreter_frame_packed_overflow();
        }
        Self {
            condition_stack_base: condition_stack_base as u32,
            specpdl_base: specpdl_base as u32,
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    fn condition_stack_base(self) -> usize {
        self.condition_stack_base as usize
    }

    #[inline(always)]
    #[doc(hidden)]
    fn specpdl_base(self) -> usize {
        self.specpdl_base as usize
    }
}

/// Storage protocol for the Lisp value that keeps an executing bytecode
/// function alive.
///
/// Entry/recursive frames own a `Context::bc_frames` entry. Iterative children
/// instead reuse the caller's consumed function-designator operand. Keeping
/// release behind closed marker types makes popping the context stack for an
/// operand-rooted child impossible at the call site, with no runtime tag or
/// extra field in [`InterpreterFrame`].
trait BytecodeFrameRootStorage {
    fn release(ctx: &mut crate::emacs_core::eval::Context);
}

enum ContextBytecodeFrameRoot {}

impl BytecodeFrameRootStorage for ContextBytecodeFrameRoot {
    #[inline(always)]
    fn release(ctx: &mut crate::emacs_core::eval::Context) {
        ctx.bc_frames.pop();
    }
}

enum ConsumedCallOperandFrameRoot {}

impl BytecodeFrameRootStorage for ConsumedCallOperandFrameRoot {
    #[inline(always)]
    fn release(_ctx: &mut crate::emacs_core::eval::Context) {}
}

/// Shared cold panic trap for packed 32-bit frame-index overflows.
#[cold]
#[inline(never)]
fn interpreter_frame_packed_overflow() -> ! {
    panic!("an interpreter frame's packed 32-bit stack index exceeded u32::MAX");
}

#[inline(always)]
fn pack_frame_index_u32(index: usize) -> u32 {
    if (index >> u32::BITS) != 0 {
        interpreter_frame_packed_overflow();
    }
    index as u32
}

static_assertions::const_assert!(std::mem::align_of::<Op>() >= 2);

/// Suspended Tier-0 execution position, including the JIT OSR latch.
///
/// GNU's `bc_frame` saves one raw `pc` pointer directly (`fp->saved_pc = pc`,
/// `pc = bc->fp->saved_pc`, `src/bytecode.c:523,905`). Storing the raw `*const Op`
/// pointer here removes both the `pc_ptr -> pc_index` subtraction/shift on every
/// `Bcall` and the `ops_ptr + pc_index * 8` recomputation on every `Breturn`.
/// Because `Op` is at least 2-byte aligned (8-byte aligned on 64-bit), bit 0 is
/// always zero in any valid `pc_ptr` and carries the frame's JIT OSR latch.
#[cfg(feature = "jit")]
#[repr(transparent)]
#[derive(Clone, Copy)]
struct InterpreterResumePoint(usize);

#[cfg(feature = "jit")]
impl InterpreterResumePoint {
    #[doc(hidden)]
    pub const OSR_TRIED_FLAG: usize = 1usize;
    #[doc(hidden)]
    pub const PTR_MASK: usize = !Self::OSR_TRIED_FLAG;

    #[inline(always)]
    #[doc(hidden)]
    pub fn from_ptr(pc_ptr: *const Op, osr_tried: bool) -> Self {
        let addr = pc_ptr as usize;
        debug_assert_eq!(
            addr & Self::OSR_TRIED_FLAG,
            0,
            "a live Op pointer must be at least 2-byte aligned"
        );
        Self(addr | usize::from(osr_tried))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn pc_ptr(self) -> *const Op {
        (self.0 & Self::PTR_MASK) as *const Op
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn with_pc_ptr(self, pc_ptr: *const Op) -> Self {
        let addr = pc_ptr as usize;
        debug_assert_eq!(
            addr & Self::OSR_TRIED_FLAG,
            0,
            "a live Op pointer must be at least 2-byte aligned"
        );
        Self(addr | (self.0 & Self::OSR_TRIED_FLAG))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn osr_tried(self) -> bool {
        (self.0 & Self::OSR_TRIED_FLAG) != 0
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn with_osr_tried(self, osr_tried: bool) -> Self {
        Self((self.0 & Self::PTR_MASK) | usize::from(osr_tried))
    }
}

/// Whether the loop may transfer into native code again after an
/// [`OsrOutcome::Interpret`].
#[cfg(feature = "jit")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum OsrRetry {
    /// Latch the frame onto the interpreter: nothing transferred, or the
    /// OSR leaf that deopted is still cached (it would deopt again).
    Latch,
    /// The precise deopt's invalidation dropped the OSR leaf (`jit::reopt`):
    /// a later hot back-edge may transfer into one compiled from the widened
    /// feedback. Bounded: invalidations per source are bounded.
    Allowed,
}

/// The outcome of [`Vm::osr_transfer`]. Two words, so the driver's frame
/// carries no `EvalResult` slot for it.
#[cfg(feature = "jit")]
enum OsrOutcome {
    /// Interpret on from `pc`: the branch target when nothing transferred or
    /// a plain deopt ran no side effect, the deopt pc when a precise deopt's
    /// captured state was installed in the frame.
    Interpret { pc: usize, retry: OsrRetry },
    /// The function ran to completion, with this value.
    Returned(Value),
    /// The function exited nonlocally via a direct `Flow`.
    Flow(Flow),
}

/// One-word immutable code handle for the function executed by a frame.
///
/// The entry pointer is borrowed for exactly the `run_loop` call. Every nested
/// frame's consumed caller operand owns the exact Lisp value and keeps its
/// pointer live. Bytecode arena slots are immovable, and published bytecode is
/// immutable in production, so the handle can retain the already checked
/// address instead of repeating tagged-object classification each time GNU's
/// `Breturn` resumes a caller. Whether a frame is the entry frame is represented
/// by the caller stack, not by a nullable code sentinel, so every frame has
/// valid code.
#[derive(Clone, Copy)]
enum InterpreterCallee<'a> {
    HeapObj(&'a neovm_value::tagged::header::ByteCodeObj),
    Standalone(&'a ByteCodeFunction),
}

/// Compact 8-byte tagged pointer identifying the executing frame's bytecode
/// object (`HeapObj`, low bit 1) or standalone `&ByteCodeFunction`
/// (`Standalone`, low bit 0). Keeping the handle 1 word preserves the
/// 64-byte `InterpreterFrame` layout while allowing Tier-0 to read a live
/// `slot_objects.constants` vector on `HeapObj` frames.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct InterpreterFunction(usize);

impl InterpreterFunction {
    const HEAP_OBJ_BIT: usize = 1;

    #[cfg(test)]
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(code: &ByteCodeFunction) -> Self {
        Self::from_func_and_value(code, Value::NIL)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn from_func_and_value(code: &ByteCodeFunction, func_value: Value) -> Self {
        if func_value.veclike_type() == Some(neovm_value::tagged::header::VecLikeType::ByteCode)
            && let Some(header) = func_value.as_veclike_ptr()
        {
            let obj = header.cast::<neovm_value::tagged::header::ByteCodeObj>();
            // Only bind the heap object when `code` actually points at its
            // owned `ByteCodeFunction`; callers executing a standalone adapted
            // `ByteCodeFunction` alongside an unrelated `func_value` must keep
            // `frame.code` and `frame.function.constants_slice()` unified.
            // SAFETY: `veclike_type() == Some(VecLikeType::ByteCode)` guarantees
            // `header` points to a live `ByteCodeObj` header.
            if std::ptr::eq(unsafe { std::ptr::addr_of!((*obj).data) }, code) {
                let addr = header as usize;
                debug_assert_eq!(addr & Self::HEAP_OBJ_BIT, 0);
                return Self(addr | Self::HEAP_OBJ_BIT);
            }
        }
        let addr = std::ptr::from_ref(code) as usize;
        debug_assert_eq!(addr & Self::HEAP_OBJ_BIT, 0);
        Self(addr)
    }

    #[inline(always)]
    fn callee(&self) -> InterpreterCallee<'_> {
        if self.0 & Self::HEAP_OBJ_BIT != 0 {
            let ptr =
                (self.0 & !Self::HEAP_OBJ_BIT) as *const neovm_value::tagged::header::ByteCodeObj;
            // SAFETY: the entry frame's `BcFrame.fun` / consumed caller operand
            // roots this immovable bytecode arena slot for the frame's lifetime.
            InterpreterCallee::HeapObj(unsafe { &*ptr })
        } else {
            let ptr = self.0 as *const ByteCodeFunction;
            // SAFETY: the standalone entry borrow outlives `run_loop`.
            InterpreterCallee::Standalone(unsafe { &*ptr })
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn code(&self) -> &ByteCodeFunction {
        match self.callee() {
            InterpreterCallee::HeapObj(obj) => &obj.data,
            InterpreterCallee::Standalone(func) => func,
        }
    }

    /// Out-of-line projection for cold paths inside `run_interpreter_driver`
    /// so LLVM LICM cannot hoist `InterpreterFunction` untagging or
    /// `&func.jit_runtime()` into the `'frame` loop header.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn code_cold(&self) -> &ByteCodeFunction {
        self.code()
    }

    /// Live constants pool for the active frame (`slot_objects.constants` when
    /// installed so `aset` mutations are immediately visible to execution,
    /// matching GNU `src/bytecode.c:504`, else `data.constants`).
    #[inline(always)]
    pub fn constants_slice(&self) -> &[Value] {
        match self.callee() {
            InterpreterCallee::HeapObj(obj) => {
                if let Some(vec_val) = obj.slot_objects.live_constants_vector()
                    && let Some(header) = vec_val.as_veclike_ptr()
                {
                    let vec_obj = header as *const neovm_value::tagged::header::VectorObj;
                    // SAFETY: `live_constants_vector` proved a live `VectorObj`
                    // rooted by `obj.slot_objects`; callers re-derive after
                    // every `rejoin_phase!` / `Op::Aset` that could COW-swap
                    // its backing.
                    let live = unsafe { (*vec_obj).data.as_slice() };
                    if live.len() >= obj.data.constants().len() {
                        return live;
                    }
                }
                obj.data.constants().as_slice()
            }
            InterpreterCallee::Standalone(func) => func.constants().as_slice(),
        }
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    pub fn has_mutated_constants(&self) -> bool {
        match self.callee() {
            InterpreterCallee::HeapObj(obj) => obj.slot_objects.has_mutated_constants(),
            InterpreterCallee::Standalone(_) => false,
        }
    }
}

/// GNU's `bytestr_data`/`vectorp` register pair: the executing frame's
/// instruction stream and constant pool, resolved once when the frame is
/// built.
///
/// `exec_byte_code` loads both into locals at `setup_frame` and restores them
/// from the caller's `bc_frame` at `Breturn`.  This port re-derived them at
/// every activation instead -- `executable_ops()` walks an `Option<Arc<..>>`
/// and a `OnceLock`, `constants.as_slice()` matches on the storage kind --
/// and an activation happens twice per call, once for the callee after
/// `Bcall` and once for the caller after `Breturn`.
///
/// The view holds no Lisp value: two fat pointers into the immovable
/// `ByteCodeFunction` the frame's `InterpreterFunction` already points at, so
/// its liveness argument is exactly that handle's.
#[derive(Clone, Copy)]
struct ActiveCodeView {
    ops: std::ptr::NonNull<[Op]>,
}

impl ActiveCodeView {
    /// The empty view a never-filled call-cache slot carries; never read,
    /// because a slot only answers after `replace` overwrites it.
    #[doc(hidden)]
    pub const EMPTY: Self = Self {
        ops: unsafe {
            std::ptr::NonNull::new_unchecked(std::ptr::slice_from_raw_parts_mut(
                std::ptr::NonNull::<Op>::dangling().as_ptr(),
                0,
            ))
        },
    };

    #[inline(always)]
    #[doc(hidden)]
    pub fn of(func: &ByteCodeFunction) -> Self {
        debug_assert!(
            !func.is_pdump_stub(),
            "a dump stub has no instruction stream; materialize the function first"
        );
        Self {
            ops: std::ptr::NonNull::from(func.executable_ops()),
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn ops(&self) -> &[Op] {
        // SAFETY: minted from the frame's own function, which outlives the
        // frame (see `InterpreterFunction::code`); a function's executable
        // ops never move while a frame runs it.
        unsafe { self.ops.as_ref() }
    }
}

/// All mutable Tier-0 state required to suspend and later resume one frame.
///
/// GNU stores the equivalent fields in `struct bc_frame` plus the register
/// locals saved by `Bcall`. Keeping them in one Rust value makes a recursive
/// interpreter entry unrepresentable on the iterative path: callers are moved
/// onto the driver stack and can only be resumed through `Breturn` handling.
#[derive(Clone, Copy)]
struct InterpreterFrame {
    function: InterpreterFunction,
    /// GNU's `bytestr_data` base pointer for this frame (`ops.as_ptr()`).
    ops_ptr: std::ptr::NonNull<Op>,
    /// GNU's `vectorp` pointer for this frame when no bytecode constants
    /// vector has been mutated (`bytecode_constants_mutation_epoch() == 0`).
    /// Storing the pointer and clamped `u32` length directly in the 64-byte
    /// frame eliminates `InterpreterFunction` untagging and `ConstantStorage`
    /// enum dispatch at every `Bcall`/`Breturn` frame transition.
    constants_ptr: *const Value,
    frame_base: u32,
    constants_len: u32,
    /// The cumulative bytecode-stack position this frame's charge reached
    /// (GNU `bc->fp` / `frame_base + max_stack` in `setup_frame`,
    /// src/bytecode.c:509-514): a plain word, so the hot Bcall/Breturn path
    /// adds, compares and stores it without the packed-word shifts. The
    /// Context mirror is published from this field only at boundaries that
    /// can run Lisp or native code (see [`release_bytecode_frame`]).
    bytecode_position: usize,
    #[cfg(feature = "jit")]
    resume: InterpreterResumePoint,
    #[cfg(not(feature = "jit"))]
    pc_ptr: *const Op,
    cleanup: InterpreterFrameCleanup,
    /// Where this frame's caller resumes when it returns (GNU `bc_frame`'s
    /// `saved_top`). A placeholder in the entry frame, which has no caller
    /// inside the driver and is never popped.
    caller_return: InterpreterCallerReturn,
    #[cfg(debug_assertions)]
    entry_lexenv: Value,
}

/// The caller continuation an iterative callee frame carries for the frame
/// below it: the caller-stack slot that receives the return value, plus the
/// one bit of the callee's [`BytecodeBacktraceFrame`] token that the frame
/// does not already record.
///
/// GNU's `Breturn` finds the caller's `saved_top` in the returning
/// `bc_frame` itself. This driver used to keep continuations in a `Vec`
/// parallel to the frames, which put a second capacity check, length update
/// and base-pointer load on every Bcall and every Breturn. Folding the
/// continuation into the frame makes a call one push and a return one pop.
///
/// The value slot is the consumed function operand, `args_start - 1`: GNU's
/// `Breturn` stores the result exactly where `Bcall` found the function. The
/// token's base needs no storage because a callee frame's
/// `cleanup.specpdl_base()` is the specpdl length right after its backtrace
/// push, i.e. `base + 1` ([`BytecodeBacktraceFrame::park_in_frame`] checks
/// that at every call in debug builds). Only the out-of-line-arguments bit is
/// left, and a `bc_buf` index never uses usize's high bit (`Vec` allocations
/// are bounded by `isize::MAX` bytes), so it lives there.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct InterpreterCallerReturn(usize);

impl InterpreterCallerReturn {
    #[doc(hidden)]
    pub const OWNED_BACKTRACE_ARGS_FLAG: usize = 1usize << (usize::BITS - 1);
    /// The low bits: the consumed call operand's `bc_buf` index.
    #[doc(hidden)]
    pub const VALUE_SLOT_MASK: usize = (1usize << 32) - 1;

    /// A dummy word with no caller: the entry frame of the driver and of a
    /// unit-test fixture. The entry frame carries its position in its own
    /// `bytecode_position` field.
    #[doc(hidden)]
    pub const ENTRY: Self = Self(0);

    #[inline(always)]
    #[doc(hidden)]
    pub fn new(value_slot: ConsumedCallOperandRootSlot, owns_backtrace_args: bool) -> Self {
        debug_assert_eq!(
            value_slot.0 & !Self::VALUE_SLOT_MASK,
            0,
            "a bc_buf index must fit the continuation's low 32 bits"
        );
        Self(value_slot.0 | (usize::from(owns_backtrace_args) * Self::OWNED_BACKTRACE_ARGS_FLAG))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn stack_after_call(self) -> usize {
        self.0 & Self::VALUE_SLOT_MASK
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn owns_backtrace_args(self) -> bool {
        self.0 & Self::OWNED_BACKTRACE_ARGS_FLAG != 0
    }
}

impl InterpreterFrame {
    #[inline(always)]
    #[doc(hidden)]
    pub fn frame_base(&self) -> usize {
        self.frame_base as usize
    }

    /// The frame's stack ceiling.  Derived rather than stored: every
    /// constructor already proved `frame_base + max_stack` does not overflow
    /// when it reserved the capacity.
    #[inline(always)]
    #[doc(hidden)]
    pub fn frame_limit(&self) -> usize {
        self.frame_base() + self.function.code().max_stack().get()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn ops_ptr(&self) -> *const Op {
        self.ops_ptr.as_ptr()
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn pc_ptr(&self) -> *const Op {
        #[cfg(feature = "jit")]
        {
            self.resume.pc_ptr()
        }
        #[cfg(not(feature = "jit"))]
        {
            self.pc_ptr
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn save_pc_ptr(&mut self, pc_ptr: *const Op) {
        #[cfg(feature = "jit")]
        {
            self.resume = self.resume.with_pc_ptr(pc_ptr);
        }
        #[cfg(not(feature = "jit"))]
        {
            self.pc_ptr = pc_ptr;
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn pc(&self) -> usize {
        // SAFETY: `pc_ptr` always points within `[ops_ptr, ops_ptr + ops.len()]`.
        unsafe { self.pc_ptr().offset_from_unsigned(self.ops_ptr.as_ptr()) }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn set_pc(&mut self, pc: usize) {
        // SAFETY: `pc` is a validated instruction index in `0..=ops.len()`.
        let pc_ptr = unsafe { self.ops_ptr.as_ptr().add(pc) };
        self.save_pc_ptr(pc_ptr);
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn osr_tried(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            self.resume.osr_tried()
        }
        #[cfg(not(feature = "jit"))]
        {
            false
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn set_osr_tried(&mut self, osr_tried: bool) {
        #[cfg(feature = "jit")]
        {
            self.resume = self.resume.with_osr_tried(osr_tried);
        }
        #[cfg(not(feature = "jit"))]
        {
            let _ = osr_tried;
        }
    }
}

/// A callee frame built by `install_iterative_interpreter_frame`: the only
/// kind `InterpreterCallerStack::enter_callee` accepts, so every frame above
/// the entry carries a real [`InterpreterCallerReturn`] and a parked
/// backtrace token.
#[repr(transparent)]
struct InstalledCalleeFrame(InterpreterFrame);

/// Variable-sized state for the active frame at the matching driver depth.
///
/// Keeping this in a parallel stack lets suspended frames remain compact:
/// moving an `InterpreterFrame` at every Bcall/Breturn no longer copies the
/// inline storage of two `SmallVec`s. The auxiliary state stays at a stable
/// logical depth until that frame completes, like GNU's separate handler and
/// specpdl stacks.
#[derive(Debug)]
struct InterpreterFrameAux {
    handlers: HandlerStack,
    bind_stack: BindStack,
}

impl InterpreterFrameAux {
    #[doc(hidden)]
    pub fn new(handlers: HandlerStack, bind_stack: BindStack) -> Self {
        Self {
            handlers,
            bind_stack,
        }
    }

    #[doc(hidden)]
    pub fn empty() -> Self {
        Self::new(HandlerStack::new(), BindStack::new())
    }

    #[doc(hidden)]
    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty() && self.bind_stack.is_empty()
    }
}

/// Logical caller depth in the iterative interpreter driver.
///
/// A dedicated type prevents sparse auxiliary state from being restored with
/// an unrelated bytecode-buffer or specpdl index.  Depth zero denotes the
/// entry frame; a callee's current depth is the number of suspended callers.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct InterpreterDriverDepth(usize);

impl InterpreterDriverDepth {
    #[cfg(test)]
    #[doc(hidden)]
    pub const ROOT: Self = Self(0);

    #[doc(hidden)]
    pub fn from_suspended_callers(callers: usize) -> Self {
        Self(callers)
    }
}

#[derive(Debug)]
struct SuspendedInterpreterFrameAux {
    depth: InterpreterDriverDepth,
    state: InterpreterFrameAux,
}

/// Variable-sized handler/bind state for the current driver frame.
///
/// GNU keeps handler/spec state outside `bc_frame`; ordinary calls therefore
/// do not copy an empty record.  Mirror that shape with one current state and
/// a sparse stack containing only suspended callers whose state is nonempty.
/// The common Bcall/Breturn path changes only `current`'s empty state and never
/// pushes the 96-byte pair of inline `SmallVec`s.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InterpreterFrameAuxOccupancy {
    KnownEmpty,
    MayContainState,
}

/// Its unique auxiliary allocations are retired out of line on unwinding.
/// `ManuallyDrop` suppresses field drop glue after that one destructor call;
/// the consuming pool-return path transfers both fields before retiring only
/// the current state, as it did before the explicit drop boundary.
#[derive(Debug)]
struct InterpreterFrameAuxStack {
    current: std::mem::ManuallyDrop<InterpreterFrameAux>,
    current_occupancy: InterpreterFrameAuxOccupancy,
    suspended: std::mem::ManuallyDrop<Vec<SuspendedInterpreterFrameAux>>,
    // The marks describe this executing thread's specpdl/handler frontiers.
    // Moving their owner to another thread would not transfer those frontiers.
    _owner: std::marker::PhantomData<*mut ()>,
}

static_assertions::assert_not_impl_any!(InterpreterFrameAuxStack: Send, Sync, Clone);
// A future owned handler payload must revisit the destructor's no-user-Drop
// premise instead of silently introducing a callback or panic during teardown.
static_assertions::const_assert!(!std::mem::needs_drop::<Handler>());
static_assertions::assert_eq_size!(
    std::mem::ManuallyDrop<InterpreterFrameAux>,
    InterpreterFrameAux
);
static_assertions::assert_eq_size!(
    std::mem::ManuallyDrop<Vec<SuspendedInterpreterFrameAux>>,
    Vec<SuspendedInterpreterFrameAux>
);
static_assertions::const_assert_eq!(
    std::mem::align_of::<std::mem::ManuallyDrop<InterpreterFrameAux>>(),
    std::mem::align_of::<InterpreterFrameAux>()
);
static_assertions::const_assert_eq!(
    std::mem::align_of::<std::mem::ManuallyDrop<Vec<SuspendedInterpreterFrameAux>>>(),
    std::mem::align_of::<Vec<SuspendedInterpreterFrameAux>>()
);
static_assertions::const_assert_eq!(std::mem::size_of::<std::marker::PhantomData<*mut ()>>(), 0);

impl Drop for InterpreterFrameAuxStack {
    // Keep both SmallVecs and the sparse Vec's destruction behind this one
    // boundary even if run_loop becomes its only caller after fat LTO.
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: these private fields stay initialized until this destructor
        // runs. Only into_suspended takes them, and it suppresses this Drop by
        // consuming the entire owner through ManuallyDrop. Each field is thus
        // destroyed exactly once. Their elements are handler markers/binding
        // depths, with no user destructor, Lisp callback, panic or blocking
        // teardown. The wrappers prevent a subsequent implicit field drop.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.current);
            std::mem::ManuallyDrop::drop(&mut self.suspended);
        }
    }
}

impl InterpreterFrameAuxStack {
    #[cfg(test)]
    #[doc(hidden)]
    pub fn new(handlers: HandlerStack, bind_stack: BindStack) -> Self {
        Self::with_suspended(handlers, bind_stack, Vec::new())
    }
    #[doc(hidden)]
    pub fn into_suspended(self) -> Vec<SuspendedInterpreterFrameAux> {
        let mut owner = std::mem::ManuallyDrop::new(self);
        // SAFETY: consuming self provides sole ownership of both initialized
        // fields. Take each once, without an intervening call or allocation;
        // the outer ManuallyDrop prevents the retired owner's destructor from
        // reading them again. The extracted current state is retired normally
        // and the extracted Vec becomes the caller's pool-owned allocation.
        let (current, suspended) = unsafe {
            (
                std::mem::ManuallyDrop::take(&mut owner.current),
                std::mem::ManuallyDrop::take(&mut owner.suspended),
            )
        };
        // run_loop has just called take_entry, which installed fresh empty
        // current stacks. Keep that retirement visible to the optimizer rather
        // than adding a routine out-of-line destructor call on pool return.
        drop(current);
        suspended
    }
    /// Like the test-only `new` with pooled (emptied) storage for the
    /// suspended frames.
    #[doc(hidden)]
    pub fn with_suspended(
        handlers: HandlerStack,
        bind_stack: BindStack,
        mut suspended: Vec<SuspendedInterpreterFrameAux>,
    ) -> Self {
        suspended.clear();
        let current = InterpreterFrameAux::new(handlers, bind_stack);
        let current_occupancy = if current.is_empty() {
            InterpreterFrameAuxOccupancy::KnownEmpty
        } else {
            InterpreterFrameAuxOccupancy::MayContainState
        };
        Self {
            current: std::mem::ManuallyDrop::new(current),
            current_occupancy,
            suspended: std::mem::ManuallyDrop::new(suspended),
            _owner: std::marker::PhantomData,
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn current_is_empty(&self) -> bool {
        self.current_occupancy == InterpreterFrameAuxOccupancy::KnownEmpty
            || self.current.is_empty()
    }

    #[doc(hidden)]
    pub fn current_mut(&mut self) -> &mut InterpreterFrameAux {
        // A mutable borrow can make either auxiliary stack nonempty.  Record
        // that possibility before lending it out; paths that subsequently
        // observe both stacks empty refine the state back to KnownEmpty.
        self.current_occupancy = InterpreterFrameAuxOccupancy::MayContainState;
        &mut self.current
    }

    /// Always inline. An outlined copy on the inactive verified driver was
    /// the bytecode-call-loop regression with ITU off: the helper is the
    /// iterative `Bcall` path, and a call boundary there is paid per call.
    #[inline(always)]
    #[doc(hidden)]
    pub fn suspend_current(&mut self, depth: InterpreterDriverDepth) {
        if self.current_occupancy == InterpreterFrameAuxOccupancy::KnownEmpty {
            return;
        }
        if self.current.is_empty() {
            self.current_occupancy = InterpreterFrameAuxOccupancy::KnownEmpty;
            return;
        }
        self.suspended.push(SuspendedInterpreterFrameAux {
            depth,
            state: std::mem::replace(&mut *self.current, InterpreterFrameAux::empty()),
        });
        self.current_occupancy = InterpreterFrameAuxOccupancy::KnownEmpty;
    }

    /// Always inline. Same reason as `suspend_current`: the ordinary
    /// `Breturn` must not pay an outlined call when ITU is off.
    #[inline(always)]
    #[doc(hidden)]
    pub fn restore_current(&mut self, depth: InterpreterDriverDepth) {
        if self
            .suspended
            .last()
            .is_some_and(|suspended| suspended.depth == depth)
        {
            *self.current = self
                .suspended
                .pop()
                .expect("matching sparse auxiliary frame must exist")
                .state;
            self.current_occupancy = InterpreterFrameAuxOccupancy::MayContainState;
        } else {
            debug_assert!(
                self.suspended
                    .last()
                    .is_none_or(|suspended| suspended.depth < depth),
                "sparse auxiliary frames must remain ordered by driver depth"
            );
            // The ordinary Breturn path has neither current nor suspended
            // auxiliary state.  Keep that already-empty state in place: in
            // addition to avoiding two SmallVec resets on every return, this
            // preserves any reusable spilled storage left by an earlier
            // handler or dynamic binding in the same driver frame.
            if self.current_occupancy == InterpreterFrameAuxOccupancy::MayContainState {
                if !self.current.is_empty() {
                    *self.current = InterpreterFrameAux::empty();
                }
                self.current_occupancy = InterpreterFrameAuxOccupancy::KnownEmpty;
            }
        }
    }

    #[doc(hidden)]
    pub fn take_entry(&mut self) -> (HandlerStack, BindStack) {
        debug_assert!(self.suspended.is_empty());
        let entry = std::mem::replace(&mut *self.current, InterpreterFrameAux::empty());
        self.current_occupancy = InterpreterFrameAuxOccupancy::KnownEmpty;
        (entry.handlers, entry.bind_stack)
    }

    #[cfg(test)]
    #[doc(hidden)]
    pub fn materialized_suspended_len(&self) -> usize {
        self.suspended.len()
    }
}

/// A bytecode callee proven eligible for GNU's iterative `setup_frame` path.
///
/// `value` is the exact GC-visible Lisp identity installed in the consumed call
/// operand; `function` is the matching immutable code address already checked
/// by Bcall dispatch.
/// Keeping them inseparable prevents child-frame construction from decoding the
/// tagged value a second time or accidentally pairing code with another value.
#[derive(Clone, Copy)]
struct PreparedInterpreterCallee {
    value: Value,
    function: InterpreterFunction,
    code: ActiveCodeView,
}

impl PreparedInterpreterCallee {
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(value: Value, code: &ByteCodeFunction, view: ActiveCodeView) -> Self {
        Self {
            value,
            function: InterpreterFunction::from_func_and_value(code, value),
            code: view,
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn code(&self) -> &ByteCodeFunction {
        self.function.code()
    }
}

/// The caller stack slot consumed by one `Op::Call` as its function
/// designator.
///
/// `dispatch_interpreter_stack_call` first records GNU's user-visible
/// backtrace function, then an iterative entry replaces this dead operand with
/// the exact resolved bytecode object. The ordinary GC scan of `bc_buf` thereby
/// keeps the executing function alive even if Lisp redefines its symbol while
/// it is running. The private constructor prevents an argument slot from being
/// mistaken for the root slot.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct ConsumedCallOperandRootSlot(usize);

impl ConsumedCallOperandRootSlot {
    #[inline(always)]
    #[doc(hidden)]
    pub fn from_args_start(args_start: usize) -> Self {
        Self(
            args_start
                .checked_sub(1)
                .expect("an iterative bytecode call must have a function operand"),
        )
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn args_start(self) -> usize {
        self.0 + 1
    }

    /// Write `callee` directly into the proven consumed-operand slot without a
    /// redundant slice bounds check.
    ///
    /// # Safety
    /// `self.0 < frame_base <= bc_buf.capacity()`, and `base` is `bc_buf.as_mut_ptr()`.
    #[inline(always)]
    #[doc(hidden)]
    pub unsafe fn install_exact_callee_unchecked(
        self,
        base: *mut Value,
        frame_base: usize,
        callee: Value,
    ) {
        debug_assert!(self.0 < frame_base);
        unsafe { base.add(self.0).write(callee) };
    }
}

/// Bytes the debug-only `entry_lexenv` invariant field adds to every frame.
const INTERPRETER_FRAME_DEBUG_BYTES: usize = if cfg!(debug_assertions) {
    std::mem::size_of::<Value>()
} else {
    0
};

// These values are written on every iterative Bcall and read back on every
// Breturn. Keep accidental enum/Option padding from silently turning frame
// transitions into bulk memory traffic again. A release frame, caller
// continuation included, is exactly one 64-byte cache line; the debug-only
// lexenv invariant field comes on top of that.
const _: () = {
    assert!(std::mem::size_of::<InterpreterFunction>() == std::mem::size_of::<Value>());
    assert!(std::mem::size_of::<PreparedInterpreterCallee>() == 4 * std::mem::size_of::<Value>());
    assert!(std::mem::size_of::<InterpreterCallerReturn>() == std::mem::size_of::<usize>());
    assert!(std::mem::size_of::<InterpreterFrame>() <= 64 + INTERPRETER_FRAME_DEBUG_BYTES);
};

/// What a completed callee frame hands its caller: the stack slot its value
/// lands in, and the backtrace token its `Bcall` opened. Built only by
/// [`InterpreterCallerStack::leave_callee`] from the popped frame, and
/// consumed on the spot; nothing stores one.
struct BytecodeCallContinuation {
    stack_after_call: usize,
    backtrace: BytecodeBacktraceFrame,
}

/// The interpreter's frame stack. **The ACTIVE frame is the last element** of
/// `frames`; everything below it is a suspended caller, and `frames[0]` is the
/// entry frame.
///
/// The active frame used to be a local in `run_loop`, with ONE slot reused for
/// every callee. That is why entering a call had to copy the caller out (48
/// bytes) and returning had to copy it back: the slot the caller lived in was
/// about to be overwritten. `perf annotate` on `bytecode-call-loop` put
/// **18.82% of the entire dispatch loop** on that single `ptr::write`.
///
/// Giving every frame its own slot removes both copies. A call writes the
/// callee's frame once, built from values already in registers; a return is a
/// pop. GNU gets the same property for free by recursing on the C stack
/// (`exec_byte_code` calling itself) -- at the cost of overflowing that stack
/// on deep Lisp recursion, which is exactly what this iterative driver exists
/// to prevent. This keeps the safety and drops the copies.
///
/// Every frame above the entry is an [`InstalledCalleeFrame`] and carries its
/// caller's continuation ([`InterpreterCallerReturn`]), the way GNU's returning
/// `bc_frame` carries `saved_top`, so a call is exactly one push and a return
/// one pop. The continuations used to sit in a parallel `Vec`, one shorter, so
/// that no frame had to hold a placeholder `BytecodeBacktraceFrame`; the frame
/// now holds no token at all, only the bit its `specpdl_base` does not already
/// say, and `leave_callee` -- which never pops the entry frame -- is the only
/// place that bit becomes a token again.
///
/// No `&mut` into `frames` may be held across a push -- a reallocation moves
/// every slot. The driver re-derives the active frame at the head of each
/// `'frame` iteration, which is exactly where a push has just happened.
struct InterpreterCallerStack {
    frames: Vec<InterpreterFrame>,
}

/// Reusable backing stores for the interpreter's per-entry stacks: the
/// caller frames (each carrying its caller continuation) and the suspended
/// aux frames. `run_loop` used to allocate the frame stack fresh on EVERY
/// nested interpreter entry (`Vec::with_capacity(8)` ≈ 9,100 malloc/free
/// pairs per org font-lock op, together with the continuation stack that
/// has since been folded into it) and grow the aux stack from empty (≈2,500
/// reallocations); a pooled pair is taken on entry and handed back emptied.
///
/// Each pool belongs to one Context and is mutated only through its exclusive
/// borrow. Backing stores never move between concurrent Lisp mutators; the
/// process-wide return-order knob shares only an immutable scalar policy.
#[derive(Default)]
pub(crate) struct InterpreterStackPool {
    free: Vec<InterpreterStacks>,
}
static_assertions::assert_not_impl_any!(InterpreterStackPool: Send, Sync, Clone);

#[derive(Default)]
struct InterpreterStacks {
    frames: Vec<InterpreterFrame>,
    suspended: Vec<SuspendedInterpreterFrameAux>,
}

fn parse_vm_stack_return_knob(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// An immutable process-wide policy, safely published to all mutators by
/// OnceLock. No Lisp state or Context-owned storage is retained here.
#[inline(always)]
fn vm_stack_return_after_push_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = VM_STACK_RETURN_TEST_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(read_vm_stack_return_knob)
}

#[cold]
#[inline(never)]
fn read_vm_stack_return_knob() -> bool {
    parse_vm_stack_return_knob(std::env::var("NEOVM_VM_STACK_RETURN").ok().as_deref())
}

#[cfg(test)]
thread_local! {
    // Test-only scalar policy override; never contains mutator-owned state.
    static VM_STACK_RETURN_TEST_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

impl InterpreterStackPool {
    /// Nested interpreter entries beyond this many keep allocating (bounded
    /// retention; the org op nests fewer than 20 deep).
    #[doc(hidden)]
    pub const MAX_FREE: usize = 64;

    #[doc(hidden)]
    pub fn new() -> Self {
        Self::default()
    }

    #[doc(hidden)]
    fn take(&mut self) -> InterpreterStacks {
        self.free.pop().unwrap_or_default()
    }

    #[inline]
    #[doc(hidden)]
    fn give_back(&mut self, mut stacks: InterpreterStacks) {
        if vm_stack_return_after_push_enabled() {
            self.give_back_after_push(stacks);
            return;
        }
        stacks.frames.clear();
        stacks.suspended.clear();
        if self.free.len() < Self::MAX_FREE {
            self.free.push(stacks);
        }
    }

    #[inline]
    #[doc(hidden)]
    fn give_back_after_push(&mut self, mut stacks: InterpreterStacks) {
        if self.free.len() < Self::MAX_FREE {
            // Copy the untouched headers first. Clearing the source lengths
            // before Vec::push makes its wide header reload depend on partial
            // stores. Clearing the destination needs no subsequent header copy.
            // Neither operation can invoke Lisp or reach a GC safe point.
            self.free.push(stacks);
            let returned = self.free.last_mut().expect("just returned stack storage");
            returned.frames.clear();
            returned.suspended.clear();
        } else {
            // Keep the original clear/drop order when retention is full.
            stacks.frames.clear();
            stacks.suspended.clear();
        }
    }
}

impl InterpreterCallerStack {
    /// Build a caller stack holding only `entry`, on pooled (emptied) storage.
    #[doc(hidden)]
    pub fn with_storage(mut frames: Vec<InterpreterFrame>, entry: InterpreterFrame) -> Self {
        frames.clear();
        frames.push(entry);
        Self { frames }
    }
    #[doc(hidden)]
    pub fn into_storage(self) -> Vec<InterpreterFrame> {
        self.frames
    }

    /// The frame currently executing.
    #[inline(always)]
    #[doc(hidden)]
    pub fn active(&self) -> &InterpreterFrame {
        let last = self.frames.len() - 1;
        // SAFETY: constructed with one frame; `leave_callee` refuses to pop the
        // last one, so the stack is never empty.
        unsafe { self.frames.get_unchecked(last) }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn active_mut(&mut self) -> &mut InterpreterFrame {
        let last = self.frames.len() - 1;
        // SAFETY: as `active`.
        unsafe { self.frames.get_unchecked_mut(last) }
    }

    /// How many callers are suspended beneath the active frame.
    #[inline(always)]
    #[doc(hidden)]
    pub fn suspended_len(&self) -> usize {
        self.frames.len() - 1
    }

    /// Whether the active frame is the outermost one.
    #[inline(always)]
    #[doc(hidden)]
    pub fn has_no_suspended_callers(&self) -> bool {
        self.frames.len() <= 1
    }

    /// Suspend the active frame and make `callee` active.
    ///
    /// `callee` arrives BY VALUE, built from registers, and already carries
    /// the suspended frame's continuation, so this is one write of a frame
    /// rather than a copy of one already in memory -- and the only push a
    /// call makes here.
    #[inline(always)]
    #[doc(hidden)]
    pub fn enter_callee(&mut self, callee: InstalledCalleeFrame) {
        self.frames.push(callee.0);
    }

    /// Discard the active frame and resume its caller, returning the
    /// continuation the discarded frame carried. `None` when the active frame
    /// is the outermost one, which is the driver's exit condition.
    #[inline(always)]
    #[doc(hidden)]
    pub fn leave_callee(&mut self) -> Option<BytecodeCallContinuation> {
        if self.has_no_suspended_callers() {
            return None;
        }
        // SAFETY: at least two frames are live, so `pop` yields the active one.
        let callee = unsafe { self.frames.pop().unwrap_unchecked() };
        // Every frame above the entry arrived through `enter_callee`, so it is
        // an `InstalledCalleeFrame`: its `specpdl_base` sits one above the
        // backtrace entry its Bcall pushed, and its caller-return word holds
        // the bit that token's `park_in_frame` returned.
        let caller_return = callee.caller_return;
        Some(BytecodeCallContinuation {
            stack_after_call: caller_return.stack_after_call(),
            // SAFETY: as above, and the frame was just popped, so this is the
            // one reclaim of its parked token.
            backtrace: unsafe {
                BytecodeBacktraceFrame::reclaim_from_frame(
                    callee.cleanup.specpdl_base(),
                    caller_return.owns_backtrace_args(),
                )
            },
        })
    }
}

enum InterpreterStackCall {
    Enter {
        callee: PreparedInterpreterCallee,
        root_slot: ConsumedCallOperandRootSlot,
        nargs: usize,
        backtrace: BytecodeBacktraceFrame,
    },
    Complete(EvalResult),
}

enum InterpreterFrameCompletion {
    Resume,
    Exit(EvalResult),
}

/// What the dispatch loop must do after the nonlocal-flow path has run.
///
/// `resume_flow!` cannot simply call a function: it has to `continue`, to
/// `continue 'frame`, or to return. Naming the three outcomes lets the work
/// live in one out-of-line body while the loop keeps only the three-way jump.
enum ResumeFlowOutcome {
    /// A VM handler in this frame caught it; reacquire the cursor and resume
    /// opcode dispatch at the handler's `pc`.
    ResumeOp(usize),
    /// The frame chain unwound to a suspended caller; restart the frame loop.
    ResumeFrame,
    /// Nothing in this driver handles it.
    Exit(EvalResult),
}

/// Outcome of the cold 1-in-256 backward-branch safepoint + OSR handler
/// ([`Vm::handle_backward_branch_wrap`]).
enum BackwardBranchWrapOutcome {
    /// Resume interpreting this frame at the returned instruction index.
    Continue(usize),
    /// OSR ran the remainder of this frame to a normal return value.
    Returned(Value),
    /// Quit, GC hook, or OSR raised a nonlocal control flow.
    Flow(Flow),
}

/// Result of GNU's ordinary `Breturn` transition.
///
/// A successful bytecode return is a tagged value, not a general Lisp control
/// transfer. Keeping that distinction in the type prevents the common path
/// from constructing and copying `Result<Value, Flow>` merely to discover that
/// no unwind is required. Only frames with outstanding dynamic state are sent
/// to the generic cleanup machinery.
enum InterpreterValueCompletion {
    Resume,
    Exit(Value),
    NeedsSlowCleanup(Value),
}

const _: () = {
    assert!(std::mem::size_of::<InterpreterValueCompletion>() <= 16);
};

impl ResolvedByteCodeCallee {
    #[inline(always)]
    #[doc(hidden)]
    pub fn from_live_function_cell(value: Value) -> Option<Self> {
        (value.veclike_type() == Some(VecLikeType::ByteCode)).then_some(Self(value))
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn from_direct_value(value: Value) -> Self {
        debug_assert_eq!(value.veclike_type(), Some(VecLikeType::ByteCode));
        Self(value)
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn value(self) -> Value {
        self.0
    }

    /// Project the immutable code address carried by this proof token.
    ///
    /// The constructors prove TYPE only; the projection goes through the
    /// `get_bytecode_data` chokepoint, which is where lazy pdump stubs
    /// materialize — a token may be minted from a cache replay long before
    /// its function is first run, so the proof of materialization belongs at
    /// the projection, not the mint. Bytecode arena objects are immovable,
    /// and the live function cell or direct caller-stack value keeps the
    /// object rooted while this borrow is used.
    #[inline(always)]
    #[doc(hidden)]
    pub fn code(&self) -> &ByteCodeFunction {
        // SAFETY: the constructors of this token prove `self.0` is a
        // byte-code object. The projection still materializes a pdump stub.
        unsafe { self.0.bytecode_data_typechecked_by_caller() }
    }
}

const _: () =
    assert!(std::mem::size_of::<ResolvedByteCodeCallee>() == std::mem::size_of::<Value>());

impl PreparedInterpreterCall {
    #[inline(always)]
    #[doc(hidden)]
    pub fn new(callee: ResolvedByteCodeCallee, code: &ByteCodeFunction) -> Self {
        Self {
            code: ActiveCodeView::of(code),
            callee,
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn callee(self) -> ResolvedByteCodeCallee {
        self.callee
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn code_view(self) -> ActiveCodeView {
        self.code
    }
}

const _: () =
    assert!(std::mem::size_of::<PreparedInterpreterCall>() == 3 * std::mem::size_of::<Value>());

impl ResolvedBuiltinCallee {
    #[inline]
    #[doc(hidden)]
    pub fn from_static_symbol(sym_id: SymId) -> Option<Self> {
        lookup_global_subr_entry(sym_id)
            .is_some_and(|entry| entry.dispatch_kind == SubrDispatchKind::Builtin)
            .then_some(Self(Value::from_sym_id(sym_id)))
    }
    #[inline(always)]
    #[doc(hidden)]
    pub fn from_subr_value(value: Value) -> Option<Self> {
        if value.veclike_type() != Some(VecLikeType::Subr) {
            return None;
        }
        let ptr = value.as_veclike_ptr()? as *const SubrObj;
        let subr = unsafe { &*ptr };
        (subr.metadata().dispatch_kind() == SubrDispatchKind::Builtin && subr.function().is_some())
            .then_some(Self(value))
    }
    /// What a call needs: symbol, function pointer, arity -- read off the
    /// `SubrObj` for a subr object (the common case: function cells hold
    /// them), or from the static registry for a bare static symbol.
    #[inline(always)]
    #[doc(hidden)]
    pub fn dispatch_parts(self) -> (SymId, Option<SubrFn>, u16, Option<u16>) {
        if let Some(sym_id) = self.0.as_bare_symbol_id() {
            let entry = lookup_global_subr_entry(sym_id)
                .expect("resolved static builtin must retain its registered entry");
            debug_assert_eq!(entry.dispatch_kind, SubrDispatchKind::Builtin);
            (sym_id, entry.function, entry.min_args, entry.max_args)
        } else {
            let ptr = self
                .0
                .as_veclike_ptr()
                .expect("resolved builtin object must remain a subr object")
                as *const SubrObj;
            // SAFETY: `from_subr_value` checked the tag; the function cell (or
            // the caller's operand stack) keeps the object alive across the call.
            let subr = unsafe { &*ptr };
            debug_assert_eq!(subr.metadata().dispatch_kind(), SubrDispatchKind::Builtin);
            (
                subr.metadata().symbol_id(),
                subr.function(),
                subr.metadata().min_args(),
                subr.metadata().max_args(),
            )
        }
    }
    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn raw_value(self) -> Value {
        self.0
    }
    #[inline]
    #[doc(hidden)]
    pub fn wrong_arity_value(self) -> Value {
        if let Some(sym_id) = self.0.as_bare_symbol_id() {
            <Value as SubrValueExt>::subr_from_sym_id(sym_id)
        } else {
            self.0
        }
    }
}
const _: () = assert!(std::mem::size_of::<ResolvedBuiltinCallee>() == std::mem::size_of::<Value>());

/// Debug check for env-less bytecode frames: after the frame body runs,
/// `ctx.lexenv` must be the entry lexenv, possibly EXTENDED by value-less
/// `(defvar x)` markers consed on by the tree interpreter (sf_defvar reached
/// through opcodes that eval forms). Those markers legitimately persist past
/// the frame boundary (GNU behavior: the symbol stays special for the rest of
/// the enclosing scope), so the invariant is tail-reachability, not equality.
#[cfg(debug_assertions)]
fn lexenv_tail_reachable(current: Value, entry: Value) -> bool {
    let mut cursor = current;
    // Bounded walk: defvar markers within one frame are few; a long walk
    // means the invariant is broken anyway.
    for _ in 0..10_000 {
        if cursor.bits() == entry.bits() {
            return true;
        }
        if !cursor.is_cons() {
            return false;
        }
        cursor = cursor.cons_cdr();
    }
    false
}

#[inline(always)]
fn fixnum_tagged_i64(value: Value) -> i64 {
    debug_assert!(value.is_fixnum());
    // GNU bytecode.c compares XFIXNUM values for fixnum comparison opcodes.
    // Neomacs fixnums are `(n << 2) | 2`, so the signed tagged bits preserve
    // the same total order without materializing the untagged integer.
    value.bits() as i64
}

#[inline(always)]
fn fixnum_lt(left: Value, right: Value) -> bool {
    fixnum_tagged_i64(left) < fixnum_tagged_i64(right)
}

#[inline(always)]
fn fixnum_gt(left: Value, right: Value) -> bool {
    fixnum_tagged_i64(left) > fixnum_tagged_i64(right)
}

#[inline(always)]
fn fixnum_le(left: Value, right: Value) -> bool {
    fixnum_tagged_i64(left) <= fixnum_tagged_i64(right)
}

#[inline(always)]
fn fixnum_ge(left: Value, right: Value) -> bool {
    fixnum_tagged_i64(left) >= fixnum_tagged_i64(right)
}

#[inline]
fn plus_sym_id() -> SymId {
    static PLUS: OnceLock<SymId> = OnceLock::new();
    *PLUS.get_or_init(|| intern("+"))
}

#[inline]
fn logand_sym_id() -> SymId {
    static LOGAND: OnceLock<SymId> = OnceLock::new();
    *LOGAND.get_or_init(|| intern("logand"))
}

#[inline]
fn logior_sym_id() -> SymId {
    static LOGIOR: OnceLock<SymId> = OnceLock::new();
    *LOGIOR.get_or_init(|| intern("logior"))
}

#[inline]
fn logxor_sym_id() -> SymId {
    static LOGXOR: OnceLock<SymId> = OnceLock::new();
    *LOGXOR.get_or_init(|| intern("logxor"))
}

/// A tiny direct-mapped cache for symbol function cells proven to contain
/// bytecode. It lives only for one [`Vm`] invocation: it is neither a Lisp/GC
/// root nor persisted in pdump state.
///
/// A cached callee remains rooted by the same live function cell that supplied
/// it. Every function-cell mutation advances `Obarray::function_epoch`; an
/// epoch mismatch makes the old bits unreachable before they can be used.
/// `u64::MAX` is reserved by the epoch implementation, so it is an
/// unambiguous empty-entry marker without `Option` padding.
/// Direct-mapped by symbol id. An org font-lock pass calls ~75 distinct
/// builtins per operation, so the 8 slots this replaced collided constantly;
/// 4096 makes a hot working set of ~100 symbols effectively collision-free.
/// The cache lives in the `Context` (one per evaluator, long-lived), not in
/// the `Vm`, which is constructed per bytecode entry and used to start every
/// call cold.
const SYMBOL_BYTECODE_CALL_CACHE_CAPACITY: usize = 4096;
use crate::emacs_core::eval::CachedFunctionEpoch;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CachedCalleeMeta {
    Builtin,
    BuiltinLeaf(crate::emacs_core::subr::leaf::LeafId),
    ByteCode,
    /// Prepared iterative bytecode proven under a non-`nmjit` tier
    /// (`InterpreterOnly`, `NEOVM_JIT=0`, or closed-era `NEOVM_NMJIT=0`), or
    /// when `nmjit_ineligible` is true ALSO proven permanently
    /// `NmjitBcallProbe::Ineligible` (monotonic memo on the callee; safe to
    /// hit directly under `OpenEraNmjit` and across era close/reopen).
    PreparedByteCode {
        required: u8,
        nonrest: u8,
        nmjit_ineligible: bool,
    },
}

/// One direct-mapped slot in [`SymbolByteCodeCallCache`].
///
/// # Soundness Invariants for `PreparedByteCode*`
/// - **Epoch invariant:** Valid ONLY while `self.function_epoch ==
///   ctx.obarray.function_epoch()`. Every `fset`, `defalias`, `fmakunbound`,
///   `advice-add`, and toggle of `compiler-function-overrides` bumps
///   `function_epoch`, invalidating all slots immediately. Entries are never
///   written while `compiler-function-overrides` is active.
/// - **Non-moving GC invariant:** While `function_epoch` is unchanged, the
///   symbol's live function cell still roots `callee` in Neomacs's non-moving
///   `ByteCodeFunction` / `LazyGnuCode` heap, so `callee` and `ops` never
///   relocate or dangle.
/// - **Construction-only-mutation & write-once materialization invariant:**
///   Eager `ByteCodeFunction::ops` and `max_stack` are only mutable via `&mut`
///   prior to publication; lazy GNU bytecode (`LazyGnuCode`) is materialized
///   via `code.executable_ops()` into its write-once `OnceLock<DecodedGnuCode>`
///   BEFORE caching `PreparedByteCode*`, so `ops` never changes identity or
///   length under an unchanged epoch.
/// - **Tier invariant:** Pre-era `Adaptive` VMs never populate or take
///   `PreparedByteCode*` (they return `ByteCode` for `dispatch_bytecode_tier`).
///   Under `OpenEraNmjit`, only `PreparedByteCodeNmjitIneligible` (set solely
///   after `code.is_nmjit_ssa_ineligible_fast()` is permanently true) hits;
///   `Warming` / `DispatchNmjit` callees stay `ByteCode`.
/// - Debug builds enforce every invariant above on every `PreparedByteCode*`
///   hit via [`Vm::verify_prepared_bytecode_cache_hit`].
#[derive(Clone, Copy)]
struct SymbolByteCodeCallCacheEntry {
    function_epoch: CachedFunctionEpoch,
    symbol: SymId,
    meta: CachedCalleeMeta,
    callee: Value,
    ops: ActiveCodeView,
}
impl SymbolByteCodeCallCacheEntry {
    #[doc(hidden)]
    pub const EMPTY: Self = Self {
        function_epoch: CachedFunctionEpoch::EMPTY,
        symbol: neovm_value::intern::NIL_SYM_ID,
        // `CachedFunctionEpoch::EMPTY` (`u64::MAX`) is reserved and never matches
        // any live `function_epoch`, so `meta` is never read on an empty slot.
        meta: CachedCalleeMeta::Builtin,
        callee: Value::NIL,
        ops: ActiveCodeView::EMPTY,
    };
}
/// Per-`Context` cache of what a symbol's function cell resolves to for a
/// stack call, tagged with the function epoch so any `fset` (or a change of
/// `compiler_function_overrides`, which bumps the same epoch) invalidates it.
pub(crate) struct SymbolByteCodeCallCache {
    entries: Box<[SymbolByteCodeCallCacheEntry; SYMBOL_BYTECODE_CALL_CACHE_CAPACITY]>,
}

/// Pre-proven frame metadata for a cached Tier-0 iterative call.
///
/// Built once when populating [`RecentInterpreterCall`] after proving iterative
/// admission, materializing any lazy GNU bytecode, and validating `nargs`. Hot
/// `Op::Call` hits consume this directly without re-running `veclike_type` /
/// `CAPTURE_SCOPES`, `is_pdump_stub`, `args_template` decoding, `ConstantStorage`
/// dispatch, or overflow-checked `bytecode_frame_bytes` arithmetic.
#[derive(Clone, Copy)]
struct PreparedRecentCall {
    callee_value: Value,
    function: InterpreterFunction,
    ops_ptr: std::ptr::NonNull<Op>,
    constants_ptr: *const Value,
    constants_len: u32,
    frame_bytes: u32,
    max_stack: u16,
    missing_optionals: u16,
}

impl PreparedRecentCall {
    #[inline]
    fn from_admitted(
        callee_value: Value,
        code: &ByteCodeFunction,
        ops_ptr: std::ptr::NonNull<Op>,
        nargs: usize,
    ) -> Option<Self> {
        let max_stack = u16::try_from(code.max_stack().get()).ok()?;
        let frame_bytes = u32::try_from(bytecode_frame_bytes(usize::from(max_stack))).ok()?;
        let entry_slots = code.params().stack_shape()?.entry_depth().ok()?;
        let missing_optionals = u16::try_from(entry_slots.checked_sub(nargs)?).ok()?;
        let constants = code.constants();
        let constants_len = constants.len().min(u32::MAX as usize) as u32;
        Some(Self {
            callee_value,
            function: InterpreterFunction::from_func_and_value(code, callee_value),
            ops_ptr,
            constants_ptr: constants.as_ptr(),
            constants_len,
            frame_bytes,
            max_stack,
            missing_optionals,
        })
    }
}

/// Closed classification of a verified, env-less, iterative-eligible
/// bytecode body that performs no calls, allocations, bindings, or signals
/// before returning immediately.
///
/// Evaluated in `Op::Call` only after `poll_quit!`, `debug_on_next_call`,
/// `max-lisp-eval-depth`, and `BC_STACK_POSITION_LIMIT` checks pass,
/// preserving GNU Emacs 31.1's observable semantics while avoiding redundant
/// `specpdl`, `InterpreterFrame`, and `bc_buf` argument push/pop traffic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrivialLeafBody {
    /// General body — enter a full iterative `InterpreterFrame`.
    None,
    /// `[Op::Return]` returning the caller's `arg_index`-th argument directly.
    ReturnArg1Op(u8),
    /// `[Op::StackRef(k), Op::Return]` returning the caller's `arg_index`-th argument directly.
    ReturnArg2Op(u8),
    /// `[Op::Return]` whose top entry slot is a nil-filled optional parameter.
    ReturnNil1Op,
    /// `[Op::Nil, Op::Return]` or `[Op::StackRef(k), Op::Return]` hitting a nil-filled optional.
    ReturnNil2Op,
    /// `[Op::True, Op::Return]`.
    ReturnTrue,
    /// `[Op::Constant(const_index), Op::Return]` returning `constants[const_index]`
    /// (admitted only while `bytecode_constants_mutation_epoch() == 0`).
    ReturnConstant(u8),
}

impl TrivialLeafBody {
    fn classify(ops: &[Op], constants_len: usize, nargs: usize, missing_optionals: usize) -> Self {
        let Some(entry_slots) = nargs.checked_add(missing_optionals) else {
            return Self::None;
        };
        match ops {
            [Op::Return] => {
                let Some(slot_index) = entry_slots.checked_sub(1) else {
                    return Self::None;
                };
                if slot_index < nargs {
                    u8::try_from(slot_index).map_or(Self::None, Self::ReturnArg1Op)
                } else {
                    Self::ReturnNil1Op
                }
            }
            [Op::StackRef(n), Op::Return] => {
                let offset = 1 + usize::from(*n);
                let Some(slot_index) = entry_slots.checked_sub(offset) else {
                    return Self::None;
                };
                if slot_index < nargs {
                    u8::try_from(slot_index).map_or(Self::None, Self::ReturnArg2Op)
                } else {
                    Self::ReturnNil2Op
                }
            }
            [Op::Nil, Op::Return] => Self::ReturnNil2Op,
            [Op::True, Op::Return] => Self::ReturnTrue,
            [Op::Constant(idx), Op::Return] if usize::from(*idx) < constants_len => {
                u8::try_from(*idx).map_or(Self::None, Self::ReturnConstant)
            }
            _ => Self::None,
        }
    }
}

/// The most recently proven symbol-bound Tier-0 call.
///
/// Real bytecode is strongly monomorphic at an individual call site.  This
/// one-entry cache sits in front of the wider symbol cache so the ordinary
/// repeated call can compare the raw tagged designator before decoding its
/// kind or hashing its `SymId`.  `function_epoch` invalidates every function
/// cell mutation, while `nargs` keeps the `setup_frame` proof exact.
///
/// Entries are populated only for bare-symbol designators whose live obarray
/// function cell roots `callee_value` for the duration of `function_epoch`,
/// guaranteeing `function`, `ops_ptr`, and `constants_ptr` cannot dangle or
/// suffer GC slot-reuse ABA while the epoch matches.
#[derive(Clone, Copy)]
struct RecentInterpreterCall {
    function_epoch: CachedFunctionEpoch,
    designator: Value,
    callee_value: Value,
    function: InterpreterFunction,
    ops_ptr: std::ptr::NonNull<Op>,
    constants_ptr: *const Value,
    constants_len: u32,
    frame_bytes: u32,
    nargs: u16,
    max_stack: u16,
    missing_optionals: u16,
    trivial_leaf: TrivialLeafBody,
}

/// The F1 row's armed redefinition: (target, source) symbols.
#[cfg(test)]
static OWNER_ARM_REDEFINE_FOR_TEST: std::sync::Mutex<
    Option<(neovm_value::intern::SymId, neovm_value::intern::SymId)>,
> = std::sync::Mutex::new(None);

/// Arm the F1 row's redefinition for the next owner primitive arm.
#[cfg(test)]
pub(crate) fn arm_owner_redefine_for_test(
    target: neovm_value::intern::SymId,
    source: neovm_value::intern::SymId,
) {
    *OWNER_ARM_REDEFINE_FOR_TEST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((target, source));
}

/// Owner-mode `Call` resolutions that missed the owner call cache (S2b row).
#[cfg(test)]
static OWNER_UNCACHED_RESOLUTIONS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(crate) fn owner_uncached_resolutions_for_test() -> u64 {
    OWNER_UNCACHED_RESOLUTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

/// What an owner call plan is valid under: the canonical function clock and
/// the owner admission policy generation, both read ONCE by the resolution,
/// BEFORE it reads the cell. Every plan built from that resolution (in
/// `owner_resolve_call_target` or in `owner_primitive_arm`) is recorded under
/// this one stamp, never under values reloaded later.
#[derive(Clone, Copy, PartialEq, Eq)]
struct OwnerPlanStamp {
    function_epoch: u64,
    admission: u8,
}

impl OwnerPlanStamp {
    /// Main's monomorph binds this and never reads it.
    const UNUSED: Self = Self {
        function_epoch: 0,
        admission: 0,
    };
}

/// The most arguments a serial owner passes to a compiled `nmjit` loop: the
/// runner's bound.
#[cfg(feature = "jit")]
const OWNER_NMJIT_MAX_ARGS: usize =
    crate::emacs_core::eval::parallel_entry::owner_local::OWNER_NMJIT_MAX_ARGS;

/// A refused native safepoint or compile extent while detached: a
/// stop-protocol fault. The owner has no heap for a signal's data between
/// tickets, so this fails closed, as the owner poll's refusal does.
#[cfg(feature = "jit")]
#[cold]
#[inline(never)]
fn owner_nmjit_refused(error: neovm_value::tagged::gc::RendezvousError) -> ! {
    panic!(
        "neovm internal error: owner-mode nmjit safepoint refused between tickets \
         (carrier TLS parked): {error:?}"
    )
}

/// What an owner-mode `Call` resolved its designator to, without a ticket.
#[derive(Clone, Copy)]
enum OwnerCallPlan {
    /// An admitted byte-code callee, installed as an iterative frame.
    Interpreter(PreparedInterpreterCall),
    /// A subr with an owner-local catalog arm, arity already checked.
    Primitive {
        callee: ResolvedBuiltinCallee,
        arm: crate::emacs_core::eval::parallel_exec::fixnum_kernel::PrimitiveArm,
    },
}

/// Owner mode's most recent call plan (INTERPRETER step (2) S2b), the owner
/// counterpart of [`RecentInterpreterCall`] and deliberately NOT that slot:
/// a Main-mode entry is proven iterative-enterable, not owner-admissible.
///
/// Keyed on the bare-symbol designator, `nargs`, the CANONICAL function
/// clock (`ObarrayView::canonical_function_epoch`, loaded before resolving)
/// and the owner admission policy generation. Every function-cell write by
/// any holder moves the clock, so a hit is the plan a fresh resolution would
/// produce; the callee is reachable from the unchanged cell, so the entry
/// never names a freed object while the clock matches (Main's argument).
///
/// INVARIANT (the GC soundness of this slot rests on it): a plan is recorded
/// ONLY under the clock value loaded BEFORE the cell it came from was read.
/// Then "clock unchanged" implies "cell unchanged", so the callee a matching
/// plan names is still reachable from that cell. A plan recorded under a
/// clock loaded AFTER the read can pair an old callee with a newer clock:
/// a stale call forever, and an unrooted callee (lead #19379 review F1).
///
/// Lives on the owner's `Vm` (`Vm::for_owner`), built for one owner run
/// inside one `OwnerLocalSection`: a new port or a new run starts empty, and
/// an era cannot change under it (`close_era` refuses while any parallel
/// owner is registered, E6-P4-I2(b)).
#[derive(Clone, Copy)]
struct OwnerRecentCall {
    stamp: OwnerPlanStamp,
    designator: Value,
    plan: OwnerCallPlan,
    nargs: u16,
}

impl OwnerRecentCall {
    #[inline(always)]
    fn matches(&self, designator: Value, nargs: usize, stamp: OwnerPlanStamp) -> bool {
        self.stamp == stamp
            && self.designator.bits() == designator.bits()
            && usize::from(self.nargs) == nargs
    }
}

impl RecentInterpreterCall {
    #[doc(hidden)]
    pub const EMPTY: Self = Self {
        function_epoch: CachedFunctionEpoch::EMPTY,
        designator: Value::NIL,
        callee_value: Value::NIL,
        function: InterpreterFunction(0),
        ops_ptr: std::ptr::NonNull::dangling(),
        constants_ptr: std::ptr::NonNull::<Value>::dangling().as_ptr(),
        constants_len: 0,
        frame_bytes: 0,
        nargs: 0,
        max_stack: 0,
        missing_optionals: 0,
        trivial_leaf: TrivialLeafBody::None,
    };

    #[inline(always)]
    #[doc(hidden)]
    pub fn matches(&self, designator: Value, nargs: usize, function_epoch: u64) -> bool {
        self.function_epoch.matches_live(function_epoch)
            && self.designator.bits() == designator.bits()
            && usize::from(self.nargs) == nargs
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn replace(
        &mut self,
        designator: Value,
        nargs: usize,
        function_epoch: u64,
        call: PreparedInterpreterCall,
        code: &ByteCodeFunction,
    ) {
        if designator.as_bare_symbol_id().is_none() {
            return;
        }
        let Ok(nargs_u16) = u16::try_from(nargs) else {
            return;
        };
        let ops_slice = call.code.ops();
        let ops_ptr = std::ptr::NonNull::from(ops_slice).cast::<Op>();
        let Some(prepared) =
            PreparedRecentCall::from_admitted(call.callee.value(), code, ops_ptr, nargs)
        else {
            return;
        };
        let trivial_leaf = TrivialLeafBody::classify(
            ops_slice,
            prepared.constants_len as usize,
            nargs,
            usize::from(prepared.missing_optionals),
        );
        *self = Self {
            function_epoch: CachedFunctionEpoch::from_live(function_epoch),
            designator,
            callee_value: prepared.callee_value,
            function: prepared.function,
            ops_ptr: prepared.ops_ptr,
            constants_ptr: prepared.constants_ptr,
            constants_len: prepared.constants_len,
            frame_bytes: prepared.frame_bytes,
            nargs: nargs_u16,
            max_stack: prepared.max_stack,
            missing_optionals: prepared.missing_optionals,
            trivial_leaf,
        };
    }
}

impl SymbolByteCodeCallCache {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            entries: Box::new(
                [SymbolByteCodeCallCacheEntry::EMPTY; SYMBOL_BYTECODE_CALL_CACHE_CAPACITY],
            ),
        }
    }
    #[inline(always)]
    #[doc(hidden)]
    pub const fn index(symbol: SymId) -> usize {
        symbol.to_raw() as usize & (SYMBOL_BYTECODE_CALL_CACHE_CAPACITY - 1)
    }
    #[inline(always)]
    fn get_slot(
        &self,
        symbol: SymId,
        function_epoch: u64,
    ) -> Option<&SymbolByteCodeCallCacheEntry> {
        let entry = &self.entries[Self::index(symbol)];
        if !entry.function_epoch.matches_live(function_epoch) || entry.symbol != symbol {
            return None;
        }
        Some(entry)
    }
    #[inline(always)]
    #[doc(hidden)]
    fn get(&self, symbol: SymId, function_epoch: u64) -> Option<ResolvedStackCallTarget> {
        let entry = self.get_slot(symbol, function_epoch)?;
        match entry.meta {
            CachedCalleeMeta::Builtin => Some(ResolvedStackCallTarget::Builtin {
                callee: ResolvedBuiltinCallee(entry.callee),
            }),
            CachedCalleeMeta::BuiltinLeaf(leaf) => Some(ResolvedStackCallTarget::BuiltinLeaf {
                callee: ResolvedBuiltinCallee(entry.callee),
                leaf,
            }),
            CachedCalleeMeta::ByteCode | CachedCalleeMeta::PreparedByteCode { .. } => {
                Some(ResolvedStackCallTarget::ByteCode {
                    callee: ResolvedByteCodeCallee(entry.callee),
                })
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn contains(&self, symbol: SymId, function_epoch: u64) -> bool {
        self.get(symbol, function_epoch).is_some()
    }
    #[cfg(test)]
    pub(crate) fn is_prepared_bytecode(
        &self,
        symbol: SymId,
        function_epoch: u64,
    ) -> Option<(u8, u8, bool)> {
        let entry = self.get_slot(symbol, function_epoch)?;
        match entry.meta {
            CachedCalleeMeta::PreparedByteCode {
                required,
                nonrest,
                nmjit_ineligible,
            } => Some((required, nonrest, nmjit_ineligible)),
            _ => None,
        }
    }
    #[inline]
    pub(crate) fn evict(&mut self, symbol: SymId) {
        let entry = &mut self.entries[Self::index(symbol)];
        if entry.symbol == symbol {
            *entry = SymbolByteCodeCallCacheEntry::EMPTY;
        }
    }
    #[cfg(test)]
    pub(crate) fn is_empty_at(&self, symbol: SymId) -> bool {
        let entry = &self.entries[Self::index(symbol)];
        !entry.function_epoch.is_occupied() || entry.symbol != symbol
    }
    #[cfg(test)]
    pub(crate) fn corrupt_prepared_ops_for_test(&mut self, symbol: SymId, bogus_ops: &[Op]) {
        let entry = &mut self.entries[Self::index(symbol)];
        assert!(
            matches!(entry.meta, CachedCalleeMeta::PreparedByteCode { .. }),
            "expected PreparedByteCode slot before corrupting ops"
        );
        entry.ops = ActiveCodeView {
            ops: std::ptr::NonNull::from(bogus_ops),
        };
    }
    #[cfg(test)]
    pub(crate) fn plant_prepared_bytecode_for_test(
        &mut self,
        symbol: SymId,
        function_epoch: u64,
        callee: Value,
        ops: &[Op],
        required: u8,
        nonrest: u8,
        nmjit_ineligible: bool,
    ) {
        self.insert_prepared_bytecode(
            symbol,
            function_epoch,
            PreparedInterpreterCall {
                callee: ResolvedByteCodeCallee(callee),
                code: ActiveCodeView {
                    ops: std::ptr::NonNull::from(ops),
                },
            },
            required,
            nonrest,
            nmjit_ineligible,
        );
    }
    #[inline(always)]
    #[doc(hidden)]
    fn insert_bytecode(
        &mut self,
        symbol: SymId,
        function_epoch: u64,
        callee: ResolvedByteCodeCallee,
    ) {
        self.entries[Self::index(symbol)] = SymbolByteCodeCallCacheEntry {
            function_epoch: CachedFunctionEpoch::from_live(function_epoch),
            symbol,
            meta: CachedCalleeMeta::ByteCode,
            callee: callee.0,
            ops: ActiveCodeView::EMPTY,
        };
    }
    #[inline(always)]
    fn insert_prepared_bytecode(
        &mut self,
        symbol: SymId,
        function_epoch: u64,
        call: PreparedInterpreterCall,
        required: u8,
        nonrest: u8,
        nmjit_ineligible: bool,
    ) {
        self.entries[Self::index(symbol)] = SymbolByteCodeCallCacheEntry {
            function_epoch: CachedFunctionEpoch::from_live(function_epoch),
            symbol,
            meta: CachedCalleeMeta::PreparedByteCode {
                required,
                nonrest,
                nmjit_ineligible,
            },
            callee: call.callee.0,
            ops: call.code,
        };
    }
    /// Cache a builtin callee and answer the target it resolves to: with
    /// `NEOVM_VM_LEAF`, a builtin with a Bcall leaf resolves to its leaf.
    #[inline(always)]
    #[doc(hidden)]
    fn insert_builtin(
        &mut self,
        symbol: SymId,
        function_epoch: u64,
        callee: ResolvedBuiltinCallee,
    ) -> ResolvedStackCallTarget {
        match vm_leaf::bcall_leaf_of(callee) {
            Some(leaf) => {
                self.entries[Self::index(symbol)] = SymbolByteCodeCallCacheEntry {
                    function_epoch: CachedFunctionEpoch::from_live(function_epoch),
                    symbol,
                    meta: CachedCalleeMeta::BuiltinLeaf(leaf),
                    callee: callee.0,
                    ops: ActiveCodeView::EMPTY,
                };
                ResolvedStackCallTarget::BuiltinLeaf { callee, leaf }
            }
            None => {
                self.entries[Self::index(symbol)] = SymbolByteCodeCallCacheEntry {
                    function_epoch: CachedFunctionEpoch::from_live(function_epoch),
                    symbol,
                    meta: CachedCalleeMeta::Builtin,
                    callee: callee.0,
                    ops: ActiveCodeView::EMPTY,
                };
                ResolvedStackCallTarget::Builtin { callee }
            }
        }
    }
}

const _: () = {
    assert!(SYMBOL_BYTECODE_CALL_CACHE_CAPACITY.is_power_of_two());
    assert!(std::mem::size_of::<CachedCalleeMeta>() == 4);
    // epoch (8) + symbol (4) + meta (4) + callee (8) + ops NonNull<[Op]> (16) = 40 bytes.
    assert!(std::mem::size_of::<SymbolByteCodeCallCacheEntry>() == 5 * std::mem::size_of::<u64>());
    assert!(std::mem::size_of::<TrivialLeafBody>() == 2);
    assert!(std::mem::size_of::<RecentInterpreterCall>() <= 8 * std::mem::size_of::<u64>());
};

/// Process-selected execution policy for bytecode calls in this VM.
///
/// `NEOVM_JIT=0` means Tier 0 is the only reachable tier.  Encoding that once
/// when the VM is constructed lets GNU's Bcall-shaped hot path skip both call-
/// site feedback and the tier dispatcher; an interpreter-only run cannot
/// accidentally pay for adaptive-tier state through a forgotten call site.
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BytecodeTierPolicy {
    InterpreterOnly,
    /// Open live parallel era with `nmjit` enabled (legacy JIT withdrawn):
    /// iterative interpreter preparation stays active, and only a single
    /// per-source `nmjit_ssa_memo` byte check gates the cold `nmjit` probe.
    OpenEraNmjit,
    Adaptive,
    /// [`Self::Adaptive`], and `Op::Call` records the targets of the
    /// body's non-constant call sites (`NEOVM_JIT_FEEDBACK`, P2.1 C3):
    /// folding the knob into the policy keeps the off arm the one
    /// predictable field compare it always was.
    AdaptiveRecording,
}

#[cfg(feature = "jit")]
impl BytecodeTierPolicy {
    #[doc(hidden)]
    pub fn for_process() -> Self {
        if !crate::emacs_core::jit::jit_runtime_enabled() {
            Self::InterpreterOnly
        } else if crate::emacs_core::jit::call_feedback_collection_enabled() {
            Self::AdaptiveRecording
        } else {
            Self::Adaptive
        }
    }

    /// The process policy under a test's per-thread feedback override.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn with_test_feedback_override(self) -> Self {
        match (
            self,
            crate::emacs_core::jit::feedback::feedback_mode_test_override(),
        ) {
            (Self::InterpreterOnly, _) | (_, None) => self,
            (_, Some(mode)) if mode.records() => Self::AdaptiveRecording,
            (_, Some(_)) => Self::Adaptive,
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn records_call_feedback(self) -> bool {
        matches!(self, Self::AdaptiveRecording)
    }
}

/// The floor-adjusted depth check rejected a call. This scalar decision carries
/// neither Lisp values nor permission to use a context or collect its roots.
#[must_use]
#[derive(Debug, thiserror::Error)]
enum BytecodeDepthOverflow {
    #[error("Lisp nesting exceeds ‘max-lisp-eval-depth’")]
    Confirmed,
}

impl BytecodeDepthOverflow {
    #[inline(always)]
    #[doc(hidden)]
    pub fn into_flow_for_context(self, ctx: &crate::emacs_core::eval::Context) -> Flow {
        match self {
            Self::Confirmed => bytecode_depth_overflow_flow(ctx),
        }
    }
}

#[cold]
#[inline(never)]
fn bytecode_depth_overflow_flow(ctx: &crate::emacs_core::eval::Context) -> Flow {
    if !ctx.itu.active_frames_is_empty() && ctx.itu.is_current_frame_itu(&ctx.bc_frames) {
        signal(
            "excessive-lisp-nesting",
            vec![Value::fixnum(ctx.depth as i64)],
        )
    } else {
        signal(
            LispCondition::Error,
            vec![Value::string("Lisp nesting exceeds ‘max-lisp-eval-depth’")],
        )
    }
}

/// The bytecode VM execution engine.
///
/// Operates on a Context's obarray and dynamic binding stack.
pub struct Vm<'a> {
    ctx: &'a mut crate::emacs_core::eval::Context,
    /// Pointer-free policy fact; access remains bound by the original ctx borrow.
    sole_owner: crate::emacs_core::eval::world::SoleOwnerVm,
    recent_interpreter_call: RecentInterpreterCall,
    #[cfg(feature = "jit")]
    bytecode_tier_policy: BytecodeTierPolicy,
    /// Isolation knobs, read once per VM (see `jit::jit_bcall_tier_skipped` /
    /// `jit::jit_bcall_cache_forced`); a field load on the hot path, never an
    /// env read.
    #[cfg(feature = "jit")]
    bcall_tier_skipped: bool,
    #[cfg(feature = "jit")]
    bcall_cache_forced: bool,
    /// The owner-mode port (INTERPRETER-r0 step 1, `owner_mode.rs`): `Some`
    /// on a parallel owner's `Vm` between tickets, `None` on Main and the
    /// Baton workers. Decides the driver monomorph once per `run_loop` entry.
    owner: Option<&'a mut dyn super::owner_mode::OwnerVmPort>,
    /// While the owner holds a ticket (the bracket around a World arm) a
    /// nested `run_loop` on this `Vm` runs the serial mode: the World is at
    /// hand and a second ticket must not be requested.
    owner_attached: bool,
    /// Owner-mode run counters, flushed to the port once per `run_loop`.
    owner_dispatches: u64,
    /// Dispatches that ended up escaping to a ticket (subtracted on flush so
    /// `owner_local_dispatches` counts only turn-free opcodes).
    owner_escaped_dispatches: u64,
    /// Local dispatch sequence number of the last opcode charged to
    /// `owner_escaped_dispatches`, so a single dispatched opcode that takes a
    /// ticket twice (e.g. `vm_try!` or serial `Op::Call` followed by
    /// `resume_flow!` on a signaled error) is subtracted at most once.
    owner_last_escaped_dispatch: u64,
    owner_escapes: u64,
    /// Owner mode's one-entry call cache (S2b); never read or written by
    /// Main's monomorph.
    owner_recent_call: Option<OwnerRecentCall>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FrameArgumentCopy {
    None,
    One,
    Scalar,
    Bulk,
}

impl FrameArgumentCopy {
    /// GNU's bytecode `setup_frame` pushes arguments one word at a time.  That
    /// wins for ordinary Lisp arities because a libc `memmove` dispatch costs
    /// more than a handful of already-capacity-checked stores.  Retain the
    /// bulk path for unusually wide generated functions.
    #[inline(always)]
    #[doc(hidden)]
    pub const fn for_count(count: usize) -> Self {
        const SCALAR_COPY_MAX: usize = 8;
        match count {
            0 => Self::None,
            1 => Self::One,
            2..=SCALAR_COPY_MAX => Self::Scalar,
            _ => Self::Bulk,
        }
    }
}

#[cfg(test)]
thread_local! {
    static FRAME_ARGUMENT_COPY_COUNTS: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
fn reset_frame_argument_copy_counts() {
    FRAME_ARGUMENT_COPY_COUNTS.set((0, 0));
}

#[cfg(test)]
fn frame_argument_copy_counts() -> (usize, usize) {
    FRAME_ARGUMENT_COPY_COUNTS.get()
}

#[inline(always)]
fn copy_frame_arguments(buffer: &mut Vec<Value>, args_start: usize, copied: usize) {
    let strategy = FrameArgumentCopy::for_count(copied);
    #[cfg(test)]
    FRAME_ARGUMENT_COPY_COUNTS.with(|counts| {
        let (scalar, bulk) = counts.get();
        counts.set(match strategy {
            FrameArgumentCopy::None => (scalar, bulk),
            FrameArgumentCopy::One => (scalar + 1, bulk),
            FrameArgumentCopy::Scalar => (scalar + 1, bulk),
            FrameArgumentCopy::Bulk => (scalar, bulk + 1),
        });
    });
    match strategy {
        FrameArgumentCopy::None => {}
        FrameArgumentCopy::One => {
            let value = buffer[args_start];
            buffer.push(value);
        }
        FrameArgumentCopy::Scalar => {
            for offset in 0..copied {
                let value = buffer[args_start + offset];
                buffer.push(value);
            }
        }
        FrameArgumentCopy::Bulk => {
            buffer.extend_from_within(args_start..args_start + copied);
        }
    }
}

// Match the evaluator's coarse stack-growth policy so deeply recursive
// bytecode/macroexpansion paths don't exhaust the native thread stack before
// `max-lisp-eval-depth` handling can fire.
pub(crate) const VM_STACK_RED_ZONE: usize = 128 * 1024;
pub(crate) const VM_STACK_SEGMENT: usize = 2 * 1024 * 1024;
pub(crate) const VM_STACK_GROWTH_PROBE_START_DEPTH: usize = 16;
pub(crate) const VM_STACK_GROWTH_PROBE_INTERVAL: usize = 16;

/// GNU's bytecode stack (`BC_STACK_SIZE`, src/bytecode.c:337): 512K
/// Lisp_Objects, 4 MiB on 64-bit.  Byte-compiled frames are charged against
/// it in every tier; overflow raises setup_frame's `Bytecode stack overflow`
/// (src/bytecode.c:514-515).
pub(crate) const BC_STACK_SIZE: usize = 512 * 1024 * std::mem::size_of::<Value>();

/// `struct bc_frame` header (src/bytecode.c:366-378): saved_fp, saved_top,
/// saved_pc and fun, four pointers before the frame's `next_stack` data.
pub(crate) const BC_FRAME_HEADER_BYTES: usize = 4 * std::mem::size_of::<usize>();

/// GNU's bytecode-stack state before any frame is entered.  The dummy bottom
/// header `init_bc_thread` parks at the base (src/bytecode.c:382-385) and is
/// folded into [`BC_STACK_POSITION_LIMIT`], so the first frame starts at
/// position 0.
pub(crate) const BC_STACK_POSITION_INITIAL: usize = 0;

/// The largest cumulative frame cost an installed frame may reach.  GNU's
/// setup_frame compares `(char *)fp->next_stack > bc->stack_end`
/// (src/bytecode.c:514-515): the next frame header's END must fit the 4 MiB
/// stack.  With the dummy bottom header and each frame's cost folded into
/// the position, that is `position + header <= BC_STACK_SIZE`.
pub(crate) const BC_STACK_POSITION_LIMIT: usize = BC_STACK_SIZE - BC_FRAME_HEADER_BYTES;

// Compile-time width contract for the continuation word. The frame position
// now has its own word, so the continuation keeps only the low-32 value slot
// and the high owned-args bit. A configuration where the word is not 64 bits
// or where those fields could overlap must fail to compile; the position's
// domain is a runtime compare against BC_STACK_POSITION_LIMIT in the charge.
const _: () = {
    assert!(
        usize::BITS == 64,
        "the continuation word packs the value slot in its low 32 bits and the owned-args flag at bit 63"
    );
    assert!(
        InterpreterCallerReturn::VALUE_SLOT_MASK
            < InterpreterCallerReturn::OWNED_BACKTRACE_ARGS_FLAG,
        "the value slot must not overlap the owned-args flag"
    );
    assert!(
        BC_STACK_POSITION_LIMIT < BC_STACK_POSITION_UNCHARGED,
        "a real position must stay distinct from the uncharged marker"
    );
};

/// The shim finish's "this entry never charged" marker.  A real saved
/// position is always `<= BC_STACK_POSITION_LIMIT`, so this is unambiguous;
/// position 0 is a real saved position (the first frame charged from an
/// empty chain).
pub(crate) const BC_STACK_POSITION_UNCHARGED: usize = usize::MAX;

/// The bytes one byte-compiled frame occupies: the header plus the
/// function's data stack (`CLOSURE_STACK_DEPTH` words). Saturating, because
/// `max_stack` comes from the closure's slot 3 and a hostile value must not
/// wrap the cost to something a frame could fit into.
#[inline(always)]
pub(crate) fn bytecode_frame_bytes(max_stack: usize) -> usize {
    BC_FRAME_HEADER_BYTES.saturating_add(max_stack.saturating_mul(std::mem::size_of::<Value>()))
}

/// GNU `setup_frame` (src/bytecode.c:510-515) refuses a declared depth that
/// does not fit the bytecode stack from an empty chain. Inlining that callee
/// would run its body with no charge. A frame that fits at position 0 can
/// still overflow once the caller has a position; this predicate does not
/// see that position.
#[inline(always)]
pub(crate) fn declared_frame_fits(max_stack: usize) -> bool {
    bytecode_frame_bytes(max_stack) <= BC_STACK_POSITION_LIMIT
}

/// Charge one byte-compiled frame of a callee declaring `max_stack` against
/// GNU's bytecode stack, held as the absolute POSITION the frame chain has
/// reached (`Context::bytecode_stack_position`).  GNU's check is one pointer
/// add plus one compare; the position form makes that check the same shape:
/// `position + frame_bytes <= BC_STACK_POSITION_LIMIT`.  `Some(saved)` is
/// the caller's position the frame must restore when it returns or unwinds
/// ([`release_bytecode_frame`], a plain store); `None` when the frame does
/// not fit, and the caller takes its reference path, which raises GNU's
/// `Bytecode stack overflow`.  Every tier's byte-compiled entry calls this
/// same rule over the function object's declared depth, so the depth at
/// which the budget ends is tier-independent.
#[inline(always)]
pub(crate) fn charge_bytecode_frame(
    ctx: &mut crate::emacs_core::eval::Context,
    max_stack: usize,
) -> Option<usize> {
    let saved = ctx.bytecode_stack_position;
    let position = charge_frame_position(saved, max_stack)?;
    ctx.bytecode_stack_position = position;
    Some(saved)
}

/// Charge a frame whose byte cost was already computed by
/// [`bytecode_frame_bytes`]. The accept/reject result matches
/// [`charge_bytecode_frame`] when `frame_bytes` is that function of the
/// same `max_stack`. Stamped spec sites call this. The interpreter
/// entries keep their d119 bodies and do not: one shared helper made
/// LLVM merge the overflow check and the limit check.
#[inline(always)]
pub(crate) fn charge_bytecode_frame_bytes(
    ctx: &mut crate::emacs_core::eval::Context,
    frame_bytes: usize,
) -> Option<usize> {
    let saved = ctx.bytecode_stack_position;
    let position = charge_frame_of_bytes(saved, frame_bytes)?;
    ctx.bytecode_stack_position = position;
    Some(saved)
}

/// GNU `setup_frame`'s one pointer add plus one compare
/// (src/bytecode.c:509-515), without touching Context: `Some(next)` when the
/// callee frame fits, `None` when it does not.  The interpreter driver
/// supplies its frame-local position here, so the hot Bcall check needs no
/// load from Context; the callee frame carries the result in its own
/// `bytecode_position` field (the GNU `bc->fp = fp` state).
#[inline(always)]
pub(crate) fn charge_frame_position(caller_position: usize, max_stack: usize) -> Option<usize> {
    let position = caller_position.checked_add(bytecode_frame_bytes(max_stack))?;
    if position > BC_STACK_POSITION_LIMIT {
        return None;
    }
    Some(position)
}

/// Stamped-spec form of [`charge_frame_position`]: the byte cost is
/// already known. Interpreter sites keep the d119 body above and do
/// not call this.
#[inline(always)]
pub(crate) fn charge_frame_of_bytes(caller_position: usize, frame_bytes: usize) -> Option<usize> {
    let position = caller_position.checked_add(frame_bytes)?;
    if position > BC_STACK_POSITION_LIMIT {
        return None;
    }
    Some(position)
}

#[cfg(test)]
mod charge_frame_bytes_test {
    use super::{
        BC_STACK_POSITION_LIMIT, bytecode_frame_bytes, charge_frame_of_bytes, charge_frame_position,
    };

    /// A cached byte count must accept and reject the same positions as
    /// charging `max_stack` directly, including a saturating hostile depth.
    #[test]
    fn cached_bytes_match_the_max_stack_charge() {
        let depths = [0usize, 1, 8, 64, 10_000, usize::MAX / 2, usize::MAX];
        let positions = [
            0usize,
            1,
            32,
            BC_STACK_POSITION_LIMIT - 1,
            BC_STACK_POSITION_LIMIT,
        ];
        for max_stack in depths {
            let bytes = bytecode_frame_bytes(max_stack);
            for position in positions {
                assert_eq!(
                    charge_frame_position(position, max_stack),
                    charge_frame_of_bytes(position, bytes),
                    "max_stack {max_stack} position {position}"
                );
            }
        }
    }
}

/// Publish a bytecode-stack position into the Context mirror: one store.
///
/// Two callers use it. The JIT shims release a charge taken by
/// [`charge_bytecode_frame`] by restoring the position the caller had (GNU's
/// frame pop, `bc->fp = fp->saved_fp`, src/bytecode.c:892-900). The
/// interpreter driver `run_loop` publishes the ACTIVE frame's
/// `bytecode_position` field at every boundary that can run Lisp or native
/// code (poll, GC/quit safepoint, non-iterative call, signal/unwind,
/// watcher-driven store, debugger); between boundaries the field is
/// authoritative and the mirror may be one or more returns behind, which is
/// exactly GNU's `bc->fp` discipline (GNU updates `bc->fp` on entry/exit only).
#[inline(always)]
pub(crate) fn release_bytecode_frame(
    ctx: &mut crate::emacs_core::eval::Context,
    saved_position: usize,
) {
    ctx.bytecode_stack_position = saved_position;
}

/// Publish the active frame's position before a primitive that can re-enter
/// Lisp (buffer-change hooks, `word-boundary-function`, callbacks).
///
/// Outlined `#[cold] #[inline(never)]` on purpose: inlining this publish into
/// `run_loop`'s primitive arms moved the hot computed-goto dispatch's code
/// shape and cost inclist ~18% cycles at IDENTICAL instruction counts (the
/// peer-hold fix's conservative publish; lead #1590). The registration-time
/// [`crate::emacs_core::eval::PrimitiveReentry`] decision keeps the call off
/// every audited-pure primitive's path.
#[cold]
#[inline(never)]
fn publish_primitive_position(ctx: &mut crate::emacs_core::eval::Context, position: usize) {
    release_bytecode_frame(ctx, position);
}

impl<'a> crate::emacs_core::hook_runtime::HookRuntime for Vm<'a> {
    fn hook_context(&self) -> &crate::emacs_core::eval::Context {
        self.ctx
    }

    fn hook_context_mut(&mut self) -> &mut crate::emacs_core::eval::Context {
        self.ctx
    }

    fn call_hook_callable(
        &mut self,
        function: Value,
        args: &[Value],
        authorization: &crate::emacs_core::hook_runtime::HookWalkAuthorization<'_>,
    ) -> EvalResult {
        let _ = authorization;
        self.call_function_with_roots(function, args)
    }

    fn report_safe_hook_error(
        &mut self,
        hook_sym: SymId,
        function: Value,
        signal: &neovm_value::error::SignalData,
    ) -> EvalResult {
        crate::emacs_core::hook_runtime::HookRuntime::report_safe_hook_error(
            &mut *self.ctx,
            hook_sym,
            function,
            signal,
        )
    }

    fn remove_hook_function_after_error(&mut self, hook_sym: SymId, function: Value) -> EvalResult {
        crate::emacs_core::hook_runtime::HookRuntime::remove_hook_function_after_error(
            &mut *self.ctx,
            hook_sym,
            function,
        )
    }

    fn with_hook_root_scope<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        self.with_dynamic_vm_roots(|vm| f(vm))
    }

    fn push_hook_root(&mut self, value: Value) {
        self.push_dynamic_vm_root(value);
    }
}

/// Cached symbol ids for the arithmetic and comparison builtins the opcode
/// fast paths dispatch to. Fixed names, resolved once: the by-name path was a
/// global-interner lock and a string hash per arithmetic operation, and the
/// opcodes now hand `call_function_from_stack_args` a subr built from these.
static ADD1_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '1+'
static DIVIDE_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '/'
static GE_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '>='
static GT_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '>'
static LE_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '<='
static LT_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '<'
static MAX_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // 'max'
static MIN_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // 'min'
static MINUS_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '-'
static MODULO_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '%'
static NUMEQ_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '='
static APPLY_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // 'apply'

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// `apply` calls `Vm::call_apply_native` ran natively.
    pub(crate) static APPLY_NATIVE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Whether the last callee frame `call_apply_native` recorded read its
    /// arguments through a pointer (`BacktraceNative`) -- which must never
    /// name its Rust-local spread buffer.
    pub(crate) static APPLY_CALLEE_FRAME_BORROWS: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

/// Copied read observer for the re-homed eval test (C4/N2: the thread-local
/// counter stays private and only the value copies out).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn apply_native_calls_for_test() -> usize {
    APPLY_NATIVE_CALLS.with(|calls| calls.get())
}

/// Where a native callee's backtrace frame finds its arguments
/// ([`Vm::run_leaf_native_to_native`]).
#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CalleeFrameArgs {
    /// The words are the JIT caller's call-args slot, live for the whole
    /// call and until the caller leaf exits: the frame may record a pointer
    /// to them (`BacktraceNative`, GNU's `record_in_backtrace` shape).
    CallerSlot,
    /// The words are a Rust local of the pusher (`call_apply_native`'s
    /// spread), which a contained panic unwinding through the pusher frees
    /// while the frame survives as residue: the frame records a copy.
    Local,
}

/// Whether a genuine symbol call may bypass resolution and run builtin `id`.
/// Compiler overrides, redefinition and advice must still invalidate that call
/// fast path, as GNU's Bcall/Ffuncall does. Primitive opcodes never use this
/// predicate: GNU's dedicated bytecode cases call their primitives directly.
pub(crate) fn named_builtin_fast_path_allowed_in(
    ctx: &crate::emacs_core::eval::Context,
    id: SymId,
) -> bool {
    if ctx.compiler_function_overrides_active() {
        return false;
    }
    match ctx.obarray.symbol_function_id(id) {
        Some(val) => match val.kind() {
            ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
                val.as_subr_id() == Some(id)
            }
            ValueKind::Nil => true,
            _ => false,
        },
        None => true,
    }
}
static PLUS_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '+'
static SUB1_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '1-'
static TIMES_ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new(); // '*'

/// The three process-wide, env-derived settings every `Vm` copies in, read as
/// ONE cached unit.
///
/// Each used to be its own `OnceLock`, so every `Vm::from_context` paid three
/// initialized-flag branches and three acquire fences — and the JIT's generic
/// call shim builds a `Vm` per call, which put those reads on the
/// native->native seam. They all derive from environment variables read at
/// process start and none can change afterwards, so one cache serves all three
/// and a racing double read resolves to the same value.
#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
struct VmProcessKnobs {
    tier_policy: BytecodeTierPolicy,
    bcall_tier_skipped: bool,
    bcall_cache_forced: bool,
}

#[cfg(feature = "jit")]
impl VmProcessKnobs {
    #[inline(always)]
    #[doc(hidden)]
    pub fn get() -> Self {
        static KNOBS: std::sync::OnceLock<VmProcessKnobs> = std::sync::OnceLock::new();
        *KNOBS.get_or_init(|| Self {
            tier_policy: BytecodeTierPolicy::for_process(),
            bcall_tier_skipped: crate::emacs_core::jit::jit_bcall_tier_skipped(),
            bcall_cache_forced: crate::emacs_core::jit::jit_bcall_cache_forced(),
        })
    }
}

impl<'a> Vm<'a> {
    #[doc(hidden)]
    pub fn from_context(ctx: &'a mut crate::emacs_core::eval::Context) -> Self {
        #[cfg(feature = "jit")]
        let knobs = VmProcessKnobs::get();
        #[cfg(all(feature = "jit", any(test, feature = "test-support")))]
        let knobs = VmProcessKnobs {
            tier_policy: if crate::emacs_core::jit::jit_forced_off_for_test() {
                BytecodeTierPolicy::InterpreterOnly
            } else {
                knobs.tier_policy.with_test_feedback_override()
            },
            ..knobs
        };
        let sole_owner = ctx.obarray.sole_owner_registration().into_vm();
        #[cfg(feature = "jit")]
        let tier_policy = if ctx.legacy_jit_withdrawn() {
            if ctx.cached_nmjit_era.is_some()
                && !knobs.bcall_cache_forced
                && knobs.tier_policy != BytecodeTierPolicy::InterpreterOnly
                && super::super::eval::parallel_entry::owner_local::nmjit_enabled()
            {
                BytecodeTierPolicy::OpenEraNmjit
            } else {
                BytecodeTierPolicy::InterpreterOnly
            }
        } else {
            knobs.tier_policy
        };
        Self {
            ctx,
            sole_owner,
            recent_interpreter_call: RecentInterpreterCall::EMPTY,
            #[cfg(feature = "jit")]
            bytecode_tier_policy: tier_policy,
            #[cfg(feature = "jit")]
            bcall_tier_skipped: knobs.bcall_tier_skipped,
            #[cfg(feature = "jit")]
            bcall_cache_forced: knobs.bcall_cache_forced,
            owner: None,
            owner_attached: false,
            owner_dispatches: 0,
            owner_escaped_dispatches: 0,
            owner_last_escaped_dispatch: 0,
            owner_escapes: 0,
            owner_recent_call: None,
        }
    }

    /// A `Vm` for a parallel owner between tickets: [`Self::run_loop`] runs
    /// the owner monomorph of the driver with `owner` as its port
    /// (INTERPRETER-r0 step 1). The Context is the owner's, detached.
    #[doc(hidden)]
    pub(crate) fn for_owner(
        ctx: &'a mut crate::emacs_core::eval::Context,
        owner: &'a mut dyn super::owner_mode::OwnerVmPort,
    ) -> Self {
        let mut vm = Self::from_context(ctx);
        vm.owner = Some(owner);
        vm
    }

    /// Whether the next `run_loop` entry runs the owner monomorph: a port is
    /// installed and the owner is between tickets.
    /// Whether the installed owner port runs `nmjit` (INTERPRETER step (3)).
    #[cfg(feature = "jit")]
    #[inline(always)]
    fn owner_has_nmjit(&self) -> bool {
        self.owner.as_ref().is_some_and(|port| port.has_nmjit())
    }

    /// The owner port's compiled-loop call (INTERPRETER step (3) S3b).
    #[cfg(feature = "jit")]
    #[inline(never)]
    fn owner_try_nmjit(
        &mut self,
        callee: Value,
        args: &[Value],
    ) -> Option<Result<Value, neovm_value::tagged::gc::RendezvousError>> {
        let ctx: &crate::emacs_core::eval::Context = self.ctx;
        self.owner.as_mut()?.try_nmjit(ctx, callee, args)
    }

    #[inline(always)]
    fn owner_mode_active(&self) -> bool {
        self.owner.is_some() && !self.owner_attached
    }

    /// Owner mode, between tickets: a cons from the owner's allocation book,
    /// or `None` for the ticket path (ALLOCATION A1).
    #[inline(always)]
    fn owner_alloc_cons(&mut self, car: Value, cdr: Value) -> Option<Value> {
        self.owner.as_mut()?.alloc_cons(car, cdr)
    }

    /// Owner mode: take a ticket before a World arm (the serial path runs
    /// attached), carrying the values CARRIED holds outside the published
    /// operand prefix across the request. The owner stays detached until the
    /// grant, and a detached owner is collected against what its request
    /// published, so this is the same typed boundary as
    /// [`Self::owner_ticket_end`]: every begin site names what it holds
    /// (`EscapeRoots`, no fallback impl). Counted as an escape.
    #[cold]
    #[inline(never)]
    fn owner_ticket_begin_attributed<
        R: crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots + ?Sized,
    >(
        &mut self,
        carried: &R,
        attribution: crate::emacs_core::eval::parallel_entry::driver_core::EscapeAttribution,
        counts_as_retry: bool,
        dispatch_seq: u64,
    ) {
        // Idempotent: a path that took the ticket early (an allocating cold
        // arm before its nonlocal flow) is not counted or requested twice.
        if self.owner_attached {
            return;
        }
        self.owner_escapes += 1;
        if !counts_as_retry && dispatch_seq != 0 && self.owner_last_escaped_dispatch != dispatch_seq
        {
            self.owner_escaped_dispatches += 1;
            self.owner_last_escaped_dispatch = dispatch_seq;
        }
        if let Some(port) = &mut self.owner {
            let mut values = Vec::new();
            carried.escape_roots(&mut values);
            port.ticket_begin(self.ctx, &values, attribution);
            self.owner_attached = true;
        }
    }

    #[cold]
    #[inline(never)]
    fn owner_ticket_begin<
        R: crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots + ?Sized,
    >(
        &mut self,
        carried: &R,
        dispatch_seq: u64,
    ) {
        use crate::emacs_core::eval::parallel_entry::driver_core::{
            EscapeAttribution, TicketEscapeClass,
        };
        self.owner_ticket_begin_attributed(
            carried,
            EscapeAttribution::per_op(TicketEscapeClass::OtherWorld),
            false,
            dispatch_seq,
        );
    }

    /// Cold-admission warm ticket that retries the same `Op::Call` right after
    /// returning to owner mode: counted as an escape, without subtracting the
    /// retried opcode from `owner_local_dispatches`.
    #[cold]
    #[inline(never)]
    fn owner_ticket_begin_retry<
        R: crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots + ?Sized,
    >(
        &mut self,
        carried: &R,
    ) {
        use crate::emacs_core::eval::parallel_entry::driver_core::{
            EscapeAttribution, TicketEscapeClass,
        };
        self.owner_ticket_begin_attributed(
            carried,
            EscapeAttribution::per_op(TicketEscapeClass::OtherWorld),
            true,
            0,
        );
    }

    #[cold]
    #[inline(never)]
    fn owner_ticket_begin_for_op<
        R: crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots + ?Sized,
    >(
        &mut self,
        carried: &R,
        op: Option<&Op>,
        constants: &[Value],
        dispatch_seq: u64,
    ) {
        use crate::emacs_core::eval::parallel_entry::driver_core::{
            EscapeAttribution, TicketEscapeClass,
        };
        use crate::emacs_core::eval::parallel_entry::escape_class::classify_opcode_escape;
        let class = op.map_or(TicketEscapeClass::OtherWorld, |op| {
            classify_opcode_escape(op, constants)
        });
        self.owner_ticket_begin_attributed(
            carried,
            EscapeAttribution::per_op(class),
            false,
            dispatch_seq,
        );
    }

    #[cold]
    #[inline(never)]
    fn owner_attribute_call_escape(
        &mut self,
        func_val: Value,
        escape: crate::emacs_core::bytecode::owner_mode::CallEscape,
    ) {
        use crate::emacs_core::eval::parallel_entry::escape_class::classify_callee_escape;
        let attribution = classify_callee_escape(self.ctx, func_val, Some(escape));
        if let Some(port) = &mut self.owner {
            port.set_active_escape_attribution(attribution);
        }
    }

    /// Owner mode: give the ticket back after the arm, carrying the values
    /// RESULT holds outside the Context (`EscapeRoots`: no fallback impl, so
    /// a ticketed arm with a new result type does not compile until it says
    /// what it roots). A detached owner is collected against what its
    /// give-back published; a value held only in a Rust local across it is
    /// swept. `Err` is a detach refusal and ends the run as a signal.
    #[cold]
    #[inline(never)]
    fn owner_ticket_end<
        R: crate::emacs_core::eval::parallel_entry::owner_local::EscapeRoots + ?Sized,
    >(
        &mut self,
        result: &R,
    ) -> Result<(), Flow> {
        match &mut self.owner {
            Some(port) => {
                let mut carried = Vec::new();
                result.escape_roots(&mut carried);
                let ended = port.ticket_end(self.ctx, &carried);
                // A refused detach leaves the owner attached; the run then
                // ends through the returned `Flow` with the ticket held.
                if ended.is_ok() {
                    self.owner_attached = false;
                }
                ended
            }
            None => Ok(()),
        }
    }

    /// [`Self::owner_ticket_end`] where the driver cannot carry a `Flow`
    /// (resuming inside this driver after nonlocal flow). A detach refusal
    /// there is a protocol fault: fail closed.
    #[cold]
    #[inline(never)]
    fn owner_ticket_end_or_abort(&mut self) {
        // Resuming nonlocal flow: every value is on the published operand
        // stack or pinned by its Flow in the Context; nothing in a local.
        if let Err(flow) = self.owner_ticket_end(&()) {
            panic!(
                "neovm internal error: owner-mode ticket could not be given back while \
                 resuming nonlocal flow: {flow:?}"
            );
        }
    }

    /// Owner mode poll slow path (cursor and frame record already written
    /// back): park for the stop, deliver a pending interrupt.
    #[cold]
    #[inline(never)]
    fn owner_stop_or_interrupt(
        &mut self,
        cause: super::owner_mode::OwnerPollCause,
    ) -> Result<(), Flow> {
        match &mut self.owner {
            Some(port) => {
                let outcome = port.stop_or_interrupt(self.ctx, cause);
                if outcome.is_err() {
                    // The delivered signal left the owner attached (the
                    // port's contract): the run ends through nonlocal flow.
                    self.owner_attached = true;
                }
                outcome
            }
            None => Ok(()),
        }
    }

    #[cold]
    #[inline(never)]
    fn owner_note_call_escape(
        &mut self,
        escape: crate::emacs_core::bytecode::owner_mode::CallEscape,
    ) {
        if let Some(port) = &mut self.owner {
            port.note_call_escape(escape);
        }
    }

    /// Flush the owner-mode counters to the port (once per `run_loop`).
    #[inline(never)]
    fn owner_flush_counters(&mut self) {
        let dispatches = std::mem::take(&mut self.owner_dispatches);
        let escaped_dispatches = std::mem::take(&mut self.owner_escaped_dispatches);
        self.owner_last_escaped_dispatch = 0;
        let escapes = std::mem::take(&mut self.owner_escapes);
        debug_assert!(
            escaped_dispatches <= dispatches,
            "owner_escaped_dispatches ({escaped_dispatches}) exceeded owner_dispatches ({dispatches})"
        );
        let turn_free = dispatches
            .checked_sub(escaped_dispatches)
            .expect("owner_escaped_dispatches exceeded owner_dispatches");
        if let Some(port) = &mut self.owner {
            port.note_run(turn_free, escapes);
        }
    }

    /// Owner mode: the serial `Bcall` under the ticket. GNU's depth charge,
    /// then the generic stack-call path with the World at hand (its symbol
    /// caches and admission cells may be written: the owner is attached).
    #[cold]
    #[inline(never)]
    fn owner_serial_stack_call(
        &mut self,
        func_val: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        self.with_bytecode_call_depth(|vm| {
            /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
            unsafe { vm.call_function_from_stack_args(func_val, args_start, nargs, true) }
        })
    }

    /// Owner mode: the arm of a resolved builtin the owner may run without a
    /// ticket, or why the call takes the ticket path: a wrong arity is the
    /// serial signal under a ticket (`WrongNargs`, with the exact backtrace),
    /// a subr without a catalog arm is `NotByteCode` (items 2 and 2b).
    ///
    /// A cached `Primitive` plan for FUNC_VAL (same arity, same canonical
    /// clock) answers without the arity check or the port's catalog lookup;
    /// a computed arm is cached for a bare-symbol designator (S2b).
    ///
    /// STAMP is the clock and admission generation `owner_resolve_call_target`
    /// read BEFORE it read the cell CALLEE came from. Neither is reloaded here:
    /// a redefinition landing between that read and this arm would otherwise
    /// record the old CALLEE under the newer clock, and every later call would
    /// hit the stale plan (lead #19379 review F1).
    #[inline(never)]
    fn owner_primitive_arm(
        &mut self,
        func_val: Value,
        callee: ResolvedBuiltinCallee,
        nargs: usize,
        stamp: OwnerPlanStamp,
    ) -> Result<
        crate::emacs_core::eval::parallel_exec::fixnum_kernel::PrimitiveArm,
        crate::emacs_core::bytecode::owner_mode::CallEscape,
    > {
        use crate::emacs_core::bytecode::owner_mode::CallEscape;
        #[cfg(test)]
        self.owner_redefine_between_resolve_and_arm_for_test();
        if let Some(entry) = self.owner_recent_call
            && let OwnerCallPlan::Primitive { arm, .. } = entry.plan
            && entry.matches(func_val, nargs, stamp)
        {
            return Ok(arm);
        }
        let (sym, function, min_args, max_args) = callee.dispatch_parts();
        if function.is_none() {
            return Err(CallEscape::NotByteCode);
        }
        if nargs < min_args as usize || max_args.is_some_and(|max| nargs > max as usize) {
            return Err(CallEscape::WrongNargs);
        }
        let arm = self
            .owner
            .as_mut()
            .and_then(|port| port.primitive_arm(sym))
            .ok_or(CallEscape::NotByteCode)?;
        self.owner_remember_call(
            func_val,
            nargs,
            stamp,
            OwnerCallPlan::Primitive { callee, arm },
        );
        Ok(arm)
    }

    /// Test hook for the F1 row: on the next owner primitive arm, redefine
    /// TARGET's function cell to SOURCE's, exactly between the resolution's
    /// cell read and the arm. It stands in for another holder's ticketed
    /// `fset` (Main, or another owner under its ticket) landing in that
    /// window; it is not a write this owner could make between its tickets.
    #[cfg(test)]
    fn owner_redefine_between_resolve_and_arm_for_test(&mut self) {
        let armed = OWNER_ARM_REDEFINE_FOR_TEST
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((target, source)) = armed {
            let value = self
                .ctx
                .obarray
                .symbol_function_id(source)
                .expect("the F1 row's source symbol has a function");
            self.ctx
                .obarray
                .with_function_write(|obarray| obarray.set_symbol_function_id(target, value));
        }
    }

    /// Record an owner call plan for a bare-symbol designator (S2b). Any other
    /// designator is a heap value the `Vm` does not root, so it is not kept.
    #[inline(always)]
    fn owner_remember_call(
        &mut self,
        designator: Value,
        nargs: usize,
        stamp: OwnerPlanStamp,
        plan: OwnerCallPlan,
    ) {
        if designator.as_bare_symbol_id().is_none() {
            return;
        }
        let Ok(nargs) = u16::try_from(nargs) else {
            return;
        };
        self.owner_recent_call = Some(OwnerRecentCall {
            stamp,
            designator,
            plan,
            nargs,
        });
    }

    /// Owner mode: resolve a `Call` designator without writing any shared
    /// state. An admitted byte-code callee (its iterative admission already
    /// known, every opcode in the owner-local set) is an `Interpreter` plan,
    /// installed live as Main does; a subr is `Builtin`; everything else is
    /// `Generic` with the reason, and runs under a ticket.
    ///
    /// Also returns the [`OwnerPlanStamp`] read BEFORE the cell: the one stamp
    /// any plan built from this resolution (here, or in `owner_primitive_arm`)
    /// may be recorded under.
    #[inline(never)]
    fn owner_resolve_call_target(
        &mut self,
        func_val: Value,
        nargs: usize,
    ) -> (
        ResolvedStackCallTarget,
        Option<crate::emacs_core::bytecode::owner_mode::CallEscape>,
        OwnerPlanStamp,
    ) {
        // The stamp is read BEFORE the function cell is read, and every plan
        // is recorded under THAT stamp (see `canonical_function_epoch`).
        let stamp = OwnerPlanStamp {
            function_epoch: self.ctx.obarray.canonical_function_epoch(),
            admission: crate::emacs_core::eval::parallel_exec::owner_ports::owner_admission_policy(
            )
            .get(),
        };
        if let Some(entry) = self.owner_recent_call
            && entry.matches(func_val, nargs, stamp)
        {
            return match entry.plan {
                OwnerCallPlan::Interpreter(call) => {
                    (ResolvedStackCallTarget::Interpreter { call }, None, stamp)
                }
                OwnerCallPlan::Primitive { callee, .. } => {
                    (ResolvedStackCallTarget::Builtin { callee }, None, stamp)
                }
            };
        }
        let (target, escape) = self.owner_resolve_call_target_uncached(func_val, nargs);
        if let (ResolvedStackCallTarget::Interpreter { call }, None) = (target, escape) {
            self.owner_remember_call(func_val, nargs, stamp, OwnerCallPlan::Interpreter(call));
        }
        (target, escape, stamp)
    }

    /// [`Self::owner_resolve_call_target`] without the call cache.
    #[inline(never)]
    fn owner_resolve_call_target_uncached(
        &mut self,
        func_val: Value,
        nargs: usize,
    ) -> (
        ResolvedStackCallTarget,
        Option<crate::emacs_core::bytecode::owner_mode::CallEscape>,
    ) {
        #[cfg(test)]
        OWNER_UNCACHED_RESOLUTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        use crate::emacs_core::bytecode::owner_mode::CallEscape;
        let builtin = |value: Value| match ResolvedBuiltinCallee::from_subr_value(value) {
            Some(callee) => (ResolvedStackCallTarget::Builtin { callee }, None),
            None => (
                ResolvedStackCallTarget::Generic,
                Some(CallEscape::NotByteCode),
            ),
        };
        match func_val.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => self.owner_bytecode_call_target(
                ResolvedByteCodeCallee::from_direct_value(func_val),
                nargs,
            ),
            ValueKind::Symbol(sym_id) => {
                if self.ctx.compiler_function_overrides_active() {
                    return (
                        ResolvedStackCallTarget::Generic,
                        Some(CallEscape::CompilerOverrides),
                    );
                }
                // PARALLEL-IN-HOSTED-r6 §7 A1: detached owner-mode call
                // resolution MUST read `LispSymbol::function` atomically
                // (`Acquire`), pairing with every writer's `Release` store.
                match self.ctx.obarray.symbol_function_id_atomic(sym_id) {
                    Some(cell) => match ResolvedByteCodeCallee::from_live_function_cell(cell) {
                        Some(callee) => self.owner_bytecode_call_target(callee, nargs),
                        None => builtin(cell),
                    },
                    None => match ResolvedBuiltinCallee::from_static_symbol(sym_id) {
                        Some(callee) => (ResolvedStackCallTarget::Builtin { callee }, None),
                        None => (
                            ResolvedStackCallTarget::Generic,
                            Some(CallEscape::NotByteCode),
                        ),
                    },
                }
            }
            ValueKind::Veclike(VecLikeType::Subr) | ValueKind::Subr(_) => builtin(func_val),
            _ => (
                ResolvedStackCallTarget::Generic,
                Some(CallEscape::NotByteCode),
            ),
        }
    }

    /// Owner mode, under a ticket: initialize the lazy iterative-admission
    /// cell of the byte-code function `func_val` designates (the serial
    /// probe that writes shared function state), so the next classification
    /// between tickets reads a warm cell.
    #[cold]
    #[inline(never)]
    fn owner_warm_callee(&mut self, func_val: Value, nargs: usize) {
        let callee = match func_val.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => Some(func_val),
            ValueKind::Symbol(sym_id) => self
                .ctx
                .obarray
                .symbol_function_id(sym_id)
                .filter(|cell| cell.veclike_type() == Some(VecLikeType::ByteCode)),
            _ => None,
        };
        if let Some(code) = callee.and_then(|value| value.bytecode_data_if_materialized()) {
            // The iterative cell first: its probe decodes, and the owner memo
            // summarizes the decoded instructions.
            if self.can_enter_interpreter_frame_iteratively(code, nargs)
                && let Some(port) = &mut self.owner
            {
                port.warm_callee(code);
            }
        }
    }

    fn owner_bytecode_call_target(
        &mut self,
        callee: ResolvedByteCodeCallee,
        nargs: usize,
    ) -> (
        ResolvedStackCallTarget,
        Option<crate::emacs_core::bytecode::owner_mode::CallEscape>,
    ) {
        use crate::emacs_core::bytecode::owner_mode::CallEscape;
        let Some(code) = callee.value().bytecode_data_if_materialized() else {
            return (
                ResolvedStackCallTarget::Generic,
                Some(CallEscape::NotMaterialized),
            );
        };
        match Self::iterative_admission_if_known(code, nargs) {
            None => (
                ResolvedStackCallTarget::Generic,
                Some(CallEscape::ColdAdmission),
            ),
            Some(false) => (
                ResolvedStackCallTarget::Generic,
                Some(CallEscape::Ineligible),
            ),
            Some(true) => {
                use crate::emacs_core::eval::parallel_exec::owner_ports::CalleeAdmission;
                match self.owner.as_mut().map(|port| port.admits_callee(code)) {
                    Some(CalleeAdmission::Admitted) => (
                        ResolvedStackCallTarget::Interpreter {
                            call: PreparedInterpreterCall::new(callee, code),
                        },
                        None,
                    ),
                    Some(CalleeAdmission::Cold) => (
                        ResolvedStackCallTarget::Generic,
                        Some(CallEscape::ColdAdmission),
                    ),
                    Some(CalleeAdmission::Refused) | None => (
                        ResolvedStackCallTarget::Generic,
                        Some(CallEscape::Ineligible),
                    ),
                }
            }
        }
    }

    // Group-1 drivers compile with feature = "test-support" and cfg(test) off.
    // Crate-private, so the wider cfg is not a public test-support surface.
    #[cfg(all(any(test, feature = "test-support"), feature = "jit"))]
    #[doc(hidden)]
    pub(crate) fn force_interpreter_only_for_test(&mut self) {
        self.bytecode_tier_policy = BytecodeTierPolicy::InterpreterOnly;
    }

    /// Truncate the bytecode operand stack to `len` — used by the JIT call shim
    /// to remove the arguments it pushed onto `bc_buf` for the fast call path,
    /// on every exit (success or signal), keeping the push/truncate symmetric.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn bc_buf_truncate(&mut self, len: usize) {
        self.ctx.bc_buf.truncate(len);
    }

    /// Set the current depth and max_depth (inherited from the Context).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_depth(&mut self, depth: usize, max_depth: usize) {
        self.ctx.depth = depth;
        self.ctx.max_depth = max_depth;
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn with_dynamic_vm_roots<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let scope = self.ctx.save_vm_roots();
        let result = f(self);
        self.ctx.restore_vm_roots(scope);
        result
    }

    #[doc(hidden)]
    pub fn with_bytecode_call_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, Flow>,
    ) -> Result<T, Flow> {
        if let Err(flow) = self.enter_published_bytecode_call_depth() {
            return Err(Self::reject_bytecode_call(f, flow));
        }
        let result = f(self);
        self.leave_bytecode_call_depth();
        result
    }

    /// Drop the uncalled closure after rejected-depth callbacks have finished.
    /// Keep its owned argument cleanup out of the interpreter's normal paths;
    /// successful calls retain the original closure and depth-check code.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn reject_bytecode_call<T>(
        f: impl FnOnce(&mut Self) -> Result<T, Flow>,
        flow: Flow,
    ) -> Flow {
        drop(f);
        flow
    }

    /// Check already-counted depth with the caller's operands published.
    /// Keep rejected-call dispatch and depth retirement inside this cold
    /// boundary; floor-raised success remains counted for the normal exit.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn bytecode_depth_exceeded_published(&mut self) -> Result<(), Flow> {
        match self.check_bytecode_call_depth() {
            Ok(()) => Ok(()),
            Err(overflow) => {
                let flow = overflow.into_flow_for_context(self.ctx);
                Err(self.ctx.finish_lisp_depth_overflow(flow))
            }
        }
    }

    /// Finish a cached driver's confirmed depth rejection with its cursor live.
    /// Consume publication before callback Lisp, dispatch at counted depth,
    /// and retire the rejected call exactly once. Accepted floor raises keep
    /// the original cursor in the driver and never cross this boundary.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    fn finish_live_bytecode_depth_overflow(
        &mut self,
        cursor: RunLoopCursor,
        overflow: BytecodeDepthOverflow,
    ) -> (Flow, PublishedSolePhase) {
        // SAFETY: `cursor` was acquired from `self` and `self.ctx.bc_buf` was not reallocated.
        let published = unsafe { cursor.publish(self) };
        let flow = overflow.into_flow_for_context(self.ctx);
        let flow = self.ctx.finish_lisp_depth_overflow(flow);
        (flow, published)
    }

    /// Enter a bytecode call whose caller has already published its operands.
    #[inline(always)]
    #[doc(hidden)]
    pub fn enter_published_bytecode_call_depth(&mut self) -> Result<(), Flow> {
        self.ctx.depth += 1;
        if self.ctx.depth > self.ctx.max_depth {
            // Cold: floor raising, error construction, dispatch and rejected
            // depth retirement stay outside the shallow call's live ranges.
            self.bytecode_depth_exceeded_published()?;
        }
        Ok(())
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn leave_bytecode_call_depth(&mut self) {
        debug_assert!(self.ctx.depth > 0);
        self.ctx.depth -= 1;
    }

    /// Cold arm of [`Vm::with_bytecode_call_depth`]: GNU raises the effective
    /// floor to 100 before signaling, so a pathologically small
    /// max-lisp-eval-depth still leaves room to run the error handler.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn bytecode_depth_exceeded(&mut self) -> Result<(), Flow> {
        self.check_bytecode_call_depth()
            .map_err(|overflow| overflow.into_flow_for_context(self.ctx))
    }

    /// The cached driver keeps its cursor live through this scalar check.
    /// Allocate the signal only after confirmed rejection publishes that cursor.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    fn check_live_bytecode_call_depth(&mut self) -> Result<(), BytecodeDepthOverflow> {
        self.check_bytecode_call_depth()
    }

    #[inline(always)]
    #[doc(hidden)]
    fn check_bytecode_call_depth(&mut self) -> Result<(), BytecodeDepthOverflow> {
        if self.ctx.max_depth < 100 {
            self.ctx.max_depth = 100;
        }
        if self.ctx.depth > self.ctx.max_depth {
            // GNU raises a `max-lisp-eval-depth` below 100 before signalling
            // (`src/eval.c:2604-2608`) and writes the `DEFVAR_INT` cell, so
            // Lisp observes 100 after the failed nesting attempt. The cached
            // `max_depth` above is clamped to 100 on every sync and cannot
            // answer whether the variable is still lower, so the helper reads
            // the binding itself.
            self.ctx.raise_lisp_eval_depth_floor();
            return Err(BytecodeDepthOverflow::Confirmed);
        }
        Ok(())
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn with_vm_root_scope<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let scope = self.ctx.save_vm_roots();
        let result = f(self);
        self.ctx.restore_vm_roots(scope);
        result
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn push_dynamic_vm_root(&mut self, value: Value) {
        self.ctx.push_vm_frame_root(value);
    }

    /// Run an op GNU's `exec_byte_code` keeps only for old or malformed
    /// bytecode, on the published stack of the frame at FRAME_BASE: an
    /// obsolete opcode (src/bytecode.c:960-1042) or a byte with no opcode
    /// (`insn_default`, bytecode.c:1687-1693).
    ///
    /// An obsolete opcode's operands stay on the stack while its C body
    /// runs, so they stay rooted; its result then replaces them, which never
    /// grows the stack.  BINDS is the frame's binding marks: 0220 leaves the
    /// `standard-output` binding to the frame and 0221 unbinds it.
    #[cold]
    #[inline(never)]
    fn exec_retired_op(&mut self, op: Op, frame_base: usize, binds: &mut BindStack) -> EvalResult {
        let op = match op {
            Op::Obsolete(op) => op,
            Op::InvalidOpcode {
                opcode,
                byte_offset,
            } => return Err(invalid_opcode_flow(opcode, byte_offset)),
            // `run_loop` sends only the two ops above here.
            _ => return Err(invalid_bytecode_flow()),
        };
        let count = op.operands();
        let Some(start) = self
            .ctx
            .bc_buf
            .len()
            .checked_sub(count)
            .filter(|start| *start >= frame_base)
        else {
            return Err(invalid_bytecode_flow());
        };
        let mut operands = [Value::NIL; 3];
        operands[..count].copy_from_slice(&self.ctx.bc_buf[start..]);
        let result = match op {
            // TOP = internal_catch (TOP, eval_sub, v1)
            ObsoleteOp::Catch => {
                let [tag, body, _] = operands;
                self.ctx.internal_catch(tag, |ctx| ctx.eval_sub(body))?
            }
            // TOP = internal_lisp_condition_case (TOP, body, handlers)
            ObsoleteOp::ConditionCase => {
                let [var, body, handlers] = operands;
                self.ctx.internal_lisp_condition_case(var, body, handlers)?
            }
            // temp_output_buffer_setup (SSDATA (TOP)); TOP = Vstandard_output.
            // The one binding it leaves is the frame's.
            ObsoleteOp::TempOutputBufferSetup => {
                let bind_depth = self.ctx.specpdl.len();
                let buffer = self.ctx.temp_output_buffer_setup(operands[0])?;
                binds.push(bind_depth);
                buffer
            }
            // temp_output_buffer_show (TOP); TOP = v1;
            // unbind_to (SPECPDL_INDEX () - 1, Qnil): the binding 0220 left,
            // through the frame's checked mark as Bunbind does.
            ObsoleteOp::TempOutputBufferShow => {
                self.ctx.temp_output_buffer_show(operands[0])?;
                let target = binds.consume(1, self.ctx.specpdl.len());
                self.unbind_frame_target(target)?;
                operands[1]
            }
        };
        self.ctx.bc_buf.truncate(start);
        self.ctx.bc_buf.push(result);
        Ok(Value::NIL)
    }

    /// Bunbind's tail (GNU bytecode.c:843-851): unwind to the frame-owned
    /// mark `BindStack::consume` selected. Bunbind0 unwinds nothing, and a
    /// count the frame does not own signals Invalid byte-code instead of
    /// unwinding the caller's bindings.
    #[inline(always)]
    #[doc(hidden)]
    fn unbind_frame_target(
        &mut self,
        target: Result<Option<frame_bindings::FrameUnbindTarget>, frame_bindings::FrameUnbindError>,
    ) -> EvalResult {
        match target {
            Ok(Some(target)) => self
                .ctx
                .unbind_to_with_result(target.depth(), Ok(Value::NIL)),
            Ok(None) => Ok(Value::NIL),
            Err(_) => Err(invalid_bytecode_flow()),
        }
    }

    #[doc(hidden)]
    pub fn cleanup_bytecode_frame(
        &mut self,
        result: EvalResult,
        condition_stack_base: usize,
        specpdl_base: usize,
        frame_base: usize,
    ) -> EvalResult {
        self.cleanup_bytecode_frame_with_root::<ContextBytecodeFrameRoot>(
            result,
            condition_stack_base,
            specpdl_base,
            frame_base,
        )
    }

    #[doc(hidden)]
    pub fn cleanup_iterative_bytecode_frame(
        &mut self,
        result: EvalResult,
        condition_stack_base: usize,
        specpdl_base: usize,
        frame_base: usize,
    ) -> EvalResult {
        self.cleanup_bytecode_frame_with_root::<ConsumedCallOperandFrameRoot>(
            result,
            condition_stack_base,
            specpdl_base,
            frame_base,
        )
    }

    #[doc(hidden)]
    fn cleanup_bytecode_frame_with_root<Root: BytecodeFrameRootStorage>(
        &mut self,
        result: EvalResult,
        condition_stack_base: usize,
        specpdl_base: usize,
        frame_base: usize,
    ) -> EvalResult {
        #[cfg(test)]
        GENERIC_BYTECODE_CLEANUP_COUNT.with(|count| count.set(count.get() + 1));

        // GNU bytecode.c keeps a bytecode return value in `TOP` while unwinding
        // back to the caller. Neomacs uses recursive Rust frames, so the result
        // must be rooted only while this frame runs an operation that can GC.
        //
        // Dropping this frame's condition handlers is one such teardown step but
        // cannot GC: truncate_condition_stack is a plain Vec truncate over
        // ConditionFrame (no Drop), so run it unconditionally first, outside any
        // root scope.
        self.ctx.truncate_condition_stack(condition_stack_base);
        // unbind_to (unwind-protect bodies / binding restores) is then the ONLY
        // remaining step that can GC; bc_buf.truncate and release of either
        // root-storage kind merely drop Copy stack slots and hit no safe point.
        // When the frame left no
        // dynamic binds (the common lexical case — args and locals live on the
        // operand stack, not specpdl; a backtrace frame from the caller sits
        // below this frame's specpdl_base), unbind_to would only re-run its
        // fixed profiler_poll / quit-flag preamble over an empty span, nothing
        // can GC, and rooting the result is pure overhead. The result is
        // returned un-rooted in both paths (the caller re-roots it), so skipping
        // the root keeps the same post-return contract.
        if self.ctx.specpdl.len() == specpdl_base {
            self.ctx.bc_buf.truncate(frame_base);
            Root::release(self.ctx);
            return result;
        }
        // Closure fast path: an env=Some frame's sole outstanding entry is
        // its own prologue LexicalEnv save. Popping it is unbind_to's exact
        // restore — a pure `ctx.lexenv = old` assignment (no GC, no watchers,
        // no allocation; see the SpecBinding::LexicalEnv arm of
        // unbind_to_result) — so the result needs no rooting here either.
        // Every closure call (mapcar lambdas and friends) returns through
        // this instead of the save-roots/unbind/restore machinery.
        if self.ctx.specpdl.len() == specpdl_base + 1
            && matches!(
                self.ctx.specpdl.last(),
                Some(crate::emacs_core::eval::SpecBinding::LexicalEnv { .. })
            )
        {
            if let Some(crate::emacs_core::eval::SpecBinding::LexicalEnv { old_lexenv }) =
                self.ctx.specpdl.pop()
            {
                self.ctx.lexenv = old_lexenv;
            }
            self.ctx.bc_buf.truncate(frame_base);
            Root::release(self.ctx);
            return result;
        }
        let result = self.ctx.unbind_to_with_result(specpdl_base, result);
        self.ctx.bc_buf.truncate(frame_base);
        Root::release(self.ctx);
        result
    }

    /// Rewrite a cursor that a callee truncated below `frame_base`.
    ///
    /// The missing slots were initialized before the truncate, and the frame
    /// reservation kept `bc_buf` capacity at least that large, so filling them
    /// with nil is in-bounds. The values themselves are gone; the fill only
    /// stops `depth!` from wrapping on the next fetch.
    #[cold]
    #[inline(never)]
    fn pad_bytecode_frame_base(&mut self, cursor: &mut StackCursor, frame_base: usize) {
        if self.ctx.bc_buf.capacity() < frame_base {
            return;
        }
        while cursor.len_slots() < frame_base {
            // SAFETY: capacity >= frame_base > len, and every index below
            // frame_base was initialized before the underflow. Value is Copy.
            unsafe { cursor.push_unchecked(Value::NIL) };
        }
    }

    /// Drop this frame's handlers so an underflow backstop cannot resume
    /// inside the frame whose prefix was just padded with nil.
    ///
    /// Each [`Handler::Condition`] owns one condition frame. The count is
    /// taken from the live stack, not from the frame cleanup word: the
    /// driver's entry frame stores a placeholder base of 0, and truncating
    /// to that base would drop every outer catch and condition-case.
    #[cold]
    #[inline(never)]
    fn drop_underflowed_frame_handlers(&mut self, aux_stack: &mut InterpreterFrameAuxStack) {
        let owned = aux_stack.current_mut().handlers.len();
        let len = self.ctx.condition_stack_len();
        debug_assert!(
            owned <= len,
            "each Handler::Condition owns one condition frame"
        );
        self.ctx.truncate_condition_stack(len.saturating_sub(owned));
        aux_stack.current_mut().handlers.clear();
    }

    #[doc(hidden)]
    pub fn with_frame_roots<T>(
        &mut self,
        _func: &ByteCodeFunction,
        extra: &[Value],
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        self.with_dynamic_vm_roots(|vm| {
            // The active bytecode frame already roots its constants for the
            // whole invocation; only transient values removed from bc_buf need
            // an explicit root while a nested call can GC.
            for value in extra.iter().copied() {
                vm.ctx.push_vm_frame_root(value);
            }
            f(vm)
        })
    }

    #[doc(hidden)]
    pub fn with_frame_arg_roots<A, T>(
        &mut self,
        func: &ByteCodeFunction,
        args: A,
        f: impl FnOnce(&mut Self, A) -> T,
    ) -> T
    where
        A: AsRef<[Value]>,
    {
        self.with_frame_roots(func, &[], |vm| {
            for value in args.as_ref().iter().copied() {
                vm.ctx.push_vm_frame_root(value);
            }
            f(vm, args)
        })
    }

    #[doc(hidden)]
    pub fn with_frame_call_roots<A, T>(
        &mut self,
        func: &ByteCodeFunction,
        function: Value,
        args: A,
        f: impl FnOnce(&mut Self, A) -> T,
    ) -> T
    where
        A: AsRef<[Value]>,
    {
        self.with_frame_roots(func, &[], |vm| {
            vm.ctx.push_vm_frame_root(function);
            for value in args.as_ref().iter().copied() {
                vm.ctx.push_vm_frame_root(value);
            }
            f(vm, args)
        })
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn with_macro_expansion_scope(
        &mut self,
        f: impl FnOnce(&mut Self) -> EvalResult,
    ) -> EvalResult {
        let state = self.ctx.begin_macro_expansion_scope()?;
        let result = f(self);
        self.ctx.finish_macro_expansion_scope(state, result)
    }

    #[doc(hidden)]
    pub fn collect_flow_roots(flow: &Flow, out: &mut Vec<Value>) {
        match flow.kind() {
            FlowRef::Signal(sig) => Self::collect_signal_roots(sig, out),
            FlowRef::Throw(thrown) => {
                out.push(thrown.tag);
                out.push(thrown.value);
            }
            FlowRef::ThreadBlocked(blocked) => {
                out.push(blocked.blocker);
                out.push(blocked.remaining_forms);
            }
            // Carries only an exit code and a restart flag: no Lisp values to
            // keep alive.
            FlowRef::Shutdown(_) => {}
        }
    }

    fn collect_signal_roots(sig: &neovm_value::error::SignalData, out: &mut Vec<Value>) {
        out.push(Value::from_sym_id(sig.symbol));
        out.extend(sig.data.iter().copied());
        if let Some(raw) = sig.raw_data {
            out.push(raw);
        }
    }

    /// Execute a bytecode function with given arguments.
    #[doc(hidden)]
    pub fn execute(&mut self, func: &ByteCodeFunction, args: Vec<Value>) -> EvalResult {
        // Suite chunks are often hand-assembled and passed here directly,
        // bypassing `Value::make_bytecode`'s test-only sealing; normalize a
        // clone so they may enter the unchecked-fetch driver. Production
        // sealing remains exclusive to the decode installers.
        #[cfg(test)]
        if !func.executes_sealed_ops() {
            let mut sealed = func.clone();
            sealed.seal_hand_assembled_ops_for_test();
            return self.execute_with_func_value(&sealed, args, Value::NIL);
        }
        self.execute_with_func_value(func, args, Value::NIL)
    }

    /// Execute a bytecode function, passing through the original function
    /// value for use in `wrong-number-of-arguments` error reporting.
    ///
    /// Owned-args wrapper over [`Vm::execute_from_stack_args`]: pushes the
    /// args onto the GC-traced `bc_buf` tail (rooting them for the whole
    /// call) and truncates back on every exit, preserving the JIT call
    /// shim's push/truncate symmetry. The hot bytecode→bytecode path skips
    /// this wrapper entirely — its args already live on `bc_buf`.
    #[inline(never)]
    #[doc(hidden)]
    pub fn execute_with_func_value(
        &mut self,
        func: &ByteCodeFunction,
        args: impl Into<LispArgVec>,
        func_value: Value,
    ) -> EvalResult {
        let args = args.into();
        let args_start = self.ctx.bc_buf.len();
        self.ctx.bc_buf.extend_from_slice(&args);
        let result = self.execute_from_stack_args(func, args_start, args.len(), func_value);
        self.ctx.bc_buf.truncate(args_start);
        result
    }

    /// Execute a bytecode function whose arguments live on `bc_buf` at
    /// `[args_start, args_start + nargs)` — the hot entry for
    /// bytecode→bytecode calls (the caller's `Op::Call` already left the
    /// args there; no `LispArgVec`, no per-arg rooting).
    ///
    /// Root the executing function across nested calls that can GC. A heap
    /// func_value is the frame-held function object (GNU fp->fun,
    /// bytecode.c setup_frame): run_frame's own BcFrame { base, fun } push
    /// — visited by trace_roots — is the sole root, transitively marking
    /// the constants vector (the GC traces ByteCodeObj.data.constants, and
    /// post-publish bytecode is immutable). Every caller derives `func` by
    /// dereferencing this same ByteCode object, so no separate per-call
    /// root scope is needed at all.
    ///
    /// WINDOW INVARIANT (load-bearing): nothing between this function's
    /// entry and run_frame's bc_frames.push may allocate a Lisp object or
    /// hit a GC safe point — today that window is only the stacker probe
    /// (native mmap, not Lisp alloc) and run_frame's two len reads. The
    /// debug assertion below enforces it.
    ///
    /// Only the direct/manual path (func_value == NIL/non-heap, e.g.
    /// `execute()`) holds nothing else alive, so it keeps a vm-root scope
    /// rooting the parameter child, original arglist and constants
    /// individually (trace_roots skips non-heap BcFrame.fun).
    #[doc(hidden)]
    pub fn execute_from_stack_args(
        &mut self,
        func: &ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> EvalResult {
        // GNU's bytecode-stack accounting (src/bytecode.c:337 BC_STACK_SIZE,
        // setup_frame :496-516): every byte-compiled frame costs the
        // bc_frame header plus the function's declared data stack, and the
        // budget is the frame POSITION the chain reaches.  Charge on entry
        // with the one rule every tier uses ([`charge_bytecode_frame`]), and
        // restore the caller's position on every exit (normal return,
        // signal, throw); a contained panic restores it from the
        // module-boundary snapshot.
        let Some(saved_position) = charge_bytecode_frame(self.ctx, func.max_stack().get()) else {
            return Err(self.bytecode_stack_overflow());
        };
        // Flattened native-stack probe: the common shallow call pays two
        // integer compares straight through to the body — no FnOnce
        // combinator whose two consumption sites (fast path + the stacker
        // closure) forced a memory-materialized closure environment on
        // every call. Only every 16th depth level from 16 up takes the cold
        // stacker path (INTERVAL is a power of two — the is_multiple_of
        // folds to a mask).
        let depth = self.ctx.depth;
        let result = if depth >= VM_STACK_GROWTH_PROBE_START_DEPTH
            && depth.is_multiple_of(VM_STACK_GROWTH_PROBE_INTERVAL)
        {
            self.execute_from_stack_args_grown(func, args_start, nargs, func_value)
        } else {
            self.execute_from_stack_args_body(func, args_start, nargs, func_value)
        };
        self.ctx.bytecode_stack_position = saved_position;
        result
    }

    /// GNU `setup_frame`'s bytecode-stack overflow (src/bytecode.c:514-515):
    /// the frame being installed does not fit `BC_STACK_SIZE`.  GNU checks
    /// before installing the frame; the caller's depth protocol already
    /// counted the rejected call.
    #[cold]
    #[inline(never)]
    fn bytecode_stack_overflow(&mut self) -> Flow {
        signal("error", vec![Value::string("Bytecode stack overflow")])
    }

    /// The one cold handler of a rejected iterative Bcall frame: the drive
    /// arms call it when [`charge_bytecode_frame`] reports the frame does not
    /// fit, so their hot bodies carry only the subtraction and its branch.
    /// The rejected frame was never installed: pop the backtrace token the
    /// caller recorded (GNU records the callee before `setup_frame` checks,
    /// bytecode.c:792-796 then :496-516), release the call depth, and let the
    /// signal flow through the caller's nonlocal machinery.
    #[cold]
    #[inline(never)]
    fn reject_bytecode_frame_for_budget(&mut self, backtrace: BytecodeBacktraceFrame) -> Flow {
        let result = Err(signal(
            "error",
            vec![Value::string("Bytecode stack overflow")],
        ));
        let result = self.ctx.dispatch_signal_result_if_needed(result);
        let result = self
            .ctx
            .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result);
        self.leave_bytecode_call_depth();
        debug_assert!(result.is_err());
        match result {
            Err(flow) => flow,
            Ok(_) => unreachable!("a bytecode-stack overflow cannot complete"),
        }
    }

    /// Cold stacker arm of [`Vm::execute_from_stack_args`]: grow the native
    /// stack segment if the red zone is near, then run the body inside it.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn execute_from_stack_args_grown(
        &mut self,
        func: &ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> EvalResult {
        crate::emacs_core::eval::native_stack::maybe_grow_tracking_jit_limit(
            self,
            |vm| vm.ctx.jit_stack_limit_mut(),
            |vm| vm.ctx.native_stack_probe_mut(),
            VM_STACK_RED_ZONE,
            VM_STACK_SEGMENT,
            |vm| vm.execute_from_stack_args_body(func, args_start, nargs, func_value),
        )
    }

    #[inline]
    #[doc(hidden)]
    pub fn execute_from_stack_args_body(
        &mut self,
        func: &ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> EvalResult {
        #[cfg(debug_assertions)]
        let gc_cycles_at_entry = crate::emacs_core::gc_stats::snapshot().collections;
        if func_value.is_bytecode_object_of(func) {
            #[cfg(debug_assertions)]
            debug_assert_eq!(
                crate::emacs_core::gc_stats::snapshot().collections,
                gc_cycles_at_entry,
                "GC ran between execute_from_stack_args entry and run_frame \
                 — the BcFrame.fun rooting window invariant is broken"
            );
            self.run_frame(func, args_start, nargs, func_value)
        } else {
            self.with_dynamic_vm_roots(|vm| {
                // Manual chunks have no heap function owner. Keep both
                // parameter fields alive after the invocation cursor ends:
                // safe Rust callers may assign arglist independently.
                vm.push_dynamic_vm_root(func.arglist());
                if let Some(child) = func.params().heap_child() {
                    vm.push_dynamic_vm_root(child);
                }
                for value in func.constants().iter().copied() {
                    vm.push_dynamic_vm_root(value);
                }
                vm.run_frame(func, args_start, nargs, func_value)
            })
        }
    }

    /// Resume a bytecode frame MID-FUNCTION after a precise JIT deopt: a
    /// native guard failed at `start_pc` with the live operand stack `stack`,
    /// `handlers_active` condition frames registered by this frame still on
    /// `ctx.condition_stack`, and `bind_entries` (pre-push specpdl depths,
    /// drained from the JIT bind-stack segment) as the frame's outstanding
    /// dynamic binds. Ownership of those binds/handlers transfers here: the
    /// native caller performed NO frame unwind, and this frame's cleanup uses
    /// the native frame's entry bases (`specpdl_base`/`condition_stack_base`)
    /// so every exit unwinds exactly like the original frame would have.
    ///
    /// lexenv note: deliberately NOT the run_frame LexicalEnv prologue — the
    /// native frame never switched lexenv, and the only compilable op that
    /// reads it (UnwindProtectPop) uses the identical `ctx.lexenv` expression
    /// in its shim and interpreter arm, so resumed ops behave exactly as the
    /// remaining native ops would have.
    #[allow(clippy::too_many_arguments)]
    #[inline(always)] // a forwarder: no Rust frame of its own per resumed deopt
    #[doc(hidden)]
    pub fn run_resumed_frame(
        &mut self,
        func: &ByteCodeFunction,
        func_value: Value,
        start_pc: usize,
        stack: &[Value],
        handlers_active: usize,
        bind_entries: &[usize],
        specpdl_base: usize,
        condition_stack_base: usize,
    ) -> EvalResult {
        self.run_resumed_frame_latched(
            func,
            func_value,
            start_pc,
            stack,
            handlers_active,
            bind_entries,
            specpdl_base,
            condition_stack_base,
            false,
        )
    }

    /// [`Self::run_resumed_frame`], with the resumed frame's OSR latch set
    /// to `osr_tried`. A precise deopt passes true while the leaf that just
    /// ran is still cached: another transfer would nest one more resumed
    /// frame on the Rust stack for every retry (one per 256 iterations of a
    /// loop that keeps failing the same guard). A deopt that retired that
    /// leaf passes false, so the next header may re-enter a leaf compiled
    /// from the widened feedback.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn run_resumed_frame_latched(
        &mut self,
        func: &ByteCodeFunction,
        func_value: Value,
        start_pc: usize,
        stack: &[Value],
        handlers_active: usize,
        bind_entries: &[usize],
        specpdl_base: usize,
        condition_stack_base: usize,
        osr_tried: bool,
    ) -> EvalResult {
        // Install the frame before rejecting. An early `Err` used to skip
        // `cleanup_bytecode_frame`, so the native frame's handlers stayed
        // frame-relative and its dynamic binds were not unwound.
        let frame_base = self.ctx.bc_buf.len();
        // Native (JIT) catch/condition-case handlers transferred from the deopted
        // frame recorded their `stack_len` frame-RELATIVE (a native frame keeps no
        // operands on bc_buf). The operands are about to be seeded at
        // bc_buf[frame_base..], so rebase those handlers to ABSOLUTE bc_buf
        // positions — otherwise a throw/signal caught by one would truncate bc_buf
        // to the relative length and collapse the caller's operand stack.
        self.ctx
            .rebase_resumed_vm_handler_stack_lens(handlers_active, frame_base);
        self.ctx.bc_frames.push(crate::emacs_core::eval::BcFrame {
            base: frame_base,
            fun: func_value,
        });
        if !self.ctx.itu.active_frames_is_empty() {
            self.ctx.itu.vm_enter_frame(func_value, frame_base);
        }
        if start_pc >= func.executable_ops().len() || stack.len() > func.max_stack().get() {
            return self.cleanup_bytecode_frame(
                Err(invalid_bytecode_flow()),
                condition_stack_base,
                specpdl_base,
                frame_base,
            );
        }
        let frame_limit = match frame_base.checked_add(func.max_stack().get()) {
            Some(limit) => limit,
            None => {
                return self.cleanup_bytecode_frame(
                    Err(super::function_slots::FrameStorageError::Overflow.into_flow()),
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            }
        };
        if self.ctx.bc_buf.capacity() < frame_limit {
            if let Err(error) = self
                .ctx
                .bc_buf
                .try_reserve_exact(frame_limit - self.ctx.bc_buf.len())
            {
                return self.cleanup_bytecode_frame(
                    Err(super::function_slots::FrameStorageError::from(error).into_flow()),
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            }
        }
        // Seed the operand stack with the native frame's live values (traced
        // from here on; the caller performed no allocation since reading them
        // out of the spill buffer).
        self.ctx.bc_buf.extend_from_slice(stack);
        let mut pc = start_pc;
        let mut handlers = HandlerStack::new();
        for _ in 0..handlers_active {
            handlers.push(Handler::Condition);
        }
        let mut bind_stack: BindStack = bind_entries.iter().copied().collect();
        // One check for the whole resumed driver, including its iterative
        // callees. A short stack, a stale max_stack, or a handler stack the
        // proof does not describe stays on the checked monomorph.
        let trust_stack_proof =
            Self::resume_trusts_stack_proof(func, start_pc, stack.len(), handlers_active);
        #[cfg(test)]
        if trust_stack_proof {
            VERIFIED_RESUME_ENTRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let result = self.run_loop_with_value(
            func,
            func_value,
            frame_base,
            &mut pc,
            &mut handlers,
            &mut bind_stack,
            osr_tried,
            trust_stack_proof,
        );
        self.cleanup_bytecode_frame(result, condition_stack_base, specpdl_base, frame_base)
    }

    /// Run a bytecode frame whose arguments live on the GC-traced `bc_buf`
    /// at `[args_start, args_start + nargs)` — the GNU `exec_byte_code`
    /// argument model. The caller's slots are never aliased or mutated: the
    /// frame starts at `bc_buf.len()` and the args are copied ONCE into
    /// fresh callee slots (GNU setup_frame's `PUSH (*args++)` loop,
    /// bytecode.c:542-549), so a zero-copy backtrace span over the caller's
    /// slots (`BacktraceArgs::EvaluatedBcStack`) stay valid and unmutated
    /// for the whole call — exactly GNU's `record_in_backtrace` pointer into
    /// the intact caller stack. Every exit truncates back to the frame base,
    /// leaving the caller's args for the CALLER to pop.
    #[doc(hidden)]
    pub fn run_frame(
        &mut self,
        func: &ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> EvalResult {
        let condition_stack_base = self.ctx.condition_stack_len();
        let frame_base = self.ctx.bc_buf.len();
        debug_assert!(
            args_start + nargs <= frame_base,
            "caller args must live at or below the new frame base"
        );
        self.ctx.bc_frames.push(crate::emacs_core::eval::BcFrame {
            base: frame_base,
            fun: func_value,
        });
        if !self.ctx.itu.active_frames_is_empty() {
            self.ctx.itu.vm_enter_frame(func_value, frame_base);
        }
        let mut pc: usize = 0;
        let mut handlers = HandlerStack::new();
        let specpdl_base = self.ctx.specpdl.len();
        let mut bind_stack = BindStack::new();

        use super::FunctionParams;
        let params_on_stack = match func.params() {
            FunctionParams::Stack(_) => true,
            FunctionParams::Dynamic(_) => false,
            FunctionParams::Named(_) => {
                func.lexical()
                    || func.env().is_some()
                    || matches!(func.arglist().kind(), ValueKind::Fixnum(_))
            }
        };
        let shape = match func.params() {
            // GNU checks the exact signed descriptor before converting its
            // nonrest bound into any host stack/allocation count.
            FunctionParams::Stack(template) => match template.call_shape(nargs) {
                Ok(shape) => Some(shape),
                Err(error) => {
                    return self.cleanup_bytecode_frame(
                        Err(stack_call_shape_flow(*template, nargs, error)),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
            },
            FunctionParams::Dynamic(params) => {
                if let Err(flow) =
                    self.bind_dynamic_bytecode_formals(*params, args_start, nargs, func_value)
                {
                    return self.cleanup_bytecode_frame(
                        Err(flow),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
                None
            }
            FunctionParams::Named(_) => {
                let Some(shape) = func.params().stack_shape() else {
                    return self.cleanup_bytecode_frame(
                        Err(invalid_bytecode_flow()),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                };
                if !(shape.required() <= nargs
                    && (shape.rest().is_present() || nargs <= shape.nonrest()))
                {
                    let arity = Value::cons(
                        Value::fixnum(shape.required() as i64),
                        Value::fixnum(shape.nonrest() as i64),
                    );
                    return self.cleanup_bytecode_frame(
                        Err(signal(
                            LispCondition::WrongNumberOfArguments,
                            vec![arity, Value::fixnum(nargs as i64)],
                        )),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
                Some(shape)
            }
        };
        let n_required = shape.map_or(0, |shape| shape.required());
        let nonrest = shape.map_or(0, |shape| shape.nonrest());
        let n_optional = nonrest.saturating_sub(n_required);
        let has_rest = shape.is_some_and(|shape| shape.rest().is_present());

        let frame_limit = match frame_base.checked_add(func.max_stack().get()) {
            Some(limit) => limit,
            None => {
                return self.cleanup_bytecode_frame(
                    Err(super::function_slots::FrameStorageError::Overflow.into_flow()),
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            }
        };
        if self.ctx.bc_buf.capacity() < frame_limit {
            if let Err(error) = self
                .ctx
                .bc_buf
                .try_reserve_exact(frame_limit - self.ctx.bc_buf.len())
            {
                return self.cleanup_bytecode_frame(
                    Err(super::function_slots::FrameStorageError::from(error).into_flow()),
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            }
        }

        // GNU's bytecode stores lexical params at known stack positions; the
        // byte-compiler emits `byte-stack-ref` for every lexical reference,
        // so the param names are NOT looked up at runtime and don't need any
        // environment entry.  Dynamic params, on the other hand, are
        // referenced via `byte-varref` and must be specbound on the
        // function's specpdl span.  This split mirrors `byte-compile-bind`
        // in bytecomp.el and matches GNU's `funcall_lambda` (eval.c) ->
        // `exec_byte_code` (bytecode.c).  Building an intermediate
        // OrderedRuntimeBindingMap of params per call (which the previous
        // code did even for the lexical case) is dead work that dominated
        // debug-build batch-byte-compile runtime.
        let has_named_params = nonrest > 0 || has_rest;
        if params_on_stack {
            // Lexical bytecode follows GNU bytecode.c: exec_byte_code receives
            // the encoded arg template and pushes incoming arguments into the
            // bytecode frame before executing the first instruction. The seed
            // slots (nonrest params + optional rest list) must fit the frame:
            // the same bound the old per-push checks enforced, folded into one
            // comparison (the error path truncates any partial seed anyway).
            let seed_slots = shape.and_then(|shape| shape.entry_depth().ok());
            if seed_slots.is_none_or(|slots| slots > func.max_stack().get()) {
                self.ctx.bc_buf.truncate(frame_base);
                self.ctx.bc_frames.pop();
                return Err(invalid_bytecode_flow());
            }
            let copied = nargs.min(nonrest);
            for i in 0..copied {
                let v = self.ctx.bc_buf[args_start + i];
                if v.is_string() {
                    let ptr = v.as_string_ptr().unwrap();
                    let hdr = unsafe { &(*ptr).header };
                    if !matches!(
                        hdr.kind,
                        neovm_value::tagged::header::HeapObjectKind::String
                    ) {
                        panic!(
                            "RUN_FRAME ARG BUG: arg[{}] = {:#x} (ptr {:?}, kind={:?}) is corrupt string. \
                             nargs={}, func has {} required, {} optional, rest={}",
                            i,
                            v.bits(),
                            ptr,
                            hdr.kind,
                            nargs,
                            n_required,
                            n_optional,
                            has_rest,
                        );
                    }
                }
            }
            // The one arg copy of the call protocol (GNU setup_frame's PUSH
            // loop): caller slots -> fresh callee slots, then nil-pad the
            // missing optionals.
            copy_frame_arguments(&mut self.ctx.bc_buf, args_start, copied);
            for _ in copied..nonrest {
                self.ctx.bc_buf.push(Value::NIL);
            }

            if has_rest {
                // The rest args are read from the GC-traced caller slots,
                // which stay live through the cons allocations.
                let rest_list = if nargs > nonrest {
                    self.ctx
                        .tagged_heap
                        .list_from_slice(&self.ctx.bc_buf[args_start + nonrest..args_start + nargs])
                } else {
                    Value::NIL
                };
                self.ctx.bc_buf.push(rest_list);
            }
        }

        if has_named_params {
            if params_on_stack {
                // Lexical bytecode functions: params live on bc_buf at the
                // bottom of the frame.  Install the captured closure env (if
                // any) and run; the body's stack-ref opcodes find the params
                // via frame_base.
                //
                // The lexenv save/restore (specpdl LexicalEnv entry, popped by
                // cleanup's unbind_to) happens ONLY when this frame actually
                // switches the environment (func.env = Some). An env-less
                // function runs in the caller's lexenv untouched: GNU pushes
                // no specpdl entry for any bytecode frame (bytecode.c
                // setup_frame / Breturn are specpdl-free), and the old
                // unconditional no-op save/restore forced every lexical frame
                // return down cleanup_bytecode_frame's slow path.
                use crate::emacs_core::eval::SpecBinding;
                #[cfg(debug_assertions)]
                let entry_lexenv = self.ctx.lexenv;
                if let Some(env) = func.env() {
                    // Push BEFORE assigning: the entry keeps the caller's
                    // lexenv alist GC-traced while ctx.lexenv points at the
                    // closure env.
                    let old_lexenv = self.ctx.lexenv;
                    self.ctx
                        .push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
                    self.ctx.lexenv = env;
                }
                let result = self.run_loop_with_value(
                    func,
                    func_value,
                    frame_base,
                    &mut pc,
                    &mut handlers,
                    &mut bind_stack,
                    false,
                    true,
                );
                #[cfg(debug_assertions)]
                if func.env().is_none() {
                    debug_assert!(
                        lexenv_tail_reachable(self.ctx.lexenv, entry_lexenv),
                        "env-less bytecode frame changed ctx.lexenv beyond defvar markers"
                    );
                }
                return self.cleanup_bytecode_frame(
                    result,
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            }

            // Dynamic bytecode functions: each param needs a specbind so
            // that varref opcodes inside the body can find it via the
            // obarray.  GNU eval.c:funcall_lambda then calls exec_byte_code
            // with zero bytecode arguments, so dynamic params must not occupy
            // bytecode stack slots. The caller's arg span stays live on
            // bc_buf through every specbind (variable watchers can run
            // arbitrary Lisp that captures backtraces reading it).
            let FunctionParams::Named(named_params) = func.params() else {
                return self.cleanup_bytecode_frame(
                    Err(invalid_bytecode_flow()),
                    condition_stack_base,
                    specpdl_base,
                    frame_base,
                );
            };
            let mut arg_idx = 0;
            for param in &named_params.required {
                let val = if arg_idx < nargs {
                    self.ctx.bc_buf[args_start + arg_idx]
                } else {
                    Value::NIL
                };
                if let Err(flow) = self.ctx.try_specbind(*param, val) {
                    return self.cleanup_bytecode_frame(
                        Err(flow),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
                arg_idx += 1;
            }
            for param in &named_params.optional {
                let val = if arg_idx < nargs {
                    self.ctx.bc_buf[args_start + arg_idx]
                } else {
                    Value::NIL
                };
                if let Err(flow) = self.ctx.try_specbind(*param, val) {
                    return self.cleanup_bytecode_frame(
                        Err(flow),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
                arg_idx += 1;
            }
            if let Some(rest_name) = named_params.rest {
                let rest_list = if arg_idx < nargs {
                    self.ctx
                        .tagged_heap
                        .list_from_slice(&self.ctx.bc_buf[args_start + arg_idx..args_start + nargs])
                } else {
                    Value::NIL
                };
                if let Err(flow) = self.ctx.try_specbind(rest_name, rest_list) {
                    return self.cleanup_bytecode_frame(
                        Err(flow),
                        condition_stack_base,
                        specpdl_base,
                        frame_base,
                    );
                }
            }
            let result = self.run_loop_with_value(
                func,
                func_value,
                frame_base,
                &mut pc,
                &mut handlers,
                &mut bind_stack,
                false,
                true,
            );
            return self.cleanup_bytecode_frame(
                result,
                condition_stack_base,
                specpdl_base,
                frame_base,
            );
        }

        // No params: install the captured closure env (if any), then run.
        // Same discipline as the params_on_stack branch above: the specpdl
        // LexicalEnv save/restore exists only for frames that switch the
        // environment; env-less frames (whether or not func.lexical) leave
        // the caller's lexenv untouched and exit via cleanup's fast path,
        // matching GNU's specpdl-free bytecode frames.
        #[cfg(debug_assertions)]
        let entry_lexenv = self.ctx.lexenv;
        {
            use crate::emacs_core::eval::SpecBinding;
            if let Some(env) = func.env() {
                // Push BEFORE assigning (see the params_on_stack branch).
                let old_lexenv = self.ctx.lexenv;
                self.ctx
                    .push_specpdl_with(|| SpecBinding::LexicalEnv { old_lexenv });
                self.ctx.lexenv = env;
            }
        }

        let result = self.run_loop_with_value(
            func,
            func_value,
            frame_base,
            &mut pc,
            &mut handlers,
            &mut bind_stack,
            false,
            true,
        );
        #[cfg(debug_assertions)]
        if func.env().is_none() {
            debug_assert!(
                lexenv_tail_reachable(self.ctx.lexenv, entry_lexenv),
                "env-less bytecode frame changed ctx.lexenv beyond defvar markers"
            );
        }
        self.cleanup_bytecode_frame(result, condition_stack_base, specpdl_base, frame_base)
    }

    /// GNU eval.c:funcall_lambda validates each formal when it is reached,
    /// including after watcher callbacks mutate the remaining argument list.
    /// The invocation cursor and caller args stay rooted through every bind.
    /// The cursor's two live cells sit in scratch slots at the frame base:
    /// `bc_buf` is traced, a nested call pushes its own frame above them,
    /// and each step overwrites the pair in place.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn bind_dynamic_bytecode_formals(
        &mut self,
        params: super::DynamicArglist,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> Result<(), Flow> {
        let cursor = params.invocation();
        let roots_at = self.ctx.bc_buf.len();
        debug_assert!(args_start + nargs <= roots_at);
        self.ctx.bc_buf.extend_from_slice(&cursor.roots());
        let bound =
            self.bind_dynamic_formals_rooted(cursor, roots_at, args_start, nargs, func_value);
        self.ctx.bc_buf.truncate(roots_at);
        bound
    }

    #[doc(hidden)]
    pub(crate) fn bind_dynamic_formals_rooted(
        &mut self,
        mut cursor: super::function_slots::FormalCursor,
        roots_at: usize,
        args_start: usize,
        nargs: usize,
        func_value: Value,
    ) -> Result<(), Flow> {
        use super::function_slots::{FormalBinding, FormalStep};
        let mut arg_index = 0;
        loop {
            self.ctx.bc_buf[roots_at..roots_at + 2].copy_from_slice(&cursor.roots());
            if cursor.has_next_cell() {
                // GNU eval.c:3397 polls before each cell, including
                // markers; callbacks/quit handling may run Lisp here.
                self.ctx.maybe_quit()?;
            }
            let step = cursor
                .next_step()
                .map_err(|_| signal(LispCondition::InvalidFunction, vec![func_value]))?;
            let binding = match step {
                FormalStep::End => break,
                FormalStep::Marker => continue,
                FormalStep::Binding(binding) => binding,
            };
            let (symbol, value) = match binding {
                FormalBinding::Required(symbol) => {
                    if arg_index >= nargs {
                        return Err(signal(
                            LispCondition::WrongNumberOfArguments,
                            vec![func_value, Value::fixnum(nargs as i64)],
                        ));
                    }
                    let value = self.ctx.bc_buf[args_start + arg_index];
                    arg_index += 1;
                    (symbol, value)
                }
                FormalBinding::Optional(symbol) => {
                    let value = if arg_index < nargs {
                        let value = self.ctx.bc_buf[args_start + arg_index];
                        arg_index += 1;
                        value
                    } else {
                        Value::NIL
                    };
                    (symbol, value)
                }
                FormalBinding::Rest(symbol) => {
                    let value = self.ctx.tagged_heap.list_from_slice(
                        &self.ctx.bc_buf[args_start + arg_index..args_start + nargs],
                    );
                    arg_index = nargs;
                    (symbol, value)
                }
            };
            self.ctx.try_specbind(symbol, value)?;
            cursor
                .finish_binding()
                .map_err(|_| signal(LispCondition::InvalidFunction, vec![func_value]))?;
        }
        if arg_index < nargs {
            return Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![func_value, Value::fixnum(nargs as i64)],
            ));
        }
        Ok(())
    }

    /// Whether this frame can use the first iterative `setup_frame` slice.
    ///
    /// The slice deliberately starts with GNU's common encoded-argument,
    /// env-less bytecode shape.  Dynamic parameter binding, captured lexical
    /// environments and `&rest` construction still use the established
    /// recursive path until their unwind transitions are represented in the
    /// frame state as well.
    #[inline(never)]
    #[doc(hidden)]
    pub fn can_enter_interpreter_frame_iteratively(
        &self,
        func: &ByteCodeFunction,
        nargs: usize,
    ) -> bool {
        if let Some(admitted) = func.lazy_iterative_admission(nargs) {
            return admitted;
        }
        Self::can_enter_eager_interpreter_frame_iteratively(func, nargs)
    }

    /// [`Self::can_enter_interpreter_frame_iteratively`] for a caller that
    /// must not write shared function state: the same answer whenever that
    /// answer needs no write, and `None` when only initializing the lazy
    /// admission cell could give it. A parallel owner's call classifier
    /// (V7) reads this and escapes on `None`; the serial driver keeps the
    /// probe that initializes.
    #[inline(never)]
    #[doc(hidden)]
    pub fn iterative_admission_if_known(func: &ByteCodeFunction, nargs: usize) -> Option<bool> {
        match func.peek_lazy_iterative_admission(nargs) {
            super::chunk::LazyAdmissionPeek::Known(admitted) => Some(admitted),
            super::chunk::LazyAdmissionPeek::Unknown => None,
            super::chunk::LazyAdmissionPeek::Eager => Some(
                Self::can_enter_eager_interpreter_frame_iteratively(func, nargs),
            ),
        }
    }

    /// Preserve the eager classifier's exact gates behind a tail-callable
    /// fallback, keeping its decode/verification frame off cached GNU hits.
    #[inline(never)]
    #[doc(hidden)]
    pub fn can_enter_eager_interpreter_frame_iteratively(
        func: &ByteCodeFunction,
        nargs: usize,
    ) -> bool {
        let Some(shape) = func.params().stack_shape() else {
            return false;
        };
        let required = shape.required();
        let nonrest = shape.nonrest();
        let Ok(entry_depth) = shape.entry_depth() else {
            return false;
        };
        let has_named_params = entry_depth > 0;
        let params_on_stack = match func.params() {
            super::FunctionParams::Stack(_) => true,
            super::FunctionParams::Dynamic(_) => false,
            super::FunctionParams::Named(_) => {
                func.lexical() || matches!(func.arglist().kind(), ValueKind::Fixnum(_))
            }
        };

        func.env().is_none()
            && (!has_named_params || params_on_stack)
            && required <= nargs
            && nargs <= nonrest
            && entry_depth <= func.max_stack().get()
            // The in-place installer grows the operand stack infallibly, as
            // it always has; deeper frames take `run_frame`, whose fallible
            // reservation reports failure as a Lisp error.
            && func.max_stack() <= super::StackDepth::ITERATIVE_FRAME_LIMIT
            // Sealed-dispatch safety gate for iterative callees, the twin of
            // the entry gate in `run_loop`: only `seal_ops`-normalized code
            // may enter the unchecked-fetch driver. Evaluated at (cacheable)
            // classification time, never on the per-call hot path.
            && func.executes_sealed_ops()
            // The VERIFIED driver instance additionally relies on the callee's
            // operand-stack proof, and the call-target cache is shared between
            // both instances, so admission requires the proof universally. A
            // refused callee (e.g. Switch-bearing) still runs — through the
            // generic call path into its own checked driver.
            && func.executes_verified_ops()
    }

    /// Install one already-validated env-less interpreter frame in place.
    ///
    /// No Lisp allocation or GC safe point occurs here. The exact callee value
    /// replaces the consumed function-designator operand before any bytecode
    /// executes. That caller slot remains in GC-traced `bc_buf` through child
    /// cleanup, so redefining a symbol cannot collect its executing old value.
    ///
    /// `current` must already be suspended on the caller stack; its fields are
    /// overwritten directly, exactly as GNU's `setup_frame` writes the child
    /// `bc_frame` in place instead of materializing it elsewhere first.
    // inline(always): called from both run_interpreter_driver
    // monomorphizations; without the hint LLVM outlines one shared copy and
    // every Bcall pays a call/ret + register marshalling (measured +58
    // Ir/call when the driver split landed).
    #[inline(always)]
    /// Set up the callee's operand frame and RETURN its interpreter frame; the
    /// caller pushes it onto the frame stack.
    ///
    /// `backtrace` is the token the caller's Bcall opened for this call. It is
    /// parked in the returned frame together with the caller's resume slot
    /// (the consumed operand `root_slot`) and `bc_position`, the frame's own
    /// bytecode-stack position; `Breturn` derives the caller's position by
    /// subtracting the frame's immutable cost and restores it with one
    /// store.
    #[doc(hidden)]
    fn install_recent_interpreter_frame(
        &mut self,
        cursor: &mut StackCursor,
        root_slot: ConsumedCallOperandRootSlot,
        nargs: usize,
        backtrace: BytecodeBacktraceFrame,
        bc_position: usize,
    ) -> InstalledCalleeFrame {
        let recent = &self.recent_interpreter_call;
        let frame_base = cursor.len_slots();
        // SAFETY: `root_slot` is the caller's consumed callee operand strictly
        // below `frame_base`.
        unsafe {
            root_slot.install_exact_callee_unchecked(cursor.base, frame_base, recent.callee_value);
        }
        let args_start = root_slot.args_start();
        let condition_stack_base = self.ctx.condition_stack_len();
        let specpdl_base = self.ctx.specpdl.len();
        debug_assert!(args_start + nargs <= frame_base);
        let frame_limit = frame_base + usize::from(recent.max_stack);

        #[cfg(test)]
        observe_iterative_context_bc_frames_len(self.ctx.bc_frames.len());
        if self.ctx.bc_buf.capacity() < frame_limit {
            unsafe { self.ctx.bc_buf.set_len(frame_base) };
            self.ctx.bc_buf.reserve_exact(frame_limit - frame_base);
            unsafe { cursor.rebind_base(self.ctx.bc_buf.as_mut_ptr(), frame_base) };
        }

        // SAFETY: capacity >= frame_limit >= frame_base + nargs + missing_optionals
        // (proven when `RecentInterpreterCall` was populated), source [args_start, args_start + nargs)
        // sits at or below frame_base so regions are disjoint.
        unsafe {
            let src = cursor.base.add(args_start);
            match FrameArgumentCopy::for_count(nargs) {
                FrameArgumentCopy::None => {}
                FrameArgumentCopy::One => {
                    cursor.top.write(*src);
                    cursor.top = cursor.top.add(1);
                }
                FrameArgumentCopy::Scalar => {
                    for offset in 0..nargs {
                        cursor.top.write(*src.add(offset));
                        cursor.top = cursor.top.add(1);
                    }
                }
                FrameArgumentCopy::Bulk => {
                    std::ptr::copy_nonoverlapping(src, cursor.top, nargs);
                    cursor.top = cursor.top.add(nargs);
                }
            }
            match usize::from(recent.missing_optionals) {
                0 => {}
                1 => {
                    cursor.top.write(Value::NIL);
                    cursor.top = cursor.top.add(1);
                }
                2 => {
                    cursor.top.write(Value::NIL);
                    cursor.top.add(1).write(Value::NIL);
                    cursor.top = cursor.top.add(2);
                }
                missing => {
                    for offset in 0..missing {
                        cursor.top.add(offset).write(Value::NIL);
                    }
                    cursor.top = cursor.top.add(missing);
                }
            }
        }

        let owns_backtrace_args = backtrace.park_in_frame(specpdl_base);
        let ops_ptr = recent.ops_ptr;
        InstalledCalleeFrame(InterpreterFrame {
            function: recent.function,
            ops_ptr,
            constants_ptr: recent.constants_ptr,
            frame_base: pack_frame_index_u32(frame_base),
            constants_len: recent.constants_len,
            bytecode_position: bc_position,
            #[cfg(feature = "jit")]
            resume: InterpreterResumePoint::from_ptr(ops_ptr.as_ptr(), false),
            #[cfg(not(feature = "jit"))]
            pc_ptr: ops_ptr.as_ptr(),
            cleanup: InterpreterFrameCleanup::new(condition_stack_base, specpdl_base),
            caller_return: InterpreterCallerReturn::new(root_slot, owns_backtrace_args),
            #[cfg(debug_assertions)]
            entry_lexenv: self.ctx.lexenv,
        })
    }

    #[inline(never)]
    #[doc(hidden)]
    fn install_iterative_interpreter_frame(
        &mut self,
        cursor: &mut StackCursor,
        callee: PreparedInterpreterCallee,
        root_slot: ConsumedCallOperandRootSlot,
        nargs: usize,
        backtrace: BytecodeBacktraceFrame,
        bc_position: usize,
    ) -> InstalledCalleeFrame {
        // Every stack mutation below goes through the LIVE cursor (GNU's
        // setup_frame works on its register `top` the same way); the context
        // is only consulted for capacity and, on the cold growth branch,
        // synchronized around the reallocation.
        let frame_base = cursor.len_slots();
        // SAFETY: the root slot indexes a consumed caller operand strictly
        // below the live length.
        unsafe {
            root_slot.install_exact_callee_unchecked(cursor.base, frame_base, callee.value);
        }
        let args_start = root_slot.args_start();
        let func = callee.code();
        debug_assert!(self.can_enter_interpreter_frame_iteratively(func, nargs));
        let condition_stack_base = self.ctx.condition_stack_len();
        let specpdl_base = self.ctx.specpdl.len();
        debug_assert!(args_start + nargs <= frame_base);
        let frame_limit = frame_base
            .checked_add(func.max_stack().get())
            .expect("iterative frame limit prevalidated");

        #[cfg(test)]
        observe_iterative_context_bc_frames_len(self.ctx.bc_frames.len());
        if self.ctx.bc_buf.capacity() < frame_limit {
            // Cold growth: sync the live length, let the Vec reallocate,
            // rearm the base/top pointers atomically. The admission gate bounds
            // the depth by `StackDepth::ITERATIVE_FRAME_LIMIT`, so this
            // reservation is an ordinary allocation, not a Lisp-controlled size.
            // SAFETY: same initialization argument as `StackCursor::publish`.
            unsafe { self.ctx.bc_buf.set_len(frame_base) };
            self.ctx.bc_buf.reserve_exact(frame_limit - frame_base);
            unsafe { cursor.rebind_base(self.ctx.bc_buf.as_mut_ptr(), frame_base) };
        }

        let entry_slots = func
            .params()
            .stack_shape()
            .expect("iterative parameter shape prevalidated")
            .entry_depth()
            .expect("iterative entry depth prevalidated");
        // GNU setup_frame's PUSH loop on the live cursor: copy the incoming
        // arguments into the fresh frame, then nil-fill missing optionals (and
        // the empty `&rest` slot when `rest` is present with `nargs <= nonrest`).
        // SAFETY: capacity >= frame_limit >= frame_base + entry_slots
        // (`can_enter` proved `entry_slots <= max_stack`), the source span
        // [args_start, args_start + nargs) sits at or below frame_base so the
        // regions are disjoint, and every written slot lands below the new
        // length.
        unsafe {
            // Word-at-a-time for ordinary arities (GNU setup_frame's PUSH
            // loop): a libc memcpy dispatch costs more than a handful of
            // already-capacity-checked stores. Bulk path only for unusually
            // wide generated functions, mirroring FrameArgumentCopy.
            let src = cursor.base.add(args_start);
            match FrameArgumentCopy::for_count(nargs) {
                FrameArgumentCopy::None => {}
                FrameArgumentCopy::One => {
                    cursor.top.write(*src);
                    cursor.top = cursor.top.add(1);
                }
                FrameArgumentCopy::Scalar => {
                    for offset in 0..nargs {
                        cursor.top.write(*src.add(offset));
                        cursor.top = cursor.top.add(1);
                    }
                }
                FrameArgumentCopy::Bulk => {
                    std::ptr::copy_nonoverlapping(src, cursor.top, nargs);
                    cursor.top = cursor.top.add(nargs);
                }
            }
            // Explicitly unroll 0/1/2 missing optional slots so LLVM does not
            // turn the 1-slot nil fill (e.g. `org-element-type` called with 1
            // arg) into a PLT `memset` call that clobbers caller-saved registers.
            match entry_slots - nargs {
                0 => {}
                1 => {
                    cursor.top.write(Value::NIL);
                    cursor.top = cursor.top.add(1);
                }
                2 => {
                    cursor.top.write(Value::NIL);
                    cursor.top.add(1).write(Value::NIL);
                    cursor.top = cursor.top.add(2);
                }
                missing => {
                    for offset in 0..missing {
                        cursor.top.add(offset).write(Value::NIL);
                    }
                    cursor.top = cursor.top.add(missing);
                }
            }
        }

        // The Bcall's backtrace entry is the last specpdl push before
        // `specpdl_base` was read above, so the frame's base already says
        // where that entry sits; the token leaves behind only its
        // out-of-line-arguments bit.
        let owns_backtrace_args = backtrace.park_in_frame(specpdl_base);
        let ops_ptr = callee.code.ops.cast::<Op>();
        let constants = func.constants();

        // Built and RETURNED rather than written through a `&mut` into the
        // frame stack: every value here was just computed and is already in a
        // register, and handing the frame back by value lets the caller move it
        // into its own fresh slot. The old shape wrote into the caller's slot,
        // which is why entering a call first had to copy the caller out of it.
        // GNU `setup_frame` makes the new frame current (`bc->fp = fp`,
        // src/bytecode.c:516); this frame's own `bytecode_position` field is
        // that state. No Context store happens here: no Lisp or native code
        // runs between the push and the callee's first op, and every boundary
        // that can run one publishes the active frame's field first (see
        // `release_bytecode_frame` and the `publish` sites in `run_loop`).
        InstalledCalleeFrame(InterpreterFrame {
            function: callee.function,
            ops_ptr,
            constants_ptr: constants.as_ptr(),
            frame_base: pack_frame_index_u32(frame_base),
            constants_len: constants.len().min(u32::MAX as usize) as u32,
            bytecode_position: bc_position,
            #[cfg(feature = "jit")]
            resume: InterpreterResumePoint::from_ptr(ops_ptr.as_ptr(), false),
            #[cfg(not(feature = "jit"))]
            pc_ptr: ops_ptr.as_ptr(),
            cleanup: InterpreterFrameCleanup::new(condition_stack_base, specpdl_base),
            caller_return: InterpreterCallerReturn::new(root_slot, owns_backtrace_args),
            #[cfg(debug_assertions)]
            entry_lexenv: self.ctx.lexenv,
        })
    }

    /// [`Self::finish_interpreter_frame`] with the position a NONLOCAL exit
    /// must publish for this frame's cleanup.
    ///
    /// A normal return publishes the caller's position (the frame's own
    /// position minus its own immutable cost), which is what GNU's `Breturn`
    /// restores.  A nonlocal exit must instead keep `bc->fp` naming the
    /// INNERMOST frame through every cleanup: `unwind_to_catch` runs all
    /// `unbind_to` calls first and collapses `bc->fp`/`lisp_eval_depth` to the
    /// catch's saved state only afterwards (eval.c:1423-1462), so the let/
    /// unlet watcher and unwind forms of ANY frame in the chain are charged
    /// from that one position.  [`Self::complete_interpreter_frame_chain`]
    /// carries it.
    fn finish_interpreter_frame_at(
        &mut self,
        frame: &InterpreterFrame,
        is_entry: bool,
        result: EvalResult,
        unwind_position: Option<usize>,
    ) -> EvalResult {
        if is_entry {
            return result;
        }
        let cleanup = frame.cleanup;
        let own_position = frame.bytecode_position;
        let published = match unwind_position {
            Some(position) => position,
            None => {
                // The subtraction cannot drift in a LIFO chain.
                let frame_cost = bytecode_frame_bytes(frame.function.code().max_stack().get());
                debug_assert!(own_position >= frame_cost);
                own_position - frame_cost
            }
        };
        // Publish before the cleanup below can run Lisp: unwind forms and
        // handlers re-enter bytecode through the mirror and charge from the
        // state GNU's `bc->fp` holds at that moment.
        release_bytecode_frame(self.ctx, published);
        #[cfg(debug_assertions)]
        debug_assert!(
            lexenv_tail_reachable(self.ctx.lexenv, frame.entry_lexenv),
            "env-less iterative bytecode frame changed ctx.lexenv beyond defvar markers"
        );
        self.cleanup_iterative_bytecode_frame(
            result,
            cleanup.condition_stack_base(),
            cleanup.specpdl_base(),
            frame.frame_base(),
        )
    }

    /// Finish the current frame and either restore its caller or leave the
    /// interpreter driver.  A nonlocal exit is offered to each suspended
    /// caller in turn, exactly as recursive Rust returns used to do, but the
    /// unwind is represented as data rather than host-stack control flow.
    #[inline(never)]
    #[doc(hidden)]
    fn complete_interpreter_frame_chain(
        &mut self,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        mut result: EvalResult,
    ) -> InterpreterFrameCompletion {
        // One nonlocal exit runs every frame's cleanup with GNU's `bc->fp`
        // still naming the INNERMOST frame (eval.c:1423-1462): capture that
        // frame's own position once, before the first finish, and publish it
        // for every cleanup in the chain.  A normal return keeps `None` and
        // publishes each frame's caller position as before.
        let mut unwind_position: Option<usize> = None;
        loop {
            let outermost = callers.has_no_suspended_callers();
            if unwind_position.is_none() && matches!(result, Err(_)) {
                unwind_position = Some(callers.active().bytecode_position);
            }
            result = self.finish_interpreter_frame_at(
                callers.active_mut(),
                outermost,
                result,
                unwind_position,
            );

            let Some(continuation) = callers.leave_callee() else {
                return InterpreterFrameCompletion::Exit(result);
            };

            self.leave_bytecode_call_depth();
            // `dispatch_interpreter_stack_call` created this frame directly
            // from `bc_buf`, and `finish_interpreter_frame` has already
            // unwound the callee to the depth immediately above it.  Unlike a
            // generic funcall backtrace, this representation never owns an
            // out-of-line `backtrace_args_stack` slot, so GNU's Breturn fast
            // path is exactly a specpdl pointer decrement.  Keeping the fast
            // pop behind the typed iterative continuation prevents the
            // generic release/unbind machinery from becoming a per-call tax.
            match self
                .ctx
                .pop_fast_bytecode_backtrace_frame(continuation.backtrace)
            {
                crate::emacs_core::eval::FastBytecodePop::Popped => {}
                // GNU `Breturn`'s `val = call_debugger (list2 (Qexit, val))`
                // (`src/bytecode.c:825-828`): the exit debugger's return value
                // REPLACES this call's, so it has to be spent here where the
                // result is still in hand.  `backtrace-debug` can raise the
                // flag on this frame from inside the call that is returning.
                crate::emacs_core::eval::FastBytecodePop::OwesDebugOnExit(frame) => {
                    result = self
                        .ctx
                        .pop_bytecode_backtrace_token_with_result(frame, result);
                }
            }
            aux_stack.restore_current(InterpreterDriverDepth::from_suspended_callers(
                callers.suspended_len(),
            ));

            match result {
                Ok(value) => {
                    self.ctx.bc_buf.truncate(continuation.stack_after_call);
                    let current = callers.active_mut();
                    debug_assert!(self.ctx.bc_buf.len() < current.frame_limit());
                    self.ctx.bc_buf.push(value);
                    return InterpreterFrameCompletion::Resume;
                }
                Err(flow) => {
                    let (func, mut resume_pc) = {
                        let current = callers.active();
                        (current.function.code(), current.pc())
                    };
                    let aux = aux_stack.current_mut();
                    let resume = self.resume_nonlocal(
                        func,
                        &mut resume_pc,
                        &mut aux.handlers,
                        &mut aux.bind_stack,
                        flow,
                    );
                    callers.active_mut().set_pc(resume_pc);
                    match resume {
                        Ok(()) => return InterpreterFrameCompletion::Resume,
                        Err(flow) => result = Err(flow),
                    }
                }
            }
        }
    }

    /// Perform the common GNU `Breturn` transition without packaging the value
    /// as an `EvalResult` or entering generic unwind machinery.
    ///
    /// Env-less iterative frames normally leave no specpdl entries. A frame
    /// that does have outstanding dynamic state is classified explicitly and
    /// handed back to `complete_interpreter_frame_chain`; this fast path never
    /// approximates or skips an unwind.
    #[inline(always)]
    /// The cursor stays LIVE through this fast path (GNU keeps `top` in a
    /// register across `Breturn`): every stack mutation goes through it, the
    /// context sees nothing, and only the `Exit`/`NeedsSlowCleanup` outcomes
    /// require the caller to publish before leaving the driver's register
    /// state. Nothing here allocates or reaches a GC safe point.
    #[doc(hidden)]
    fn complete_interpreter_frame_value(
        &mut self,
        cursor: &mut StackCursor,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        value: Value,
    ) -> InterpreterValueCompletion {
        if callers.has_no_suspended_callers() {
            return InterpreterValueCompletion::Exit(value);
        }

        // Read everything needed from the ACTIVE frame before popping it: after
        // `leave_callee` the top of the stack is the caller, not this frame.
        // Nothing here needs this frame's position: after the pop the caller's
        // own field is authoritative, and no boundary needs publishing until
        // it is read at the next driver header or boundary.
        let (cleanup, frame_base) = {
            let current = callers.active();
            (current.cleanup, current.frame_base())
        };
        #[cfg(debug_assertions)]
        let entry_lexenv = callers.active().entry_lexenv;
        #[cfg(debug_assertions)]
        debug_assert!(
            lexenv_tail_reachable(self.ctx.lexenv, entry_lexenv),
            "env-less iterative bytecode frame changed ctx.lexenv beyond defvar markers"
        );

        // ConditionFrame has no Drop and truncation cannot run Lisp or GC.
        // Do it before classifying the specpdl state so the slow fallback has
        // exactly the same observable unwind state as the generic path.
        self.ctx
            .truncate_condition_stack(cleanup.condition_stack_base());
        // GNU `Breturn` tests `backtrace_debug_on_exit` BEFORE its
        // `specpdl_ptr--` (`src/bytecode.c:825-828`) because the debugger's
        // return value replaces the call's.  This return has no way to carry a
        // replaced value or a nonlocal exit, so a flagged frame is part of the
        // ineligibility test rather than something the pop discovers: the
        // frame this return pops is the one immediately below the callee's
        // base, which the line above just proved is the specpdl top.
        // Only a callee frame reaches this point (the entry frame returned
        // `Exit` above), and a callee frame's base sits exactly one above the
        // backtrace entry its Bcall pushed -- the invariant its parked token
        // already relies on -- so the subtraction cannot underflow.
        let returning_frame = cleanup.specpdl_base() - 1;
        if self.ctx.specpdl.len() != cleanup.specpdl_base()
            || self
                .ctx
                .backtrace_frame_wants_debug_on_exit(returning_frame)
        {
            return InterpreterValueCompletion::NeedsSlowCleanup(value);
        }

        // SAFETY: the empty caller stack returned `Exit` above, and no code
        // between that proof and this pop can mutate `callers`.  GNU's
        // `Breturn` likewise restores its already-proven saved frame directly.
        // SAFETY-equivalent by construction now: `leave_callee` returns `None`
        // only when there is no suspended caller, which the guard above already
        // rejected. The old unchecked pop existed because the caller frame had
        // to be COPIED back into `current`; there is nothing to copy any more.
        let continuation = callers
            .leave_callee()
            .expect("a suspended caller was proven above");
        // No Context release here: after the pop the caller's own
        // `bytecode_position` field is authoritative, and the driver reloads
        // it at the next loop header. Nothing between this pop and that
        // reload can run Lisp or native code; every such boundary publishes
        // the active frame's field itself (see the publish sites in
        // `run_loop`). The slow path publishes the caller's position in
        // finish_interpreter_frame before its cleanup can run Lisp.
        self.leave_bytecode_call_depth();
        // The eligibility gate above asked `backtrace_debug_on_exit` about
        // exactly this index, so the checking pop would ask a second time on
        // the interpreter's hottest return.
        self.ctx
            .pop_fast_bytecode_backtrace_frame_unchecked(continuation.backtrace);
        aux_stack.restore_current(InterpreterDriverDepth::from_suspended_callers(
            callers.suspended_len(),
        ));
        // GNU Breturn value delivery on the live cursor: the result lands in
        // the consumed function-operand slot, everything above is discarded.
        // SAFETY: `stack_after_call = args_start - 1 < frame_base <= current len`,
        // so `base.add(after)` is in-bounds and setting `top = dst.add(1)`
        // discards the callee frame and its arguments in one pointer store.
        let after = continuation.stack_after_call;
        debug_assert!(after < frame_base);
        debug_assert!(after < cursor.len_slots());
        unsafe {
            let dst = cursor.base.add(after);
            dst.write(value);
            cursor.top = dst.add(1);
        }
        debug_assert!(cursor.len_slots() <= callers.active().frame_limit());
        InterpreterValueCompletion::Resume
    }

    /// Resolve and dispatch one `Op::Call` after the depth guard has entered.
    ///
    /// `Enter` deliberately leaves the backtrace frame open; the iterative
    /// driver closes it when the callee returns.  Every other target completes
    /// synchronously and preserves the existing call protocol.
    // inline(always): same both-instantiations story as
    // install_iterative_interpreter_frame (measured +60 Ir/call outlined).
    #[inline(always)]
    #[doc(hidden)]
    fn dispatch_interpreter_stack_call(
        &mut self,
        func_val: Value,
        args_start: usize,
        nargs: usize,
        target: ResolvedStackCallTarget,
    ) -> InterpreterStackCall {
        match target {
            ResolvedStackCallTarget::Interpreter { call } => {
                let view = call.code_view();
                let callee = call.callee();
                let func = callee.code();
                let callee = callee.value();
                let backtrace = self
                    .ctx
                    .push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
                InterpreterStackCall::Enter {
                    callee: PreparedInterpreterCallee::new(callee, func, view),
                    root_slot: ConsumedCallOperandRootSlot::from_args_start(args_start),
                    nargs,
                    backtrace,
                }
            }
            ResolvedStackCallTarget::ByteCode { callee } => {
                let func = callee.code();
                let mut callee = callee.value();
                let backtrace = self
                    .ctx
                    .push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
                match self.dispatch_bytecode_tier(func, args_start, nargs, &mut callee) {
                    BytecodeStackCallDispatch::Interpret => {
                        if self.can_enter_interpreter_frame_iteratively(func, nargs) {
                            InterpreterStackCall::Enter {
                                callee: PreparedInterpreterCallee::new(
                                    callee,
                                    func,
                                    ActiveCodeView::of(func),
                                ),
                                root_slot: ConsumedCallOperandRootSlot::from_args_start(args_start),
                                nargs,
                                backtrace,
                            }
                        } else {
                            let result =
                                self.execute_from_stack_args(func, args_start, nargs, callee);
                            let result = self.ctx.dispatch_signal_result_if_needed(result);
                            InterpreterStackCall::Complete(
                                self.ctx
                                    .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result),
                            )
                        }
                    }
                    BytecodeStackCallDispatch::InterpretRelocated => {
                        let func = callee.get_bytecode_data().unwrap_or(func);
                        if self.can_enter_interpreter_frame_iteratively(func, nargs) {
                            InterpreterStackCall::Enter {
                                callee: PreparedInterpreterCallee::new(
                                    callee,
                                    func,
                                    ActiveCodeView::of(func),
                                ),
                                root_slot: ConsumedCallOperandRootSlot::from_args_start(args_start),
                                nargs,
                                backtrace,
                            }
                        } else {
                            let result =
                                self.execute_from_stack_args(func, args_start, nargs, callee);
                            let result = self.ctx.dispatch_signal_result_if_needed(result);
                            InterpreterStackCall::Complete(
                                self.ctx
                                    .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result),
                            )
                        }
                    }
                    BytecodeStackCallDispatch::Complete(result) => {
                        let result = self.ctx.dispatch_signal_result_if_needed(result);
                        InterpreterStackCall::Complete(
                            self.ctx
                                .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result),
                        )
                    }
                }
            }
            ResolvedStackCallTarget::Builtin { callee } => InterpreterStackCall::Complete(
                /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                unsafe {
                    Self::call_resolved_builtin_from_stack_args(
                        self.ctx, func_val, args_start, nargs, callee,
                    )
                },
            ),
            ResolvedStackCallTarget::BuiltinLeaf { callee, leaf } => {
                InterpreterStackCall::Complete(
                    /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                    unsafe {
                        Self::call_builtin_leaf_from_stack_args(
                            self.ctx, func_val, args_start, nargs, callee, leaf,
                        )
                    },
                )
            }
            ResolvedStackCallTarget::Generic => {
                let bt_base = self.ctx.specpdl.len();
                let backtrace = self
                    .ctx
                    .push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
                let root = CallableRoot::Witnessed(RootedCallable::from_backtrace(
                    &*self.ctx, bt_base, func_val,
                ));
                let result =
                    self.call_function_untraced_from_stack(root, func_val, args_start, nargs);
                let result = self.ctx.dispatch_signal_result_if_needed(result);
                InterpreterStackCall::Complete(
                    self.ctx
                        .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result),
                )
            }
        }
    }

    /// Consult adaptive tiers only when this VM can reach one.
    ///
    /// The policy branch is deliberately here, before the out-of-line Context
    /// dispatcher: an interpreter-only process performs neither a function
    /// call nor a per-function atomic heat/feedback operation on Bcall.
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) fn dispatch_bytecode_tier(
        &mut self,
        func: &ByteCodeFunction,
        args_start: usize,
        nargs: usize,
        callee: &mut Value,
    ) -> BytecodeStackCallDispatch {
        #[cfg(feature = "jit")]
        if self.bytecode_tier_policy == BytecodeTierPolicy::InterpreterOnly
            || self.bcall_tier_skipped
        {
            return BytecodeStackCallDispatch::Interpret;
        }
        #[cfg(feature = "jit")]
        if self.ctx.legacy_jit_withdrawn() {
            if self.ctx.cached_nmjit_era.is_none() {
                return BytecodeStackCallDispatch::Interpret;
            }
            // Open-era `nmjit` dispatch on Bcall (`Slice 3.2b`):
            // `dispatch_bytecode_call_from_stack` routes strictly to `nmjit`
            // (never legacy JIT) when `legacy_jit_withdrawn()` is true.
            return self
                .ctx
                .dispatch_bytecode_call_from_stack(func, args_start, nargs, callee);
        }

        self.ctx
            .dispatch_bytecode_call_from_stack(func, args_start, nargs, callee)
    }

    /// OSR at a hot back-edge of the frame at `frame_base`: transfer the rest
    /// of the call into native code entered at the loop header `target`, the
    /// frame's published operand stack and current auxiliary bindings as its
    /// entry state. Out of line: the driver expands its branch macro at several
    /// sites, and this cold path inlined at each of them cost the hot loop
    /// its register allocation.
    ///
    /// A precise deopt means a guard failed after the native loop had run
    /// iterations -- buffer edits, variable stores, calls -- so the frame's
    /// pre-transfer stack is stale and interpreting on from it would run those
    /// iterations again. OSR captures the operand stack, binding stack and pc
    /// of this frame. Either driver installs both stacks in place and
    /// continues at the pc when the handler shape is unchanged. The verified
    /// driver also requires the live depth to equal the proof at that pc:
    /// it has no frame-depth check. A HOF resume continues at the next
    /// instruction, two slots down, so it also requires `Call(2)` and the
    /// proof at that post-call depth. A stack that fails either check finishes
    /// through [`Self::run_resumed_frame_latched`] on the checked driver. The
    /// suspended interpreter frame retains final
    /// cleanup ownership on the in-place path. State the checked driver
    /// could not adopt finishes in a resumed frame on a guarded stack. That
    /// frame stays latched while the leaf is still cached, and may transfer
    /// again when the deopt retired it.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    fn osr_transfer<const VERIFIED: bool>(
        &mut self,
        func: &ByteCodeFunction,
        frame_base: usize,
        target: usize,
        aux_stack: &mut InterpreterFrameAuxStack,
    ) -> OsrOutcome {
        use crate::emacs_core::jit::cache::OsrProbe;
        use crate::emacs_core::jit::compile::{DeoptResume, NativeRun, take_pending_flow};
        // The OSR leaf is compiling in the background (`jit::bg`): interpret
        // on, and look again at the next hot wrap; no snapshot, no latch.
        if crate::emacs_core::jit::cache::osr_compile_in_flight(func, target) {
            return OsrOutcome::Interpret {
                pc: target,
                retry: OsrRetry::Allowed,
            };
        }
        // Publishing the active cursor makes the buffer's end authoritative.
        // Derive its depth and borrow the bindings here, keeping both out of
        // the branch macro's hot register allocation.
        let snapshot: Vec<Value> = self.ctx.bc_buf[frame_base..].to_vec();
        let bind_stack = &mut aux_stack.current_mut().bind_stack;
        let entry_spec_depth = self.ctx.specpdl.len();
        let ctx_ptr: *mut crate::emacs_core::eval::Context = &mut *self.ctx;
        // SAFETY: `ctx_ptr` is this live `Context`; the probe runs in this
        // thread under the dormant-Context contract.
        let resume = match unsafe {
            crate::emacs_core::jit::cache::try_run_osr_probe(
                ctx_ptr,
                func,
                target,
                &snapshot,
                bind_stack.as_slice(),
            )
        } {
            OsrProbe::Ran(NativeRun::Ok(bits)) => {
                return OsrOutcome::Returned(unsafe {
                    /* SAFETY: bytecode word */
                    Value::from_bits(bits)
                });
            }
            OsrProbe::Ran(NativeRun::Signal) => {
                return OsrOutcome::Flow(
                    take_pending_flow().expect("an OSR exit stashes its flow"),
                );
            }
            OsrProbe::Ran(NativeRun::DeoptAt(resume)) => resume,
            OsrProbe::Ran(NativeRun::Deopt) | OsrProbe::NoTransfer => {
                return OsrOutcome::Interpret {
                    pc: target,
                    retry: OsrRetry::Latch,
                };
            }
            // The compile just went to the background: as above.
            OsrProbe::Pending => {
                return OsrOutcome::Interpret {
                    pc: target,
                    retry: OsrRetry::Allowed,
                };
            }
        };
        let DeoptResume {
            pc,
            stack,
            handlers,
            binds,
            spec_base,
            cond_base,
            inlined,
            ..
        } = *resume;
        // A test may name another instruction at the same proven depth as
        // the call the leaf recorded. Production leaves the cell empty.
        #[cfg(test)]
        let pc = HOF_DEOPT_PC_OVERRIDE.with(|slot| slot.take().unwrap_or(pc));
        // In place only when the handler shape still matches this frame.
        // The verified monomorph also requires the one O(1) depth proof:
        // a short or deep deopt stack must not run without the frame check.
        let handler_shape_matches = handlers == 0
            && spec_base == entry_spec_depth
            && cond_base == self.ctx.condition_stack_len()
            && stack.len() <= func.max_stack().get();
        let depth_matches =
            !VERIFIED || Self::resume_trusts_stack_proof(func, pc, stack.len(), handlers);
        // A verified HOF resume continues at `pc + 1` with two fewer slots.
        // That is sound only for `Call(2)` whose post-call depth is proven.
        // A deopt map that names another op falls through to the latched
        // checked resume, which rechecks `(pc + 1, len - 2)` itself.
        let hof_post_call_ok = !VERIFIED
            || inlined.as_ref().is_none_or(|inlined| {
                inlined.hof.is_none() || Self::verified_hof_in_place_ok(func, pc, stack.len())
            });
        if handler_shape_matches && depth_matches && hof_post_call_ok {
            #[cfg(test)]
            if VERIFIED {
                VERIFIED_RESUME_ENTRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            bind_stack.clear();
            bind_stack.extend_from_slice(&binds);
            if let Some(inlined) = inlined {
                let result = self.ctx.grow_eval_stack(|ctx| {
                    if let Some(hof) = &inlined.hof {
                        // Mapping owns its active root frame and backtrace.
                        // The physical interpreter retains its own frame;
                        // root its evolved pre-call stack before Tier-0 runs
                        // the current callback and completes the mapping.
                        ctx.bc_buf.truncate(frame_base);
                        ctx.bc_buf.extend_from_slice(&stack);
                        let callback = inlined.frames.first().expect("validated HOF callback");
                        let value = crate::emacs_core::jit::compile::hof_runtime::resume_mapping(
                            ctx, hof, callback, cond_base,
                        )?;
                        ctx.bc_buf.truncate(frame_base + stack.len() - 3);
                        ctx.bc_buf.push(value);
                        return Ok(pc + 1);
                    }
                    let frames: Vec<_> = inlined
                        .frames
                        .iter()
                        .map(|frame| InlinedChainFrame {
                            frame: ChainFrame {
                                function: frame.function,
                                pc: frame.pc,
                                stack: &frame.stack,
                                handlers: 0,
                                binds: &frame.binds,
                            },
                            link: frame.link,
                            backtrace: frame.backtrace,
                        })
                        .collect();
                    Vm::from_context(ctx).run_resumed_chain_in_place(
                        func,
                        ChainFrame {
                            function: Value::NIL,
                            pc,
                            stack: &stack,
                            handlers,
                            binds: &binds,
                        },
                        &frames,
                        frame_base,
                        spec_base,
                        cond_base,
                    )
                });
                return match result {
                    Ok(pc) => OsrOutcome::Interpret {
                        pc,
                        retry: if crate::emacs_core::jit::cache::osr_entry_cached(func, target) {
                            OsrRetry::Latch
                        } else {
                            OsrRetry::Allowed
                        },
                    },
                    Err(flow) => OsrOutcome::Flow(flow),
                };
            }
            self.ctx.bc_buf.truncate(frame_base);
            self.ctx.bc_buf.extend_from_slice(&stack);
            // The frame owns its evolved state again, so a later transfer is
            // the same operation as a first one; allowed only when the deopt
            // retired the OSR leaf it ran.
            let retry = if crate::emacs_core::jit::cache::osr_entry_cached(func, target) {
                OsrRetry::Latch
            } else {
                OsrRetry::Allowed
            };
            return OsrOutcome::Interpret { pc, retry };
        }
        match self.ctx.grow_eval_stack(|ctx| {
            if let Some(inlined) = inlined {
                if let Some(hof) = &inlined.hof {
                    let callback = inlined.frames.first().expect("validated HOF callback");
                    let value = crate::emacs_core::jit::compile::hof_runtime::resume_mapping(
                        ctx, hof, callback, cond_base,
                    )?;
                    let mut physical_stack = stack;
                    physical_stack.truncate(physical_stack.len() - 3);
                    physical_stack.push(value);
                    return Vm::from_context(ctx).run_resumed_frame_latched(
                        func,
                        Value::NIL,
                        pc + 1,
                        &physical_stack,
                        handlers,
                        &binds,
                        spec_base,
                        cond_base,
                        true,
                    );
                }
                let frames: Vec<_> = inlined
                    .frames
                    .iter()
                    .map(|frame| InlinedChainFrame {
                        frame: ChainFrame {
                            function: frame.function,
                            pc: frame.pc,
                            stack: &frame.stack,
                            handlers: 0,
                            binds: &frame.binds,
                        },
                        link: frame.link,
                        backtrace: frame.backtrace,
                    })
                    .collect();
                return Vm::from_context(ctx).run_resumed_chain(
                    func,
                    ChainFrame {
                        function: Value::NIL,
                        pc,
                        stack: &stack,
                        handlers,
                        binds: &binds,
                    },
                    &frames,
                    spec_base,
                    cond_base,
                );
            }
            // The verified driver cannot adopt a stack the proof does not
            // name. The checked frame still runs the rest of the loop. Latch
            // another transfer only while the leaf that just deopted is
            // cached; a retired leaf (the float widening) is free to re-enter
            // at the next header. Each re-entry is one more `run_loop` on
            // the Rust stack, and it happens only after `invalidate_for_reopt`
            // retired the leaf. That stops at `max_reopts + 4`, when the
            // level reaches Interpreter and the next probe is a refusal
            // that latches this frame.
            let latch = crate::emacs_core::jit::cache::osr_entry_cached(func, target);
            Vm::from_context(ctx).run_resumed_frame_latched(
                func,
                Value::NIL,
                pc,
                &stack,
                handlers,
                &binds,
                spec_base,
                cond_base,
                latch,
            )
        }) {
            Ok(value) => OsrOutcome::Returned(value),
            Err(flow) => OsrOutcome::Flow(flow),
        }
    }

    /// Main-side `nmjit` OSR transfer at hot back-edge `target` (`Slice 3.3b`).
    ///
    /// Called ONLY from `!OWNER` (`Main`) under an open parallel era when the
    /// active frame has empty `bind_stack` and `handlers`. Probes the OSR
    /// registry BEFORE allocating any operand snapshot, executes the compiled
    /// OSR leaf via `Context::run_nmjit_osr_on_main`, and returns `OsrOutcome`
    /// directly without legacy TLS.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    fn nmjit_osr_transfer<const VERIFIED: bool>(
        &mut self,
        func: &ByteCodeFunction,
        frame_base: usize,
        target: usize,
        aux_stack: &InterpreterFrameAuxStack,
        callers: &InterpreterCallerStack,
    ) -> OsrOutcome {
        use super::super::eval::NmjitOsrMainRun;

        if !aux_stack.current_is_empty() {
            return OsrOutcome::Interpret {
                pc: target,
                retry: OsrRetry::Latch,
            };
        }
        let mut func_value = if callers.suspended_len() == 0 {
            self.ctx
                .bc_frames
                .last()
                .map(|f| f.fun)
                .unwrap_or(Value::NIL)
        } else {
            let slot = callers.active().caller_return.stack_after_call();
            self.ctx.bc_buf.get(slot).copied().unwrap_or(Value::NIL)
        };
        if !func_value
            .get_bytecode_data()
            .is_some_and(|b| std::ptr::eq(b, func))
        {
            return OsrOutcome::Interpret {
                pc: target,
                retry: OsrRetry::Latch,
            };
        }
        let entry_spec_depth = self.ctx.specpdl.len();
        let entry_cond_depth = self.ctx.condition_stack_len();
        let (pc, operands, handler_depth, retry_allowed) =
            match self
                .ctx
                .run_nmjit_osr_on_main(func, target, frame_base, &mut func_value)
            {
                NmjitOsrMainRun::Pending => {
                    return OsrOutcome::Interpret {
                        pc: target,
                        retry: OsrRetry::Allowed,
                    };
                }
                NmjitOsrMainRun::NoTransfer => {
                    return OsrOutcome::Interpret {
                        pc: target,
                        retry: OsrRetry::Latch,
                    };
                }
                NmjitOsrMainRun::Returned(val) => return OsrOutcome::Returned(val),
                NmjitOsrMainRun::Flow(flow) => return OsrOutcome::Flow(flow),
                NmjitOsrMainRun::DeoptAt {
                    pc,
                    operands,
                    handler_depth,
                    retry_allowed,
                } => (pc, operands, handler_depth, retry_allowed),
            };
        let handler_shape_matches = handler_depth == 0
            && self.ctx.specpdl.len() == entry_spec_depth
            && self.ctx.condition_stack_len() == entry_cond_depth
            && operands.len() <= func.max_stack().get();
        let depth_matches =
            !VERIFIED || Self::resume_trusts_stack_proof(func, pc, operands.len(), handler_depth);
        if handler_shape_matches && depth_matches {
            self.ctx.bc_buf.truncate(frame_base);
            self.ctx.bc_buf.extend_from_slice(&operands);
            return OsrOutcome::Interpret {
                pc,
                retry: if retry_allowed {
                    OsrRetry::Allowed
                } else {
                    OsrRetry::Latch
                },
            };
        }
        match self.ctx.grow_eval_stack(|ctx| {
            Vm::from_context(ctx).run_resumed_frame_latched(
                func,
                func_value,
                pc,
                &operands,
                handler_depth,
                &[],
                entry_spec_depth,
                entry_cond_depth,
                !retry_allowed,
            )
        }) {
            Ok(val) => OsrOutcome::Returned(val),
            Err(flow) => OsrOutcome::Flow(flow),
        }
    }

    /// Whether a resume at `start_pc` may run the verified driver.
    ///
    /// One lookup. The live operand depth must be the verifier's depth at
    /// that pc, `max_stack` must still be the limit the proof used, and the
    /// handler stack must be empty: that is the shape the in-place deopt
    /// path can prove against the live frame. A hand-assembled body has no
    /// depth table, so it stays checked. A short or deep stack stays checked.
    fn resume_trusts_stack_proof(
        func: &ByteCodeFunction,
        start_pc: usize,
        depth: usize,
        handlers: usize,
    ) -> bool {
        if handlers != 0 || !func.executes_verified_ops() {
            return false;
        }
        let max_stack = func.max_stack().get();
        if depth > max_stack {
            return false;
        }
        let Some(lazy) = func.lazy_gnu_code().as_ref() else {
            return false;
        };
        let Some(proof) = lazy.proof() else {
            return false;
        };
        proof.max_stack() == max_stack && proof.proves_depth(start_pc, depth)
    }

    /// Whether a verified HOF deopt may keep running in this frame.
    ///
    /// The in-place arm returns at `pc + 1` after dropping the function and
    /// both arguments and pushing the mapping result. `Call(2)` is the only
    /// op with that net, and the proof at the next instruction must be the
    /// post-call depth. A subtract or add that overflows is not that shape.
    #[cfg(feature = "jit")]
    fn verified_hof_in_place_ok(func: &ByteCodeFunction, pc: usize, stack_len: usize) -> bool {
        let Some(post) = stack_len.checked_sub(2) else {
            return false;
        };
        let Some(next) = pc.checked_add(1) else {
            return false;
        };
        matches!(func.executable_ops().get(pc), Some(&Op::Call(2)))
            && Self::resume_trusts_stack_proof(func, next, post, 0)
    }

    /// One active-frame load, then the matching body.
    ///
    /// `run_loop_tracked::<false>` owns setup and the inlined inactive
    /// driver. Iterative calls stay there and do not load `active_frames`.
    /// The `<true>` body is only entered when a hidden frame is already live.
    #[inline(never)]
    #[doc(hidden)]
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn run_loop(
        &mut self,
        entry_func: &ByteCodeFunction,
        frame_base: usize,
        pc: &mut usize,
        handlers: &mut HandlerStack,
        bind_stack: &mut BindStack,
        entry_osr_tried: bool,
        trust_stack_proof: bool,
    ) -> EvalResult {
        self.run_loop_with_value(
            entry_func,
            Value::NIL,
            frame_base,
            pc,
            handlers,
            bind_stack,
            entry_osr_tried,
            trust_stack_proof,
        )
    }

    #[inline(never)]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_loop_with_value(
        &mut self,
        entry_func: &ByteCodeFunction,
        entry_func_value: Value,
        frame_base: usize,
        pc: &mut usize,
        handlers: &mut HandlerStack,
        bind_stack: &mut BindStack,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))] entry_osr_tried: bool,
        trust_stack_proof: bool,
    ) -> EvalResult {
        if self.ctx.itu.active_frames_is_empty() {
            self.run_loop_tracked::<false>(
                entry_func,
                entry_func_value,
                frame_base,
                pc,
                handlers,
                bind_stack,
                entry_osr_tried,
                trust_stack_proof,
            )
        } else {
            self.run_loop_tracked::<true>(
                entry_func,
                entry_func_value,
                frame_base,
                pc,
                handlers,
                bind_stack,
                entry_osr_tried,
                trust_stack_proof,
            )
        }
    }

    #[inline(never)]
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    fn run_loop_tracked<const ITU_TRACK: bool>(
        &mut self,
        entry_func: &ByteCodeFunction,
        entry_func_value: Value,
        frame_base: usize,
        pc: &mut usize,
        handlers: &mut HandlerStack,
        bind_stack: &mut BindStack,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))] entry_osr_tried: bool,
        // True only when [`Self::resume_trusts_stack_proof`] accepted this
        // entry. A stack shorter than the proof at `start_pc` must not enter
        // the verified driver: StackRef and StackSet there index below
        // `frame_base` with no check.
        trust_stack_proof: bool,
    ) -> EvalResult {
        #[cfg(test)]
        let _run_loop_depth = RunLoopDepthGuard::enter();
        crate::emacs_core::subr::leaf::debug_assert_no_leaf_active!("the bytecode interpreter");
        // Sealed-dispatch safety gate. The driver fetches instructions without
        // a per-op bound check, which is sound only for `seal_ops`-normalized
        // code (trailing `Return`, in-bounds branch targets, in-range
        // constant indices). The `ops_sealed` marker is set exclusively by
        // the decode installers, so a hand-assembled chunk is rejected here,
        // once per driver entry, before any unchecked fetch — inferring
        // sealedness from the instructions themselves would trust exactly the
        // data the seal exists to prove.
        if !entry_func.executes_sealed_ops() {
            return Err(invalid_bytecode_flow());
        }
        // Owner mode runs the verified monomorph only: the entry admission
        // (owner_local.rs) requires a decoded, verified body, so this is a
        // contract fault, not a path. Checked in release too, once per
        // driver entry: the verified monomorph's unchecked fetches on an
        // unverified body are unsound, and a detached owner has no heap for a
        // signal's data, so the fault fails closed.
        let owner_mode = self.owner_mode_active();
        assert!(
            !owner_mode || (trust_stack_proof && entry_func.executes_verified_ops()),
            "neovm internal error: owner-mode interpreter entered on an unverified body \
             (the entry admission checks `executes_verified_ops` under the ticket)"
        );

        let entry_ops = entry_func.executable_ops();
        let entry_ops_ptr = std::ptr::NonNull::from(entry_ops).cast::<Op>();
        debug_assert!(*pc <= entry_ops.len());
        // SAFETY: `*pc <= entry_ops.len()`, validated at driver entry.
        let entry_pc_ptr = unsafe { entry_ops_ptr.as_ptr().add(*pc) };
        let entry_constants = entry_func.constants();
        let entry_frame = InterpreterFrame {
            function: InterpreterFunction::from_func_and_value(entry_func, entry_func_value),
            ops_ptr: entry_ops_ptr,
            constants_ptr: entry_constants.as_ptr(),
            frame_base: pack_frame_index_u32(frame_base),
            constants_len: entry_constants.len().min(u32::MAX as usize) as u32,
            // The charge that entered the driver is already published in the
            // Context mirror; the entry frame carries the same position.
            bytecode_position: self.ctx.bytecode_stack_position,
            #[cfg(feature = "jit")]
            resume: InterpreterResumePoint::from_ptr(entry_pc_ptr, entry_osr_tried),
            #[cfg(not(feature = "jit"))]
            pc_ptr: entry_pc_ptr,
            cleanup: InterpreterFrameCleanup::ENTRY,
            caller_return: InterpreterCallerReturn::ENTRY,
            #[cfg(debug_assertions)]
            entry_lexenv: Value::NIL,
        };
        // Most bytecode bodies make no nested bytecode call, so begin without
        // allocating. The first iterative Bcall grows this once and thereafter
        // gets Vec's single-representation push/pop path; SmallVec's repeated
        // inline-vs-spilled branch was measurable on every Bcall/Breturn.
        let stacks = self.ctx.interpreter_stacks.take();
        let mut callers = InterpreterCallerStack::with_storage(stacks.frames, entry_frame);
        // GNU bytecode.c keeps one unsigned quit counter for the whole
        // exec_byte_code driver. setup_frame/Breturn do not save or reset it.
        let mut quitcounter = 1;
        let mut aux_stack = InterpreterFrameAuxStack::with_suspended(
            std::mem::take(handlers),
            std::mem::take(bind_stack),
            stacks.suspended,
        );

        // `ITU_TRACK` is the entry classification. An activation enters a
        // nested VM and pops before this driver resumes; iterative bytecode
        // calls do not push activations, so the monomorph stays valid across
        // Bcall and Breturn. The false monomorph does not load
        // `active_frames` and inlines the inactive verified driver next to
        // this setup. Checked, owner, and ITU-active copies stay out of line
        // so they do not compete for the verified fetch.
        let result = if ITU_TRACK {
            if owner_mode {
                self.run_itu_interpreter::<true, true>(
                    &mut callers,
                    &mut aux_stack,
                    &mut quitcounter,
                )
            } else if trust_stack_proof && entry_func.executes_verified_ops() {
                self.run_itu_interpreter::<true, false>(
                    &mut callers,
                    &mut aux_stack,
                    &mut quitcounter,
                )
            } else {
                self.run_itu_interpreter::<false, false>(
                    &mut callers,
                    &mut aux_stack,
                    &mut quitcounter,
                )
            }
        } else if owner_mode {
            self.run_owner_interpreter(&mut callers, &mut aux_stack, &mut quitcounter)
        } else if trust_stack_proof && entry_func.executes_verified_ops() {
            self.run_interpreter_driver::<true, false, false>(
                &mut callers,
                &mut aux_stack,
                &mut quitcounter,
            )
        } else {
            self.run_checked_interpreter(&mut callers, &mut aux_stack, &mut quitcounter)
        };
        *pc = callers.active().pc();
        let (entry_handlers, entry_bind_stack) = aux_stack.take_entry();
        *handlers = entry_handlers;
        *bind_stack = entry_bind_stack;
        self.ctx.interpreter_stacks.give_back(InterpreterStacks {
            frames: callers.into_storage(),
            suspended: aux_stack.into_suspended(),
        });
        result
    }

    /// Checked driver, out of line from `run_loop_tracked`.
    ///
    /// `#[inline(always)]` on `run_interpreter_driver` still inlines this
    /// monomorph into this function. It must not be inlined into
    /// `run_loop_tracked`: the verified fetch keeps the ops pointer and the
    /// jump table in registers only when the checked copy is not competing
    /// for them.
    #[inline(never)]
    #[cold]
    fn run_checked_interpreter(
        &mut self,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        driver_quitcounter: &mut u8,
    ) -> EvalResult {
        self.run_interpreter_driver::<false, false, false>(callers, aux_stack, driver_quitcounter)
    }

    /// Owner-mode driver (INTERPRETER-r0 step 1), out of line from
    /// `run_loop_tracked` for the same reason as the checked driver: the serial
    /// verified fetch keeps its registers only when no other copy competes.
    #[inline(never)]
    fn run_owner_interpreter(
        &mut self,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        driver_quitcounter: &mut u8,
    ) -> EvalResult {
        let result = self.run_interpreter_driver::<true, true, false>(
            callers,
            aux_stack,
            driver_quitcounter,
        );
        self.owner_flush_counters();
        result
    }

    /// Activated ITU driver copies stay out of the inactive verified driver's
    /// protected inline body, just like checked and owner execution. A mode
    /// override cannot disable tracking for an activation that is still live.
    #[inline(never)]
    fn run_itu_interpreter<const VERIFIED: bool, const OWNER: bool>(
        &mut self,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        driver_quitcounter: &mut u8,
    ) -> EvalResult {
        let result = self.run_interpreter_driver::<VERIFIED, OWNER, true>(
            callers,
            aux_stack,
            driver_quitcounter,
        );
        if OWNER {
            self.owner_flush_counters();
        }
        result
    }

    /// Owner mode: the closing-runtime sample (`Control::lifecycle` takes the
    /// scheduler lock, so the fast path takes it once per 1024 polls).
    #[cold]
    #[inline(never)]
    fn owner_lifecycle_closing(&mut self) -> bool {
        match &mut self.owner {
            Some(port) => port.lifecycle_closing(),
            None => false,
        }
    }

    /// Run every eligible Tier-0 bytecode frame in one GNU-shaped dispatcher.
    ///
    /// `Bcall` installs a child and `Breturn` restores its caller inside the
    /// same driver.  Frame transitions therefore cannot accidentally grow the
    /// Rust call stack or package the hot path in a general control-flow enum.
    /// The `'frame` loop is the typed equivalent of GNU bytecode.c's
    /// `setup_frame`/`Breturn` jumps; the inner loop remains opcode dispatch.
    #[inline(always)]
    #[doc(hidden)]
    fn run_interpreter_driver<const VERIFIED: bool, const OWNER: bool, const ITU_ACTIVE: bool>(
        &mut self,
        callers: &mut InterpreterCallerStack,
        aux_stack: &mut InterpreterFrameAuxStack,
        driver_quitcounter: &mut u8,
    ) -> EvalResult {
        let phase = self.sole_owner.driver();
        // Owner mode: the two poll words, captured once (owner_mode.rs).
        let owner_words = if OWNER {
            self.owner.as_ref().map(|port| port.poll_words())
        } else {
            None
        };
        // Owner mode: `Control::close()` raises no hint, so every 1024th poll
        // samples the lifecycle (the section's `interrupt_pending` cadence).
        let mut owner_polls: u32 = 0;
        // Owner mode counts dispatches in this local (a register or a stack slot
        // of the driver, not a read-modify-write through `self` per opcode) and
        // adds it to `owner_dispatches` at every exit; `run_owner_interpreter`
        // flushes that to the port. The count stays exact (lead #18037 T8).
        let mut owner_dispatches: u64 = 0;
        macro_rules! flush_owner_dispatches {
            () => {
                if OWNER {
                    self.owner_dispatches += std::mem::take(&mut owner_dispatches);
                }
            };
        }
        // Capture guards are synchronous and private: callbacks finish their
        // nested scopes before this driver resumes. A reentrant driver checks
        // its own enclosing scope, so this local policy is valid for this call.
        let observe_collections = neovm_value::tagged::collection_reads::reads_need_observation();
        // A6, extended across frames: base+len of the operand stack live in
        // registers for the whole DRIVER, not just one frame (GNU keeps
        // top/pc in locals across setup_frame/Breturn, bytecode.c). Escapes
        // publish and reacquire; the iterative Bcall/Breturn transitions keep
        // the cursor live.
        // SAFETY: the VM driver exclusively operates on `self.ctx.bc_buf` and
        // publishes the cursor before every escape or GC-capable call.
        let (mut cursor, mut phase) = unsafe { RunLoopCursor::acquire(self, phase) }.into_parts();
        let mut published;
        macro_rules! publish_phase {
            () => {
                // SAFETY: `cursor` was acquired from `self` and `self.ctx.bc_buf`
                // has not been reallocated or mutated externally while live.
                published = unsafe {
                    RunLoopCursor {
                        operands: cursor,
                        phase,
                    }
                    .publish(self)
                }
            };
        }
        // Rejoin reacquires the cursor. It must not name `frame_base`: this
        // macro is outside the `'frame` loop, and a return already truncated
        // the operand stack below the frame that just exited. The same-frame
        // backstop is `rejoin_phase_checked!`, defined after `frame_base` is
        // bound. `resume_flow!` uses the raw rejoin so a signal does not
        // re-enter `invalid_bytecode!`.
        macro_rules! rejoin_phase_raw {
            () => {
                // SAFETY: `self` is the same VM whose phase was just published,
                // and every subsequent escape publishes before yielding.
                (cursor, phase) = unsafe { published.rejoin(self) }.into_parts()
            };
        }
        macro_rules! rejoin_phase {
            () => {
                rejoin_phase_raw!();
            };
        }
        'frame: loop {
            // Unpack the ACTIVE frame into locals and let the borrow end: the
            // body pushes and pops `callers`, so nothing may hold a reference
            // into it across those. This is also where a `continue 'frame`
            // lands, which is exactly where a push has just happened.
            // Copy the frame's `InterpreterFunction` handle out rather than the
            // `&ByteCodeFunction` it yields: the reference would keep `callers`
            // immutably borrowed for the whole loop body, and the cold
            // nonlocal-flow path needs `&mut callers`. The handle is a
            // `NonNull` and is `Copy`, so `func` below borrows this local.
            let (
                function,
                frame_base,
                ops_ptr,
                frame_constants_ptr,
                frame_constants_len,
                bc_position,
                mut pc_ptr,
            ) = {
                let current = callers.active();
                (
                    current.function,
                    current.frame_base(),
                    current.ops_ptr(),
                    current.constants_ptr,
                    current.constants_len,
                    current.bytecode_position,
                    current.pc_ptr(),
                )
            };
            // The frame's position is the GNU `bc->fp` of this frame. The
            // Context mirror tracks it only at boundaries: every point below
            // that can run Lisp or native code (poll, GC/quit safepoint,
            // non-iterative call, signal/unwind, debugger) publishes this
            // local first, so re-entrant code charges from exactly the state
            // GNU's bc->fp would hold there.
            //
            // Do NOT eagerly untag `function.code()` here: the hot `VERIFIED`
            // loop never needs `&ByteCodeFunction` except on cold/fallback
            // paths, and deferring untagging removes both the tag test and the
            // hoisted `jit_runtime` address calculation from every `Bcall` and
            // `Breturn`.
            //
            // The live constant pool: when `bytecode_constants_mutation_epoch() == 0`,
            // no bytecode constants vector has ever been mutated and no reader
            // `slot_objects.slots` vector has ever been installed anywhere in the
            // process, so the pre-resolved `(frame_constants_ptr, frame_constants_len)`
            // stored in the 64-byte frame is bit-for-bit identical to
            // `slot_objects.constants` without touching `ConstantStorage`.
            let mut constants: &[Value] =
                if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() == 0 {
                    // SAFETY: minted from the frame's immutable `ByteCodeFunction`
                    // which stays rooted for the frame's lifetime.
                    unsafe {
                        std::slice::from_raw_parts(
                            frame_constants_ptr,
                            frame_constants_len as usize,
                        )
                    }
                } else {
                    let (ptr, len) = reload_frame_constants_parts(function);
                    // SAFETY: `ptr..ptr+len` is the active frame's live constants slice.
                    unsafe { std::slice::from_raw_parts(ptr, len) }
                };
            macro_rules! pc_index {
                () => {
                    // SAFETY: `pc_ptr` always points within `[ops_ptr, ops_ptr.add(ops.len())]`.
                    unsafe { pc_ptr.offset_from_unsigned(ops_ptr) }
                };
            }
            macro_rules! set_pc_index {
                ($idx:expr) => {{
                    let idx: usize = $idx;
                    debug_assert!(idx <= function.code().executable_ops().len());
                    // SAFETY: every target is sealed/validated `<= ops.len()`.
                    pc_ptr = unsafe { ops_ptr.add(idx) };
                }};
            }
            // `ITU_ACTIVE` is const. The false monomorph must not keep a
            // runtime Option test on the opcode or frame path.
            let itu_source_depth = if ITU_ACTIVE {
                if callers.suspended_len() == 0 {
                    self.ctx
                        .bc_frames
                        .last()
                        .filter(|frame| frame.base == frame_base)
                        .and_then(|frame| self.ctx.itu.vm_source_depth(frame_base, frame.fun))
                } else {
                    None
                }
            } else {
                None
            };
            // F-I2 must visit every original instruction, including handlers
            // ordinarily combined by the straight-line dispatch shortcuts.
            #[cfg(any(test, feature = "test-support"))]
            let allow_skip_ops = !resumed_chain_probe::armed();
            #[cfg(not(any(test, feature = "test-support")))]
            let allow_skip_ops = true;
            let allow_skip_ops = if ITU_ACTIVE {
                allow_skip_ops && itu_source_depth.is_none()
            } else {
                allow_skip_ops
            };

            macro_rules! stk {
                () => {
                    cursor
                };
            }

            // Operands the active frame owns.  GNU's BYTE_CODE_SAFE checks
            // underflow against the frame's `stack_base`, never against the
            // buffer: whatever lies beneath the frame (a bytecode caller's
            // operands, or the arguments the interpreter parks on the same
            // stack) is not this frame's to read or pop.  The base is an
            // argument because the cursor outlives iterative frame changes.
            macro_rules! depth {
                ($frame_base:expr) => {
                    cursor.len_slots() - $frame_base
                };
            }

            // TWO MEASURED DEAD ENDS (2026-09-11). Read both before shrinking
            // this further.
            //
            // 1. Collapsing the 253 emitted copies of this dispatch into one
            //    point (`break 'ops flow` out of a value-returning labelled
            //    loop) shrinks `run_loop` a further 20.3%, to 97,756 bytes --
            //    and is SLOWER: rust-lsp-typing +1.37% cycles, magit +1.49%,
            //    with instructions up 1.0009-1.0012x from spilling the flow.
            // 2. Folding `ResumeOp` into `ResumeFrame` to drop one arm from
            //    each site, plus moving the invalid-bytecode trace's argument
            //    setup out of line, removes 525 bytes -- and cost
            //    rust-lsp-typing +5.5% CYCLES at 1.0011x the instructions,
            //    while org-editing did not move at all.
            //
            // That second one is the cautionary tale: a 0.4% SHRINK bought a
            // 5.5% slowdown on one scenario and nothing on another. Below some
            // size, changes here are not optimisations but a lottery on code
            // layout, and a result that does not reproduce across scenarios is
            // layout noise. What did work was bulk: moving `resume_flow!`'s
            // body out removed 25,395 bytes at once and won consistently
            // (-2.4% / -1.6% / -0.4% cycles on three scenarios). Judge changes
            // here in CYCLES, on more than one scenario, and do not trust a
            // small win.
            //
            // Resume nonlocal flow at the innermost VM handler, or propagate out
            // of run_loop. The cursor must be PUBLISHED before this runs:
            // resume_nonlocal truncates bc_buf to the handler's stack height and
            // can run unwind-protect cleanup forms (arbitrary Lisp / GC).
            macro_rules! resume_flow {
                ($flow:expr) => {{
                    // Owner mode: the unwind (handlers, cleanup forms, the
                    // debugger) is the serial path under a ticket, and the
                    // ticket comes FIRST, before the argument is evaluated.
                    // A Flow the argument builds (an error's data, its message
                    // string: `invalid_bytecode_flow`, `signal`, a throw) is
                    // then allocated attached, never on the detached owner,
                    // whose thread has no heap. A Flow built earlier was built
                    // attached, and its in-flight pin is in the owner's
                    // published roots (`collect_in_flight_roots`), so the
                    // request holds nothing else outside the published prefix.
                    // An exit leaves the owner attached; a resume gives it back.
                    if OWNER {
                        self.owner_ticket_begin(&(), owner_dispatches);
                    }
                    let flow: Flow = $flow;
                    match self.resume_flow_out_of_line(
                        pc_index!(),
                        aux_stack,
                        callers,
                        flow,
                    ) {
                        ResumeFlowOutcome::ResumeOp(next_pc) => {
                            set_pc_index!(next_pc);
                            if OWNER {
                                self.owner_ticket_end_or_abort();
                            }
                            rejoin_phase_raw!();
                            #[allow(unused_assignments)]
                            if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() != 0
                            {
                                let (ptr, len) = reload_frame_constants_parts(function);
                                // SAFETY: `ptr..ptr+len` is the active frame's live constants slice.
                                constants = unsafe { std::slice::from_raw_parts(ptr, len) };
                            }
                            continue;
                        }
                        ResumeFlowOutcome::ResumeFrame => {
                            if OWNER {
                                self.owner_ticket_end_or_abort();
                            }
                            rejoin_phase_raw!();
                            continue 'frame;
                        }
                        ResumeFlowOutcome::Exit(result) => {
                            published.finish();
                            flush_owner_dispatches!();
                            return result;
                        }
                    }
                }};
            }

            macro_rules! complete_value {
                ($value:expr) => {{
                    let value = $value;
                    // The fast Breturn keeps the cursor live; only leaving the
                    // driver (Exit) or entering the generic unwind machinery
                    // (chain) publishes, and a chain Resume reacquires.
                    //
                    // The returning frame's resume point is saved only on the
                    // two outcomes that can still read it, and both leave it
                    // the active frame (`complete_interpreter_frame_value`
                    // decides them before `leave_callee`).  `Resume` pops the
                    // frame at once, so a store there was dead: GNU's
                    // `Breturn` never writes the returning `bc_frame`'s pc.
                    match self.complete_interpreter_frame_value(
                        &mut cursor,
                        callers,
                        aux_stack,
                        value,
                    ) {
                        InterpreterValueCompletion::Resume => continue 'frame,
                        InterpreterValueCompletion::Exit(value) => {
                            // The entry frame: `run_loop` hands its pc back.
                            callers.active_mut().save_pc_ptr(pc_ptr);
                            publish_phase!();
                            published.finish();
                            flush_owner_dispatches!();
                            return Ok(value);
                        }
                        InterpreterValueCompletion::NeedsSlowCleanup(value) => {
                            callers.active_mut().save_pc_ptr(pc_ptr);
                            publish_phase!();
                            // Owner mode: `Return` popped VALUE off the
                            // published prefix; the request carries it.
                            if OWNER {
                                self.owner_ticket_begin(&value, owner_dispatches);
                            }
                            match self.complete_interpreter_frame_chain(
                                callers,
                                aux_stack,
                                Ok(value),
                            ) {
                                InterpreterFrameCompletion::Resume => {
                                    if OWNER {
                                        self.owner_ticket_end_or_abort();
                                    }
                                    rejoin_phase!();
                                    continue 'frame;
                                }
                                InterpreterFrameCompletion::Exit(result) => {
                                    published.finish();
                                    flush_owner_dispatches!();
                                    return result;
                                }
                            }
                        }
                    }
                }};
            }

            macro_rules! return_value {
                ($value:expr) => {{
                    let value = $value;
                    complete_value!(value)
                }};
            }

            macro_rules! ensure_stack_push_capacity {
                () => {{
                    debug_assert!(
                        !VERIFIED
                            || cursor.len_slots() < frame_base + function.code().max_stack().get(),
                        "verified bytecode exceeded its proven max_stack"
                    );
                    if !VERIFIED
                        && cursor.len_slots() >= frame_base + function.code().max_stack().get()
                    {
                        let func = function.code();
                        let invalid_pc = pc_index!().saturating_sub(1);
                        let stack_len = cursor.len_slots();
                        let frame_limit = frame_base + func.max_stack().get();
                        publish_phase!();
                        trace_invalid_bytecode_site(
                            func,
                            "push-frame-limit",
                            invalid_pc,
                            frame_base,
                            frame_limit,
                            stack_len,
                            func.executable_ops().get(invalid_pc),
                        );
                        resume_flow!(invalid_bytecode_flow())
                    }
                }};
            }

            macro_rules! stk_push {
            ($val:expr) => {{
                let v = $val;
                #[cfg(debug_assertions)]
                if v.is_string() {
                    let ptr = v.as_string_ptr().unwrap();
                    let hdr =
                        unsafe { &(*(ptr as *const neovm_value::tagged::header::StringObj)).header };
                    if !matches!(hdr.kind, neovm_value::tagged::header::HeapObjectKind::String) {
                        panic!(
                            "BC_BUF PUSH BUG: pushing corrupt string {:#x} (ptr {:?}, kind={:?}) \
                             at pc={}, op={:?}, bc_buf.len()={}, frame_base={}",
                            v.bits(),
                            ptr,
                            hdr.kind,
                            pc_index!().saturating_sub(1),
                            function.code().executable_ops().get(pc_index!().saturating_sub(1)),
                            cursor.len_slots(),
                            frame_base,
                        );
                    }
                }
                ensure_stack_push_capacity!();
                // SAFETY: len < frame_limit <= bc_buf capacity (run_frame
                // reserved frame_limit up front).
                unsafe { cursor.push_unchecked(v) };
            }};
        }

            macro_rules! vm_try {
                ($expr:expr) => {{
                    publish_phase!();
                    // Owner mode: the operation's operands are on the
                    // published prefix; nothing else is held.
                    if OWNER {
                        self.owner_ticket_begin_for_op(
                            &(),
                            function
                                .code()
                                .executable_ops()
                                .get(pc_index!().saturating_sub(1)),
                            constants,
                            owner_dispatches,
                        );
                    }
                    let result = $expr;
                    let result = if OWNER {
                        self.owner_ticket_end(&result).and(result)
                    } else {
                        result
                    };
                    rejoin_phase_checked!();
                    match result {
                        Ok(value) => value,
                        Err(flow) => {
                            publish_phase!();
                            resume_flow!(flow)
                        }
                    }
                }};
            }

            // For NON-ESCAPING fallible helpers only (no bc_buf access, no GC
            // safe point, no Lisp): evaluates $expr with the cursor live so it
            // may read operands straight off the stack slice; publishes only on
            // the error path (resume_flow requires it).
            // GNU's Bcall runs maybe_quit unconditionally; its fast path is
            // loads-only, so evaluate that condition with the cursor LIVE and
            // pay the publish/reacquire pair only when the poll actually has
            // work (quit pending, profiler tick, throw-on-input armed).
            // Owner mode poll edge (INTERPRETER-r0 §1 item 1, §2): two atomic
            // loads and the attention word; the slow path writes the cursor
            // back to `bc_buf` and the pc to the frame record, then parks or
            // delivers. Nothing is spilled on the fast path.
            macro_rules! owner_poll {
                ($position:expr) => {{
                    let pending = match owner_words.as_ref() {
                        Some(words) => words.pending(),
                        None => false,
                    };
                    owner_polls = owner_polls.wrapping_add(1);
                    let periodic = owner_polls & 1023 == 0;
                    let closing = periodic && self.owner_lifecycle_closing();
                    let global_quit =
                        periodic && self.ctx.quit_requested.has_global_quit_or_throw_flag();
                    if pending || closing || global_quit || !self.ctx.maybe_quit_hot_ok() {
                        release_bytecode_frame(self.ctx, $position);
                        callers.active_mut().save_pc_ptr(pc_ptr);
                        publish_phase!();
                        let cause = if closing {
                            super::owner_mode::OwnerPollCause::Closing
                        } else {
                            super::owner_mode::OwnerPollCause::Pending
                        };
                        match self.owner_stop_or_interrupt(cause) {
                            Ok(()) => {
                                rejoin_phase_checked!();
                            }
                            Err(flow) => resume_flow!(flow),
                        }
                    }
                }};
            }

            macro_rules! poll_quit {
                ($position:expr) => {{
                    if OWNER {
                        owner_poll!($position);
                    } else {
                        // A quit poll can run Lisp (timers, process filters,
                        // profiler) that re-enters bytecode through the mirror.
                        // The fast path cannot run Lisp, so only the slow path
                        // publishes the active frame's position.
                        if !self.ctx.maybe_quit_hot_ok() {
                            release_bytecode_frame(self.ctx, $position);
                            publish_phase!();
                            match self.ctx.maybe_quit() {
                                Ok(()) => {
                                    rejoin_phase_checked!();
                                }
                                Err(flow) => resume_flow!(flow),
                            }
                        }
                    }
                }};
            }

            macro_rules! vm_try_pure {
                ($expr:expr) => {{
                    match $expr {
                        Ok(value) => value,
                        Err(flow) => {
                            publish_phase!();
                            resume_flow!(flow)
                        }
                    }
                }};
            }

            // For non-GC, non-Lisp-reentrant primitive ops that still need the
            // owner ticket bracket in `OWNER` mode (e.g. `Memq`, `Assq`,
            // `Aref`, `Setcar`, `Get`, `Put`): keeps `StackCursor` live on the
            // serial Main monomorph (`!OWNER`) without publish/rejoin traffic,
            // while preserving exact `OWNER` ticket framing.
            macro_rules! vm_try_no_gc {
                ($expr:expr) => {{
                    if OWNER {
                        vm_try!($expr)
                    } else {
                        vm_try_pure!($expr)
                    }
                }};
            }

            macro_rules! branch_to {
                ($target:expr) => {{
                    let target: usize = $target;
                    let target_ptr = unsafe { ops_ptr.add(target) };
                    let backward = target_ptr < pc_ptr;
                    // Set first: an OSR attempt below may move it again (a
                    // precise deopt resumes at the deopt pc).
                    pc_ptr = target_ptr;
                    if OWNER && backward {
                        // Owner mode: every back edge is a poll edge (one
                        // load); no JIT heat, no OSR, no serial GC safepoint.
                        owner_poll!(bc_position);
                    } else if backward {
                        let next_qc = driver_quitcounter.wrapping_add(1);
                        *driver_quitcounter = next_qc;
                        if next_qc == 0 {
                            *driver_quitcounter = 1;
                            publish_phase!();
                            match self.handle_backward_branch_wrap::<VERIFIED, ITU_ACTIVE>(
                                function,
                                frame_base,
                                target,
                                bc_position,
                                itu_source_depth.is_some(),
                                callers,
                                aux_stack,
                            ) {
                                BackwardBranchWrapOutcome::Continue(pc) => {
                                    rejoin_phase_checked!();
                                    set_pc_index!(pc);
                                }
                                BackwardBranchWrapOutcome::Returned(value) => {
                                    rejoin_phase!();
                                    complete_value!(value);
                                }
                                BackwardBranchWrapOutcome::Flow(flow) => resume_flow!(flow),
                            }
                        }
                    }
                }};
            }

            macro_rules! invalid_bytecode {
                ($reason:expr) => {{
                    let func = function.code_cold();
                    let invalid_pc = pc_index!().saturating_sub(1);
                    let stack_len = cursor.len_slots();
                    // Recomputed here so the hot dispatch does not carry it.
                    let frame_limit = frame_base + func.max_stack().get();
                    publish_phase!();
                    trace_invalid_bytecode_site(
                        func,
                        $reason,
                        invalid_pc,
                        frame_base,
                        frame_limit,
                        stack_len,
                        func.executable_ops().get(invalid_pc),
                    );
                    resume_flow!(invalid_bytecode_flow())
                }};
            }

            // Checked driver only. `!VERIFIED` folds away in the verified
            // monomorph, so a proven body keeps the saturating pop it had.
            // The compare is the one BYTE_CODE_SAFE frame test: `n` operands
            // must sit in this frame, not in the caller's prefix of `bc_buf`.
            macro_rules! unverified_frame_operands {
                ($need:expr, $reason:expr) => {{
                    let need = $need;
                    if !VERIFIED && (cursor.len_slots() < frame_base || depth!(frame_base) < need) {
                        invalid_bytecode!($reason);
                    }
                }};
            }

            // Same-frame rejoin only. A `'frame` continue reloads `frame_base`
            // at the loop header, which has its own short-stack backstop; using
            // this frame's base there would treat a normal return as underflow.
            // `bc_buf.len()` is the cursor length just reacquired. Pad the
            // initialized prefix and signal: the caller's values are gone, but
            // the next fetch must not read below the frame.
            macro_rules! rejoin_phase_checked {
                () => {{
                    rejoin_phase!();
                    #[allow(unused_assignments)]
                    if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() != 0 {
                        let (ptr, len) = reload_frame_constants_parts(function);
                        // SAFETY: `ptr..ptr+len` is the active frame's live constants slice.
                        constants = unsafe { std::slice::from_raw_parts(ptr, len) };
                    }
                    // Verified bodies never truncate below the frame. Gating
                    // the compare keeps that monomorph from paying for it.
                    if !VERIFIED && cursor.len_slots() < frame_base {
                        self.pad_bytecode_frame_base(&mut cursor, frame_base);
                        self.drop_underflowed_frame_handlers(aux_stack);
                        invalid_bytecode!("frame-base-rejoin");
                    }
                }};
            }

            debug_assert!(
                matches!(function.code().executable_ops().last(), Some(Op::Return)),
                "unchecked dispatch requires seal_ops-normalized bytecode"
            );
            // Once per frame, not per opcode. A `continue 'frame` after a
            // short rejoin lands here with the new frame's base. The verified
            // monomorph does not pay for the compare: a proven body cannot
            // arrive here below `frame_base`.
            if !VERIFIED && cursor.len_slots() < frame_base {
                self.pad_bytecode_frame_base(&mut cursor, frame_base);
                self.drop_underflowed_frame_handlers(aux_stack);
                let func = function.code();
                let invalid_pc = pc_index!().saturating_sub(1);
                let stack_len = cursor.len_slots();
                let frame_limit = frame_base + func.max_stack().get();
                publish_phase!();
                trace_invalid_bytecode_site(
                    func,
                    "frame-base-rejoin",
                    invalid_pc,
                    frame_base,
                    frame_limit,
                    stack_len,
                    func.executable_ops().get(invalid_pc),
                );
                match self.resume_flow_out_of_line(
                    pc_index!(),
                    aux_stack,
                    callers,
                    invalid_bytecode_flow(),
                ) {
                    // Handlers in this frame were dropped. A same-frame
                    // resume would run on the nil prefix.
                    ResumeFlowOutcome::ResumeOp(_) | ResumeFlowOutcome::ResumeFrame => {
                        rejoin_phase_raw!();
                        continue 'frame;
                    }
                    ResumeFlowOutcome::Exit(result) => {
                        published.finish();
                        flush_owner_dispatches!();
                        return result;
                    }
                }
            }
            loop {
                // The entry classification is constant across the driver: an
                // activation enters a nested VM and pops before this driver
                // resumes, and iterative Bcall/Breturn never push one. Debug
                // builds and the TSan rows then enforce the const monomorph.
                debug_assert_eq!(
                    ITU_ACTIVE,
                    !self.ctx.itu.active_frames_is_empty(),
                    "ITU_ACTIVE must equal the activation stack's emptiness at the opcode head"
                );
                // SAFETY: GNU's FETCH is `*pc++` with no bound check; the
                // decode-time `seal_ops` invariant makes the same fetch sound
                // here. `pc_ptr` starts and resumes at a saved pointer
                // `< ops_ptr.add(ops.len())`, every branch target is `< ops.len()`,
                // and the final instruction is a `Return` that never falls through,
                // so `pc_ptr` can never reach `ops_ptr.add(ops.len())`. The entry
                // gate in `run_loop` and the iterative-callee gate in
                // `can_enter_interpreter_frame_iteratively` reject unsealed
                // hand-assembled chunks before dispatch.
                // Test builds only: the chain-resume falsifier's per-op probe
                // (`tests/resumed_chain_probe.rs`), which may take this
                // driver's frames over and finish them as a resumed chain.
                #[cfg(any(test, feature = "test-support"))]
                if resumed_chain_probe::armed() {
                    publish_phase!();
                    callers.active_mut().save_pc_ptr(pc_ptr);
                    if let Some(result) = self.resumed_chain_probe(callers, aux_stack) {
                        flush_owner_dispatches!();
                        return result;
                    }
                    rejoin_phase_checked!();
                }
                // Advance `pc_ptr` first and match `pc_ptr.sub(1)` by reference:
                // on x86-64 this addresses the discriminant via `-8(%reg)` and
                // loads payload bytes ONLY inside arms that use them, avoiding
                // both a second `cur_pc` register and eager 4-field unpacking
                // that starved callee-saved registers and spilled `pc_ptr`.
                pc_ptr = unsafe { pc_ptr.add(1) };
                let op = unsafe { &*pc_ptr.sub(1) };
                if OWNER {
                    owner_dispatches += 1;
                }
                // BYTE_CODE_SAFE's per-opcode `valid_sp`, for the checked
                // driver only. `!VERIFIED` folds the test out of the proven
                // monomorph. The count is decode's `(min, net)` table.
                if !VERIFIED {
                    let need = super::decode::opcode_min_operands(op);
                    if cursor.len_slots() < frame_base || depth!(frame_base) < need {
                        invalid_bytecode!("frame-depth");
                    }
                }
                #[cfg(test)]
                OPCODE_DISPATCH_COUNT.with(|count| count.set(count.get() + 1));
                #[cfg(feature = "vm-profile")]
                vm_profile::bump(op);

                match op {
                    // -- Constants and stack --
                    &Op::Constant(idx) => {
                        // SAFETY: seal_ops proved every surviving `Constant`
                        // index in range at decode time (out-of-range ones
                        // became `TrapOutOfRangeConstant`); the published
                        // constant pool never shrinks. GNU's Bconstant is the
                        // same unchecked vector read.
                        let value = unsafe { *constants.get_unchecked(idx as usize) };
                        if ITU_ACTIVE
                            && let Some((_, frame)) = &itu_source_depth
                            && let Some(source) = frame.source_constant_at(pc_index!() - 1)
                        {
                            self.ctx.itu.vm_note_call_pc(frame_base, pc_index!() - 1);
                            release_bytecode_frame(self.ctx, bc_position);
                            let result = vm_try!(source.evaluate(self.ctx, value));
                            stk_push!(result);
                            continue;
                        }
                        stk_push!(value);

                        // GNU's threaded interpreter executes Bconstant and
                        // Bstack_ref as two straight-line handlers with no
                        // intervening safe point.  Decode keeps one Op per GNU
                        // bytecode so every original instruction remains a
                        // valid branch target; when control reaches the pair
                        // through its first instruction, execute the second
                        // handler here and skip only its dispatch.  A branch
                        // directly to the StackRef still uses the ordinary arm
                        // below.  Advance pc before validation, matching GNU's
                        // FETCH-before-handler error position.
                        // SAFETY: seal_ops — a non-Return op is never last,
                        // so `pc_ptr` is in bounds after the increment.
                        let next = unsafe { &*pc_ptr };
                        if allow_skip_ops && let &Op::StackRef(n) = next {
                            pc_ptr = unsafe { pc_ptr.add(1) };
                            if OWNER {
                                owner_dispatches += 1;
                            }
                            #[cfg(feature = "vm-profile")]
                            vm_profile::bump(next);

                            let offset = 1 + n as usize;
                            // Same predicate as `Op::StackRef`: a proved body
                            // already has `offset <= depth` at this pc.
                            if VERIFIED
                                || (cursor.len_slots() >= frame_base
                                    && offset <= depth!(frame_base))
                            {
                                let value = unsafe { cursor.peek_back(offset) };
                                stk_push!(value);
                            } else {
                                invalid_bytecode!("stack-ref-out-of-range");
                            }
                        }
                    }
                    Op::TrapOutOfRangeConstant(_) => {
                        invalid_bytecode!("constant-index-out-of-range");
                    }
                    &op @ (Op::Obsolete(_) | Op::InvalidOpcode { .. }) => {
                        // One out-of-line call behind one `vm_try!`. Their
                        // first, inline form cost a plain arithmetic loop
                        // 5.8% more instructions (callgrind, 1M iterations)
                        // through register allocation in this function; see
                        // the dead ends at `resume_flow!`.
                        release_bytecode_frame(self.ctx, bc_position);
                        let _ = vm_try!(self.exec_retired_op(
                            op,
                            frame_base,
                            &mut aux_stack.current_mut().bind_stack,
                        ));
                    }
                    Op::Nil => stk_push!(Value::NIL),
                    Op::True => stk_push!(Value::T),
                    Op::Pop => {
                        if ITU_ACTIVE
                            && self.ctx.itu_request_statement_resume(
                                frame_base,
                                pc_index!() - 1,
                                constants,
                            )
                        {
                            return_value!(Value::NIL);
                        }
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > 0,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if VERIFIED {
                            unsafe { cursor.shrink_by(1) };
                        } else if cursor.len_slots() <= frame_base {
                            invalid_bytecode!("pop-empty-stack");
                        } else {
                            unsafe { cursor.shrink_by(1) };
                        }
                    }
                    Op::Dup => {
                        if allow_skip_ops {
                            // SAFETY: `seal_ops` guarantees `ops` ends with
                            // `Op::Return`. `Dup`, `StackRef`, and `Lss` are
                            // not `Return`, so each chained peek is in bounds
                            // once the preceding op matches.
                            let next0 = unsafe { pc_ptr.read() };
                            if let Op::StackRef(stack_ref) = next0 {
                                let next1 = unsafe { pc_ptr.add(1).read() };
                                if matches!(next1, Op::Lss) {
                                    let next2 = unsafe { pc_ptr.add(2).read() };
                                    if let Op::GotoIfNil(target) = next2 {
                                        if !VERIFIED {
                                            let len = cursor.len_slots();
                                            if len <= frame_base {
                                                invalid_bytecode!("dup-lss-gotoifnil-empty-stack");
                                            }
                                            let frame_limit =
                                                frame_base + function.code().max_stack().get();
                                            if len >= frame_limit {
                                                invalid_bytecode!(
                                                    "dup-lss-gotoifnil-stack-at-frame-limit"
                                                );
                                            }
                                            let after_dup_len = len + 1;
                                            let offset = 1 + stack_ref as usize;
                                            if offset > after_dup_len - frame_base
                                                || after_dup_len >= frame_limit
                                            {
                                                let top = unsafe { *cursor.top_ref() };
                                                // SAFETY: len < frame_limit checked above.
                                                unsafe { cursor.push_unchecked(top) };
                                                pc_ptr = unsafe { pc_ptr.add(1) };
                                                invalid_bytecode!(
                                                    "dup-lss-gotoifnil-stackref-out-of-range"
                                                );
                                            }
                                        }
                                        debug_assert!(
                                            !VERIFIED
                                                || cursor.len_slots() + 1
                                                    < frame_base
                                                        + function.code().max_stack().get(),
                                            "verified bytecode exceeded its proven max_stack"
                                        );
                                        let top = unsafe { *cursor.top_ref() };
                                        let ref_value = if stack_ref == 0 {
                                            top
                                        } else {
                                            unsafe { cursor.peek_back(stack_ref as usize) }
                                        };
                                        if top.is_fixnum() && ref_value.is_fixnum() {
                                            pc_ptr = unsafe { pc_ptr.add(3) };
                                            if OWNER {
                                                owner_dispatches += 3;
                                            }
                                            if !fixnum_lt(top, ref_value) {
                                                branch_to!(target as usize);
                                            }
                                            continue;
                                        }
                                    }
                                }
                            }
                        }

                        if VERIFIED || cursor.len_slots() > frame_base {
                            let top = unsafe { *cursor.top_ref() };
                            stk_push!(top);
                        } else {
                            invalid_bytecode!("dup-empty-stack");
                        }
                    }
                    &Op::StackRef(n) => {
                        let offset = 1 + n as usize;
                        debug_assert!(
                            !VERIFIED || offset <= depth!(frame_base),
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if VERIFIED
                            || (cursor.len_slots() >= frame_base && offset <= depth!(frame_base))
                        {
                            // Valid bytecode references an existing stack slot.
                            // Keep the hot path to one explicit check and avoid
                            // the slice indexer's second bounds check.
                            let val = unsafe { cursor.peek_back(offset) };

                            // GNU's Bstack_ref handlers perform PUSH + NEXT,
                            // and adjacent straight-line ops (Return; Sub1/Add1
                            // + StackSet; or Constant + fixnum cmp + forward
                            // GotoIfNil) introduce no safe point between them.
                            // Keep every original instruction independently
                            // addressable as a branch target, and fall back to
                            // ordinary `stk_push!(val)` on non-fixnum, overflow,
                            // or backward-branch cases.
                            // SAFETY: seal_ops — `ops` ends with `Op::Return`,
                            // so any non-Return op has another op in bounds.
                            if allow_skip_ops {
                                let next0 = unsafe { pc_ptr.read() };
                                match next0 {
                                    Op::Return => {
                                        ensure_stack_push_capacity!();
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(&next0);
                                        return_value!(val);
                                    }
                                    Op::Sub1 | Op::Add1 => {
                                        let next1 = unsafe { pc_ptr.add(1).read() };
                                        if let Op::StackSet(dest) = next1
                                            && val.is_fixnum()
                                        {
                                            let encoded = if matches!(next0, Op::Sub1) {
                                                fixnum_tagged_i64(val)
                                                    .checked_sub(1_i64 << FIXNUM_SHIFT)
                                            } else {
                                                fixnum_tagged_i64(val)
                                                    .checked_add(1_i64 << FIXNUM_SHIFT)
                                            };
                                            if let Some(encoded) = encoded {
                                                let dest = dest as usize;
                                                if VERIFIED
                                                    || (cursor.len_slots()
                                                        < frame_base
                                                            + function.code().max_stack().get()
                                                        && dest <= depth!(frame_base))
                                                {
                                                    if dest > 0 {
                                                        // SAFETY: `encoded` preserves fixnum tag
                                                        // bits without overflow, and `dest <= depth`
                                                        // targets the same post-pop slot that
                                                        // `StackRef; Sub1/Add1; StackSet(dest)` writes.
                                                        unsafe {
                                                            *cursor.peek_back_mut(dest) =
                                                                Value::from_bits(encoded as usize);
                                                        }
                                                    }
                                                    #[cfg(feature = "vm-profile")]
                                                    {
                                                        vm_profile::bump(&next0);
                                                        vm_profile::bump(&next1);
                                                    }
                                                    if let Op::Goto(target) =
                                                        unsafe { pc_ptr.add(2).read() }
                                                    {
                                                        #[cfg(feature = "vm-profile")]
                                                        vm_profile::bump(&Op::Goto(target));
                                                        pc_ptr = unsafe { pc_ptr.add(3) };
                                                        if OWNER {
                                                            owner_dispatches += 3;
                                                        }
                                                        branch_to!(target as usize);
                                                        continue;
                                                    }
                                                    pc_ptr = unsafe { pc_ptr.add(2) };
                                                    if OWNER {
                                                        owner_dispatches += 2;
                                                    }
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                    Op::Constant(idx) if VERIFIED => {
                                        let next1 = unsafe { pc_ptr.add(1).read() };
                                        if matches!(
                                            next1,
                                            Op::Gtr | Op::Lss | Op::Leq | Op::Geq | Op::Eqlsign
                                        ) {
                                            let next2 = unsafe { pc_ptr.add(2).read() };
                                            if let Op::GotoIfNil(target) = next2 {
                                                let rhs = unsafe {
                                                    *constants.get_unchecked(idx as usize)
                                                };
                                                let target_ptr =
                                                    unsafe { ops_ptr.add(target as usize) };
                                                let fallthrough_ptr = unsafe { pc_ptr.add(3) };
                                                if (((val.bits() ^ FIXNUM_CHECK_VALUE)
                                                    | (rhs.bits() ^ FIXNUM_CHECK_VALUE))
                                                    & FIXNUM_CHECK_MASK)
                                                    == 0
                                                    && target_ptr >= fallthrough_ptr
                                                {
                                                    // Keep this as a direct branch ladder (not a
                                                    // 5-way jump table) so the fused loop test
                                                    // never adds a second indirect jump.
                                                    let cond = if matches!(next1, Op::Gtr) {
                                                        fixnum_gt(val, rhs)
                                                    } else if matches!(next1, Op::Lss) {
                                                        fixnum_lt(val, rhs)
                                                    } else if matches!(next1, Op::Leq) {
                                                        fixnum_le(val, rhs)
                                                    } else if matches!(next1, Op::Geq) {
                                                        fixnum_ge(val, rhs)
                                                    } else {
                                                        val.bits() == rhs.bits()
                                                    };
                                                    #[cfg(feature = "vm-profile")]
                                                    {
                                                        vm_profile::bump(&next0);
                                                        vm_profile::bump(&next1);
                                                        vm_profile::bump(&next2);
                                                    }
                                                    if OWNER {
                                                        owner_dispatches += 3;
                                                    }
                                                    pc_ptr = if cond {
                                                        fallthrough_ptr
                                                    } else {
                                                        target_ptr
                                                    };
                                                    continue;
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            stk_push!(val);
                        } else {
                            invalid_bytecode!("stack-ref-out-of-range");
                        }
                    }
                    &Op::StackSet(n) => {
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > n as usize,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("stack-set-empty-stack");
                        }
                        let n = n as usize;
                        if n == 0 {
                            unsafe { cursor.shrink_by(1) };
                            continue;
                        }
                        if VERIFIED || (cursor.len_slots() >= frame_base && n < depth!(frame_base))
                        {
                            let val = unsafe { cursor.pop_unchecked() };
                            unsafe { *cursor.peek_back_mut(n) = val };
                        } else {
                            invalid_bytecode!("stack-set-out-of-range");
                        }
                    }
                    &Op::DiscardN(raw) => {
                        let preserve_tos = (raw & 0x80) != 0;
                        let n = (raw & 0x7F) as usize;
                        if n == 0 {
                            continue;
                        }
                        // Proved bodies already have `n` (and `n + 1` when
                        // preserving TOS) operands in this frame.
                        if !VERIFIED && (cursor.len_slots() < frame_base || n > depth!(frame_base))
                        {
                            invalid_bytecode!("discard-n-out-of-range");
                        }
                        if preserve_tos {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || n >= depth!(frame_base))
                            {
                                invalid_bytecode!("discard-n-preserve-tos-out-of-range");
                            }
                            let top = unsafe { *cursor.top_ref() };
                            unsafe { *cursor.peek_back_mut(n + 1) = top };
                        }
                        unsafe { cursor.shrink_by(n) };
                    }

                    // -- Variable access --
                    &Op::VarRef(idx) => {
                        let name_id = sym_id_at(constants, idx);
                        // Task-4 profiling: class + per-symbol VarRef breakdown
                        // (the BLV-fraction counter the T1 report flagged missing).
                        #[cfg(feature = "vm-profile")]
                        {
                            let (class, via_alias) = self.vm_profile_classify_varref(name_id);
                            vm_profile::bump_varref(name_id, class, via_alias);
                        }
                        let val = vm_try_no_gc!(self.fast_path_var_ref(name_id));
                        stk_push!(val);
                    }
                    &Op::VarSet(idx) => {
                        let name_id = sym_id_at(constants, idx);
                        let val = unsafe { cursor.pop_unchecked() };
                        // A plain cell is one store that cannot reach a safe
                        // point, so it needs none of the frame rooting below;
                        // nor does a cached buffer-local or forwarded store.
                        if !self.ctx.try_set_plain_variable(name_id, val)
                            && !self.ctx.try_set_var_cached(name_id, val)
                        {
                            // The general store notifies variable watchers,
                            // which run arbitrary Lisp: publish the active
                            // frame's position first. The plain and cached
                            // stores above cannot reach a safe point.
                            release_bytecode_frame(self.ctx, bc_position);
                            let extra = [val];
                            vm_try!(self.with_frame_roots(function.code_cold(), &extra, |vm| {
                                vm.assign_var_id(name_id, val)
                            },));
                        }
                    }
                    &Op::VarBind(idx) => {
                        // GNU bytecode.c Bvarbind: `specbind (vectorp[arg], POP);`
                        // — always a dynamic binding, no lexical fallback. The
                        // byte-compiler (bytecomp.el byte-compile-bind) emits
                        // `byte-varbind` ONLY for variables that
                        // `cconv--not-lexical-var-p` reports as dynamic — i.e.
                        // members of `byte-compile-bound-variables`, populated
                        // from the file's top-level `(defvar VAR)` declarations
                        // among other sources. Lexical `let` bindings never get
                        // a varbind opcode at all; they live on the value stack
                        // and are tracked via `byte-compile--lexical-environment`.
                        //
                        // Therefore the VM must NOT second-guess the byte-compiler
                        // by inspecting `is_special_id` / `lexenv_declares_special`
                        // at runtime. Doing so misroutes file-local-only dynamic
                        // declarations (e.g. `(defvar cconv-freevars-alist)` in
                        // cconv.el — declared special locally but not globally) to
                        // the lexenv, where they are invisible to other functions
                        // called from the let body and surface as `void-variable`.
                        let name_id = sym_id_at(constants, idx);
                        let val = stk!().pop().unwrap_or(Value::NIL);
                        let bind_depth = self.ctx.specpdl.len();
                        // vm_try publishes the stack because specbind can run
                        // variable watchers (arbitrary Lisp); publish the
                        // active frame's bytecode-stack position for the same
                        // reason.
                        release_bytecode_frame(self.ctx, bc_position);
                        vm_try!(self.ctx.try_specbind(name_id, val));
                        aux_stack.current_mut().bind_stack.push(bind_depth);
                    }
                    &Op::Unbind(n) => {
                        let target = aux_stack
                            .current_mut()
                            .bind_stack
                            .consume(n as usize, self.ctx.specpdl.len());
                        // Cleanup watcher/unwind-protect exits, and a count the
                        // frame does not own, supersede normal bytecode
                        // execution and re-enter the VM's nonlocal dispatcher
                        // through the one published-cursor path. Unbinding an
                        // `unwind-protect` evaluates its cleanup forms and a
                        // `let` of a watched variable runs its watchers, both
                        // arbitrary Lisp that re-enters bytecode through the
                        // mirror: publish the active frame's position first.
                        release_bytecode_frame(self.ctx, bc_position);
                        let _ = vm_try!(self.unbind_frame_target(target));
                    }

                    // -- Function calls --
                    &Op::Call(n) => {
                        let n = n as usize;
                        let len = cursor.len_slots();
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > n,
                            "verified bytecode called with no function operand"
                        );
                        // `Op::Call(n)` requires n+1 operands (the callee plus
                        // its arguments), which the verifier proved for this
                        // body -- so the saturating arithmetic, the `> 0` test
                        // and the indexer's bounds check are all dead here.
                        // GNU does the same three steps unguarded
                        // (`src/bytecode.c`: DISCARD then `call_fun = TOP`).
                        let (args_start, stack_after_call, func_val) = if VERIFIED {
                            let args_start = len - n;
                            // SAFETY: the proof above gives `n + 1 <= depth`,
                            // so `peek_back(n + 1)` reads the callee slot.
                            let func_val = unsafe { cursor.peek_back(n + 1) };
                            (args_start, args_start - 1, func_val)
                        } else {
                            // Call consumes the function plus n arguments.
                            unverified_frame_operands!(n + 1, "call-underflow");
                            let args_start = len.saturating_sub(n);
                            let func_val = if args_start > 0 {
                                stk!()[args_start - 1]
                            } else {
                                Value::NIL
                            };
                            (args_start, args_start.saturating_sub(1), func_val)
                        };
                        // P2.1 C3/C4: record the call's target -- the callee of a
                        // non-constant site, the function of an `apply`, the
                        // callback of a mapping builtin -- into the source's
                        // call-site table (`jit::feedback`). The call-site index
                        // is `pc_index!() - 1` (pc was advanced past Call above).
                        // GC-safe: the table holds symbol ids and source
                        // identities, never a Value. Off unless
                        // `NEOVM_JIT_FEEDBACK` records (one field compare).
                        #[cfg(feature = "jit")]
                        if !OWNER
                            && self.bytecode_tier_policy.records_call_feedback()
                            && !self.ctx.legacy_jit_withdrawn()
                        {
                            let arg0 = if n > 0 {
                                stk!()[args_start]
                            } else {
                                Value::NIL
                            };
                            Self::record_call_feedback_cold(
                                function,
                                pc_index!() - 1,
                                func_val,
                                arg0,
                            );
                        }
                        // Round-2 profiling: attribute this Op::Call to its callee
                        // symbol (the find_spec_sites entry population). Resolve a
                        // subr-object callee to its SymId so both `(f x)` (symbol
                        // callee) and a spilled subr value count the same builtin.
                        // Task-4 profiling: also record the resolution kind
                        // (closure-vs-builtin split) and the callee under its call
                        // site — the execution-weighted per-site polymorphism table.
                        #[cfg(feature = "vm-profile")]
                        {
                            if let Some(id) = match func_val.kind() {
                                ValueKind::Symbol(id) => Some(id),
                                _ => func_val.as_subr_id(),
                            } {
                                vm_profile::bump_entry(id, vm_profile::ENTRY_CALL);
                            }
                            let (site_key, kind) = self.vm_profile_classify_call(func_val);
                            vm_profile::bump_call_site(
                                function.code() as *const ByteCodeFunction as usize,
                                (pc_index!() - 1) as u32,
                                site_key,
                                kind,
                            );
                        }
                        // GNU `bytecode.c:Bcall` polls `maybe_quit` before
                        // entering the callee. This is observable when bytecode
                        // sets `quit-flag` immediately before a call: the callee
                        // must not run.
                        poll_quit!(bc_position);
                        if ITU_ACTIVE {
                            self.ctx.itu.vm_note_call_pc(frame_base, pc_index!() - 1);
                        }
                        // GNU `bytecode.c:795-799`: Bcall records its frame and
                        // then tests `debug_on_next_call`.  Only `Bcall` does --
                        // the inline opcodes (`Op::CallBuiltin`/
                        // `Op::CallBuiltinSym`, GNU `bytecode.c:1412-1545`) are
                        // deliberately not gated, so the arm cannot live in the
                        // shared `call_function`.  This peek cannot arm
                        // anything (it is a bare `bool`); it only steers the
                        // call off the zero-copy fast paths onto the owned
                        // route below, which takes the arm properly.
                        // Owner mode reads the port's snapshot taken under the
                        // last ticket: the forwarded Boolean is World state
                        // Main may be writing while this owner is detached.
                        let debug_armed = if OWNER {
                            self.owner
                                .as_ref()
                                .is_some_and(|port| port.debug_on_next_call())
                        } else {
                            self.ctx.obarray.debug_on_next_call_armed_fast()
                        };
                        // Direct monomorphic Tier-0 fast path: when `!OWNER && !debug_armed`,
                        // check the 1-entry `recent_interpreter_call` cache directly before
                        // entering `ResolvedStackCallTarget`. Keep `function`/`frame_base`/
                        // `ops_ptr`/`bc_position` immutable in the inner loop (returning via
                        // `continue 'frame`) so LLVM keeps `pc_ptr` and `cursor.top` in
                        // callee-saved registers across every opcode.
                        if !OWNER
                            && !debug_armed
                            && self.recent_interpreter_call.matches(
                                func_val,
                                n,
                                self.ctx.obarray.function_epoch(),
                            )
                        {
                            let bc_position_after =
                                bc_position + self.recent_interpreter_call.frame_bytes as usize;
                            // Trivial leaf fast path: a verified, env-less,
                            // iterative-eligible callee whose body returns an
                            // argument, immediate, or unmutated constant without
                            // any calls/allocations/bindings/signals. Depth and
                            // bytecode-stack budgets are checked identically;
                            // overflow falls through to the full frame path.
                            #[cfg(not(feature = "vm-profile"))]
                            if allow_skip_ops
                                && !ITU_ACTIVE
                                && self.ctx.depth < self.ctx.max_depth
                                && bc_position_after <= BC_STACK_POSITION_LIMIT
                            {
                                let leaf_result = match self.recent_interpreter_call.trivial_leaf {
                                    TrivialLeafBody::None => None,
                                    TrivialLeafBody::ReturnArg1Op(arg_index) => {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 1));
                                        }
                                        // SAFETY: `arg_index < n`, so `args_start + arg_index`
                                        // is a live caller argument slot on `cursor`.
                                        Some(unsafe {
                                            *cursor.base.add(args_start + usize::from(arg_index))
                                        })
                                    }
                                    TrivialLeafBody::ReturnArg2Op(arg_index) => {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 2));
                                        }
                                        // SAFETY: `arg_index < n`, so `args_start + arg_index`
                                        // is a live caller argument slot on `cursor`.
                                        Some(unsafe {
                                            *cursor.base.add(args_start + usize::from(arg_index))
                                        })
                                    }
                                    TrivialLeafBody::ReturnNil1Op => {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 1));
                                        }
                                        Some(Value::NIL)
                                    }
                                    TrivialLeafBody::ReturnNil2Op => {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 2));
                                        }
                                        Some(Value::NIL)
                                    }
                                    TrivialLeafBody::ReturnTrue => {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 2));
                                        }
                                        Some(Value::T)
                                    }
                                    TrivialLeafBody::ReturnConstant(const_index)
                                        if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch()
                                            == 0 =>
                                    {
                                        #[cfg(test)]
                                        {
                                            observe_iterative_context_bc_frames_len(
                                                self.ctx.bc_frames.len(),
                                            );
                                            OPCODE_DISPATCH_COUNT
                                                .with(|count| count.set(count.get() + 2));
                                        }
                                        // SAFETY: `const_index < constants_len` and epoch == 0
                                        // guarantees `constants_ptr` is the live immutable pool.
                                        Some(unsafe {
                                            *self
                                                .recent_interpreter_call
                                                .constants_ptr
                                                .add(usize::from(const_index))
                                        })
                                    }
                                    TrivialLeafBody::ReturnConstant(_) => None,
                                };
                                if let Some(result) = leaf_result {
                                    // SAFETY: `stack_after_call = args_start - 1` is the
                                    // caller's consumed function slot; writing `result` and
                                    // advancing `top` by 1 delivers the return value cleanly.
                                    unsafe {
                                        let dst = cursor.base.add(stack_after_call);
                                        dst.write(result);
                                        cursor.top = dst.add(1);
                                    }
                                    continue;
                                }
                            }
                            self.ctx.depth += 1;
                            if self.ctx.depth > self.ctx.max_depth {
                                match self.check_live_bytecode_call_depth() {
                                    Err(overflow) => {
                                        release_bytecode_frame(self.ctx, bc_position);
                                        let (flow, retired) = self
                                            .finish_live_bytecode_depth_overflow(
                                                RunLoopCursor {
                                                    operands: cursor,
                                                    phase,
                                                },
                                                overflow,
                                            );
                                        published = retired;
                                        resume_flow!(flow);
                                    }
                                    Ok(()) => {}
                                }
                            }
                            #[cfg(debug_assertions)]
                            cursor.debug_sync_len(self.ctx);
                            let backtrace = self
                                .ctx
                                .push_backtrace_frame_from_bc_stack(func_val, args_start, n);
                            // `bc_position <= BC_STACK_POSITION_LIMIT` (~4 MiB) and
                            // `frame_bytes <= BC_STACK_POSITION_LIMIT`, so their sum
                            // cannot overflow `usize`.
                            if bc_position_after > BC_STACK_POSITION_LIMIT {
                                release_bytecode_frame(self.ctx, bc_position);
                                let flow = self.reject_bytecode_frame_for_budget(backtrace);
                                publish_phase!();
                                resume_flow!(flow)
                            }
                            callers.active_mut().save_pc_ptr(pc_ptr);
                            let caller_depth = InterpreterDriverDepth::from_suspended_callers(
                                callers.suspended_len(),
                            );
                            aux_stack.suspend_current(caller_depth);
                            let root_slot =
                                ConsumedCallOperandRootSlot::from_args_start(args_start);
                            debug_assert_eq!(root_slot.0, stack_after_call);
                            let callee_frame = self.install_recent_interpreter_frame(
                                &mut cursor,
                                root_slot,
                                n,
                                backtrace,
                                bc_position_after,
                            );
                            callers.enter_callee(callee_frame);
                            continue 'frame;
                        }
                        // Owner mode resolves without writing shared state
                        // (no symbol cache insert, no admission cell
                        // initialization); the reason a callee is not
                        // owner-local is kept for the ticket path's record.
                        // The third value is the stamp the owner's resolution
                        // read the cell under (unused on Main's monomorph).
                        let (mut target, mut owner_escape, mut owner_stamp) = if OWNER {
                            self.owner_resolve_call_target(func_val, n)
                        } else {
                            (
                                self.resolve_interpreter_stack_call_target(func_val, n),
                                None,
                                OwnerPlanStamp::UNUSED,
                            )
                        };

                        if OWNER
                            && matches!(
                                owner_escape,
                                Some(crate::emacs_core::bytecode::owner_mode::CallEscape::ColdAdmission)
                            )
                        {
                            // A cold admission cell is initialized under a
                            // ticket (it is shared function state), then the
                            // designator is classified again: the callee runs
                            // owner-locally from its first call (item 2).
                            self.owner_note_call_escape(
                                crate::emacs_core::bytecode::owner_mode::CallEscape::ColdAdmission,
                            );
                            publish_phase!();
                            self.owner_ticket_begin_retry(&[func_val][..]);
                            self.owner_warm_callee(func_val, n);
                            let ended = self.owner_ticket_end(&());
                            rejoin_phase_checked!();
                            if let Err(flow) = ended {
                                publish_phase!();
                                resume_flow!(flow)
                            }
                            (target, owner_escape, owner_stamp) =
                                self.owner_resolve_call_target(func_val, n);
                        }
                        // Owner mode, INTERPRETER step (3) S3b: an admitted
                        // byte-code callee the era's `nmjit` has compiled runs
                        // natively. Limits: at most `OWNER_NMJIT_MAX_ARGS`
                        // arguments, and
                        // room for one more frame below `max-lisp-eval-depth`,
                        // so a call at the ceiling takes the interpreted path
                        // and signals exactly as GNU does. The cursor is
                        // published across the call, so a native safepoint and
                        // a compile outside `RunAccess` publish the Context's
                        // roots with the call's designator and arguments; the
                        // resolved bytecode object is not among them (the
                        // designator is normally a symbol), so the runner
                        // carries it itself (`CarriedNmjitRoots`, gcfix #19520
                        // G1/G2 and the step (3) review). `None` means nothing observable ran
                        // (G3: an owner's native run has no World heap, so any
                        // body that could mutate, call or allocate leaves in
                        // its prologue), and the call is interpreted from its
                        // first instruction.
                        #[cfg_attr(not(feature = "jit"), allow(unused_mut))]
                        let mut owner_nmjit_value: Option<Value> = None;
                        #[cfg(feature = "jit")]
                        if OWNER
                            && !debug_armed
                            && let ResolvedStackCallTarget::Interpreter { call } = target
                            && n <= OWNER_NMJIT_MAX_ARGS
                            && self.ctx.depth < self.ctx.max_depth
                            && self.owner_has_nmjit()
                        {
                            // Copied, not borrowed: the call needs the Context
                            // whole (G2).
                            let mut nmjit_args = [Value::NIL; OWNER_NMJIT_MAX_ARGS];
                            nmjit_args[..n].copy_from_slice(&stk!()[args_start..args_start + n]);
                            publish_phase!();
                            let outcome =
                                self.owner_try_nmjit(call.callee().value(), &nmjit_args[..n]);
                            rejoin_phase_checked!();
                            match outcome {
                                Some(Ok(value)) => owner_nmjit_value = Some(value),
                                Some(Err(error)) => owner_nmjit_refused(error),
                                None => {
                                    #[cfg(test)]
                                    super::super::eval::parallel_entry::owner_local::run_after_owner_nmjit_none_hook_for_test(
                                        owner_words.as_ref(),
                                    );
                                    // `#21864` finding 1: NEVER run `owner_poll!`
                                    // while holding `target` (`PreparedInterpreterCall`,
                                    // which is not rooted across a safepoint). If a
                                    // stop, `thread-signal`, or claimed `C-g`
                                    // (`POLL_QUIT_PENDING`) is pending after `nmjit`
                                    // deopts or declines, drop `target` and rewind
                                    // `pc_local` to `Op::Call` so `poll_quit!` and
                                    // function-cell resolution both rerun cleanly
                                    // (matching GNU `Bcall`).
                                    if owner_words
                                        .as_ref()
                                        .is_some_and(super::owner_mode::OwnerPollWords::pending)
                                    {
                                        // SAFETY: `pc_ptr` was just incremented past `Op::Call`,
                                        // so `pc_ptr.sub(1)` points back to that `Op::Call`.
                                        pc_ptr = unsafe { pc_ptr.sub(1) };
                                        owner_dispatches -= 1;
                                        continue;
                                    }
                                }
                            }
                        }
                        if !debug_armed
                            && owner_nmjit_value.is_none()
                            && let ResolvedStackCallTarget::Interpreter { call } = target
                        {
                            // Iterative Bcall keeps the cursor LIVE across
                            // the whole transition (GNU keeps `top` in a
                            // register through setup_frame): no publish, no
                            // reacquire, nothing here reaches a GC safe
                            // point. The classify gate already proved the
                            // callee sealed and stack-verified.
                            self.ctx.depth += 1;
                            if self.ctx.depth > self.ctx.max_depth {
                                // Owner mode: the check raises GNU's floor
                                // (a World read and write, tree_walk.rs
                                // `raise_lisp_eval_depth_floor`) and the
                                // overflow's error data is allocated, so both
                                // run under a ticket, requested with the cursor
                                // PUBLISHED so the request's roots hold every
                                // operand of every frame installed since the
                                // last publication.
                                // The prepared callee stays live across the
                                // ticket; both ends carry it.
                                let callee_held = [call.callee().value()];
                                if OWNER {
                                    #[cfg(test)]
                                    owner_arm_tickets_for_test::DEPTH
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    publish_phase!();
                                    self.owner_ticket_begin(&callee_held[..], owner_dispatches);
                                    rejoin_phase_raw!();
                                }
                                match self.check_live_bytecode_call_depth() {
                                    Err(overflow) => {
                                        // The rejected call dispatches its
                                        // signal, which can run Lisp: publish
                                        // the still-active caller's position
                                        // first.
                                        release_bytecode_frame(self.ctx, bc_position);
                                        let (flow, retired) = self
                                            .finish_live_bytecode_depth_overflow(
                                                RunLoopCursor {
                                                    operands: cursor,
                                                    phase,
                                                },
                                                overflow,
                                            );
                                        published = retired;
                                        resume_flow!(flow);
                                    }
                                    Ok(()) => {
                                        if OWNER {
                                            publish_phase!();
                                            match self.owner_ticket_end(&callee_held[..]) {
                                                Ok(()) => {
                                                    rejoin_phase_checked!();
                                                }
                                                Err(flow) => resume_flow!(flow),
                                            }
                                        }
                                    }
                                }
                            }
                            let prepared = call.callee();
                            let callee_code = prepared.code();
                            let callee_value = prepared.value();
                            // The cache entry already holds the callee's
                            // ops and constant pool; the frame takes them
                            // rather than re-deriving them here.
                            let callee_view = call.code_view();
                            #[cfg(debug_assertions)]
                            cursor.debug_sync_len(self.ctx);
                            // The compact span always fits: nargs comes
                            // from Op::Call(u16) and the operand index is
                            // far below the span's start bound, so the
                            // oversized fallback (which would read the
                            // stale context stack) is unreachable here.
                            let backtrace = self
                                .ctx
                                .push_backtrace_frame_from_bc_stack(func_val, args_start, n);
                            // GNU records the callee (bytecode.c:792-796) and
                            // then setup_frame (:496-516) checks the bytecode
                            // stack; the rejected frame is not installed. The
                            // cold handler is shared by every tier and lives
                            // out of line, so this arm stays small.
                            let Some(bc_position_after) =
                                charge_frame_position(bc_position, callee_code.max_stack().get())
                            else {
                                // The reject signals: publish the still-active
                                // caller's position before the signal can run
                                // Lisp. Owner mode: the signal's data is
                                // allocated, so the ticket comes first.
                                release_bytecode_frame(self.ctx, bc_position);
                                if OWNER {
                                    // Publish first: the ticket's roots come
                                    // from `bc_buf`, whose length is the last
                                    // publication's until now.
                                    #[cfg(test)]
                                    owner_arm_tickets_for_test::BUDGET
                                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                    publish_phase!();
                                    self.owner_ticket_begin(&[callee_value][..], owner_dispatches);
                                    rejoin_phase_raw!();
                                }
                                let flow = self.reject_bytecode_frame_for_budget(backtrace);
                                publish_phase!();
                                resume_flow!(flow)
                            };
                            callers.active_mut().save_pc_ptr(pc_ptr);
                            let caller_depth = InterpreterDriverDepth::from_suspended_callers(
                                callers.suspended_len(),
                            );
                            aux_stack.suspend_current(caller_depth);
                            // The callee frame carries this call's whole
                            // continuation: the consumed function operand,
                            // which is `stack_after_call`, and the backtrace
                            // token. One push, like GNU's `bc_frame`.
                            let root_slot =
                                ConsumedCallOperandRootSlot::from_args_start(args_start);
                            debug_assert_eq!(root_slot.0, stack_after_call);
                            let callee_frame = self.install_iterative_interpreter_frame(
                                &mut cursor,
                                PreparedInterpreterCallee::new(
                                    callee_value,
                                    callee_code,
                                    callee_view,
                                ),
                                root_slot,
                                n,
                                backtrace,
                                bc_position_after,
                            );
                            callers.enter_callee(callee_frame);
                            continue 'frame;
                        }
                        // A non-iterative call (subr, JIT leaf, tier
                        // dispatcher, or the debugger) can re-enter bytecode
                        // through the mirror: publish the active frame's
                        // position before any of them runs.
                        release_bytecode_frame(self.ctx, bc_position);
                        let result = if let Some(value) = owner_nmjit_value {
                            value
                        } else if debug_armed {
                            let args: LispArgVec = stk!()[args_start..].iter().copied().collect();
                            vm_try!(self.with_bytecode_call_depth(|vm| {
                                vm.call_function_debugged(func_val, args)
                            }))
                        } else if OWNER {
                            // Owner mode (INTERPRETER-r0 step 1): a subr with
                            // a catalog arm runs published and without a
                            // ticket (items 2 and 2b); everything else, and a
                            // signal from an admitted arm, is the serial call
                            // under a ticket.
                            use crate::emacs_core::bytecode::owner_mode::CallEscape;
                            use crate::emacs_core::eval::parallel_exec::fixnum_kernel::PrimitiveArm;
                            let mut escape = owner_escape.unwrap_or(CallEscape::NotByteCode);
                            let direct = match target {
                                ResolvedStackCallTarget::Builtin { callee } => {
                                    match self.owner_primitive_arm(func_val, callee, n, owner_stamp)
                                    {
                                        Ok(arm) => Some((callee, arm)),
                                        Err(why) => {
                                            escape = why;
                                            None
                                        }
                                    }
                                }
                                _ => None,
                            };
                            let mut owner_value: Option<Value> = None;
                            if let Some((callee, arm)) = direct {
                                // GNU's `Ffuncall` counts a subr call in
                                // `lisp_eval_depth` (eval.c:3196-3202): at the
                                // limit the ticket path signals with GNU's
                                // floor and backtrace.
                                if self.ctx.depth >= self.ctx.max_depth {
                                    escape = CallEscape::Depth;
                                } else {
                                    match arm {
                                        PrimitiveArm::Fixnum(kernel) => {
                                            // `None` is "not the fixnum case":
                                            // nothing ran, the builtin decides
                                            // under the ticket.
                                            owner_value = kernel.run(&stk!()[args_start..]);
                                        }
                                        PrimitiveArm::ConsField(kernel) => {
                                            // Atomic `Acquire` cons-field read
                                            // for parallel owners (`#20299`
                                            // Item 1); `None` is a non-list
                                            // error case delegated to the
                                            // serial builtin under a ticket.
                                            owner_value = kernel.run(&stk!()[args_start..]);
                                            if owner_value.is_none() {
                                                escape = CallEscape::PrimitiveSignaled;
                                            }
                                        }
                                        PrimitiveArm::Mutex(kernel) => {
                                            // Turn-free uncontended mutex-lock /
                                            // mutex-unlock (B22); contention,
                                            // WAITERS_BIT, depth overflow, wrong
                                            // type, not-owner, or pending signal
                                            // on final unlock returns `None` and
                                            // runs the serial builtin under a
                                            // ticket with exact GNU semantics.
                                            if let Some(words) = owner_words {
                                                let quit_or_signal = || {
                                                    !self.ctx.maybe_quit_hot_ok()
                                                        || words.signal_hint_pending()
                                                };
                                                owner_value = kernel.run(
                                                    &stk!()[args_start..],
                                                    words.heap_identity(),
                                                    words.thread_id(),
                                                    quit_or_signal,
                                                );
                                            }
                                        }
                                        PrimitiveArm::Direct => {
                                            // The UNDISPATCHED builtin call:
                                            // no backtrace frame, and a `Flow`
                                            // is NOT dispatched here (dispatch
                                            // reads `signal-hook-function`,
                                            // `debug-on-signal`, the handlers:
                                            // World, and can run Lisp); the
                                            // call re-runs under a ticket and
                                            // the serial `Bcall` dispatches it
                                            // once, on GNU's path. Every
                                            // admitted arm is pure or a
                                            // single-object read (item 2), so
                                            // nothing observes the first run.
                                            self.ctx.depth += 1;
                                            publish_phase!();
                                            let (_sym, function, _min, max_args) =
                                                callee.dispatch_parts();
                                            let outcome = function.map(|function| {
                                                /* SAFETY: bc_buf[args_start..args_start + n] is the staged span this call passes on. */
                                                unsafe {
                                                    Self::dispatch_builtin_subr_from_stack_args_unchecked(
                                                        self.ctx, function, max_args, args_start, n,
                                                    )
                                                }
                                            });
                                            self.ctx.depth -= 1;
                                            rejoin_phase_checked!();
                                            match outcome {
                                                Some(Ok(value)) => owner_value = Some(value),
                                                Some(Err(_flow)) => {
                                                    escape = CallEscape::PrimitiveSignaled
                                                }
                                                None => escape = CallEscape::NotByteCode,
                                            }
                                        }
                                    }
                                }
                            }
                            match owner_value {
                                Some(value) => value,
                                None => {
                                    self.owner_note_call_escape(escape);
                                    publish_phase!();
                                    self.owner_ticket_begin(&[func_val][..], owner_dispatches);
                                    self.owner_attribute_call_escape(func_val, escape);
                                    let outcome =
                                        self.owner_serial_stack_call(func_val, args_start, n);
                                    let outcome = self.owner_ticket_end(&outcome).and(outcome);
                                    rejoin_phase_checked!();
                                    match outcome {
                                        Ok(value) => value,
                                        Err(flow) => {
                                            publish_phase!();
                                            resume_flow!(flow)
                                        }
                                    }
                                }
                            }
                        } else {
                            publish_phase!();
                            if let Err(flow) = self.enter_published_bytecode_call_depth() {
                                resume_flow!(flow)
                            }
                            match self
                                .dispatch_interpreter_stack_call(func_val, args_start, n, target)
                            {
                                InterpreterStackCall::Enter {
                                    callee,
                                    root_slot,
                                    nargs,
                                    backtrace,
                                } => {
                                    // GNU records the callee (bytecode.c:792-796)
                                    // and then setup_frame (:496-516) checks the
                                    // bytecode stack; the rejected frame is not
                                    // installed.  The cursor is still published,
                                    // so the overflow resumes through the normal
                                    // nonlocal-flow machinery.
                                    let Some(bc_position_after) = charge_frame_position(
                                        bc_position,
                                        callee.code().max_stack().get(),
                                    ) else {
                                        // The reject signals: publish the
                                        // caller's position before it runs.
                                        release_bytecode_frame(self.ctx, bc_position);
                                        let flow = self.reject_bytecode_frame_for_budget(backtrace);
                                        resume_flow!(flow)
                                    };
                                    // Uncached ByteCode targets route through
                                    // the tier dispatcher (heat/feedback) and
                                    // may still enter iteratively; the cursor
                                    // was published for that escape, so rearm
                                    // it and take the same live-cursor
                                    // installation as the cached fast path.
                                    rejoin_phase_checked!();
                                    callers.active_mut().save_pc_ptr(pc_ptr);
                                    let caller_depth =
                                        InterpreterDriverDepth::from_suspended_callers(
                                            callers.suspended_len(),
                                        );
                                    aux_stack.suspend_current(caller_depth);
                                    debug_assert_eq!(root_slot.0, stack_after_call);
                                    let callee_frame = self.install_iterative_interpreter_frame(
                                        &mut cursor,
                                        callee,
                                        root_slot,
                                        nargs,
                                        backtrace,
                                        bc_position_after,
                                    );
                                    callers.enter_callee(callee_frame);
                                    continue 'frame;
                                }
                                InterpreterStackCall::Complete(result) => {
                                    self.leave_bytecode_call_depth();
                                    match result {
                                        Ok(value) => {
                                            rejoin_phase_checked!();
                                            value
                                        }
                                        Err(flow) => resume_flow!(flow),
                                    }
                                }
                            }
                        };
                        stk!().truncate(stack_after_call);
                        stk_push!(result);
                    }
                    &Op::Apply(n) => {
                        let n = n as usize;
                        poll_quit!(bc_position);
                        // funcall/apply re-enter bytecode through the mirror;
                        // publish the active frame's position first (the quit
                        // poll above only publishes on its own slow path).
                        release_bytecode_frame(self.ctx, bc_position);
                        if n == 0 {
                            unverified_frame_operands!(1, "apply-underflow");
                            let stack_after_call = stk!().len().saturating_sub(1);
                            let func_val = stk!().last().copied().unwrap_or(Value::NIL);
                            let result = vm_try!(self.call_function(func_val, LispArgVec::new()));
                            stk!().truncate(stack_after_call);
                            stk_push!(result);
                        } else {
                            unverified_frame_operands!(n + 1, "apply-underflow");
                            let args_start = stk!().len().saturating_sub(n);
                            let stack_after_call = args_start.saturating_sub(1);
                            let func_val = if args_start > 0 {
                                stk!()[args_start - 1]
                            } else {
                                Value::NIL
                            };
                            let result =
                                vm_try!(self.apply_arguments_from_stack(func_val, args_start, n,));
                            stk!().truncate(stack_after_call);
                            stk_push!(result);
                        }
                    }

                    // -- Control flow --
                    // Backward branches mirror GNU `bytecode.c:op_branch`: an
                    // unsigned byte `quitcounter` is incremented only for backward
                    // jumps, and `maybe_gc(); maybe_quit();` runs when it wraps.
                    &Op::Goto(addr) => {
                        if ITU_ACTIVE
                            && let Some((entry_depth, frame)) = &itu_source_depth
                            && let Some(event) = frame.source_depth_at(pc_index!() - 1)
                        {
                            use crate::emacs_core::eval::ItuSourceDepth;
                            match event {
                                ItuSourceDepth::Enter { parent } => {
                                    self.ctx.depth = entry_depth + parent;
                                    if self.ctx.depth < self.ctx.max_depth
                                        && !self.ctx.obarray.max_lisp_eval_depth_localized()
                                    {
                                        self.ctx.depth += 1;
                                    } else {
                                        self.ctx.itu.vm_note_call_pc(frame_base, pc_index!() - 1);
                                        release_bytecode_frame(self.ctx, bc_position);
                                        vm_try!(self.ctx.enter_interpreted_eval_depth());
                                    }
                                }
                                ItuSourceDepth::Restore { depth } => {
                                    self.ctx.depth = entry_depth + depth;
                                }
                            }
                        }
                        branch_to!(addr as usize);
                    }
                    &Op::GotoIfNil(addr) => {
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > 0,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("goto-if-nil-empty-stack");
                        }
                        let val = unsafe { cursor.pop_unchecked() };
                        if val.is_nil() {
                            branch_to!(addr as usize);
                        }
                    }
                    &Op::GotoIfNotNil(addr) => {
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > 0,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("goto-if-not-nil-empty-stack");
                        }
                        let val = unsafe { cursor.pop_unchecked() };
                        if val.is_truthy() {
                            branch_to!(addr as usize);
                        }
                    }
                    &Op::GotoIfNilElsePop(addr) => {
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > 0,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("goto-if-nil-else-pop-empty-stack");
                        }
                        if unsafe { cursor.top_ref() }.is_nil() {
                            branch_to!(addr as usize);
                        } else {
                            unsafe { cursor.shrink_by(1) };
                        }
                    }
                    &Op::GotoIfNotNilElsePop(addr) => {
                        debug_assert!(
                            !VERIFIED || depth!(frame_base) > 0,
                            "verified bytecode underflowed its proven stack depth"
                        );
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("goto-if-not-nil-else-pop-empty-stack");
                        }
                        if unsafe { cursor.top_ref() }.is_truthy() {
                            branch_to!(addr as usize);
                        } else {
                            unsafe { cursor.shrink_by(1) };
                        }
                    }
                    Op::Switch => {
                        let jump_table = unsafe { cursor.pop_unchecked() };
                        let dispatch = unsafe { cursor.pop_unchecked() };

                        if !matches!(
                            jump_table.kind(),
                            ValueKind::Veclike(VecLikeType::HashTable)
                        ) {
                            publish_phase!();
                            resume_flow!(signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("hash-table-p"), jump_table],
                            ))
                        }

                        let ht = jump_table.as_hash_table().unwrap();
                        let target =
                            vm_switch_target(ht, dispatch, self.ctx.symbols_with_pos_enabled);

                        if let Some(target_val) = target {
                            match target_val.kind() {
                                ValueKind::Fixnum(addr) => {
                                    let next_pc = vm_try_no_gc!(resolve_switch_target(
                                        function.code_cold(),
                                        pc_index!(),
                                        addr
                                    ));
                                    set_pc_index!(next_pc);
                                }
                                _ => {
                                    vm_try!(Err::<(), Flow>(signal(
                                        LispCondition::WrongTypeArgument,
                                        vec![Value::symbol("integerp"), target_val],
                                    )));
                                }
                            }
                        }
                    }
                    Op::Return => {
                        // An empty frame returns nil. `pop` counts from the
                        // buffer base, so it must not run at `frame_base`.
                        let result = if cursor.len_slots() > frame_base {
                            unsafe { cursor.pop_unchecked() }
                        } else {
                            Value::NIL
                        };
                        return_value!(result);
                    }
                    Op::SaveCurrentBuffer => {
                        if let Some(buffer_id) = self
                            .ctx
                            .edit
                            .buffers
                            .current_buffer()
                            .map(|buffer| buffer.id())
                        {
                            aux_stack
                                .current_mut()
                                .bind_stack
                                .push(self.ctx.specpdl.len());
                            self.ctx
                                .specpdl
                                .push(SpecBinding::SaveCurrentBuffer { buffer_id });
                        }
                    }
                    Op::SaveExcursion => {
                        if let Some(count) = self.ctx.record_save_excursion() {
                            aux_stack.current_mut().bind_stack.push(count);
                        }
                    }
                    Op::SaveRestriction => {
                        if let Some(saved) = self.ctx.edit.buffers.save_current_restriction_state()
                        {
                            aux_stack
                                .current_mut()
                                .bind_stack
                                .push(self.ctx.specpdl.len());
                            self.ctx.specpdl.push(SpecBinding::save_restriction(saved));
                        }
                    }

                    Op::SaveWindowExcursion => {
                        let body = stk!().pop().unwrap_or(Value::NIL);
                        publish_phase!();
                        let progn_form = Value::cons(Value::symbol("progn"), body);
                        let saved =
                            match crate::emacs_core::builtins::SavedWindowConfiguration::capture(
                                self.ctx,
                                Value::NIL,
                            ) {
                                Ok(saved) => saved,
                                Err(flow) => resume_flow!(flow),
                            };
                        release_bytecode_frame(self.ctx, bc_position);
                        let root_scope = self.ctx.save_vm_roots();
                        self.push_dynamic_vm_root(progn_form);
                        let body_result = self.ctx.with_unwind_scope(|ctx| {
                            ctx.record_native_unwind(
                                crate::emacs_core::eval::NativeUnwindAction::RestoreWindowConfiguration {
                                    configuration: saved,
                                    options: crate::emacs_core::builtins::WindowConfigurationRestoreOptions::default(),
                                },
                            );
                            ctx.eval_sub(progn_form)
                        });
                        self.ctx.restore_vm_roots(root_scope);
                        rejoin_phase_checked!();
                        match body_result {
                            Ok(result) => {
                                stk_push!(result);
                            }
                            Err(flow) => {
                                publish_phase!();
                                resume_flow!(flow)
                            }
                        }
                    }

                    // -- Arithmetic --
                    // Inline fixnum fast paths match GNU Emacs bytecode.c design:
                    // the bytecode opcode IS the contract — no override check needed.
                    Op::Add => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("add-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                // T(n) = 4*n+2. T(b)-2 is representable for every
                                // fixnum; the checked final tagged result fits i64 iff
                                // the Lisp sum/difference fits the fixnum payload.
                                let rhs_payload = fixnum_tagged_i64(b) - FIXNUM_CHECK_VALUE as i64;
                                if let Some(encoded) = fixnum_tagged_i64(a).checked_add(rhs_payload)
                                {
                                    unsafe {
                                        *cursor.peek_back_mut(2) = {
                                            /* SAFETY: bytecode word */
                                            Value::from_bits(encoded as usize)
                                        };
                                        cursor.shrink_by(1);
                                    }
                                    false
                                } else {
                                    // LEAVE both operands on the stack; see comment below.
                                    true
                                }
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Add,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Sub => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("sub-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let rhs_payload = fixnum_tagged_i64(b) - FIXNUM_CHECK_VALUE as i64;
                                if let Some(encoded) = fixnum_tagged_i64(a).checked_sub(rhs_payload)
                                {
                                    unsafe {
                                        *cursor.peek_back_mut(2) = {
                                            /* SAFETY: bytecode word */
                                            Value::from_bits(encoded as usize)
                                        };
                                        cursor.shrink_by(1);
                                    }
                                    false
                                } else {
                                    true
                                }
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Sub,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Mul => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("mul-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if a.is_fixnum()
                                && b.is_fixnum()
                                && let Some(res) = a.xfixnum().checked_mul(b.xfixnum())
                                && (Value::MOST_NEGATIVE_FIXNUM..=Value::MOST_POSITIVE_FIXNUM)
                                    .contains(&res)
                            {
                                unsafe {
                                    *cursor.peek_back_mut(2) = Value::fixnum(res);
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Mul,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Div => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("div-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if let (Some(av), Some(bv)) = (a.as_fixnum_value(), b.as_fixnum_value())
                                && let Some(res) = av.checked_div(bv)
                            {
                                unsafe {
                                    *cursor.peek_back_mut(2) = Value::from_fixnum(res);
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Div,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Rem => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("rem-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if a.is_fixnum() && b.is_fixnum() && b.xfixnum() != 0 {
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        Value::fixnum(a.xfixnum() % b.xfixnum());
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Rem,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Add1 => {
                        let needs_fallback = {
                            if !VERIFIED && cursor.len_slots() <= frame_base {
                                invalid_bytecode!("add1-empty-stack");
                            }
                            let top = unsafe { cursor.top_mut() };
                            if top.is_fixnum()
                                && let Some(encoded) =
                                    fixnum_tagged_i64(*top).checked_add(1_i64 << FIXNUM_SHIFT)
                            {
                                // SAFETY: `encoded` preserves fixnum tag bits without overflow.
                                *top = unsafe { Value::from_bits(encoded as usize) };
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 1;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Add1,
                                args_start,
                                1
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Sub1 => {
                        let needs_fallback = {
                            if !VERIFIED && cursor.len_slots() <= frame_base {
                                invalid_bytecode!("sub1-empty-stack");
                            }
                            let top = unsafe { cursor.top_mut() };
                            if top.is_fixnum()
                                && let Some(encoded) =
                                    fixnum_tagged_i64(*top).checked_sub(1_i64 << FIXNUM_SHIFT)
                            {
                                // SAFETY: `encoded` preserves fixnum tag bits without overflow.
                                *top = unsafe { Value::from_bits(encoded as usize) };
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 1;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Sub1,
                                args_start,
                                1
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Negate => {
                        let needs_fallback = {
                            if !VERIFIED && cursor.len_slots() <= frame_base {
                                invalid_bytecode!("negate-empty-stack");
                            }
                            let top = unsafe { cursor.top_mut() };
                            if top.is_fixnum() && top.xfixnum() != Value::MOST_NEGATIVE_FIXNUM {
                                *top = Value::fixnum(-top.xfixnum());
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 1;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Negate,
                                args_start,
                                1
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }

                    // -- Comparison --
                    // Inline fixnum fast paths match GNU Emacs bytecode.c, with
                    // forward-only straight-line fusion when immediately followed
                    // by `GotoIfNil` (no `branch_to!` back-edge expansion in the
                    // comparison arms, keeping `run_loop` compact while fusing
                    // `while`/`if`/`when` loops). Backward `GotoIfNil` falls
                    // through to its normal arm so `driver_quitcounter`/OSR run.
                    Op::Eqlsign => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("eqlsign-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let cond = a.bits() == b.bits();
                                if allow_skip_ops
                                    && let &Op::GotoIfNil(target) = unsafe { &*pc_ptr }
                                {
                                    let target_ptr = unsafe { ops_ptr.add(target as usize) };
                                    if target_ptr >= pc_ptr {
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(unsafe { &*pc_ptr });
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        unsafe { cursor.shrink_by(2) };
                                        if !cond {
                                            pc_ptr = target_ptr;
                                        }
                                        continue;
                                    }
                                }
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        if cond { Value::T } else { Value::NIL };
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::NumEq,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Gtr => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("gtr-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let cond = fixnum_gt(a, b);
                                if allow_skip_ops
                                    && let &Op::GotoIfNil(target) = unsafe { &*pc_ptr }
                                {
                                    let target_ptr = unsafe { ops_ptr.add(target as usize) };
                                    if target_ptr >= pc_ptr {
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(unsafe { &*pc_ptr });
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        unsafe { cursor.shrink_by(2) };
                                        if !cond {
                                            pc_ptr = target_ptr;
                                        }
                                        continue;
                                    }
                                }
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        if cond { Value::T } else { Value::NIL };
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Gt,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Lss => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("lss-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let cond = fixnum_lt(a, b);
                                if allow_skip_ops
                                    && let &Op::GotoIfNil(target) = unsafe { &*pc_ptr }
                                {
                                    let target_ptr = unsafe { ops_ptr.add(target as usize) };
                                    if target_ptr >= pc_ptr {
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(unsafe { &*pc_ptr });
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        unsafe { cursor.shrink_by(2) };
                                        if !cond {
                                            pc_ptr = target_ptr;
                                        }
                                        continue;
                                    }
                                }
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        if cond { Value::T } else { Value::NIL };
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Lt,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Leq => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("leq-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let cond = fixnum_le(a, b);
                                if allow_skip_ops
                                    && let &Op::GotoIfNil(target) = unsafe { &*pc_ptr }
                                {
                                    let target_ptr = unsafe { ops_ptr.add(target as usize) };
                                    if target_ptr >= pc_ptr {
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(unsafe { &*pc_ptr });
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        unsafe { cursor.shrink_by(2) };
                                        if !cond {
                                            pc_ptr = target_ptr;
                                        }
                                        continue;
                                    }
                                }
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        if cond { Value::T } else { Value::NIL };
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Le,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Geq => {
                        let needs_fallback = {
                            if !VERIFIED
                                && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                            {
                                invalid_bytecode!("geq-stack-underflow");
                            }
                            let b = unsafe { cursor.peek_back(1) };
                            let a = unsafe { cursor.peek_back(2) };
                            if (((a.bits() ^ FIXNUM_CHECK_VALUE) | (b.bits() ^ FIXNUM_CHECK_VALUE))
                                & FIXNUM_CHECK_MASK)
                                == 0
                            {
                                let cond = fixnum_ge(a, b);
                                if allow_skip_ops
                                    && let &Op::GotoIfNil(target) = unsafe { &*pc_ptr }
                                {
                                    let target_ptr = unsafe { ops_ptr.add(target as usize) };
                                    if target_ptr >= pc_ptr {
                                        #[cfg(feature = "vm-profile")]
                                        vm_profile::bump(unsafe { &*pc_ptr });
                                        pc_ptr = unsafe { pc_ptr.add(1) };
                                        if OWNER {
                                            owner_dispatches += 1;
                                        }
                                        unsafe { cursor.shrink_by(2) };
                                        if !cond {
                                            pc_ptr = target_ptr;
                                        }
                                        continue;
                                    }
                                }
                                unsafe {
                                    *cursor.peek_back_mut(2) =
                                        if cond { Value::T } else { Value::NIL };
                                    cursor.shrink_by(1);
                                }
                                false
                            } else {
                                true
                            }
                        };
                        if needs_fallback {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Ge,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Max => {
                        let b = unsafe { cursor.peek_back(1) };
                        let a = unsafe { cursor.peek_back(2) };
                        if a.is_fixnum() && b.is_fixnum() {
                            unsafe {
                                *cursor.peek_back_mut(2) = if fixnum_ge(a, b) { a } else { b };
                                cursor.shrink_by(1);
                            }
                        } else {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Max,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }
                    Op::Min => {
                        let b = unsafe { cursor.peek_back(1) };
                        let a = unsafe { cursor.peek_back(2) };
                        if a.is_fixnum() && b.is_fixnum() {
                            unsafe {
                                *cursor.peek_back_mut(2) = if fixnum_le(a, b) { a } else { b };
                                cursor.shrink_by(1);
                            }
                        } else {
                            let args_start = cursor.len_slots() - 2;
                            let result = vm_try!(self.call_arith_builtin_from_stack_args(
                                function.code_cold(),
                                pc_index!() - 1,
                                ArithGenericKind::Min,
                                args_start,
                                2
                            ));
                            unsafe { cursor.set_len_unchecked(args_start) };
                            stk_push!(result);
                        }
                    }

                    // -- List operations --
                    // Inline car/cdr/car-safe/cdr-safe match GNU Emacs exactly:
                    // direct cons field access, nil passthrough, error on wrong type.
                    Op::Car => {
                        // SAFETY: both `VERIFIED` (decode.rs unary rule) and
                        // `!VERIFIED` (opcode_min_operands gate at loop head)
                        // prove at least 1 operand in this frame.
                        let top = unsafe { cursor.top_mut() };
                        if top.is_cons() {
                            *top = if !observe_collections {
                                if OWNER {
                                    top.cons_car_atomic()
                                } else {
                                    top.cons_car_unobserved()
                                }
                            } else {
                                Self::cons_car_observed::<OWNER>(*top)
                            };
                        } else if !top.is_nil() {
                            // GNU `Bcar`/`Bcdr` signal with the argument still
                            // TOP (`TOP = Fcar (TOP)`). Owner mode: it must
                            // stay on the published stack so the ticket's
                            // request roots it while the datum is built.
                            let val = *top;
                            vm_try!(Err::<(), Flow>(signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("listp"), val]
                            )));
                        }
                        // nil → nil: no change needed
                    }
                    Op::Cdr => {
                        // SAFETY: both `VERIFIED` and `!VERIFIED` prove >= 1 operand.
                        let top = unsafe { cursor.top_mut() };
                        if top.is_cons() {
                            *top = if !observe_collections {
                                if OWNER {
                                    top.cons_cdr_atomic()
                                } else {
                                    top.cons_cdr_unobserved()
                                }
                            } else {
                                Self::cons_cdr_observed::<OWNER>(*top)
                            };
                        } else if !top.is_nil() {
                            let val = *top;
                            vm_try!(Err::<(), Flow>(signal(
                                LispCondition::WrongTypeArgument,
                                vec![Value::symbol("listp"), val]
                            )));
                        }
                    }
                    Op::CarSafe => {
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_cons() {
                            if !observe_collections {
                                if OWNER {
                                    top.cons_car_atomic()
                                } else {
                                    top.cons_car_unobserved()
                                }
                            } else {
                                Self::cons_car_observed::<OWNER>(*top)
                            }
                        } else {
                            Value::NIL
                        };
                    }
                    Op::CdrSafe => {
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_cons() {
                            if !observe_collections {
                                if OWNER {
                                    top.cons_cdr_atomic()
                                } else {
                                    top.cons_cdr_unobserved()
                                }
                            } else {
                                Self::cons_cdr_observed::<OWNER>(*top)
                            }
                        } else {
                            Value::NIL
                        };
                    }
                    Op::Cons => {
                        let cdr_val = unsafe { cursor.peek_back(1) };
                        let car_val = unsafe { cursor.peek_back(2) };
                        // The Context owns the heap: allocate through it
                        // directly instead of Value::cons's thread-local
                        // heap lookup (a TLS access per cons on the hottest
                        // allocation opcode). A detached owner allocates from
                        // its book instead; on a miss it takes the ticket, with
                        // both operands still on the published prefix
                        // (ALLOCATION A1).
                        let cons = if OWNER && self.owner_mode_active() {
                            match self.owner_alloc_cons(car_val, cdr_val) {
                                Some(cons) => cons,
                                None => vm_try!(Ok::<Value, Flow>(
                                    self.ctx.tagged_heap.alloc_cons(car_val, cdr_val)
                                )),
                            }
                        } else {
                            self.ctx.tagged_heap.alloc_cons(car_val, cdr_val)
                        };
                        unsafe {
                            *cursor.peek_back_mut(2) = cons;
                            cursor.shrink_by(1);
                        }
                    }
                    &Op::List(n) => {
                        let n = n as usize;
                        unverified_frame_operands!(n, "list-underflow");
                        let start = stk!().len().saturating_sub(n);
                        // GNU bytecode.c:BlistN keeps operands on the bytecode
                        // stack and calls Flist(n, &TOP).  Keep the same stack
                        // rooting discipline here and build from the live slice.
                        // A detached owner builds from the tail out of its book;
                        // on any miss the partial list (unreferenced) is
                        // dropped and the whole list is built under one ticket
                        // (ALLOCATION A1).
                        let owner_list = if OWNER && self.owner_mode_active() {
                            let mut tail = Value::NIL;
                            let mut built = true;
                            for index in (start..stk!().len()).rev() {
                                let item = stk!()[index];
                                match self.owner_alloc_cons(item, tail) {
                                    Some(cons) => tail = cons,
                                    None => {
                                        built = false;
                                        break;
                                    }
                                }
                            }
                            if built {
                                Some(tail)
                            } else {
                                // `vm_try!` publishes the cursor first: the
                                // operands are then the published prefix of
                                // `bc_buf`, at the same indices.
                                Some(vm_try!(Ok::<Value, Flow>({
                                    let ctx = &mut *self.ctx;
                                    ctx.tagged_heap.list_from_slice(&ctx.bc_buf[start..])
                                })))
                            }
                        } else {
                            None
                        };
                        let result = match owner_list {
                            Some(list) => list,
                            None => self.ctx.tagged_heap.list_from_slice(&stk!()[start..]),
                        };
                        stk!().truncate(start);
                        stk_push!(result);
                    }
                    Op::Length => {
                        let val = unsafe { *cursor.top_ref() };
                        let result = vm_try_no_gc!(builtins::builtin_length_1(&mut *self.ctx, val));
                        unsafe { *cursor.top_mut() = result };
                    }
                    Op::Nth => {
                        let n = unsafe { cursor.peek_back(2) };
                        let list = unsafe { cursor.peek_back(1) };
                        let result = vm_try_pure!(builtins::bytecode_nth_values(n, list));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Nthcdr => {
                        let n = unsafe { cursor.peek_back(2) };
                        let list = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_nthcdr_2(&mut *self.ctx, n, list));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Elt => {
                        let seq = unsafe { cursor.peek_back(2) };
                        let idx = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_elt_2(&mut *self.ctx, seq, idx));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Setcar => {
                        let cell = unsafe { cursor.peek_back(2) };
                        let newcar = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_setcar_2(&mut *self.ctx, cell, newcar));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Setcdr => {
                        let cell = unsafe { cursor.peek_back(2) };
                        let newcdr = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_setcdr_2(&mut *self.ctx, cell, newcdr));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Nconc => {
                        unverified_frame_operands!(2, "nconc-underflow");
                        let start = stk!().len().saturating_sub(2);
                        let result =
                            vm_try_pure!(builtins::builtin_nconc_slice_values(&stk!()[start..]));
                        stk!().truncate(start);
                        stk_push!(result);
                    }
                    Op::Nreverse => {
                        let value = unsafe { *cursor.top_ref() };
                        let result =
                            vm_try_no_gc!(builtins::builtin_nreverse_1(&mut *self.ctx, value));
                        unsafe { *cursor.top_mut() = result };
                    }
                    Op::Member => {
                        let elt = unsafe { cursor.peek_back(2) };
                        let list = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_member_2(&mut *self.ctx, elt, list));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Memq => {
                        let elt = unsafe { cursor.peek_back(2) };
                        let list = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_memq_2(&mut *self.ctx, elt, list));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Assq => {
                        let key = unsafe { cursor.peek_back(2) };
                        let alist = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_assq_2(&mut *self.ctx, key, alist));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }

                    // -- Type predicates --
                    // Pure inline tag checks, zero function calls. Matches GNU exactly.
                    Op::Symbolp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("symbolp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        let is_sym = top.is_symbol(self.ctx.symbol_mode());
                        *top = if is_sym { Value::T } else { Value::NIL };
                    }
                    Op::Consp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("consp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_cons() { Value::T } else { Value::NIL };
                    }
                    Op::Stringp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("stringp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_string() {
                            Value::T
                        } else {
                            Value::NIL
                        };
                    }
                    Op::Listp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("listp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_cons() || top.is_nil() {
                            Value::T
                        } else {
                            Value::NIL
                        };
                    }
                    Op::Integerp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("integerp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_integer() {
                            Value::T
                        } else {
                            Value::NIL
                        };
                    }
                    Op::Numberp => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("numberp-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_number() {
                            Value::T
                        } else {
                            Value::NIL
                        };
                    }
                    Op::Null | Op::Not => {
                        if !VERIFIED && cursor.len_slots() <= frame_base {
                            invalid_bytecode!("not-empty-stack");
                        }
                        let top = unsafe { cursor.top_mut() };
                        *top = if top.is_nil() { Value::T } else { Value::NIL };
                    }
                    Op::Eq => {
                        if !VERIFIED && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                        {
                            invalid_bytecode!("eq-stack-underflow");
                        }
                        let b = unsafe { cursor.peek_back(1) };
                        let a = unsafe { cursor.peek_back(2) };
                        let result = if a.bits() == b.bits() {
                            true
                        } else if self.ctx.symbols_with_pos_enabled {
                            neovm_value::value::eq_value_swp(&a, &b, true)
                        } else {
                            false
                        };
                        unsafe {
                            *cursor.peek_back_mut(2) = if result { Value::T } else { Value::NIL };
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Equal => {
                        let a = unsafe { cursor.peek_back(2) };
                        let b = unsafe { cursor.peek_back(1) };
                        let result = vm_try_no_gc!(builtins::builtin_equal_2(&mut *self.ctx, a, b));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }

                    // -- String operations --
                    &Op::Concat(n) => {
                        let n = n as usize;
                        unverified_frame_operands!(n, "concat-underflow");
                        let start = stk!().len().saturating_sub(n);
                        // GNU bytecode.c:BconcatN passes the stack slice directly
                        // to Fconcat instead of materializing an argument vector.
                        let result = vm_try_pure!(builtins::builtin_concat(&stk!()[start..]));
                        stk!().truncate(start);
                        stk_push!(result);
                    }
                    Op::Substring => {
                        unverified_frame_operands!(3, "substring-underflow");
                        let start = stk!().len().saturating_sub(3);
                        let result = vm_try_pure!(builtins::builtin_substring(&stk!()[start..]));
                        stk!().truncate(start);
                        stk_push!(result);
                    }
                    Op::StringEqual => {
                        let a = unsafe { cursor.peek_back(2) };
                        let b = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_string_equal_2(&mut *self.ctx, a, b));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::StringLessp => {
                        let a = unsafe { cursor.peek_back(2) };
                        let b = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_string_lessp_2(&mut *self.ctx, a, b));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }

                    // -- Vector operations --
                    Op::Aref => {
                        if !VERIFIED && (cursor.len_slots() < frame_base || depth!(frame_base) < 2)
                        {
                            invalid_bytecode!("aref-stack-underflow");
                        }
                        let array = unsafe { cursor.peek_back(2) };
                        let index = unsafe { cursor.peek_back(1) };
                        let result = if !observe_collections
                            && let Some(fast) = builtins::aref_fast(array, index)
                        {
                            fast
                        } else {
                            vm_try_no_gc!(builtins::builtin_aref_values_in_vm_context_slot(
                                &self.ctx, array, index
                            ))
                        };
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Aset => {
                        // GNU bytecode.c:Baset runs Faset directly, regardless
                        // of advice or the symbol's function cell. The primitive
                        // may allocate or signal, but cannot run Lisp or collect.
                        unverified_frame_operands!(3, "aset-underflow");
                        let start = stk!().len().saturating_sub(3);
                        let result = vm_try_pure!(builtins::builtin_aset_args_in_vm_context_slot(
                            &self.ctx,
                            &stk!()[start..]
                        ));
                        stk!().truncate(start);
                        stk_push!(result);
                        // Re-derive live constants if any bytecode constants
                        // vector has been mutated in this process.
                        if neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() != 0 {
                            let (ptr, len) = reload_frame_constants_parts(function);
                            // SAFETY: `ptr..ptr+len` is the active frame's live constants slice.
                            constants = unsafe { std::slice::from_raw_parts(ptr, len) };
                        }
                    }

                    // -- Symbol operations --
                    Op::SymbolValue => {
                        let len = stk!().len();
                        let sym = stk!()[len - 1];
                        let result = vm_try!(builtins::builtin_symbol_value_1(&mut *self.ctx, sym));
                        stk!()[len - 1] = result;
                    }
                    Op::SymbolFunction => {
                        let sym = unsafe { *cursor.top_ref() };
                        let result =
                            vm_try_no_gc!(builtins::builtin_symbol_function_1(&mut *self.ctx, sym));
                        unsafe { *cursor.top_mut() = result };
                    }
                    Op::Set => {
                        let len = stk!().len();
                        let sym = stk!()[len - 2];
                        let val = stk!()[len - 1];
                        // GNU `Bset` is `Fset` (`src/bytecode.c:1193-1198`),
                        // which notifies variable watchers: publish the
                        // active frame's position before the set can run
                        // Lisp.
                        release_bytecode_frame(self.ctx, bc_position);
                        let result = vm_try!(builtins::builtin_set_2(&mut *self.ctx, sym, val));
                        stk!()[len - 2] = result;
                        stk!().pop();
                    }
                    Op::Fset => {
                        let len = stk!().len();
                        let sym = stk!()[len - 2];
                        let val = stk!()[len - 1];
                        let result = vm_try!(builtins::builtin_fset_2(&mut *self.ctx, sym, val));
                        stk!()[len - 2] = result;
                        stk!().pop();
                    }
                    Op::Get => {
                        let sym = unsafe { cursor.peek_back(2) };
                        let prop = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_get_2(&mut *self.ctx, sym, prop));
                        unsafe {
                            *cursor.peek_back_mut(2) = result;
                            cursor.shrink_by(1);
                        }
                    }
                    Op::Put => {
                        let sym = unsafe { cursor.peek_back(3) };
                        let prop = unsafe { cursor.peek_back(2) };
                        let val = unsafe { cursor.peek_back(1) };
                        let result =
                            vm_try_no_gc!(builtins::builtin_put_3(&mut *self.ctx, sym, prop, val));
                        unsafe {
                            *cursor.peek_back_mut(3) = result;
                            cursor.shrink_by(2);
                        }
                    }

                    // -- Error handling --
                    &Op::PushConditionCase(target) => {
                        let stack_len = stk!().len();
                        let spec_depth = self.ctx.specpdl.len();
                        let bsl = aux_stack.current_mut().bind_stack.len();
                        let resume_id = self.ctx.allocate_resume_id();
                        aux_stack.current_mut().handlers.push(Handler::Condition);
                        self.ctx
                            .push_condition_frame(ConditionFrame::ConditionCase {
                                conditions: Value::symbol("error"),
                                resume: ResumeTarget::VmConditionCase {
                                    resume_id,
                                    target,
                                    stack_len,
                                    spec_depth,
                                    bind_stack_len: bsl,
                                },
                            });
                    }
                    &Op::PushConditionCaseRaw(target) => {
                        // GNU bytecode consumes the handler pattern operand from TOS.
                        let conditions = stk!().pop().unwrap_or(Value::NIL);
                        let stack_len = stk!().len();
                        let spec_depth = self.ctx.specpdl.len();
                        let bsl = aux_stack.current_mut().bind_stack.len();
                        let resume_id = self.ctx.allocate_resume_id();
                        aux_stack.current_mut().handlers.push(Handler::Condition);
                        self.ctx
                            .push_condition_frame(ConditionFrame::ConditionCase {
                                conditions,
                                resume: ResumeTarget::VmConditionCase {
                                    resume_id,
                                    target,
                                    stack_len,
                                    spec_depth,
                                    bind_stack_len: bsl,
                                },
                            });
                    }
                    &Op::PushCatch(target) => {
                        let tag = stk!().pop().unwrap_or(Value::NIL);
                        let stack_len = stk!().len();
                        let spec_depth = self.ctx.specpdl.len();
                        let bsl = aux_stack.current_mut().bind_stack.len();
                        let resume_id = self.ctx.allocate_resume_id();
                        aux_stack.current_mut().handlers.push(Handler::Condition);
                        self.ctx.push_condition_frame(ConditionFrame::Catch {
                            tag,
                            resume: ResumeTarget::VmCatch {
                                resume_id,
                                target,
                                stack_len,
                                spec_depth,
                                bind_stack_len: bsl,
                            },
                        });
                    }
                    Op::PopHandler => {
                        if aux_stack.current_mut().handlers.pop().is_some() {
                            self.ctx.pop_condition_frame();
                        }
                    }
                    Op::UnwindProtectPop => {
                        let cleanup = stk!().pop().unwrap_or(Value::NIL);
                        aux_stack
                            .current_mut()
                            .bind_stack
                            .push(self.ctx.specpdl.len());
                        let lexenv = self.ctx.lexenv;
                        let eval_depth = if ITU_ACTIVE && itu_source_depth.is_some() {
                            std::num::NonZeroUsize::new(self.ctx.depth)
                        } else {
                            None
                        };
                        self.ctx.push_specpdl_with(|| SpecBinding::UnwindProtect {
                            forms: cleanup,
                            lexenv,
                            eval_depth,
                        });
                    }
                    Op::Throw => {
                        let val = stk!().pop().unwrap_or(Value::NIL);
                        let tag = stk!().pop().unwrap_or(Value::NIL);
                        publish_phase!();
                        resume_flow!(Flow::throw_with_symbols(tag, val, self.ctx.symbol_mode()))
                    }

                    // -- Closure --
                    &Op::MakeClosure(idx) => {
                        let val = constants[idx as usize];
                        if let Some(bc_data) = val.get_bytecode_data() {
                            let mut closure = bc_data.clone();
                            // The ops bytes are unchanged. set_env drops the
                            // certificate because entry depth can change;
                            // restore the seal and recompute the proof.
                            let keep_seal = closure.ops_sealed();
                            closure.set_env(Some(self.ctx.lexenv));
                            if keep_seal {
                                /* SAFETY: ops bytes are unchanged. seal_ops already succeeded on this function, and clone copied those ops. set_env only cleared the flag. */
                                unsafe { closure.mark_ops_sealed() };
                                closure.refresh_stack_verification();
                            }
                            stk_push!(Value::make_bytecode(closure));
                        } else {
                            stk_push!(val);
                        }
                    }

                    // -- Builtin escape hatch --
                    &Op::CallBuiltin(name_idx, n) => {
                        let name_id = sym_id_at(constants, name_idx);
                        #[cfg(feature = "vm-profile")]
                        vm_profile::bump_entry(name_id, vm_profile::ENTRY_CALLBUILTIN);
                        let n = n as usize;
                        unverified_frame_operands!(n, "call-builtin-underflow");
                        let args_start = stk!().len().saturating_sub(n);
                        // This is the internal representation of a primitive
                        // opcode, never a Bcall specialization. GNU calls the
                        // primitive directly; genuine calls remain Op::Call.
                        // A primitive opcode can still run Lisp (a buffer
                        // change runs before/after-change-functions, a word
                        // motion runs word-boundary-function, ...): publish
                        // the active frame's position before the primitive,
                        // as GNU's bc->fp still names this frame. The
                        // decision is the registration-time reentry policy;
                        // the publish itself is outlined cold code.
                        if crate::emacs_core::eval::inline_subr_reentry(name_id)
                            == crate::emacs_core::eval::PrimitiveReentry::MayRunLisp
                        {
                            publish_primitive_position(self.ctx, bc_position);
                        }
                        let result = vm_try!(
                            /* SAFETY: bc_buf[args_start..args_start + n] is the staged span this call passes on. */
                            unsafe {
                                self.dispatch_vm_builtin_by_id_from_stack(
                                    function.code_cold(),
                                    name_id,
                                    args_start,
                                    n,
                                )
                            }
                        );
                        stk!().truncate(args_start);
                        stk_push!(result);
                        poll_quit!(bc_position);
                    }
                    // Mirrors GNU bytecode.c inline dispatch of opcodes
                    // 0140-0177 etc. — the symbol name is encoded in the
                    // op, no constants-pool lookup.
                    &Op::CallBuiltinSym(sym, n) => {
                        #[cfg(feature = "vm-profile")]
                        vm_profile::bump_entry(sym, vm_profile::ENTRY_CALLBUILTINSYM);
                        let n = n as usize;
                        unverified_frame_operands!(n, "call-builtin-underflow");
                        let args_start = stk!().len().saturating_sub(n);
                        // GNU runs the inline opcodes as dedicated cases; the
                        // registration-time kind picks the matching shape here
                        // (pure buffer reads without a call, fixed-arity subrs
                        // straight off the stack) and leaves the rest to the
                        // generic by-symbol dispatch.
                        use crate::emacs_core::eval::InlineSubrKind;
                        if ITU_ACTIVE {
                            self.ctx.itu.vm_note_call_pc(frame_base, pc_index!() - 1);
                        }
                        let inline = crate::emacs_core::eval::inline_subr(sym);
                        let result = match inline.kind {
                            // The four read-only fast paths cannot run Lisp or collect.
                            InlineSubrKind::Point => vm_try_no_gc!(self.op_point()),
                            InlineSubrKind::PointMin => vm_try_no_gc!(self.op_point_min()),
                            InlineSubrKind::PointMax => vm_try_no_gc!(self.op_point_max()),
                            InlineSubrKind::CurrentBuffer => {
                                vm_try_no_gc!(self.op_current_buffer())
                            }
                            // A registered primitive can run Lisp (insert runs
                            // the change hooks, forward-word runs its boundary
                            // function, ...): publish the active frame's
                            // position first, as GNU's bc->fp still names this
                            // frame when the primitive runs.
                            InlineSubrKind::Direct => {
                                if inline.reentry
                                    == crate::emacs_core::eval::PrimitiveReentry::MayRunLisp
                                {
                                    publish_primitive_position(self.ctx, bc_position);
                                }
                                vm_try!(Self::call_fixed_builtin_direct(
                                    self.ctx,
                                    inline.function,
                                    sym,
                                    args_start,
                                    n,
                                ))
                            }
                            InlineSubrKind::Generic => {
                                if inline.reentry
                                    == crate::emacs_core::eval::PrimitiveReentry::MayRunLisp
                                {
                                    publish_primitive_position(self.ctx, bc_position);
                                }
                                vm_try!(
                                    /* SAFETY: bc_buf[args_start..args_start + n] is the staged span this call passes on. */
                                    unsafe {
                                        self.dispatch_call_builtin_sym(
                                            function.code_cold(),
                                            sym,
                                            args_start,
                                            n,
                                        )
                                    }
                                )
                            }
                        };
                        stk!().truncate(args_start);
                        stk_push!(result);
                        poll_quit!(bc_position);
                    }
                }
            }

            // No fall-off tail: `seal_ops` guarantees the dispatch loop above
            // only exits through an explicit control transfer (Return, error
            // flow, or frame transition).
        }
    }

    // -- Helper methods --

    #[doc(hidden)]
    pub fn builtin_name_id(name: &str) -> SymId {
        lookup_interned(name).unwrap_or_else(|| intern(name))
    }

    #[doc(hidden)]
    pub fn apply_builtin_id() -> SymId {
        Self::cached_builtin_id("apply", &APPLY_ID)
    }

    /// GNU bytecode `Bvarref` by SymId.
    ///
    /// GNU `src/bytecode.c` reads bytecode variables with `Fsymbol_value`;
    /// it does not consult the interpreter lexical environment.  Lexical
    /// bytecode variables are compiled as stack/closure accesses instead.
    ///
    /// Leaf fast path for `Plainval` reads (zero callee-saved pushes, zero
    /// stack frame, direct tail-call to [`Self::fast_path_var_ref_slow`] for
    /// `Localized`, `Forwarded`, `Varalias`, `DedicatedBufferLocal`, and
    /// `VoidVariable`).
    #[inline(never)]
    #[doc(hidden)]
    pub fn fast_path_var_ref(&mut self, name_id: SymId) -> EvalResult {
        use neovm_value::symbol::SymbolRedirect;
        if let Some(sym) = self.ctx.obarray.get_by_id(name_id)
            && matches!(sym.redirect(), SymbolRedirect::Plainval)
            && let Some(val) = sym.plain_value()
            && !val.is_unbound()
            && (!val.is_nil()
                || neovm_edit::buffer::buffer::DedicatedBufferLocal::is_not_dedicated_fast(name_id))
        {
            return Ok(val);
        }
        self.fast_path_var_ref_slow(name_id)
    }

    /// Outlined slow path of [`Self::fast_path_var_ref`]: resolves `Localized`
    /// (buffer-local), `Forwarded`, simple plain `Varalias`, and
    /// `DedicatedBufferLocal` in a single `ob.get_by_id` lookup before falling
    /// back to [`Self::lookup_var_id`].
    #[inline(never)]
    fn fast_path_var_ref_slow(&mut self, name_id: SymId) -> EvalResult {
        use neovm_value::symbol::SymbolRedirect;
        let ob = &self.ctx.obarray;
        let sym = ob.get_by_id(name_id).ok_or_else(|| {
            signal(
                LispCondition::VoidVariable,
                vec![Value::from_sym_id(name_id)],
            )
        })?;
        match sym.redirect() {
            SymbolRedirect::Plainval => {
                if let Some(val) = sym.plain_value()
                    && !val.is_unbound()
                {
                    if let Some(dedicated) =
                        neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(name_id)
                        && let Some(buf) = self.ctx.edit.buffers.current_buffer()
                    {
                        return Ok(dedicated.read(buf));
                    }
                    return Ok(val);
                }
            }
            SymbolRedirect::Localized => {
                if let Some(buf) = self.ctx.edit.buffers.current_buffer()
                    && let Some(value) = ob.read_localized_symbol_for_buffer(
                        name_id,
                        sym,
                        buf.id(),
                        buf.local_var_alist_value(),
                    )
                {
                    return if value.is_unbound() {
                        Err(signal(
                            LispCondition::VoidVariable,
                            vec![Value::from_sym_id(name_id)],
                        ))
                    } else {
                        Ok(self.ctx.project_quit_flag_read(name_id, value))
                    };
                }
            }
            SymbolRedirect::Forwarded => {
                if let Some(fwd) = sym.forwarded_descriptor() {
                    if let Some(value) = fwd.load() {
                        return Ok(value);
                    }
                    if let Some(projection) = fwd.thread_projection() {
                        return match self.ctx.read_projected_value_fast(name_id, projection) {
                            crate::emacs_core::eval::SymbolValueLookup::Bound(value) => Ok(value),
                            crate::emacs_core::eval::SymbolValueLookup::Unbound => Err(signal(
                                LispCondition::VoidVariable,
                                vec![Value::from_sym_id(name_id)],
                            )),
                        };
                    }
                }
            }
            SymbolRedirect::Varalias => {
                if neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(name_id).is_none()
                    && neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(name_id).is_none()
                    && let Some(target) = sym.alias_target()
                    && neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(target)
                        .is_none()
                    && let Some(value) =
                        ob.get_by_id(target).and_then(|target| target.plain_value())
                    && !value.is_unbound()
                {
                    return Ok(value);
                }
            }
        }
        self.lookup_var_id(name_id)
    }

    // Keep alias/local cache probes out of the common plain/forwarded reader.
    // Inlining all four representations expands that reader's dispatch and
    // adds work even when these shortcuts cannot apply.
    #[inline(never)]
    #[doc(hidden)]
    pub fn lookup_var_id(&mut self, name_id: SymId) -> EvalResult {
        use neovm_value::symbol::SymbolRedirect;
        let ob = &self.ctx.obarray;
        if let Some(sym) = ob.get_by_id(name_id) {
            match sym.redirect() {
                SymbolRedirect::Varalias => {
                    // Preserve original-name buffer identities and re-read the
                    // current target; chains, cycles and void cells fall through.
                    if neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(name_id)
                        .is_none()
                        && neovm_edit::buffer::buffer::lookup_buffer_slot_by_sym_id(name_id)
                            .is_none()
                    {
                        if let Some(target) = sym.alias_target()
                            && neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(target)
                                .is_none()
                            && let Some(value) =
                                ob.get_by_id(target).and_then(|target| target.plain_value())
                            && !value.is_unbound()
                        {
                            return Ok(value);
                        }
                    }
                }
                SymbolRedirect::Localized => {
                    // Reuse the existing buffer-id/epoch cache before constructing
                    // a buffer Value or gathering general forwarding inputs.
                    if let Some(buf) = self.ctx.edit.buffers.current_buffer()
                        && let Some(value) = ob.read_localized_symbol_for_buffer(
                            name_id,
                            sym,
                            buf.id(),
                            buf.local_var_alist_value(),
                        )
                    {
                        return if value.is_unbound() {
                            Err(signal(
                                LispCondition::VoidVariable,
                                vec![Value::from_sym_id(name_id)],
                            ))
                        } else {
                            Ok(self.ctx.project_quit_flag_read(name_id, value))
                        };
                    }
                }
                _ => {}
            }
        }

        let resolved = crate::emacs_core::builtins::symbols::resolve_variable_alias_id_in_obarray(
            &self.ctx.obarray,
            name_id,
        )?;

        // Phase 9 of the symbol-redirect refactor: if the symbol's
        // redirect tag is LOCALIZED or FORWARDED, the new redirect
        // machinery is the source of truth. Route the read through
        // `find_symbol_value_in_buffer` which will swap the BLV
        // cache for LOCALIZED and read the slot for FORWARDED.
        //
        // For PLAINVAL / VARALIAS, fall through to the PLAINVAL fast path
        // via `find_symbol_value`. With Phase B complete, every LOCALIZED
        // symbol is handled by the redirect dispatch above.
        let redirect = self.ctx.obarray.get_by_id(resolved).map(|s| s.redirect());
        if matches!(
            redirect,
            Some(SymbolRedirect::Localized | SymbolRedirect::Forwarded)
        ) {
            let (cur_val, alist, slots_ptr, buf_id, local_flags) =
                match self.ctx.edit.buffers.current_buffer() {
                    Some(buf) => (
                        Value::make_buffer(buf.id()),
                        buf.local_var_alist_value(),
                        Some(&buf.slots()[..] as *const [Value]),
                        Some(buf.id()),
                        buf.local_flags(),
                    ),
                    None => (Value::NIL, Value::NIL, None, None, 0u64),
                };
            let defaults_ptr: *const [Value] =
                &self.ctx.edit.buffers.buffer_defaults[..] as *const [Value];
            // Safety: the slots and defaults pointers are valid for
            // the duration of this call because we hold `&mut self.ctx`,
            // the buffer and BufferManager live inside `self.ctx`, and
            // `find_symbol_value_in_buffer` does not mutate the
            // buffer manager. The raw pointer dance is only needed
            // because `find_symbol_value_in_buffer` also needs
            // `&mut self.ctx.obarray` for the BLV swap-in, and the
            // borrow checker can't express "hold slices of two
            // fields while mutating a third" across the method call.
            let slots_opt: Option<&[Value]> = slots_ptr.map(|p| unsafe { &*p });
            let defaults_opt: Option<&[Value]> = Some(unsafe { &*defaults_ptr });
            if let Some(val) = self.ctx.obarray.find_symbol_value_in_buffer(
                resolved,
                buf_id,
                cur_val,
                alist,
                slots_opt,
                local_flags,
                defaults_opt,
            ) {
                // `Qunbound` from the BLV cache / alist walk marks a
                // void LOCALIZED binding for this buffer — signal
                // `void-variable` instead of returning the sentinel
                // to the caller. Mirrors GNU `Fsymbol_value` which
                // signals when `find_symbol_value` returns
                // `Qunbound`. A thread projection reads UNBOUND here too;
                // its canonical value answers on this branch.
                if val.is_unbound() {
                    return self.ctx.projected_value_or_void(name_id, resolved);
                }
                return Ok(val);
            }
        }

        // For variables like `buffer-undo-list` that are not slot-backed
        // but have per-buffer state (SharedUndoState), the obarray
        // default is nil while the buffer-local value is the live
        // undo list.  Check buffer-local before falling through to
        // the obarray default so the byte-compiled code sees the
        // correct per-buffer value.
        // Global (Plainval) specials are never in any `local_var_alist`, so skip
        // the per-buffer scan for them (slot/undo names still resolve inside the
        // gated call). See `Obarray::is_localized`.
        let name_localized = self.ctx.obarray.is_localized(name_id);
        if let Some(buf) = self.ctx.edit.buffers.current_buffer()
            && let Some(val) = buf.get_buffer_local_by_sym_id_gated(name_id, name_localized)
            && !val.is_nil()
        {
            return Ok(val);
        }

        // GNU `bytecode.c:Bvarref` falls back to `Fsymbol_value`.
        if let Some(val) = self
            .ctx
            .visible_runtime_variable_value_by_id_resolved(resolved)
        {
            return Ok(val);
        }

        // Retry buffer-local for nil-valued defaults (e.g. unset
        // `buffer-undo-list` on a clean buffer).
        if let Some(buf) = self.ctx.edit.buffers.current_buffer()
            && let Some(val) = buf.get_buffer_local_by_sym_id_gated(name_id, name_localized)
        {
            return Ok(val);
        }

        Err(signal(
            LispCondition::VoidVariable,
            vec![Value::from_sym_id(name_id)],
        ))
    }

    /// GNU bytecode `Bvarset` by SymId.
    ///
    /// Like `Bvarref`, bytecode assignment is dynamic.  Lexical bytecode
    /// locals are stack slots, not `varset` targets.
    #[inline(never)]
    #[doc(hidden)]
    pub fn assign_var_id(&mut self, name_id: SymId, value: Value) -> Result<(), Flow> {
        // The general `Bvarset`. Both callers (the `Op::VarSet` arm and the JIT
        // `varset` shim) have already offered the write to
        // `Context::try_set_plain_variable` — the one-store path for a plain
        // cell — before paying their rooting, so it is not repeated here.
        debug_assert!(
            !self.ctx.obarray.is_plain_value_cell_id(name_id)
                || self.ctx.runtime_binding_has_projection(name_id),
            "a plain unprojected cell must have taken the fast path"
        );
        let resolved = crate::emacs_core::builtins::symbols::resolve_variable_alias_id_in_obarray(
            &self.ctx.obarray,
            name_id,
        )?;

        // GNU `set_internal`'s `SYMBOL_NOWRITE` arm (`src/data.c:1687-1697`):
        // a keyword re-assigned its own value is a silent no-op, not a signal.
        use neovm_value::symbol::ConstantWrite;
        match self.ctx.obarray.classify_constant_write(resolved, value) {
            ConstantWrite::Writable => {}
            ConstantWrite::KeywordSelfAssign => return Ok(()),
            ConstantWrite::Refused => {
                return Err(signal(
                    LispCondition::SettingConstant,
                    vec![Value::from_sym_id(name_id)],
                ));
            }
        }

        // Phase 9b of the symbol-redirect refactor: for LOCALIZED
        // symbols, route the write through
        // Obarray::set_internal_localized which updates the BLV
        // cache and (for auto-create `Set` writes with
        // `local_if_set`) extends the current buffer's
        // local_var_alist. The legacy set_runtime_binding_in_state
        // path below stays populated as a fallback until Phase 10
        // deletes it.
        use neovm_value::symbol::{SetInternalBind, SymbolRedirect};
        // GNU's bytecode `Bvarset` is `Fset` (`src/bytecode.c`), so it lands in
        // the same `set_internal` -> `store_symval_forwarding` the tree-walk
        // interpreter uses. Run the forward type's rule here, once, before any
        // of the storage fast paths below -- each of which writes a different
        // cell and would otherwise have to remember the rule itself.
        let value = crate::emacs_core::eval::check_forwarded_store(
            &self.ctx.obarray,
            &self.ctx.edit.buffers,
            &self.ctx.specpdl,
            resolved,
            value,
        )?
        .value();
        let redirect = self.ctx.obarray.get_by_id(resolved).map(|s| s.redirect());
        // Phase 10B: FORWARDED writes go to the buffer slot the
        // descriptor points at. Mirrors GNU
        // `store_symval_forwarding` for the BUFFER_OBJFWD arm
        // (`data.c:1374-1471`).
        //
        // Phase 10D: for conditional slots (`local_flags_idx >= 0`),
        // also set the per-buffer local-flags bit so subsequent reads
        // route to `slots[off]` rather than `buffer_defaults`. This
        // mirrors GNU `set_internal` SYMBOL_FORWARDED arm at
        // `data.c:1774-1786` which calls `SET_PER_BUFFER_VALUE_P`.
        if matches!(redirect, Some(SymbolRedirect::Forwarded))
            && let Some(buf_id) = self.ctx.edit.buffers.current_buffer_id()
        {
            let buf_fwd = self
                .ctx
                .obarray
                .get_by_id(resolved)
                .and_then(|s| s.forwarded_descriptor())
                .and_then(|fwd| fwd.as_buffer_obj_fwd());
            {
                if let Some(buf_fwd) = buf_fwd {
                    let Some(slot) = buf_fwd.buffer_slot() else {
                        // Only a thread projection's header has no slot.
                        return self.assign_projected_var_id(name_id, resolved, value);
                    };
                    let offset = slot.index();
                    let flags_idx = buf_fwd.local_flags_idx;
                    let slot_exists = self
                        .ctx
                        .edit
                        .buffers
                        .get(buf_id)
                        .is_some_and(|buf| offset < buf.slots().len());
                    if slot_exists {
                        crate::emacs_core::eval::validate_buffer_slot_write(
                            buf_fwd.predicate,
                            value,
                        )?;
                        let where_value = Value::make_buffer(buf_id);
                        self.run_variable_watchers_by_id_with_where(
                            resolved,
                            &value,
                            &Value::NIL,
                            "set",
                            &where_value,
                        )?;
                        if let Some(buf) = self.ctx.edit.buffers.get_mut(buf_id) {
                            buf.set_slot(slot, value);
                            if flags_idx >= 0 {
                                buf.set_slot_local_flag(slot, true);
                            }
                        }
                        self.ctx.publish_buffer_local_binding_write_by_resolved_id(
                            buf_id, resolved, value,
                        );
                        return Ok(());
                    }
                }
            }
        }

        if matches!(redirect, Some(SymbolRedirect::Localized))
            && let Some(first_buf_id) = self.ctx.edit.buffers.current_buffer_id()
        {
            if self.ctx.watchers.has_watchers(resolved) {
                let where_value = self.ctx.variable_watcher_where_for_set_by_id(resolved);
                self.run_variable_watchers_by_id_with_where(
                    resolved,
                    &value,
                    &Value::NIL,
                    "set",
                    &where_value,
                )?;
            }
            // GNU `set_internal' reads the current buffer AFTER notifying the
            // watchers, which may have switched it.  Extract buffer state
            // before the obarray borrow.
            let buf_id = self
                .ctx
                .edit
                .buffers
                .current_buffer_id()
                .unwrap_or(first_buf_id);
            let (cur_val, alist) = match self.ctx.edit.buffers.get(buf_id) {
                Some(buf) => (Value::make_buffer(buf.id()), buf.local_var_alist_value()),
                None => (Value::NIL, Value::NIL),
            };
            // GNU `eval.c:3559-3577 (let_shadows_buffer_binding_p)`
            // only treats SPECPDL_LET_DEFAULT for the current buffer
            // as shadowing. SPECPDL_LET_LOCAL is explicitly excluded
            // by bug#62419.  Asked lazily, after the watchers, as GNU
            // `set_internal' does.
            let (specpdl, buffers) = (&self.ctx.specpdl, &self.ctx.edit.buffers);
            let new_alist = self.ctx.obarray.set_internal_localized_with(
                resolved,
                value,
                cur_val,
                alist,
                SetInternalBind::Set,
                || {
                    crate::emacs_core::eval::let_shadows_buffer_binding_p_in_state(
                        specpdl, buffers, resolved,
                    )
                },
            );
            // Store back the (possibly extended) alist.
            if let Some(buf) = self.ctx.edit.buffers.get_mut(buf_id) {
                buf.replace_local_var_alist(resolved, new_alist);
            }
            if self
                .ctx
                .obarray
                .get_by_id(resolved)
                .and_then(|sym| sym.blv_cache_hit(buf_id))
                .is_some_and(|hit| hit.found())
            {
                self.ctx
                    .publish_buffer_local_binding_write_by_resolved_id(buf_id, resolved, value);
            } else {
                self.ctx
                    .publish_runtime_binding_write_by_resolved_id(resolved, value);
            }
            return Ok(());
        }

        // Legacy path: set_runtime_binding_in_state routes to
        // either BufferLocals or the obarray value cell. Phase 10
        // deletes this call once every LOCALIZED symbol is
        // exclusively served by the new BLV path above.
        let where_value = self.ctx.variable_watcher_where_for_set_by_id(resolved);
        self.run_variable_watchers_by_id_with_where(
            resolved,
            &value,
            &Value::NIL,
            "set",
            &where_value,
        )?;
        crate::emacs_core::eval::set_runtime_binding_in_state(&mut *self.ctx, resolved, value)?;
        self.ctx
            .publish_runtime_binding_write_by_resolved_id(resolved, value);
        Ok(())
    }

    /// `Bvarset` of a thread-projected variable: GNU's `set_internal`
    /// (`src/data.c:1678-1831`) through the evaluator's `setq` path, where
    /// this owner's binding takes the write first. Watchers run on the
    /// projected cell.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn assign_projected_var_id(
        &mut self,
        name_id: SymId,
        _resolved: SymId,
        value: Value,
    ) -> Result<(), Flow> {
        self.ctx.assign_setq_dynamic_by_id(name_id, value).map(drop)
    }

    #[doc(hidden)]
    pub fn run_variable_watchers_by_id(
        &mut self,
        sym_id: SymId,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id_with_where(
            sym_id,
            new_value,
            old_value,
            operation,
            &Value::NIL,
        )
    }

    #[doc(hidden)]
    pub fn run_variable_watchers_by_id_with_where(
        &mut self,
        sym_id: SymId,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
        where_value: &Value,
    ) -> Result<(), Flow> {
        if !self.ctx.watchers.has_watchers(sym_id) {
            return Ok(());
        }
        if self.ctx.active_variable_watchers.contains(&sym_id) {
            return Ok(());
        }
        let calls =
            self.ctx
                .watchers
                .notify_watchers(sym_id, new_value, old_value, operation, where_value);
        self.ctx.active_variable_watchers.insert(sym_id);
        for (callback, args) in calls {
            if let Err(err) = self.call_function_with_roots(callback, &args) {
                self.ctx.active_variable_watchers.remove(&sym_id);
                return Err(err);
            }
        }
        self.ctx.active_variable_watchers.remove(&sym_id);
        Ok(())
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn run_variable_watchers(
        &mut self,
        name: &str,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id(intern(name), new_value, old_value, operation)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn run_variable_watchers_with_where(
        &mut self,
        name: &str,
        new_value: &Value,
        old_value: &Value,
        operation: &str,
        where_value: &Value,
    ) -> Result<(), Flow> {
        self.run_variable_watchers_by_id_with_where(
            intern(name),
            new_value,
            old_value,
            operation,
            where_value,
        )
    }

    #[doc(hidden)]
    pub fn call_function_with_roots(&mut self, function: Value, args: &[Value]) -> EvalResult {
        self.call_function(function, args.iter().copied().collect::<LispArgVec>())
    }

    #[inline]
    #[doc(hidden)]
    pub fn call_function1(&mut self, function: Value, arg: Value) -> EvalResult {
        let mut args = LispArgVec::new();
        args.push(arg);
        self.call_function(function, args)
    }

    #[inline]
    #[doc(hidden)]
    pub fn call_function2(&mut self, function: Value, arg0: Value, arg1: Value) -> EvalResult {
        let mut args = LispArgVec::new();
        args.push(arg0);
        args.push(arg1);
        self.call_function(function, args)
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn ensure_selected_frame_id(&mut self) -> FrameId {
        let mut buffers = neovm_edit::buffer::BufferManagerMut::new(&mut self.ctx.edit.buffers);
        crate::emacs_core::eval::display_query_hooks::ensure_selected_frame_id(
            &mut self.ctx.frames,
            &mut buffers,
        )
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    #[doc(hidden)]
    pub fn resolve_frame_id(
        &mut self,
        arg: Option<&Value>,
        predicate: &str,
    ) -> Result<FrameId, Flow> {
        let Some(val) = arg else {
            return Ok(self.ensure_selected_frame_id());
        };
        match val.kind() {
            ValueKind::Nil => Ok(self.ensure_selected_frame_id()),
            // No `Fixnum` arm -- an integer is not a frame; see
            // `frame::builtin_framep`.
            ValueKind::Veclike(VecLikeType::Frame) => {
                let id = val.as_frame_id().unwrap();
                let fid = FrameId(id);
                if self.ctx.frames.get(fid).is_some() {
                    Ok(fid)
                } else {
                    Err(signal(
                        LispCondition::WrongTypeArgument,
                        vec![Value::from_sym_id(intern(predicate)), *val],
                    ))
                }
            }
            _ => Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::from_sym_id(intern(predicate)), *val],
            )),
        }
    }

    /// GNU `bytecode.c:795-799`: a `Bcall` that found `debug_on_next_call` set
    /// records its backtrace frame and enters the ENTRY debugger before it
    /// dispatches; the frame it recorded is also flagged `debug_on_exit`, so
    /// the pop below re-enters the debugger on the way out.
    ///
    /// Deliberately not folded into [`Vm::call_function`]: that helper also
    /// serves `Op::CallBuiltin` and `Op::Apply`, which correspond to GNU's
    /// inline opcodes and to `Fapply`'s own dispatch -- neither of which GNU
    /// arms at the bytecode level.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn call_function_debugged(&mut self, func_val: Value, args: LispArgVec) -> EvalResult {
        let bt_count = self.ctx.specpdl.len();
        self.ctx.push_backtrace_frame(func_val, &args);
        let entered = match self
            .ctx
            .take_debug_on_call_arm(crate::emacs_core::debug_on_call::DebugOnCallCode::Funcall)
        {
            Some(arm) => self.ctx.do_debug_on_call(arm),
            None => Ok(()),
        };
        let result = match entered {
            Err(flow) => Err(flow),
            Ok(()) => self.call_function_untraced_owned(func_val, args),
        };
        let result = self.ctx.dispatch_signal_result_if_needed(result);
        self.ctx
            .pop_bytecode_backtrace_frame_with_result(bt_count, result)
    }

    #[inline(never)]
    #[doc(hidden)]
    pub fn call_function(&mut self, func_val: Value, args: impl Into<LispArgVec>) -> EvalResult {
        let args = args.into();
        let bt_count = self.ctx.specpdl.len();
        self.ctx.push_backtrace_frame(func_val, &args);
        let result = self.call_function_untraced_owned(func_val, args);
        let result = self.ctx.dispatch_signal_result_if_needed(result);
        // Same GNU Bcall/Breturn single-entry pop as
        // call_function_from_stack_args; falls back inside on imbalance.
        self.ctx
            .pop_bytecode_backtrace_frame_with_result(bt_count, result)
    }

    /// Read a (dynamic/global) variable for JIT code with the interpreter's
    /// `Op::VarRef` semantics — delegates to the same `fast_path_var_ref`
    /// (Plainval fast path, buffer-locals, redirects; signals `void-variable`).
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn varref_for_jit(&mut self, name_id: SymId) -> EvalResult {
        self.fast_path_var_ref(name_id)
    }

    /// Assign a (dynamic/global) variable for JIT code with the interpreter's
    /// `Op::VarSet` semantics — delegates to the same `assign_var_id` (may run
    /// variable watchers, i.e. arbitrary lisp; may signal).
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn varset_for_jit(&mut self, name_id: SymId, value: Value) -> Result<(), Flow> {
        self.assign_var_id(name_id, value)
    }

    /// `Op::CallBuiltin` for JIT code: direct primitive dispatch and a quit
    /// poll. Symbol calls use `call_for_jit` and
    /// retain function-cell/override resolution.
    #[doc(hidden)]
    pub fn callbuiltin_for_jit(&mut self, name_id: SymId, args: LispArgVec) -> EvalResult {
        self.callbuiltinsym_for_jit(name_id, args)
    }

    /// `Op::CallBuiltinSym` for JIT code — ALWAYS the direct named dispatch,
    /// never the function cell (GNU parity: bytecode-inlined primitives
    /// bypass advice; see the interpreter arm's comment), plus the trailing
    /// quit poll.
    #[doc(hidden)]
    pub fn callbuiltinsym_for_jit(&mut self, sym: SymId, args: LispArgVec) -> EvalResult {
        let result = self.dispatch_vm_builtin_id(sym, args)?;
        self.ctx.maybe_quit()?;
        Ok(result)
    }

    /// Spread an `Op::Apply` suffix after its caller publishes the cursor.
    /// Explicit arguments stay below the trailing list slot. The callee's
    /// operand stays below `args_start`; the expanded arguments remain rooted
    /// on `bc_buf` through the same generic stack-call protocol.
    /// The synchronous call uses only this VM's owning mutator context.
    #[inline(never)]
    #[doc(hidden)]
    pub fn apply_arguments_from_stack(
        &mut self,
        func_val: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        // The opcode calls this helper only for a positive operand count.
        // Preserve list_to_vec's Floyd check and empty fallback for dotted or
        // circular lists; this boundary does not change Lisp behavior.
        let last = self.ctx.bc_buf[args_start + nargs - 1];
        let spread = list_to_vec(&last).unwrap_or_default();
        self.ctx.bc_buf.truncate(args_start + nargs - 1);
        self.ctx.bc_buf.reserve(spread.len());
        self.ctx.bc_buf.extend_from_slice(&spread);
        let total = nargs - 1 + spread.len();
        // No added bytecode-call depth guard or direct-builtin fast path.
        /* SAFETY: bc_buf[args_start..args_start + total] is the staged span this call passes on. */
        unsafe { self.call_function_from_stack_args(func_val, args_start, total, false) }
    }

    /// One bytecode-level `apply` with the interpreter's `Op::Apply` semantics:
    /// spread the last argument as a list and use the plain traced
    /// `call_function` path (`Op::Apply` has no
    /// nesting-depth guard — mirror that exactly). Used by the JIT apply shim;
    /// keep in sync with the `Op::Apply` arm of `run_loop`. The caller polls
    /// `maybe_quit` first and roots `func_val` + `raw_args` (the spread values
    /// stay reachable through the rooted list).
    #[doc(hidden)]
    pub fn apply_for_jit(&mut self, func_val: Value, mut raw_args: LispArgVec) -> EvalResult {
        if raw_args.is_empty() {
            return self.call_function(func_val, LispArgVec::new());
        }
        // Spread the last argument.
        if let Some(last) = raw_args.pop() {
            let spread = list_to_vec(&last).unwrap_or_default();
            raw_args.extend(spread);
        }
        self.call_function(func_val, raw_args)
    }

    /// One bytecode-level function call with the interpreter's `Op::Call`
    /// semantics: the Lisp nesting-depth guard and traced `call_function`
    /// path. Used by the JIT call shim (`jit::compile::neovm_jit_call`) so
    /// compiled code re-enters the runtime through exactly the interpreter's
    /// call path — keep in sync with the `Op::Call` arm of `run_loop`, which
    /// keeps arguments rooted on the operand stack.
    ///
    /// The `nargs` arguments are ALREADY on `bc_buf` at `args_start` — the JIT
    /// shim pushed them straight from its native call-args slot, skipping a
    /// `LispArgVec` round-trip + per-arg scratch rooting (`bc_buf` is
    /// GC-traced, so the args are rooted across the call). The caller
    /// truncates `bc_buf` back to `args_start` afterwards. The subr fast path
    /// reads the args in place; only the non-subr fallback materializes a
    /// `LispArgVec` (for the traced `call_function`).
    ///
    /// The caller polls `maybe_quit` first (GNU `bytecode.c:Bcall` order).
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_for_jit_stack(
        &mut self,
        func_val: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        // GNU `bytecode.c:795-799`.  This is the JIT's lowering of `Bcall`, so
        // it carries the arm just as the interpreter's `Op::Call` arm does.
        if self.ctx.debug_on_next_call_is_armed() {
            let args: LispArgVec = self.ctx.bc_buf[args_start..args_start + nargs]
                .iter()
                .copied()
                .collect();
            return self.with_bytecode_call_depth(|vm| vm.call_function_debugged(func_val, args));
        }
        // One resolution: the direct-builtin variant of the stack call covers
        // the builtin probe (same resolved callee, same dispatcher) and the
        // bytecode arm (backtrace span + one run_frame copy, as the
        // interpreter's Op::Call), so the generic seam no longer resolves
        // twice and pays an extra layer per call (17K generic calls per org
        // font-lock op).
        let result = self.with_bytecode_call_depth(|vm| /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
            vm.call_function_from_stack_args(func_val, args_start, nargs, true)
        })?;
        Ok(result)
    }

    /// Armed speculated direct-SUBR call for the JIT subr spec shim
    /// (`jit::compile::neovm_jit_call_subr_spec`): the shim VALIDATED that
    /// `sym_id`'s function cell still holds `subr_value` (per-site epoch check
    /// against `function_epoch`, re-validated on epoch moves) and that no
    /// compiler function overrides are active — so the symbol resolution that
    /// `resolve_stack_call_target` would perform is provably redundant and is
    /// skipped. Everything ELSE mirrors [`call_for_jit_stack`] on a symbol
    /// callee resolving to a builtin subr, clause by clause:
    ///
    /// * the recursion-depth guard (`with_bytecode_call_depth`) — one
    ///   increment per call, `max-lisp-eval-depth` signals identically;
    /// * the backtrace frame records the SYMBOL (what the generic path's
    ///   `func_val` is at an `Op::Call` on a constant symbol), args read from
    ///   the GC-traced `bc_buf` in place;
    /// * the `SubrEntry` is read FRESH from the subr object on EVERY call —
    ///   `update_static_subr_object_entry` rewrites entries IN PLACE keeping
    ///   the value bits identical, so the fn pointer / arity / dispatch kind
    ///   may all have changed since compile time while the armed check still
    ///   passes. A rewritten entry that stopped being a plain builtin falls
    ///   back to the traced `call_function` on the SYMBOL — the exact spot
    ///   `resolve_stack_call_target` would classify as generic;
    /// * the arity signal (`wrong-number-of-arguments`) is checked against
    ///   that fresh entry INSIDE the backtrace frame, with the subr object as
    ///   payload (resolved subr-object parity);
    /// * dispatch through the stack-args dispatcher using the frozen
    ///   physical finite width (including legacy vector/slice entries); genuine
    ///   MANY entries keep the exact supplied prefix. The frame above keeps
    ///   original `nargs` in either case;
    /// * the debugger dispatch (`dispatch_signal_result_if_needed`) + frame
    ///   pop with result.
    ///
    /// NOT replicated here: the `+`/`logand`/`logior`/
    /// `logxor` fixnum fast-value paths (genuine MANY slices, never speculated — and
    /// they are pure result-equal shortcuts anyway).
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_spec_subr_stack(
        &mut self,
        sym_id: SymId,
        subr_value: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
        unsafe {
            self.call_spec_subr_stack_with_frame(
                sym_id,
                subr_value,
                Value::from_sym_id(sym_id),
                args_start,
                nargs,
            )
        }
    }

    /// [`call_spec_subr_stack`](Self::call_spec_subr_stack) with an explicit
    /// backtrace-frame function value. The JIT's speculation shims record the
    /// SYMBOL (what their call site named); the interpreter's
    /// `CallBuiltin`/`CallBuiltinSym` route records the SUBR object, exactly
    /// what its former `funcall_general(subr, args)` route recorded — so
    /// `mapbacktrace` sees `#<subr insert>` identically compiled vs interp
    /// (`jit_cbsym_spec_insert_backtrace_shows_subr_frame_like_interp`).
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_spec_subr_stack_with_frame(
        &mut self,
        sym_id: SymId,
        subr_value: Value,
        frame_func: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        // GNU `bytecode.c:795-799`: the speculated subr call is still a
        // `Bcall`, so it carries the arm like every other lowering of one.
        if self.ctx.debug_on_next_call_is_armed() {
            let func_val = Value::from_sym_id(sym_id);
            let args: LispArgVec = self.ctx.bc_buf[args_start..args_start + nargs]
                .iter()
                .copied()
                .collect();
            return self.with_bytecode_call_depth(|vm| vm.call_function_debugged(func_val, args));
        }
        self.with_bytecode_call_depth(|vm| {
            let func_val = frame_func;
            let entry = subr_call_entry_from_value(subr_value)
                .map(|(_, entry)| entry)
                .filter(|entry| entry.dispatch_kind == SubrDispatchKind::Builtin);
            let Some(entry) = entry else {
                // The in-place-rewritten entry is no longer a plain builtin:
                // mirror call_for_jit_stack's non-subr arm — full traced call
                // on the SYMBOL.
                let args: LispArgVec = vm.ctx.bc_buf[args_start..args_start + nargs]
                    .iter()
                    .copied()
                    .collect();
                return vm.call_function(func_val, args);
            };
            let backtrace = vm
                .ctx
                .push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
            let result = if nargs < entry.min_args as usize
                || entry.max_args.is_some_and(|max| nargs > max as usize)
            {
                Err(signal(
                    LispCondition::WrongNumberOfArguments,
                    vec![subr_value, Value::fixnum(nargs as i64)],
                ))
            } else {
                match entry.function {
                    Some(function) => /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                        Vm::dispatch_builtin_subr_from_stack_args_unchecked(
                            vm.ctx, function, entry.max_args, args_start, nargs,
                        )
                    },
                    None => Err(signal(LispCondition::VoidFunction, vec![func_val])),
                }
            };
            vm.ctx.finish_traced_builtin_call(backtrace, result)
        })
    }

    /// V3 + native-to-native speculated direct call: the caller's spec site is
    /// armed, so `callee` is the compile-time bytecode object the symbol
    /// `called` (a symbol `Value`) still names, and `args_ptr` addresses
    /// `nargs` pre-marshaled argument words (the caller's native call-args
    /// slot). The callee's backtrace frame records `called`, as GNU's
    /// `Bcall` does. Resolve and cache the callee's compiled leaf in
    /// `leaf_slot`, then run it DIRECTLY under the recursion-depth guard —
    /// skipping the `funcall_general` dispatch and the compiled-cache hash
    /// lookup that `call_for_jit_stack` would pay.
    ///
    /// When the callee is a pure pass-through for this argument count (simple
    /// fixed arity, no `&optional` nil-pad / `&rest` list), the args go
    /// STRAIGHT to the callee's native entry — no `LispArgVec`, no per-arg
    /// scratch rooting, no re-marshal (the per-call cost that dominates
    /// call-heavy compiled code). Otherwise the args are marshaled and rooted
    /// (still skipping dispatch + hash lookup). Returns `None` when the callee
    /// can't be fast-pathed (body `NotCompilable`, or an arity mismatch the
    /// strict path must signal), leaving the shim to fall back to
    /// `call_for_jit_stack`.
    ///
    /// The recursion-depth guard is applied exactly as `call_for_jit_stack` applies
    /// it (one increment per call) so deeply recursive compiled functions
    /// signal `max-lisp-eval-depth` instead of overflowing the native stack.
    /// The cached leaf handle is sound because the per-thread `COMPILED` cache
    /// never evicts. The native pass-through needs no arg rooting: the caller's
    /// `maybe_quit` already returned Ok (which does not collect) and nothing
    /// allocates on a lisp heap before the callee's entry reads its args.
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words (the caller's
    /// call-args slot, populated immediately before the spec shim was called)
    /// and remain valid for the entire call.
    ///
    /// Only ever called from the JIT spec shim (`jit::compile`, itself
    /// `#[cfg(feature = "jit")]`) and references `jit::compile`/`jit::cache`
    /// types, so it must be gated too — otherwise the no-jit production build
    /// (workspace `neovm-core` is `default-features = false`) fails to compile.
    #[cfg(feature = "jit")]
    /// Takes the CONTEXT, not a `Vm`: this is the JIT shim's per-call fast
    /// path, and `Vm::from_context` eagerly zero-fills its call caches — a
    /// measured ~22 Ir/call tax the armed path must not pay. Only the cold
    /// defensive deopt fallback below builds a `Vm`.
    #[doc(hidden)]
    pub(crate) unsafe fn call_armed_callee_native(
        ctx: &mut crate::emacs_core::eval::Context,
        called: Value,
        callee: Value,
        slot: &crate::emacs_core::jit::compile::SpecSlot,
        args_ptr: *const i64,
        nargs: usize,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        // GNU `bytecode.c:798`: a `Bcall` with `debug_on_next_call` set must
        // record a frame and enter the entry debugger.  This native-to-native
        // fast path has no way to run Lisp mid-call, so it deopts exactly the
        // way a wrong arg count does -- `None` sends the call to the strict
        // `call_for_jit_stack` path, which arms it.  Cold: the
        // flag is down in every non-debugging process.
        if ctx.debug_on_next_call_is_armed() || callee.bytecode_constants_mutated() {
            return None;
        }
        let mut ptr = slot.leaf_ptr();
        let bc = if ptr.is_null() {
            let bc = callee.get_bytecode_data()?;
            let ctx_ptr = core::ptr::from_mut(&mut *ctx);
            // SAFETY: ctx_ptr comes from this live owner-thread Context. The
            // mutable borrow stays dormant until cache resolution completes.
            match unsafe { crate::emacs_core::jit::cache::resolve_spec_call_leaf(ctx_ptr, bc) }? {
                crate::emacs_core::jit::cache::SpecCallLeaf::Armable(ready) => ptr = ready,
                crate::emacs_core::jit::cache::SpecCallLeaf::RetainedUpgrade(leaf) => {
                    // SAFETY: forwarded from caller.
                    return unsafe {
                        Self::run_retained_upgrade_from_spec(
                            ctx, called, callee, bc, &leaf, args_ptr, nargs,
                        )
                    };
                }
            }
            // Arm the shim's fast-path key with the leaf: this site's
            // argument count is fixed, so how the leaf takes the call is
            // decided here, once -- as laid out, or normalized into a frame
            // buffer of the leaf's arity: missing `&optional` slots
            // nil-filled, a `&rest` tail consed into its last slot.
            // SAFETY: `ptr` names a cache-held leaf (see below).
            let leaf = unsafe { &*ptr };
            // The arity bound is the frame buffer's: an exact-arity call
            // passes its slot through at any width.
            let passthrough = leaf.is_pure_passthrough(nargs);
            let direct = if leaf.accepts(nargs)
                && (passthrough
                    || leaf.arity <= crate::emacs_core::jit::compile::FAST_PATH_MAX_ARITY)
            {
                bc.jit_constant_base()
            } else {
                core::ptr::null()
            };
            // SAFETY: `ptr` is a live cache leaf resolved from `callee`,
            // `direct` is either null or `bc`'s 8-byte-aligned constants base,
            // and the flags match `leaf`'s ABI/eligibility.
            unsafe {
                slot.arm_leaf(
                    ptr,
                    direct,
                    !passthrough,
                    !leaf.direct_call_eligible(),
                    leaf.entry_shape == crate::emacs_core::jit::compile::EntryShape::RawRegister,
                );
            }
            // A compiled site may then call the leaf itself (S2.1b): its
            // register entry, armed last, for an exact-arity call of a
            // frameless body the shim would enter raw (the key's flags
            // clear). Knob-gated; nothing reads it but a direct site.
            if crate::emacs_core::jit::compile::jit_direct_call_on()
                && neovm_value::tagged::mutate::bytecode_constants_mutation_epoch() == 0
            {
                // SAFETY: `slot` was just armed above via `slot.arm_leaf` with
                // this cache-resident `leaf`, which stays live in the active or
                // retired JIT cache for the slot's lifetime.
                unsafe {
                    crate::emacs_core::jit::compile::arm_direct_entry_if_eligible(
                        slot, leaf, nargs,
                    );
                }
            }
            bc
        } else {
            // A cached leaf is the proof that `get_bytecode_data` once ran
            // on these bits (it is resolved from the instruction stream that
            // call returned, materializing a mapped stub in place, once, for
            // good), and the epoch proof above says `callee` -- the site's
            // baked `expected` bits -- is what the binding holds now, so the
            // object is alive. That it is bytecode and filled rests on the
            // heap, not on identity: bytecode lives in a typed arena whose
            // recycled slots only ever hold a whole `ByteCodeFunction`, and
            // mapped stubs are never freed. (Identity is NOT proved -- see
            // the re-validate arm's bits compare in `neovm_jit_call_spec`;
            // this read is the same the old type-checked one made.) The
            // type check and stub probe were six instructions per armed call.
            // SAFETY: as argued.
            unsafe { callee.bytecode_data_materialized_by_caller() }
        };
        // SAFETY: `ptr` names a cache-held leaf, valid here because the tagged-heap
        // identity is STABLE during native execution (the only thing that drops
        // cache leaves is `cache::clear()` on a heap-identity change, and the heap
        // is only swapped by top-level entry points, never nested inside a running
        // native leaf — so no `clear()` fires while this spec-slot pointer is live
        // on the native stack). See `resolve_compiled_leaf_ptr` for the full
        // invariant. (NOT "the cache never evicts" — it can; audit #1.)
        let leaf = unsafe { &*ptr };
        // Test/debug-build evidence that the fast path actually fires (vs silently
        // falling back to call_for_jit_stack on every call). Counted here rather
        // than in the shared runner below so it stays a count of SPECULATED
        // calls, not of every native-to-native call.
        //
        // CFG CONTRACT (RELEASE-TEST-SUPPORT-CFG): the counter's reader is
        // compiled under `test-support`, which a unified release workspace
        // test build enables on this LIB while `cfg(test)` and
        // `debug_assertions` are both off for the dependency. The callee gate
        // must include `feature = "test-support"` so it stays a superset of
        // the reader; never narrow the reader instead.
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        if leaf.accepts(nargs) {
            crate::emacs_core::jit::compile::SPEC_FAST_CALL_COUNT
                .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: forwarded from caller.
        unsafe {
            Self::run_leaf_native_to_native(
                ctx,
                called,
                callee,
                bc,
                leaf,
                args_ptr,
                nargs,
                CalleeFrameArgs::CallerSlot,
            )
        }
    }

    /// Pending upgrades retain executable T1 without publishing it into the
    /// spec slot. Keep this rare route out of the ordinary arming path; the
    /// owning handle survives any replacement during the activation.
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words that remain valid
    /// for the entire call.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) unsafe fn run_retained_upgrade_from_spec(
        ctx: &mut crate::emacs_core::eval::Context,
        called: Value,
        callee: Value,
        bc: &ByteCodeFunction,
        leaf: &crate::emacs_core::jit::compile::CompiledLeaf,
        args_ptr: *const i64,
        nargs: usize,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        #[cfg(any(test, debug_assertions, feature = "test-support"))]
        if leaf.accepts(nargs) {
            crate::emacs_core::jit::compile::SPEC_FAST_CALL_COUNT
                .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        // SAFETY: forwarded from caller.
        unsafe {
            Self::run_leaf_native_to_native(
                ctx,
                called,
                callee,
                bc,
                leaf,
                args_ptr,
                nargs,
                CalleeFrameArgs::CallerSlot,
            )
        }
    }

    /// Native-to-native call of a callee that is ALREADY a bytecode value —
    /// no symbol, so nothing to speculate on and nothing to re-validate.
    ///
    /// This is the shape the byte compiler produces for every function that is
    /// named only lexically: `cl-flet`/`cl-labels` locals, `lambda` literals
    /// passed to `mapcar`/`sort`, a closure held in a variable. The compiler
    /// puts the bytecode object straight into the constants vector and emits
    /// `Bcall` on it, so the callee is a *compile-time literal* — more
    /// statically known than a symbol, which still needs an obarray epoch
    /// check. Yet [`find_spec_sites`](crate::emacs_core::jit::compile) tags
    /// only SYMBOL constants, so before this entry every such call took the
    /// fully generic shim: six frames, two argument copies and two scratch-root
    /// scopes to reach a leaf that
    /// [`call_armed_callee_native`](Self::call_armed_callee_native) reaches in
    /// one.
    ///
    /// The leaf comes from the callee function's OWN armed slot
    /// (`cache::armed_leaf_for_stack_call`) rather than a per-call-site cache:
    /// that is the same epoch-checked, heat-advancing probe the tier
    /// dispatcher uses, so re-tiering and slot retirement keep working, and a
    /// callee that has not tiered up yet simply returns `None` and warms up
    /// through the generic path.
    ///
    /// `None` = not fast-pathable (debugger armed, not bytecode, no armed
    /// leaf, wrong arity); the caller must take the strict path.
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words (the caller's native
    /// call-args slot) that remain valid for the entire call.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub(crate) unsafe fn call_armed_bytecode_value_native(
        ctx: &mut crate::emacs_core::eval::Context,
        callee: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        // GNU `bytecode.c:798`, as in `call_armed_callee_native`: an armed
        // `debug_on_next_call` must enter the entry debugger, which this path
        // cannot do mid-call, so it deopts to the strict path.
        if ctx.debug_on_next_call_is_armed() || callee.bytecode_constants_mutated() {
            return None;
        }
        let bc = callee.get_bytecode_data()?;
        let ptr = crate::emacs_core::jit::cache::armed_leaf_for_native_call(bc, nargs)?;
        // SAFETY: `armed_leaf_for_native_call` returns a leaf armed under the
        // current `leaf_slot_epoch` — see its own contract.
        let leaf = unsafe { &*ptr };
        // SAFETY: forwarded from caller.
        unsafe {
            Self::run_leaf_native_to_native(
                ctx,
                callee,
                callee,
                bc,
                leaf,
                args_ptr,
                nargs,
                CalleeFrameArgs::CallerSlot,
            )
        }
    }

    /// Native-to-native entry for a bare symbol whose cached function cell
    /// resolved to a bytecode object: records `frame_function` (the called
    /// symbol, GNU `Bcall`'s `call_fun`, `src/bytecode.c:792-796`) in the
    /// backtrace frame and runs the armed leaf straight from `args_ptr`.
    /// `callee` stays alive through the symbol's function cell, or past a
    /// mid-call redefinition through `cache::pin_redefined_function`.
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words (the caller's native
    /// call-args slot) that remain valid for the entire call.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub(crate) unsafe fn call_armed_symbol_bytecode_native(
        ctx: &mut crate::emacs_core::eval::Context,
        frame_function: Value,
        callee: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        if ctx.debug_on_next_call_is_armed() || callee.bytecode_constants_mutated() {
            return None;
        }
        let bc = callee.get_bytecode_data()?;
        let ptr = crate::emacs_core::jit::cache::armed_leaf_for_native_call(bc, nargs)?;
        // SAFETY: `armed_leaf_for_native_call` returns a leaf armed under the
        // current `leaf_slot_epoch` — see its own contract.
        let leaf = unsafe { &*ptr };
        // SAFETY: forwarded from caller.
        unsafe {
            Self::run_leaf_native_to_native(
                ctx,
                frame_function,
                callee,
                bc,
                leaf,
                args_ptr,
                nargs,
                CalleeFrameArgs::CallerSlot,
            )
        }
    }

    /// `(apply F ARG... LIST)` from compiled code where F is a bytecode object
    /// with an armed leaf, entered without leaving native code: the builtin
    /// call, `Fapply`'s spread into a vector, `funcall`'s dispatch and the
    /// callee's argument normalization were four layers and ~1,000
    /// instructions per call, and every `cl-generic` dispatcher applies its
    /// method (600 per elb-eieio repeat). Same frames as that path: `apply`'s,
    /// then the callee's with the spread arguments, one level of depth.
    ///
    /// `None` = take the builtin path: `apply` redefined or advised, compiler
    /// overrides active, the debugger armed, F not an armed bytecode leaf
    /// (a symbol, an interpreted closure, a subr), a LIST that is dotted,
    /// circular or longer than the spread buffer, or an arity the leaf
    /// rejects — each of which the builtin handles (and signals) as before.
    ///
    /// # Safety
    /// `args_ptr` must address `nargs >= 2` valid tagged words (the caller's
    /// native call-args slot) that remain valid for the entire call.
    #[cfg(feature = "jit")]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) unsafe fn call_apply_native(
        ctx: &mut crate::emacs_core::eval::Context,
        apply: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        use crate::emacs_core::jit::cache::NativeCallOutcome;
        debug_assert!(nargs >= 2);
        let epoch = {
            // One canonical pair projection serves this pure admission phase;
            // it ends before any callee or allocation-capable path is entered.
            let projection = ctx.dispatch_projection();
            if projection.debug_on_next_call_armed_fast() {
                return None;
            }
            projection.function_epoch()
        };
        if ctx.apply_fast_path_epoch.get() != epoch {
            if !named_builtin_fast_path_allowed_in(ctx, Self::apply_builtin_id()) {
                return None;
            }
            ctx.apply_fast_path_epoch.set(epoch);
        }
        // SAFETY: the caller's `nargs` words.
        let arg = |i: usize| unsafe {
            /* SAFETY: bytecode word */
            Value::from_bits({ *args_ptr.add(i) } as usize)
        };
        let function = arg(0);
        let bc = function.get_bytecode_data()?;
        // The spread: the leading arguments, then LIST's elements. Nothing
        // that can collect runs until the callee's backtrace frame records
        // this buffer (which then roots its values for the call); the
        // elements are also reachable from LIST, itself in `apply`'s frame.
        // A plain array and a count: `SmallVec`'s inline/spilled test on
        // every push was a sixth of this function.
        const SPREAD_MAX: usize = 64;
        if nargs - 2 > SPREAD_MAX {
            return None;
        }
        let mut spread = [std::mem::MaybeUninit::<i64>::uninit(); SPREAD_MAX];
        let mut count = 0;
        for i in 1..nargs - 1 {
            spread[count].write(arg(i).bits() as i64);
            count += 1;
        }
        let mut tail = arg(nargs - 1);
        while tail.is_cons() {
            if count == SPREAD_MAX {
                return None;
            }
            spread[count].write(tail.cons_car().bits() as i64);
            count += 1;
            tail = tail.cons_cdr();
        }
        if !tail.is_nil() {
            return None;
        }
        // The first `count` words are written; the leaf and the callee's
        // backtrace frame read only those.
        let spread_ptr = spread.as_ptr().cast::<i64>();
        let ptr = crate::emacs_core::jit::cache::armed_leaf_for_native_call(bc, count)?;
        // SAFETY: armed under the current `leaf_slot_epoch` (its contract).
        let leaf = unsafe { &*ptr };
        if !leaf.accepts(count) {
            return None;
        }
        #[cfg(any(test, feature = "test-support"))]
        APPLY_NATIVE_CALLS.with(|calls| calls.set(calls.get() + 1));
        let bt_count = ctx.specpdl.len();
        // SAFETY: `args_ptr` addresses `nargs` valid words for the whole call.
        unsafe {
            ctx.push_backtrace_frame_from_native_args(apply, args_ptr, nargs);
        }
        // The spread is this frame's local: the callee's frame records a copy
        // of it, so a contained panic that unwinds through here cannot leave
        // a frame reading a freed buffer.
        // SAFETY: `spread_ptr` addresses `count` initialized tagged words on
        // this stack frame, live for the whole call.
        let outcome = unsafe {
            Self::run_leaf_native_to_native(
                ctx,
                function,
                function,
                bc,
                leaf,
                spread_ptr,
                count,
                CalleeFrameArgs::Local,
            )
        }
        .expect("an accepted arity runs");
        if ctx.pop_native_backtrace_frame(bt_count) {
            return Some(outcome);
        }
        let res = match outcome {
            NativeCallOutcome::Value(v) => Ok(v),
            NativeCallOutcome::FlowStashed => {
                Err(crate::emacs_core::jit::compile::take_pending_flow()
                    .expect("FlowStashed implies a pending flow"))
            }
            NativeCallOutcome::Fallback => unreachable!("Fallback resolved inside the run"),
        };
        Some(NativeCallOutcome::from_result(
            ctx.pop_bytecode_backtrace_frame_with_result(bt_count, res),
        ))
    }

    /// Run `leaf` for `callee` with `args_ptr` as the argument words, without
    /// leaving native code — the shared tail of both native-to-native entries
    /// ([`call_armed_callee_native`](Self::call_armed_callee_native) for a
    /// speculated symbol site, [`call_armed_bytecode_value_native`](Self::call_armed_bytecode_value_native)
    /// for a callee that is already a bytecode VALUE). The two differ only in
    /// how they find the leaf; everything a call must still do — arity signal
    /// deferral, backtrace frame, depth guard, the pass-through/marshal split
    /// and the frame pop — is here, once.
    ///
    /// `None` means the call cannot be fast-pathed and the caller must take
    /// the strict path (which signals `wrong-number-of-arguments` exactly as
    /// the interpreter would).
    ///
    /// `frame_function` is what the callee's backtrace frame records: GNU's
    /// `Bcall` records the value it called (`record_in_backtrace (call_fun =
    /// TOP)`, src/bytecode.c:792-796) -- the SYMBOL for a named call, the
    /// object itself for a call of a value. The object of a named call is
    /// kept alive by the symbol's function cell, and past a redefinition by
    /// the frame (`jit::cache::pin_redefined_function`).
    ///
    /// # Safety
    /// `args_ptr` must address `nargs` valid tagged words that stay valid for
    /// the entire call (the caller's own native call-args slot or local buffer).
    ///
    /// `#[inline(always)]` is load-bearing, not a hint. Extracting this body
    /// out of `call_armed_callee_native` as a plain `fn` cost the speculated
    /// path a call frame and its cross-inlining — `neovm_jit_call_spec` went
    /// from 154 Ir/call to 84 + 104 — and `listlen-tc` (100M speculated
    /// self-recursive calls) regressed 10.8% in instructions, `fibn` 9.0%.
    /// Plain `#[inline]` was DECLINED at this size: the frame was still there
    /// in the callgrind profile and the regression was unchanged to three
    /// digits. Both entries are single-caller shims for their own C-ABI shim,
    /// so forcing it restores the one-frame shape each had.
    #[cfg(feature = "jit")]
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) unsafe fn run_leaf_native_to_native(
        ctx: &mut crate::emacs_core::eval::Context,
        frame_function: Value,
        callee: Value,
        bc: &ByteCodeFunction,
        leaf: &crate::emacs_core::jit::compile::CompiledLeaf,
        args_ptr: *const i64,
        nargs: usize,
        frame_args: CalleeFrameArgs,
    ) -> Option<crate::emacs_core::jit::cache::NativeCallOutcome> {
        // An exact fixed-arity match is accepted by construction (required
        // <= arity == nargs), so the common case answers with one compare;
        // only a short or long call pays the full lambda-list check. Wrong
        // arg count: defer to the strict path, which signals
        // wrong-number-of-arguments exactly as the interpreter would.
        let pure = leaf.is_pure_passthrough(nargs);
        if !pure && !leaf.accepts(nargs) {
            return None;
        }
        // BACKTRACE PARITY (cc-mode clean-build fix): the interpreter call path
        // pushes a backtrace frame for the callee (call_function_from_stack_args);
        // this native-to-native fast path must too, or `backtrace-frame` walks a
        // stack missing this activation — cc-bytecomp-compiling-or-loading then
        // fails to detect the compiling file and raises "c-lang-defconst can only
        // be used in a file". Args are read from the caller's call-args slot:
        // arity 1 and 2 are stored inline in the entry, 3+ as a pointer into
        // that slot plus a count (GNU's shape) — no copy either way.
        let bt_count = ctx.specpdl.len();
        // SAFETY: args_ptr addresses `nargs` valid tagged words (the caller's
        // call-args slot), same contract the native run below relies on. This
        // push also keeps `callee` alive for the whole native run: the frame
        // traces a called object, and a called symbol's frame pins what its
        // function cell held once that is redefined.
        // `frame_args` is a literal at each call site, so this folds to one arm
        // per instantiation (the hot `CallerSlot` one is unchanged).
        match frame_args {
            CalleeFrameArgs::CallerSlot => unsafe {
                ctx.push_backtrace_frame_from_native_args(frame_function, args_ptr, nargs);
            },
            CalleeFrameArgs::Local => {
                // SAFETY: as above; `Value` is `#[repr(transparent)]` over the
                // word. The frame copies the words (`Backtrace1`/`Backtrace2`,
                // or the owned side stack).
                let args = unsafe { core::slice::from_raw_parts(args_ptr as *const Value, nargs) };
                ctx.push_backtrace_frame(frame_function, args);
                #[cfg(test)]
                APPLY_CALLEE_FRAME_BORROWS.with(|c| {
                    c.set(Some(matches!(
                        ctx.specpdl.last(),
                        Some(crate::emacs_core::eval::SpecBinding::BacktraceNative { .. })
                    )))
                });
            }
        }
        // Inline `with_bytecode_call_depth` at the ctx level (GNU's Bcall
        // depth protocol, floor-raise included) — the Vm wrapper exists only
        // for its caches, which this path deliberately avoids constructing.
        ctx.depth += 1;
        if ctx.depth > ctx.max_depth {
            if ctx.max_depth < 100 {
                ctx.max_depth = 100;
            }
            // GNU raises a `max-lisp-eval-depth` below 100 before it
            // re-checks (`src/eval.c:2604-2608`) and writes the DEFVAR_INT
            // cell, so the raised value stays visible through the binding.
            ctx.raise_lisp_eval_depth_floor();
            if ctx.depth > ctx.max_depth {
                // GNU checks depth before recording the rejected callee's
                // frame (bytecode.c:779-795). Only the calling frame is live
                // when the signal hook runs.
                let flow = ctx
                    .pop_bytecode_backtrace_frame_with_result(
                        bt_count,
                        Err(bytecode_depth_overflow_flow(ctx)),
                    )
                    .expect_err("a rejected callee has no cleanup or result");
                let flow = ctx.finish_lisp_depth_overflow(flow);
                return Some(
                    crate::emacs_core::jit::cache::NativeCallOutcome::from_result(Err(flow)),
                );
            }
        }
        use crate::emacs_core::jit::cache::NativeCallOutcome;
        /// Normalize the caller's call-args slot into the leaf's ABI and run
        /// it — the callee has `&optional` slots to nil-pad or a `&rest` tail
        /// to cons, so it is not a pure pass-through.
        ///
        /// `#[inline(never)]`: this is a real path (org takes it 210K times
        /// per edit iteration), but the PURE path above is the one that must
        /// stay small. `run_leaf_native_to_native` is `#[inline(always)]` into
        /// both call shims, so folding this body in with it cost `flet` 2.3%
        /// and `listlen-tc` 0.3% — benchmarks that never take this branch at
        /// all.
        /// # Safety
        /// `ctx_ptr` must point to the dormant owner-thread `Context`, and
        /// `args_ptr` must address `nargs` valid tagged words for the whole call.
        #[inline(never)]
        unsafe fn marshal_and_run(
            ctx_ptr: *mut crate::emacs_core::eval::Context,
            bc: &ByteCodeFunction,
            callee: Value,
            leaf: &crate::emacs_core::jit::compile::CompiledLeaf,
            args_ptr: *const i64,
            nargs: usize,
        ) -> crate::emacs_core::jit::cache::NativeCallOutcome {
            use crate::emacs_core::jit::cache::NativeCallOutcome;
            /// Leaf ABIs up to this many slots are marshaled on the stack.
            const STACK_SLOTS: usize = 16;
            let nonrest = leaf.arity - usize::from(leaf.has_rest);
            let nil = Value::NIL.bits() as i64;
            let mut stack_buf = [nil; STACK_SLOTS];
            let mut heap_buf = Vec::new();
            let slots: &mut [i64] = if leaf.arity <= STACK_SLOTS {
                &mut stack_buf[..leaf.arity]
            } else {
                heap_buf.resize(leaf.arity, nil);
                &mut heap_buf
            };
            // The given arguments, then nil for each missing `&optional`
            // (the buffer's fill).
            let fixed = nargs.min(nonrest);
            // SAFETY: args_ptr addresses `nargs` valid words, fixed <= nargs,
            // and `slots` holds at least `nonrest` words.
            unsafe { std::ptr::copy_nonoverlapping(args_ptr, slots.as_mut_ptr(), fixed) };
            if leaf.has_rest {
                // Consed back to front straight from the caller's slot. No
                // root scope: `alloc_cons` cannot collect, and the callee's
                // backtrace frame, pushed before this runs, roots the
                // arguments (the scope and a `LispArgVec` copy of the tail
                // were most of this function's ~240 instructions).
                // SAFETY: the seam-provided dormant Context.
                // SAFETY (owner chain): (c) fails: this WorldView<TaggedHeap> field loan is last used
                // by alloc_cons in the rest-building loop. Only copied rest bits reach slots
                // afterward; neither the raw native call nor fallback below reuses this field owner.
                let heap = unsafe { &mut (*ctx_ptr).tagged_heap };
                let mut rest = Value::NIL;
                for i in (nonrest..nargs).rev() {
                    // SAFETY: args_ptr addresses `nargs` valid words.
                    let arg = unsafe {
                        /* SAFETY: bytecode word */
                        Value::from_bits({ *args_ptr.add(i) } as usize)
                    };
                    rest = heap.alloc_cons(arg, rest);
                }
                slots[nonrest] = rest.bits() as i64;
            }
            // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned for this call, and `args_ptr` addresses `nargs` rooted tagged words.
            match unsafe {
                crate::emacs_core::jit::cache::run_resolved_leaf_native(
                    ctx_ptr,
                    bc,
                    callee,
                    leaf,
                    slots.as_ptr(),
                )
            } {
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned for this call, and `args_ptr` addresses `nargs` rooted tagged words.
                NativeCallOutcome::Fallback => unsafe {
                    Vm::interp_fallback_native(ctx_ptr, bc, callee, args_ptr, nargs)
                },
                o => o,
            }
        }
        let outcome = {
            let ctx_ptr = core::ptr::from_mut(&mut *ctx);
            if pure {
                // NATIVE-TO-NATIVE: pass the caller's call-args slot straight
                // through (no LispArgVec, no rooting, no re-marshal) — and a
                // register-sized outcome back (no Result<_, Flow> sret moves;
                // a signalling Flow stays in the pending slot).
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned for this call, and `args_ptr` addresses `nargs` rooted tagged words.
                match unsafe {
                    crate::emacs_core::jit::cache::run_resolved_leaf_native(
                        ctx_ptr, bc, callee, leaf, args_ptr,
                    )
                } {
                    // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned for this call, and `args_ptr` addresses `nargs` rooted tagged words.
                    NativeCallOutcome::Fallback => unsafe {
                        Vm::interp_fallback_native(ctx_ptr, bc, callee, args_ptr, nargs)
                    },
                    o => o,
                }
            } else {
                // SAFETY: `ctx_ptr` is the live `Context`, `leaf` is pinned for this call, and `args_ptr` addresses `nargs` rooted tagged words.
                unsafe { marshal_and_run(ctx_ptr, bc, callee, leaf, args_ptr, nargs) }
            }
        };
        ctx.depth -= 1;
        // A contained panic (its marker still set, see `direct_call_cold`):
        // this frame's own entry goes if it is still on top; the rest of
        // the residue and the marker are the caller leaf's healing exit's,
        // which the general unwinder below would pre-empt by folding the
        // marker into a signal.
        if crate::emacs_core::jit::compile::shim_panic_pending() {
            // Its reads of the caller's slot go too: the slot dies when the
            // caller leaf exits, before the deferred unwind retires the frame.
            // SAFETY: `args_ptr` is still live here (this function's contract).
            unsafe { ctx.pop_or_detach_native_frame(bt_count, args_ptr) };
            return Some(outcome);
        }
        // Pop the callee's backtrace frame (balanced single-entry pop; falls back
        // to the general unwinder if a nested imbalance occurred). The fast pop
        // never touches the outcome — the general path's by-value Result
        // round-trip was a measured per-call tax on the native->native
        // transition.
        if ctx.pop_native_backtrace_frame(bt_count) {
            return Some(outcome);
        }
        // Imbalanced (rare): materialize the EvalResult the general unwinder
        // needs, then re-compact.
        let res = match outcome {
            NativeCallOutcome::Value(v) => Ok(v),
            NativeCallOutcome::FlowStashed => {
                Err(crate::emacs_core::jit::compile::take_pending_flow()
                    .expect("FlowStashed implies a pending flow"))
            }
            // Both Fallback sources were resolved through interp_fallback above.
            NativeCallOutcome::Fallback => unreachable!("Fallback resolved before the pop"),
        };
        Some(NativeCallOutcome::from_result(
            ctx.pop_bytecode_backtrace_frame_with_result(bt_count, res),
        ))
    }

    /// Defensive interpreter rerun of a native callee whose run asked for
    /// it (a rerun-from-start deopt): the caller's call-args slot becomes
    /// the interpreter frame's arguments. Cold, and a plain fn rather than a
    /// closure -- the closure's environment setup was a measured per-call
    /// cost on the hot path that never takes this branch.
    /// # Safety
    /// `ctx_ptr` must point to the dormant owner-thread `Context`, and
    /// `args_ptr` must address `nargs` valid tagged words for the whole call.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) unsafe fn interp_fallback_native(
        ctx_ptr: *mut crate::emacs_core::eval::Context,
        bc: &ByteCodeFunction,
        callee: Value,
        args_ptr: *const i64,
        nargs: usize,
    ) -> crate::emacs_core::jit::cache::NativeCallOutcome {
        let mut args = Vec::with_capacity(nargs);
        for i in 0..nargs {
            // SAFETY: args_ptr addresses `nargs` valid words.
            args.push(unsafe {
                /* SAFETY: bytecode word */
                Value::from_bits({ *args_ptr.add(i) } as usize)
            });
        }
        // SAFETY: the seam-provided dormant Context.
        // SAFETY (owner chain): (b) fails: ctx_ptr is never used again after this formation. Vm stores
        // the current typed &mut Context (not a raw pointer), and only that Vm owner is used for
        // execution; no older ctx_ptr is captured or forwarded across it.
        let mut vm = Vm::from_context(unsafe { &mut *ctx_ptr });
        crate::emacs_core::jit::cache::NativeCallOutcome::from_result(
            vm.execute_with_func_value(bc, args, callee),
        )
    }

    /// The bytecode arm of [`Self::call_function_from_stack_args`]: run the
    /// resolved bytecode object `callee` on the argument span, under a
    /// backtrace frame recording `frame_function` -- what the call named,
    /// the symbol of a named call (GNU `Bcall`'s `call_fun`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn call_bytecode_from_stack_args(
        &mut self,
        frame_function: Value,
        callee: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        let backtrace =
            self.ctx
                .push_backtrace_frame_from_bc_stack(frame_function, args_start, nargs);
        let bc_data = callee
            .get_bytecode_data()
            .expect("resolved bytecode target must remain bytecode");
        let result = self
            .ctx
            .execute_bytecode_call_from_stack(bc_data, args_start, nargs, callee);
        let result = self.ctx.dispatch_signal_result_if_needed(result);
        self.ctx
            .pop_bytecode_backtrace_token_fast_or_slow(backtrace, result)
    }

    /// [`Self::call_for_jit_stack`] of a speculated call whose callee is
    /// already resolved: the spec shim's armed site proves (the function
    /// epoch) that the symbol `called` names the bytecode object `callee`,
    /// so `callee` runs with no second resolution of the symbol, under a
    /// frame recording `called`, as GNU's `Bcall` records `call_fun`
    /// (src/bytecode.c:792-796). The rest is `call_for_jit_stack`'s
    /// protocol: the entry debugger on `called`, one depth level.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    pub fn call_resolved_bytecode_for_jit_stack(
        &mut self,
        called: Value,
        callee: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        debug_assert!(callee.is_bytecode(), "a resolved spec callee is bytecode");
        if self.ctx.debug_on_next_call_is_armed() {
            let args: LispArgVec = self.ctx.bc_buf[args_start..args_start + nargs]
                .iter()
                .copied()
                .collect();
            return self.with_bytecode_call_depth(|vm| vm.call_function_debugged(called, args));
        }
        self.with_bytecode_call_depth(|vm| {
            vm.call_bytecode_from_stack_args(called, callee, args_start, nargs)
        })
    }

    #[inline(never)]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_function_from_stack_args(
        &mut self,
        func_val: Value,
        args_start: usize,
        nargs: usize,
        allow_direct_builtin_subr: bool,
    ) -> EvalResult {
        if allow_direct_builtin_subr {
            match self.resolve_stack_call_target(func_val) {
                ResolvedStackCallTarget::Builtin { callee } => {
                    return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                        Self::call_resolved_builtin_from_stack_args(
                            self.ctx, func_val, args_start, nargs, callee,
                        )
                    };
                }
                ResolvedStackCallTarget::BuiltinLeaf { callee, leaf } => {
                    return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                        Self::call_builtin_leaf_from_stack_args(
                            self.ctx, func_val, args_start, nargs, callee, leaf,
                        )
                    };
                }
                ResolvedStackCallTarget::ByteCode { callee } => {
                    return self.call_bytecode_from_stack_args(
                        func_val,
                        callee.value(),
                        args_start,
                        nargs,
                    );
                }
                ResolvedStackCallTarget::Interpreter { .. } => {
                    unreachable!(
                        "the generic stack-call resolver cannot manufacture an iterative plan"
                    )
                }
                ResolvedStackCallTarget::Generic => {}
            }
        }
        // Zero-copy call protocol (GNU Bcall): the args stay in the caller's
        // bc_buf slots for the whole call — the backtrace entry records the
        // span (GNU record_in_backtrace stores a pointer into the same
        // slots), run_frame copies them ONCE into fresh callee slots (GNU
        // setup_frame's PUSH loop), and the caller pops them only after the
        // call returns. No LispArgVec, no per-arg rooting: bc_buf is
        // GC-traced.
        let bt_base = self.ctx.specpdl.len();
        let backtrace = self
            .ctx
            .push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
        let root = CallableRoot::Witnessed(RootedCallable::from_backtrace(
            &*self.ctx, bt_base, func_val,
        ));
        let result = self.call_function_untraced_from_stack(root, func_val, args_start, nargs);
        let result = self.ctx.dispatch_signal_result_if_needed(result);
        // GNU Bcall/Breturn exit: pop this call's own backtrace entry with a
        // single-entry pop (specpdl_ptr-- shape); imbalanced/debug-on-exit
        // cases fall back to the general unwinder inside.
        self.ctx
            .pop_bytecode_backtrace_token_with_result(backtrace, result)
    }

    /// Stack-args twin of [`Vm::call_function_untraced_owned`]: dispatch a
    /// callee whose args live on `bc_buf` at `[args_start, args_start +
    /// nargs)`. Bytecode callees run straight from the span through the
    /// tier-up seam; everything else (subrs, lambdas, aliases) materializes
    /// one `LispArgVec` and takes the generic owned path — those calls
    /// either already went through `call_resolved_builtin_from_stack_args`
    /// or are cold.
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) fn call_function_untraced_from_stack(
        &mut self,
        root: CallableRoot<'_>,
        func_val: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        match func_val.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                let bc_data = func_val.get_bytecode_data().unwrap();
                self.ctx
                    .execute_bytecode_call_from_stack(bc_data, args_start, nargs, func_val)
            }
            // Symbol-with-bytecode-cell fast path: same resolution discipline
            // as the owned twin (cell re-read live every call; compiler
            // overrides bail to generic).
            ValueKind::Symbol(sym_id) if !self.ctx.compiler_function_overrides_active() => {
                match self.ctx.obarray.symbol_function_id(sym_id) {
                    Some(cell)
                        if matches!(cell.kind(), ValueKind::Veclike(VecLikeType::ByteCode)) =>
                    {
                        let bc_data = cell.get_bytecode_data().unwrap();
                        self.ctx
                            .execute_bytecode_call_from_stack(bc_data, args_start, nargs, cell)
                    }
                    _ => {
                        let args = LispArgVec::from_slice(
                            &self.ctx.bc_buf[args_start..args_start + nargs],
                        );
                        self.ctx.funcall_general_with_root(root, func_val, args)
                    }
                }
            }
            _ => {
                let args = LispArgVec::from_slice(&self.ctx.bc_buf[args_start..args_start + nargs]);
                self.ctx.funcall_general_with_root(root, func_val, args)
            }
        }
    }

    #[doc(hidden)]
    pub fn call_function_untraced_owned(
        &mut self,
        func_val: Value,
        args: LispArgVec,
    ) -> EvalResult {
        match func_val.kind() {
            // Fast path: bytecoded calls dispatch through the shared JIT
            // tier-up seam (Context::execute_bytecode_call) — matching GNU's
            // CLOSUREP → goto setup_frame shape when the plan says interpret,
            // and running native code once the callee is hot. Routing the
            // VM's own call path through the seam is what lets functions
            // called ONLY from compiled code tier up at all.
            ValueKind::Veclike(VecLikeType::ByteCode) => {
                let bc_data = func_val.get_bytecode_data().unwrap();
                self.ctx.execute_bytecode_call(bc_data, args, func_val)
            }
            // A symbol whose live function cell is *directly* a byte-compiled
            // function: resolve the cell once and dispatch straight to the
            // bytecode entry, skipping funcall_general → apply_symbol_callable's
            // second resolution (an FxHashMap probe) and re-dispatch. The
            // byte-compiler calls its byte-compiled cconv/macroexp/bytecomp
            // helpers constantly, so this slice is hot. Only the clean
            // direct-bytecode case is taken; aliases, autoloads, advice wrappers,
            // interpreted closures, macros and special forms have non-bytecode
            // cells and fall through to the full generic dispatch unchanged. The
            // cell is re-read live every call so redefinition is honored; the
            // compiler-override guard mirrors resolve_stack_call_target. Both this
            // and funcall_general converge on execute_bytecode_call, so behavior
            // is identical minus the redundant resolution.
            ValueKind::Symbol(sym_id) if !self.ctx.compiler_function_overrides_active() => {
                match self.ctx.obarray.symbol_function_id(sym_id) {
                    Some(cell)
                        if matches!(cell.kind(), ValueKind::Veclike(VecLikeType::ByteCode)) =>
                    {
                        let bc_data = cell.get_bytecode_data().unwrap();
                        self.ctx.execute_bytecode_call(bc_data, args, cell)
                    }
                    _ => self.ctx.funcall_general_untraced(func_val, args),
                }
            }
            // Everything else: shared dispatch via funcall_general on Context.
            // Matches GNU Emacs where exec_byte_code delegates to funcall_general.
            _ => self.ctx.funcall_general_untraced(func_val, args),
        }
    }

    /// JIT generic-call fast path: a SYMBOL callee that resolves to a plain
    /// builtin dispatches at the Context level — no Vm construction (the
    /// per-shim `Vm::from_context` zero-fills the call caches, so nothing is
    /// gained by them here) and no scratch roots (an interned symbol callee
    /// is obarray-rooted; the arguments are staged on the GC-traced bc_buf).
    /// Returns `None` for anything else — non-symbol callees, bytecode/
    /// lambda/alias/advice cells and compiler overrides — the caller then
    /// takes the full Vm path.
    /// Mirrors the spec shim's stage-2 ctx-level dispatch precedent.
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_builtin_symbol_for_jit(
        ctx: &mut crate::emacs_core::eval::Context,
        func_val: Value,
        args_start: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        let sym_id = func_val.as_bare_symbol_id()?;
        if ctx.compiler_function_overrides_active() {
            return None;
        }
        let cell = ctx.obarray.symbol_function_id(sym_id);
        let callee = match cell {
            Some(value) => {
                if !matches!(
                    value.kind(),
                    ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                ) {
                    return None;
                }
                ResolvedBuiltinCallee::from_subr_value(value)?
            }
            None => ResolvedBuiltinCallee::from_static_symbol(sym_id)?,
        };
        // SAFETY: `bc_buf[args_start..args_start + nargs]` is the staged span this call passes on.
        Some(unsafe {
            Self::call_resolved_builtin_symbol_for_jit(ctx, func_val, args_start, nargs, callee)
        })
    }

    /// Run an already-resolved builtin symbol on a staged `bc_buf` argument span
    /// with GNU's `Bcall` depth guard.
    ///
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range (staged by the caller).
    pub(crate) unsafe fn call_resolved_builtin_symbol_for_jit(
        ctx: &mut crate::emacs_core::eval::Context,
        func_val: Value,
        args_start: usize,
        nargs: usize,
        callee: ResolvedBuiltinCallee,
    ) -> EvalResult {
        // Inline ctx-level bytecode-call depth protocol (GNU's Bcall depth,
        // floor-raise included) — the spec shim's stage-2 shape.
        ctx.depth += 1;
        if ctx.depth > ctx.max_depth {
            if ctx.max_depth < 100 {
                ctx.max_depth = 100;
            }
            // GNU raises a `max-lisp-eval-depth` below 100 before it
            // re-checks (`src/eval.c:2604-2608`) and writes the DEFVAR_INT
            // cell, so the raised value stays visible through the binding.
            ctx.raise_lisp_eval_depth_floor();
            if ctx.depth > ctx.max_depth {
                let flow = bytecode_depth_overflow_flow(ctx);
                return Err(ctx.finish_lisp_depth_overflow(flow));
            }
        }
        let result = /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
            Self::call_resolved_builtin_from_stack_args(ctx, func_val, args_start, nargs, callee)
        };
        ctx.depth -= 1;
        result
    }

    #[inline(never)]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub(crate) unsafe fn call_resolved_builtin_from_stack_args(
        ctx: &mut crate::emacs_core::eval::Context,
        func_val: Value,
        args_start: usize,
        nargs: usize,
        callee: ResolvedBuiltinCallee,
    ) -> EvalResult {
        let (sym_id, function, min_args, max_args) = callee.dispatch_parts();
        let backtrace = ctx.push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
        let result = if nargs < min_args as usize
            || max_args.is_some_and(|max| nargs > max as usize)
        {
            Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![callee.wrong_arity_value(), Value::fixnum(nargs as i64)],
            ))
        } else {
            // The fixnum fast paths exist only for `+`/`logand`/`logior`/`logxor`,
            // all registered as variadic slice builtins (`SubrFn::ManySlice`);
            // skip the four symbol compares for every fixed-arity call.
            if matches!(function, Some(SubrFn::ManySlice(_)))
                && let Some(value) =
                    /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                    unsafe {
                        Self::try_dispatch_builtin_subr_fast_value_from_stack_args(
                            ctx, sym_id, args_start, nargs,
                        )
                    }
            {
                return match ctx.pop_fast_bytecode_backtrace_frame(backtrace) {
                    crate::emacs_core::eval::FastBytecodePop::Popped => Ok(value),
                    // GNU's exit debugger replaces the value it is shown
                    // (`src/bytecode.c:825-828`).
                    crate::emacs_core::eval::FastBytecodePop::OwesDebugOnExit(frame) => {
                        ctx.pop_bytecode_backtrace_token_with_result(frame, Ok(value))
                    }
                };
            }
            match function {
                Some(function) =>
                /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                unsafe {
                    Self::dispatch_builtin_subr_from_stack_args_unchecked(
                        ctx, function, max_args, args_start, nargs,
                    )
                },
                None => Err(signal(
                    LispCondition::VoidFunction,
                    vec![Value::from_sym_id(sym_id)],
                )),
            }
        };
        ctx.finish_traced_builtin_call(backtrace, result)
    }

    /// GNU's arithmetic-opcode arm: `Bplus` is `TOP = Fplus (2, &TOP)` — the
    /// subr is called DIRECTLY, with no `record_in_backtrace`. Recording a
    /// frame belongs to `Bcall` alone, so in GNU `+` never appears in a
    /// backtrace raised inside an arithmetic opcode: `(+ x y)` on a symbol
    /// reports `probe-fn(sym sym)`, not `#<subr +>(sym sym)`.
    ///
    /// Routing these opcodes through `call_function_from_stack_args` gave all
    /// twenty-two of them a backtrace frame GNU does not have — checked
    /// against the pinned GNU for `+ - * / < 1+ max` — and charged every
    /// arithmetic operation a specpdl push and pop for it.
    ///
    /// Everything else matches the traced twin: the same resolved callee, the
    /// same arity signal, the same `ManySlice` fixnum fast values, the same
    /// signal dispatch on the way out.
    // The fixnum miss is the slow path. Cold so that call does not keep the
    // context pointer live across the verified dispatch header.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) fn call_arith_builtin_from_stack_args(
        &mut self,
        func: &ByteCodeFunction,
        pc: usize,
        kind: ArithGenericKind,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        debug_assert_eq!(
            nargs,
            kind.arity(),
            "{kind:?} takes {} operands",
            kind.arity()
        );
        // Every one of the arithmetic opcodes' slow arms funnels through here,
        // and they reach it only when the operands were NOT both fixnums — so
        // recording the observed types costs the fixnum fast path nothing at
        // all, and `FixnumOnly` (the zero slot) already means what the
        // lowering assumes.
        #[cfg(feature = "jit")]
        {
            // Feedback is an input to COMPILATION, so collect it only until a
            // compile has read it. That is not a micro-optimization: on a body
            // whose arithmetic is ALL non-fixnum this "slow" arm is the only
            // arm, so `pidigits` was paying the recording on every arithmetic
            // operation it performs — 1.4% of the row.
            let rt = func.jit_runtime();
            if rt.wants_numeric_feedback() {
                // The one classification the deopt reoptimizer shares
                // (`NumericFeedback::of_operands`).
                let seen = crate::emacs_core::jit::NumericFeedback::of_operands(
                    &self.ctx.bc_buf[args_start..args_start + nargs],
                );
                // `FixnumOnly` is the slot's zero state: nothing to record.
                if seen != crate::emacs_core::jit::NumericFeedback::FixnumOnly {
                    rt.record_numeric(pc, func.executable_ops().len(), seen);
                }
            }
        }
        // Value first: rebuilding `Ok(v)` from the value moves one word, where
        // passing the whole result through moved 16 bytes over the callee's
        // narrow tag and value stores.
        let itu_frame_base = if !self.ctx.itu.active_frames_is_empty() {
            let fb = self.ctx.bc_frames.last().map(|f| f.base);
            if let Some(frame_base) = fb {
                self.ctx.itu.vm_note_arith_slow_site(
                    &self.ctx.bc_buf,
                    frame_base,
                    pc,
                    args_start,
                    nargs,
                );
            }
            fb
        } else {
            None
        };
        let arith_res = match Self::call_arith_builtin_on_context(self.ctx, kind, args_start, nargs)
        {
            Some(Ok(value)) => Ok(value),
            Some(Err(flow)) => Err(flow),
            // These are static subrs, so this is unreachable in practice; take
            // the traced path rather than invent a dispatch for it.
            None =>
            /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
            unsafe {
                self.call_function_from_stack_args(
                    <Value as SubrValueExt>::subr_from_sym_id(kind.builtin_id()),
                    args_start,
                    nargs,
                    true,
                )
            },
        };
        if arith_res.is_ok()
            && let Some(frame_base) = itu_frame_base
        {
            self.ctx.itu.vm_clear_inlined_fault(frame_base);
        }
        arith_res
    }

    /// The all-integer answer of an arithmetic opcode's slow arm, if it has
    /// one: two fixnum-or-bignum operands of `+ - *` or a comparison, or one
    /// of `1+`/`1-` (GNU's `Bplus` calls `Fplus (2, &TOP)` directly, and
    /// `arith_driver` goes straight to `bignum_arith_driver`). The value
    /// comes back in a register: no `bc_buf` staging, no subr resolution, no
    /// dispatch layers, no `EvalResult` in memory. `None` for everything else
    /// (a marker, a float, a non-number, any other opcode), which takes the
    /// full builtin. Never signals, never runs Lisp, never reaches a safe
    /// point, so the operands need no rooting.
    #[inline(always)]
    #[doc(hidden)]
    pub(crate) fn arith_integer_fast(kind: ArithGenericKind, args: &[Value]) -> Option<Value> {
        let value = match (kind.integer_op()?, args) {
            (IntegerOp::Binary(op), &[a, b]) => {
                crate::emacs_core::builtins::integer_binary_fast(op, a, b)
            }
            (IntegerOp::Unary(op), &[a]) => crate::emacs_core::builtins::integer_unary_fast(op, a),
            _ => None,
        };
        #[cfg(any(test, feature = "test-support"))]
        if value.is_some() {
            ARITH_INTEGER_FAST_COUNT.with(|count| count.set(count.get() + 1));
        }
        value
    }

    /// The arithmetic opcodes' slow arm after feedback recording: the direct
    /// all-integer answer ([`Self::arith_integer_fast`]), else the static
    /// subr for `kind` ([`Self::call_arith_builtin_slow_on_context`]). Shared
    /// with the JIT's generic arithmetic fallback (`neovm_jit_arith_generic`,
    /// which tries the integer answer before staging its operands), so
    /// compiled code reaches exactly what the interpreter does. `None` only
    /// if the subr does not resolve.
    #[inline]
    #[doc(hidden)]
    pub(crate) fn call_arith_builtin_on_context(
        ctx: &mut crate::emacs_core::eval::Context,
        kind: ArithGenericKind,
        args_start: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        if let Some(value) =
            Self::arith_integer_fast(kind, &ctx.bc_buf[args_start..args_start + nargs])
        {
            return Some(Ok(value));
        }
        /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
        unsafe { Self::call_arith_builtin_slow_on_context(ctx, kind, args_start, nargs) }
    }

    /// The full builtin for `kind` on the `nargs` operands at
    /// `ctx.bc_buf[args_start..]`: the static subr, no backtrace frame, then
    /// the debugger check on a signal. `None` only if the subr does not
    /// resolve.
    #[inline(never)]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub(crate) unsafe fn call_arith_builtin_slow_on_context(
        ctx: &mut crate::emacs_core::eval::Context,
        kind: ArithGenericKind,
        args_start: usize,
        nargs: usize,
    ) -> Option<EvalResult> {
        let func_val = <Value as SubrValueExt>::subr_from_sym_id(kind.builtin_id());
        let callee = ResolvedBuiltinCallee::from_subr_value(func_val)?;
        let (sym_id, function, min_args, max_args) = callee.dispatch_parts();
        if nargs < min_args as usize || max_args.is_some_and(|max| nargs > max as usize) {
            return Some(ctx.dispatch_signal_flow_cold(signal(
                LispCondition::WrongNumberOfArguments,
                vec![callee.wrong_arity_value(), Value::fixnum(nargs as i64)],
            )));
        }
        if matches!(function, Some(SubrFn::ManySlice(_)))
            && let Some(value) =
                /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                unsafe {
                    Self::try_dispatch_builtin_subr_fast_value_from_stack_args(
                        ctx, sym_id, args_start, nargs,
                    )
                }
        {
            return Some(Ok(value));
        }
        let Some(function) = function else {
            return Some(Self::arith_void_function_cold(ctx, sym_id));
        };
        // Value first: the success result is rebuilt from the value alone
        // (a tag store and a value store, no wide copy of the builtin's
        // result); a signal goes to the cold hook dispatch.
        Some(
            match /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                Self::dispatch_builtin_subr_from_stack_args_unchecked(
                    ctx, function, max_args, args_start, nargs,
                )
            } {
                Ok(value) => Ok(value),
                Err(flow) => ctx.dispatch_signal_flow_cold(flow),
            },
        )
    }

    /// [`Self::call_arith_builtin_on_context`] on a static subr with no Rust
    /// entry: `void-function`, through the signal hook as every signal from
    /// that arm.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn arith_void_function_cold(
        ctx: &mut crate::emacs_core::eval::Context,
        sym_id: SymId,
    ) -> EvalResult {
        ctx.dispatch_signal_flow_cold(signal(
            LispCondition::VoidFunction,
            vec![Value::from_sym_id(sym_id)],
        ))
    }

    #[inline]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn try_dispatch_builtin_subr_fast_value_from_stack_args(
        ctx: &crate::emacs_core::eval::Context,
        sym_id: SymId,
        args_start: usize,
        nargs: usize,
    ) -> Option<Value> {
        if sym_id == plus_sym_id() {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                Self::try_fast_fixnum_add_value_from_stack_args(ctx, args_start, nargs)
            };
        }
        if sym_id == logand_sym_id() {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                Self::try_fast_fixnum_logand_value_from_stack_args(ctx, args_start, nargs)
            };
        }
        if sym_id == logior_sym_id() {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                Self::try_fast_fixnum_logior_value_from_stack_args(ctx, args_start, nargs)
            };
        }
        if sym_id == logxor_sym_id() {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
                Self::try_fast_fixnum_logxor_value_from_stack_args(ctx, args_start, nargs)
            };
        }
        None
    }

    #[inline]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn try_fast_fixnum_add_value_from_stack_args(
        ctx: &crate::emacs_core::eval::Context,
        args_start: usize,
        nargs: usize,
    ) -> Option<Value> {
        let args = &ctx.bc_buf;
        match nargs {
            0 => return Some(Value::fixnum(0)),
            1 => {
                let a = unsafe { args.get_unchecked(args_start) }.as_fixnum()?;
                return Some(Value::make_int(a));
            }
            2 => {
                let a = unsafe { args.get_unchecked(args_start) }.as_fixnum()?;
                let b = unsafe { args.get_unchecked(args_start + 1) }.as_fixnum()?;
                return Some(Value::make_int(a.checked_add(b)?));
            }
            3 => {
                let a = unsafe { args.get_unchecked(args_start) }.as_fixnum()?;
                let b = unsafe { args.get_unchecked(args_start + 1) }.as_fixnum()?;
                let c = unsafe { args.get_unchecked(args_start + 2) }.as_fixnum()?;
                let sum = a.checked_add(b)?;
                return Some(Value::make_int(sum.checked_add(c)?));
            }
            4 => {
                let a = unsafe { args.get_unchecked(args_start) }.as_fixnum()?;
                let b = unsafe { args.get_unchecked(args_start + 1) }.as_fixnum()?;
                let c = unsafe { args.get_unchecked(args_start + 2) }.as_fixnum()?;
                let d = unsafe { args.get_unchecked(args_start + 3) }.as_fixnum()?;
                let sum = a.checked_add(b)?;
                let sum = sum.checked_add(c)?;
                return Some(Value::make_int(sum.checked_add(d)?));
            }
            _ => {}
        }
        let mut acc = 0i64;
        for idx in 0..nargs {
            let next = unsafe { args.get_unchecked(args_start + idx) }.as_fixnum()?;
            acc = acc.checked_add(next)?;
        }
        Some(Value::make_int(acc))
    }

    #[inline]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn try_fast_fixnum_logand_value_from_stack_args(
        ctx: &crate::emacs_core::eval::Context,
        args_start: usize,
        nargs: usize,
    ) -> Option<Value> {
        let args = &ctx.bc_buf;
        let mut acc = if nargs == 0 {
            -1
        } else {
            unsafe { args.get_unchecked(args_start) }.as_fixnum()?
        };
        for idx in 1..nargs {
            let next = unsafe { args.get_unchecked(args_start + idx) }.as_fixnum()?;
            acc &= next;
        }
        Some(Value::make_int(acc))
    }

    #[inline]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn try_fast_fixnum_logior_value_from_stack_args(
        ctx: &crate::emacs_core::eval::Context,
        args_start: usize,
        nargs: usize,
    ) -> Option<Value> {
        let args = &ctx.bc_buf;
        let mut acc = if nargs == 0 {
            0
        } else {
            unsafe { args.get_unchecked(args_start) }.as_fixnum()?
        };
        for idx in 1..nargs {
            let next = unsafe { args.get_unchecked(args_start + idx) }.as_fixnum()?;
            acc |= next;
        }
        Some(Value::make_int(acc))
    }

    #[inline]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn try_fast_fixnum_logxor_value_from_stack_args(
        ctx: &crate::emacs_core::eval::Context,
        args_start: usize,
        nargs: usize,
    ) -> Option<Value> {
        let args = &ctx.bc_buf;
        let mut acc = if nargs == 0 {
            0
        } else {
            unsafe { args.get_unchecked(args_start) }.as_fixnum()?
        };
        for idx in 1..nargs {
            let next = unsafe { args.get_unchecked(args_start + idx) }.as_fixnum()?;
            acc ^= next;
        }
        Some(Value::make_int(acc))
    }

    /// Call `func` on the `nargs` operands at `ctx.bc_buf[args_start..]`,
    /// padding a fixed-arity subr's missing optionals with nil. Every arm's
    /// call is in tail position, so its `EvalResult` is written straight into
    /// this function's return slot: the vestigial `Option` this returned
    /// (every arm was `Some`) made the arms meet before the `Some` and copy
    /// the builtin's result 16 bytes wide right after its narrow tag and
    /// value stores, a store-forwarding stall per builtin call.
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    // `max_args` and `func` are read from the same resolved registration;
    // a callback must never recover the width by looking up a mutable name.
    pub(crate) unsafe fn dispatch_builtin_subr_from_stack_args_unchecked(
        ctx: &mut crate::emacs_core::eval::Context,
        func: SubrFn,
        max_args: Option<u16>,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        let args = &ctx.bc_buf;
        macro_rules! stack_arg {
            ($idx:expr) => {{
                let idx = $idx;
                if idx < nargs {
                    unsafe { *args.get_unchecked(args_start + idx) }
                } else {
                    Value::NIL
                }
            }};
        }
        match func {
            SubrFn::A0(func) => func(ctx),
            SubrFn::A1(func) => {
                let arg0 = stack_arg!(0);
                func(ctx, arg0)
            }
            SubrFn::A2(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                func(ctx, arg0, arg1)
            }
            SubrFn::A3(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                func(ctx, arg0, arg1, arg2)
            }
            SubrFn::A4(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                let arg3 = stack_arg!(3);
                func(ctx, arg0, arg1, arg2, arg3)
            }
            SubrFn::A5(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                let arg3 = stack_arg!(3);
                let arg4 = stack_arg!(4);
                func(ctx, arg0, arg1, arg2, arg3, arg4)
            }
            SubrFn::A6(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                let arg3 = stack_arg!(3);
                let arg4 = stack_arg!(4);
                let arg5 = stack_arg!(5);
                func(ctx, arg0, arg1, arg2, arg3, arg4, arg5)
            }
            SubrFn::A7(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                let arg3 = stack_arg!(3);
                let arg4 = stack_arg!(4);
                let arg5 = stack_arg!(5);
                let arg6 = stack_arg!(6);
                func(ctx, arg0, arg1, arg2, arg3, arg4, arg5, arg6)
            }
            SubrFn::A8(func) => {
                let arg0 = stack_arg!(0);
                let arg1 = stack_arg!(1);
                let arg2 = stack_arg!(2);
                let arg3 = stack_arg!(3);
                let arg4 = stack_arg!(4);
                let arg5 = stack_arg!(5);
                let arg6 = stack_arg!(6);
                let arg7 = stack_arg!(7);
                func(ctx, arg0, arg1, arg2, arg3, arg4, arg5, arg6, arg7)
            }
            SubrFn::ManySlice(func) => {
                debug_assert!(
                    max_args.is_none(),
                    "SubrFn::ManySlice is variadic-only; fixed-arity subrs must use SubrFn::A0..A8"
                );
                Self::call_many_slice_subr_from_stack_args(ctx, func, args_start, nargs)
            }
        }
    }

    #[doc(hidden)]
    pub fn call_many_slice_subr_from_stack_args(
        ctx: &mut crate::emacs_core::eval::Context,
        func: crate::emacs_core::eval::subr_abi::SubrFnManySlice,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        let args = &ctx.bc_buf;
        match nargs {
            0 => func(ctx, &[]),
            1 => {
                let arg0 = args[args_start];
                func(ctx, &[arg0])
            }
            2 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                func(ctx, &[arg0, arg1])
            }
            3 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                func(ctx, &[arg0, arg1, arg2])
            }
            4 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                let arg3 = args[args_start + 3];
                func(ctx, &[arg0, arg1, arg2, arg3])
            }
            5 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                let arg3 = args[args_start + 3];
                let arg4 = args[args_start + 4];
                func(ctx, &[arg0, arg1, arg2, arg3, arg4])
            }
            6 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                let arg3 = args[args_start + 3];
                let arg4 = args[args_start + 4];
                let arg5 = args[args_start + 5];
                func(ctx, &[arg0, arg1, arg2, arg3, arg4, arg5])
            }
            7 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                let arg3 = args[args_start + 3];
                let arg4 = args[args_start + 4];
                let arg5 = args[args_start + 5];
                let arg6 = args[args_start + 6];
                func(ctx, &[arg0, arg1, arg2, arg3, arg4, arg5, arg6])
            }
            8 => {
                let arg0 = args[args_start];
                let arg1 = args[args_start + 1];
                let arg2 = args[args_start + 2];
                let arg3 = args[args_start + 3];
                let arg4 = args[args_start + 4];
                let arg5 = args[args_start + 5];
                let arg6 = args[args_start + 6];
                let arg7 = args[args_start + 7];
                func(ctx, &[arg0, arg1, arg2, arg3, arg4, arg5, arg6, arg7])
            }
            _ => {
                let args = LispArgVec::from_slice(&args[args_start..args_start + nargs]);
                func(ctx, &args)
            }
        }
    }

    /// Resolve one ordinary bytecode `Call` and, when possible, prove that it
    /// can enter the current interpreter driver without repeating tier or
    /// `setup_frame` classification in dispatch.
    ///
    /// Uses the current owner's main access path. The receiver remains the
    /// original synchronous VM; no detached World projection is retained.
    #[inline(always)]
    #[doc(hidden)]
    fn resolve_interpreter_stack_call_target(
        &mut self,
        func_val: Value,
        nargs: usize,
    ) -> ResolvedStackCallTarget {
        let function_epoch = self.ctx.obarray.function_epoch();
        self.resolve_interpreter_stack_call_target_miss(func_val, nargs, function_epoch)
    }

    #[inline(always)]
    fn is_pre_era_adaptive_fast(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            !matches!(
                self.bytecode_tier_policy,
                BytecodeTierPolicy::InterpreterOnly | BytecodeTierPolicy::OpenEraNmjit
            ) && !self.bcall_cache_forced
                && self.ctx.cached_nmjit_era.is_none()
                && !self.ctx.legacy_jit_withdrawn()
        }
        #[cfg(not(feature = "jit"))]
        {
            false
        }
    }

    #[inline(always)]
    fn is_open_era_nmjit_fast(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            match self.bytecode_tier_policy {
                BytecodeTierPolicy::InterpreterOnly => false,
                BytecodeTierPolicy::OpenEraNmjit => true,
                BytecodeTierPolicy::Adaptive | BytecodeTierPolicy::AdaptiveRecording => {
                    !self.uses_interpreter_only_tier()
                }
            }
        }
        #[cfg(not(feature = "jit"))]
        {
            false
        }
    }

    /// Outlined miss half of [`Self::resolve_interpreter_stack_call_target`].
    ///
    /// Keeping only the 1-entry `recent_interpreter_call` hit inline keeps
    /// `Vm::run_loop` small (front-end I-cache bound; see `resolve_stack_call_target`
    /// comment) while keeping the common bare-symbol cache hits (`Builtin`,
    /// `BuiltinLeaf`, pre-era `Adaptive` `ByteCode`, and ready `PreparedByteCode`)
    /// call-free and stack-frame-free before tail-calling the cold populate /
    /// preparation slow path.
    #[inline(never)]
    fn resolve_interpreter_stack_call_target_miss(
        &mut self,
        func_val: Value,
        nargs: usize,
        function_epoch: u64,
    ) -> ResolvedStackCallTarget {
        if let Some(sym_id) = func_val.as_bare_symbol_id()
            && let Some(&entry) = self
                .ctx
                .symbol_bytecode_call_cache
                .get_slot(sym_id, function_epoch)
        {
            let callee_val = entry.callee;
            match entry.meta {
                CachedCalleeMeta::Builtin => {
                    return ResolvedStackCallTarget::Builtin {
                        callee: ResolvedBuiltinCallee(callee_val),
                    };
                }
                CachedCalleeMeta::BuiltinLeaf(leaf) => {
                    return ResolvedStackCallTarget::BuiltinLeaf {
                        callee: ResolvedBuiltinCallee(callee_val),
                        leaf,
                    };
                }
                CachedCalleeMeta::ByteCode | CachedCalleeMeta::PreparedByteCode { .. } => {
                    if self.is_pre_era_adaptive_fast() {
                        return self.resolve_interpreter_stack_call_target_bytecode_adaptive(
                            func_val,
                            sym_id,
                            entry,
                            nargs,
                            function_epoch,
                        );
                    }
                    return self.resolve_interpreter_stack_call_target_bytecode_non_adaptive(
                        func_val,
                        sym_id,
                        entry,
                        nargs,
                        function_epoch,
                    );
                }
            }
        } else if func_val.is_bytecode() && !self.ctx.compiler_function_overrides_active() {
            let callee = ResolvedByteCodeCallee(func_val);
            if let Some(code) = func_val.bytecode_data_if_materialized()
                && self.can_enter_interpreter_frame_iteratively(code, nargs)
            {
                let ops: &[Op] = if let Some(lazy) = code.lazy_gnu_code().as_deref() {
                    if let Some(decoded) = lazy.decoded_ready() {
                        decoded.ops()
                    } else {
                        code.executable_ops()
                    }
                } else {
                    code.executable_ops()
                };
                let code_view = ActiveCodeView {
                    ops: std::ptr::NonNull::from(ops),
                };
                if self.is_pre_era_adaptive_fast() {
                    let interpret_direct = {
                        #[cfg(feature = "jit")]
                        {
                            func_val.bytecode_constants_mutated()
                                || code.jit_runtime().try_consume_adaptive_interpret_call(
                                    ops.len(),
                                    crate::emacs_core::jit::cache::leaf_slot_epoch(),
                                )
                        }
                        #[cfg(not(feature = "jit"))]
                        {
                            true
                        }
                    };
                    if interpret_direct {
                        return ResolvedStackCallTarget::Interpreter {
                            call: PreparedInterpreterCall {
                                callee,
                                code: code_view,
                            },
                        };
                    }
                    return ResolvedStackCallTarget::ByteCode { callee };
                }
                if !self.is_open_era_nmjit_fast() {
                    let call = PreparedInterpreterCall {
                        callee,
                        code: code_view,
                    };
                    return ResolvedStackCallTarget::Interpreter { call };
                }
            }
        }
        self.resolve_interpreter_stack_call_target_slow(func_val, nargs, function_epoch)
    }

    /// Outlined pre-era `Adaptive` bytecode hit half of
    /// [`Self::resolve_interpreter_stack_call_target_miss`].
    ///
    /// Cold, profit-deferred, and native-rejected callees whose arity fits the
    /// prepared iterative range advance heat via
    /// [`RuntimeStateTieringExt::try_consume_adaptive_interpret_call`] and enter
    /// `ResolvedStackCallTarget::Interpreter` directly with zero `bc_buf`
    /// publish/rejoin and zero `dispatch_bytecode_call_from_stack` round-trip.
    /// Armed leaves and tier-up crossings leave heat untouched and return
    /// `ResolvedStackCallTarget::ByteCode` so `dispatch_bytecode_tier` runs as
    /// before.
    #[inline(always)]
    fn resolve_interpreter_stack_call_target_bytecode_adaptive(
        &mut self,
        func_val: Value,
        sym_id: SymId,
        entry: SymbolByteCodeCallCacheEntry,
        nargs: usize,
        function_epoch: u64,
    ) -> ResolvedStackCallTarget {
        let callee = ResolvedByteCodeCallee(entry.callee);
        match entry.meta {
            CachedCalleeMeta::PreparedByteCode {
                required, nonrest, ..
            } => {
                if usize::from(required) <= nargs && nargs <= usize::from(nonrest) {
                    let ops = entry.ops;
                    let interpret_direct = {
                        #[cfg(feature = "jit")]
                        {
                            if let Some(code) = callee.value().bytecode_data_if_materialized() {
                                callee.value().bytecode_constants_mutated()
                                    || code.jit_runtime().try_consume_adaptive_interpret_call(
                                        ops.ops().len(),
                                        crate::emacs_core::jit::cache::leaf_slot_epoch(),
                                    )
                            } else {
                                false
                            }
                        }
                        #[cfg(not(feature = "jit"))]
                        {
                            true
                        }
                    };
                    if interpret_direct {
                        return ResolvedStackCallTarget::Interpreter {
                            call: PreparedInterpreterCall { callee, code: ops },
                        };
                    }
                }
                ResolvedStackCallTarget::ByteCode { callee }
            }
            CachedCalleeMeta::ByteCode => self
                .resolve_interpreter_stack_call_target_prepare_bytecode(
                    func_val,
                    Some(sym_id),
                    callee,
                    nargs,
                    function_epoch,
                    false,
                ),
            _ => self.resolve_interpreter_stack_call_target_slow(func_val, nargs, function_epoch),
        }
    }

    /// Outlined non-adaptive (`InterpreterOnly` / `OpenEraNmjit`) bytecode
    /// hit half of [`Self::resolve_interpreter_stack_call_target_miss`].
    ///
    /// Keeping both `ByteCode` and `PreparedByteCode` non-adaptive paths behind
    /// this 5-register tail call collapses `resolve_interpreter_stack_call_target_miss`
    /// to 3 direct arms (`Builtin`, `BuiltinLeaf`, `ByteCode | PreparedByteCode`)
    /// with zero calls, zero callee-saved pushes, zero stack frame, and zero
    /// indirect jump table, while preserving every `InterpreterOnly` and
    /// `OpenEraNmjit` tier/arity invariant.
    #[inline(always)]
    fn resolve_interpreter_stack_call_target_bytecode_non_adaptive(
        &mut self,
        func_val: Value,
        sym_id: SymId,
        entry: SymbolByteCodeCallCacheEntry,
        nargs: usize,
        function_epoch: u64,
    ) -> ResolvedStackCallTarget {
        let callee = ResolvedByteCodeCallee(entry.callee);
        match entry.meta {
            CachedCalleeMeta::PreparedByteCode {
                required,
                nonrest,
                nmjit_ineligible,
            } => {
                if usize::from(required) <= nargs && nargs <= usize::from(nonrest) {
                    let call = PreparedInterpreterCall {
                        callee,
                        code: entry.ops,
                    };
                    #[cfg(feature = "jit")]
                    let nmjit_ok = !self.is_open_era_nmjit_fast()
                        || nmjit_ineligible
                        || self.ctx.cached_nmjit_era.is_none();
                    #[cfg(not(feature = "jit"))]
                    let nmjit_ok = true;
                    if nmjit_ok {
                        #[cfg(debug_assertions)]
                        self.verify_prepared_bytecode_cache_hit(
                            sym_id,
                            nargs,
                            self.is_open_era_nmjit_fast(),
                            call,
                            required,
                            nonrest,
                            nmjit_ineligible,
                        );
                        let code = callee.code();
                        self.recent_interpreter_call.replace(
                            func_val,
                            nargs,
                            function_epoch,
                            call,
                            code,
                        );
                        return ResolvedStackCallTarget::Interpreter { call };
                    }
                    // `open_era_nmjit` with `!nmjit_ineligible` and an open era:
                    // fall through so `probe_nmjit_bcall_tier` runs and either
                    // warms/dispatches `nmjit` or promotes to `NmjitIneligible`.
                    return self.resolve_interpreter_stack_call_target_prepare_bytecode(
                        func_val,
                        Some(sym_id),
                        callee,
                        nargs,
                        function_epoch,
                        false,
                    );
                }
                ResolvedStackCallTarget::ByteCode { callee }
            }
            CachedCalleeMeta::ByteCode => self
                .resolve_interpreter_stack_call_target_prepare_bytecode(
                    func_val,
                    Some(sym_id),
                    callee,
                    nargs,
                    function_epoch,
                    false,
                ),
            _ => self.resolve_interpreter_stack_call_target_slow(func_val, nargs, function_epoch),
        }
    }

    #[inline(never)]
    fn resolve_interpreter_stack_call_target_slow(
        &mut self,
        func_val: Value,
        nargs: usize,
        function_epoch: u64,
    ) -> ResolvedStackCallTarget {
        let (sym_id_opt, callee, compiler_overrides_active) =
            if let Some(sym_id) = func_val.as_bare_symbol_id() {
                let overrides = self.ctx.compiler_function_overrides_active();
                let target = if overrides {
                    ResolvedStackCallTarget::Generic
                } else {
                    Self::populate_bare_symbol_call_target(self.ctx, sym_id, function_epoch)
                };
                let ResolvedStackCallTarget::ByteCode { callee } = target else {
                    return target;
                };
                (Some(sym_id), callee, overrides)
            } else {
                let target = self.resolve_stack_call_target(func_val);
                let ResolvedStackCallTarget::ByteCode { callee } = target else {
                    return target;
                };
                (None, callee, self.ctx.compiler_function_overrides_active())
            };
        self.resolve_interpreter_stack_call_target_prepare_bytecode(
            func_val,
            sym_id_opt,
            callee,
            nargs,
            function_epoch,
            compiler_overrides_active,
        )
    }

    #[inline(never)]
    fn resolve_interpreter_stack_call_target_prepare_bytecode(
        &mut self,
        func_val: Value,
        sym_id_opt: Option<SymId>,
        callee: ResolvedByteCodeCallee,
        nargs: usize,
        function_epoch: u64,
        compiler_overrides_active: bool,
    ) -> ResolvedStackCallTarget {
        #[cfg(feature = "jit")]
        let open_era_nmjit = self.is_open_era_nmjit_fast();
        let target = ResolvedStackCallTarget::ByteCode { callee };
        // Peek without passing the observed `get_bytecode_data` chokepoint (or
        // prematurely materializing a lazy pdump stub): the caller still runs
        // `callee.code()` once when entering the frame, and an unmaterialized
        // stub falls back to `ByteCode { callee }` so `dispatch_interpreter_stack_call`
        // materializes it once on its first call.
        let Some(code) = callee.value().bytecode_data_if_materialized() else {
            return target;
        };
        if !self.can_enter_interpreter_frame_iteratively(code, nargs) {
            return target;
        }
        // Single load of `code.lazy_gnu_code` shared between the open-era
        // `nmjit_ssa_memo` byte check (`S4`) and `ActiveCodeView` construction:
        // on polymorphic non-candidate `.elc` misses, `NEOVM_NMJIT=1` pays only
        // one L1 byte compare on the already-loaded `LazyGnuCode` pointer.
        #[cfg_attr(not(feature = "jit"), allow(unused_mut))]
        let mut cacheable = true;
        let ops: &[Op] = if let Some(lazy) = code.lazy_gnu_code().as_deref() {
            #[cfg(feature = "jit")]
            if open_era_nmjit
                && lazy.nmjit_ssa_memo() != super::chunk::LazyGnuCode::NMJIT_SSA_MEMO_INELIGIBLE
            {
                use crate::emacs_core::jit::parallel::NmjitBcallProbe;
                match self.ctx.probe_nmjit_bcall_tier(code) {
                    NmjitBcallProbe::Ineligible => {}
                    NmjitBcallProbe::Warming => {
                        cacheable = false;
                    }
                    NmjitBcallProbe::DispatchNmjit => {
                        return target;
                    }
                }
            }
            if let Some(decoded) = lazy.decoded_ready() {
                decoded.ops()
            } else {
                code.executable_ops()
            }
        } else {
            #[cfg(feature = "jit")]
            if open_era_nmjit && !code.is_nmjit_ssa_ineligible_fast() {
                use crate::emacs_core::jit::parallel::NmjitBcallProbe;
                match self.ctx.probe_nmjit_bcall_tier(code) {
                    NmjitBcallProbe::Ineligible => {}
                    NmjitBcallProbe::Warming => {
                        cacheable = false;
                    }
                    NmjitBcallProbe::DispatchNmjit => {
                        return target;
                    }
                }
            }
            code.ops()
        };
        // SAFETY of storing `ops` as `ActiveCodeView` (`NonNull<[Op]>`):
        // - `function_epoch` guards the slot: while unchanged, the symbol's live
        //   function cell still roots `callee` in Neomacs's non-moving
        //   `ByteCodeFunction` / `LazyGnuCode` heap.
        // - Eager `code.ops()` is immutable after construction (`&mut`-only);
        //   lazy `code.executable_ops()` has already populated the write-once
        //   `OnceLock<DecodedGnuCode>`, so `ops` never moves or changes length.
        let call = PreparedInterpreterCall {
            callee,
            code: ActiveCodeView {
                ops: std::ptr::NonNull::from(ops),
            },
        };

        let adaptive = self.is_pre_era_adaptive_fast();
        if cacheable
            && !compiler_overrides_active
            && let Some(sym_id) = sym_id_opt
        {
            if let Some(shape) = code.params().stack_shape()
                && let (Ok(required), Ok(nonrest)) = (
                    u8::try_from(shape.required()),
                    u8::try_from(shape.nonrest()),
                )
            {
                #[cfg(feature = "jit")]
                let nmjit_ineligible = code.is_nmjit_ssa_ineligible_fast();
                #[cfg(not(feature = "jit"))]
                let nmjit_ineligible = true;
                self.ctx
                    .symbol_bytecode_call_cache
                    .insert_prepared_bytecode(
                        sym_id,
                        function_epoch,
                        call,
                        required,
                        nonrest,
                        nmjit_ineligible,
                    );
            }
            if !adaptive {
                self.recent_interpreter_call
                    .replace(func_val, nargs, function_epoch, call, code);
            }
        }
        if adaptive {
            let interpret_direct = {
                #[cfg(feature = "jit")]
                {
                    callee.value().bytecode_constants_mutated()
                        || code.jit_runtime().try_consume_adaptive_interpret_call(
                            ops.len(),
                            crate::emacs_core::jit::cache::leaf_slot_epoch(),
                        )
                }
                #[cfg(not(feature = "jit"))]
                {
                    true
                }
            };
            if !interpret_direct {
                return target;
            }
        }
        ResolvedStackCallTarget::Interpreter { call }
    }

    /// Debug-only soundness audit executed on every `PreparedByteCode*` hit in
    /// [`SymbolByteCodeCallCache`]: recomputes the slow resolution from scratch
    /// and asserts exact agreement on function cell, materialization, iterative
    /// admission, arity bounds, `ops` slice pointer/length identity, and `nmjit`
    /// classification.
    #[cfg(debug_assertions)]
    fn verify_prepared_bytecode_cache_hit(
        &self,
        sym_id: SymId,
        nargs: usize,
        open_era_nmjit: bool,
        call: PreparedInterpreterCall,
        required: u8,
        nonrest: u8,
        nmjit_ineligible: bool,
    ) {
        debug_assert!(
            !self.ctx.compiler_function_overrides_active(),
            "PreparedByteCode cache hit while compiler-function-overrides is active"
        );
        let live_cell = self.ctx.obarray.symbol_function_id(sym_id);
        debug_assert_eq!(
            live_cell.map(Value::bits),
            Some(call.callee.value().bits()),
            "PreparedByteCode cache hit disagrees with live obarray function cell"
        );
        let code = call
            .callee
            .value()
            .bytecode_data_if_materialized()
            .expect("PreparedByteCode cache hit must point to materialized ByteCodeFunction");
        // Check lazy materialization and `ops` slice identity BEFORE calling
        // `can_enter_interpreter_frame_iteratively`, which would otherwise
        // materialize `LazyGnuCode` as a side effect.
        let live_ops: &[Op] = if let Some(lazy) = code.lazy_gnu_code().as_deref() {
            lazy.decoded_ready()
                .expect("PreparedByteCode cache hit on lazy GNU code without materialized decoded_ready")
                .ops()
        } else {
            code.ops()
        };
        debug_assert_eq!(
            call.code.ops.as_ptr().cast::<Op>().cast_const(),
            live_ops.as_ptr(),
            "PreparedByteCode cached ops pointer diverged from live ByteCodeFunction ops"
        );
        debug_assert_eq!(
            call.code.ops.len(),
            live_ops.len(),
            "PreparedByteCode cached ops length diverged from live ByteCodeFunction ops"
        );
        debug_assert!(
            self.can_enter_interpreter_frame_iteratively(code, nargs),
            "PreparedByteCode cache hit failed slow can_enter_interpreter_frame_iteratively"
        );
        let shape = code
            .params()
            .stack_shape()
            .expect("PreparedByteCode cache hit must have a stack_shape");
        debug_assert_eq!(shape.required(), usize::from(required));
        debug_assert_eq!(shape.nonrest(), usize::from(nonrest));
        #[cfg(feature = "jit")]
        if nmjit_ineligible {
            debug_assert!(
                code.is_nmjit_ssa_ineligible_fast(),
                "PreparedByteCodeNmjitIneligible hit without permanent nmjit_ssa_ineligible_fast memo"
            );
            if open_era_nmjit {
                debug_assert_eq!(
                    self.ctx.probe_nmjit_bcall_tier(code),
                    crate::emacs_core::jit::parallel::NmjitBcallProbe::Ineligible,
                    "PreparedByteCodeNmjitIneligible hit disagrees with slow probe_nmjit_bcall_tier"
                );
            }
        }
        #[cfg(not(feature = "jit"))]
        let _ = (open_era_nmjit, nmjit_ineligible);
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn uses_interpreter_only_tier(&self) -> bool {
        #[cfg(feature = "jit")]
        {
            self.bytecode_tier_policy == BytecodeTierPolicy::InterpreterOnly
                || self.bcall_cache_forced
                || (self.ctx.cached_nmjit_era.is_none() && self.ctx.legacy_jit_withdrawn())
        }
        #[cfg(not(feature = "jit"))]
        {
            true
        }
    }

    /// Out-of-line bare-symbol resolution shared by `resolve_stack_call_target`
    /// and `resolve_bare_symbol_for_jit`: probes `symbol_bytecode_call_cache`
    /// keyed by `function_epoch` and populates on miss when no compiler
    /// function overrides are active.
    #[inline(never)]
    fn resolve_bare_symbol_call_target(
        ctx: &mut crate::emacs_core::eval::Context,
        sym_id: SymId,
    ) -> ResolvedStackCallTarget {
        let function_epoch = ctx.obarray.function_epoch();
        if let Some(target) = ctx.symbol_bytecode_call_cache.get(sym_id, function_epoch) {
            return target;
        }
        // A change of `compiler_function_overrides` bumps the function
        // epoch, so nothing cached under the previous state can hit
        // above; only the miss path needs the check.
        if ctx.compiler_function_overrides_active() {
            return ResolvedStackCallTarget::Generic;
        }
        Self::populate_bare_symbol_call_target(ctx, sym_id, function_epoch)
    }

    #[cold]
    #[inline(never)]
    fn populate_bare_symbol_call_target(
        ctx: &mut crate::emacs_core::eval::Context,
        sym_id: SymId,
        function_epoch: u64,
    ) -> ResolvedStackCallTarget {
        match ctx.obarray.symbol_function_id(sym_id) {
            Some(value) => {
                let Some(callee) = ResolvedByteCodeCallee::from_live_function_cell(value) else {
                    return if matches!(
                        value.kind(),
                        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                    ) {
                        match ResolvedBuiltinCallee::from_subr_value(value) {
                            Some(callee) => ctx.symbol_bytecode_call_cache.insert_builtin(
                                sym_id,
                                function_epoch,
                                callee,
                            ),
                            None => ResolvedStackCallTarget::Generic,
                        }
                    } else {
                        ResolvedStackCallTarget::Generic
                    };
                };
                ctx.symbol_bytecode_call_cache
                    .insert_bytecode(sym_id, function_epoch, callee);
                ResolvedStackCallTarget::ByteCode { callee }
            }
            // GNU bytecode.c:Bcall resolves a symbol's live function
            // cell and calls SUBRP function cells directly. Use the
            // same resolved subr object here instead of consulting the
            // static table again on the hot path.
            None => match ResolvedBuiltinCallee::from_static_symbol(sym_id) {
                Some(callee) => {
                    ctx.symbol_bytecode_call_cache
                        .insert_builtin(sym_id, function_epoch, callee)
                }
                None => ResolvedStackCallTarget::Generic,
            },
        }
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    pub(crate) fn resolve_bare_symbol_for_jit(
        ctx: &mut crate::emacs_core::eval::Context,
        sym_id: SymId,
    ) -> JitBareSymbolTarget {
        match Self::resolve_bare_symbol_call_target(ctx, sym_id) {
            ResolvedStackCallTarget::ByteCode { callee } => {
                JitBareSymbolTarget::ByteCode(callee.value())
            }
            ResolvedStackCallTarget::Builtin { callee }
            | ResolvedStackCallTarget::BuiltinLeaf { callee, .. } => {
                JitBareSymbolTarget::Builtin(callee)
            }
            ResolvedStackCallTarget::Generic | ResolvedStackCallTarget::Interpreter { .. } => {
                JitBareSymbolTarget::Generic
            }
        }
    }

    /// MEASURED DEAD END (2026-09-11): splitting this into an
    /// `#[inline(always)]` cache probe plus an out-of-line miss half does
    /// remove the frame -- the probe drops from 39 to 22 Ir over 55,851 calls
    /// per org-editing operation, worth -0.95M/op there. It is still a net
    /// loss, because `run_loop` is front-end bound: rust-lsp-typing came back
    /// at 1.0009x the INSTRUCTIONS and 1.0712x the CYCLES, and 1.0702x the
    /// per-edit CPU time. Same work, 7% slower, from one more inlined body in
    /// the dispatch loop.
    ///
    /// The corollary is the useful part: the way to close the 2.43x gap against
    /// GNU's `exec_byte_code` is not to inline more into this loop. Measure
    /// cycles, not just instructions, for anything that changes its size.
    #[inline(never)]
    #[doc(hidden)]
    fn resolve_stack_call_target(&mut self, func_val: Value) -> ResolvedStackCallTarget {
        match func_val.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => ResolvedStackCallTarget::ByteCode {
                callee: ResolvedByteCodeCallee::from_direct_value(func_val),
            },
            ValueKind::Symbol(sym_id) => Self::resolve_bare_symbol_call_target(self.ctx, sym_id),
            ValueKind::Veclike(VecLikeType::Subr) | ValueKind::Subr(_) => {
                ResolvedBuiltinCallee::from_subr_value(func_val)
                    .map_or(ResolvedStackCallTarget::Generic, |callee| {
                        ResolvedStackCallTarget::Builtin { callee }
                    })
            }
            _ => ResolvedStackCallTarget::Generic,
        }
    }

    /// vm-profile only: classify how THIS `Op::Call` callee resolves on the
    /// current dispatch path, without perturbing it — a read-only peek that
    /// mirrors `resolve_stack_call_target` + `call_function_untraced_owned`'s
    /// kind tests. Returns (per-site callee key, CK_* class). Classified
    /// BEFORE the call so the pre-call state is what is counted.
    #[cfg(feature = "vm-profile")]
    #[doc(hidden)]
    pub fn vm_profile_classify_call(&self, func_val: Value) -> (u64, u8) {
        use vm_profile::*;
        match func_val.kind() {
            ValueKind::Veclike(VecLikeType::ByteCode) => (SITE_KEY_CLOSURE_VAL, CK_CLOSURE_VAL),
            ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => {
                (SITE_KEY_SUBR_VAL, CK_SUBR_VAL)
            }
            ValueKind::Symbol(sym_id) => {
                let key = site_key_for_symbol(sym_id);
                if self.ctx.compiler_function_overrides_active() {
                    return (key, CK_OTHER_SYM);
                }
                let global_subr = || {
                    if lookup_global_subr_entry(sym_id).is_some() {
                        CK_BUILTIN_SYM
                    } else {
                        CK_OTHER_SYM
                    }
                };
                let kind = match self.ctx.obarray.symbol_function_id(sym_id) {
                    Some(cell)
                        if matches!(
                            cell.kind(),
                            ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                        ) =>
                    {
                        CK_BUILTIN_SYM
                    }
                    Some(cell)
                        if matches!(cell.kind(), ValueKind::Veclike(VecLikeType::ByteCode)) =>
                    {
                        CK_CLOSURE_SYM
                    }
                    Some(cell) if cell.is_nil() => global_subr(),
                    None => global_subr(),
                    _ => CK_OTHER_SYM,
                };
                (key, kind)
            }
            _ => (SITE_KEY_OTHER_VAL, CK_OTHER_VAL),
        }
    }

    /// vm-profile only: classify which branch of `fast_path_var_ref`/
    /// `lookup_var_id` this `Op::VarRef` read takes (read-only mirror of those
    /// branches). Returns (VR_* class, resolution-crossed-an-alias).
    #[cfg(feature = "vm-profile")]
    #[doc(hidden)]
    pub fn vm_profile_classify_varref(&self, name_id: SymId) -> (u8, bool) {
        use neovm_value::symbol::SymbolRedirect;
        use vm_profile::*;
        let ob = &self.ctx.obarray;
        let Some(sym) = ob.get_by_id(name_id) else {
            return (VR_SLOW_OTHER, false);
        };
        if let Some(val) = sym.plain_value() {
            if !val.is_unbound() {
                if !val.is_nil() {
                    return (VR_PLAIN, false);
                }
                if let Some(dedicated) =
                    neovm_edit::buffer::buffer::DedicatedBufferLocal::from_sym_id(name_id)
                    && let Some(buf) = self.ctx.edit.buffers.current_buffer()
                    && !dedicated.read(buf).is_nil()
                {
                    return (VR_PLAIN_NIL_BLV, false);
                }
                return (VR_PLAIN_NIL, false);
            }
        }
        let resolved =
            match crate::emacs_core::builtins::symbols::resolve_variable_alias_id_in_obarray(
                ob, name_id,
            ) {
                Ok(id) => id,
                Err(_) => return (VR_SLOW_OTHER, false),
            };
        let via_alias = resolved != name_id;
        let class = match ob.get_by_id(resolved).map(|s| s.redirect()) {
            Some(SymbolRedirect::Localized) => VR_LOCALIZED,
            Some(SymbolRedirect::Forwarded) => VR_FORWARDED,
            _ => VR_SLOW_OTHER,
        };
        (class, via_alias)
    }

    /// The whole body of `resume_flow!`, out of line.
    ///
    /// Every dispatch site that can signal expanded this inline. Twelve sites
    /// at ~2,900 bytes each made it 34,875 of `run_loop`'s 148,064 bytes -- for
    /// a path worth ~0.4K Ir per org-editing operation. GNU's entire
    /// `exec_byte_code` is 17,530 bytes (and GCC splits a `.cold` part out of
    /// even that), and this loop is front-end bound: one extra inlined body in
    /// it measured 7.1% more CYCLES at 1.0009x the instructions. So the bytes
    /// are the cost here, not the branch.
    ///
    /// `resume_nonlocal` ignores its `_func` argument, so the frame's code is
    /// re-derived from `callers` rather than threaded in -- passing it would
    /// hold `callers` borrowed across the `&mut` uses below.
    /// Cold outlined 1-in-256 backward-branch safepoint + OSR transfer shared by
    /// all six branching opcodes (`Goto`, `GotoIfNil`, `GotoIfNotNil`,
    /// `GotoIfNilElsePop`, `GotoIfNotNilElsePop`, `Switch`). Keeping this out of
    /// `branch_to!` removes 6× duplicated `osr_transfer`/`nmjit_osr_transfer`/
    /// `OnceLock` code from `run_loop_tracked`.
    #[cfg(feature = "jit")]
    #[cold]
    #[inline(never)]
    fn record_call_feedback_cold(
        function: InterpreterFunction,
        pc: usize,
        func_val: Value,
        arg0: Value,
    ) {
        let func = function.code();
        func.jit_runtime()
            .record_call_target(pc, func, func_val, arg0);
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn handle_backward_branch_wrap<const VERIFIED: bool, const ITU_ACTIVE: bool>(
        &mut self,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))] function: InterpreterFunction,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))] frame_base: usize,
        target: usize,
        bc_position: usize,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))] itu_has_source_depth: bool,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))]
        callers: &mut InterpreterCallerStack,
        #[cfg_attr(not(feature = "jit"), allow(unused_variables))]
        aux_stack: &mut InterpreterFrameAuxStack,
    ) -> BackwardBranchWrapOutcome {
        #[cfg(feature = "jit")]
        let func = function.code();
        // Loop-work heat (jit): 256 backward branches ≈ one call toward tier-up,
        // so a hot INNER LOOP in a rarely-called body still goes native on its
        // next entry. Piggybacks on the existing per-wrap cold path.
        #[cfg(feature = "jit")]
        func.jit_runtime().note_loop_work();
        // A GC/quit safepoint can run Lisp (and thus re-enter bytecode through
        // the mirror): publish the active frame's position first.
        release_bytecode_frame(self.ctx, bc_position);
        if let Err(flow) = self.ctx.bytecode_branch_maybe_gc_and_quit() {
            return BackwardBranchWrapOutcome::Flow(flow);
        }
        // Unverified body whose safepoint truncated `bc_buf` below `frame_base`:
        // let `rejoin_phase_checked!` run its frame-base-rejoin path.
        if !VERIFIED && self.ctx.bc_buf.len() < frame_base {
            return BackwardBranchWrapOutcome::Continue(target);
        }
        #[cfg(feature = "jit")]
        if !callers.active().osr_tried()
            && !function.has_mutated_constants()
            && (!ITU_ACTIVE || !itu_has_source_depth)
            && crate::emacs_core::jit::jit_osr_on()
            && func.jit_runtime().is_hot()
        {
            let legacy_ok =
                !self.ctx.legacy_jit_withdrawn() && crate::emacs_core::jit::jit_runtime_enabled();
            let nmjit_ok = !legacy_ok
                && self.ctx.legacy_jit_withdrawn()
                && self.ctx.cached_nmjit_era.is_some()
                && self.bytecode_tier_policy != BytecodeTierPolicy::InterpreterOnly
                && super::super::eval::parallel_entry::owner_local::nmjit_enabled();
            if legacy_ok || nmjit_ok {
                let outcome = if legacy_ok {
                    self.osr_transfer::<VERIFIED>(func, frame_base, target, aux_stack)
                } else {
                    self.nmjit_osr_transfer::<VERIFIED>(
                        func, frame_base, target, aux_stack, callers,
                    )
                };
                return match outcome {
                    OsrOutcome::Interpret { pc, retry } => {
                        callers.active_mut().set_osr_tried(retry == OsrRetry::Latch);
                        BackwardBranchWrapOutcome::Continue(pc)
                    }
                    OsrOutcome::Returned(value) => BackwardBranchWrapOutcome::Returned(value),
                    OsrOutcome::Flow(flow) => BackwardBranchWrapOutcome::Flow(flow),
                };
            }
        }
        BackwardBranchWrapOutcome::Continue(target)
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    fn resume_flow_out_of_line(
        &mut self,
        mut pc_local: usize,
        aux_stack: &mut InterpreterFrameAuxStack,
        callers: &mut InterpreterCallerStack,
        flow: Flow,
    ) -> ResumeFlowOutcome {
        // All successful dispatch stays in run_loop unchanged. The operands of
        // failed pure/builtin opcodes remain on bc_buf; car/cdr popped their
        // operand, whose identity is retained by the wrong-type signal itself.
        //
        // Nonlocal flow can run Lisp (`unwind-protect` cleanups, condition
        // handlers): publish the active frame's position first. Between
        // boundaries the frame field is authoritative and the mirror may be
        // a few returns behind, which is GNU's `bc->fp` discipline.
        release_bytecode_frame(self.ctx, callers.active().bytecode_position);
        let func = callers.active().function.code();
        let flow = match func.executable_ops().get(pc_local.saturating_sub(1)) {
            Some(op @ (Op::Car | Op::Cdr)) => {
                if let FlowRef::Signal(sig) = flow.kind()
                    && let Some(value) = sig.data.get(1).copied()
                {
                    let inline = match op {
                        Op::Car => InlineErrorOp::Car,
                        _ => InlineErrorOp::Cdr,
                    };
                    flow.with_bytecode_error_backtrace(inline, &[value])
                } else {
                    flow
                }
            }
            Some(op @ (Op::Nth | Op::Elt | Op::Setcar | Op::Setcdr | Op::Aref)) => {
                let inline = match op {
                    Op::Nth => InlineErrorOp::Nth,
                    Op::Elt => InlineErrorOp::Elt,
                    Op::Setcar => InlineErrorOp::Setcar,
                    Op::Setcdr => InlineErrorOp::Setcdr,
                    _ => InlineErrorOp::Aref,
                };
                let len = self.ctx.bc_buf.len();
                flow.with_bytecode_error_backtrace(
                    inline,
                    &self.ctx.bc_buf[len.saturating_sub(2)..],
                )
            }
            Some(Op::Aset) => {
                let len = self.ctx.bc_buf.len();
                flow.with_bytecode_error_backtrace(
                    InlineErrorOp::Aset,
                    &self.ctx.bc_buf[len.saturating_sub(3)..],
                )
            }
            _ => flow,
        };
        let itu_frame_base = callers.active().frame_base();
        if !self.ctx.itu.active_frames_is_empty() {
            self.ctx.itu.vm_note_cold_fault(
                &self.ctx.bc_buf,
                itu_frame_base,
                pc_local.saturating_sub(1),
            );
        }
        let resume = {
            let func = callers.active().function.code();
            let aux = aux_stack.current_mut();
            self.resume_nonlocal(
                func,
                &mut pc_local,
                &mut aux.handlers,
                &mut aux.bind_stack,
                flow,
            )
        };
        match resume {
            Ok(()) => {
                if !self.ctx.itu.active_frames_is_empty() {
                    self.ctx.itu.vm_clear_inlined_fault(itu_frame_base);
                }
                ResumeFlowOutcome::ResumeOp(pc_local)
            }
            Err(flow) => {
                callers.active_mut().set_pc(pc_local);
                match self.complete_interpreter_frame_chain(callers, aux_stack, Err(flow)) {
                    InterpreterFrameCompletion::Resume => ResumeFlowOutcome::ResumeFrame,
                    InterpreterFrameCompletion::Exit(result) => ResumeFlowOutcome::Exit(result),
                }
            }
        }
    }

    #[doc(hidden)]
    fn resume_nonlocal(
        &mut self,
        func: &ByteCodeFunction,
        pc: &mut usize,
        handlers: &mut HandlerStack,
        bind_stack: &mut BindStack,
        flow: Flow,
    ) -> Result<(), Flow> {
        let flow = flow.into_kind();
        match flow {
            // Neither is resumable inside the VM: a blocked thread and a
            // shutdown both unwind past every handler this frame owns.
            FlowKind::ThreadBlocked(_) | FlowKind::Shutdown(_) => Err(Flow::from_kind(flow)),
            FlowKind::Throw(thrown) => {
                let (tag, value) = (thrown.tag, thrown.value);
                let selected_resume = self
                    .ctx
                    .matching_catch_resume_with_symbols(&tag, thrown.symbol_mode());
                let Some(selected_resume) = selected_resume else {
                    // GNU `Fthrow` signals `no-catch` at the throw site when no
                    // matching catch exists anywhere (`eval.c:1472-1480`): no
                    // handler is popped first, so an enclosing same-frame
                    // `condition-case` can handle it and `unwind-protect`
                    // cleanups still see the live handler stack.
                    let no_catch = signal(LispCondition::NoCatch, vec![tag, value]);
                    return self.resume_nonlocal(func, pc, handlers, bind_stack, no_catch);
                };
                self.unwind_current_frame_to_resume(
                    func,
                    pc,
                    handlers,
                    bind_stack,
                    Some(selected_resume),
                    FlowKind::Throw(thrown),
                )
            }
            FlowKind::Signal(sig) => {
                // dispatch_signal_if_needed may call signal hooks and
                // handler-bind handlers via eval.apply(), which can trigger
                // GC.  We must root the current frame so values survive
                // collection.
                let mut sig_extra = Vec::new();
                Self::collect_signal_roots(&sig, &mut sig_extra);
                let sig = match self
                    .with_frame_roots(func, &sig_extra, |vm| vm.ctx.dispatch_signal_if_needed(sig))
                {
                    Ok(sig) => sig,
                    Err(flow) => {
                        return self.resume_nonlocal(func, pc, handlers, bind_stack, flow);
                    }
                };
                let selected_resume = sig.selected_resume().clone();
                self.unwind_current_frame_to_resume(
                    func,
                    pc,
                    handlers,
                    bind_stack,
                    selected_resume,
                    FlowKind::Signal(sig),
                )
            }
        }
    }

    /// Unwind this bytecode frame's handlers in GNU `unwind_to_catch` order
    /// (`eval.c:1423-1462`): for each handler from innermost outward, run
    /// `unbind_to (handler.pdlcount, Qnil)` while that handler and every
    /// enclosing handler are still active, and only then pop it. A cleanup
    /// that exits nonlocally supersedes `flow` and re-enters
    /// [`Self::resume_nonlocal`] with the handler stack intact at that point.
    ///
    /// Returns `Ok(())` after resuming `selected_resume` inside this frame;
    /// otherwise carries `flow` out to the caller frame.
    fn unwind_current_frame_to_resume(
        &mut self,
        func: &ByteCodeFunction,
        pc: &mut usize,
        handlers: &mut HandlerStack,
        bind_stack: &mut BindStack,
        selected_resume: Option<ResumeTarget>,
        flow: FlowKind,
    ) -> Result<(), Flow> {
        while matches!(handlers.last(), Some(Handler::Condition)) {
            let (resume, spec_depth, bind_stack_len) = {
                let top = self
                    .ctx
                    .condition_stack
                    .last()
                    .expect("handler stack and condition stack diverged");
                match top {
                    ConditionFrame::Catch { resume, .. }
                    | ConditionFrame::ConditionCase { resume, .. } => match resume {
                        ResumeTarget::VmCatch {
                            spec_depth,
                            bind_stack_len,
                            ..
                        }
                        | ResumeTarget::VmConditionCase {
                            spec_depth,
                            bind_stack_len,
                            ..
                        } => (resume.clone(), *spec_depth, *bind_stack_len),
                        _ => unreachable!("VM handler frame must carry a VM resume target"),
                    },
                    _ => unreachable!("VM handler must correspond to a catch/condition-case frame"),
                }
            };
            let is_target = selected_resume
                .as_ref()
                .is_some_and(|selected| selected == &resume);

            let root_scope = self.ctx.save_vm_roots();
            match &flow {
                FlowKind::Throw(thrown) => {
                    self.ctx.push_vm_frame_root(thrown.tag);
                    self.ctx.push_vm_frame_root(thrown.value);
                }
                FlowKind::Signal(sig) => {
                    self.ctx.push_vm_frame_root(Value::from_sym_id(sig.symbol));
                    for value in sig.data.iter().copied() {
                        self.ctx.push_vm_frame_root(value);
                    }
                    if let Some(raw) = sig.raw_data {
                        self.ctx.push_vm_frame_root(raw);
                    }
                }
                _ => {}
            }
            let unwind = self.ctx.unbind_to_with_result(spec_depth, Ok(Value::NIL));
            self.ctx.restore_vm_roots(root_scope);
            if let Err(next_flow) = unwind {
                // The handler stayed on both stacks, so the cleanup's throw or
                // signal may select it (or an enclosing handler) again.
                return self.resume_nonlocal(func, pc, handlers, bind_stack, next_flow);
            }

            handlers.pop();
            let frame = self.ctx.pop_condition_frame();
            debug_assert!(matches!(
                frame,
                Some(ConditionFrame::Catch { .. } | ConditionFrame::ConditionCase { .. })
            ));
            bind_stack.truncate(bind_stack_len);

            if is_target {
                match (resume, &flow) {
                    (
                        ResumeTarget::VmCatch {
                            target, stack_len, ..
                        },
                        FlowKind::Throw(thrown),
                    ) => {
                        self.ctx.bc_buf.truncate(stack_len);
                        self.ctx.bc_buf.push(thrown.value);
                        *pc = target as usize;
                        return Ok(());
                    }
                    (
                        ResumeTarget::VmConditionCase {
                            target, stack_len, ..
                        },
                        FlowKind::Signal(sig),
                    ) => {
                        let root_scope = self.ctx.save_vm_roots();
                        self.ctx.push_vm_frame_root(Value::from_sym_id(sig.symbol));
                        for value in sig.data.iter().copied() {
                            self.ctx.push_vm_frame_root(value);
                        }
                        if let Some(raw) = sig.raw_data {
                            self.ctx.push_vm_frame_root(raw);
                        }
                        self.ctx.bc_buf.truncate(stack_len);
                        self.ctx.bc_buf.push(make_signal_binding_value(&sig));
                        self.ctx.restore_vm_roots(root_scope);
                        *pc = target as usize;
                        return Ok(());
                    }
                    _ => unreachable!("flow kind must match selected resume target"),
                }
            }
        }
        Err(Flow::from_kind(flow))
    }

    /// `dispatch_vm_builtin` keyed by SYMBOL ID.
    ///
    /// The by-name sibling ends in `builtin_name_id(name)`, which is
    /// `lookup_interned(name).unwrap_or_else(|| intern(name))` -- so calling it
    /// with `resolve_sym(id)` is a complete `SymId -> &str -> SymId` round trip
    /// through the global interner, per call, for an id the caller already
    /// holds. `neovm_jit_named_builtin` did exactly that: 241,116 of
    /// `dhrystone`'s `lookup_interned` calls came through here.
    ///
    /// Only three internal operations need the name. Registered native
    /// primitives use one copied entry, retaining its function and arity
    /// together through callbacks without adding a funcall frame. As in GNU
    /// `funcall_subr`, check supplied arity before padding physical slots.
    #[doc(hidden)]
    pub fn dispatch_vm_builtin_id(&mut self, id: SymId, args: impl Into<LispArgVec>) -> EvalResult {
        if Self::vm_special_builtin_ids().contains(&id) {
            return self.dispatch_vm_builtin(resolve_sym(id), args);
        }
        let args = args.into();
        let Some(entry) = lookup_global_subr_entry(id) else {
            // No primitive has this name: it is a Lisp function an opcode
            // calls by name, as GNU's `Binteractive_p` does with
            // `call0 (Qinteractive_p)` (src/bytecode.c:1485).  Call the
            // symbol, so its current function cell (and any advice) runs.
            return self.ctx.funcall_general(Value::from_sym_id(id), args);
        };
        if entry.dispatch_kind == SubrDispatchKind::Builtin
            && let Some(function) = entry.function
        {
            let nargs = args.len();
            let start = self.ctx.bc_buf.len();
            self.ctx.bc_buf.extend_from_slice(&args);
            // These Rust/JIT facades validate supplied arity before padding.
            // Compiler primitive opcodes keep their separate unchecked path.
            let result = if nargs < usize::from(entry.min_args)
                || entry.max_args.is_some_and(|max| nargs > usize::from(max))
            {
                Err(signal(
                    LispCondition::WrongNumberOfArguments,
                    vec![
                        <Value as SubrValueExt>::subr_from_sym_id(id),
                        Value::fixnum(nargs as i64),
                    ],
                ))
            } else {
                // SAFETY: the supplied prefix is staged above and remains
                // rooted until all native return and signal hooks finish.
                unsafe {
                    Self::dispatch_builtin_subr_from_stack_args_unchecked(
                        self.ctx,
                        function,
                        entry.max_args,
                        start,
                        nargs,
                    )
                }
            };
            let result = match result {
                Ok(value) => Ok(value),
                Err(flow) => {
                    let flow = self.ctx.validate_throw(flow);
                    self.ctx.dispatch_signal_flow_cold(flow)
                }
            };
            self.ctx.bc_buf.truncate(start);
            return result;
        }
        self.ctx
            .funcall_general(<Value as SubrValueExt>::subr_from_sym_id(id), args)
    }

    #[doc(hidden)]
    pub fn dispatch_vm_builtin(&mut self, name: &str, args: impl Into<LispArgVec>) -> EvalResult {
        self.dispatch_vm_builtin_unrooted(name, args.into())
    }

    /// Cache a fixed primitive's name as an ID. The internal-operation table
    /// uses the same rule, so ordinary by-id dispatch never resolves a symbol
    /// to a string.
    /// One `OnceLock` per FIXED builtin name, so a hot path never re-resolves
    /// a name known at compile time. Mirrors `cached_symbol_id!` in
    /// `runtime/eval`, which is not in scope here.
    #[doc(hidden)]
    pub fn cached_builtin_id(
        name: &'static str,
        cell: &'static std::sync::OnceLock<SymId>,
    ) -> SymId {
        *cell.get_or_init(|| intern(name))
    }

    #[doc(hidden)]
    pub fn vm_special_builtin_ids() -> &'static [SymId; 3] {
        static IDS: std::sync::OnceLock<[SymId; 3]> = std::sync::OnceLock::new();
        IDS.get_or_init(|| crate::emacs_core::eval::VM_SPECIAL_BUILTIN_NAMES.map(intern))
    }

    /// Primitive opcode dispatch with operands still on the bytecode stack.
    /// Unlike the Bcall specialization helper, this never arms a debugger call
    /// or resolves the primitive's symbol through its function cell. GNU's
    /// dedicated cases call C primitives directly even after advice or fset.
    /// Keep its registry and rooted fallback outside the opcode dispatcher:
    /// inlining them spills the unrelated hot Bcall frame-transition locals.
    /// Primitive opcodes can be frequent, so this boundary is not cold.
    #[inline(never)]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn dispatch_vm_builtin_by_id_from_stack(
        &mut self,
        func: &ByteCodeFunction,
        sym: SymId,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        if let Some((function, max_args)) = Self::inline_builtin_function(sym) {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe { self.call_inline_builtin(function, max_args, args_start, nargs) };
        }
        let args: LispArgVec = self.ctx.bc_buf[args_start..args_start + nargs]
            .iter()
            .copied()
            .collect();
        self.with_frame_arg_roots(func, args, |vm, args| vm.dispatch_vm_builtin_id(sym, args))
    }

    /// Dispatch to builtin functions from the VM.
    /// Dispatch an `Op::CallBuiltinSym` from the operand stack. Kept out of
    /// `run_loop`'s body so the giant dispatch match stays small: a registered
    /// builtin takes GNU's inline-opcode path (direct primitive call, no
    /// backtrace frame, no arity check); everything else keeps the rooted
    /// [`Self::dispatch_vm_builtin_by_id_from_stack`] path.
    /// Arguments live in `ctx.bc_buf[args_start..]`;
    /// the caller truncates and pushes the result.
    #[inline(never)]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn dispatch_call_builtin_sym(
        &mut self,
        func: &ByteCodeFunction,
        sym: SymId,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        // GNU-parity: opcodes 0140-0177 (decode.rs) dispatch *directly* to
        // their C implementations (bytecode.c:1412-1545), bypassing the
        // symbol's function cell and advice table. `(advice-add 'point ...)`
        // deliberately does not fire when bytecode calls `(point)` via Bpoint;
        // routing these through the function cell would make neomacs MORE
        // advisable than GNU, breaking parity.
        if let Some((function, max_args)) = Self::inline_builtin_function(sym) {
            return /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe { self.call_inline_builtin(function, max_args, args_start, nargs) };
        }
        /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
        unsafe { self.dispatch_vm_builtin_by_id_from_stack(func, sym, args_start, nargs) }
    }

    /// The Rust primitive a GNU inline opcode calls directly (bytecode.c
    /// `Bpoint`..`Bwiden`, `Bset_marker`..`Bdowncase`): the symbol's registered
    /// builtin entry. `None` for internal operations and anything not
    /// registered as a plain builtin; those keep the rooted
    /// path of [`Self::dispatch_vm_builtin_by_id_from_stack`].
    #[inline]
    #[doc(hidden)]
    pub(crate) fn inline_builtin_function(sym: SymId) -> Option<(SubrFn, Option<u16>)> {
        let inline = crate::emacs_core::eval::inline_subr(sym);
        inline.function.map(|function| (function, inline.max_args))
    }

    /// Called only for an admitted cons when this driver's mutator observes
    /// collection reads. Capture guards finish before a synchronous callback
    /// returns; another mutator owns its own capture scopes.
    /// Keep observation work outside the unobserved opcode's direct tail.
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn cons_car_observed<const OWNER: bool>(value: Value) -> Value {
        if OWNER {
            value.cons_car_atomic()
        } else {
            value.cons_car()
        }
    }

    /// Same capture and cons-admission contract as [`Self::cons_car_observed`].
    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    pub fn cons_cdr_observed<const OWNER: bool>(value: Value) -> Value {
        if OWNER {
            value.cons_cdr_atomic()
        } else {
            value.cons_cdr()
        }
    }

    /// GNU inline-opcode semantics: call the primitive on the operand-stack
    /// arguments with no backtrace frame, no arity check and no eval-depth
    /// accounting, then route a signal through the condition handlers exactly
    /// as the framed path does.
    /// GNU `Bpoint`: `make_fixnum (PT)` with no call at all.
    #[inline(never)]
    #[doc(hidden)]
    pub fn op_point(&mut self) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        match self.ctx.edit.buffers.current_buffer() {
            Some(buf) => Ok(Value::from_fixnum(buf.point_position().into())),
            None => Err(signal("error", vec![Value::string("No current buffer")])),
        }
    }
    /// GNU `Bpoint_min`.
    #[inline(never)]
    #[doc(hidden)]
    pub fn op_point_min(&mut self) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        match self.ctx.edit.buffers.current_buffer() {
            Some(buf) => Ok(Value::from_fixnum(buf.point_min_position().into())),
            None => Err(signal("error", vec![Value::string("No current buffer")])),
        }
    }
    /// GNU `Bpoint_max`.
    #[inline(never)]
    #[doc(hidden)]
    pub fn op_point_max(&mut self) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        match self.ctx.edit.buffers.current_buffer() {
            Some(buf) => Ok(Value::from_fixnum(buf.point_max_position().into())),
            None => Err(signal("error", vec![Value::string("No current buffer")])),
        }
    }
    /// GNU `Bcurrent_buffer`.
    #[inline(never)]
    #[doc(hidden)]
    pub fn op_current_buffer(&mut self) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        Ok(match self.ctx.edit.buffers.current_buffer() {
            Some(buf) => Value::make_buffer(buf.id()),
            None => Value::NIL,
        })
    }
    /// A fixed-arity subr of at most three arguments, called with its
    /// operands read straight off the stack (absent optionals are nil, as
    /// GNU `funcall_subr` fills them) — no by-symbol dispatch layers.
    #[inline(never)]
    #[doc(hidden)]
    pub(crate) fn call_fixed_builtin_direct(
        ctx: &mut crate::emacs_core::eval::Context,
        function: Option<SubrFn>,
        sym: SymId,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        let arg = |i: usize| {
            if i < nargs {
                ctx.bc_buf[args_start + i]
            } else {
                Value::NIL
            }
        };
        let (a0, a1, a2) = (arg(0), arg(1), arg(2));
        let result = match function {
            Some(SubrFn::A0(f)) => f(ctx),
            Some(SubrFn::A1(f)) => f(ctx, a0),
            Some(SubrFn::A2(f)) => f(ctx, a0, a1),
            Some(SubrFn::A3(f)) => f(ctx, a0, a1, a2),
            _ => Err(signal(
                LispCondition::VoidFunction,
                vec![Value::from_sym_id(sym)],
            )),
        };
        match result {
            Ok(value) => Ok(value),
            Err(flow) => ctx.dispatch_signal_result_if_needed(Err(flow)),
        }
    }
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub(crate) unsafe fn call_inline_builtin_from_stack(
        ctx: &mut crate::emacs_core::eval::Context,
        function: SubrFn,
        max_args: Option<u16>,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        #[cfg(test)]
        INLINE_BUILTIN_DIRECT_COUNT.with(|count| count.set(count.get() + 1));
        // Value first (see `dispatch_builtin_subr_from_stack_args_unchecked`).
        match /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */ unsafe {
            Self::dispatch_builtin_subr_from_stack_args_unchecked(ctx, function, max_args, args_start, nargs)
        } {
            Ok(value) => Ok(value),
            Err(flow) => ctx.dispatch_signal_flow_cold(flow),
        }
    }

    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub(crate) unsafe fn call_inline_builtin(
        &mut self,
        function: SubrFn,
        max_args: Option<u16>,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
        unsafe {
            Self::call_inline_builtin_from_stack(self.ctx, function, max_args, args_start, nargs)
        }
    }

    #[doc(hidden)]
    pub fn dispatch_vm_builtin_unrooted(&mut self, name: &str, args: LispArgVec) -> EvalResult {
        // These operations have exact VM operands and no native declaration.
        // Real Lisp primitives always use their registered native descriptor.
        match name {
            "%%defvar" => {
                if args.len() >= 2 {
                    let sym_name = args[1].as_bare_symbol_name().unwrap_or("nil").to_string();
                    if !self.ctx.variables().boundp_by_name(&sym_name) {
                        self.ctx.store_variable_by_name(&sym_name, args[0]);
                    }
                    self.ctx.obarray.make_special(&sym_name);
                    return Ok(Value::from_sym_id(intern((sym_name).as_ref())));
                }
                return Ok(Value::NIL);
            }
            "%%defconst" => {
                if args.len() >= 2 {
                    let sym = args[1];
                    let sym_id = sym.as_bare_symbol_id().unwrap_or_else(|| intern("nil"));
                    crate::emacs_core::data::set_default_internal(
                        &mut *self.ctx,
                        Value::from_sym_id(sym_id),
                        args[0],
                        neovm_value::symbol::SetInternalBind::Set,
                    )?;
                    self.ctx.obarray.make_special_id(sym_id);
                    self.ctx.obarray.put_property_id(
                        sym_id,
                        intern("risky-local-variable"),
                        Value::T,
                    )?;
                    return Ok(Value::from_sym_id(sym_id));
                }
                return Ok(Value::NIL);
            }
            "%%unimplemented-elc-bytecode" => {
                return Err(signal(
                    "error",
                    vec![Value::string(
                        "Compiled .elc bytecode execution is not implemented yet",
                    )],
                ));
            }
            _ => {}
        }

        // This is the cold by-name facade. By-id callers retain their ID and
        // ordinary natives use the same frozen descriptor and physical slots.
        self.dispatch_vm_builtin_id(Self::builtin_name_id(name), args)
    }
}

impl<'a> crate::emacs_core::builtins::symbols::MacroexpandRuntime for Vm<'a> {
    fn symbol_mode(&self) -> neovm_value::tagged::SymbolMode {
        self.ctx.symbol_mode()
    }
    fn symbol_function_by_id(&self, symbol: SymId) -> Option<Value> {
        crate::emacs_core::builtins::symbols::symbol_function_cell_in_obarray(
            &self.ctx.obarray,
            symbol,
        )
    }

    fn autoload_do_load_macro(&mut self, autoload: Value, head: Value) -> Result<(), Flow> {
        let args = vec![autoload, head, Value::symbol("macro")];
        let _ = self.with_vm_root_scope(|vm| {
            for value in args.iter().copied() {
                vm.push_dynamic_vm_root(value);
            }
            crate::emacs_core::autoload::builtin_autoload_do_load_in_vm_runtime(vm.ctx, &args)
        })?;
        Ok(())
    }

    fn apply_macro_function(
        &mut self,
        form: Value,
        function: Value,
        args: Vec<Value>,
        environment: Option<Value>,
    ) -> Result<Value, Flow> {
        let expand_start = std::time::Instant::now();
        self.with_dynamic_vm_roots(move |vm| {
            vm.push_dynamic_vm_root(form);
            vm.push_dynamic_vm_root(function);
            if let Some(environment) = environment {
                vm.push_dynamic_vm_root(environment);
            }
            for value in args.iter().copied() {
                vm.push_dynamic_vm_root(value);
            }
            // GNU `Fmacroexpand` applies macro expanders directly.  Only the
            // ordinary `eval_sub` macro-call path specbinds
            // `lexical-binding`; byte-compiled bytecomp/macroexp code depends
            // on the caller's visible dynamic value while compiling source.
            let expanded = vm.call_function(function, args)?;
            vm.ctx
                .note_runtime_macro_expansion(form, expand_start.elapsed());
            Ok(expanded)
        })
    }
}

impl crate::emacs_core::builtins::higher_order::SortRoots for Vm<'_> {
    type RootScope = crate::emacs_core::builtins::higher_order::SortRootScope;
    type RootSlot = crate::emacs_core::builtins::higher_order::SortRootSlot;
    type RootBatch = Vec<Self::RootSlot>;

    fn set_sort_slot(&mut self, slot: &Self::RootSlot, value: Value) {
        crate::emacs_core::builtins::higher_order::SortRoots::set_sort_slot(self.ctx, slot, value);
    }

    fn save_sort_roots(&self) -> Self::RootScope {
        crate::emacs_core::builtins::higher_order::SortRoots::save_sort_roots(self.ctx)
    }

    fn restore_sort_roots(&mut self, scope: Self::RootScope) {
        crate::emacs_core::builtins::higher_order::SortRoots::restore_sort_roots(self.ctx, scope);
    }

    fn root_sort_slot(&mut self, value: Value) -> Self::RootSlot {
        crate::emacs_core::builtins::higher_order::SortRoots::root_sort_slot(self.ctx, value)
    }

    fn clear_sort_slot(&mut self, slot: &Self::RootSlot) {
        crate::emacs_core::builtins::higher_order::SortRoots::clear_sort_slot(self.ctx, slot);
    }

    #[inline]
    fn root_sort_batch(&mut self, values: impl Iterator<Item = Value>) -> Self::RootBatch {
        crate::emacs_core::builtins::higher_order::SortRoots::root_sort_batch(self.ctx, values)
    }

    #[inline]
    fn clear_sort_batch(&mut self, batch: &Self::RootBatch, range: std::ops::Range<usize>) {
        crate::emacs_core::builtins::higher_order::SortRoots::clear_sort_batch(
            self.ctx, batch, range,
        )
    }

    fn root_sort_value(&mut self, value: Value) {
        self.push_dynamic_vm_root(value);
    }
}

impl crate::emacs_core::builtins::higher_order::SortRuntime for Vm<'_> {
    fn call_sort_function1(&mut self, function: Value, arg: Value) -> Result<Value, Flow> {
        self.with_vm_root_scope(|vm| {
            vm.push_dynamic_vm_root(arg);
            vm.call_function1(function, arg)
        })
    }

    fn call_sort_function2(
        &mut self,
        function: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, Flow> {
        self.with_vm_root_scope(|vm| {
            vm.push_dynamic_vm_root(arg0);
            vm.push_dynamic_vm_root(arg1);
            vm.call_function2(function, arg0, arg1)
        })
    }

    fn compare_sort_keys(
        &mut self,
        left: &Value,
        right: &Value,
    ) -> Result<std::cmp::Ordering, Flow> {
        crate::emacs_core::builtins::symbols::compare_value_lt(self.ctx, left, right)
    }
}

// -- Arithmetic helpers --

pub(crate) fn condition_frame_resume(frame: ConditionFrame) -> ResumeTarget {
    match frame {
        ConditionFrame::Catch { resume, .. } | ConditionFrame::ConditionCase { resume, .. } => {
            resume
        }
        ConditionFrame::HandlerBind { .. } | ConditionFrame::SkipConditions { .. } => {
            unreachable!("VM handler stack only mirrors catch/condition-case frames")
        }
    }
}

/// `Op::Switch`'s lookup: the jump table answers through its switch plan
/// (see `LispHashTable::switch_target`; `neovm_jit_switch` is the same lookup
/// compiled). Out of line so `run_loop` keeps one call here instead of the
/// inlined plan and lookup paths.
#[inline(never)]
fn vm_switch_target(ht: &LispHashTable, dispatch: Value, swp: bool) -> Option<Value> {
    ht.switch_target(dispatch, swp)
}

#[inline(never)]
fn resolve_switch_target(
    func: &ByteCodeFunction,
    fallthrough_pc: usize,
    raw_addr: i64,
) -> Result<usize, Flow> {
    // Soundness & register-pressure boundary: at `Op::Switch` (instruction `pc`),
    // `pc_local` is already incremented to `fallthrough_pc == pc + 1` and live in
    // a register. By `verify_stack_effects_with_tables`, the live operand depth
    // after popping the switch's two operands equals `proof.proven_depth(pc + 1)`,
    // and any runtime-mutated jump-table hit is accepted iff the target's proven
    // depth equals THAT per-site depth (stronger than a function-wide switch
    // depth: Switch A cannot jump into Switch B's depth). Passing `pc_local`
    // avoids computing `cursor.len - frame_base` in the Switch arm, which kept
    // `frame_base` live and spilled the ops base in fat LTO.
    if let Some(target) = func.verified_switch_pc(fallthrough_pc, raw_addr) {
        return target.ok_or_else(invalid_bytecode_flow);
    }

    let raw_addr = usize::try_from(raw_addr).map_err(|_| {
        signal(
            "error",
            vec![Value::string(format!(
                "invalid GNU switch target byte offset {}",
                raw_addr
            ))],
        )
    })?;

    if let Some(offset_map) = func.executable_gnu_byte_offset_map() {
        offset_map
            .binary_search_by_key(&raw_addr, |entry| entry.byte_offset)
            .map(|index| offset_map[index].instruction_index)
            .map_err(|_| {
                signal(
                    "error",
                    vec![Value::string(format!(
                        "invalid GNU switch target byte offset {}",
                        raw_addr
                    ))],
                )
            })
    } else {
        Ok(raw_addr)
    }
}

/// Extract a `SymId` from a bytecode constants vector entry without
/// going through the global string interner.
///
/// `Op::VarRef` / `Op::VarSet` / `Op::VarBind` all reference variables
/// by index into the function's constants table.  Each constant is
/// already a `Value::Symbol(SymId)`, so we can extract the SymId via a
/// pure tag inspection.  Going through `as_bare_symbol_name() -> &str ->
/// intern() -> SymId` instead would acquire the global interner
/// `RwLock` twice per opcode, which dominated debug-build runtime when
/// the byte-compiler iterated over hot loops.
///
/// When `read-positioning-symbols` wraps constants as symbol-with-pos,
/// we transparently unwrap to the bare symbol SymId.
/// Cold outlined constants-slice reload used in `'frame: loop`,
/// `rejoin_phase_checked!`, `resume_flow!`, and `Op::Aset` only when
/// `bytecode_constants_mutation_epoch() != 0`. Takes `InterpreterFunction` by
/// value (no stack spill of `&function`) and is `#[cold]` so LLVM keeps hot
/// registers (`pc_ptr`, `cursor.top`) unspilled across the normal zero-epoch path.
#[cold]
#[inline(never)]
fn reload_frame_constants_parts(function: InterpreterFunction) -> (*const Value, usize) {
    let slice = function.constants_slice();
    (slice.as_ptr(), slice.len())
}

fn sym_id_at(constants: &[Value], idx: u16) -> SymId {
    constants
        .get(idx as usize)
        .and_then(|v| {
            v.as_bare_symbol_id().or_else(|| {
                v.as_symbol_with_pos_sym()
                    .and_then(|sym| sym.as_bare_symbol_id())
            })
        })
        .unwrap_or_else(|| intern("nil"))
}
#[path = "vm_leaf.rs"]
mod vm_leaf;

// No producer until the JIT reads deopt chains back (P2.3 commit 4); the
// F-I2 tests drive it from the running interpreter meanwhile.
#[cfg_attr(not(test), allow(dead_code))]
#[path = "resumed_chain.rs"]
mod resumed_chain;
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use resumed_chain::{ChainBacktrace, ChainFrame, ChainLink, InlinedChainFrame};

#[cfg(all(test, not(feature = "test-support")))]
#[path = "tests/resumed_chain_probe.rs"]
pub(crate) mod resumed_chain_probe;
#[cfg(feature = "test-support")]
#[path = "tests/resumed_chain_probe.rs"]
pub mod resumed_chain_probe;
#[cfg(feature = "jit")]
pub(crate) use vm_leaf::render_vm_leaf_stats;

/// Resumes that entered the verified driver. Release builds do not count.
#[cfg(test)]
pub(crate) static VERIFIED_RESUME_ENTRIES: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

// Replaces the pc a HOF deopt recorded, once, inside `osr_transfer`.
// `None` keeps the call the native leaf named. Taken on use so a test
// cannot leak it into the next resume.
#[cfg(all(test, feature = "jit"))]
thread_local! {
    pub(crate) static HOF_DEOPT_PC_OVERRIDE: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
#[path = "tests/vm_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/builtin_result_return_test.rs"]
mod builtin_result_return_tests;

#[cfg(test)]
#[path = "tests/arith_integer_fast_path_test.rs"]
mod arith_integer_fast_path_tests;

#[cfg(test)]
#[path = "tests/collection_capture_test.rs"]
mod collection_capture_tests;

#[cfg(test)]
#[path = "tests/stack_pool_test.rs"]
mod stack_pool_tests;

#[cfg(test)]
#[path = "tests/frame_bind_stack.rs"]
mod frame_bind_stack_tests;

#[cfg(test)]
#[path = "tests/world_bases_test.rs"]
mod world_bases_tests;

#[cfg(test)]
#[path = "tests/world_bases_admission_test.rs"]
mod world_bases_admission_tests;

#[cfg(test)]
#[path = "tests/world_bases_call_reader_test.rs"]
mod world_bases_call_reader_tests;

#[cfg(all(test, not(feature = "gc-memory-telemetry")))]
#[path = "tests/p3sym_function_boundary_test.rs"]
mod p3sym_function_boundary_tests;

impl ArithGenericKind {
    /// The builtin this kind's slow arm calls: the SAME cached symbol ids the
    /// interpreter always used (`Negate` is `-` with one operand).
    #[doc(hidden)]
    pub fn builtin_id(self) -> SymId {
        match self {
            Self::Add => Vm::cached_builtin_id("+", &PLUS_ID),
            Self::Sub | Self::Negate => Vm::cached_builtin_id("-", &MINUS_ID),
            Self::Mul => Vm::cached_builtin_id("*", &TIMES_ID),
            Self::Div => Vm::cached_builtin_id("/", &DIVIDE_ID),
            Self::Rem => Vm::cached_builtin_id("%", &MODULO_ID),
            Self::Max => Vm::cached_builtin_id("max", &MAX_ID),
            Self::Min => Vm::cached_builtin_id("min", &MIN_ID),
            Self::NumEq => Vm::cached_builtin_id("=", &NUMEQ_ID),
            Self::Lt => Vm::cached_builtin_id("<", &LT_ID),
            Self::Gt => Vm::cached_builtin_id(">", &GT_ID),
            Self::Le => Vm::cached_builtin_id("<=", &LE_ID),
            Self::Ge => Vm::cached_builtin_id(">=", &GE_ID),
            Self::Add1 => Vm::cached_builtin_id("1+", &ADD1_ID),
            Self::Sub1 => Vm::cached_builtin_id("1-", &SUB1_ID),
        }
    }
}

impl crate::emacs_core::eval::Context {
    /// The JIT's armed builtin call (`neovm_jit_call_subr_spec`) without a
    /// `Vm`: `subr_value` is the subr object the site was armed for, the args
    /// sit on `bc_buf[args_start..args_start + nargs]`. Same observable steps
    /// as [`Vm::call_spec_subr_stack`] — eval-depth accounting, a backtrace
    /// frame over the stack span, the arity check, the builtin dispatch, the
    /// signal hook, the fast pop — in one frame. The rare shapes (debugger
    /// armed, a callee that is not a builtin subr) take the `Vm` path.
    #[cfg(feature = "jit")]
    #[doc(hidden)]
    /// # Safety
    /// `bc_buf[args_start..args_start + nargs]` is in range. An empty
    /// span (`nargs == 0`) requires `args_start <= bc_buf.len()` and no
    /// overflow. The caller staged that span.
    pub unsafe fn call_spec_subr_from_bc_stack(
        &mut self,
        sym_id: SymId,
        subr_value: Value,
        args_start: usize,
        nargs: usize,
    ) -> EvalResult {
        let entry = subr_call_entry_from_value(subr_value)
            .map(|(_, entry)| entry)
            .filter(|entry| entry.dispatch_kind == SubrDispatchKind::Builtin);
        let (Some(entry), false) = (entry, self.debug_on_next_call_is_armed()) else {
            // SAFETY: this function's caller staged `bc_buf[args_start..args_start + nargs]`.
            return unsafe {
                Vm::from_context(self).call_spec_subr_stack(sym_id, subr_value, args_start, nargs)
            };
        };
        self.depth += 1;
        if self.depth > self.max_depth
            && let Err(flow) = Vm::from_context(self).bytecode_depth_exceeded()
        {
            return Err(self.finish_lisp_depth_overflow(flow));
        }
        let func_val = Value::from_sym_id(sym_id);
        let backtrace = self.push_backtrace_frame_from_bc_stack(func_val, args_start, nargs);
        let result = if nargs < entry.min_args as usize
            || entry.max_args.is_some_and(|max| nargs > max as usize)
        {
            Err(signal(
                LispCondition::WrongNumberOfArguments,
                vec![subr_value, Value::fixnum(nargs as i64)],
            ))
        } else {
            match entry.function {
                Some(function) =>
                /* SAFETY: bc_buf[args_start..args_start + nargs] is the staged span this call passes on. */
                unsafe {
                    Vm::dispatch_builtin_subr_from_stack_args_unchecked(
                        self,
                        function,
                        entry.max_args,
                        args_start,
                        nargs,
                    )
                },
                None => Err(signal(LispCondition::VoidFunction, vec![func_val])),
            }
        };
        let result = self.finish_traced_builtin_call(backtrace, result);
        debug_assert!(self.depth > 0);
        self.depth -= 1;
        result
    }
}
#[cfg(test)]
#[path = "tests/manual_parameter_roots.rs"]
mod manual_parameter_roots_tests;

#[cfg(test)]
#[path = "tests/sole_owner_cursor_test.rs"]
mod sole_owner_cursor_tests;

#[cfg(test)]
#[path = "tests/aux_stack_drop_test.rs"]
mod aux_stack_drop_tests;

#[cfg(test)]
#[path = "tests/arithmetic_shape_boundary_test.rs"]
mod arithmetic_shape_boundary_tests;

#[cfg(test)]
#[path = "tests/cons_tagged_displacement_test.rs"]
mod cons_tagged_displacement_tests;

// The cross-crate keyboard-macro test supplies core's canonical constructor.
// Only this fixture is compiled for dependency test-support builds.
#[cfg(feature = "test-support")]
#[path = "tests/vm_kmacro_runtime_fixture.rs"]
mod kmacro_runtime_fixture;
#[cfg(feature = "test-support")]
pub(crate) use kmacro_runtime_fixture::run_vm_kmacro_builtins_use_shared_runtime_state_fixture;

/// How many times an owner-mode driver took the depth arm's and the budget
/// arm's ticket in this process, so a row can prove its stimulus reached
/// the owner arm (an admitted frame chain) rather than the serial path.
#[cfg(test)]
pub(crate) mod owner_arm_tickets_for_test {
    use std::sync::atomic::AtomicU64;

    pub(crate) static DEPTH: AtomicU64 = AtomicU64::new(0);
    pub(crate) static BUDGET: AtomicU64 = AtomicU64::new(0);
}

#[cfg(test)]
#[path = "tests/fixed_physical_width_test.rs"]
mod fixed_physical_width_tests;

#[cfg(test)]
#[path = "tests/prepared_call_cache_test.rs"]
mod prepared_call_cache_tests;
