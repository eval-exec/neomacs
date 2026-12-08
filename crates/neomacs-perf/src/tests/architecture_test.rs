//! Architecture pins for the harness/scenarios split: the engine stays an
//! engine, and scenario families stay in their own child modules.

use std::path::PathBuf;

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

/// `harness.rs` was reduced from 4,547 to ~1,830 lines by moving every
/// scenario family's preparation, result schema, invariants, measurements,
/// and provenance manifest below `harness/scenarios/`. What remains is the
/// engine: editor launch, the sampling gate, capture, artifact publication,
/// and the one-line scenario dispatch. New scenario work goes in a child
/// module for its family (or a new one), not in the orchestrator. The
/// bench display session (neomacs-infra) and the GUI launch-attempt loop
/// are engine work and live here too.
#[test]
fn harness_stays_an_engine_after_the_scenario_split() {
    const CEILING: usize = 2_350;
    let lines = count_lines("src/harness.rs");
    assert!(
        lines <= CEILING,
        "src/harness.rs is {lines} lines (ceiling {CEILING}); put the new code in the \
         harness/scenarios/ child module for its family instead of growing the engine"
    );
}

/// Each scenario family owns one child module. A family growing past this
/// ceiling is doing enough to deserve splitting its own children (fixtures,
/// generators, wire codecs) the way the engine did.
#[test]
fn scenario_modules_stay_family_sized() {
    const CEILING: usize = 900;
    for module in [
        "bounded_search",
        "builtin_call",
        "bytecode",
        "editor_workload",
        "green_ping_pong",
        "mx_tab",
        "org_journal_open",
        "rust_lsp",
        "scrolling",
        "search_shape",
        "sustained_native_video",
        "vm_loop",
    ] {
        let relative = format!("src/harness/scenarios/{module}.rs");
        let lines = count_lines(&relative);
        assert!(
            lines <= CEILING,
            "{relative} is {lines} lines (ceiling {CEILING}); split the family's own \
             children instead of growing it"
        );
    }
}

/// The registry stays closed: exactly these families, so adding a
/// scenario is a deliberate act that also touches the catalog, the dispatch,
/// and this pin.
#[test]
fn scenario_module_registry_is_pinned() {
    let registered: Vec<&str> = include_str!("../harness/scenarios/mod.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("pub(crate) mod "))
        .map(|rest| rest.trim_end_matches(';'))
        .collect();
    assert_eq!(
        registered,
        [
            "bounded_search",
            "builtin_call",
            "bytecode",
            "editor_workload",
            "elisp_benchmarks",
            "green_ping_pong",
            "mx_tab",
            "org_journal_open",
            "rust_lsp",
            "scrolling",
            "search_shape",
            "sustained_native_video",
            "vm_loop",
        ],
        "update this pin when registering a scenario family"
    );
}
