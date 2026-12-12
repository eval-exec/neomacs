#!/usr/bin/env python3
"""Fail when a Cargo feature is not compiled by a publication-lint job.

Coverage comes from the lint.yml job:
- the workspace default run (every crate's default expansion);
- a per-crate --all-features run (every feature of every crate except
  neomacs, whose allocator features are mutually exclusive);
- for neomacs: mimalloc, jemalloc, jemalloc-profiling, release-pdump-tests,
  windows-tools (windows-gnu target), and one combined run with the
  remaining optional features (dbus-vendored, gc-memory-telemetry,
  gui-test-control, video, vm-profile, webview, xwidgets).
"""
import json
import sys

NEOMACS_COVERED = {
    "mimalloc",
    "jemalloc",
    "jemalloc-profiling",
    "release-pdump-tests",
    "windows-tools",
    "dbus-vendored",
    "gc-memory-telemetry",
    "gui-test-control",
    "video",
    "vm-profile",
    "webview",
    "xwidgets",
    # Implied optional dependencies of the allocator features.
    "tikv-jemalloc-sys",
}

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
    defaults = set()
    pending = list(features.get("default", []))
    while pending:
        feature = pending.pop()
        if feature in defaults or feature not in features:
            continue
        defaults.add(feature)
        pending.extend(features[feature])
    covered = defaults | NEOMACS_COVERED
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
    sys.exit(1)

print("publication lint: every Cargo feature is covered by a lint job")
