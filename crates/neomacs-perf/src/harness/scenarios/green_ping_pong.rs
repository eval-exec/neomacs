//! Two fixed-work Green-thread reports; no standard-suite gate.
//!
//! GNU 31.1 thread.c:725-740,446-563,1101-1144 does not promise which peer
//! a yield runs, reacquires the mutex after a condition wait, and reads the
//! target's error before joining. This fixture therefore checks its turn
//! predicate and explicit worker results; yield calls are not park counts.
//! The generated programs require runtime attestation before performance use.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_melpa_test_support::MelpaSandbox;
use serde::{Deserialize, Serialize};

use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, Measurement, MetricName,
    PreparedScenario, PreparedWorkload, RunRequest, SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId,
    ScenarioOutcome, ScenarioStatus, collect_editor_provenance, collect_host_provenance,
    deserialize_optional_error, mismatch, prepare_gui_runtime_directory, scenario_outcome,
    sha256_file,
};
use crate::{CounterScope, Frontend};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Variant {
    Yield,
    MutexHandoff,
}

impl Variant {
    const fn for_scenario(scenario: ScenarioId) -> Option<Self> {
        match scenario {
            ScenarioId::GreenThreadYieldPingPong => Some(Self::Yield),
            ScenarioId::GreenThreadMutexHandoffPingPong => Some(Self::MutexHandoff),
            _ => None,
        }
    }

    const fn mode(self) -> &'static str {
        match self {
            Self::Yield => "yield",
            Self::MutexHandoff => "mutex-handoff",
        }
    }

    const fn scenario(self) -> ScenarioId {
        match self {
            Self::Yield => ScenarioId::GreenThreadYieldPingPong,
            Self::MutexHandoff => ScenarioId::GreenThreadMutexHandoffPingPong,
        }
    }
}

/// Closed variant substitutions only; N and result paths use the harness env.
fn generate(variant: Variant) -> String {
    let mut source = String::with_capacity(KERNEL.len() + ENVELOPE.len());
    source.push_str(KERNEL);
    source.push_str(
        &ENVELOPE
            .replace("@SCENARIO@", variant.scenario().as_str())
            .replace("@MODE@", variant.mode()),
    );
    source
}

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let variant = Variant::for_scenario(request.scenario)
        .ok_or_else(|| "not a Green ping-pong scenario".to_owned())?;
    if request.frontend() != Frontend::Batch
        || request
            .counters()
            .is_some_and(|scope| scope != CounterScope::WholeProcess)
    {
        return Err("Green ping-pong requires batch and whole-process counter scope".to_owned());
    }
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance(request.editor(), &sandbox)?;
    let generator_source = "crates/neomacs-perf/src/harness/scenarios/green_ping_pong.rs";
    let fixture = run_directory.join("green-ping-pong.el");
    #[expect(
        clippy::disallowed_methods,
        reason = "Scenario fixture written into a repository this prepare creates."
    )]
    fs::write(&fixture, generate(variant))
        .map_err(|error| format!("write generated ping-pong fixture: {error}"))?;
    let provenance = run_directory.join("input-provenance.json");
    let manifest = InputProvenance {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        workload_source: generator_source,
        workload_source_sha256: sha256_file(&workspace_root.join(generator_source))?,
        generated_fixture_sha256: sha256_file(&fixture)?,
        variant,
        rounds_per_worker: request.iterations.get(),
        logical_turns: u64::from(request.iterations.get()) * 2,
        execution_policy: "editor-default-green-threads; yield/wait calls are not physical park counts",
        environment_policy: "closed-v1",
        editor_arguments: request.editor_arguments(),
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name, value.to_string_lossy().into_owned()))
            .collect(),
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "Scenario fixture written into a repository this prepare creates."
    )]
    fs::write(
        &provenance,
        serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("serialize ping-pong provenance: {error}"))?,
    )
    .map_err(|error| format!("write ping-pong provenance: {error}"))?;
    Ok(PreparedScenario {
        fixture,
        provenance,
        result: run_directory.join("scenario-result.json"),
        sentinel: run_directory.join("completed"),
        terminal_bytes: run_directory.join("terminal.ansi"),
        gui_app_log: run_directory.join("gui-app.log"),
        gui_weston_log: run_directory.join("weston.log"),
        gui_runtime_directory: prepare_gui_runtime_directory(workspace_root)?,
        sandbox,
        workload: PreparedWorkload::GreenPingPong,
    })
}

#[derive(Serialize)]
struct InputProvenance<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    workload_source: &'static str,
    workload_source_sha256: String,
    generated_fixture_sha256: String,
    variant: Variant,
    rounds_per_worker: u32,
    logical_turns: u64,
    execution_policy: &'static str,
    environment_policy: &'static str,
    editor_arguments: &'a [String],
    passthrough_environment: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "ResultWire")]
pub(crate) struct PingPongResult {
    wire: ResultWire,
    outcome: ScenarioOutcome,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultWire {
    schema_version: u32,
    scenario: ScenarioId,
    variant: Variant,
    status: ScenarioStatus,
    #[serde(deserialize_with = "deserialize_optional_error")]
    error: Option<String>,
    iterations: u32,
    pub(crate) elapsed_wall_us: u64,
    completed_operations: u64,
    counts: [u32; 2],
    sequence: u64,
    final_turn: u32,
    helpers_compiled: bool,
    thunks_compiled: bool,
    workers_joined: bool,
    workers_distinct: bool,
    workers_live: [bool; 2],
    workers: [WorkerProof; 2],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkerProof {
    id: u32,
    status: WorkerStatus,
    completed: u32,
    wait_calls: u64,
    #[serde(deserialize_with = "deserialize_optional_error")]
    error: Option<String>,
}

#[derive(Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum WorkerStatus {
    Ok,
    Error,
}

impl TryFrom<ResultWire> for PingPongResult {
    type Error = String;

    fn try_from(mut wire: ResultWire) -> Result<Self, Self::Error> {
        let outcome = scenario_outcome(wire.status, wire.error.take())?;
        Ok(Self { wire, outcome })
    }
}

#[cfg(test)]
impl PingPongResult {
    pub(crate) const fn elapsed_us(&self) -> u64 {
        self.wire.elapsed_wall_us
    }
}

pub(crate) fn validate(request: &RunRequest, result: &PingPongResult) -> Vec<CorrectnessMismatch> {
    let r = &result.wire;
    let n = request.iterations.get();
    let turns = u64::from(n) * 2;
    let mut out = Vec::new();
    mismatch(
        &mut out,
        "schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        r.schema_version,
    );
    mismatch(&mut out, "scenario", request.scenario, r.scenario);
    mismatch(&mut out, "outcome", &ScenarioOutcome::Ok, &result.outcome);
    crate::harness::require_positive_phase(&mut out, "elapsed-wall-time", r.elapsed_wall_us);
    mismatch(
        &mut out,
        "variant",
        true,
        Variant::for_scenario(request.scenario) == Some(r.variant),
    );
    mismatch(&mut out, "iterations-per-worker", n, r.iterations);
    mismatch(
        &mut out,
        "logical-turn-count",
        turns,
        r.completed_operations,
    );
    mismatch(&mut out, "sequence", turns, r.sequence);
    mismatch(&mut out, "worker0-count", n, r.counts[0]);
    mismatch(&mut out, "worker1-count", n, r.counts[1]);
    mismatch(&mut out, "final-turn", 0, r.final_turn);
    for (name, actual) in [
        ("helpers-compiled", r.helpers_compiled),
        ("thunks-compiled", r.thunks_compiled),
        ("workers-joined", r.workers_joined),
        ("workers-distinct", r.workers_distinct),
    ] {
        mismatch(&mut out, name, true, actual);
    }
    for (id, worker) in r.workers.iter().enumerate() {
        mismatch(&mut out, "worker-return-id", id as u32, worker.id);
        mismatch(&mut out, "worker-return-count", n, worker.completed);
        mismatch(
            &mut out,
            "worker-return-ok",
            true,
            worker.status == WorkerStatus::Ok,
        );
        mismatch(
            &mut out,
            "worker-return-error-absent",
            true,
            worker.error.is_none(),
        );
        mismatch(&mut out, "worker-stopped", false, r.workers_live[id]);
        // The yield kernel calls thread-yield between turns; extra predicate
        // waits vary with scheduling. Neither count establishes physical parks.
        let minimum_yield_calls = u64::from(n - 1);
        if r.variant == Variant::Yield && worker.wait_calls < minimum_yield_calls {
            out.push(CorrectnessMismatch {
                invariant: format!("worker{id}-lisp-yield-call-lower-bound"),
                expected: format!(
                    ">= {minimum_yield_calls} Lisp thread-yield calls; physical parks unspecified"
                ),
                actual: worker.wait_calls.to_string(),
            });
        }
    }
    out
}

pub(crate) fn measurements(result: &PingPongResult, process_us: u128) -> Vec<Measurement> {
    let r = &result.wire;
    [
        (MetricName::ProcessWallTime, process_us as f64),
        (MetricName::WorkloadWallTime, r.elapsed_wall_us as f64),
        (MetricName::Iterations, f64::from(r.iterations)),
        (MetricName::OperationCount, r.completed_operations as f64),
        (
            MetricName::PerOperationWallTime,
            r.elapsed_wall_us as f64 / r.completed_operations as f64,
        ),
    ]
    .into_iter()
    .map(|(name, value)| Measurement {
        name,
        value,
        unit: name.canonical_unit(),
    })
    .collect()
}

// Source contract only until the generated programs have run on the attested oracle.
// Predicate discipline also follows https://doc.rust-lang.org/std/sync/struct.Condvar.html.
const KERNEL: &str = r###";;; -*- lexical-binding: t; -*-
(require 'bytecomp)
(require 'json)

(defun np--fail (state mutex cv id err)
  ;; Error path only. Publish abort before waking a sleeping peer.
  (if mutex
      (let ((inhibit-quit t))
        (mutex-lock mutex)
        (unwind-protect
            (progn
              (unless (aref state 3) (aset state 3 (list id err)))
              (condition-notify cv t))
          (mutex-unlock mutex)))
    (unless (aref state 3) (aset state 3 (list id err))))
  (list 'error id err))

(defun np--step (state id i)
  (when (aref state 3) (error "peer aborted: %S" (aref state 3)))
  (unless (and (= (aref state 0) id)
               (= (aref state 4) (+ (* 2 i) id))
               (= (aref state (1+ id)) i))
    (error "alternation/progress mismatch: %S id=%d i=%d" state id i))
  (aset state (1+ id) (1+ i))
  (aset state 4 (1+ (aref state 4)))
  (aset state 0 (- 1 id)))

(defun np--yield-worker (state n id _mutex _cv)
  (condition-case err
      (let ((i 0) (waits 0))
        (while (< i n)
          (while (and (null (aref state 3)) (/= (aref state 0) id))
            (setq waits (1+ waits))
            (thread-yield))
          (np--step state id i)
          (setq i (1+ i))
          ;; Do not rely on one yield scheduling the peer exactly once.
          (when (< i n)
            (setq waits (1+ waits))
            (thread-yield)))
        (list 'ok id i waits))
    ((error quit) (np--fail state nil nil id err))))

(defun np--mutex-worker (state n id mutex cv)
  (condition-case err
      (progn
        (mutex-lock mutex)
        (unwind-protect
            (let ((i 0) (waits 0))
              (while (< i n)
                (while (and (null (aref state 3)) (/= (aref state 0) id))
                  (setq waits (1+ waits))
                  (condition-wait cv))
                (np--step state id i)
                (setq i (1+ i))
                ;; All shared-state writes precede notification.
                ;; Notify returns holding the same mutex; it is not a handoff promise.
                (condition-notify cv))
              (list 'ok id i waits))
          (mutex-unlock mutex)))
    ((error quit) (np--fail state mutex cv id err))))

(defun np--thunk (worker state n id mutex cv)
  ;; Lexical factory binds a separate immutable id for each closure.
  (let ((thunk (byte-compile
                (lambda () (funcall worker state n id mutex cv)))))
    (unless (byte-code-function-p thunk) (error "worker thunk is not bytecode"))
    thunk))

(defun np--run (mode n)
  (unless (and (memq mode '(yield mutex-handoff)) (integerp n) (> n 0))
    (error "invalid ping-pong mode/rounds"))
  ;; turn, count0, count1, first-error, total completed turns.
  (let* ((state (vector 0 0 0 nil 0))
         (mutex (and (eq mode 'mutex-handoff) (make-mutex "perf-ping-pong")))
         (cv (and mutex (make-condition-variable mutex "perf-ping-pong")))
         (worker (if mutex #'np--mutex-worker #'np--yield-worker))
         (a nil) (b nil) (results nil))
    (condition-case err
        (progn
          (setq a (make-thread (np--thunk worker state n 0 mutex cv) "perf-ping-0"))
          (setq b (make-thread (np--thunk worker state n 1 mutex cv) "perf-ping-1"))
          ;; Main only joins; it is not a ping-pong participant or polling loop.
          (setq results (list (thread-join a) (thread-join b)))
          (unless (and (not (eq a b))
                       (not (thread-live-p a)) (not (thread-live-p b))
                       (null (aref state 3)) (= (aref state 0) 0)
                       (= (aref state 1) n) (= (aref state 2) n)
                       (= (aref state 4) (* 2 n))
                       (equal (mapcar (lambda (r) (list (nth 0 r) (nth 1 r) (nth 2 r))) results)
                              (list (list 'ok 0 n) (list 'ok 1 n)))
                       (integerp (nth 3 (car results))) (>= (nth 3 (car results)) 0)
                       (integerp (nth 3 (cadr results))) (>= (nth 3 (cadr results)) 0))
            (error "invalid final ping-pong state: %S %S" state results))
          ;; Fixture JSON envelope can expose these fixed validated values.
          (list :mode mode :rounds-per-thread n :completed-turns (aref state 4)
                :counts (vector (aref state 1) (aref state 2)) :final-turn (aref state 0)
                :sequence (aref state 4) :workers results
                :joined t :distinct (not (eq a b))
                :live (vector (thread-live-p a) (thread-live-p b))
                :thunks-compiled t :errors nil))
      ((error quit)
       ;; Includes partial startup. Wake a peer before propagating fixture failure.
       (np--fail state mutex cv -1 err)
       (dolist (th (list a b))
         (when (and th (thread-live-p th)) (thread-signal th 'quit nil)))
       (signal (car err) (cdr err))))))
"###;

const ENVELOPE: &str = r###"
;; N counts turns PER WORKER; there are exactly 2*N logical turns.
(let* ((scenario "@SCENARIO@")
       (mode '@MODE@)
       (n (string-to-number (or (getenv "NEOMACS_PERF_ITERATIONS") "0")))
       (result nil) (helpers-compiled nil) (wall-us 0)
       (status "error") (error-message nil) (exit-code 2))
  (condition-case err
      (progn
        (unless (and (equal scenario (getenv "NEOMACS_PERF_SCENARIO_ID"))
                     (integerp n) (> n 0))
          (error "Invalid ping-pong request identity or iterations"))
        (dolist (name '(np--fail np--step np--yield-worker np--mutex-worker np--thunk np--run))
          (byte-compile name)
          (unless (byte-code-function-p (symbol-function name))
            (error "ping-pong helper did not compile: %S" name)))
        (setq helpers-compiled t)
        (let ((wall-start (float-time)))
          (setq result (np--run mode n)
                wall-us (round (* 1000000 (- (float-time) wall-start)))))
        (setq status "ok" exit-code 0))
    ((error quit) (setq error-message (error-message-string err))))
  (with-temp-file (getenv "NEOMACS_PERF_RESULT")
    (insert
     (json-serialize
      `((schema_version . 1) (scenario . ,scenario) (variant . ,(symbol-name mode))
        (status . ,status) (error . ,error-message) (iterations . ,n)
        (elapsed_wall_us . ,wall-us)
        (completed_operations . ,(or (plist-get result :completed-turns) 0))
        (counts . ,(or (plist-get result :counts) [0 0]))
        (sequence . ,(or (plist-get result :sequence) 0))
        (final_turn . ,(or (plist-get result :final-turn) 0))
        (helpers_compiled . ,(if helpers-compiled t :json-false))
        (thunks_compiled . ,(if (plist-get result :thunks-compiled) t :json-false))
        (workers_joined . ,(if (plist-get result :joined) t :json-false))
        (workers_distinct . ,(if (plist-get result :distinct) t :json-false))
        (workers_live . ,(vconcat
                         (mapcar (lambda (live) (if live t :json-false))
                                 (or (plist-get result :live) [nil nil]))))
        (workers . ,(vconcat
                     (mapcar
                      (lambda (id)
                        (let ((worker (nth id (plist-get result :workers))))
                          `((id . ,(if worker (nth 1 worker) id))
                            (status . ,(if worker (symbol-name (car worker)) "error"))
                            (completed . ,(if worker (nth 2 worker) 0))
                            (wait_calls . ,(if worker (nth 3 worker) 0))
                            (error . ,(and (null worker) error-message)))))
                      '(0 1)))))
      :false-object :json-false :null-object nil)))
  (write-region "done\n" nil (getenv "SENTINEL") nil 'silent)
  (kill-emacs exit-code))
"###;

#[cfg(test)]
#[path = "green_ping_pong/tests/green_ping_pong_test.rs"]
mod tests;
