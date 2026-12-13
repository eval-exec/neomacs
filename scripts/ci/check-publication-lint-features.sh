#!/usr/bin/env bash
# Every Cargo feature must be compiled by some publication-lint job.
#
# A type-resolved lint only sees cfg code that is compiled. The old syn guard
# scanned source text unconditionally, so an unlinted feature would be a
# coverage loss. This check enumerates every [features] key from cargo
# metadata and fails when a feature is not claimed by a job.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

cargo metadata --no-deps --format-version 1 |
  python3 -I scripts/ci/check-publication-lint-features.py
