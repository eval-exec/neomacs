//! Architecture pins for the harness/scenarios split: the engine stays an
//! engine, and scenario families stay in their own child modules.

use std::path::PathBuf;

use strum::VariantArray;

use crate::catalog::ScenarioHarness;

fn crate_root() -> PathBuf {
    neomacs_infra::crate_root!()
}

fn count_lines(relative: &str) -> usize {
    let path = crate_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
        .lines()
        .count()
}

/// `harness.rs` stays a thin orchestrator: launch assembly (`harness/launcher.rs`),
/// provenance (`harness/provenance.rs`), profiling capture (`harness/capture.rs`),
/// family dispatch (`harness/dispatch.rs`), and scenario families (`harness/scenarios/`)
/// live in focused child modules.
#[test]
fn harness_stays_an_engine_after_the_scenario_split() {
    const CEILING: usize = 850;
    let lines = count_lines("src/harness.rs");
    assert!(
        lines <= CEILING,
        "src/harness.rs is {lines} lines (ceiling {CEILING}); put new code in a focused \
         harness/ child module instead of growing the orchestrator"
    );
    for (relative, ceiling) in [
        ("src/harness/capture.rs", 320),
        ("src/harness/dispatch.rs", 420),
        ("src/harness/launcher.rs", 350),
        ("src/harness/prepared.rs", 400),
        ("src/harness/provenance.rs", 360),
        ("src/comparison.rs", 100),
        ("src/comparison/model.rs", 720),
        ("src/comparison/evaluate.rs", 600),
        ("src/comparison/guard.rs", 280),
        ("src/comparison/runner.rs", 200),
        ("src/suite.rs", 100),
        ("src/suite/model.rs", 720),
        ("src/suite/definitions.rs", 460),
        ("src/suite/evaluate.rs", 250),
        ("src/suite/runner.rs", 280),
        ("src/cli.rs", 320),
        ("src/cli/args.rs", 680),
        ("src/cli/list.rs", 160),
        ("src/cli/render.rs", 220),
    ] {
        let child_lines = count_lines(relative);
        assert!(
            child_lines <= ceiling,
            "{relative} is {child_lines} lines (ceiling {ceiling})"
        );
    }
}

/// Each scenario family owns one child module. A family growing past this
/// ceiling is doing enough to deserve splitting its own children (fixtures,
/// generators, wire codecs) the way the engine did.
#[test]
fn scenario_modules_stay_family_sized() {
    const CEILING: usize = 900;
    for harness in ScenarioHarness::VARIANTS {
        let relative = format!("src/harness/scenarios/{}.rs", harness.module_name());
        let lines = count_lines(&relative);
        assert!(
            lines <= CEILING,
            "{relative} is {lines} lines (ceiling {CEILING}); split the family's own \
             children instead of growing it"
        );
    }
}

/// The registry stays closed: `harness/scenarios/mod.rs` must match
/// `ScenarioHarness::VARIANTS` (derived by `strum::EnumDiscriminants` +
/// `strum::VariantArray` on `ScenarioTarget`) 1-to-1, so adding a scenario
/// harness is a single typed registration.
#[test]
fn scenario_module_registry_is_pinned() {
    let registered: Vec<&str> = include_str!("../harness/scenarios/mod.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("pub(crate) mod "))
        .map(|rest| rest.trim_end_matches(';'))
        .collect();
    let expected: Vec<&str> = ScenarioHarness::VARIANTS
        .iter()
        .map(|harness| harness.module_name())
        .collect();
    assert_eq!(
        registered, expected,
        "harness/scenarios/mod.rs must match ScenarioHarness::VARIANTS"
    );
}
