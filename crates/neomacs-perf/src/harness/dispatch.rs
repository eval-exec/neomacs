//! Family-level scenario dispatch, prepared-workload launch wiring, and
//! result parsing / validation / measurement extraction.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use neomacs_melpa_test_support::{MelpaSandbox, PreparedPackageSet};
use serde::Deserialize;
use strum::Display;

use crate::catalog::ScenarioFamily;
use crate::native_video::{NativeVideoExecutionIdentity, NativeVideoPresentationTarget};
use crate::{ArtifactFile, ArtifactKind, CorrectnessMismatch, Measurement, RunVerdict, ScenarioId};

use super::RunRequest;
use super::launcher::relative_artifact_path;
use super::provenance::sha256_file;
use super::scenarios;
use super::scenarios::org_journal_open::{ExternalJournalInput, journal_file_in_directory};

/// The per-keystroke latency budget behind
/// [`crate::MetricName::InputLatencyOverBudgetCount`]: one millisecond, the
/// point at which a keystroke stops feeling immediate and past which every GNU
/// sample in this scenario but a handful lies.
pub(super) const INPUT_LATENCY_BUDGET_US: u64 = 1_000;

pub(crate) struct PreparedScenario {
    pub(super) fixture: PathBuf,
    pub(super) provenance: PathBuf,
    pub(super) result: PathBuf,
    pub(super) sentinel: PathBuf,
    pub(super) terminal_bytes: PathBuf,
    pub(super) gui_app_log: PathBuf,
    pub(super) gui_weston_log: PathBuf,
    pub(super) gui_runtime_directory: PathBuf,
    pub(super) sandbox: MelpaSandbox,
    pub(super) workload: PreparedWorkload,
}

pub(super) enum PreparedWorkload {
    RustLspTyping {
        startup: PathBuf,
        source: PathBuf,
        replay: PathBuf,
        grammar_directory: PathBuf,
        grammar_libraries: Vec<PathBuf>,
        packages: Box<PreparedPackageSet>,
    },
    MxTabCompletion,
    /// Same fixture and launch shape as `MxTabCompletion`; the fixture reads
    /// its warm-up count from the environment this variant carries.
    MxTabCompletionSteady,
    Scrolling,
    BytecodeCallLoop,
    GreenPingPong,
    VmLoop,
    BuiltinCall,
    SearchShape,
    AuditHotPath,
    BoundedSearch(scenarios::bounded_search::Settings),
    ElispBenchmarks {
        package_dir: PathBuf,
        report: PathBuf,
    },
    EditorWorkload {
        source: PathBuf,
        repository: Option<PathBuf>,
        startup: Option<PathBuf>,
        packages: Option<Box<PreparedPackageSet>>,
    },
    OrgJournalOpen {
        startup: PathBuf,
        journal_directory: PathBuf,
        journal_date: String,
        external_journal: Option<ExternalJournalInput>,
        packages: Box<PreparedPackageSet>,
    },
    ImagePreview {
        image_directory: PathBuf,
        manifest: PathBuf,
        images: Vec<PathBuf>,
    },
    NativeVideo {
        video_file: PathBuf,
        video_file_sha256: String,
        video_file_size_bytes: u64,
        display_environment: BTreeMap<String, String>,
        presentation_target: NativeVideoPresentationTarget,
    },
}

impl PreparedScenario {
    pub(super) fn verify_inputs_unchanged(&self) -> Result<(), String> {
        let PreparedWorkload::NativeVideo {
            video_file,
            video_file_sha256,
            video_file_size_bytes,
            ..
        } = &self.workload
        else {
            return Ok(());
        };
        let metadata = fs::metadata(video_file).map_err(|error| {
            format!(
                "failed to re-inspect native-video input {}: {error}",
                video_file.display()
            )
        })?;
        let observed_hash = sha256_file(video_file)?;
        if metadata.len() != *video_file_size_bytes || observed_hash != *video_file_sha256 {
            return Err(format!(
                "native-video input changed while the benchmark was running: {}",
                video_file.display()
            ));
        }
        Ok(())
    }

    /// Re-hash an external journal source after the run.  The scenario
    /// works on a copy inside the run directory; this proves the source
    /// file the user pointed at was never written.
    pub(super) fn verify_external_journal_unchanged(&self) -> Result<(), String> {
        let PreparedWorkload::OrgJournalOpen {
            external_journal: Some(journal),
            ..
        } = &self.workload
        else {
            return Ok(());
        };
        let metadata = fs::metadata(&journal.path).map_err(|error| {
            format!(
                "failed to re-inspect journal input {}: {error}",
                journal.path.display()
            )
        })?;
        let observed_hash = sha256_file(&journal.path)?;
        if metadata.len() != journal.size_bytes || observed_hash != journal.sha256 {
            return Err(format!(
                "journal input changed while the benchmark was running: {}",
                journal.path.display()
            ));
        }
        Ok(())
    }

    pub(super) fn input_artifacts(&self) -> Vec<ArtifactFile> {
        let mut artifacts = vec![
            ArtifactFile {
                kind: ArtifactKind::ScenarioFixture,
                path: relative_artifact_path(&self.fixture),
            },
            ArtifactFile {
                kind: ArtifactKind::InputProvenance,
                path: relative_artifact_path(&self.provenance),
            },
        ];
        if let PreparedWorkload::ImagePreview { images, .. } = &self.workload {
            artifacts.extend(images.iter().map(|path| ArtifactFile {
                kind: ArtifactKind::GeneratedImage,
                path: relative_artifact_path(path),
            }));
            return artifacts;
        }
        if let PreparedWorkload::EditorWorkload {
            source, startup, ..
        } = &self.workload
        {
            artifacts.push(ArtifactFile {
                kind: ArtifactKind::SourceFixture,
                path: relative_artifact_path(source),
            });
            if let Some(startup) = startup {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::PackageStartup,
                    path: relative_artifact_path(startup),
                });
            }
            return artifacts;
        }
        let PreparedWorkload::RustLspTyping {
            startup,
            source,
            replay,
            grammar_libraries,
            ..
        } = &self.workload
        else {
            if let PreparedWorkload::OrgJournalOpen {
                startup,
                journal_directory,
                ..
            } = &self.workload
            {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::PackageStartup,
                    path: relative_artifact_path(startup),
                });
                if let Some(journal) = journal_file_in_directory(journal_directory) {
                    artifacts.push(ArtifactFile {
                        kind: ArtifactKind::SourceFixture,
                        path: relative_artifact_path(&journal),
                    });
                }
            }
            return artifacts;
        };
        artifacts.extend(
            [
                (ArtifactKind::PackageStartup, startup),
                (ArtifactKind::SourceFixture, source),
                (ArtifactKind::LspReplay, replay),
            ]
            .into_iter()
            .map(|(kind, path)| ArtifactFile {
                kind,
                path: relative_artifact_path(path),
            }),
        );
        artifacts.extend(grammar_libraries.iter().map(|path| {
            ArtifactFile {
                kind: ArtifactKind::TreeSitterGrammar,
                path: PathBuf::from("tree-sitter").join(
                    path.file_name()
                        .expect("copied grammar library has a file name"),
                ),
            }
        }));
        artifacts
    }

    pub(super) fn add_workload_arguments(&self, command: &mut Command) {
        if let PreparedWorkload::RustLspTyping { startup, .. } = &self.workload {
            command.arg("--load").arg(startup);
        }
        if let PreparedWorkload::EditorWorkload {
            startup: Some(startup),
            ..
        } = &self.workload
        {
            command.arg("--load").arg(startup);
        }
        if let PreparedWorkload::OrgJournalOpen { startup, .. } = &self.workload {
            command.arg("--load").arg(startup);
        }
        command.arg("--load").arg(&self.fixture);
    }

    pub(super) fn add_workload_environment(&self, command: &mut Command) {
        if let PreparedWorkload::MxTabCompletionSteady = &self.workload {
            // Five warm-up completions: enough to cross the JIT and cache
            // warm-up the cold row's 5 timed calls otherwise absorb. The
            // fixture owns the semantics; this owns the decision.
            command.env("NEOMACS_PERF_WARMUP_COMPLETIONS", "5");
        }
        if let PreparedWorkload::BoundedSearch(settings) = &self.workload {
            command
                .env("NEOMACS_PERF_BUFFER_SIZE", settings.buffer_size.to_string())
                .env("NEOMACS_PERF_EDIT", if settings.edit { "1" } else { "0" })
                .env(
                    "NEOMACS_PERF_SEARCH",
                    if settings.search { "1" } else { "0" },
                );
        }
        if let PreparedWorkload::ElispBenchmarks {
            package_dir,
            report,
        } = &self.workload
        {
            command
                .env("NEOMACS_PERF_ELB_DIR", package_dir)
                .env("NEOMACS_PERF_ELB_REPORT", report);
        }
        if let PreparedWorkload::RustLspTyping {
            source,
            replay,
            grammar_directory,
            packages,
            ..
        } = &self.workload
        {
            command
                .envs(packages.process_environment())
                .env("NEOMACS_PERF_SOURCE", source)
                .env("NEOMACS_PERF_LSP_REPLAY", replay)
                .env("NEOMACS_PERF_TREE_SITTER_DIR", grammar_directory);
        }
        if let PreparedWorkload::EditorWorkload {
            source,
            repository,
            packages,
            ..
        } = &self.workload
        {
            command.env("NEOMACS_PERF_SOURCE", source);
            if let Some(repository) = repository {
                command.env("NEOMACS_PERF_REPOSITORY", repository);
            }
            if let Some(packages) = packages {
                command.envs(packages.process_environment());
            }
        }
        if let PreparedWorkload::OrgJournalOpen {
            journal_directory,
            journal_date,
            packages,
            ..
        } = &self.workload
        {
            command
                .envs(packages.process_environment())
                .env("NEOMACS_PERF_JOURNAL_DIR", journal_directory)
                .env("NEOMACS_PERF_JOURNAL_DATE", journal_date);
        }
        if let PreparedWorkload::ImagePreview {
            image_directory,
            manifest,
            ..
        } = &self.workload
        {
            command
                .env("NEOMACS_PERF_IMAGE_DIR", image_directory)
                .env("NEOMACS_PERF_IMAGE_MANIFEST", manifest);
        }
        if let PreparedWorkload::NativeVideo {
            video_file,
            display_environment,
            presentation_target,
            ..
        } = &self.workload
        {
            command
                .envs(display_environment)
                .env("NEOMACS_PERF_VIDEO_FILE", video_file)
                .env(
                    "NEOMACS_PERF_VIDEO_WIDTH",
                    presentation_target.width().to_string(),
                )
                .env(
                    "NEOMACS_PERF_VIDEO_HEIGHT",
                    presentation_target.height().to_string(),
                )
                .env("NEOMACS_GPU_FRAME_TIMING", "1");
        }
    }

    pub(super) const fn uses_native_display(&self) -> bool {
        matches!(&self.workload, PreparedWorkload::NativeVideo { .. })
    }
}

pub(super) fn prepare_scenario(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<PreparedScenario, String> {
    match request.scenario.family() {
        ScenarioFamily::RustLsp => {
            scenarios::rust_lsp::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::MxTab => match request.scenario {
            ScenarioId::MxTabCompletionSteady => {
                scenarios::mx_tab::prepare_steady(workspace_root, request, run_directory)
            }
            _ => scenarios::mx_tab::prepare(workspace_root, request, run_directory),
        },
        ScenarioFamily::Scrolling => {
            scenarios::scrolling::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::AuditHotPath => {
            scenarios::audit_hot_path::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::BoundedSearch => {
            scenarios::bounded_search::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::VmLoop => {
            scenarios::vm_loop::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::BuiltinCall => {
            scenarios::builtin_call::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::SearchShape => {
            scenarios::search_shape::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::GreenPingPong => {
            scenarios::green_ping_pong::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::Bytecode => {
            scenarios::bytecode::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::ElispBenchmarks => {
            scenarios::elisp_benchmarks::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::EditorWorkload => {
            scenarios::editor_workload::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::OrgJournalOpen => {
            scenarios::org_journal_open::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::ImagePreview => {
            scenarios::image_preview::prepare(workspace_root, request, run_directory)
        }
        ScenarioFamily::SustainedNativeVideo => {
            scenarios::sustained_native_video::prepare(workspace_root, request, run_directory)
        }
    }
}

pub(super) enum ScenarioResult {
    RustLspTyping(scenarios::rust_lsp::RustLspTypingResult),
    MxTabCompletion(scenarios::mx_tab::MxTabCompletionResult),
    MxTabCompletionSteady(scenarios::mx_tab::MxTabCompletionSteadyResult),
    Scrolling(scenarios::scrolling::ScrollingResult),
    BytecodeCallLoop(scenarios::bytecode::BytecodeCallLoopResult),
    GreenPingPong(scenarios::green_ping_pong::PingPongResult),
    VmLoop(scenarios::vm_loop::VmLoopResult),
    BuiltinCall(scenarios::builtin_call::BuiltinCallResult),
    SearchShape(scenarios::search_shape::SearchShapeResult),
    FirstHotLoop(scenarios::vm_loop::first_entry::FirstHotLoopResult),
    AuditHotPath(scenarios::audit_hot_path::AuditHotPathResult),
    BoundedSearch(scenarios::bounded_search::BoundedSearchResult),
    ElispBenchmarks(scenarios::elisp_benchmarks::ElispBenchmarksResult),
    EditorWorkload(scenarios::editor_workload::EditorWorkloadResult),
    OrgJournalOpen(scenarios::org_journal_open::OrgJournalOpenResult),
    ImagePreview(scenarios::image_preview::ImagePreviewResult),
    SustainedNativeVideo(scenarios::sustained_native_video::SustainedNativeVideoResult),
}

impl ScenarioResult {
    pub(super) fn native_video_execution_identity(&self) -> Option<NativeVideoExecutionIdentity> {
        match self {
            Self::SustainedNativeVideo(result) => Some(result.execution_identity()),
            _ => None,
        }
    }
}

pub(super) fn parse_scenario_result(
    scenario: ScenarioId,
    raw: &str,
) -> Result<ScenarioResult, serde_json::Error> {
    match scenario.family() {
        ScenarioFamily::RustLsp => serde_json::from_str(raw).map(ScenarioResult::RustLspTyping),
        ScenarioFamily::MxTab => match scenario {
            ScenarioId::MxTabCompletionSteady => {
                serde_json::from_str(raw).map(ScenarioResult::MxTabCompletionSteady)
            }
            _ => serde_json::from_str(raw).map(ScenarioResult::MxTabCompletion),
        },
        ScenarioFamily::Scrolling => serde_json::from_str(raw).map(ScenarioResult::Scrolling),
        ScenarioFamily::AuditHotPath => serde_json::from_str(raw).map(ScenarioResult::AuditHotPath),
        ScenarioFamily::BoundedSearch => {
            serde_json::from_str(raw).map(ScenarioResult::BoundedSearch)
        }
        ScenarioFamily::BuiltinCall => serde_json::from_str(raw).map(ScenarioResult::BuiltinCall),
        ScenarioFamily::SearchShape => serde_json::from_str(raw).map(ScenarioResult::SearchShape),
        ScenarioFamily::VmLoop => {
            if scenario.first_hot_loop_iterations().is_some() {
                serde_json::from_str(raw).map(ScenarioResult::FirstHotLoop)
            } else {
                serde_json::from_str(raw).map(ScenarioResult::VmLoop)
            }
        }
        ScenarioFamily::GreenPingPong => {
            serde_json::from_str(raw).map(ScenarioResult::GreenPingPong)
        }
        ScenarioFamily::Bytecode => serde_json::from_str(raw).map(ScenarioResult::BytecodeCallLoop),
        ScenarioFamily::ElispBenchmarks => {
            serde_json::from_str(raw).map(ScenarioResult::ElispBenchmarks)
        }
        ScenarioFamily::EditorWorkload => {
            serde_json::from_str(raw).map(ScenarioResult::EditorWorkload)
        }
        ScenarioFamily::OrgJournalOpen => {
            serde_json::from_str(raw).map(ScenarioResult::OrgJournalOpen)
        }
        ScenarioFamily::ImagePreview => serde_json::from_str(raw).map(ScenarioResult::ImagePreview),
        ScenarioFamily::SustainedNativeVideo => {
            serde_json::from_str(raw).map(ScenarioResult::SustainedNativeVideo)
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum ScenarioStatus {
    Ok,
    Error,
}

#[derive(Debug, Display, Eq, PartialEq)]
pub(super) enum ScenarioOutcome {
    #[strum(to_string = "ok")]
    Ok,
    #[strum(to_string = "error: {0}")]
    Error(String),
}

pub(super) fn scenario_outcome(
    status: ScenarioStatus,
    error: Option<String>,
) -> Result<ScenarioOutcome, String> {
    match (status, error) {
        (ScenarioStatus::Ok, None) => Ok(ScenarioOutcome::Ok),
        (ScenarioStatus::Ok, Some(_)) => Err("status `ok` requires a null error".to_string()),
        (ScenarioStatus::Error, Some(message)) if !message.trim().is_empty() => {
            Ok(ScenarioOutcome::Error(message))
        }
        (ScenarioStatus::Error, Some(_)) => {
            Err("status `error` requires a non-empty error".to_string())
        }
        (ScenarioStatus::Error, None) => {
            Err("status `error` requires a non-null error".to_string())
        }
    }
}

pub(super) fn deserialize_optional_error<'de, D>(
    deserializer: D,
) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)
}

pub(super) fn require_positive_phase(
    mismatches: &mut Vec<CorrectnessMismatch>,
    invariant: &str,
    actual: u64,
) {
    if actual == 0 {
        mismatches.push(CorrectnessMismatch {
            invariant: invariant.to_string(),
            expected: "positive".to_string(),
            actual: actual.to_string(),
        });
    }
}

pub(super) fn result_verdict(
    request: &RunRequest,
    result: &ScenarioResult,
    process_wall_us: u128,
) -> RunVerdict {
    let mismatches = match result {
        ScenarioResult::BuiltinCall(result) => scenarios::builtin_call::validate(request, result),
        ScenarioResult::GreenPingPong(result) => {
            scenarios::green_ping_pong::validate(request, result)
        }
        ScenarioResult::SearchShape(result) => scenarios::search_shape::validate(request, result),
        ScenarioResult::FirstHotLoop(result) => {
            scenarios::vm_loop::first_entry::validate(request, result)
        }
        ScenarioResult::VmLoop(result) => {
            scenarios::vm_loop::validate_vm_loop_result(request, result)
        }
        ScenarioResult::AuditHotPath(result) => {
            scenarios::audit_hot_path::validate(request, result)
        }
        ScenarioResult::BoundedSearch(result) => {
            scenarios::bounded_search::validate_bounded_search_result(request, result)
        }
        ScenarioResult::RustLspTyping(result) => {
            scenarios::rust_lsp::validate_rust_lsp_typing_result(request, result)
        }
        ScenarioResult::MxTabCompletion(result) => {
            scenarios::mx_tab::validate_mx_tab_completion_result(request, result)
        }
        ScenarioResult::MxTabCompletionSteady(result) => {
            scenarios::mx_tab::validate_mx_tab_completion_steady_result(request, result)
        }
        ScenarioResult::Scrolling(result) => {
            scenarios::scrolling::validate_scrolling_result(request, result)
        }
        ScenarioResult::BytecodeCallLoop(result) => {
            scenarios::bytecode::validate_bytecode_call_loop_result(request, result)
        }
        ScenarioResult::ElispBenchmarks(result) => {
            scenarios::elisp_benchmarks::validate_elisp_benchmarks_result(request, result)
        }
        ScenarioResult::EditorWorkload(result) => {
            scenarios::editor_workload::validate_editor_workload_result(request, result)
        }
        ScenarioResult::OrgJournalOpen(result) => {
            scenarios::org_journal_open::validate_org_journal_open_result(request, result)
        }
        ScenarioResult::ImagePreview(result) => {
            scenarios::image_preview::validate_image_preview_result(request, result)
        }
        ScenarioResult::SustainedNativeVideo(result) => {
            scenarios::sustained_native_video::validate_sustained_native_video_result(
                request, result,
            )
        }
    };
    if mismatches.is_empty() {
        RunVerdict::Valid {
            measurements: valid_measurements(result, process_wall_us),
        }
    } else {
        RunVerdict::CorrectnessMismatch { mismatches }
    }
}

pub(super) fn mismatch<T>(
    mismatches: &mut Vec<CorrectnessMismatch>,
    invariant: &str,
    expected: T,
    actual: T,
) where
    T: PartialEq + std::fmt::Display,
{
    if expected != actual {
        mismatches.push(CorrectnessMismatch {
            invariant: invariant.to_string(),
            expected: expected.to_string(),
            actual: actual.to_string(),
        });
    }
}

pub(super) fn valid_measurements(
    result: &ScenarioResult,
    wall_elapsed_us: u128,
) -> Vec<Measurement> {
    match result {
        ScenarioResult::BuiltinCall(result) => {
            scenarios::builtin_call::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::GreenPingPong(result) => {
            scenarios::green_ping_pong::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::SearchShape(result) => {
            scenarios::search_shape::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::FirstHotLoop(result) => {
            scenarios::vm_loop::first_entry::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::VmLoop(result) => {
            scenarios::vm_loop::valid_vm_loop_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::AuditHotPath(result) => {
            scenarios::audit_hot_path::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::BoundedSearch(result) => {
            scenarios::bounded_search::valid_bounded_search_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::RustLspTyping(result) => {
            scenarios::rust_lsp::valid_rust_lsp_typing_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::MxTabCompletion(result) => {
            scenarios::mx_tab::valid_mx_tab_completion_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::MxTabCompletionSteady(result) => {
            scenarios::mx_tab::valid_mx_tab_completion_steady_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::Scrolling(result) => {
            scenarios::scrolling::valid_scrolling_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::BytecodeCallLoop(result) => {
            scenarios::bytecode::valid_bytecode_call_loop_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::ElispBenchmarks(result) => {
            scenarios::elisp_benchmarks::valid_elisp_benchmarks_measurements(
                result,
                wall_elapsed_us,
            )
        }
        ScenarioResult::EditorWorkload(result) => {
            scenarios::editor_workload::valid_editor_workload_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::OrgJournalOpen(result) => {
            scenarios::org_journal_open::valid_org_journal_open_measurements(
                result,
                wall_elapsed_us,
            )
        }
        ScenarioResult::ImagePreview(result) => {
            scenarios::image_preview::valid_image_preview_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::SustainedNativeVideo(result) => {
            scenarios::sustained_native_video::valid_sustained_native_video_measurements(
                result,
                wall_elapsed_us,
            )
        }
    }
}

pub(super) fn nearest_rank(sorted_samples: &[u64], percentile: f64) -> u64 {
    let rank = (percentile * sorted_samples.len() as f64).ceil() as usize;
    sorted_samples[rank.saturating_sub(1).min(sorted_samples.len() - 1)]
}
