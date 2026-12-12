//! Always-on metering of synchronous JIT compile stalls.
//!
//! The JIT compiles on the eval thread at the first hot call (the cache-miss
//! path in [`super::cache`]), so every compile is a stall the caller feels.
//! This module aggregates how long those stalls are — the evidence base for
//! sizing (or rejecting) background compilation. A compile happens once per
//! function per thread per session (cold path), so the two `Instant` reads per
//! compile are negligible and the metering is unconditionally on.
//!
//! # The report channel
//!
//! Every `[neovm-jit-*]` line goes through [`report_line`]: stderr by
//! default, or the file named by `NEOVM_JIT_STATS_FILE=<path>` (appended).
//! These lines are a measurement REPORT a knob explicitly asked for, not a
//! diagnostic log, so they bypass `tracing` on purpose: under the neomacs
//! subscriber the default filter is `warn`, `LogTarget::Stdout` writes to
//! stdout (which would corrupt batch benchmark output) and `LogTarget::File`
//! is silent — a tracing-only report would vanish or pollute. Nothing is
//! printed unless a knob asks for it, and stdout is never written.

use crate::emacs_core::bytecode::ByteCodeFunctionExt;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
use std::cell::Cell;
use std::io::Write;
use std::sync::OnceLock;
use std::time::Duration;

use super::compile::{CompileError, CompiledLeaf, LeafTotals};
use crate::emacs_core::jit::RuntimeStateTieringExt;
pub(crate) use phases::{CompileClock, CompileOrigin, CompilePhase, enter_phase};

/// Upper bounds (exclusive, µs) of the first seven histogram buckets; the
/// eighth bucket is everything >= 10ms.
const BUCKET_LIMITS_US: [u64; 7] = [100, 250, 500, 1_000, 2_500, 5_000, 10_000];

/// Which [`CompileStats::histogram_us`] bucket a stall of `us` lands in.
pub(crate) fn bucket_index(us: u64) -> usize {
    BUCKET_LIMITS_US.partition_point(|&limit| us >= limit)
}

/// Aggregate compile-stall statistics for one thread (compiles are per-thread,
/// like the [`super::cache`] they populate).
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct CompileStats {
    /// JIT compile attempts — every one a synchronous eval-thread stall,
    /// whether or not it produced native code.
    pub total_compiles: u64,
    pub total_us: u64,
    pub max_us: u64,
    /// `ops.len()` of the function behind `max_us`.
    pub(crate) max_fn_len: usize,
    pub(crate) compiled_ok: u64,
    /// Times compiled code was actually ENTERED. Compiles alone say nothing
    /// about payoff: on org-editing the JIT costs 3-5% of instructions at every
    /// setting and relaxing its profitability gate moves Ir by 0.006%, which is
    /// only interpretable next to how often the compiled code runs.
    pub native_entries: u64,
    /// Times `dispatch_sized` was consulted at all, and how it answered.
    ///
    /// Compilation is only ever triggered from this decision, so a callee that
    /// never reaches it is never heated, never compiled and never entered. The
    /// counters exist because eliminating every OTHER candidate (threshold,
    /// profitability gate, id cap, arity) left "ordinary calls do not arrive
    /// here" as the only explanation, and that deserved measuring rather than
    /// inferring.
    pub(crate) dispatch_consulted: u64,
    pub(crate) dispatch_said_compiled: u64,
    pub(crate) not_profitable: u64,
    pub(crate) not_compilable: u64,
    /// Cache misses served by a pre-compiled AOT leaf ([`super::aot`]) instead
    /// of a JIT compile — no compile ran, so NOT counted in `total_compiles`.
    pub aot_loads: u64,
    /// Leaves rebuilt with the full register allocator after proving hot
    /// (`RuntimeState::RETIER_FACTOR`); each one is a second compile.
    pub(crate) retiers: u64,
    /// Stall distribution: `<100µs, <250µs, <500µs, <1ms, <2.5ms, <5ms, <10ms, >=10ms`.
    pub(crate) histogram_us: [u64; 8],
    /// MIR-tier funnel: where bodies are lost on the way to the ONLY tier that
    /// inlines, unboxes across op boundaries and elides redundant guards. A
    /// body that does not reach it gets none of those, so knowing which gate
    /// sheds the most is the difference between widening the right one and
    /// widening a gate nothing was waiting behind.
    ///
    /// The three `gate_*` counters are independent (a body can trip several).
    pub(crate) mir_gate_optional: u64,
    pub(crate) mir_gate_rest: u64,
    pub(crate) mir_gate_prefix: u64,
    /// Kept off the MIR tier by deopt reoptimization (`ReoptLevel` at or
    /// above `BaselineOnly`).
    pub(crate) mir_gate_reopt: u64,
    /// Passed the gates but `build_mir` bailed (unmodelled op, odd CFG).
    pub(crate) mir_build_failed: u64,
    /// Passed the tier gate, but `lower_mir_pure` bailed.
    pub(crate) mir_lower_failed: u64,
    /// Built (and inlined), but the tier gate sent it to the baseline before
    /// lowering — keyed `gate:*` in the bail census: a Float-feedback site, a
    /// loop with a shim-lowered op, a generic call left after inlining, or a
    /// shim-lowered op in a body that inlined a callee.
    pub(crate) mir_tier_rejected: u64,
    /// Actually took the MIR tier.
    pub(crate) mir_taken: u64,
    /// Callees successfully spliced in by `inline_pure_single_block_callees`.
    pub(crate) mir_inlined_callees: u64,
    /// Bodies the MIR builder built only by skipping unreachable leaders
    /// (`NEOVM_JIT_MIR_REACH=dead`; without the bit each bails as
    /// `mir-unreachable-block`), and the leaders it skipped.
    pub(crate) mir_reach_dead: u64,
    pub(crate) mir_dead_leaders: u64,
    /// Deopts consumed on this thread, by cause (`reopt::DeoptCause::
    /// census_index`, names in `DeoptCause::CENSUS_NAMES`). Release builds
    /// count too: this is the steady-state deopt census.
    pub(crate) deopt_causes: [u64; DEOPT_CAUSES],
    /// Of those, deopts of OSR leaves.
    pub(crate) deopt_osr: u64,
    /// Deopt-driven invalidations (`reopt::invalidate_for_reopt`), by the
    /// `ReoptLevel` the source stood at afterwards.
    pub(crate) reopt_levels: [u64; 5],
    /// Deopts of a leaf already stale (retired): its callers were unlinked,
    /// nothing invalidated.
    pub(crate) reopt_stale: u64,
    /// Exits the lowering marked cold under `NEOVM_JIT_COLD_EXITS=on`, by
    /// `compile::cold_exits::ColdExit` (zero with the knob off). Counted as
    /// the lowering marks them, failed compiles included.
    pub cold_exits: [u64; COLD_EXIT_KINDS],
    /// Per-[`CompileOrigin`] compile counts, successes and stall µs. Unlike
    /// `total_compiles` this includes OSR compiles (origin `osr`), so the
    /// rows sum to `total_compiles`/`total_us` plus the OSR row.
    pub origins: [phases::OriginStats; <CompileOrigin as strum::EnumCount>::COUNT],
    /// Per-[`CompilePhase`] ns of every compile timed under the phase split
    /// (`NEOVM_JIT_COMPILE_STATS`); zero when the split was off. Sums to the
    /// origin rows' µs of those compiles.
    pub(crate) phase_ns: [u64; <CompilePhase as strum::EnumCount>::COUNT],
}

/// Number of deopt census buckets.
pub(crate) const DEOPT_CAUSES: usize = super::reopt::DeoptCause::CENSUS_NAMES.len();

/// Number of cold-exit census buckets.
pub(crate) const COLD_EXIT_KINDS: usize =
    <super::compile::cold_exits::ColdExit as strum::EnumCount>::COUNT;

impl CompileStats {
    /// The counts accumulated since `base`, an earlier snapshot of the same
    /// thread's stats (the command-loop mark). `max_us`/`max_fn_len` are not
    /// additive; the later values are kept.
    #[doc(hidden)]
    pub fn since(&self, base: &CompileStats) -> CompileStats {
        let d = |now: u64, then: u64| now.saturating_sub(then);
        let mut histogram_us = [0u64; 8];
        for (i, slot) in histogram_us.iter_mut().enumerate() {
            *slot = d(self.histogram_us[i], base.histogram_us[i]);
        }
        let mut origins = self.origins;
        for (now, then) in origins.iter_mut().zip(base.origins.iter()) {
            now.count = d(now.count, then.count);
            now.ok = d(now.ok, then.ok);
            now.us = d(now.us, then.us);
        }
        let mut phase_ns = self.phase_ns;
        for (now, then) in phase_ns.iter_mut().zip(base.phase_ns.iter()) {
            *now = d(*now, *then);
        }
        CompileStats {
            total_compiles: d(self.total_compiles, base.total_compiles),
            total_us: d(self.total_us, base.total_us),
            max_us: self.max_us,
            max_fn_len: self.max_fn_len,
            compiled_ok: d(self.compiled_ok, base.compiled_ok),
            native_entries: d(self.native_entries, base.native_entries),
            dispatch_consulted: d(self.dispatch_consulted, base.dispatch_consulted),
            dispatch_said_compiled: d(self.dispatch_said_compiled, base.dispatch_said_compiled),
            not_profitable: d(self.not_profitable, base.not_profitable),
            not_compilable: d(self.not_compilable, base.not_compilable),
            aot_loads: d(self.aot_loads, base.aot_loads),
            retiers: d(self.retiers, base.retiers),
            histogram_us,
            mir_gate_optional: d(self.mir_gate_optional, base.mir_gate_optional),
            mir_gate_rest: d(self.mir_gate_rest, base.mir_gate_rest),
            mir_gate_prefix: d(self.mir_gate_prefix, base.mir_gate_prefix),
            mir_gate_reopt: d(self.mir_gate_reopt, base.mir_gate_reopt),
            mir_build_failed: d(self.mir_build_failed, base.mir_build_failed),
            mir_lower_failed: d(self.mir_lower_failed, base.mir_lower_failed),
            mir_tier_rejected: d(self.mir_tier_rejected, base.mir_tier_rejected),
            mir_taken: d(self.mir_taken, base.mir_taken),
            mir_inlined_callees: d(self.mir_inlined_callees, base.mir_inlined_callees),
            mir_reach_dead: d(self.mir_reach_dead, base.mir_reach_dead),
            mir_dead_leaders: d(self.mir_dead_leaders, base.mir_dead_leaders),
            deopt_causes: std::array::from_fn(|i| d(self.deopt_causes[i], base.deopt_causes[i])),
            deopt_osr: d(self.deopt_osr, base.deopt_osr),
            reopt_levels: std::array::from_fn(|i| d(self.reopt_levels[i], base.reopt_levels[i])),
            reopt_stale: d(self.reopt_stale, base.reopt_stale),
            cold_exits: std::array::from_fn(|i| d(self.cold_exits[i], base.cold_exits[i])),
            origins,
            phase_ns,
        }
    }

    /// Every deopt counted, all causes.
    #[doc(hidden)]
    pub fn deopts(&self) -> u64 {
        self.deopt_causes.iter().sum()
    }
}

thread_local! {
    /// `NEOVM_JIT_COMPILE_STATS=1`: WHY the MIR tier bailed, keyed by the
    /// `CompileError::UnsupportedOp` reason — and for the catch-all
    /// `mir-pure-shim-op` (any `Opaque` bytecode op), by the OP itself. This
    /// is the prioritisation data for porting per-op lowerings into the MIR
    /// tier: the ops that bail hot bodies most often go first.
    static MIR_BAIL_REASONS: std::cell::RefCell<std::collections::HashMap<String, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());

    /// `NEOVM_JIT_COMPILE_STATS=1`: what the bytecode fuser did at each call
    /// site it looked at — `fused` once per spliced region, and one
    /// `reject:<why>` per site it declined. The reject keys are the widening
    /// worklist: the reason that dominates a real workload is the admission
    /// rule worth relaxing next.
    static INLINE_CENSUS: std::cell::RefCell<std::collections::HashMap<String, u64>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// Record one fuser verdict (compile-time only; never on a hot path).
pub(crate) fn record_inline(key: impl Into<String>) {
    if !summary_enabled() {
        return;
    }
    INLINE_CENSUS.with(|m| *m.borrow_mut().entry(key.into()).or_insert(0) += 1);
}

/// Top-N fuser verdicts, most frequent first, for the summary line.
pub(crate) fn inline_census_summary(n: usize) -> String {
    INLINE_CENSUS.with(|m| {
        let m = m.borrow();
        let mut v: Vec<(&String, &u64)> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        v.iter()
            .take(n)
            .map(|(k, c)| format!("{k}={c}"))
            .collect::<Vec<_>>()
            .join(",")
    })
}

/// Record one MIR-tier bail reason (compile-time only; never on a hot path):
/// the census key, and the compile's per-leaf verdict ([`verdict`]).
pub(crate) fn record_mir_bail(reason: String) {
    if !report_requested() {
        return;
    }
    verdict::note(|v| v.bail(&reason));
    if summary_enabled() {
        MIR_BAIL_REASONS.with(|m| *m.borrow_mut().entry(reason).or_insert(0) += 1);
    }
}

/// Top-N MIR bail reasons, most frequent first, for the summary line.
pub(crate) fn mir_bail_summary(n: usize) -> String {
    MIR_BAIL_REASONS.with(|m| {
        let m = m.borrow();
        let mut v: Vec<(&String, &u64)> = m.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        v.iter()
            .take(n)
            .map(|(k, c)| format!("{k}={c}"))
            .collect::<Vec<_>>()
            .join(",")
    })
}

/// Stage at which a body left the MIR funnel (see [`CompileStats`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum MirFunnel {
    GateOptional,
    GateRest,
    GatePrefix,
    GateReopt,
    BuildFailed,
    LowerFailed,
    TierRejected,
    Taken,
    InlinedCallees(u64),
    /// Built only by skipping this many unreachable leaders (the `dead`
    /// reach bit).
    DeadLeadersSkipped(u64),
}

impl MirFunnel {
    /// The pre-build gate's name in the per-leaf verdict (the `mir[...]`
    /// summary's field name), or `None` for a stage that is not one.
    #[doc(hidden)]
    pub fn verdict_gate(self) -> Option<&'static str> {
        match self {
            MirFunnel::GateOptional => Some("gate_opt"),
            MirFunnel::GateRest => Some("gate_rest"),
            MirFunnel::GatePrefix => Some("gate_prefix"),
            MirFunnel::GateReopt => Some("gate_reopt"),
            _ => None,
        }
    }
}

/// Record one MIR-funnel event. Compile-time only (once per compile attempt),
/// so this is never on a hot path.
pub(crate) fn record_mir(stage: MirFunnel) {
    STATS.with(|c| {
        let mut s = c.get();
        match stage {
            MirFunnel::GateOptional => s.mir_gate_optional += 1,
            MirFunnel::GateRest => s.mir_gate_rest += 1,
            MirFunnel::GatePrefix => s.mir_gate_prefix += 1,
            MirFunnel::GateReopt => s.mir_gate_reopt += 1,
            MirFunnel::BuildFailed => s.mir_build_failed += 1,
            MirFunnel::LowerFailed => s.mir_lower_failed += 1,
            MirFunnel::TierRejected => s.mir_tier_rejected += 1,
            MirFunnel::Taken => s.mir_taken += 1,
            MirFunnel::InlinedCallees(n) => s.mir_inlined_callees += n,
            MirFunnel::DeadLeadersSkipped(n) => {
                s.mir_reach_dead += 1;
                s.mir_dead_leaders += n;
            }
        }
        c.set(s);
    });
    if let Some(gate) = stage.verdict_gate() {
        verdict::note(|v| v.gate(gate));
    } else if matches!(stage, MirFunnel::Taken) {
        verdict::note(|v| v.taken());
    }
}

thread_local! {
    static STATS: Cell<CompileStats> = Cell::new(CompileStats::default());
}

/// Where every `[neovm-jit-*]` report line goes (see the module docs).
pub(crate) enum ReportSink {
    Stderr,
    /// `NEOVM_JIT_STATS_FILE=<path>`, opened for append once.
    File(std::sync::Mutex<std::fs::File>),
}

impl ReportSink {
    /// The sink for `NEOVM_JIT_STATS_FILE`'s value: a file opened for append,
    /// or stderr when the knob is unset or the path cannot be opened (one
    /// `tracing::warn!`, never a panic — a report must not kill a run).
    #[doc(hidden)]
    #[expect(
        clippy::disallowed_methods,
        reason = "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam."
    )]
    pub fn choose(path: Option<&std::ffi::OsStr>) -> ReportSink {
        let Some(path) = path else {
            return ReportSink::Stderr;
        };
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            Ok(file) => ReportSink::File(std::sync::Mutex::new(file)),
            Err(err) => {
                tracing::warn!(
                    target: "neovm_jit",
                    path = %std::path::Path::new(path).display(),
                    %err,
                    "NEOVM_JIT_STATS_FILE cannot be opened; reporting to stderr"
                );
                ReportSink::Stderr
            }
        }
    }

    /// Write one `[tag] body` line with a single `write_all`, so concurrent
    /// writers never interleave within a line. Write errors are dropped.
    #[doc(hidden)]
    pub fn write_line(&self, tag: ReportTag, body: &str) {
        let tag: &'static str = tag.into();
        let line = format!("[{tag}] {body}\n");
        match self {
            ReportSink::Stderr => {
                let _ = std::io::stderr().lock().write_all(line.as_bytes());
            }
            ReportSink::File(file) => {
                let mut file = file.lock().unwrap_or_else(|poison| poison.into_inner());
                let _ = file.write_all(line.as_bytes());
            }
        }
    }
}

/// The tag of a report line: the `[...]` prefix tooling greps for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
pub(crate) enum ReportTag {
    /// Periodic compile summary (every 64 compiles).
    #[strum(serialize = "neovm-jit-compile")]
    Compile,
    /// Periodic fuser census.
    #[strum(serialize = "neovm-jit-inline")]
    Inline,
    /// Periodic dispatch-cadence summary (every 50,000 consultations).
    #[strum(serialize = "neovm-jit-dispatch")]
    Dispatch,
    /// Periodic MIR-bail census.
    #[strum(serialize = "neovm-jit-mir-bails")]
    MirBails,
    /// Exit report: the compile aggregates (whole process, then since the
    /// command loop was entered).
    #[strum(serialize = "neovm-jit-final")]
    Final,
    /// Exit report: the MIR-bail census.
    #[strum(serialize = "neovm-jit-final-mir-bails")]
    FinalMirBails,
    /// Exit report: the fuser census.
    #[strum(serialize = "neovm-jit-final-inline")]
    FinalInline,
    /// Exit report: inner source/pc census for every chain-bearing leaf.
    #[strum(serialize = "neovm-jit-final-inline-chain")]
    FinalInlineChain,
    /// Exit report: native-run totals.
    #[strum(serialize = "neovm-jit-final-runs")]
    FinalRuns,
    /// Periodic `function_epoch` bump counts by reason.
    #[strum(serialize = "neovm-jit-fn-epoch")]
    FnEpoch,
    /// Exit report: `function_epoch` bumps by reason (whole process, then
    /// since the command loop was entered).
    #[strum(serialize = "neovm-jit-final-fn-epoch")]
    FinalFnEpoch,
    /// Exit report: the most-redefined symbols.
    #[strum(serialize = "neovm-jit-final-fn-epoch-top")]
    FinalFnEpochTop,
    /// Exit report: one compiled leaf (the most-deopting ones).
    #[strum(serialize = "neovm-jit-final-leaf")]
    FinalLeaf,
    /// Exit report: leaf builtin sites lowered and their cold outcomes
    /// (`NEOVM_JIT_LEAF`); printed only when a leaf site was compiled.
    #[strum(serialize = "neovm-jit-final-builtin-leaves")]
    FinalBuiltinLeaves,
    /// Periodic compile origins and phase split (every 64 compiles).
    #[strum(serialize = "neovm-jit-phases")]
    Phases,
    /// Exit report: compile origins and phase split.
    #[strum(serialize = "neovm-jit-final-phases")]
    FinalPhases,
    /// Exit report: the persistent JIT backend and its code arena.
    #[strum(serialize = "neovm-jit-final-code-memory")]
    FinalCodeMemory,
    /// Exit report: the call-target census (`NEOVM_JIT_FEEDBACK`).
    #[strum(serialize = "neovm-jit-final-calls")]
    FinalCalls,
    /// Exit report: one of the most executed recording call sites.
    #[strum(serialize = "neovm-jit-final-call-site")]
    FinalCallSite,
    /// Exit report: background compilation (`jit::bg`), unless legacy.
    #[strum(serialize = "neovm-jit-final-bg")]
    FinalBg,
    /// Exit report: P2.3's opt-in census of candidate inlining sites.
    #[strum(serialize = "neovm-jit-final-inline-census")]
    FinalInlineCensus,
    /// Exit report: one source's candidate inlining sites.
    #[strum(serialize = "neovm-jit-final-inline-source")]
    FinalInlineSource,
    /// Exit report: bytecode callbacks entered through `apply1_bytecode`.
    #[strum(serialize = "neovm-jit-final-inline-callback")]
    FinalInlineCallback,
    /// Exit report: the tier spine's requests and where the work ran
    /// (`tier2`), when it is on or counted anything.
    #[strum(serialize = "neovm-jit-final-t2")]
    FinalT2,
}

/// The process-wide report sink, chosen once from `NEOVM_JIT_STATS_FILE`.
fn report_sink() -> &'static ReportSink {
    static SINK: OnceLock<ReportSink> = OnceLock::new();
    SINK.get_or_init(|| ReportSink::choose(std::env::var_os("NEOVM_JIT_STATS_FILE").as_deref()))
}

/// Emit one report line to the configured sink. Callers gate on a knob
/// (normally [`summary_enabled`]); this never checks one itself.
pub(crate) fn report_line(tag: ReportTag, body: &str) {
    report_sink().write_line(tag, body);
}

/// `NEOVM_JIT_COMPILE_STATS=1` (or `NEOVM_JIT_STATS_FILE=<path>`, which
/// implies it): print a one-line running summary every 64 compiles (and on
/// the dispatch cadence) through [`report_line`].
///
/// `#[inline(always)]` is load-bearing: `record_dispatch` asks this once per
/// native call from a mapping builtin, and when the env read below sat in
/// this body LLVM stopped inlining it -- an out-of-line call per `mapc`
/// callback, +17 instructions each (map-closure +4.1% instructions, +7%
/// cycles). The first-time read lives in the cold helper.
#[inline(always)]
pub(crate) fn summary_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(o) = OBSERVE_OVERRIDE.with(Cell::get) {
        return o.stats;
    }
    // Cached in a plain relaxed `u8` rather than a `OnceLock<bool>`: the
    // per-call recorders below sit on the JIT's native->native call seam, and
    // there a `OnceLock` read costs its initialized-flag branch plus an
    // acquire fence on every call, while this costs one load and one compare.
    // `0` = not read yet, `1` = off, `2` = on; the env var cannot change
    // under us, so a racing double read resolves to the same value.
    match SUMMARY_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => summary_enabled_first_read(),
    }
}

static SUMMARY_ENABLED: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cold]
#[inline(never)]
fn summary_enabled_first_read() -> bool {
    let on = std::env::var("NEOVM_JIT_COMPILE_STATS").as_deref() == Ok("1")
        || std::env::var_os("NEOVM_JIT_STATS_FILE").is_some();
    SUMMARY_ENABLED.store(1 + u8::from(on), std::sync::atomic::Ordering::Relaxed);
    on
}

/// Record one JIT compile attempt at the cache-miss seam: `elapsed` wall time
/// of the compile call only, `ops_len` instruction count, and the `result`.
pub(super) fn record_compile(
    elapsed: Duration,
    ops_len: usize,
    result: &Result<CompiledLeaf, CompileError>,
) {
    let compile_us = elapsed.as_micros() as u64;
    let outcome = match result {
        Ok(_) => "ok",
        Err(CompileError::NotProfitable) => "not_profitable",
        Err(_) => "not_compilable",
    };
    // Phase-0 tier residency: which tier produced the leaf. "-" = no leaf.
    let tier = if super::compile::jit_opt_mode() == super::compile::OptMode::Opt {
        result
            .as_ref()
            .map(|leaf| leaf.selected_tier().name())
            .unwrap_or("-")
    } else {
        let tier = result
            .as_ref()
            .map(|leaf| leaf.tier().name())
            .unwrap_or("-");
        tier
    };
    let (clif_insts, clif_blocks, deopt_sites, deopt_slots) =
        super::compile::LAST_IR_STATS.with(|c| c.get());
    let flonums = super::compile::lowering::flonum_census();
    tracing::debug!(
        target: "neovm_jit",
        compile_us,
        ops_len,
        outcome,
        tier,
        clif_insts,
        clif_blocks,
        deopt_sites,
        deopt_slots,
        flonum_results = flonums.results,
        flonum_escape_boxes = flonums.escape_boxes,
        flonum_cold_boxes = flonums.cold_boxes,
        "compile"
    );
    let stats = STATS.with(|s| {
        let mut stats = s.get();
        stats.total_compiles += 1;
        stats.total_us += compile_us;
        if compile_us >= stats.max_us {
            stats.max_us = compile_us;
            stats.max_fn_len = ops_len;
        }
        stats.histogram_us[bucket_index(compile_us)] += 1;
        match result {
            Ok(_) => stats.compiled_ok += 1,
            Err(CompileError::NotProfitable) => stats.not_profitable += 1,
            Err(_) => stats.not_compilable += 1,
        }
        s.set(stats);
        stats
    });
    if summary_enabled() && stats.total_compiles.is_multiple_of(64) {
        report_line(ReportTag::Compile, &format_summary(&stats));
        report_line(ReportTag::Phases, &format_phases(&stats));
        // The fuser records at compile time, so its census belongs with the
        // compile summary: the dispatch-cadence print below can miss a body
        // whose calls the fuser removed, since it then stops dispatching.
        let inline = inline_census_summary(16);
        if !inline.is_empty() {
            report_line(ReportTag::Inline, &inline);
        }
    }
}

/// Record one consumed deopt by cause (`reopt::note_deopt`). Cold: deopt
/// exits only.
pub(crate) fn record_deopt(cause: super::reopt::DeoptCause, osr: bool) {
    STATS.with(|s| {
        let mut stats = s.get();
        stats.deopt_causes[cause.census_index()] += 1;
        if osr {
            stats.deopt_osr += 1;
        }
        s.set(stats);
    });
}

/// Record one exit the lowering marked cold (`compile::cold_exits`).
/// Compile time only.
pub(crate) fn record_cold_exit(kind: super::compile::cold_exits::ColdExit) {
    STATS.with(|s| {
        let mut stats = s.get();
        stats.cold_exits[kind as usize] += 1;
        s.set(stats);
    });
}

/// The cold-exit census, rendered ` cold_exits[name=count ...]` over the
/// nonzero kinds; empty when nothing was marked (the knob off).
pub(crate) fn format_cold_exits(s: &CompileStats) -> String {
    use strum::IntoEnumIterator;
    let parts: Vec<String> = super::compile::cold_exits::ColdExit::iter()
        .zip(s.cold_exits)
        .filter(|&(_, n)| n > 0)
        .map(|(kind, n)| format!("{}={n}", <&'static str>::from(kind)))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" cold_exits[{}]", parts.join(" "))
    }
}

/// Record one deopt-driven invalidation that left its source at `level`.
pub(crate) fn record_reopt(level: super::ReoptLevel) {
    STATS.with(|s| {
        let mut stats = s.get();
        stats.reopt_levels[level as usize] += 1;
        s.set(stats);
    });
}

/// Record a deopt of an already-stale leaf (callers unlinked).
pub(crate) fn record_reopt_stale() {
    STATS.with(|s| {
        let mut stats = s.get();
        stats.reopt_stale += 1;
        s.set(stats);
    });
}

/// The deopt census, rendered `name=count` for every nonzero cause.
pub(crate) fn format_deopt_causes(s: &CompileStats) -> String {
    let parts: Vec<String> = super::reopt::DeoptCause::CENSUS_NAMES
        .iter()
        .zip(s.deopt_causes)
        .filter(|&(_, n)| n > 0)
        .map(|(name, n)| format!("{name}={n}"))
        .collect();
    parts.join(" ")
}

/// Fold one compile's origin row and, when the phase split ran, its
/// per-phase ns into this thread's aggregates ([`CompileClock::finish`]).
pub(super) fn record_origin_and_phases(
    origin: CompileOrigin,
    ok: bool,
    elapsed: Duration,
    split_ns: Option<&[u64; <CompilePhase as strum::EnumCount>::COUNT]>,
) {
    STATS.with(|s| {
        let mut stats = s.get();
        let row = &mut stats.origins[origin as usize];
        row.count += 1;
        row.ok += u64::from(ok);
        row.us += elapsed.as_micros() as u64;
        if let Some(split) = split_ns {
            for (total, ns) in stats.phase_ns.iter_mut().zip(split.iter()) {
                *total += ns;
            }
        }
        s.set(stats);
    });
}

/// One-line rendering of the origin rows and the phase split:
/// `origin[dispatch=count/ok/µs,...] phase_us[gate=..,...,other=..]
/// phase_total_us=N`. The phase fields are zero unless the split was on.
pub(crate) fn format_phases(s: &CompileStats) -> String {
    let phase_total_us = s.phase_ns.iter().sum::<u64>() / 1_000;
    format!(
        "origin[{}] phase_us[{}] phase_total_us={phase_total_us}",
        phases::render_origins(&s.origins),
        phases::render_phase_us(&s.phase_ns),
    )
}

/// Record a cache miss served from the AOT store — a pre-warmed leaf, no JIT
/// compile (and so no stall timed into the compile aggregates).
pub(super) fn record_aot_load(ops_len: usize) {
    tracing::debug!(target: "neovm_jit", ops_len, "aot leaf served");
    STATS.with(|s| {
        let mut stats = s.get();
        stats.aot_loads += 1;
        s.set(stats);
    });
}

/// One-line human-readable rendering of a stats snapshot (the periodic
/// `NEOVM_JIT_COMPILE_STATS` summary and the profiling driver's report).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn format_summary(s: &CompileStats) -> String {
    let mean_us = s.total_us.checked_div(s.total_compiles).unwrap_or(0);
    format!(
        "compiles={} ok={} native_entries={} dispatch={}/{} not_profitable={} not_compilable={} aot_loads={} retiers={} \
         total_us={} mean_us={mean_us} max_us={} max_fn_len={} \
         mir[taken={} tier_rej={} lower_fail={} build_fail={} gate_opt={} gate_rest={} gate_prefix={} gate_reopt={} inlined={} \
         reach_dead={} dead_leaders={}] \
         hist[<100us,<250us,<500us,<1ms,<2.5ms,<5ms,<10ms,>=10ms]={:?} \
         deopts[total={} osr={}{}{}] \
         reopt[invalidated={} stale={} speculative={} no_inline={} baseline_only={} generic={} interpreter={}]{}",
        s.total_compiles,
        s.compiled_ok,
        s.native_entries,
        s.dispatch_said_compiled,
        s.dispatch_consulted,
        s.not_profitable,
        s.not_compilable,
        s.aot_loads,
        s.retiers,
        s.total_us,
        s.max_us,
        s.max_fn_len,
        s.mir_taken,
        s.mir_tier_rejected,
        s.mir_lower_failed,
        s.mir_build_failed,
        s.mir_gate_optional,
        s.mir_gate_rest,
        s.mir_gate_prefix,
        s.mir_gate_reopt,
        s.mir_inlined_callees,
        s.mir_reach_dead,
        s.mir_dead_leaders,
        s.histogram_us,
        s.deopts(),
        s.deopt_osr,
        if s.deopts() > 0 { " " } else { "" },
        format_deopt_causes(s),
        s.reopt_levels.iter().sum::<u64>(),
        s.reopt_stale,
        s.reopt_levels[0],
        s.reopt_levels[1],
        s.reopt_levels[2],
        s.reopt_levels[3],
        s.reopt_levels[4],
        format_cold_exits(s),
    )
}

/// Record one `dispatch_sized` consultation and its verdict.
///
/// Split gate/body: the gate is called once per JIT call on the direct-entry
/// seam, so it must inline into the caller as a load and a branch instead of
/// costing a call frame to discover the counters are off.
#[inline(always)]
pub(crate) fn record_dispatch(said_compiled: bool) {
    if summary_enabled() {
        record_dispatch_enabled(said_compiled);
    }
}

#[cold]
#[inline(never)]
fn record_dispatch_enabled(said_compiled: bool) {
    STATS.with(|cell| {
        let mut stats = cell.get();
        stats.dispatch_consulted += 1;
        if said_compiled {
            stats.dispatch_said_compiled += 1;
        }
        cell.set(stats);
        // Also report on a dispatch cadence, not only every 64 compiles. A
        // workload that consults the JIT tens of thousands of times and
        // compiles once would otherwise print nothing at all -- which is
        // precisely the case worth seeing, since it means the surface is a
        // coverage question rather than a codegen one.
        if stats.dispatch_consulted.is_multiple_of(50_000) {
            report_line(ReportTag::Dispatch, &format_summary(&stats));
            report_line(ReportTag::MirBails, &mir_bail_summary(16));
            report_line(
                ReportTag::FnEpoch,
                &epoch::EpochCounters::snapshot().render(),
            );
            let inline = inline_census_summary(16);
            if !inline.is_empty() {
                report_line(ReportTag::Inline, &inline);
            }
        }
    });
}

/// Count a fast-allocator leaf rebuilt with the full allocator (see
/// `cache::try_run_compiled`).
pub(crate) fn record_retier() {
    STATS.with(|s| {
        let mut stats = s.get();
        stats.retiers += 1;
        s.set(stats);
    });
}

/// Record one ENTRY into compiled code.
///
/// Separate from `record_compile` on purpose: a compile is a cost, an entry is
/// the only thing that can repay it, and the two had no relationship in the
/// stats until this existed.
#[inline(always)]
pub(crate) fn record_native_entry() {
    if summary_enabled() {
        record_native_entry_enabled();
    }
}

#[cold]
#[inline(never)]
fn record_native_entry_enabled() {
    STATS.with(|cell| {
        let mut stats = cell.get();
        stats.native_entries += 1;
        cell.set(stats);
    });
}

/// Snapshot taken when the outer command loop is entered, so the exit report
/// can separate startup (loadup, `after-pdump-load-hook`) from the session.
struct LoopMark {
    at: std::time::Instant,
    compile: CompileStats,
    epoch: epoch::EpochCounters,
}

thread_local! {
    static LOOP_MARK: std::cell::RefCell<Option<LoopMark>> =
        const { std::cell::RefCell::new(None) };
}

/// Snapshot the counters the exit report prints as `since_command_loop`
/// deltas. Called once, right before the outer `recursive_edit`, on the eval
/// thread. A no-op unless a report knob is set.
pub fn mark_command_loop_entry() {
    inline_census::mark_command_loop_entry();
    if !report_requested() {
        return;
    }
    let compile = STATS.with(Cell::get);
    let epoch = epoch::EpochCounters::snapshot();
    LOOP_MARK.with(|m| {
        *m.borrow_mut() = Some(LoopMark {
            at: std::time::Instant::now(),
            compile,
            epoch,
        })
    });
}

/// Whether any knob asks for the exit report: `NEOVM_JIT_COMPILE_STATS=1`,
/// `NEOVM_JIT_STATS_FILE` or `NEOVM_JIT_PROFILE`.
fn report_requested() -> bool {
    summary_enabled() || super::compile::jit_profile_path().is_some()
}

/// Whether JIT compiles emit the per-leaf native-entry counter into the
/// leaf prologue (`lowering::emit_entry_count`): whenever a report is
/// requested (`NEOVM_JIT_COMPILE_STATS`, `NEOVM_JIT_STATS_FILE`,
/// `NEOVM_JIT_PROFILE`). Decided at compile time, so with every report knob
/// off the generated code carries no counter at all. Read only on the
/// compile-miss path.
pub(crate) fn entry_counting_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(o) = OBSERVE_OVERRIDE.with(Cell::get) {
        return o.entry_count;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(report_requested)
}

/// Whether compiled leaves are declared under per-function names
/// (`lisp:<fn>#<id>:<tier>`, see [`perf_map`]): whenever a report is
/// requested, under `PERF_BUILDID_DIR` (cranelift-jit writes
/// `/tmp/perf-<pid>.map` exactly then; `perf record -- cmd` sets it) and
/// under `NEOVM_JIT_DUMP_CLIF` / `NEOVM_JIT_DUMP_ASM`. Read only on
/// compile-miss and spec re-arm paths, never per call.
pub(crate) fn naming_enabled() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(o) = OBSERVE_OVERRIDE.with(Cell::get) {
        return o.naming;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        report_requested()
            || std::env::var_os("PERF_BUILDID_DIR").is_some()
            || super::dump_knob_path("NEOVM_JIT_DUMP_CLIF").is_some()
            || std::env::var_os("NEOVM_JIT_CODE_FUNCTION").is_some()
            || asm_dump::dump_requested_by_env()
    })
}

/// The final report, printed once when the command loop has returned
/// (`kill-emacs`, the end of `--batch`, a batch error's exit 255). No-op
/// unless a report knob is set. MUST run on the eval thread: it reads the
/// thread-local compile aggregates and caches. Read-only on `ctx`: no
/// interning, no Lisp allocation, no safepoint.
#[expect(
    clippy::disallowed_methods,
    reason = "JIT diagnostic report, profile, or generated-code cache; not the artifact publication seam."
)]
pub fn report_at_exit(ctx: &crate::emacs_core::eval::Context) {
    front_diag::flush_at_exit();
    exit_snapshot::report_at_exit(&STATS.with(Cell::get));
    super::compile::opt_report::report_at_exit();
    inline_census::report_at_exit(ctx);
    if !report_requested() {
        return;
    }
    let report = collect_final_report(ctx);
    if summary_enabled() {
        for (tag, line) in report.render() {
            report_line(tag, &line);
        }
        if super::feedback::feedback_mode().records() {
            let (sources, rows) = calls::collect(ctx);
            for (tag, line) in calls::render(sources, rows) {
                report_line(tag, &line);
            }
        }
    }
    if let Some(path) = super::compile::jit_profile_path() {
        let rows = report.profile_leaf_rows();
        if !rows.is_empty() {
            let mut file = match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
            {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!(target: "neovm_jit", path, %err, "NEOVM_JIT_PROFILE cannot be opened");
                    return;
                }
            };
            let _ = file.write_all(rows.concat().as_bytes());
        }
    }
    tracing::debug!(
        target: "neovm_jit",
        compiles = report.compile.total_compiles,
        native_entries = report.compile.native_entries,
        osr_transfers = report.osr_transfers,
        "final jit report"
    );
}

/// Gather this thread's aggregates and the process-wide JIT counters.
fn collect_final_report(ctx: &crate::emacs_core::eval::Context) -> report::FinalReport {
    use std::sync::atomic::Ordering;
    let compile = STATS.with(Cell::get);
    let epoch = epoch::EpochCounters::snapshot();
    let (leaves, dropped) = leaf_report_rows(ctx);
    let (since_command_loop_ms, compile_since_loop, epoch_since_loop) =
        LOOP_MARK.with(|m| match &*m.borrow() {
            Some(mark) => (
                Some(mark.at.elapsed().as_millis() as u64),
                Some(compile.since(&mark.compile)),
                Some(epoch.since(&mark.epoch)),
            ),
            None => (None, None, None),
        });
    report::FinalReport {
        pid: std::process::id(),
        since_command_loop_ms,
        compile,
        compile_since_loop,
        mir_bails: mir_bail_summary(32),
        inline: inline_census_summary(32),
        osr_transfers: super::cache::OSR_TRANSFER_COUNT.load(Ordering::Relaxed),
        seam_fallbacks: super::cache::SEAM_INTERP_FALLBACK_COUNT.load(Ordering::Relaxed),
        code_memory: super::compile::shared::code_memory_stats(),
        function_epoch: ctx.obarray.function_epoch(),
        epoch,
        epoch_since_loop,
        redefined_top: epoch::top_redefined(16),
        leaves,
        dropped,
        builtin_leaves: super::compile::leaf_abi::render_leaf_stats(),
        bg: super::bg::BgReport::collect(),
        t2: {
            let knob = super::tier2::knob();
            let stats = super::tier2::stats();
            (knob.on || stats != super::tier2::T2Stats::default()).then_some(report::T2Line {
                on: knob.on,
                window: knob.window,
                loop_credit: knob.loop_credit,
                stats,
            })
        },
    }
}

/// `compiled_id` -> (name, function) for every interned symbol whose function
/// cell holds an already-compiled bytecode object. One obarray walk, at exit,
/// under a knob. Read-only: never materializes a pdump stub, never assigns a
/// `compiled_id`, never interns.
fn exit_name_index(
    ob: &neovm_value::symbol::Obarray,
) -> rustc_hash::FxHashMap<
    u64,
    (
        neovm_value::intern::NameId,
        &'static crate::emacs_core::bytecode::ByteCodeFunction,
    ),
> {
    let mut index = rustc_hash::FxHashMap::default();
    for (name, f) in ob.interned_function_cells_with_names() {
        let Some(bc) = f.bytecode_data_if_materialized() else {
            continue;
        };
        let Some(id) = bc.jit_runtime().compiled_id() else {
            continue;
        };
        index.entry(id).or_insert((name, bc));
    }
    index
}

/// The cache's leaf rows, named through the exit index and with each
/// precise-deopt pc annotated with its bytecode op when it indexes the
/// named function's body (a fused body's pcs may not; those print bare).
fn leaf_report_rows(
    ctx: &crate::emacs_core::eval::Context,
) -> (Vec<report::LeafReportRow>, LeafTotals) {
    let (rows, dropped) = super::cache::leaf_report_rows();
    if rows.is_empty() {
        return (Vec::new(), dropped);
    }
    let names = exit_name_index(&ctx.obarray);
    let rows = rows
        .into_iter()
        .map(|row| {
            let named = names.get(&row.id);
            // The current binding's name; a leaf whose source is no longer
            // bound (or anonymous) falls back to its compile-time label.
            let name = named
                .map(|(name, _)| {
                    epoch::report_token(
                        neovm_value::intern::resolve_name_lisp_string(*name)
                            .as_utf8_str()
                            .unwrap_or("<non-utf8>"),
                    )
                })
                .or_else(|| {
                    row.label
                        .as_deref()
                        .and_then(perf_map::label_name)
                        .map(epoch::report_token)
                });
            let ops = named.map(|(_, bc)| bc.executable_ops());
            let deopt_pcs = row
                .obs
                .deopt_pcs
                .iter()
                .map(|&(pc, n)| {
                    let op = ops
                        .and_then(|ops| ops.get(pc as usize))
                        .map(|op| op_name(op));
                    (pc, n, op)
                })
                .collect();
            report::LeafReportRow {
                id: row.id,
                name,
                tier: if row.opt.is_opt {
                    row.opt.tier_name(row.tier)
                } else {
                    row.tier.name()
                },
                state: row.state.into(),
                osr_pc: row.obs.osr_pc,
                regalloc: row.regalloc.name(),
                clif_insts: row.clif_insts,
                entry_counted: row.obs.entry_counted,
                entries: row.obs.entries,
                deopt_at: row.obs.deopt_at,
                chain_deopts: row.obs.chain_deopts,
                chain_pcs: row.obs.chain_pcs,
                deopt_rerun: row.obs.deopt_rerun,
                signals: row.obs.signals,
                deopt_pcs,
                deopt_pc_overflow: row.obs.deopt_pc_overflow,
                compile_us: row.obs.compile_us,
                mir: row.obs.mir_verdict,
                t2: row.obs.t2,
                opt_fold: row.opt.opt_fold,
                opt_bool: row.opt.opt_bool,
                opt_reps: row.opt.opt_reps,
                opt_gvn: row.opt.opt_gvn,
                opt_range: row.opt.opt_range,
                opt_licm: row.opt.opt_licm,
                opt_sink: row.opt.opt_sink,
                opt_arrays: row.opt.opt_arrays,
            }
        })
        .collect();
    (rows, dropped)
}

/// A bytecode op's variant name (`Mul`, `Call`), without operands.
fn op_name(op: &crate::emacs_core::bytecode::opcode::Op) -> String {
    let debug = format!("{op:?}");
    match debug.find(['(', ' ', '{']) {
        Some(end) => debug[..end].to_string(),
        None => debug,
    }
}

/// Test-only override of the observability knobs for compiles and reports on
/// the current thread, without the process-global environment variables
/// (the `force_deopt_for_test` pattern). Consulted first by the predicates.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ObserveOverride {
    /// [`summary_enabled`] (`NEOVM_JIT_COMPILE_STATS=1`).
    pub(crate) stats: bool,
    /// [`naming_enabled`].
    pub(crate) naming: bool,
    /// [`entry_counting_enabled`].
    pub(crate) entry_count: bool,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static OBSERVE_OVERRIDE: Cell<Option<ObserveOverride>> = const { Cell::new(None) };
}

/// Force the observability knobs for the current thread (tests only).
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn force_observe_for_test(o: ObserveOverride) {
    OBSERVE_OVERRIDE.with(|c| c.set(Some(o)));
}

/// Test-only: this thread's current compile-stall aggregate.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn compile_stats_snapshot() -> CompileStats {
    STATS.with(Cell::get)
}

/// Test-only: zero this thread's compile-stall aggregate.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_compile_stats() {
    STATS.with(|s| s.set(CompileStats::default()));
}

pub(crate) mod asm_dump;
pub(crate) mod calls;
pub(crate) mod epoch;

/// Test-support re-export for the re-homed value/core counter tests
/// (K1 fence-ask item 9).
#[cfg(feature = "test-support")]
pub use epoch::EpochCounters;
pub(crate) mod exit_snapshot;
pub(crate) mod front_diag;
pub(crate) mod inline_census;
pub(crate) mod perf_map;
pub(crate) mod phases;
mod report;
pub(crate) mod verdict;

pub(crate) use epoch::{note_function_cell_unchanged, note_function_epoch_bump};

#[cfg(test)]
#[path = "stats/tests/stats_test.rs"]
mod tests;

#[cfg(test)]
#[path = "stats/tests/report_test.rs"]
mod report_tests;

#[cfg(test)]
#[path = "stats/tests/epoch_test.rs"]
mod epoch_tests;

#[cfg(test)]
#[path = "stats/tests/perf_map_test.rs"]
mod perf_map_tests;

#[cfg(test)]
#[path = "stats/tests/asm_dump_test.rs"]
mod asm_dump_tests;

#[cfg(test)]
#[path = "stats/tests/phases_test.rs"]
mod phases_tests;

#[cfg(test)]
#[path = "stats/tests/verdict_test.rs"]
mod verdict_tests;

/// Carrier park: reset per-thread JIT statistics and the loop mark.
pub(crate) fn reset_carrier_tls() {
    MIR_BAIL_REASONS.with(|m| m.borrow_mut().clear());
    INLINE_CENSUS.with(|m| m.borrow_mut().clear());
    STATS.with(|slot| slot.set(CompileStats::default()));
    LOOP_MARK.with(|slot| *slot.borrow_mut() = None);
    asm_dump::reset_carrier_tls();
    epoch::reset_carrier_tls();
    front_diag::reset_carrier_tls();
    perf_map::reset_carrier_tls();
    phases::reset_carrier_tls();
    verdict::reset_carrier_tls();
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
pub(crate) fn carrier_tls_fingerprint(h: &mut u64) {
    asm_dump::carrier_tls_fingerprint(h);
    epoch::carrier_tls_fingerprint(h);
    front_diag::carrier_tls_fingerprint(h);
    perf_map::carrier_tls_fingerprint(h);
    phases::carrier_tls_fingerprint(h);
    verdict::carrier_tls_fingerprint(h);
    neovm_value::tls_fingerprint::mix(h, INLINE_CENSUS.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix(h, LOOP_MARK.with(|slot| slot.borrow().is_some() as u64));
    neovm_value::tls_fingerprint::mix(h, MIR_BAIL_REASONS.with(|slot| slot.borrow().len() as u64));
    neovm_value::tls_fingerprint::mix_debug(h, STATS.with(|slot| slot.get()));
}
