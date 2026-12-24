//! Family-level scenario dispatch and result parsing, validation, and
//! measurement extraction.

use std::path::Path;

use crate::catalog::{
    AuditHotPathScenario, BoundedSearchScenario, BuiltinCallScenario, EditorWorkloadScenario,
    FirstEntryLoop, GreenThreadScenario, MxTabMode, OrgJournalScenario, RegexBufferScenario,
    RustLspScale, ScaleStressScenario, ScenarioTarget, ScrollingScenario, SearchShapeScenario,
    SteadyVmLoop, VmLoopScenario,
};
use crate::native_video::NativeVideoExecutionIdentity;
use crate::{Measurement, RunVerdict, ScenarioId};

use super::RunRequest;
use super::font_cache::SandboxFontCache;
use super::prepared::PreparedScenario;
use super::scenarios;

/// Prepare the request's scenario, then seed its sandbox's font cache: every
/// family's run starts from the host's fontconfig cache
/// ([`super::font_cache`]).
pub(super) fn prepare_scenario(
    workspace_root: &Path,
    request: &RunRequest,
    run_directory: &Path,
) -> Result<(PreparedScenario, SandboxFontCache), String> {
    let prepared = prepare_family(workspace_root, request, run_directory)?;
    let font_cache = SandboxFontCache::seed(&prepared.sandbox, run_directory)?;
    Ok((prepared, font_cache))
}

fn prepare_family(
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
    AuditHotPath(
        AuditHotPathScenario,
        scenarios::audit_hot_path::AuditHotPathResult,
    ),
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
        ScenarioTarget::AuditHotPath(scenario) => {
            serde_json::from_str(raw).map(|result| ScenarioResult::AuditHotPath(scenario, result))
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
        ScenarioResult::AuditHotPath(scenario, result) => {
            scenarios::audit_hot_path::validate(request, *scenario, result)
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
        ScenarioResult::AuditHotPath(_, result) => {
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
