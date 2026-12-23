use std::str::FromStr;

use std::num::NonZeroU32;

use strum::EnumCount;

use crate::{CrossEditorParityMetric, Frontend, MetricName, ScenarioId, scenario, scenarios};

/// Extract one complete balanced Elisp parenthesized form starting at `marker`.
///
/// Avoids fixed byte-offset slices (which can split mid-character or drift out
/// of bounds as the fixture evolves).
fn elisp_form_at<'a>(source: &'a str, marker: &str) -> &'a str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("expected Elisp form starting with `{marker}`"));
    let mut depth = 0usize;
    let mut in_string = false;
    let mut in_comment = false;
    let mut escaped = false;
    for (offset, ch) in source[start..].char_indices() {
        if in_comment {
            if ch == '\n' {
                in_comment = false;
            }
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            ';' => in_comment = true,
            '"' => in_string = true,
            '?' => {
                // Skip simple character-literal escapes such as `?\(` or `?"`.
                if source[start + offset + 1..].starts_with('\\') {
                    escaped = true;
                }
            }
            '(' => {
                if escaped {
                    escaped = false;
                } else {
                    depth += 1;
                }
            }
            ')' => {
                if escaped {
                    escaped = false;
                } else {
                    depth = depth
                        .checked_sub(1)
                        .expect("unbalanced closing parenthesis in Elisp fixture");
                    if depth == 0 {
                        return &source[start..start + offset + ch.len_utf8()];
                    }
                }
            }
            _ => {
                escaped = false;
            }
        }
    }
    panic!("unterminated Elisp form starting with `{marker}`");
}

#[test]
fn green_ping_pong_variants_are_explicit_batch_reports_outside_the_standard_suite() {
    for (id, name) in [
        (
            ScenarioId::GreenThreadYieldPingPong,
            "green-thread-yield-ping-pong",
        ),
        (
            ScenarioId::GreenThreadMutexHandoffPingPong,
            "green-thread-mutex-handoff-ping-pong",
        ),
    ] {
        assert_eq!(ScenarioId::from_str(name), Ok(id));
        assert_eq!(id.to_string(), name);
        assert_eq!(serde_json::to_value(id).unwrap(), name);
        let spec = scenario(id);
        assert_eq!(spec.id, id);
        assert_eq!(spec.default_frontend, Frontend::Batch);
        assert_eq!(spec.default_iterations.get(), 200_000);
        assert_eq!(spec.primary_metric, MetricName::ProcessWallTime);
        assert!(
            !crate::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|row| row.scenario == id)
        );
    }
}

#[test]
fn catalog_exposes_the_rust_lsp_typing_workload_as_a_typed_scenario() {
    let scenarios = scenarios();
    assert_eq!(scenarios.len(), ScenarioId::COUNT);

    // The heavy row exists so the light one keeps its baseline: same workload,
    // a whole-file diagnostic set instead of four on adjacent lines.
    // Likewise for Org: the plain row's document carries no links, emphasis,
    // source blocks or lists, so a second row measures the markup a real file
    // has rather than invalidating the first row's baseline.
    // The third-party suite is deliberately NOT in the standard set: it must
    // never reach the board's geometric mean, where twelve arithmetic
    // benchmarks would report something no user feels.
    assert_eq!(
        ScenarioId::from_str("elisp-benchmarks"),
        Ok(ScenarioId::ElispBenchmarks)
    );
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == ScenarioId::ElispBenchmarks),
        "elisp-benchmarks must stay out of the standard suite: twelve of its \
         eighteen members are arithmetic, and the board's geometric mean is \
         supposed to predict what a user feels"
    );

    let org_heavy = scenario(ScenarioId::OrgEditingHeavy);
    assert_eq!(org_heavy.id, ScenarioId::OrgEditingHeavy);
    assert_eq!(org_heavy.id.to_string(), "org-editing-heavy");
    assert_eq!(
        ScenarioId::from_str("org-editing-heavy"),
        Ok(ScenarioId::OrgEditingHeavy)
    );
    // It runs its own fixture branch, not the plain row's.
    assert_eq!(
        ScenarioId::OrgEditingHeavy.workload_str(),
        "org-editing-heavy"
    );
    assert_eq!(
        org_heavy.primary_metric,
        scenario(ScenarioId::OrgEditing).primary_metric
    );

    let heavy = scenario(ScenarioId::RustLspTypingHeavy);
    assert_eq!(heavy.id, ScenarioId::RustLspTypingHeavy);
    assert_eq!(heavy.id.to_string(), "rust-lsp-typing-heavy");
    assert_eq!(
        ScenarioId::from_str("rust-lsp-typing-heavy"),
        Ok(ScenarioId::RustLspTypingHeavy)
    );
    assert_eq!(
        heavy.default_frontend,
        Frontend::Tui {
            rows: 40,
            columns: 120,
        }
    );
    assert_eq!(
        heavy.primary_metric,
        scenario(ScenarioId::RustLspTyping).primary_metric
    );

    let rust_lsp = scenario(ScenarioId::RustLspTyping);
    assert_eq!(rust_lsp.id, ScenarioId::RustLspTyping);
    assert_eq!(rust_lsp.id.to_string(), "rust-lsp-typing");
    assert_eq!(
        ScenarioId::from_str("rust-lsp-typing"),
        Ok(ScenarioId::RustLspTyping)
    );
    assert_eq!(
        rust_lsp.default_frontend,
        Frontend::Tui {
            rows: 40,
            columns: 120,
        }
    );
    assert!(rust_lsp.description.contains("Tree-sitter"));
    assert!(rust_lsp.description.contains("LSP Mode"));
    assert_eq!(
        rust_lsp.default_iterations,
        NonZeroU32::new(100).expect("non-zero default")
    );
    assert_eq!(rust_lsp.primary_metric, MetricName::PerEditCpuTime);
}

#[test]
fn catalog_exposes_sustained_native_video_on_a_real_gui() {
    let video = scenario(ScenarioId::SustainedNativeVideo);

    assert_eq!(video.id.to_string(), "sustained-native-video");
    assert_eq!(
        ScenarioId::from_str("sustained-native-video"),
        Ok(ScenarioId::SustainedNativeVideo)
    );
    assert_eq!(
        video.default_frontend,
        Frontend::Gui {
            width: 1920,
            height: 1080,
        }
    );
    assert_eq!(
        video.default_iterations,
        NonZeroU32::new(300).expect("30 seconds at one 100 ms sample tick")
    );
    assert_eq!(
        video.primary_metric,
        MetricName::P99VideoPresentationInterval
    );
}

#[test]
fn catalog_commits_the_editor_workflow_scenario_family() {
    let expected = [
        ("editing-simulation", ScenarioId::EditingSimulation),
        ("startup", ScenarioId::Startup),
        ("sustained-editing", ScenarioId::SustainedEditing),
        ("gui-input-latency", ScenarioId::GuiInputLatency),
        ("org-editing", ScenarioId::OrgEditing),
        ("org-editing-heavy", ScenarioId::OrgEditingHeavy),
        ("magit-status", ScenarioId::MagitStatus),
        ("large-file-editing", ScenarioId::LargeFileEditing),
        ("indentation", ScenarioId::Indentation),
        ("regex-search", ScenarioId::RegexSearch),
        ("magit-status-compiled", ScenarioId::MagitStatusCompiled),
        ("magit-status-heavy", ScenarioId::MagitStatusHeavy),
        ("magit-log-doubling", ScenarioId::MagitLogDoubling),
        ("file-open", ScenarioId::FileOpen),
        ("process-output", ScenarioId::ProcessOutput),
        (
            "org-journal-open-compiled",
            ScenarioId::OrgJournalOpenCompiled,
        ),
        ("lsp-json-rpc", ScenarioId::LspJsonRpc),
    ];

    for (name, id) in expected {
        assert_eq!(ScenarioId::from_str(name), Ok(id));
        assert_eq!(scenario(id).id, id);
    }
    assert_eq!(
        scenario(ScenarioId::GuiInputLatency).default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(
        scenario(ScenarioId::GuiInputLatency).primary_metric,
        MetricName::P99InputToRedisplayLatency
    );
    assert_eq!(
        scenario(ScenarioId::Startup).primary_metric,
        MetricName::ProcessWallTime
    );
}

#[test]
fn catalog_exposes_the_magit_log_doubling_workload() {
    let log = scenario(ScenarioId::MagitLogDoubling);
    assert_eq!(log.id.to_string(), "magit-log-doubling");
    assert_eq!(
        ScenarioId::from_str("magit-log-doubling"),
        Ok(ScenarioId::MagitLogDoubling)
    );
    assert_eq!(
        log.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(
        log.default_iterations,
        NonZeroU32::new(1).expect("non-zero default")
    );
    assert_eq!(log.primary_metric, MetricName::PerOperationWallTime);
    assert!(log.description.contains("-n1024"));
    assert!(log.description.contains("-n32768"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|row| row.scenario == ScenarioId::MagitLogDoubling),
        "the heavy log row is opt-in and must stay out of the standard suite"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/editor-workloads.el"))
            .expect("editor workload fixture");
    let branch = elisp_form_at(&fixture, "(\"magit-log-doubling\"");
    assert!(
        branch.contains("excluded-cpu-us") && branch.contains("excluded-wall-us"),
        "inter-iteration -n1024 reset must be excluded from outer CPU and wall timers"
    );
    assert!(branch.contains("(magit-log-double-commit-limit)"));
    assert!(branch.contains("(member \"-n32768\" magit-buffer-log-args)"));
}

#[test]
fn catalog_exposes_the_pure_interpreter_bytecode_call_loop() {
    let bytecode_calls = scenario(ScenarioId::BytecodeCallLoop);
    assert_eq!(bytecode_calls.id.to_string(), "bytecode-call-loop");
    assert_eq!(
        ScenarioId::from_str("bytecode-call-loop"),
        Ok(ScenarioId::BytecodeCallLoop)
    );
    assert_eq!(bytecode_calls.default_frontend, Frontend::Batch);
    assert_eq!(
        bytecode_calls.default_iterations,
        NonZeroU32::new(20_000_000).expect("non-zero default")
    );
    assert_eq!(
        bytecode_calls.primary_metric,
        MetricName::PerBytecodeCallCpuTime
    );
    assert!(bytecode_calls.description.contains("Tier-0"));
}

#[test]
fn catalog_exposes_mx_tab_as_a_real_completion_window_workload() {
    let mx_tab = scenario(ScenarioId::MxTabCompletion);
    assert_eq!(mx_tab.id.to_string(), "mx-tab-completion");
    assert_eq!(
        ScenarioId::from_str("mx-tab-completion"),
        Ok(ScenarioId::MxTabCompletion)
    );
    assert_eq!(
        mx_tab.default_frontend,
        Frontend::Tui {
            rows: 40,
            columns: 120,
        }
    );
    assert_eq!(
        mx_tab.default_iterations,
        NonZeroU32::new(5).expect("non-zero default")
    );
    assert_eq!(mx_tab.primary_metric, MetricName::PerCompletionCpuTime);
    assert_eq!(
        mx_tab.cross_editor_parity_metrics,
        &[CrossEditorParityMetric::CompletionCandidateCount]
    );
    assert!(mx_tab.description.contains("M-x TAB"));
}

#[test]
fn catalog_exposes_the_org_journal_open_workload() {
    let org_journal = scenario(ScenarioId::OrgJournalOpen);
    assert_eq!(org_journal.id.to_string(), "org-journal-open");
    assert_eq!(
        ScenarioId::from_str("org-journal-open"),
        Ok(ScenarioId::OrgJournalOpen)
    );
    assert_eq!(org_journal.default_frontend, Frontend::Batch);
    assert_eq!(
        org_journal.default_iterations,
        NonZeroU32::new(5).expect("non-zero default")
    );
    assert_eq!(org_journal.primary_metric, MetricName::PerOperationWallTime);
    assert!(org_journal.description.contains("org-journal"));
    assert!(org_journal.description.contains("git-gutter"));
}

#[test]
fn catalog_exposes_the_org_journal_typing_workload() {
    let typing = scenario(ScenarioId::OrgJournalTyping);
    assert_eq!(typing.id.to_string(), "org-journal-typing");
    assert_eq!(
        ScenarioId::from_str("org-journal-typing"),
        Ok(ScenarioId::OrgJournalTyping)
    );
    assert_eq!(
        typing.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(
        typing.default_iterations,
        NonZeroU32::new(100).expect("non-zero default")
    );
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == ScenarioId::OrgJournalTyping),
        "org-journal-typing must stay out of the standard suite"
    );
    assert_eq!(
        typing.primary_metric,
        MetricName::P99InputToRedisplayLatency
    );
    assert!(typing.description.contains("org-journal"));
    assert!(typing.description.contains("git-gutter"));
}

#[test]
fn unknown_scenario_names_are_rejected_instead_of_silently_falling_back() {
    let error = ScenarioId::from_str("rust-typing").expect_err("unknown scenario must fail");
    assert!(error.to_string().contains("rust-typing"));
}

/// The byte-code rows must mirror the source rows they exist to correct, and
/// must differ from them in exactly one way: which of the package's files
/// `load` prefers.
///
/// The plain `magit-status` and `org-journal-open` rows force
/// `load-suffixes '(".el")`, inherited from the MELPA parity tests, so they
/// measure loading and tree-walking source -- a configuration no user runs.
/// Measured against the pinned GNU Emacs 31.1, whole-run instructions:u,
/// magit goes from 1.306x on source to 0.891x on byte-code and org-journal
/// from 1.178x to 0.871x, which is the difference between the board's two
/// worst rows and two wins.
#[test]
fn the_byte_code_rows_mirror_the_source_rows_they_correct() {
    for (compiled, source) in [
        (ScenarioId::MagitStatusCompiled, ScenarioId::MagitStatus),
        (
            ScenarioId::OrgJournalOpenCompiled,
            ScenarioId::OrgJournalOpen,
        ),
    ] {
        let compiled_spec = scenario(compiled);
        let source_spec = scenario(source);
        assert_eq!(
            compiled_spec.id, compiled,
            "the catalog index must return the spec it was asked for"
        );
        assert_eq!(
            compiled_spec.default_frontend, source_spec.default_frontend,
            "{compiled} must run the same frontend as {source}"
        );
        assert_eq!(
            compiled_spec.default_iterations, source_spec.default_iterations,
            "{compiled} must run the same number of operations as {source}"
        );
        assert_eq!(
            compiled_spec.primary_metric, source_spec.primary_metric,
            "{compiled} must be judged by the same metric as {source}"
        );
        assert_eq!(
            ScenarioId::from_str(&compiled.to_string()),
            Ok(compiled),
            "{compiled} must round-trip through its name"
        );
    }
}

#[test]
fn audit_hot_path_diagnostics_are_portable_and_stay_out_of_the_editor_score() {
    for (id, iterations) in [
        (ScenarioId::GetFileBufferManyBuffers, 200),
        (ScenarioId::FindCompositionLongAsciiLine, 2_000),
        (ScenarioId::FindCompositionCombiningRepeat, 5_000),
    ] {
        assert_eq!(ScenarioId::from_str(id.as_str()), Ok(id));
        let spec = scenario(id);
        assert_eq!(spec.id, id);
        assert_eq!(spec.default_frontend, Frontend::Batch);
        assert_eq!(spec.default_iterations.get(), iterations);
        assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
        assert!(
            !crate::suite::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|entry| entry.scenario == id)
        );
    }
}

#[test]
fn bounded_search_diagnostics_are_portable_and_stay_out_of_the_editor_score() {
    for id in [
        ScenarioId::BoundedSearchEditSmall,
        ScenarioId::BoundedSearchEditLarge,
        ScenarioId::BoundedSearchEditOnly,
        ScenarioId::BoundedSearchNoEdit,
    ] {
        assert_eq!(ScenarioId::from_str(id.as_str()), Ok(id));
        assert_eq!(scenario(id).id, id);
        assert_eq!(scenario(id).default_frontend, Frontend::Batch);
        assert!(
            !crate::suite::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|entry| entry.scenario == id)
        );
    }
}

#[test]
fn rare_call_loop_diagnostics_stay_out_of_editor_score() {
    for id in [
        ScenarioId::LexicalLoop,
        ScenarioId::DynamicBindingLoop,
        ScenarioId::DynamicVariableReadLoop,
        ScenarioId::DynamicRebindingLoop,
        ScenarioId::DynamicAliasReadLoop,
        ScenarioId::BufferLocalReadLoop,
        ScenarioId::FirstHotLoop,
        ScenarioId::FirstHotLoop8K,
        ScenarioId::FirstHotLoop16K,
        ScenarioId::FirstHotLoop32K,
        ScenarioId::FirstBranchLoop64,
        ScenarioId::FirstBranchLoop256,
    ] {
        assert_eq!(ScenarioId::from_str(id.as_str()), Ok(id));
        let spec = scenario(id);
        assert_eq!(spec.id, id);
        assert_eq!(spec.default_frontend, Frontend::Batch);
        assert_eq!(
            spec.default_iterations.get(),
            match id.target() {
                crate::catalog::ScenarioTarget::VmLoop(
                    crate::catalog::VmLoopScenario::FirstEntry(_),
                ) => 100,
                crate::catalog::ScenarioTarget::VmLoop(crate::catalog::VmLoopScenario::Steady(
                    _,
                )) => 1_000_000,
                other => panic!("expected VM loop target for {id}, got {other:?}"),
            }
        );
        assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
        assert!(
            !crate::suite::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|entry| entry.scenario == id)
        );
    }
}

#[test]
fn builtin_call_diagnostics_are_portable_and_excluded_from_the_editor_score() {
    for id in [
        ScenarioId::BuiltinCallPoint,
        ScenarioId::BuiltinCallStringBytes,
        ScenarioId::BuiltinCallStringLessp,
        ScenarioId::BuiltinCallGetTextProperty,
        ScenarioId::BuiltinCallGetTextPropertyHit,
        ScenarioId::BuiltinCallMultibyteStringP,
        ScenarioId::BuiltinCallCharOrStringP,
        ScenarioId::BuiltinCallMaxChar,
        ScenarioId::BuiltinCallLookupKey,
        ScenarioId::BuiltinCallOverlayStart,
        ScenarioId::BuiltinCallCharTableRange,
        ScenarioId::BuiltinCallBoolVectorCountPopulation,
        ScenarioId::BuiltinCallBufferLiveP,
        ScenarioId::BuiltinCallFaceAttributeRelativeP,
    ] {
        let spec = scenario(id);
        assert_eq!(id.as_str().parse(), Ok(id));
        assert_eq!(spec.default_frontend, Frontend::Batch);
        assert_eq!(spec.default_iterations.get(), 500_000);
        assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
        assert!(
            !crate::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|row| row.scenario == id)
        );
    }
}

#[test]
fn search_shape_diagnostics_are_portable_and_excluded_from_the_editor_score() {
    for id in [
        ScenarioId::SearchLiteralForward,
        ScenarioId::SearchLiteralBackward,
        ScenarioId::SearchRegexpForward,
        ScenarioId::SearchRegexpBackward,
        ScenarioId::SearchPosixForward,
        ScenarioId::SearchPosixBackward,
    ] {
        let spec = scenario(id);
        assert_eq!(id.as_str().parse(), Ok(id));
        assert_eq!(spec.default_frontend, Frontend::Batch);
        assert_eq!(spec.default_iterations.get(), 2_000_000);
        assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
        assert!(
            !crate::SuiteId::Standard
                .scenarios()
                .iter()
                .any(|row| row.scenario == id)
        );
    }
}

/// The scenario name is stated once, by `strum`, and every other spelling is
/// generated from it — except serde's `rename`, which is a second attribute
/// set that nothing else checks.  This walks the closed enum (so a new variant
/// is covered automatically) and asserts the three spellings agree, that no
/// name is repeated, and that Display and FromStr round-trip.
///
/// A scenario whose `serialize` or `serde(rename)` disagreed would otherwise
/// key a *different* time series than the one its row reports, silently.
#[test]
fn every_scenario_name_agrees_across_strum_serde_and_round_trip() {
    use strum::IntoEnumIterator;

    let mut seen = std::collections::HashSet::new();
    for id in ScenarioId::iter() {
        let name = id.as_str();
        assert!(seen.insert(name), "duplicate scenario name `{name}`");
        assert_eq!(
            serde_json::to_value(id).expect("a scenario id serializes"),
            serde_json::json!(name),
            "serde spells {id:?} differently from its name `{name}`"
        );
        assert_eq!(ScenarioId::from_str(name), Ok(id));
        assert_eq!(id.to_string(), name);
    }
    assert_eq!(seen.len(), ScenarioId::COUNT);
}

#[test]
fn scenario_id_and_nested_scenario_target_form_a_bijection_covering_every_harness() {
    use std::collections::{BTreeSet, HashSet};
    use strum::VariantArray;

    use crate::catalog::{ScenarioHarness, ScenarioTarget};

    let all_targets = ScenarioTarget::all();
    assert_eq!(
        all_targets.len(),
        ScenarioId::COUNT,
        "ScenarioTarget::all() must enumerate the same cardinality as ScenarioId"
    );
    let mut seen_ids = BTreeSet::new();
    for &target in &all_targets {
        let id = target.scenario_id();
        assert!(
            seen_ids.insert(id),
            "duplicate ScenarioTarget mapping to {id:?}"
        );
        assert_eq!(
            id.target(),
            target,
            "{target:?} -> {id:?} did not round-trip back to the same ScenarioTarget"
        );
    }

    let mut seen_harnesses = HashSet::new();
    for &id in ScenarioId::VARIANTS {
        let target: ScenarioTarget = id.target();
        assert_eq!(
            target.scenario_id(),
            id,
            "{id:?} -> {target:?} did not round-trip back to the same ScenarioId"
        );
        let harness = id.harness();
        assert_eq!(ScenarioHarness::from(target), harness);
        seen_harnesses.insert(harness);
    }
    assert_eq!(
        seen_harnesses.len(),
        ScenarioHarness::COUNT,
        "every ScenarioHarness variant must own at least one ScenarioId"
    );
}

#[test]
fn copy_mode_position_queries_stays_out_of_the_mean_and_exercises_queries() {
    let id = ScenarioId::CopyModePositionQueries;
    assert_eq!(ScenarioId::from_str("copy-mode-position-queries"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(spec.default_iterations.get(), 20);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured copy-mode row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/editor-workloads.el"))
            .expect("editor workload fixture");
    let prepare = elisp_form_at(&fixture, "((equal scenario \"copy-mode-position-queries\")");
    assert!(prepare.contains("(require 'ghostel)"));
    assert!(prepare.contains("(fset 'ghostel--focus-event #'ignore)"));
    assert!(prepare.contains("(ghostel-mode)"));
    assert!(prepare.contains("(ghostel-copy-mode)"));
    assert!(prepare.contains("ghostel--fake-cursor-overlay"));
    assert!(prepare.contains("set-window-vscroll"));

    let branch = elisp_form_at(&fixture, "(\"copy-mode-position-queries\"");
    assert!(branch.contains("(pos-visible-in-window-p (point) nil t)"));
    assert!(branch.contains("(pos-visible-in-window-p t nil t)"));
    assert!(branch.contains("(posn-at-point)"));
}

#[test]
fn pixel_scroll_vscroll_stays_out_of_the_mean_and_exercises_vscroll_redisplay() {
    let id = ScenarioId::PixelScrollVscroll;
    assert_eq!(ScenarioId::from_str("pixel-scroll-vscroll"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(spec.default_iterations.get(), 5);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured pixel-scroll row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/editor-workloads.el"))
            .expect("editor workload fixture");
    let prepare = elisp_form_at(&fixture, "((equal scenario \"pixel-scroll-vscroll\")");
    assert!(prepare.contains("mode-line-format"));
    assert!(prepare.contains("after-string"));
    assert!(prepare.contains("(redisplay t)"));

    let branch = elisp_form_at(&fixture, "(\"pixel-scroll-vscroll\"");
    assert!(branch.contains("set-window-vscroll"));
    assert!(branch.contains("set-window-start"));
    assert!(branch.contains("(redisplay t)"));
}

#[test]
fn cjk_font_lock_pulse_stays_out_of_the_mean_and_exercises_font_lock() {
    let id = ScenarioId::CjkFontLockPulse;
    assert_eq!(ScenarioId::from_str("cjk-font-lock-pulse"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(spec.default_iterations.get(), 5);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(spec.description.contains("font-lock"));
    assert!(spec.description.contains("pulse"));
    assert!(spec.description.contains("redisplay"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured CJK row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/editor-workloads.el"))
            .expect("editor workload fixture");
    let marker = "(defconst neomacs-perf-workload--cjk-chars\n  \"";
    let start = fixture.find(marker).expect("cjk sample") + marker.len();
    let end = start + fixture[start..].find('"').expect("end of cjk sample");
    let chars = &fixture[start..end];
    let distinct = chars
        .chars()
        .filter(|ch| u32::from(*ch) >= 0x3000)
        .collect::<std::collections::HashSet<_>>()
        .len();
    assert_eq!(chars.chars().count(), 60);
    assert_eq!(distinct, 60);

    let branch = elisp_form_at(&fixture, "(\"cjk-font-lock-pulse\"");
    assert!(
        branch.contains("(font-lock-ensure (point-min) (point-max))"),
        "the timed pulse must fontify the CJK buffer"
    );
    assert!(branch.contains("neomacs-perf-workload--pulse-face-steps"));

    let prepare = elisp_form_at(&fixture, "((equal scenario \"cjk-font-lock-pulse\")");
    assert!(
        prepare.contains("(rename-buffer \"cjk-font-lock-pulse\" t)"),
        "a space-prefixed temp name would force font-lock off"
    );
    assert!(prepare.contains("(font-lock-mode 1)"));
    assert!(prepare.contains("(pop-to-buffer (current-buffer))"));
    assert!(prepare.contains("(goto-char (point-min))"));

    let pulse = elisp_form_at(&fixture, "(defun neomacs-perf-workload--pulse-face-steps");
    assert!(pulse.contains("(require 'pulse)"));
    assert!(pulse.contains("set-face-background"));
    assert!(pulse.contains("(redisplay t)"));
    assert!(pulse.contains("(pos-visible-in-window-p (point-min))"));
    assert!(pulse.contains("pulse-iterations"));

    let pulse_source = std::fs::read_to_string(root.join("lisp/pulse.el")).expect("pulse.el");
    assert!(
        pulse_source.contains("(defcustom pulse-iterations 10"),
        "the row's ten face writes are pulse.el's default"
    );
}

#[test]
fn process_output_carryover_stays_out_of_the_mean_and_covers_async_filter_carryover() {
    let id = ScenarioId::ProcessOutputCarryover;
    assert_eq!(ScenarioId::from_str("process-output-carryover"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(spec.default_frontend, Frontend::Batch);
    assert_eq!(spec.default_iterations.get(), 20);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(spec.description.contains("filter"));
    assert!(spec.description.contains("carryover"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured process-output-carryover row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/editor-workloads.el"))
            .expect("editor workload fixture");
    let prepare = elisp_form_at(&fixture, "((equal scenario \"process-output-carryover\")");
    assert!(prepare.contains("neomacs-perf-workload--prepare-carryover-stream"));

    let branch = elisp_form_at(&fixture, "(\"process-output-carryover\"");
    assert!(branch.contains("neomacs-perf-workload--run-process-output-carryover"));
    assert!(branch.contains("process-filter-calls"));
    assert!(branch.contains("process-carryover-boundaries"));
    assert!(branch.contains("process-carryover-verified"));

    let helper = elisp_form_at(
        &fixture,
        "(defun neomacs-perf-workload--run-process-output-carryover",
    );
    assert!(helper.contains("make-process"));
    assert!(helper.contains(":connection-type 'pipe"));
    assert!(helper.contains(":filter"));
    assert!(helper.contains("accept-process-output"));
    assert!(helper.contains("last-coding-system-used 'utf-8-dos"));
}

#[test]
fn scrolling_long_lines_pins_issue_702_band_and_stays_out_of_standard_mean() {
    let id = ScenarioId::ScrollingLongLines;
    assert_eq!(ScenarioId::from_str("scrolling-long-lines"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Tui {
            rows: 50,
            columns: 200,
        }
    );
    assert_eq!(spec.default_iterations.get(), 2);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(spec.description.contains("179.3"));
    assert!(spec.description.contains("55%"));
    assert!(spec.description.contains("319"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "scrolling-long-lines must stay out of the standard suite geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/scrolling-long-lines.el"))
            .expect("scrolling-long-lines fixture");
    // Verify the exact 20-line band vector committed in the fixture matches
    // the Issue #702 emacs-31.1 band (mean 179.30, 55.0% > 200, max 319).
    let marker = "(defconst neomacs-perf-long-lines--band-lengths\n  [";
    let start = fixture.find(marker).expect("band-lengths vector") + marker.len();
    let end = start + fixture[start..].find(']').expect("band-lengths close");
    let lengths: Vec<usize> = fixture[start..end]
        .split_whitespace()
        .map(|tok| tok.parse::<usize>().expect("integer line length"))
        .collect();
    assert_eq!(lengths.len(), 20);
    let sum: usize = lengths.iter().sum();
    assert_eq!(sum, 3586, "mean must be exactly 3586 / 20 = 179.30");
    let over_200 = lengths.iter().filter(|&&len| len > 200).count();
    assert_eq!(over_200, 11, "11/20 = 55.0% must exceed 200 columns");
    assert_eq!(lengths.iter().copied().max(), Some(319));
    assert!(fixture.contains("(setq-local truncate-lines t)"));
    assert!(fixture.contains("(hl-line-mode 1)"));
    assert!(fixture.contains("(margin right-margin)"));
    assert!(fixture.contains("(scenario . \"scrolling-long-lines\")"));
    // Defect 3A regression guard: wall time must start strictly AFTER setup
    // and `(garbage-collect)` and stop BEFORE post-loop checksums/teardown.
    let gc_at = fixture
        .find("(garbage-collect)")
        .expect("pre-timing garbage-collect");
    let wall_start_at = fixture
        .find("(setq started-wall (float-time))")
        .expect("post-setup started-wall capture");
    let cold_at = fixture.find(";; COLD pass:").expect("cold pass comment");
    let wall_end_at = fixture
        .find("(setq elapsed-wall-us")
        .expect("post-warm elapsed-wall-us computation");
    let checksum_at = fixture
        .find("(final-checksum")
        .expect("post-loop final-checksum");
    assert!(
        gc_at < wall_start_at && wall_start_at < cold_at,
        "started-wall must be captured after setup/GC and before the cold scroll pass"
    );
    assert!(
        cold_at < wall_end_at && wall_end_at < checksum_at,
        "elapsed-wall-us must be computed after the warm scroll pass and before post-loop checksums"
    );
    assert!(
        !fixture.contains("(started-wall (float-time))"),
        "started-wall must not be bound before buffer setup"
    );
    assert!(id.enforces_cohort_load_gate());
}

#[test]
fn scrolling_long_lines_jitlock_pins_issue_702_band_and_stays_out_of_standard_mean() {
    let id = ScenarioId::ScrollingLongLinesJitlock;
    assert_eq!(ScenarioId::from_str("scrolling-long-lines-jitlock"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Tui {
            rows: 50,
            columns: 200,
        }
    );
    assert_eq!(spec.default_iterations.get(), 1);
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(spec.description.contains("jit-lock"));
    assert!(spec.description.contains("179.3"));
    assert!(spec.description.contains("55%"));
    assert!(spec.description.contains("319"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "scrolling-long-lines-jitlock must stay out of the standard suite geometric mean"
    );

    let root = crate::workspace_root();
    let fixture = std::fs::read_to_string(
        root.join("crates/neomacs-perf/fixtures/scrolling-long-lines-jitlock.el"),
    )
    .expect("scrolling-long-lines-jitlock fixture");
    let marker = "(defconst neomacs-perf-jitlock--band-lengths\n  [";
    let start = fixture.find(marker).expect("band-lengths vector") + marker.len();
    let end = start + fixture[start..].find(']').expect("band-lengths close");
    let lengths: Vec<usize> = fixture[start..end]
        .split_whitespace()
        .map(|tok| tok.parse::<usize>().expect("integer line length"))
        .collect();
    assert_eq!(lengths.len(), 20);
    let sum: usize = lengths.iter().sum();
    assert_eq!(sum, 3586, "mean must be exactly 3586 / 20 = 179.30");
    let over_200 = lengths.iter().filter(|&&len| len > 200).count();
    assert_eq!(over_200, 11, "11/20 = 55.0% must exceed 200 columns");
    assert_eq!(lengths.iter().copied().max(), Some(319));
    assert!(fixture.contains("(setq-local truncate-lines t)"));
    assert!(fixture.contains("(hl-line-mode 1)"));
    assert!(fixture.contains("(margin right-margin)"));
    assert!(fixture.contains("(jit-lock-register #'neomacs-perf-jitlock--fontify-region)"));
    assert!(fixture.contains("(byte-compile 'neomacs-perf-jitlock--fontify-region)"));
    assert!(fixture.contains("(scenario . \"scrolling-long-lines-jitlock\")"));
    let gc_at = fixture
        .find("(garbage-collect)")
        .expect("pre-timing garbage-collect");
    let wall_start_at = fixture
        .find("(setq started-wall (float-time))")
        .expect("post-setup started-wall capture");
    let cold_at = fixture.find(";; COLD pass:").expect("cold pass comment");
    let wall_end_at = fixture
        .find("(setq elapsed-wall-us")
        .expect("post-warm elapsed-wall-us computation");
    let checksum_at = fixture
        .find("(final-checksum")
        .expect("post-loop final-checksum");
    assert!(
        gc_at < wall_start_at && wall_start_at < cold_at,
        "started-wall must be captured after setup/GC and before the cold scroll pass"
    );
    assert!(
        cold_at < wall_end_at && wall_end_at < checksum_at,
        "elapsed-wall-us must be computed after the warm scroll pass and before post-loop checksums"
    );
    assert!(id.enforces_cohort_load_gate());
}

#[test]
fn image_preview_is_an_opt_in_gui_workload_over_generated_images() {
    let id = ScenarioId::ImagePreview;
    assert_eq!(ScenarioId::from_str("image-preview"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert_eq!(
        spec.default_frontend,
        Frontend::Gui {
            width: 1200,
            height: 800,
        }
    );
    assert_eq!(
        spec.default_iterations,
        NonZeroU32::new(6).expect("non-zero default")
    );
    assert_eq!(spec.primary_metric, MetricName::PerOperationWallTime);
    assert!(spec.description.contains("8K"));
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured image-preview row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture =
        std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/image-preview.el"))
            .expect("image-preview fixture");
    assert!(fixture.contains("(scenario . \"image-preview\")"));
    assert!(fixture.contains("(clear-image-cache t)"));
    assert!(
        fixture.contains("(setq max-image-size nil)"),
        "the fixture must lift GNU's default 10x-frame image-size limit for generated 8K sources"
    );
    assert!(fixture.contains("(image-size image t)"));
    assert!(fixture.contains("(image-cache-size)"));
    assert!(fixture.contains(":max-width max-width"));
    assert!(fixture.contains(":max-height max-height"));
    assert!(
        !root
            .join("crates/neomacs-perf/fixtures")
            .read_dir()
            .expect("fixtures directory")
            .filter_map(Result::ok)
            .any(|entry| matches!(
                entry
                    .path()
                    .extension()
                    .and_then(|extension| extension.to_str()),
                Some("png" | "jpg" | "jpeg")
            )),
        "binary image fixtures must not be tracked in the performance fixture directory"
    );
}

#[test]
fn gui_startup_is_an_opt_in_one_shot_gui_row_gated_on_the_first_frame() {
    let id = ScenarioId::GuiStartup;
    assert_eq!(ScenarioId::from_str("gui-startup"), Ok(id));
    let spec = scenario(id);
    assert_eq!(spec.id, id);
    assert!(matches!(spec.default_frontend, Frontend::Gui { .. }));
    assert_eq!(
        spec.default_iterations,
        NonZeroU32::new(1).expect("non-zero default")
    );
    assert_eq!(spec.primary_metric, MetricName::LaunchToFirstFrame);
    assert!(
        !crate::suite::SuiteId::Standard
            .scenarios()
            .iter()
            .any(|entry| entry.scenario == id),
        "an unmeasured gui-startup row must not enter the board's geometric mean"
    );

    let root = crate::workspace_root();
    let fixture = std::fs::read_to_string(root.join("crates/neomacs-perf/fixtures/gui-startup.el"))
        .expect("gui-startup fixture");
    assert!(fixture.contains("(scenario . \"gui-startup\")"));
    assert!(
        fixture.contains("(add-hook 'window-setup-hook"),
        "the fixture must stamp window setup from the hook startup.el runs last"
    );
    assert!(fixture.contains("NEOMACS_STARTUP_TIMELINE"));
    assert!(fixture.contains("NEOMACS_PERF_LAUNCH_UNIX_US"));
}
