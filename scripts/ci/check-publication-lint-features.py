#!/usr/bin/env python3
"""Fail when a Cargo feature is not compiled by a publication-lint job.

The matrix is derived from the lint.yml `publication-lint` job itself, so the
workflow is the single table: dropping a feature from a step makes this check
fail instead of silently losing coverage.

Coverage comes from that job's text:
- the workspace default run (every crate's default expansion);
- a per-crate --all-features run (every feature of every crate except
  neomacs, whose allocator features are mutually exclusive);
- for neomacs, every feature named by a --features list in the job, plus the
  allocator loop's values; tikv-jemalloc-sys is an implied optional dependency
  of the jemalloc features and is covered by them.
"""
import json
import re
import sys
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/lint.yml"
JOB = "publication-lint"


def publication_job_text() -> str:
    lines = WORKFLOW.read_text(encoding="utf-8").splitlines(keepends=True)
    start = None
    for index, line in enumerate(lines):
        if re.match(rf"^  {re.escape(JOB)}:\s*$", line):
            start = index
            break
    if start is None:
        raise SystemExit(f"{WORKFLOW}: no {JOB} job")
    for index in range(start + 1, len(lines)):
        line = lines[index]
        # A new top-level job starts at two-space indentation.
        if re.match(r"^  [A-Za-z0-9_-]+:\s*$", line):
            return "".join(lines[start:index])
    return "".join(lines[start:])


def covered_features(job: str) -> set[str]:
    covered = set()
    for value in re.findall(r'--features\s+"([^"]+)"', job):
        covered.update(part for part in re.split(r"[,\s]+", value) if part)
    for value in re.findall(r"--features\s+([A-Za-z0-9_,-]+)", job):
        covered.update(part for part in value.split(",") if part)
    for value in re.findall(r"for allocator in ([A-Za-z0-9_ -]+);", job):
        covered.update(value.split())
    covered.discard("$allocator")
    return covered


def default_features(features: dict[str, list[str]]) -> set[str]:
    defaults = set()
    pending = list(features.get("default", []))
    while pending:
        feature = pending.pop()
        if feature in defaults or feature not in features:
            continue
        defaults.add(feature)
        pending.extend(features[feature])
    return defaults


def main() -> int:
    job = publication_job_text()
    covered_in_job = covered_features(job)
    if "release-pdump-tests" not in covered_in_job or "windows-tools" not in covered_in_job:
        raise SystemExit(
            f"{WORKFLOW}: {JOB} must name release-pdump-tests and windows-tools in a --features step"
        )
    metadata = json.load(sys.stdin)
    uncovered = []
    for package in metadata["packages"]:
        name = package["name"]
        features = package.get("features") or {}
        if not features:
            continue
        if name != "neomacs":
            # The per-crate --all-features job compiles every feature.
            continue
        covered = default_features(features) | covered_in_job
        # The jemalloc features pull this optional dependency in.
        covered.add("tikv-jemalloc-sys")
        for feature in sorted(features):
            if feature == "default":
                continue
            if feature not in covered:
                uncovered.append(f"{name}:{feature}")
    if uncovered:
        print(
            "publication lint: features not compiled by any job:\n  "
            + "\n  ".join(uncovered),
            file=sys.stderr,
        )
        return 1
    print("publication lint: every Cargo feature is covered by a lint job")
    return 0


if __name__ == "__main__":
    sys.exit(main())
