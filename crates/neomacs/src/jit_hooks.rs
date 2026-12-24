//! Feature-gated JIT/AOT lifecycle hooks (`feature = "jit"`).

use neovm_core::emacs_core::eval::Context;

use super::RuntimeMode;

std::cfg_select! {
    feature = "jit" => {
        /// R2-C3: prepopulate the AOT preload into the JIT cache so the loadup
        /// set serves NATIVE FROM CALL 1, before the first dispatch
        /// (`recursive-edit`). Runs ONLY for the production `neomacs` image
        /// (`RuntimeMode::FinalRun`) on the eval thread that owns the
        /// thread-local `COMPILED` cache. Self-gates internally on `NEOVM_AOT`
        /// and on the preload being present + valid, so this call is non-fatal
        /// and pays nothing in the default (AOT-off) configuration.
        pub(super) fn maybe_prepopulate_aot(mode: RuntimeMode, evaluator: &Context) {
            if mode != RuntimeMode::FinalRun {
                return;
            }
            // LAZY prewarm: mark preload members so dispatch serves them from
            // call 1; each leaf is built by the cache-miss AOT consult on first
            // use. The eager prepopulate (~16.5ms up front for ~1.2k leaves)
            // remains available to tests/benchmarks via
            // `prepopulate_aot_from_preload`.
            let t0 = std::time::Instant::now();
            let (candidates, marked) =
                neovm_core::emacs_core::jit::aot::mark_preload_members_prewarmed(evaluator);
            if std::env::var_os("NEOVM_AOT_TIMING").is_some() {
                eprintln!(
                    "AOT_TIMING lazy-prewarm: {:?} (candidates={candidates} marked={marked})",
                    t0.elapsed(),
                );
            }
            if marked > 0 {
                let force = matches!(std::env::var("NEOVM_AOT").as_deref(), Ok("force"));
                if force {
                    tracing::info!(
                        "AOT preload: marked {marked} / {candidates} loadup fns prewarmed —                  native from call 1, leaves load lazily"
                    );
                } else {
                    tracing::debug!(
                        "AOT preload: marked {marked} / {candidates} loadup fns prewarmed"
                    );
                }
            }
        }

        /// R2 increment C — at shutdown (post-`recursive_edit`, the `Context`
        /// still alive on THIS eval thread), persist this session's proven-hot
        /// JIT leaves to `NEOVM_AOT_DIR` so the NEXT session serves them native
        /// + speculative from call 1. Self-gates internally on `NEOVM_AOT_PGO`
        /// + `NEOVM_AOT_DIR` and on `RuntimeMode::FinalRun`.
        pub(super) fn maybe_drain_aot_pgo(mode: RuntimeMode, evaluator: &mut Context) {
            if mode != RuntimeMode::FinalRun {
                return;
            }
            let n = neovm_core::emacs_core::jit::aot::drain_aot_pgo(evaluator);
            if n > 0 {
                tracing::info!(
                    "AOT-PGO: persisted {n} hot JIT leaf .so(s) to NEOVM_AOT_DIR for the next session"
                );
            }
        }

        /// Snapshot the JIT counters right before the outer command loop, so the
        /// exit report can print what the session did apart from startup. No-op
        /// unless a JIT report knob (`NEOVM_JIT_COMPILE_STATS`,
        /// `NEOVM_JIT_STATS_FILE`, `NEOVM_JIT_PROFILE`) is set.
        pub(super) fn mark_jit_command_loop_entry() {
            neovm_core::emacs_core::jit::stats::mark_command_loop_entry();
        }

        /// Print the JIT's final report once the command loop has returned. Runs
        /// on the eval thread that owns the JIT's thread-local caches and before
        /// the shutdown-request early return, so `kill-emacs` and the batch-error
        /// exit report too. No-op unless a JIT report knob is set; never writes
        /// stdout.
        pub(super) fn maybe_report_jit_stats(evaluator: &Context) {
            neovm_core::emacs_core::jit::stats::report_at_exit(evaluator);
        }
    }
    _ => {
        pub(super) fn maybe_prepopulate_aot(_mode: RuntimeMode, _evaluator: &Context) {}

        pub(super) fn maybe_drain_aot_pgo(_mode: RuntimeMode, _evaluator: &mut Context) {}

        pub(super) fn mark_jit_command_loop_entry() {}

        pub(super) fn maybe_report_jit_stats(_evaluator: &Context) {}
    }
}
