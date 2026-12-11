#!/usr/bin/env bash
# assert-nextest-summary.sh FILE MIN
#
# Fail closed unless the last nextest "Summary" line in FILE reports at least
# MIN tests run and every one of them passed. CI steps use this after a
# filtered `cargo nextest run ... | tee FILE` so that:
#   - a filter that silently stops selecting its rows fails the step (MIN);
#   - adding a new row to a selected module does not break the step, as an
#     exact count would;
#   - a run with any failed or timed-out row fails the step.
set -euo pipefail
file=${1:?usage: assert-nextest-summary.sh FILE MIN}
min=${2:?usage: assert-nextest-summary.sh FILE MIN}
line=$(grep -E 'Summary \[.*\] [0-9]+ tests run: ' "$file" | tail -n1 || true)
if [ -z "$line" ]; then
  echo "assert-nextest-summary: no nextest Summary line in $file" >&2
  exit 1
fi
run=$(sed -nE 's/.*\] ([0-9]+) tests run: .*/\1/p' <<<"$line")
passed=$(sed -nE 's/.* tests run: ([0-9]+) passed.*/\1/p' <<<"$line")
if [ -z "$run" ] || [ -z "$passed" ]; then
  echo "assert-nextest-summary: cannot parse: $line" >&2
  exit 1
fi
if [ "$run" -lt "$min" ]; then
  echo "assert-nextest-summary: $run tests run, expected at least $min: $line" >&2
  exit 1
fi
if [ "$run" != "$passed" ]; then
  echo "assert-nextest-summary: $passed of $run passed: $line" >&2
  exit 1
fi
echo "assert-nextest-summary: $run/$run passed (min $min)"
