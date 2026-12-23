//! Family-level scenario dispatch, prepared-workload launch wiring, and
//! result parsing / validation / measurement extraction.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use neomacs_melpa_test_support::{MelpaSandbox, PreparedPackageSet};

use crate::catalog::{
    BoundedSearchScenario, BuiltinCallScenario, EditorWorkloadScenario, FirstEntryLoop,
    GreenThreadScenario, MxTabMode, OrgJournalScenario, RegexBufferScenario, RustLspScale,
    ScaleStressScenario, ScenarioTarget, ScrollingScenario, SearchShapeScenario, SteadyVmLoop,
    VmLoopScenario,
};
use crate::native_video::{NativeVideoExecutionIdentity, NativeVideoPresentationTarget};
use crate::{ArtifactFile, ArtifactKind, Measurement, RunVerdict, ScenarioId};

use super::RunRequest;
use super::launcher::relative_artifact_path;
use super::provenance::sha256_file;
use super::scenarios;
use super::scenarios::org_journal::{ExternalJournalInput, journal_file_in_directory};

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
    MxTab(MxTabMode),
    Scrolling,
    /// The fixture is the whole input: no extra artifact, argument or variable.
    FixtureOnly,
    BoundedSearch(scenarios::bounded_search::Settings),
    ElispBenchmarks {
        package_dir: PathBuf,
        report: PathBuf,
    },
    ScaleStress {
        org_news: PathBuf,
    },
    EditorWorkload {
        source: PathBuf,
        repository: Option<PathBuf>,
        startup: Option<PathBuf>,
        packages: Option<Box<PreparedPackageSet>>,
    },
    OrgJournal {
        startup: PathBuf,
        journal_directory: PathBuf,
        journal_date: String,
        external_journal: Option<ExternalJournalInput>,
        packages: Box<PreparedPackageSet>,
    },
    GuiStartup(scenarios::gui_startup::StartupProbe),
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
        let PreparedWorkload::OrgJournal {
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
        match &self.workload {
            PreparedWorkload::ImagePreview { images, .. } => {
                artifacts.extend(images.iter().map(|path| ArtifactFile {
                    kind: ArtifactKind::GeneratedImage,
                    path: relative_artifact_path(path),
                }));
            }
            PreparedWorkload::EditorWorkload {
                source, startup, ..
            } => {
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
            }
            PreparedWorkload::OrgJournal {
                startup,
                journal_directory,
                ..
            } => {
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
            PreparedWorkload::RustLspTyping {
                startup,
                source,
                replay,
                grammar_libraries,
                ..
            } => {
                for (kind, path) in [
                    (ArtifactKind::PackageStartup, startup),
                    (ArtifactKind::SourceFixture, source),
                    (ArtifactKind::LspReplay, replay),
                ] {
                    artifacts.push(ArtifactFile {
                        kind,
                        path: relative_artifact_path(path),
                    });
                }
                artifacts.extend(grammar_libraries.iter().map(|path| {
                    ArtifactFile {
                        kind: ArtifactKind::TreeSitterGrammar,
                        path: PathBuf::from("tree-sitter").join(
                            path.file_name()
                                .expect("copied grammar library has a file name"),
                        ),
                    }
                }));
            }
            PreparedWorkload::ScaleStress { org_news } => {
                artifacts.push(ArtifactFile {
                    kind: ArtifactKind::SourceFixture,
                    path: relative_artifact_path(org_news),
                });
            }
            PreparedWorkload::MxTab(_)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly
            | PreparedWorkload::BoundedSearch(_)
            | PreparedWorkload::ElispBenchmarks { .. }
            | PreparedWorkload::GuiStartup(_)
            | PreparedWorkload::NativeVideo { .. } => {}
        }
        artifacts
    }

    pub(super) fn add_workload_arguments(&self, command: &mut Command) {
        match &self.workload {
            PreparedWorkload::RustLspTyping { startup, .. }
            | PreparedWorkload::EditorWorkload {
                startup: Some(startup),
                ..
            }
            | PreparedWorkload::OrgJournal { startup, .. } => {
                command.arg("--load").arg(startup);
            }
            PreparedWorkload::EditorWorkload { startup: None, .. }
            | PreparedWorkload::MxTab(_)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly
            | PreparedWorkload::BoundedSearch(_)
            | PreparedWorkload::ElispBenchmarks { .. }
            | PreparedWorkload::ScaleStress { .. }
            | PreparedWorkload::GuiStartup(_)
            | PreparedWorkload::ImagePreview { .. }
            | PreparedWorkload::NativeVideo { .. } => {}
        }
        command.arg("--load").arg(&self.fixture);
    }

    pub(super) fn add_workload_environment(&self, command: &mut Command) {
        match &self.workload {
            PreparedWorkload::MxTab(MxTabMode::Steady) => {
                // Five warm-up completions: enough to cross the JIT and cache
                // warm-up the cold row's 5 timed calls otherwise absorb. The
                // fixture owns the semantics; this owns the decision.
                command.env("NEOMACS_PERF_WARMUP_COMPLETIONS", "5");
            }
            PreparedWorkload::BoundedSearch(settings) => {
                command
                    .env("NEOMACS_PERF_BUFFER_SIZE", settings.buffer_size.to_string())
                    .env("NEOMACS_PERF_EDIT", if settings.edit { "1" } else { "0" })
                    .env(
                        "NEOMACS_PERF_SEARCH",
                        if settings.search { "1" } else { "0" },
                    );
            }
            PreparedWorkload::ElispBenchmarks {
                package_dir,
                report,
            } => {
                command
                    .env("NEOMACS_PERF_ELB_DIR", package_dir)
                    .env("NEOMACS_PERF_ELB_REPORT", report);
            }
            PreparedWorkload::ScaleStress { org_news } => {
                command.env("NEOMACS_PERF_SCALE_ORG_NEWS", org_news);
            }
            PreparedWorkload::RustLspTyping {
                source,
                replay,
                grammar_directory,
                packages,
                ..
            } => {
                command
                    .envs(packages.process_environment())
                    .env("NEOMACS_PERF_SOURCE", source)
                    .env("NEOMACS_PERF_LSP_REPLAY", replay)
                    .env("NEOMACS_PERF_TREE_SITTER_DIR", grammar_directory);
            }
            PreparedWorkload::EditorWorkload {
                source,
                repository,
                packages,
                ..
            } => {
                command.env("NEOMACS_PERF_SOURCE", source);
                if let Some(repository) = repository {
                    command.env("NEOMACS_PERF_REPOSITORY", repository);
                }
                if let Some(packages) = packages {
                    command.envs(packages.process_environment());
                }
            }
            PreparedWorkload::OrgJournal {
                journal_directory,
                journal_date,
                packages,
                ..
            } => {
                command
                    .envs(packages.process_environment())
                    .env("NEOMACS_PERF_JOURNAL_DIR", journal_directory)
                    .env("NEOMACS_PERF_JOURNAL_DATE", journal_date);
            }
            PreparedWorkload::GuiStartup(probe) => probe.add_environment(command),
            PreparedWorkload::ImagePreview {
                image_directory,
                manifest,
                ..
            } => {
                command
                    .env("NEOMACS_PERF_IMAGE_DIR", image_directory)
                    .env("NEOMACS_PERF_IMAGE_MANIFEST", manifest);
            }
            PreparedWorkload::NativeVideo {
                video_file,
                display_environment,
                presentation_target,
                ..
            } => {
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
            PreparedWorkload::MxTab(MxTabMode::Cold)
            | PreparedWorkload::Scrolling
            | PreparedWorkload::FixtureOnly => {}
        }
    }
    /// Per-attempt launch preparation, run immediately before each spawn.
    pub(super) fn prepare_launch(&self, command: &mut Command) -> Result<(), String> {
        let PreparedWorkload::GuiStartup(probe) = &self.workload else {
            return Ok(());
        };
        probe.prepare_launch(command)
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
    match request.scenario.target() {
        ScenarioTarget::RustLsp(scale) => {
            scenarios::rust_lsp::prepare(workspace_root, request, scale, run_directory)
        }
        ScenarioTarget::MxTab(mode) => {
            scenarios::mx_tab::prepare(workspace_root, request, mode, run_directory)
        }
        ScenarioTarget::AuditHotPath(_) => {
            scenarios::audit_hot_path::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::Scrolling(scrolling) => {
            scenarios::scrolling::prepare(workspace_root, request, scrolling, run_directory)
        }
        ScenarioTarget::BoundedSearch(bounded) => {
            scenarios::bounded_search::prepare(workspace_root, request, bounded, run_directory)
        }
        ScenarioTarget::VmLoop(vm_loop) => {
            scenarios::vm_loop::prepare(workspace_root, request, vm_loop, run_directory)
        }
        ScenarioTarget::BuiltinCall(_) => {
            scenarios::builtin_call::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::SearchShape(_) => {
            scenarios::search_shape::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::RegexBuffer(_) => {
            scenarios::regex_buffer::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::GreenThread(variant) => {
            scenarios::green_thread::prepare(workspace_root, request, variant, run_directory)
        }
        ScenarioTarget::Bytecode => {
            scenarios::bytecode::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::ElispBenchmarks => {
            scenarios::elisp_benchmarks::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::ScaleStress(_) => {
            scenarios::scale_stress::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::EditorWorkload(workload) => {
            scenarios::editor_workload::prepare(workspace_root, request, workload, run_directory)
        }
        ScenarioTarget::OrgJournal(journal) => {
            scenarios::org_journal::prepare(workspace_root, request, journal, run_directory)
        }
        ScenarioTarget::GuiStartup => {
            scenarios::gui_startup::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::ImagePreview => {
            scenarios::image_preview::prepare(workspace_root, request, run_directory)
        }
        ScenarioTarget::SustainedNativeVideo => {
            scenarios::sustained_native_video::prepare(workspace_root, request, run_directory)
        }
    }
}
pub(super) enum ScenarioResult {
    RustLspTyping(RustLspScale, scenarios::rust_lsp::RustLspTypingResult),
    MxTabCompletion(scenarios::mx_tab::MxTabCompletionResult),
    MxTabCompletionSteady(scenarios::mx_tab::MxTabCompletionSteadyResult),
    Scrolling(ScrollingScenario, scenarios::scrolling::ScrollingResult),
    BytecodeCallLoop(scenarios::bytecode::BytecodeCallLoopResult),
    GreenThread(GreenThreadScenario, scenarios::green_thread::PingPongResult),
    VmLoop(SteadyVmLoop, scenarios::vm_loop::VmLoopResult),
    BuiltinCall(
        BuiltinCallScenario,
        scenarios::builtin_call::BuiltinCallResult,
    ),
    SearchShape(
        SearchShapeScenario,
        scenarios::search_shape::SearchShapeResult,
    ),
    RegexBuffer(
        RegexBufferScenario,
        scenarios::regex_buffer::RegexBufferResult,
    ),
    FirstHotLoop(
        FirstEntryLoop,
        scenarios::vm_loop::first_entry::FirstHotLoopResult,
    ),
    AuditHotPath(scenarios::audit_hot_path::AuditHotPathResult),
    BoundedSearch(
        BoundedSearchScenario,
        scenarios::bounded_search::BoundedSearchResult,
    ),
    ElispBenchmarks(scenarios::elisp_benchmarks::ElispBenchmarksResult),
    ScaleStress(
        ScaleStressScenario,
        scenarios::scale_stress::ScaleStressResult,
    ),
    EditorWorkload(
        EditorWorkloadScenario,
        scenarios::editor_workload::EditorWorkloadResult,
    ),
    OrgJournal(OrgJournalScenario, scenarios::org_journal::OrgJournalResult),
    GuiStartup(scenarios::gui_startup::GuiStartupResult),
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
    match scenario.target() {
        ScenarioTarget::AuditHotPath(_) => {
            serde_json::from_str(raw).map(ScenarioResult::AuditHotPath)
        }
        ScenarioTarget::RustLsp(scale) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::RustLspTyping(scale, result))
        }
        ScenarioTarget::MxTab(MxTabMode::Cold) => {
            serde_json::from_str(raw).map(ScenarioResult::MxTabCompletion)
        }
        ScenarioTarget::MxTab(MxTabMode::Steady) => {
            serde_json::from_str(raw).map(ScenarioResult::MxTabCompletionSteady)
        }
        ScenarioTarget::Scrolling(scrolling) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::Scrolling(scrolling, result))
        }
        ScenarioTarget::BoundedSearch(bounded) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::BoundedSearch(bounded, result))
        }
        ScenarioTarget::BuiltinCall(builtin) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::BuiltinCall(builtin, result))
        }
        ScenarioTarget::SearchShape(shape) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::SearchShape(shape, result))
        }
        ScenarioTarget::RegexBuffer(pass) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::RegexBuffer(pass, result))
        }
        ScenarioTarget::VmLoop(VmLoopScenario::FirstEntry(first_entry)) => {
            serde_json::from_str(raw)
                .map(|result| ScenarioResult::FirstHotLoop(first_entry, result))
        }
        ScenarioTarget::VmLoop(VmLoopScenario::Steady(steady)) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::VmLoop(steady, result))
        }
        ScenarioTarget::GreenThread(variant) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::GreenThread(variant, result))
        }
        ScenarioTarget::Bytecode => serde_json::from_str(raw).map(ScenarioResult::BytecodeCallLoop),
        ScenarioTarget::ElispBenchmarks => {
            serde_json::from_str(raw).map(ScenarioResult::ElispBenchmarks)
        }
        ScenarioTarget::ScaleStress(scenario) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::ScaleStress(scenario, result))
        }
        ScenarioTarget::EditorWorkload(workload) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::EditorWorkload(workload, result))
        }
        ScenarioTarget::OrgJournal(journal) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::OrgJournal(journal, result))
        }
        ScenarioTarget::GuiStartup => serde_json::from_str(raw).map(ScenarioResult::GuiStartup),
        ScenarioTarget::ImagePreview => serde_json::from_str(raw).map(ScenarioResult::ImagePreview),
        ScenarioTarget::SustainedNativeVideo => {
            serde_json::from_str(raw).map(ScenarioResult::SustainedNativeVideo)
        }
    }
}
pub(super) fn result_verdict(
    request: &RunRequest,
    result: &ScenarioResult,
    process_wall_us: u128,
) -> RunVerdict {
    let mismatches = match result {
        ScenarioResult::BuiltinCall(builtin, result) => {
            scenarios::builtin_call::validate(request, *builtin, result)
        }
        ScenarioResult::GreenThread(variant, result) => {
            scenarios::green_thread::validate(request, *variant, result)
        }
        ScenarioResult::SearchShape(shape, result) => {
            scenarios::search_shape::validate(request, *shape, result)
        }
        ScenarioResult::AuditHotPath(result) => {
            scenarios::audit_hot_path::validate(request, result)
        }
        ScenarioResult::RegexBuffer(pass, result) => {
            scenarios::regex_buffer::validate(request, *pass, result)
        }
        ScenarioResult::FirstHotLoop(first_entry, result) => {
            scenarios::vm_loop::first_entry::validate(request, *first_entry, result)
        }
        ScenarioResult::VmLoop(steady, result) => {
            scenarios::vm_loop::validate_vm_loop_result(request, *steady, result)
        }
        ScenarioResult::BoundedSearch(bounded, result) => {
            scenarios::bounded_search::validate_bounded_search_result(request, *bounded, result)
        }
        ScenarioResult::RustLspTyping(scale, result) => {
            scenarios::rust_lsp::validate_rust_lsp_typing_result(request, *scale, result)
        }
        ScenarioResult::MxTabCompletion(result) => {
            scenarios::mx_tab::validate_mx_tab_completion_result(request, result)
        }
        ScenarioResult::MxTabCompletionSteady(result) => {
            scenarios::mx_tab::validate_mx_tab_completion_steady_result(request, result)
        }
        ScenarioResult::Scrolling(scrolling, result) => {
            scenarios::scrolling::validate_scrolling_result(request, *scrolling, result)
        }
        ScenarioResult::BytecodeCallLoop(result) => {
            scenarios::bytecode::validate_bytecode_call_loop_result(request, result)
        }
        ScenarioResult::ElispBenchmarks(result) => {
            scenarios::elisp_benchmarks::validate_elisp_benchmarks_result(request, result)
        }
        ScenarioResult::ScaleStress(scenario, result) => {
            scenarios::scale_stress::validate_scale_stress_result(request, *scenario, result)
        }
        ScenarioResult::EditorWorkload(workload, result) => {
            scenarios::editor_workload::validate_editor_workload_result(request, *workload, result)
        }
        ScenarioResult::OrgJournal(journal, result) => {
            scenarios::org_journal::validate_org_journal_result(request, *journal, result)
        }
        ScenarioResult::GuiStartup(result) => scenarios::gui_startup::validate(request, result),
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
pub(super) fn valid_measurements(
    result: &ScenarioResult,
    wall_elapsed_us: u128,
) -> Vec<Measurement> {
    match result {
        ScenarioResult::BuiltinCall(_, result) => {
            scenarios::builtin_call::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::GreenThread(_, result) => {
            scenarios::green_thread::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::SearchShape(_, result) => {
            scenarios::search_shape::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::RegexBuffer(_, result) => {
            scenarios::regex_buffer::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::FirstHotLoop(_, result) => {
            scenarios::vm_loop::first_entry::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::VmLoop(_, result) => {
            scenarios::vm_loop::valid_vm_loop_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::AuditHotPath(result) => {
            scenarios::audit_hot_path::measurements(result, wall_elapsed_us)
        }
        ScenarioResult::BoundedSearch(_, result) => {
            scenarios::bounded_search::valid_bounded_search_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::RustLspTyping(_, result) => {
            scenarios::rust_lsp::valid_rust_lsp_typing_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::MxTabCompletion(result) => {
            scenarios::mx_tab::valid_mx_tab_completion_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::MxTabCompletionSteady(result) => {
            scenarios::mx_tab::valid_mx_tab_completion_steady_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::Scrolling(_, result) => {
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
        ScenarioResult::ScaleStress(_, result) => {
            scenarios::scale_stress::valid_scale_stress_measurements(result, wall_elapsed_us)
        }
        ScenarioResult::EditorWorkload(workload, result) => {
            scenarios::editor_workload::valid_editor_workload_measurements(
                *workload,
                result,
                wall_elapsed_us,
            )
        }
        ScenarioResult::OrgJournal(journal, result) => {
            scenarios::org_journal::valid_org_journal_measurements(
                *journal,
                result,
                wall_elapsed_us,
            )
        }
        ScenarioResult::GuiStartup(result) => {
            scenarios::gui_startup::measurements(result, wall_elapsed_us)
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
