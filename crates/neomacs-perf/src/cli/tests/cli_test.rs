use std::ffi::OsString;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::time::Duration;

use crate::{
    ComparisonSampleCount, CounterScope, Frontend, MachinePolicy, NativeProfiler, PerfCallGraph,
    PerfCaptureConfiguration, PerfCommand, PerfSamplingEvent, PerfSamplingRate, ProfileReportStyle,
    ProfileScope, ScenarioId, SuiteId, parse_perf_command,
};

fn parse(args: &[&str]) -> Result<PerfCommand, crate::PerfCliError> {
    parse_perf_command(args.iter().map(OsString::from))
}

#[test]
fn green_ping_pong_reports_parse_explicit_whole_process_runs() {
    for (name, expected) in [
        (
            "green-thread-yield-ping-pong",
            ScenarioId::GreenThreadYieldPingPong,
        ),
        (
            "green-thread-mutex-handoff-ping-pong",
            ScenarioId::GreenThreadMutexHandoffPingPong,
        ),
    ] {
        let command = parse(&[
            "run",
            name,
            "--iterations",
            "200000",
            "--frontend",
            "batch",
            "--hardware-counters",
            "--counter-scope",
            "whole-process",
            "--cpu",
            "6",
            "--allow-local",
        ])
        .expect("explicit report run");
        let PerfCommand::Run {
            scenario,
            iterations,
            frontend,
            counters,
            machine,
            ..
        } = command
        else {
            panic!("run command changed kind");
        };
        assert_eq!(scenario, expected);
        assert_eq!(iterations.get(), 200_000);
        assert_eq!(frontend, Some(Frontend::Batch));
        assert_eq!(counters, Some(CounterScope::WholeProcess));
        assert_eq!(machine.cpu, Some(6));
        assert!(machine.allow_local);
    }
}

#[test]
fn run_command_parses_into_a_typed_workload_request() {
    assert_eq!(
        parse(&[
            "run",
            "rust-lsp-typing",
            "--editor",
            "target/profiling/neomacs",
            "--iterations",
            "25",
            "--frontend",
            "gui",
            "--timeout-secs",
            "90",
            "--cpu",
            "3",
            "--require-governor",
            "performance",
            "--hardware-counters",
            "--counter-scope",
            "whole-process",
        ])
        .expect("parse valid run command"),
        PerfCommand::Run {
            scenario: ScenarioId::RustLspTyping,
            editor: Some(PathBuf::from("target/profiling/neomacs")),
            editor_arguments: Vec::new(),
            iterations: NonZeroU32::new(25).expect("non-zero literal"),
            frontend: Some(Frontend::Gui {
                width: 1200,
                height: 800,
            }),
            timeout: Duration::from_secs(90),
            machine: MachinePolicy {
                cpu: Some(3),
                required_governor: Some("performance".to_string()),
                allow_local: false,
            },
            counters: Some(CounterScope::WholeProcess),
            video_file: None,
            journal_file: None,
            execution_overrides: crate::ExecutionOverrides::default(),
        }
    );
}

#[test]
fn run_command_rejects_zero_iterations_before_launch() {
    let error = parse(&["run", "rust-lsp-typing", "--iterations", "0"])
        .expect_err("zero iterations must fail");
    assert!(error.to_string().contains("non-zero type"));
}

#[test]
fn workload_defaults_come_from_the_typed_scenario_spec() {
    let PerfCommand::Run {
        scenario,
        iterations,
        frontend,
        ..
    } = parse(&["run", "mx-tab-completion"]).expect("parse M-x TAB workload")
    else {
        panic!("run command must remain typed")
    };
    assert_eq!(scenario, ScenarioId::MxTabCompletion);
    assert_eq!(iterations, NonZeroU32::new(5).expect("non-zero literal"));
    assert_eq!(frontend, None);
}

#[test]
fn sustained_native_video_parses_its_required_input_asset() {
    let PerfCommand::Run {
        scenario,
        iterations,
        frontend,
        video_file,
        ..
    } = parse(&[
        "run",
        "sustained-native-video",
        "--video-file",
        "target/perf-inputs/4k60.mp4",
    ])
    .expect("parse native-video workload")
    else {
        panic!("run command must remain typed")
    };
    assert_eq!(scenario, ScenarioId::SustainedNativeVideo);
    assert_eq!(iterations, NonZeroU32::new(300).expect("non-zero literal"));
    assert_eq!(frontend, None);
    assert_eq!(
        video_file,
        Some(PathBuf::from("target/perf-inputs/4k60.mp4"))
    );
}

#[test]
fn compare_command_requires_two_editors_and_parses_repetition_controls() {
    assert_eq!(
        parse(&[
            "compare",
            "rust-lsp-typing",
            "--baseline-editor",
            "target/release/neomacs",
            "--candidate-editor",
            "target/release-pgo/neomacs",
            "--samples",
            "7",
            "--iterations",
            "20",
            "--frontend",
            "tui",
            "--timeout-secs",
            "180",
        ])
        .expect("parse valid compare command"),
        PerfCommand::Compare {
            scenario: ScenarioId::RustLspTyping,
            baseline_editor: PathBuf::from("target/release/neomacs"),
            candidate_editor: PathBuf::from("target/release-pgo/neomacs"),
            samples: ComparisonSampleCount::new(7).expect("valid sample count"),
            iterations: NonZeroU32::new(20).expect("non-zero literal"),
            frontend: Some(Frontend::Tui {
                rows: 40,
                columns: 120,
            }),
            timeout: Duration::from_secs(180),
            machine: MachinePolicy::default(),
            counters: None,
            gate_metric: crate::SuiteGateMetric::ScenarioPrimary,
            video_file: None,
            journal_file: None,
            baseline_execution_overrides: crate::ExecutionOverrides::default(),
            candidate_execution_overrides: crate::ExecutionOverrides::default(),
        }
    );
}

#[test]
fn compare_command_rejects_a_missing_candidate_before_launch() {
    let error = parse(&[
        "compare",
        "rust-lsp-typing",
        "--baseline-editor",
        "target/release/neomacs",
    ])
    .expect_err("both editor identities are required");
    assert!(error.to_string().contains("--candidate-editor"));
    assert!(error.to_string().contains("required arguments"));
}

#[test]
fn compare_command_rejects_fewer_than_three_samples_per_side() {
    let error = parse(&[
        "compare",
        "rust-lsp-typing",
        "--baseline-editor",
        "target/release/neomacs",
        "--candidate-editor",
        "target/release-pgo/neomacs",
        "--samples",
        "2",
    ])
    .expect_err("two samples cannot characterize run-to-run dispersion");
    assert!(
        error
            .to_string()
            .contains("comparison sample count must be at least 3")
    );
}

#[test]
fn profile_command_selects_native_sampling_without_becoming_a_comparison() {
    assert_eq!(
        parse(&[
            "profile",
            "rust-lsp-typing",
            "--profiler",
            "perf",
            "--editor",
            "target/profiling/neomacs",
            "--iterations",
            "40",
            "--frontend",
            "tui",
            "--timeout-secs",
            "180",
        ])
        .expect("parse native profile command"),
        PerfCommand::Profile {
            scenario: ScenarioId::RustLspTyping,
            profiler: NativeProfiler::Perf,
            scope: ProfileScope::EditLoop,
            report_style: ProfileReportStyle::CallGraph,
            configuration: PerfCaptureConfiguration::standard(),
            editor: Some(PathBuf::from("target/profiling/neomacs")),
            iterations: NonZeroU32::new(40).expect("non-zero literal"),
            frontend: Some(Frontend::Tui {
                rows: 40,
                columns: 120,
            }),
            timeout: Duration::from_secs(180),
            machine: MachinePolicy::default(),
            video_file: None,
            journal_file: None,
            execution_overrides: crate::ExecutionOverrides::default(),
        }
    );

    let PerfCommand::Profile { scope, .. } =
        parse(&["profile", "rust-lsp-typing", "--scope", "whole-process"])
            .expect("parse explicit whole-process profile")
    else {
        panic!("profile command must remain typed")
    };
    assert_eq!(scope, ProfileScope::WholeProcess);
}

#[test]
fn profile_command_selects_self_time_and_rejects_unknown_report_styles() {
    let PerfCommand::Profile {
        report_style,
        scope,
        profiler,
        ..
    } = parse(&[
        "profile",
        "bounded-search-no-edit",
        "--report-style",
        "self-time",
    ])
    .expect("parse self-time profile")
    else {
        panic!("profile command must remain typed")
    };
    assert_eq!(report_style, ProfileReportStyle::SelfTime);
    assert_eq!(scope, ProfileScope::EditLoop);
    assert_eq!(profiler, NativeProfiler::Perf);
    assert!(
        parse(&[
            "profile",
            "bounded-search-no-edit",
            "--report-style",
            "unknown",
        ])
        .is_err()
    );
}

#[test]
fn list_and_help_are_explicit_commands() {
    assert_eq!(parse(&["list"]).expect("parse list"), PerfCommand::List);
    let PerfCommand::Help { rendered } = parse(&["--help"]).expect("parse root help") else {
        panic!("--help must produce rendered help")
    };
    assert!(rendered.contains("Usage: cargo xtask perf <COMMAND>"));

    let PerfCommand::Help { rendered } = parse(&["profile", "--help"]).expect("parse profile help")
    else {
        panic!("profile --help must produce rendered help")
    };
    assert!(rendered.contains("Usage: cargo xtask perf profile [OPTIONS] <SCENARIO>"));
    assert!(rendered.contains("--profiler <PROFILER>"));
    assert!(rendered.contains("--scope <SCOPE>"));
    assert!(rendered.contains("--report-style <REPORT_STYLE>"));
}

#[test]
fn suite_command_parses_regression_and_history_controls() {
    assert_eq!(
        parse(&[
            "suite",
            "standard",
            "--baseline-editor",
            "reference/gnu-emacs",
            "--candidate-editor",
            "target/release/neomacs",
            "--samples",
            "9",
            "--cpu",
            "4",
            "--require-governor",
            "performance",
            "--hardware-counters",
            "--previous-suite",
            "tmp/perf-suites/previous/suite.json",
        ])
        .expect("parse standard suite"),
        PerfCommand::Suite {
            suite: SuiteId::Standard,
            baseline_editor: PathBuf::from("reference/gnu-emacs"),
            candidate_editor: PathBuf::from("target/release/neomacs"),
            samples: ComparisonSampleCount::new(9).expect("valid sample count"),
            timeout: Duration::from_secs(300),
            machine: MachinePolicy {
                cpu: Some(4),
                required_governor: Some("performance".to_string()),
                allow_local: false,
            },
            counters: Some(CounterScope::EditLoop),
            previous_suite: Some(PathBuf::from("tmp/perf-suites/previous/suite.json")),
            baseline_manifest: None,
        }
    );
}

#[test]
fn suite_command_parses_org_editing_guard_with_baseline_manifest() {
    assert_eq!(
        parse(&[
            "suite",
            "org-editing-guard",
            "--baseline-editor",
            "/opt/neomacs-perf/v0.0.21/bin/neomacs",
            "--baseline-manifest",
            ".github/perf-baselines/v0.0.21.json",
            "--candidate-editor",
            "target/release/neomacs",
            "--samples",
            "9",
            "--cpu",
            "0",
            "--require-governor",
            "performance",
            "--hardware-counters",
            "--counter-scope",
            "edit-loop",
        ])
        .expect("parse org-editing-guard suite"),
        PerfCommand::Suite {
            suite: SuiteId::OrgEditingGuard,
            baseline_editor: PathBuf::from("/opt/neomacs-perf/v0.0.21/bin/neomacs"),
            candidate_editor: PathBuf::from("target/release/neomacs"),
            samples: ComparisonSampleCount::new(9).expect("valid sample count"),
            timeout: Duration::from_secs(300),
            machine: MachinePolicy {
                cpu: Some(0),
                required_governor: Some("performance".to_string()),
                allow_local: false,
            },
            counters: Some(CounterScope::EditLoop),
            previous_suite: None,
            baseline_manifest: Some(PathBuf::from(".github/perf-baselines/v0.0.21.json")),
        }
    );
}

#[test]
fn suite_command_parses_scrolling_long_lines_guard() {
    assert_eq!(
        parse(&[
            "suite",
            "scrolling-long-lines-guard",
            "--baseline-editor",
            "/tmp/baseline/emacs",
            "--candidate-editor",
            "target/release/neomacs",
            "--samples",
            "5",
            "--allow-local",
            "--hardware-counters",
            "--counter-scope",
            "edit-loop",
        ])
        .expect("parse scrolling-long-lines-guard suite"),
        PerfCommand::Suite {
            suite: SuiteId::ScrollingLongLinesGuard,
            baseline_editor: PathBuf::from("/tmp/baseline/emacs"),
            candidate_editor: PathBuf::from("target/release/neomacs"),
            samples: ComparisonSampleCount::new(5).expect("valid sample count"),
            timeout: Duration::from_secs(300),
            machine: MachinePolicy {
                cpu: None,
                required_governor: None,
                allow_local: true,
            },
            counters: Some(CounterScope::EditLoop),
            previous_suite: None,
            baseline_manifest: None,
        }
    );

    let PerfCommand::Compare { machine, .. } = parse(&[
        "compare",
        "scrolling-long-lines",
        "--baseline-editor",
        "/tmp/baseline/emacs",
        "--candidate-editor",
        "target/release/neomacs",
        "--allow-local",
    ])
    .expect("parse compare scrolling-long-lines with --allow-local") else {
        panic!("expected compare command");
    };
    assert!(machine.allow_local);

    let PerfCommand::Suite { suite, .. } = parse(&[
        "suite",
        "scrolling-long-lines-jitlock-guard",
        "--baseline-editor",
        "/tmp/baseline/emacs",
        "--candidate-editor",
        "target/release/neomacs",
        "--samples",
        "3",
        "--allow-local",
        "--hardware-counters",
        "--counter-scope",
        "edit-loop",
    ])
    .expect("parse scrolling-long-lines-jitlock-guard suite") else {
        panic!("expected suite command");
    };
    assert_eq!(suite, SuiteId::ScrollingLongLinesJitlockGuard);

    let PerfCommand::Compare { scenario, .. } = parse(&[
        "compare",
        "scrolling-long-lines-jitlock",
        "--baseline-editor",
        "/tmp/baseline/emacs",
        "--candidate-editor",
        "target/release/neomacs",
        "--allow-local",
    ])
    .expect("parse compare scrolling-long-lines-jitlock with --allow-local") else {
        panic!("expected compare command");
    };
    assert_eq!(scenario, ScenarioId::ScrollingLongLinesJitlock);
}

#[test]
fn comparison_execution_flags_distinguish_inherit_unset_and_zero() {
    let PerfCommand::Compare {
        baseline_execution_overrides,
        candidate_execution_overrides,
        ..
    } = parse(&[
        "compare",
        "first-hot-loop",
        "--baseline-editor",
        "editor",
        "--candidate-editor",
        "editor",
        "--baseline-env",
        "NEOVM_JIT_OSR",
        "--candidate-env",
        "NEOVM_JIT_LOOP_HEAT=0",
    ])
    .unwrap()
    else {
        panic!("expected compare");
    };
    assert_eq!(
        serde_json::to_value(baseline_execution_overrides).unwrap(),
        serde_json::json!(["NEOVM_JIT_OSR"])
    );
    assert_eq!(
        serde_json::to_value(candidate_execution_overrides).unwrap(),
        serde_json::json!(["NEOVM_JIT_LOOP_HEAT=0"])
    );
    for command in ["run", "profile"] {
        assert!(parse(&[command, "first-hot-loop", "--env", "NEOVM_JIT_OSR=off"]).is_ok());
        assert!(
            parse(&[
                command,
                "first-hot-loop",
                "--env",
                "NEOVM_JIT_OSR=off",
                "--env",
                "NEOVM_JIT_OSR"
            ])
            .is_err()
        );
    }
    for setting in ["PATH=x", "NEOVM_JIT_THRESHOLD=0", "NEOVM_JIT=maybe"] {
        assert!(
            parse(&[
                "compare",
                "first-hot-loop",
                "--baseline-editor",
                "editor",
                "--candidate-editor",
                "editor",
                "--candidate-env",
                setting
            ])
            .is_err()
        );
    }
    assert!(
        parse(&[
            "compare",
            "first-hot-loop",
            "--baseline-editor",
            "editor",
            "--candidate-editor",
            "editor",
            "--baseline-env",
            "NEOVM_JIT=0",
            "--baseline-env",
            "NEOVM_JIT=1"
        ])
        .is_err()
    );
}

#[test]
fn counter_scope_accepts_the_main_thread_scopes() {
    for (text, scope) in [
        ("edit-loop-main-thread", CounterScope::EditLoopMainThread),
        (
            "whole-process-main-thread",
            CounterScope::WholeProcessMainThread,
        ),
    ] {
        let PerfCommand::Run { counters, .. } = parse(&[
            "run",
            "rust-lsp-typing",
            "--hardware-counters",
            "--counter-scope",
            text,
        ])
        .expect("parse main-thread counter scope") else {
            panic!("run command must remain typed")
        };
        assert_eq!(counters, Some(scope), "{text}");
    }
}

#[test]
fn profile_command_selects_instruction_period_and_lbr_without_changing_defaults() {
    for (name, event) in [
        ("instructions", PerfSamplingEvent::UserInstructions),
        ("core-instructions", PerfSamplingEvent::UserCoreInstructions),
    ] {
        let PerfCommand::Profile {
            configuration,
            scope,
            ..
        } = parse(&[
            "profile",
            "scrolling",
            "--sampling-event",
            name,
            "--sample-period",
            "4000000",
            "--call-graph",
            "lbr",
        ])
        .expect("parse instruction profile")
        else {
            panic!("typed profile")
        };
        assert_eq!(
            configuration,
            PerfCaptureConfiguration {
                event,
                sampling: PerfSamplingRate::Period {
                    sample_period: std::num::NonZeroU64::new(4_000_000).unwrap()
                },
                call_graph: PerfCallGraph::Lbr,
            }
        );
        assert_eq!(scope, ProfileScope::EditLoop);
    }
    let PerfCommand::Profile { configuration, .. } =
        parse(&["profile", "scrolling", "--sampling-event", "instructions"])
            .expect("default instruction period")
    else {
        panic!("typed profile")
    };
    assert!(
        matches!(configuration.sampling, PerfSamplingRate::Period { sample_period } if sample_period.get() == 4_000_000)
    );
    assert_eq!(
        configuration.call_graph,
        PerfCaptureConfiguration::standard().call_graph
    );
    let PerfCommand::Profile { configuration, .. } =
        parse(&["profile", "scrolling", "--sample-frequency", "77"]).expect("custom frequency")
    else {
        panic!("typed profile")
    };
    assert!(
        matches!(configuration.sampling, PerfSamplingRate::Frequency { frequency_hz } if frequency_hz.get() == 77)
    );
}

#[test]
fn profile_command_rejects_zero_and_conflicting_sample_rates() {
    for arguments in [
        vec!["profile", "scrolling", "--sample-period", "0"],
        vec!["profile", "scrolling", "--sample-frequency", "0"],
        vec![
            "profile",
            "scrolling",
            "--sample-frequency",
            "999",
            "--sample-period",
            "4000000",
        ],
        vec!["profile", "scrolling", "--sampling-event", "unknown"],
        vec!["profile", "scrolling", "--call-graph", "unknown"],
    ] {
        assert!(parse(&arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn editor_arguments_are_repeatable_verbatim_and_separate_from_driver_options() {
    let PerfCommand::Run {
        editor_arguments,
        execution_overrides,
        editor,
        iterations,
        machine,
        ..
    } = parse(&[
        "run",
        "sustained-editing",
        "--iterations",
        "17",
        "--editor-arg=--rows-query-admission=exact-proven",
        "--editor-arg=--eval",
        "--editor-arg=space = unicode λ; $(literal)",
        "--editor-arg=--iterations=999",
        "--editor-arg=--editor=/literal/path with spaces",
    ])
    .expect("parse explicit literal editor argv")
    else {
        panic!("run command must remain typed");
    };
    assert_eq!(
        editor_arguments,
        vec![
            "--rows-query-admission=exact-proven",
            "--eval",
            "space = unicode λ; $(literal)",
            "--iterations=999",
            "--editor=/literal/path with spaces",
        ]
    );
    assert_eq!(iterations, NonZeroU32::new(17).unwrap());
    assert_eq!(editor, None);
    assert_eq!(machine, MachinePolicy::default());
    assert_eq!(execution_overrides, crate::ExecutionOverrides::default());
}

#[test]
fn editor_arguments_require_equals_to_avoid_consuming_driver_arguments() {
    for arguments in [
        vec!["run", "sustained-editing", "--editor-arg"],
        vec![
            "run",
            "sustained-editing",
            "--editor-arg",
            "--iterations=17",
        ],
    ] {
        assert!(parse(&arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn editor_arguments_are_run_only_until_comparison_transport_is_explicit() {
    let mut arguments = vec![
        "compare",
        "sustained-editing",
        "--baseline-editor",
        "baseline",
        "--candidate-editor",
        "candidate",
    ];
    assert!(parse(&arguments).is_ok());
    arguments.push("--editor-arg=--rows-query-admission=exact-proven");
    assert!(parse(&arguments).is_err());
}

#[test]
fn compare_command_supports_instruction_gate_metric_and_requires_hardware_counters() {
    let err = parse(&[
        "compare",
        "org-editing",
        "--baseline-editor",
        "base",
        "--candidate-editor",
        "cand",
        "--gate-metric",
        "instructions",
    ])
    .expect_err("--gate-metric instructions without --hardware-counters must fail");
    assert!(
        err.to_string().contains("--hardware-counters"),
        "expected --hardware-counters error, got {err}"
    );

    let PerfCommand::Compare {
        gate_metric,
        counters,
        ..
    } = parse(&[
        "compare",
        "org-editing",
        "--baseline-editor",
        "base",
        "--candidate-editor",
        "cand",
        "--hardware-counters",
        "--gate-metric",
        "instructions",
    ])
    .expect("parse instruction-gated compare")
    else {
        panic!("expected compare");
    };
    assert_eq!(gate_metric, crate::SuiteGateMetric::Instructions);
    assert_eq!(counters, Some(CounterScope::EditLoop));

    // Startup defaults to WholeProcess when --counter-scope is omitted.
    let PerfCommand::Compare {
        gate_metric: startup_gate,
        counters: startup_counters,
        ..
    } = parse(&[
        "compare",
        "startup",
        "--baseline-editor",
        "base",
        "--candidate-editor",
        "cand",
        "--hardware-counters",
        "--gate-metric",
        "instructions",
    ])
    .expect("parse instruction-gated startup compare")
    else {
        panic!("expected compare");
    };
    assert_eq!(startup_gate, crate::SuiteGateMetric::Instructions);
    assert_eq!(startup_counters, Some(CounterScope::WholeProcess));
}

#[test]
fn cli_formatting_preserves_small_mad_precision_and_non_convertible_label() {
    let small_summary = crate::ComparisonMetricSummary {
        metric: crate::MetricName::PerBytecodeCallCpuTime,
        unit: crate::MetricUnit::MicrosecondsPerBytecodeCall,
        baseline_samples: vec![0.019, 0.0192, 0.0194],
        candidate_samples: vec![0.020, 0.0203, 0.0206],
        paired_samples: vec![],
        baseline_median: 0.0192,
        candidate_median: 0.0203,
        baseline_median_absolute_deviation: 0.0002,
        candidate_median_absolute_deviation: 0.0003,
        candidate_to_baseline_ratio: 0.0203 / 0.0192,
        percent_change: ((0.0203 / 0.0192) - 1.0) * 100.0,
    };
    let lines = super::format_comparison_summary_lines(&small_summary, &[], 20_000_000);
    assert!(
        lines[1].contains("0.019200 ± 0.000200 MAD"),
        "small-scale MAD must not round to 0.000: {}",
        lines[1]
    );

    let latency_row = crate::SuiteScenarioResult {
        scenario: ScenarioId::GuiInputLatency,
        maximum_regression_percent: 0.0,
        maximum_drift_percent: None,
        gate_metric: crate::SuiteGateMetric::NonGatingReport,
        non_convertible_reason: Some(crate::NonConvertibleTimingReason::InputToRedisplayLatency),
        iterations: Some(1000),
        percent_change: Some(23.51),
        gate_summary: Some(crate::ComparisonMetricSummary {
            metric: crate::MetricName::P99InputToRedisplayLatency,
            unit: crate::MetricUnit::Microseconds,
            baseline_samples: vec![1000.0, 1500.0, 1744.0],
            candidate_samples: vec![1200.0, 2154.0, 2341.0],
            paired_samples: vec![],
            baseline_median: 1744.0,
            candidate_median: 2154.0,
            baseline_median_absolute_deviation: 439.0,
            candidate_median_absolute_deviation: 686.0,
            candidate_to_baseline_ratio: 2154.0 / 1744.0,
            percent_change: 23.51,
        }),
        context_metrics: vec![],
        comparison_artifact: PathBuf::from("gui-input-latency/comparison.json"),
    };
    let line = super::format_suite_row_summary(&latency_row);
    assert!(
        line.contains("REPORT [non-gating: input-to-redisplay-latency]"),
        "non-gating report row stdout must display REPORT label: {line}"
    );
    assert!(
        line.contains("span=134.1%"),
        "non-gating report row stdout must print sample span: {line}"
    );
}

#[test]
fn run_defaults_to_shipping_dist_and_preserves_explicit_editors() {
    let root = std::path::Path::new("/workspace");
    assert_eq!(
        super::resolve_run_editor(root, None),
        root.join("target/release/neomacs")
    );
    let explicit = PathBuf::from("/immutable/historical-release/neomacs");
    assert_eq!(
        super::resolve_run_editor(root, Some(explicit.clone())),
        explicit
    );
}

#[test]
fn scenario_list_single_line_aligns_descriptions_to_longest_id() {
    let all = crate::scenarios();
    let lines = super::format_scenario_list_lines(all, super::ScenarioListLayout::SingleLine);
    assert_eq!(lines.len(), all.len());

    let expected_indent = all
        .iter()
        .map(|spec| spec.id.as_str().chars().count())
        .max()
        .unwrap()
        + 2;

    for (spec, line) in all.iter().zip(lines.iter()) {
        assert!(
            !line.contains('\t'),
            "list row must use space alignment: {line}"
        );
        assert_eq!(line.trim_end(), line, "no trailing whitespace: {line:?}");
        let (prefix, description) = line.split_at(expected_indent);
        assert_eq!(prefix.trim_end(), spec.id.as_str());
        assert!(
            prefix.ends_with("  "),
            "at least two-space gutter before description: {line:?}"
        );
        assert_eq!(description, spec.description.trim());
    }
}

#[test]
fn scenario_list_wrapped_indents_continuations_and_preserves_words() {
    let all = crate::scenarios();
    let columns = std::num::NonZeroUsize::new(100).unwrap();
    let lines =
        super::format_scenario_list_lines(all, super::ScenarioListLayout::Wrapped { columns });
    assert!(
        lines.len() > all.len(),
        "100-column layout should wrap long scenario descriptions"
    );

    let expected_indent = all
        .iter()
        .map(|spec| spec.id.as_str().chars().count())
        .max()
        .unwrap()
        + 2;
    let hanging = " ".repeat(expected_indent);

    let mut row_starts = 0usize;
    let mut reconstructed: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in &lines {
        assert_eq!(line.trim_end(), line, "no trailing whitespace: {line:?}");
        if let Some(continuation) = line.strip_prefix(&hanging) {
            assert!(
                !continuation.starts_with(' '),
                "continuation must align directly at description column: {line:?}"
            );
            reconstructed
                .last_mut()
                .expect("continuation must follow a scenario row")
                .1
                .extend(continuation.split_whitespace());
        } else {
            row_starts += 1;
            let (prefix, first_desc) = line.split_at(expected_indent);
            assert!(
                prefix.ends_with("  "),
                "row must keep two-space gutter: {line:?}"
            );
            reconstructed.push((prefix.trim_end(), first_desc.split_whitespace().collect()));
        }
        // Lines whose description chunk contains multiple words must fit in `columns`.
        let desc_part = &line[expected_indent..];
        if desc_part.contains(' ') {
            assert!(
                line.chars().count() <= columns.get(),
                "wrapped line exceeded {columns} columns ({} chars): {line}",
                line.chars().count()
            );
        }
    }

    assert_eq!(row_starts, all.len());
    for (spec, (id, words)) in all.iter().zip(reconstructed.iter()) {
        assert_eq!(*id, spec.id.as_str());
        let expected_words: Vec<&str> = spec.description.split_whitespace().collect();
        assert_eq!(*words, expected_words);
    }

    // Very narrow terminals clamp to the minimum description width without panicking.
    let narrow = super::format_scenario_list_lines(
        all,
        super::ScenarioListLayout::Wrapped {
            columns: std::num::NonZeroUsize::new(20).unwrap(),
        },
    );
    assert!(narrow.len() > all.len());
}
