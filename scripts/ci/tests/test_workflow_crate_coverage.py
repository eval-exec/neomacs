"""Fail-closed CI coverage contract for all Cargo workspace crates.

Every crate in the root Cargo.toml `[workspace].members` must be explicitly
classified into one of Neomacs's 6 test tiers (or `build-gate.yml`), verified
to contain zero tests, or explicitly deferred with a documented reason.

This guard prevents newly added workspace crates from silently slipping into
the workspace archive's `--exclude` list with zero CI test execution.
"""

from __future__ import annotations

import dataclasses
import enum
import re
import tomllib
import unittest
from pathlib import Path

WORKSPACE = Path(__file__).resolve().parents[3]
WORKFLOWS_DIR = WORKSPACE / ".github/workflows"


class CoverageTier(enum.Enum):
    UNIT_CORE = "unit-core"
    UNIT_DISPLAY = "unit-display"
    UNIT_TOOLING = "unit-tooling"
    UNIT_BIN_LIB = "unit-bin-lib"
    BUILD_GATE = "build-gate"
    CLI = "cli"
    ORACLE = "oracle"
    TUI = "tui"
    GUI = "gui"
    ECOSYSTEM = "ecosystem"
    NO_TESTS = "no-tests"
    DEFERRED = "deferred"


@dataclasses.dataclass(frozen=True)
class CrateCoverage:
    tier: CoverageTier
    workflow: str | None = None
    reason: str = ""

    @property
    def is_tested(self) -> bool:
        return self.tier not in (CoverageTier.NO_TESTS, CoverageTier.DEFERRED)


# Exhaustive mapping from Cargo package name -> owning CI tier and workflow.
CRATE_COVERAGE: dict[str, CrateCoverage] = {
    # Tier 1: Unit & Contract tests (tests-unit.yml + nextest-shards.yml)
    "neovm-core": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-value": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-edit": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-text": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-eval": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-display": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neovm-system": CrateCoverage(CoverageTier.UNIT_CORE, "nextest-shards.yml"),
    "neomacs-display-protocol": CrateCoverage(CoverageTier.UNIT_DISPLAY, "tests-unit.yml"),
    "neomacs-display-runtime": CrateCoverage(CoverageTier.UNIT_DISPLAY, "tests-unit.yml"),
    "neomacs-layout-engine": CrateCoverage(CoverageTier.UNIT_DISPLAY, "tests-unit.yml"),
    "neomacs-renderer-wgpu": CrateCoverage(CoverageTier.UNIT_DISPLAY, "tests-unit.yml"),
    "neomacs-atomic-publish": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neovm-display-identity": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neovm-host-abi": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-video-model": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-video": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-terminfo": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-diagnostics": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-parity-reference": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-test-fonts": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-infra": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-font-materializer": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "xtask": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs-perf": CrateCoverage(CoverageTier.UNIT_TOOLING, "tests-unit.yml"),
    "neomacs": CrateCoverage(CoverageTier.UNIT_BIN_LIB, "test-suite.yml"),
    # Build-gate harness contract crates
    "neomacs-test-env": CrateCoverage(CoverageTier.BUILD_GATE, "build-gate.yml"),
    "neomacs-test-oracle": CrateCoverage(CoverageTier.BUILD_GATE, "build-gate.yml"),
    # Tier 2: CLI & Daemon integration tests
    "neomacs-cli-tests": CrateCoverage(CoverageTier.CLI, "tests-cli.yml"),
    # Tier 3: GNU Emacs Oracle parity tests
    "neovm-oracle-tests": CrateCoverage(CoverageTier.ORACLE, "nextest-shards.yml"),
    # Tier 4: TUI tests
    "neomacs-tui-tests": CrateCoverage(CoverageTier.TUI, "nextest-shards.yml"),
    # Tier 5: Real GUI & WebView tests
    "neomacs-gui-tests": CrateCoverage(CoverageTier.GUI, "tests-gui.yml"),
    "neomacs-webview": CrateCoverage(CoverageTier.GUI, "tests-gui.yml"),
    # Tier 6: Ecosystem tests (MELPA, Doom, future Spacemacs)
    "neomacs-melpa-tests": CrateCoverage(CoverageTier.ECOSYSTEM, "tests-ecosystem.yml"),
    "neomacs-melpa-test-support": CrateCoverage(CoverageTier.ECOSYSTEM, "tests-ecosystem.yml"),
    # Verified zero-test crates (guarded below: adding any #[test] fails CI)
    "neomacs-allocator": CrateCoverage(
        CoverageTier.NO_TESTS,
        reason="Allocator selection wrapper crate with no Rust unit or integration tests.",
    ),
    "neovm-gnu-ledgers": CrateCoverage(
        CoverageTier.NO_TESTS,
        reason="Static GNU Emacs parity ledger data crate with no Rust tests.",
    ),
    # Explicitly deferred crates (pre-existing failures tracked outside CI reorg)
    "neovm-worker": CrateCoverage(
        CoverageTier.DEFERRED,
        reason=(
            "Pre-existing elisp_executor worker initialization panics "
            "(InitializationPanicked); keep out of blocking CI until fixed."
        ),
    ),
}

EXPECTED_TIER_WORKFLOWS = frozenset(
    {
        "tests-unit.yml",
        "tests-cli.yml",
        "tests-oracle.yml",
        "tests-tui.yml",
        "tests-gui.yml",
        "tests-ecosystem.yml",
    }
)


def load_workspace_packages() -> dict[str, Path]:
    root_manifest = tomllib.loads((WORKSPACE / "Cargo.toml").read_text(encoding="utf-8"))
    members = root_manifest["workspace"]["members"]
    packages: dict[str, Path] = {}
    for member in members:
        crate_dir = WORKSPACE / member
        crate_manifest = tomllib.loads((crate_dir / "Cargo.toml").read_text(encoding="utf-8"))
        pkg_name = crate_manifest["package"]["name"]
        packages[pkg_name] = crate_dir
    return packages


def strip_yaml_comments(text: str) -> str:
    lines = []
    for line in text.splitlines():
        if line.lstrip().startswith("#"):
            continue
        lines.append(line)
    return "\n".join(lines)


def workflow_runs_crate(workflow_text: str, crate_name: str) -> bool:
    """Return True if a non-comment line selects `crate_name` for nextest."""
    active = strip_yaml_comments(workflow_text)
    escaped = re.escape(crate_name)
    # Match either nextest filter syntax `package(<crate>)` or cargo `-p <crate>`
    # (bounded so `neomacs` does not match `neomacs-video`).
    patterns = (
        rf"package\({escaped}\)",
        rf"(?:^|\s)-p\s+{escaped}(?:\s|$|\\)",
    )
    return any(re.search(pattern, active, flags=re.MULTILINE) for pattern in patterns)


class WorkflowCrateCoverageTests(unittest.TestCase):
    def test_every_workspace_crate_is_explicitly_classified(self) -> None:
        workspace_packages = load_workspace_packages()
        actual = set(workspace_packages)
        declared = set(CRATE_COVERAGE)

        missing = sorted(actual - declared)
        stale = sorted(declared - actual)
        self.assertEqual(
            missing,
            [],
            f"Workspace crates missing from CRATE_COVERAGE: {missing}. "
            "Wire each crate into its owning CI tier workflow and register it here.",
        )
        self.assertEqual(
            stale,
            [],
            f"Stale crates in CRATE_COVERAGE no longer in Cargo.toml: {stale}.",
        )

    def test_every_tested_crate_is_selected_by_its_owning_workflow(self) -> None:
        cache: dict[str, str] = {}
        for crate_name, coverage in sorted(CRATE_COVERAGE.items()):
            if not coverage.is_tested:
                self.assertIsNone(
                    coverage.workflow,
                    f"{crate_name} is {coverage.tier.value} and must not name a workflow",
                )
                self.assertTrue(
                    coverage.reason.strip(),
                    f"{crate_name} ({coverage.tier.value}) must document a non-empty reason",
                )
                continue

            assert coverage.workflow is not None
            workflow_path = WORKFLOWS_DIR / coverage.workflow
            self.assertTrue(
                workflow_path.is_file(),
                f"Owning workflow {workflow_path} for {crate_name} does not exist",
            )
            if coverage.workflow not in cache:
                cache[coverage.workflow] = workflow_path.read_text(encoding="utf-8")
            self.assertTrue(
                workflow_runs_crate(cache[coverage.workflow], crate_name),
                f"Crate {crate_name!r} is mapped to {coverage.workflow}, "
                "but no non-comment `-p <crate>` or `package(<crate>)` selector was found there.",
            )

    def test_no_test_crates_contain_zero_tests(self) -> None:
        workspace_packages = load_workspace_packages()
        test_attr = re.compile(r"#\[(?:[a-zA-Z0-9_]+::)*test(?:\s*\([^\)]*\))?\]")
        for crate_name, coverage in sorted(CRATE_COVERAGE.items()):
            if coverage.tier is not CoverageTier.NO_TESTS:
                continue
            crate_dir = workspace_packages[crate_name]
            self.assertFalse(
                (crate_dir / "tests").exists(),
                f"{crate_name} is marked NO_TESTS but has a tests/ directory; wire it into CI.",
            )
            for rs_file in crate_dir.rglob("*.rs"):
                content = rs_file.read_text(encoding="utf-8")
                self.assertIsNone(
                    test_attr.search(content),
                    f"{crate_name} is marked NO_TESTS but {rs_file.relative_to(WORKSPACE)} "
                    "defines a #[test]; move it to a tested CI tier.",
                )

    def test_all_tier_workflows_are_called_by_test_suite_coordinator(self) -> None:
        actual_tier_workflows = {p.name for p in WORKFLOWS_DIR.glob("tests-*.yml")}
        self.assertEqual(
            actual_tier_workflows,
            EXPECTED_TIER_WORKFLOWS,
            "Unexpected set of .github/workflows/tests-*.yml tier workflows.",
        )

        coordinator = strip_yaml_comments(
            (WORKFLOWS_DIR / "test-suite.yml").read_text(encoding="utf-8")
        )
        for workflow in sorted(EXPECTED_TIER_WORKFLOWS):
            self.assertIn(
                f"uses: ./.github/workflows/{workflow}",
                coordinator,
                f"Tier workflow {workflow} is not invoked by .github/workflows/test-suite.yml",
            )


if __name__ == "__main__":
    unittest.main()
