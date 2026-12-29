"""Fail-closed CI coverage contract for all Cargo workspace crates.

Every crate in the root Cargo.toml `[workspace].members` must be explicitly
classified into one of Neomacs's 6 test tiers (or `build-gate.yml`), verified
to contain zero tests, or explicitly deferred with a documented reason.

For crates that run out of the shared Linux nextest archive
(`neomacs-workspace-tests.tar.zst`), this guard also checks the archive
producer in `.github/workflows/test-suite.yml` so adding `--exclude <crate>`
to the archive command cannot silently drop coverage while the consumer
selector still mentions `package(<crate>)`.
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
NEXTEST_CONFIG = WORKSPACE / ".config/nextest.toml"
WORKSPACE_ARCHIVE_FILE = "neomacs-workspace-tests.tar.zst"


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


class ExecutionMode(enum.Enum):
    LINUX_WORKSPACE_ARCHIVE = "linux-workspace-archive"
    DIRECT_NEXTEST = "direct-nextest"
    NO_TESTS = "no-tests"
    DEFERRED = "deferred"


@dataclasses.dataclass(frozen=True)
class CrateCoverage:
    tier: CoverageTier
    mode: ExecutionMode
    workflow: str | None = None
    reason: str = ""

    @property
    def is_tested(self) -> bool:
        return self.mode in (
            ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
            ExecutionMode.DIRECT_NEXTEST,
        )


# Exhaustive mapping from Cargo package name -> owning CI tier, execution mode,
# and workflow.
CRATE_COVERAGE: dict[str, CrateCoverage] = {
    # Tier 1: Unit & Contract tests (tests-unit.yml + nextest-shards.yml)
    "neovm-core": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-value": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-edit": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-text": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-eval": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-display": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neovm-system": CrateCoverage(
        CoverageTier.UNIT_CORE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    "neomacs-display-protocol": CrateCoverage(
        CoverageTier.UNIT_DISPLAY,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-unit.yml",
    ),
    "neomacs-display-runtime": CrateCoverage(
        CoverageTier.UNIT_DISPLAY,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-unit.yml",
    ),
    "neomacs-layout-engine": CrateCoverage(
        CoverageTier.UNIT_DISPLAY,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-unit.yml",
    ),
    "neomacs-renderer-wgpu": CrateCoverage(
        CoverageTier.UNIT_DISPLAY,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-unit.yml",
    ),
    "neomacs-atomic-publish": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neovm-display-identity": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neovm-host-abi": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-video-model": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-video": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-terminfo": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-diagnostics": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-parity-reference": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-test-fonts": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-infra": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-font-materializer": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "xtask": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs-perf": CrateCoverage(
        CoverageTier.UNIT_TOOLING,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-unit.yml",
    ),
    "neomacs": CrateCoverage(
        CoverageTier.UNIT_BIN_LIB,
        ExecutionMode.DIRECT_NEXTEST,
        "test-suite.yml",
    ),
    # Build-gate harness contract crates
    "neomacs-test-env": CrateCoverage(
        CoverageTier.BUILD_GATE,
        ExecutionMode.DIRECT_NEXTEST,
        "build-gate.yml",
    ),
    "neomacs-test-oracle": CrateCoverage(
        CoverageTier.BUILD_GATE,
        ExecutionMode.DIRECT_NEXTEST,
        "build-gate.yml",
    ),
    # Tier 2: CLI & Daemon integration tests
    "neomacs-cli-tests": CrateCoverage(
        CoverageTier.CLI,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-cli.yml",
    ),
    # Tier 3: GNU Emacs Oracle parity tests
    "neovm-oracle-tests": CrateCoverage(
        CoverageTier.ORACLE,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    # Tier 4: TUI tests
    "neomacs-tui-tests": CrateCoverage(
        CoverageTier.TUI,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "nextest-shards.yml",
    ),
    # Tier 5: Real GUI & WebView tests
    "neomacs-gui-tests": CrateCoverage(
        CoverageTier.GUI,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-gui.yml",
    ),
    "neomacs-webview": CrateCoverage(
        CoverageTier.GUI,
        ExecutionMode.DIRECT_NEXTEST,
        "tests-gui.yml",
    ),
    # Tier 6: Ecosystem tests (MELPA, Doom, future Spacemacs)
    "neomacs-melpa-tests": CrateCoverage(
        CoverageTier.ECOSYSTEM,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-ecosystem.yml",
    ),
    "neomacs-melpa-test-support": CrateCoverage(
        CoverageTier.ECOSYSTEM,
        ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
        "tests-ecosystem.yml",
    ),
    # Verified zero-test crates (guarded below: adding any #[test] fails CI)
    "neomacs-allocator": CrateCoverage(
        CoverageTier.NO_TESTS,
        ExecutionMode.NO_TESTS,
        reason="Allocator selection wrapper crate with no Rust unit or integration tests.",
    ),
    "neovm-gnu-ledgers": CrateCoverage(
        CoverageTier.NO_TESTS,
        ExecutionMode.NO_TESTS,
        reason="Static GNU Emacs parity ledger data crate with no Rust tests.",
    ),
    # Explicitly deferred crates (pre-existing failures tracked outside CI reorg)
    "neovm-worker": CrateCoverage(
        CoverageTier.DEFERRED,
        ExecutionMode.DEFERRED,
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


def strip_line_comment(line: str) -> str:
    """Strip full-line and inline `# ...` comments outside quoted strings."""
    in_single = False
    in_double = False
    escaped = False
    for idx, ch in enumerate(line):
        if escaped:
            escaped = False
            continue
        if ch == "\\" and in_double:
            escaped = True
            continue
        if ch == "'" and not in_double:
            in_single = not in_single
            continue
        if ch == '"' and not in_single:
            in_double = not in_double
            continue
        if ch == "#" and not in_single and not in_double:
            if idx == 0 or line[idx - 1].isspace():
                return line[:idx].rstrip()
    return line


def strip_yaml_comments(text: str) -> str:
    lines = []
    for line in text.splitlines():
        stripped = strip_line_comment(line)
        if not stripped.strip():
            continue
        lines.append(stripped)
    return "\n".join(lines)


def extract_nextest_run_commands(workflow_text: str) -> list[str]:
    """Extract every `cargo nextest run ...` invocation from a workflow YAML.

    Handles single-line `run: cargo nextest run ...`, YAML folded `run: >-`
    blocks, and shell backslash-continued multiline commands inside `run: |`.
    Non-test commands (`cargo check`, `cargo build`, `echo`, comments) are
    excluded so only real test-execution commands count as coverage.
    """
    lines = workflow_text.splitlines()
    commands: list[str] = []
    idx = 0
    while idx < len(lines):
        raw = strip_line_comment(lines[idx])
        if "cargo nextest run" not in raw:
            idx += 1
            continue

        start_indent = len(raw) - len(raw.lstrip())
        start_pos = raw.index("cargo nextest run")
        parts = [raw[start_pos:].strip()]

        # Determine whether this command lives inside a YAML folded scalar
        # (`run: >-` / `run: >`) by looking at the immediately preceding non-empty
        # line.
        folded = False
        prev = idx - 1
        while prev >= 0 and not lines[prev].strip():
            prev -= 1
        if prev >= 0 and re.search(r"\brun:\s*>[+-]?\s*$", strip_line_comment(lines[prev])):
            folded = True

        idx += 1
        while idx < len(lines):
            next_raw = strip_line_comment(lines[idx])
            if not next_raw.strip():
                idx += 1
                continue
            next_indent = len(next_raw) - len(next_raw.lstrip())
            prev_continues = parts[-1].endswith("\\")
            if prev_continues:
                parts[-1] = parts[-1][:-1].rstrip()
                parts.append(next_raw.strip())
                idx += 1
                continue
            if folded and next_indent >= start_indent:
                parts.append(next_raw.strip())
                idx += 1
                continue
            break

        commands.append(" ".join(parts))
    return commands


def load_nextest_profile_filters(config_text: str | None = None) -> dict[str, str]:
    """Return mapping from nextest profile name to its `default-filter` expression."""
    raw = (
        NEXTEST_CONFIG.read_text(encoding="utf-8")
        if config_text is None
        else config_text
    )
    parsed = tomllib.loads(raw)
    profiles = parsed.get("profile", {})
    result: dict[str, str] = {}
    if isinstance(profiles, dict):
        for name, cfg in profiles.items():
            if isinstance(cfg, dict) and isinstance(cfg.get("default-filter"), str):
                result[name] = cfg["default-filter"]
    return result


_PROFILE_FLAG_RE = re.compile(
    r"(?:^|\s)(?:--profile|-P)(?:\s+|=)(?:'([^']+)'|\"([^\"]+)\"|([^\s]+))"
)


def _referenced_profiles_in_command(cmd: str, active_workflow_text: str) -> list[str]:
    """Return concrete nextest profile names selected by a `cargo nextest run` command."""
    names: list[str] = []
    for match in _PROFILE_FLAG_RE.finditer(cmd):
        token = next(g for g in match.groups() if g is not None)
        if token in ("$NEXTEST_PROFILE", "${NEXTEST_PROFILE}"):
            for line in active_workflow_text.splitlines():
                env_match = re.search(
                    r"\bNEXTEST_PROFILE\s*=\s*['\"]?([a-zA-Z0-9_-]+)['\"]?",
                    line,
                )
                if env_match:
                    names.append(env_match.group(1))
                matrix_match = re.match(
                    r"^\s*(?:-\s+)?profile:\s*['\"]?([a-zA-Z0-9_-]+)['\"]?\s*$",
                    line,
                )
                if matrix_match:
                    names.append(matrix_match.group(1))
        elif not token.startswith("$"):
            names.append(token)
    return names


def workflow_runs_crate(
    workflow_text: str,
    crate_name: str,
    mode: ExecutionMode,
    profile_filters: dict[str, str] | None = None,
) -> bool:
    """Return True if a test-execution command selects `crate_name`."""
    commands = extract_nextest_run_commands(workflow_text)
    if not commands:
        return False

    if profile_filters is None:
        profile_filters = load_nextest_profile_filters()

    escaped = re.escape(crate_name)
    filter_re = re.compile(rf"package\({escaped}\)")
    active = strip_yaml_comments(workflow_text)

    if mode is ExecutionMode.DIRECT_NEXTEST:
        pkg_re = re.compile(rf"(?:^|\s)(?:-p|--package)\s+{escaped}(?:\s|$)")
        for cmd in commands:
            if pkg_re.search(cmd) or filter_re.search(cmd):
                return True
            for profile in _referenced_profiles_in_command(cmd, active):
                default_filter = profile_filters.get(profile)
                if default_filter and filter_re.search(default_filter):
                    return True
        return False

    if mode is ExecutionMode.LINUX_WORKSPACE_ARCHIVE:
        archive_cmds = [
            cmd for cmd in commands if f"--archive-file {WORKSPACE_ARCHIVE_FILE}" in cmd
        ]
        if not archive_cmds:
            return False
        # Either directly inside `cargo nextest run ... -E 'package(<crate>)...'`,
        # via a named `--profile <name>` in `.config/nextest.toml`, or passed via
        # `NEXTEST_FILTER` / matrix `filter:` to `cargo nextest run`.
        if any(filter_re.search(cmd) for cmd in archive_cmds):
            return True
        for cmd in archive_cmds:
            for profile in _referenced_profiles_in_command(cmd, active):
                default_filter = profile_filters.get(profile)
                if default_filter and filter_re.search(default_filter):
                    return True
        if any("$NEXTEST_FILTER" in cmd or '"$NEXTEST_FILTER"' in cmd for cmd in archive_cmds):
            return any(
                filter_re.search(line)
                and (
                    "NEXTEST_FILTER" in line
                    or re.match(r"^\s*filter:\s*", line)
                )
                for line in active.splitlines()
            )
        return False

    return False


def parse_workspace_archive_packages(
    test_suite_text: str, workspace_packages: set[str]
) -> tuple[set[str], set[str]]:
    """Return (archived_packages, excluded_packages) for the Linux workspace archive.

    Parses the `cargo nextest archive ... --archive-file neomacs-workspace-tests.tar.zst`
    command inside `.github/workflows/test-suite.yml` so any crate excluded from
    the archive is detected even when a consumer workflow still names it.
    """
    active = strip_yaml_comments(test_suite_text)
    match = re.search(
        r"cargo\s+nextest\s+archive\b(.*?--archive-file\s+"
        + re.escape(WORKSPACE_ARCHIVE_FILE)
        + r")",
        active,
        flags=re.DOTALL,
    )
    if not match:
        raise ValueError(
            f"Could not find `cargo nextest archive ... --archive-file {WORKSPACE_ARCHIVE_FILE}` "
            "in test-suite.yml"
        )
    cmd = match.group(0)
    excluded = set(re.findall(r"--exclude\s+([a-zA-Z0-9_-]+)", cmd))
    explicit_packages = set(re.findall(r"(?:--package|-p)\s+([a-zA-Z0-9_-]+)", cmd))

    if "--workspace" in cmd:
        if explicit_packages:
            raise ValueError(
                "Workspace archive command mixes `--workspace` with explicit `-p/--package` flags"
            )
        return workspace_packages - excluded, excluded

    if not explicit_packages:
        raise ValueError(
            "Workspace archive command selects neither `--workspace` nor any `-p/--package`"
        )
    return explicit_packages - excluded, excluded


def validate_archive_coverage(
    test_suite_text: str,
    coverage_map: dict[str, CrateCoverage],
    workspace_packages: set[str],
    workflow_texts: dict[str, str],
) -> list[str]:
    """Return a list of coverage violations for LINUX_WORKSPACE_ARCHIVE crates."""
    archived, excluded = parse_workspace_archive_packages(test_suite_text, workspace_packages)
    problems: list[str] = []

    stale_excludes = sorted(excluded - workspace_packages)
    if stale_excludes:
        problems.append(f"Archive excludes non-workspace crates: {stale_excludes}")

    for crate_name, coverage in sorted(coverage_map.items()):
        if coverage.mode is ExecutionMode.LINUX_WORKSPACE_ARCHIVE:
            if crate_name not in archived:
                problems.append(
                    f"Crate {crate_name!r} is marked LINUX_WORKSPACE_ARCHIVE "
                    f"(consumer: {coverage.workflow}) but is excluded from "
                    f"{WORKSPACE_ARCHIVE_FILE}."
                )
            assert coverage.workflow is not None
            if not workflow_runs_crate(
                workflow_texts[coverage.workflow], crate_name, coverage.mode
            ):
                problems.append(
                    f"Crate {crate_name!r} is marked LINUX_WORKSPACE_ARCHIVE, "
                    f"but {coverage.workflow} does not execute it from {WORKSPACE_ARCHIVE_FILE}."
                )
        else:
            if crate_name in archived:
                problems.append(
                    f"Crate {crate_name!r} is built into {WORKSPACE_ARCHIVE_FILE} "
                    f"but classified as {coverage.mode.value}; either exclude it from "
                    "the archive or mark it LINUX_WORKSPACE_ARCHIVE."
                )

    return problems


_DIRECT_TEST_ATTR_RE = re.compile(
    r"#\[\s*(?:[a-zA-Z0-9_]+::)*test(?:\s*\([^\)]*\))?\s*\]"
)
_CFG_ATTR_TEST_RE = re.compile(
    r"#\[\s*cfg_attr\s*\([^]]*,\s*(?:[a-zA-Z0-9_]+::)*test(?:\s*\([^\)]*\))?\s*(?:,|\))"
)


def source_defines_rust_test(source: str) -> bool:
    """Return True if Rust source contains a direct or conditional test attribute."""
    return bool(_DIRECT_TEST_ATTR_RE.search(source) or _CFG_ATTR_TEST_RE.search(source))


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
                workflow_runs_crate(cache[coverage.workflow], crate_name, coverage.mode),
                f"Crate {crate_name!r} is mapped to {coverage.workflow} ({coverage.mode.value}), "
                "but no test-execution command selecting it was found there.",
            )

    def test_archived_crates_match_workspace_archive_producer(self) -> None:
        workspace_packages = set(load_workspace_packages())
        test_suite_text = (WORKFLOWS_DIR / "test-suite.yml").read_text(encoding="utf-8")
        workflow_texts = {
            c.workflow: (WORKFLOWS_DIR / c.workflow).read_text(encoding="utf-8")
            for c in CRATE_COVERAGE.values()
            if c.workflow is not None
        }
        problems = validate_archive_coverage(
            test_suite_text, CRATE_COVERAGE, workspace_packages, workflow_texts
        )
        self.assertEqual(problems, [], "\n".join(problems))

    def test_excluding_an_archived_crate_from_archive_fails_coverage(self) -> None:
        workspace_packages = set(load_workspace_packages())
        test_suite_text = (WORKFLOWS_DIR / "test-suite.yml").read_text(encoding="utf-8")
        workflow_texts = {
            c.workflow: (WORKFLOWS_DIR / c.workflow).read_text(encoding="utf-8")
            for c in CRATE_COVERAGE.values()
            if c.workflow is not None
        }
        mutated = test_suite_text.replace(
            "--exclude xtask \\",
            "--exclude xtask \\\n            --exclude neovm-value \\",
            1,
        )
        self.assertNotEqual(mutated, test_suite_text)
        problems = validate_archive_coverage(
            mutated, CRATE_COVERAGE, workspace_packages, workflow_texts
        )
        self.assertTrue(
            any("neovm-value" in problem for problem in problems),
            f"Expected archive guard to flag excluded neovm-value, got: {problems}",
        )

    def test_build_command_and_inline_comments_do_not_count_as_test_coverage(self) -> None:
        build_only = """
jobs:
  check:
    steps:
      - name: Check only
        run: cargo check --locked -p neomacs --lib
"""
        self.assertFalse(
            workflow_runs_crate(build_only, "neomacs", ExecutionMode.DIRECT_NEXTEST),
            "cargo check must not satisfy test coverage",
        )

        comment_only = """
jobs:
  skip:
    steps:
      - name: Skipped
        run: echo skip # -p neomacs
      - name: Another nextest
        run: cargo nextest run --locked -p neomacs-video # -p neomacs
"""
        self.assertFalse(
            workflow_runs_crate(comment_only, "neomacs", ExecutionMode.DIRECT_NEXTEST),
            "inline # comments must not satisfy test coverage",
        )

    def test_no_test_crates_contain_zero_tests(self) -> None:
        workspace_packages = load_workspace_packages()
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
                self.assertFalse(
                    source_defines_rust_test(content),
                    f"{crate_name} is marked NO_TESTS but {rs_file.relative_to(WORKSPACE)} "
                    "defines a Rust test attribute; move it to a tested CI tier.",
                )

    def test_conditional_cfg_attr_test_is_detected(self) -> None:
        conditional_fixture = """
#[cfg_attr(test, test)]
fn conditional_test() {}
"""
        self.assertTrue(
            source_defines_rust_test(conditional_fixture),
            "#[cfg_attr(test, test)] must be detected as a test attribute",
        )
        self.assertFalse(source_defines_rust_test("pub fn not_a_test() {}\n"))

    def test_profile_backed_archive_selection_resolves_nextest_toml(self) -> None:
        profiles = load_nextest_profile_filters(
            """
[profile.ci-sample]
default-filter = 'package(neomacs-gui-tests) and not test(~gpu_only_)'

[profile.ci-other]
default-filter = 'package(neovm-core)'
"""
        )
        literal_profile_wf = """
jobs:
  gui:
    steps:
      - run: |
          cargo nextest run \\
            --archive-file neomacs-workspace-tests.tar.zst \\
            --profile ci-sample
"""
        self.assertTrue(
            workflow_runs_crate(
                literal_profile_wf,
                "neomacs-gui-tests",
                ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
                profile_filters=profiles,
            )
        )
        self.assertFalse(
            workflow_runs_crate(
                literal_profile_wf,
                "neovm-core",
                ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
                profile_filters=profiles,
            )
        )
        env_profile_wf = """
jobs:
  shards:
    strategy:
      matrix:
        include:
          - profile: ci-other
    env:
      NEXTEST_PROFILE: ${{ matrix.profile }}
    steps:
      - run: |
          cargo nextest run \\
            --archive-file neomacs-workspace-tests.tar.zst \\
            --profile "$NEXTEST_PROFILE"
"""
        self.assertTrue(
            workflow_runs_crate(
                env_profile_wf,
                "neovm-core",
                ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
                profile_filters=profiles,
            )
        )
        self.assertFalse(
            workflow_runs_crate(
                env_profile_wf,
                "neomacs-gui-tests",
                ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
                profile_filters=profiles,
            )
        )
        unknown_profile_wf = """
jobs:
  gui:
    steps:
      - run: cargo nextest run --archive-file neomacs-workspace-tests.tar.zst --profile ci-missing
"""
        self.assertFalse(
            workflow_runs_crate(
                unknown_profile_wf,
                "neomacs-gui-tests",
                ExecutionMode.LINUX_WORKSPACE_ARCHIVE,
                profile_filters=profiles,
            )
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
