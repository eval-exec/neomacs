//! The shared editor-workload scenario family: one elisp fixture
//! (`fixtures/editor-workloads.el`) driving the catalogued workloads
//! over deterministic sources, with per-scenario phase invariants.
//!
//! `cjk-font-lock-pulse` lives here and stays out of `STANDARD_SCENARIOS`
//! until it has a measured baseline.
//!
//! Fixture-only measurement controls (read once before the selected workload):
//!
//! | Knob | Default | Values | Effect |
//! | --- | --- | --- | --- |
//! | `NEOMACS_PERF_SUSTAINED_VISIBLE` | `off` | `off`, `on` | Display sustained-editing's temporary buffer; warm EOB before the counter gate, restore windows before killing it, and emit an ON-only visibility proof sidecar. |
//! | `NEOMACS_PERF_SUSTAINED_EDIT_CASE` | `off` | `off`, `join`, `text-scale-join`, `text-scale-typing` | Select review-only visible sustained cycles before sampling; newline joins preserve their boundary and text-scale cases call the actual text-scale command. |

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use neomacs_melpa_test_support::{
    EmacsRuntime, MelpaSandbox, PreparedPackageSet, locked_melpa_sources,
};
use serde::{Deserialize, Serialize};

use crate::harness::{
    CorrectnessMismatch, EditorProvenance, HostProvenance, INPUT_LATENCY_BUDGET_US, Measurement,
    MetricName, MetricUnit, PackageProvenance, PreparedScenario, PreparedWorkload, RunRequest,
    SCENARIO_RESULT_SCHEMA_VERSION, ScenarioId, ScenarioOutcome, ScenarioStatus,
    collect_editor_provenance_with_environment, collect_host_provenance,
    deserialize_optional_error, mismatch, nearest_rank, prepare_gui_runtime_directory,
    require_positive_phase, scenario_outcome, sha256_file,
};

#[cfg(test)]
mod magit_fixture_tests;
mod package_loading;
pub(crate) use package_loading::scenario_load_suffixes;
mod magit_repository;
use magit_repository::prepare_magit_repository;

/// One xref pulse is `pulse-iterations` face writes. `lisp/pulse.el`
/// defaults that to 10. The CJK row redisplays once per write.
pub(crate) const CJK_PULSE_FACE_STEPS: u64 = 10;
/// Distinct CJK characters the fixture must show. The row stays outside
/// the standard suite until it has a measured baseline.
pub(crate) const CJK_DISTINCT_MINIMUM: u64 = 60;
/// Atomic (`<= PIPE_BUF`) chunks streamed per iteration of `process-output-carryover`.
pub(crate) const PROCESS_CARRYOVER_CHUNKS: u64 = 64;
/// Partial-run carryover boundaries per iteration (`PROCESS_CARRYOVER_CHUNKS - 1`).
pub(crate) const PROCESS_CARRYOVER_BOUNDARIES: u64 = PROCESS_CARRYOVER_CHUNKS - 1;
/// Pixel-scroll redisplay steps per iteration of `pixel-scroll-vscroll`.
pub(crate) const PIXEL_SCROLL_VSCROLL_STEPS: u64 = 40;

pub(crate) fn prepare(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    let sandbox = MelpaSandbox::new(&format!("perf-{}", request.scenario))?;
    let editor = collect_editor_provenance_with_environment(
        request.editor(),
        &sandbox,
        request.benchmark_environment(),
    )?;
    let fixture_source = workspace_root.join("crates/neomacs-perf/fixtures/editor-workloads.el");
    let source_fixture = workspace_root.join("lisp/emacs-lisp/bytecomp.el");
    for required in [&fixture_source, &source_fixture] {
        if !required.is_file() {
            return Err(format!(
                "missing committed performance fixture {}",
                required.display()
            ));
        }
    }
    let fixture = run_directory.join("editor-workloads.el");
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::copy(&fixture_source, &fixture).map_err(|error| {
        format!(
            "failed to copy performance fixture {} to {}: {error}",
            fixture_source.display(),
            fixture.display()
        )
    })?;
    let source = run_directory.join("workload-source.el");
    if request.scenario == ScenarioId::LargeFileEditing {
        let seed = fs::read_to_string(&source_fixture)
            .map_err(|error| format!("failed to read {}: {error}", source_fixture.display()))?;
        let mut large = String::with_capacity(seed.len() * 8);
        for _ in 0..8 {
            large.push_str(&seed);
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
        )]
        fs::write(&source, large).map_err(|error| {
            format!(
                "failed to write large-file fixture {}: {error}",
                source.display()
            )
        })?;
    } else {
        #[expect(
            clippy::disallowed_methods,
            reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
        )]
        fs::copy(&source_fixture, &source).map_err(|error| {
            format!(
                "failed to copy source fixture {} to {}: {error}",
                source_fixture.display(),
                source.display()
            )
        })?;
    }

    let mut package_provenance = None;
    let mut startup = None;
    let mut packages = None;
    let repository = if matches!(
        request.scenario,
        ScenarioId::MagitStatus
            | ScenarioId::MagitStatusCompiled
            | ScenarioId::MagitStatusHeavy
            | ScenarioId::MagitLogDoubling
    ) {
        let magit_source = locked_melpa_sources()?
            .into_iter()
            .find(|source| source.package().0 == "magit")
            .ok_or_else(|| "the MELPA source lock does not contain magit".to_string())?;
        let package = magit_source.package();
        let prepared =
            PreparedPackageSet::from_locked_melpa(&EmacsRuntime::gnu_emacs(), package, "magit.el")?
                .with_load_suffixes(scenario_load_suffixes(request.scenario));
        startup = Some(prepared.write_startup_file(run_directory)?);
        package_provenance = Some(PackageProvenance {
            name: package.0,
            version: package.1,
            repository: magit_source.repository(),
            revision: magit_source.revision(),
            upstream_repository: magit_source.upstream_repository(),
            upstream_revision: magit_source.upstream_revision(),
        });
        packages = Some(Box::new(prepared));
        Some(prepare_magit_repository(run_directory, request.scenario)?)
    } else if request.scenario == ScenarioId::CopyModePositionQueries {
        let ghostel_source = locked_melpa_sources()?
            .into_iter()
            .find(|source| source.package().0 == "ghostel")
            .ok_or_else(|| "the MELPA source lock does not contain ghostel".to_string())?;
        let package = ghostel_source.package();
        let prepared = PreparedPackageSet::from_locked_melpa(
            &EmacsRuntime::gnu_emacs(),
            package,
            "ghostel.el",
        )?;
        startup = Some(prepared.write_startup_file(run_directory)?);
        package_provenance = Some(PackageProvenance {
            name: package.0,
            version: package.1,
            repository: ghostel_source.repository(),
            revision: ghostel_source.revision(),
            upstream_repository: ghostel_source.upstream_repository(),
            upstream_revision: ghostel_source.upstream_revision(),
        });
        packages = Some(Box::new(prepared));
        None
    } else {
        None
    };

    let provenance = run_directory.join("input-provenance.json");
    let provenance_manifest = EditorWorkloadInputProvenanceManifest {
        editor,
        host: collect_host_provenance(request.machine_policy()),
        scenario: request.scenario,
        workload_fixture_sha256: sha256_file(&fixture_source)?,
        source_fixture_sha256: sha256_file(&source)?,
        package: package_provenance,
        environment_policy: "closed-v1",
        editor_arguments: request.editor_arguments(),
        passthrough_environment: request
            .benchmark_environment()
            .into_iter()
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect(),
    };
    let provenance_json = serde_json::to_vec_pretty(&provenance_manifest)
        .map_err(|error| format!("failed to serialize input provenance: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark fixture input: copies workspace input data for a perf scenario; not a published artifact."
    )]
    fs::write(&provenance, provenance_json).map_err(|error| {
        format!(
            "failed to write input provenance {}: {error}",
            provenance.display()
        )
    })?;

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
        workload: PreparedWorkload::EditorWorkload {
            source,
            repository,
            startup,
            packages,
        },
    })
}

#[derive(Debug, Deserialize)]
#[serde(try_from = "EditorWorkloadResultWire")]
pub(crate) struct EditorWorkloadResult {
    gc_window: [Option<u64>; 6],
    schema_version: u32,
    /// How much collection each engine actually did for this row, so a
    /// comparison can say whether the two did comparable work.
    #[allow(dead_code)] // deliberate reporting surface, not read by the harness
    pub(crate) gcs_done: u64,
    #[allow(dead_code)] // deliberate reporting surface, not read by the harness
    pub(crate) gc_elapsed_us: u64,
    #[allow(dead_code)] // deliberate reporting surface, not read by the harness
    pub(crate) max_rss_kb: u64,
    scenario: ScenarioId,
    outcome: ScenarioOutcome,
    iterations: u32,
    /// Read by the harness's `#[cfg(test)]` elapsed-time helper.
    pub(crate) elapsed_us: u64,
    elapsed_wall_us: u64,
    operation_count: u64,
    initial_checksum: String,
    final_checksum: String,
    point_restored: bool,
    expected_major_mode: String,
    actual_major_mode: String,
    type_phase_us: u64,
    comment_phase_us: u64,
    kill_yank_phase_us: u64,
    indent_phase_us: u64,
    regex_phase_us: u64,
    latency_samples_us: Vec<u64>,
    mode_phase_us: u64,
    fontify_phase_us: u64,
    replace_phase_us: u64,
    undo_redo_phase_us: u64,
    isearch_phase_us: u64,
    buffer_switch_phase_us: u64,
    how_many_phase_us: u64,
    motion_phase_us: u64,
    harness_bookkeeping_us: u64,
    face_change_count: u64,
    distinct_cjk: u64,
    redisplay_count: u64,
    cjk_displayed: bool,
    process_filter_calls: u64,
    process_carryover_boundaries: u64,
    process_carryover_verified: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditorWorkloadResultWire {
    // Optional edit-loop GC boundaries; legacy schema-1 artifacts omit them.
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gcs_done_start: Option<u64>,
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gcs_done_end: Option<u64>,
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gcs_done_delta: Option<u64>,
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gc_elapsed_us_start: Option<u64>,
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gc_elapsed_us_end: Option<u64>,
    #[serde(default, deserialize_with = "super::deserialize_gc_boundary")]
    gc_elapsed_us_delta: Option<u64>,
    schema_version: u32,
    /// Collection parity, added after the shared schema version 1 and so
    /// optional: the other four fixtures do not report it yet.
    #[serde(default)]
    gcs_done: u64,
    #[serde(default)]
    gc_elapsed_us: u64,
    #[serde(default)]
    max_rss_kb: u64,
    scenario: ScenarioId,
    status: ScenarioStatus,
    iterations: u32,
    elapsed_us: u64,
    elapsed_wall_us: u64,
    operation_count: u64,
    initial_checksum: String,
    final_checksum: String,
    point_restored: bool,
    expected_major_mode: String,
    actual_major_mode: String,
    type_phase_us: u64,
    comment_phase_us: u64,
    kill_yank_phase_us: u64,
    indent_phase_us: u64,
    regex_phase_us: u64,
    latency_samples_us: Vec<u64>,
    mode_phase_us: u64,
    fontify_phase_us: u64,
    replace_phase_us: u64,
    undo_redo_phase_us: u64,
    isearch_phase_us: u64,
    buffer_switch_phase_us: u64,
    how_many_phase_us: u64,
    motion_phase_us: u64,
    /// Added after schema version 1 and so optional: the other fixtures in
    /// this family do not report it.
    #[serde(default)]
    harness_bookkeeping_us: u64,
    /// Face writes from the CJK pulse row. Other workloads leave this at 0.
    #[serde(default)]
    face_change_count: u64,
    /// Distinct CJK characters in the prepared buffer. Other workloads leave 0.
    #[serde(default)]
    distinct_cjk: u64,
    /// Redisplays inside the CJK pulse. Other workloads leave this at 0.
    #[serde(default)]
    redisplay_count: u64,
    /// True when each CJK redisplay showed a character at or above U+3000.
    #[serde(default)]
    cjk_displayed: bool,
    /// Lisp process-filter calls observed by `process-output-carryover`. Other workloads leave 0.
    #[serde(default)]
    process_filter_calls: u64,
    /// Partial-run carryover boundaries exercised by `process-output-carryover`. Other workloads leave 0.
    #[serde(default)]
    process_carryover_boundaries: u64,
    /// True when every `process-output-carryover` iteration matched `utf-8-dos` and the reference MD5.
    #[serde(default)]
    process_carryover_verified: bool,
    #[serde(deserialize_with = "deserialize_optional_error", rename = "error")]
    error: Option<String>,
}

impl TryFrom<EditorWorkloadResultWire> for EditorWorkloadResult {
    type Error = String;

    fn try_from(wire: EditorWorkloadResultWire) -> Result<Self, Self::Error> {
        let gc_window = [
            wire.gcs_done_start,
            wire.gcs_done_end,
            wire.gcs_done_delta,
            wire.gc_elapsed_us_start,
            wire.gc_elapsed_us_end,
            wire.gc_elapsed_us_delta,
        ];
        super::validate_gc_window(gc_window)?;
        Ok(Self {
            gc_window,
            schema_version: wire.schema_version,
            gcs_done: wire.gcs_done,
            gc_elapsed_us: wire.gc_elapsed_us,
            max_rss_kb: wire.max_rss_kb,
            scenario: wire.scenario,
            outcome: scenario_outcome(wire.status, wire.error)?,
            iterations: wire.iterations,
            elapsed_us: wire.elapsed_us,
            elapsed_wall_us: wire.elapsed_wall_us,
            operation_count: wire.operation_count,
            initial_checksum: wire.initial_checksum,
            final_checksum: wire.final_checksum,
            point_restored: wire.point_restored,
            expected_major_mode: wire.expected_major_mode,
            actual_major_mode: wire.actual_major_mode,
            type_phase_us: wire.type_phase_us,
            comment_phase_us: wire.comment_phase_us,
            kill_yank_phase_us: wire.kill_yank_phase_us,
            indent_phase_us: wire.indent_phase_us,
            regex_phase_us: wire.regex_phase_us,
            latency_samples_us: wire.latency_samples_us,
            mode_phase_us: wire.mode_phase_us,
            fontify_phase_us: wire.fontify_phase_us,
            replace_phase_us: wire.replace_phase_us,
            undo_redo_phase_us: wire.undo_redo_phase_us,
            isearch_phase_us: wire.isearch_phase_us,
            buffer_switch_phase_us: wire.buffer_switch_phase_us,
            how_many_phase_us: wire.how_many_phase_us,
            motion_phase_us: wire.motion_phase_us,
            harness_bookkeeping_us: wire.harness_bookkeeping_us,
            face_change_count: wire.face_change_count,
            distinct_cjk: wire.distinct_cjk,
            redisplay_count: wire.redisplay_count,
            cjk_displayed: wire.cjk_displayed,
            process_filter_calls: wire.process_filter_calls,
            process_carryover_boundaries: wire.process_carryover_boundaries,
            process_carryover_verified: wire.process_carryover_verified,
        })
    }
}

#[derive(Serialize)]
struct EditorWorkloadInputProvenanceManifest<'a> {
    editor: EditorProvenance,
    host: HostProvenance,
    scenario: ScenarioId,
    workload_fixture_sha256: String,
    source_fixture_sha256: String,
    package: Option<PackageProvenance<'a>>,
    environment_policy: &'a str,
    editor_arguments: &'a [String],
    passthrough_environment: BTreeMap<String, String>,
}

pub(crate) fn validate_editor_workload_result(
    request: &RunRequest,
    result: &EditorWorkloadResult,
) -> Vec<CorrectnessMismatch> {
    let mut mismatches = Vec::new();
    mismatch(
        &mut mismatches,
        "scenario-result-schema",
        SCENARIO_RESULT_SCHEMA_VERSION,
        result.schema_version,
    );
    // The workload name, not the scenario id: a `-compiled` row runs the same
    // fixture branch as the row it mirrors and reports that branch's name.
    // Comparing against the workload still catches a result produced by the
    // WRONG workload, which is what this invariant is for.
    mismatch(
        &mut mismatches,
        "scenario-id",
        request.scenario.workload_str(),
        result.scenario.as_str(),
    );
    mismatch(
        &mut mismatches,
        "scenario-outcome",
        &ScenarioOutcome::Ok,
        &result.outcome,
    );
    mismatch(
        &mut mismatches,
        "iterations",
        request.iterations.get(),
        result.iterations,
    );
    mismatch(
        &mut mismatches,
        "operation-count",
        u64::from(request.iterations.get()),
        result.operation_count,
    );
    mismatch(
        &mut mismatches,
        "final-buffer-checksum",
        result.initial_checksum.as_str(),
        result.final_checksum.as_str(),
    );
    mismatch(&mut mismatches, "final-point", true, result.point_restored);
    mismatch(
        &mut mismatches,
        "major-mode",
        result.expected_major_mode.as_str(),
        result.actual_major_mode.as_str(),
    );
    if result.initial_checksum.is_empty() {
        mismatches.push(CorrectnessMismatch {
            invariant: "initial-buffer-checksum".to_string(),
            expected: "non-empty".to_string(),
            actual: "empty".to_string(),
        });
    }
    if result.expected_major_mode.is_empty() {
        mismatches.push(CorrectnessMismatch {
            invariant: "expected-major-mode".to_string(),
            expected: "non-empty".to_string(),
            actual: "empty".to_string(),
        });
    }
    if result.elapsed_us == 0 {
        mismatches.push(CorrectnessMismatch {
            invariant: "elapsed-time".to_string(),
            expected: "positive".to_string(),
            actual: "0".to_string(),
        });
    }
    if result.elapsed_wall_us == 0 {
        mismatches.push(CorrectnessMismatch {
            invariant: "elapsed-wall-time".to_string(),
            expected: "positive".to_string(),
            actual: "0".to_string(),
        });
    }
    match request.scenario {
        ScenarioId::EditingSimulation => {
            for (name, value) in [
                ("mode-phase-time", result.mode_phase_us),
                ("fontify-phase-time", result.fontify_phase_us),
                ("regex-phase-time", result.regex_phase_us),
                ("type-phase-time", result.type_phase_us),
                ("replace-phase-time", result.replace_phase_us),
                ("indent-phase-time", result.indent_phase_us),
                ("kill-yank-phase-time", result.kill_yank_phase_us),
                ("undo-redo-phase-time", result.undo_redo_phase_us),
                ("isearch-phase-time", result.isearch_phase_us),
                ("buffer-switch-phase-time", result.buffer_switch_phase_us),
                ("comment-phase-time", result.comment_phase_us),
                ("how-many-phase-time", result.how_many_phase_us),
                ("motion-phase-time", result.motion_phase_us),
            ] {
                require_positive_phase(&mut mismatches, name, value);
            }
        }
        ScenarioId::SustainedEditing | ScenarioId::OrgEditing | ScenarioId::OrgEditingHeavy => {
            require_positive_phase(&mut mismatches, "type-phase-time", result.type_phase_us);
        }
        ScenarioId::MagitStatus
        | ScenarioId::MagitStatusCompiled
        | ScenarioId::MagitStatusHeavy
        | ScenarioId::MagitLogDoubling
        | ScenarioId::RegexSearch => {
            require_positive_phase(&mut mismatches, "regex-phase-time", result.regex_phase_us);
        }
        ScenarioId::LargeFileEditing => {
            require_positive_phase(&mut mismatches, "type-phase-time", result.type_phase_us);
            require_positive_phase(&mut mismatches, "regex-phase-time", result.regex_phase_us);
            require_positive_phase(&mut mismatches, "motion-phase-time", result.motion_phase_us);
        }
        // Both halves must actually have been measured: a row that reported
        // only one would silently stop guarding the other.
        ScenarioId::ProcessOutput => {
            require_positive_phase(&mut mismatches, "type-phase-time", result.type_phase_us);
        }
        ScenarioId::ProcessOutputCarryover => {
            require_positive_phase(&mut mismatches, "type-phase-time", result.type_phase_us);
            let expected_filter_calls =
                u64::from(request.iterations.get()) * PROCESS_CARRYOVER_CHUNKS;
            mismatch(
                &mut mismatches,
                "process-filter-calls",
                expected_filter_calls,
                result.process_filter_calls,
            );
            let expected_carryover_boundaries =
                u64::from(request.iterations.get()) * PROCESS_CARRYOVER_BOUNDARIES;
            mismatch(
                &mut mismatches,
                "process-carryover-boundaries",
                expected_carryover_boundaries,
                result.process_carryover_boundaries,
            );
            mismatch(
                &mut mismatches,
                "process-carryover-verified",
                true,
                result.process_carryover_verified,
            );
        }
        ScenarioId::FileOpen => {
            require_positive_phase(&mut mismatches, "type-phase-time", result.type_phase_us);
            require_positive_phase(
                &mut mismatches,
                "fontify-phase-time",
                result.fontify_phase_us,
            );
        }
        ScenarioId::Indentation => {
            require_positive_phase(&mut mismatches, "indent-phase-time", result.indent_phase_us);
        }
        ScenarioId::Startup | ScenarioId::GuiInputLatency => {}
        ScenarioId::LspJsonRpc => {
            require_positive_phase(&mut mismatches, "regex-phase-time", result.regex_phase_us);
        }
        ScenarioId::CopyModePositionQueries => {
            require_positive_phase(&mut mismatches, "motion-phase-time", result.motion_phase_us);
        }
        ScenarioId::PixelScrollVscroll => {
            require_positive_phase(&mut mismatches, "motion-phase-time", result.motion_phase_us);
            let expected_redisplays =
                u64::from(request.iterations.get()) * PIXEL_SCROLL_VSCROLL_STEPS;
            mismatch(
                &mut mismatches,
                "pixel-scroll-redisplays",
                expected_redisplays,
                result.redisplay_count,
            );
        }
        ScenarioId::CjkFontLockPulse => {
            require_positive_phase(
                &mut mismatches,
                "fontify-phase-time",
                result.fontify_phase_us,
            );
            let expected_faces = u64::from(request.iterations.get()) * CJK_PULSE_FACE_STEPS;
            mismatch(
                &mut mismatches,
                "pulse-face-changes",
                expected_faces,
                result.face_change_count,
            );
            if result.distinct_cjk < CJK_DISTINCT_MINIMUM {
                mismatches.push(CorrectnessMismatch {
                    invariant: "distinct-cjk".to_string(),
                    expected: format!("at least {CJK_DISTINCT_MINIMUM}"),
                    actual: result.distinct_cjk.to_string(),
                });
            }
            let expected_redisplays = u64::from(request.iterations.get()) * CJK_PULSE_FACE_STEPS;
            mismatch(
                &mut mismatches,
                "pulse-redisplays",
                expected_redisplays,
                result.redisplay_count,
            );
            if !result.cjk_displayed {
                mismatches.push(CorrectnessMismatch {
                    invariant: "cjk-displayed".to_string(),
                    expected: "true".to_string(),
                    actual: "false".to_string(),
                });
            }
        }
        ScenarioId::OrgJournalOpen
        | ScenarioId::OrgJournalOpenCompiled
        | ScenarioId::OrgJournalTyping => {
            unreachable!("org-journal-open has a dedicated result validator")
        }
        ScenarioId::ImagePreview => {
            unreachable!("image-preview has a dedicated result validator")
        }
        ScenarioId::SustainedNativeVideo => {
            unreachable!("native video has a dedicated result validator")
        }
        ScenarioId::BoundedSearchEditSmall
        | ScenarioId::BoundedSearchEditLarge
        | ScenarioId::BoundedSearchEditOnly
        | ScenarioId::BoundedSearchNoEdit
        | ScenarioId::ElispBenchmarks
        | ScenarioId::RustLspTyping
        | ScenarioId::RustLspTypingHeavy
        | ScenarioId::MxTabCompletion
        | ScenarioId::MxTabCompletionSteady
        | ScenarioId::Scrolling
        | ScenarioId::ScrollingLongLines
        | ScenarioId::ScrollingLongLinesJitlock
        | ScenarioId::BytecodeCallLoop
        | ScenarioId::GreenThreadYieldPingPong
        | ScenarioId::GreenThreadMutexHandoffPingPong
        | ScenarioId::LexicalLoop
        | ScenarioId::DynamicBindingLoop
        | ScenarioId::DynamicVariableReadLoop
        | ScenarioId::DynamicAliasReadLoop
        | ScenarioId::BufferLocalReadLoop
        | ScenarioId::DynamicRebindingLoop
        | ScenarioId::BuiltinCallPoint
        | ScenarioId::BuiltinCallStringBytes
        | ScenarioId::BuiltinCallStringLessp
        | ScenarioId::BuiltinCallGetTextProperty
        | ScenarioId::BuiltinCallGetTextPropertyHit
        | ScenarioId::BuiltinCallMultibyteStringP
        | ScenarioId::BuiltinCallCharOrStringP
        | ScenarioId::BuiltinCallMaxChar
        | ScenarioId::BuiltinCallLookupKey
        | ScenarioId::BuiltinCallOverlayStart
        | ScenarioId::BuiltinCallCharTableRange
        | ScenarioId::BuiltinCallBoolVectorCountPopulation
        | ScenarioId::BuiltinCallBufferLiveP
        | ScenarioId::BuiltinCallFaceAttributeRelativeP
        | ScenarioId::SearchLiteralForward
        | ScenarioId::SearchLiteralBackward
        | ScenarioId::SearchRegexpForward
        | ScenarioId::SearchRegexpBackward
        | ScenarioId::SearchPosixForward
        | ScenarioId::SearchPosixBackward
        | ScenarioId::FirstHotLoop
        | ScenarioId::FirstHotLoop8K
        | ScenarioId::FirstHotLoop16K
        | ScenarioId::FirstHotLoop32K
        | ScenarioId::FirstBranchLoop64
        | ScenarioId::FirstBranchLoop256 => {
            unreachable!("dedicated scenario results do not use the editor workload validator")
        }
    }
    let expected_latency_samples = if request.scenario == ScenarioId::GuiInputLatency {
        request.iterations.get() as usize
    } else {
        0
    };
    mismatch(
        &mut mismatches,
        "latency-sample-count",
        expected_latency_samples,
        result.latency_samples_us.len(),
    );
    if result.latency_samples_us.contains(&0) {
        mismatches.push(CorrectnessMismatch {
            invariant: "latency-samples".to_string(),
            expected: "all positive".to_string(),
            actual: "contains zero".to_string(),
        });
    }
    mismatches
}

pub(crate) fn valid_editor_workload_measurements(
    result: &EditorWorkloadResult,
    wall_elapsed_us: u128,
) -> Vec<Measurement> {
    let mut measurements = vec![
        Measurement {
            name: MetricName::ProcessWallTime,
            value: wall_elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::WorkloadCpuTime,
            value: result.elapsed_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::WorkloadWallTime,
            value: result.elapsed_wall_us as f64,
            unit: MetricUnit::Microseconds,
        },
        Measurement {
            name: MetricName::PerOperationCpuTime,
            value: result.elapsed_us as f64 / result.operation_count.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::PerOperationWallTime,
            value: result.elapsed_wall_us as f64 / result.operation_count.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerOperation,
        },
        Measurement {
            name: MetricName::OperationCount,
            value: result.operation_count as f64,
            unit: MetricUnit::Count,
        },
        Measurement {
            name: MetricName::Iterations,
            value: f64::from(result.iterations),
            unit: MetricUnit::Count,
        },
    ];
    super::append_gc_window_measurements(&mut measurements, result.gc_window);
    if result.scenario == ScenarioId::SustainedEditing {
        let edits = result.operation_count.saturating_mul(2);
        measurements.push(Measurement {
            name: MetricName::PerEditCpuTime,
            value: result.elapsed_us as f64 / edits.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerEdit,
        });
        measurements.push(Measurement {
            name: MetricName::PerEditWallTime,
            value: result.elapsed_wall_us as f64 / edits.max(1) as f64,
            unit: MetricUnit::MicrosecondsPerEdit,
        });
    }
    if matches!(
        result.scenario,
        ScenarioId::SustainedEditing | ScenarioId::GuiInputLatency
    ) {
        let edits = result.operation_count.saturating_mul(2);
        measurements.extend([
            Measurement {
                name: MetricName::Edits,
                value: edits as f64,
                unit: MetricUnit::Count,
            },
            Measurement {
                name: MetricName::Redisplays,
                value: edits as f64,
                unit: MetricUnit::Count,
            },
        ]);
    }
    for (name, value) in [
        (MetricName::TypePhaseCpuTime, result.type_phase_us),
        (MetricName::CommentPhaseCpuTime, result.comment_phase_us),
        (MetricName::KillYankPhaseCpuTime, result.kill_yank_phase_us),
        (MetricName::IndentPhaseCpuTime, result.indent_phase_us),
        (MetricName::RegexPhaseCpuTime, result.regex_phase_us),
        (MetricName::ModePhaseCpuTime, result.mode_phase_us),
        (MetricName::FontifyPhaseCpuTime, result.fontify_phase_us),
        (MetricName::ReplacePhaseCpuTime, result.replace_phase_us),
        (MetricName::UndoRedoPhaseCpuTime, result.undo_redo_phase_us),
        (MetricName::IsearchPhaseCpuTime, result.isearch_phase_us),
        (
            MetricName::BufferSwitchPhaseCpuTime,
            result.buffer_switch_phase_us,
        ),
        (MetricName::HowManyPhaseCpuTime, result.how_many_phase_us),
        (MetricName::MotionPhaseCpuTime, result.motion_phase_us),
        (
            MetricName::HarnessBookkeepingWallTime,
            result.harness_bookkeeping_us,
        ),
    ] {
        if value > 0 {
            measurements.push(Measurement {
                name,
                value: value as f64,
                unit: MetricUnit::Microseconds,
            });
        }
    }
    if !result.latency_samples_us.is_empty() {
        let mut samples = result.latency_samples_us.clone();
        samples.sort_unstable();
        for (name, percentile) in [
            (MetricName::P50InputToRedisplayLatency, 0.50),
            (MetricName::P95InputToRedisplayLatency, 0.95),
            (MetricName::P99InputToRedisplayLatency, 0.99),
        ] {
            measurements.push(Measurement {
                name,
                value: nearest_rank(&samples, percentile) as f64,
                unit: MetricUnit::Microseconds,
            });
        }
        let over_budget = samples
            .iter()
            .filter(|&&sample| sample > INPUT_LATENCY_BUDGET_US)
            .count();
        measurements.push(Measurement {
            name: MetricName::InputLatencyOverBudgetCount,
            value: over_budget as f64,
            unit: MetricUnit::Count,
        });
    }
    measurements
}

#[cfg(test)]
mod editor_arguments_tests {
    use super::*;
    use crate::harness::editor_arguments_tests::{test_editor, test_host};

    #[test]
    fn editor_arguments_provenance_preserves_literal_array_and_editor_identity() {
        for arguments in [
            Vec::new(),
            vec![
                "--rows-query-admission=exact-proven".to_owned(),
                "space = unicode λ; $(literal)".to_owned(),
            ],
        ] {
            let request = RunRequest::new(
                ScenarioId::SustainedEditing,
                "/explicit artifact/neomacs",
                std::num::NonZeroU32::new(1).unwrap(),
            )
            .with_editor_arguments(arguments.clone());
            let manifest = EditorWorkloadInputProvenanceManifest {
                editor: test_editor(),
                host: test_host(),
                scenario: request.scenario(),
                workload_fixture_sha256: "fixture-sha".to_owned(),
                source_fixture_sha256: "source-sha".to_owned(),
                package: None,
                environment_policy: "closed-v1",
                editor_arguments: request.editor_arguments(),
                passthrough_environment: BTreeMap::new(),
            };
            let encoded = serde_json::to_value(manifest).expect("serialize actual input manifest");
            assert_eq!(encoded["editor_arguments"], serde_json::json!(arguments));
            assert_eq!(encoded["editor"]["path"], "/explicit artifact/neomacs");
            assert_eq!(encoded["editor"]["executable_sha256"], "test-editor-sha256");
            assert_eq!(
                encoded["editor"]["portable_dump"]["path"],
                "/explicit artifact/neomacs.pdump"
            );
            assert_eq!(encoded["environment_policy"], "closed-v1");
            assert_eq!(encoded["passthrough_environment"], serde_json::json!({}));
        }
    }

    #[test]
    fn copy_mode_position_queries_resolves_locked_ghostel_package_provenance() {
        let ghostel_source = locked_melpa_sources()
            .expect("locked MELPA sources")
            .into_iter()
            .find(|source| source.package().0 == "ghostel")
            .expect("ghostel must exist in melpa-package-lock.tsv");
        let package = ghostel_source.package();
        let manifest = EditorWorkloadInputProvenanceManifest {
            editor: test_editor(),
            host: test_host(),
            scenario: ScenarioId::CopyModePositionQueries,
            workload_fixture_sha256: "fixture-sha".to_owned(),
            source_fixture_sha256: "source-sha".to_owned(),
            package: Some(PackageProvenance {
                name: package.0,
                version: package.1,
                repository: ghostel_source.repository(),
                revision: ghostel_source.revision(),
                upstream_repository: ghostel_source.upstream_repository(),
                upstream_revision: ghostel_source.upstream_revision(),
            }),
            environment_policy: "closed-v1",
            editor_arguments: &[],
            passthrough_environment: BTreeMap::new(),
        };
        let encoded = serde_json::to_value(manifest).expect("serialize ghostel input manifest");
        assert_eq!(encoded["scenario"], "copy-mode-position-queries");
        assert_eq!(encoded["package"]["name"], "ghostel");
        assert_eq!(encoded["package"]["version"], package.1);
        assert_eq!(encoded["package"]["revision"], ghostel_source.revision());
    }
}
