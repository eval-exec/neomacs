//! CLI command dispatch built over `args` parsing and `render` formatting.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::{
    ComparisonRequest, ComparisonVerdict, PerfHarness, ProfileRequest, ProfileVerdict, RunRequest,
    SuiteRequest, SuiteVerdict, scenarios,
};

mod args;
mod list;
mod render;

pub use args::{PerfCliError, PerfCommand, parse_perf_command};
#[cfg(test)]
pub(crate) use list::ScenarioListLayout;
pub(crate) use list::{detect_scenario_list_layout, format_scenario_list_lines};
pub(crate) use render::{format_comparison_summary_lines, format_suite_row_summary};

fn resolve_run_editor(workspace_root: &Path, editor: Option<PathBuf>) -> PathBuf {
    editor.unwrap_or_else(|| workspace_root.join("target/release/neomacs"))
}

pub fn run_cli(
    workspace_root: impl AsRef<Path>,
    args: impl IntoIterator<Item = OsString>,
) -> Result<(), PerfCliError> {
    let workspace_root = workspace_root.as_ref();
    match parse_perf_command(args)? {
        PerfCommand::InputLatency { path, budget_us } => {
            let text = std::fs::read_to_string(&path).map_err(|error| PerfCliError::Usage {
                message: format!("{}: {error}", path.display()),
            })?;
            let report = crate::input_latency::report(&text, budget_us.get())
                .map_err(|message| PerfCliError::Usage { message })?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).expect("valid report")
            );
            Ok(())
        }
        PerfCommand::List => {
            for line in format_scenario_list_lines(scenarios(), detect_scenario_list_layout()) {
                println!("{line}");
            }
            Ok(())
        }
        PerfCommand::Help { rendered } => {
            print!("{rendered}");
            Ok(())
        }
        PerfCommand::Run {
            scenario,
            editor,
            editor_arguments,
            iterations,
            frontend,
            timeout,
            machine,
            counters,
            video_file,
            journal_file,
            execution_overrides,
        } => {
            let editor = resolve_run_editor(workspace_root, editor);
            let mut request = RunRequest::new(scenario, editor, iterations)
                .with_editor_arguments(editor_arguments)
                .with_timeout(timeout)
                .with_machine_policy(machine)
                .with_counters(counters)
                .with_video_file(video_file)
                .with_journal_file(journal_file)
                .with_execution_overrides(execution_overrides);
            if let Some(frontend) = frontend {
                request = request.with_frontend(frontend);
            }
            let report = PerfHarness::new(workspace_root).run(&request)?;
            println!("artifact = {}", report.artifact_path.display());
            if let Some(provenance) = report.artifact.host.provenance {
                println!("provenance = {provenance}");
            }
            if let Some(loadavg) = &report.artifact.host.loadavg {
                println!("loadavg  = {loadavg}");
            }
            if report.artifact.verdict.is_valid() {
                println!("verdict  = valid");
                Ok(())
            } else {
                Err(PerfCliError::RunRejected {
                    artifact: report.artifact_path,
                    reason: format!("{:?}", report.artifact.verdict),
                })
            }
        }
        PerfCommand::Compare {
            scenario,
            baseline_editor,
            candidate_editor,
            samples,
            iterations,
            frontend,
            timeout,
            machine,
            counters,
            gate_metric,
            video_file,
            journal_file,
            baseline_execution_overrides,
            candidate_execution_overrides,
        } => {
            let mut request = ComparisonRequest::new(
                scenario,
                baseline_editor,
                candidate_editor,
                samples,
                iterations,
            )
            .with_timeout(timeout)
            .with_machine_policy(machine)
            .with_counters(counters)
            .with_primary_metric(gate_metric.metric_for(scenario))
            .with_video_file(video_file)
            .with_journal_file(journal_file)
            .with_execution_overrides(baseline_execution_overrides, candidate_execution_overrides);
            if let Some(frontend) = frontend {
                request = request.with_frontend(frontend);
            }
            let report = PerfHarness::new(workspace_root).compare(&request)?;
            println!("comparison = {}", report.artifact_path.display());
            if let Some(provenance) = report.artifact.provenance {
                println!("provenance = {provenance}");
            }
            if let Some(loadavg) = &report.artifact.host_loadavg {
                println!("loadavg    = {loadavg}");
            }
            match &report.artifact.verdict {
                ComparisonVerdict::Valid {
                    summary,
                    context_metrics,
                } => {
                    for line in format_comparison_summary_lines(
                        summary,
                        context_metrics,
                        report.artifact.input.iterations.get(),
                    ) {
                        println!("{line}");
                    }
                    Ok(())
                }
                ComparisonVerdict::Rejected { reasons } => Err(PerfCliError::ComparisonRejected {
                    artifact: report.artifact_path,
                    reason: format!("{reasons:?}"),
                }),
            }
        }
        PerfCommand::Profile {
            scenario,
            profiler,
            scope,
            report_style,
            configuration,
            editor,
            iterations,
            frontend,
            timeout,
            machine,
            video_file,
            journal_file,
            execution_overrides,
        } => {
            let editor = editor.unwrap_or_else(|| workspace_root.join("target/profiling/neomacs"));
            let mut request = ProfileRequest::new(scenario, editor, iterations, profiler)
                .with_scope(scope)
                .with_report_style(report_style)
                .with_capture_configuration(configuration)
                .with_timeout(timeout)
                .with_machine_policy(machine)
                .with_video_file(video_file)
                .with_journal_file(journal_file)
                .with_execution_overrides(execution_overrides);
            if let Some(frontend) = frontend {
                request = request.with_frontend(frontend);
            }
            let report = PerfHarness::new(workspace_root).profile(&request)?;
            println!("profile = {}", report.artifact_path.display());
            match &report.artifact.verdict {
                ProfileVerdict::Captured {
                    perf_data_path,
                    hotspot_report_path,
                    sample_count,
                } => {
                    let directory = report
                        .artifact_path
                        .parent()
                        .expect("profile artifact has a parent directory");
                    println!("verdict = captured ({sample_count} sampled stacks)");
                    println!("data    = {}", directory.join(perf_data_path).display());
                    println!(
                        "report  = {}",
                        directory.join(hotspot_report_path).display()
                    );
                    println!("note    = instrumented timings are diagnostic, not comparable");
                    Ok(())
                }
                ProfileVerdict::CallgrindCaptured {
                    callgrind_data_path,
                    hotspot_report_path,
                    instruction_count,
                } => {
                    let directory = report
                        .artifact_path
                        .parent()
                        .expect("profile artifact has a parent directory");
                    println!("verdict = callgrind captured ({instruction_count} instructions)");
                    println!(
                        "data    = {}",
                        directory.join(callgrind_data_path).display()
                    );
                    println!(
                        "report  = {}",
                        directory.join(hotspot_report_path).display()
                    );
                    println!("note    = instruction counts are deterministic, not timings");
                    Ok(())
                }
                ProfileVerdict::Rejected { reason } => Err(PerfCliError::ProfileRejected {
                    artifact: report.artifact_path,
                    reason: format!("{reason:?}"),
                }),
            }
        }
        PerfCommand::Suite {
            suite,
            baseline_editor,
            candidate_editor,
            samples,
            timeout,
            machine,
            counters,
            previous_suite,
            baseline_manifest,
        } => {
            let request = SuiteRequest::new(suite, baseline_editor, candidate_editor, samples)
                .with_timeout(timeout)
                .with_machine_policy(machine)
                .with_counters(counters)
                .with_previous_suite(previous_suite)
                .with_baseline_manifest(baseline_manifest);
            let report = PerfHarness::new(workspace_root).suite(&request)?;
            println!("suite   = {}", report.artifact_path.display());
            if let Some(provenance) = report.artifact.provenance {
                println!("provenance = {provenance}");
            }
            if let Some(loadavg) = &report.artifact.host_loadavg {
                println!("loadavg = {loadavg}");
            }
            for row in &report.artifact.scenarios {
                println!("{}", format_suite_row_summary(row));
            }
            for skip in &report.artifact.skipped_drifts {
                println!(
                    "warning = drift check skipped for {}: {}",
                    skip.scenario, skip.reason
                );
            }
            match &report.artifact.verdict {
                SuiteVerdict::Passed => {
                    println!("verdict = passed");
                    Ok(())
                }
                SuiteVerdict::Regressed { regressions } => Err(PerfCliError::SuiteRejected {
                    artifact: report.artifact_path,
                    reason: format!("regressions: {regressions:?}"),
                }),
                SuiteVerdict::Drifted { drifts } => Err(PerfCliError::SuiteRejected {
                    artifact: report.artifact_path,
                    reason: format!(
                        "drifted against the previous suite (each row is inside \
                         its own budget; the movement is the accumulation): {drifts:?}"
                    ),
                }),
                SuiteVerdict::Rejected { scenarios } => Err(PerfCliError::SuiteRejected {
                    artifact: report.artifact_path,
                    reason: format!("rejected scenarios: {scenarios:?}"),
                }),
            }
        }
    }
}

#[cfg(test)]
#[path = "cli/tests/cli_test.rs"]
mod tests;
