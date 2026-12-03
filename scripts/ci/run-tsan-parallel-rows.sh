#!/usr/bin/env bash
# Run the parallel-owner, parallel-VM, green-scheduler, and nmjit module trees
# under ThreadSanitizer (`-Zsanitizer=thread` + `-Zbuild-std`) on Linux x86_64.
#
# Scope: executes `neovm-eval --lib` tests only; thread rows in other crates
# (such as the `neovm-core` soak driver, which spawns an uninstrumented editor
# binary) are not covered by this job.
#
# Pinned toolchain: nightly-2026-07-03 (rustc 1.98.0-nightly, 2026-07-02) --
# bump deliberately, with a green run. The workflow reads this exact pin via
# `--print-toolchain` so CI and local runs never drift onto an untested nightly.
#
# Selection: derived from the module tree (`::parallel_entry::`,
# `::parallel_exec::`, `::jit::parallel::`, `::green::`) rather than a hand
# list of test-name prefixes, so new concurrency rows are included by default.
# Any budget-driven exclusion is a documented deny list (`and not (...)`).
#
# Uses a dedicated `CARGO_TARGET_DIR` (`target/tsan-parallel` by default) so
# normal workspace builds are never disturbed, clears `RUSTC_WRAPPER` so
# sccache/stable wrappers cannot intercept nightly `-Z` flags, and defaults
# `TSAN_OPTIONS=halt_on_error=1` so any data race fails the row immediately.
#
# Runs with nextest `--profile tsan` (`.config/nextest.toml`): `profile.default`
# wraps every Linux test process in `prlimit --as=8589934592` (8 GB virtual
# address-space cap), which causes ThreadSanitizer to abort before `main()`
# with `ThreadSanitizer setrlimit() failed 22` because TSan maps multi-terabyte
# virtual shadow memory. `[profile.tsan]` swaps in the pass-through
# `tsan-no-rlimit` wrapper while leaving `profile.default` untouched.
#
# Usage:
#   bash scripts/ci/run-tsan-parallel-rows.sh
#   bash scripts/ci/run-tsan-parallel-rows.sh --print-toolchain
#   bash scripts/ci/run-tsan-parallel-rows.sh --print-filter
#   TSAN_TARGET_DIR=/path/to/target bash scripts/ci/run-tsan-parallel-rows.sh
#   TSAN_FILTER='test(p4s1b_)' bash scripts/ci/run-tsan-parallel-rows.sh
#   TSAN_MULTI_OWNER_PASSES=5 bash scripts/ci/run-tsan-parallel-rows.sh
set -euo pipefail

PINNED_TOOLCHAIN="nightly-2026-07-03"

usage() {
    cat >&2 <<'EOF'
usage: bash scripts/ci/run-tsan-parallel-rows.sh [--print-toolchain | --print-filter]

Environment overrides:
  TSAN_TOOLCHAIN          Rustup nightly toolchain (default: nightly-2026-07-03)
  TSAN_TARGET             Target triple (default: x86_64-unknown-linux-gnu)
  TSAN_TARGET_DIR         Dedicated Cargo target dir (default: <repo>/target/tsan-parallel)
  TSAN_FILTER             Override nextest -E filter expression
  TSAN_EXTRA_FILTER       Extra nextest -E clause OR-ed into the default filter
  TSAN_MULTI_OWNER_PASSES Total passes over the multi-owner retirement subset (default: 3)
  TSAN_OPTIONS            ThreadSanitizer runtime options (default: halt_on_error=1)
EOF
}

# Deny list (TSan only; the ordinary suite runs these rows):
#   owner_escape_fresh_float_survives_main_collections -- the heavy 16-owner
#     shape proving the give-back use-after-free takes ~400 s under TSan on a
#     32-thread host and exceeds the 600 s slow-timeout on a 12-thread one; its
#     `_small` sibling is the TSan row for the same path.
DEFAULT_FILTER='test(/::parallel_entry::|::parallel_exec::|::jit::parallel::|::green::/) and not test(=emacs_core::eval::parallel_entry::owner_local_tests::owner_escape_fresh_float_survives_main_collections)'
MULTI_OWNER_SUBSET='test(p4s1b_row_b) | test(p4s2_race_owner_retirement_overlaps_another_owners_tickets) | test(e53b_row4f) | test(e53b_row4a) | test(e53b_row4g) | test(e8p4_parallel_owner_gc) | test(slice_3_1_tests)'

if [[ $# -eq 1 && $1 == "--print-toolchain" ]]; then
    printf '%s\n' "${TSAN_TOOLCHAIN:-$PINNED_TOOLCHAIN}"
    exit 0
elif [[ $# -eq 1 && $1 == "--print-filter" ]]; then
    printf '%s\n' "${TSAN_FILTER:-$DEFAULT_FILTER}"
    exit 0
elif [[ $# -ne 0 ]]; then
    usage
    exit 2
fi

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

toolchain="${TSAN_TOOLCHAIN:-$PINNED_TOOLCHAIN}"
target="${TSAN_TARGET:-x86_64-unknown-linux-gnu}"
target_dir="${TSAN_TARGET_DIR:-$root/target/tsan-parallel}"
passes="${TSAN_MULTI_OWNER_PASSES:-3}"

if [[ ! $passes =~ ^[1-9][0-9]*$ ]]; then
    echo "error: TSAN_MULTI_OWNER_PASSES must be a positive integer (got: $passes)" >&2
    exit 2
fi

if ! command -v rustup >/dev/null 2>&1; then
    echo "error: rustup is required to invoke the nightly toolchain for TSan" >&2
    exit 1
fi

if ! command -v cargo-nextest >/dev/null 2>&1; then
    echo "error: cargo-nextest is required (install via cargo-nextest)" >&2
    exit 1
fi

if ! rustup component list --toolchain "$toolchain" --installed 2>/dev/null | grep -q '^rust-src'; then
    echo "error: rust-src component is missing on toolchain '$toolchain'" >&2
    echo "hint:  rustup component add --toolchain $toolchain rust-src" >&2
    exit 1
fi

rustc_bin="$(rustup which --toolchain "$toolchain" rustc)"
filter="${TSAN_FILTER:-$DEFAULT_FILTER}"
if [[ -n ${TSAN_EXTRA_FILTER:-} ]]; then
    filter="($filter) | ($TSAN_EXTRA_FILTER)"
fi

export TMPDIR="${TMPDIR:-/tmp}"
export CARGO_TARGET_DIR="$target_dir"
export RUSTC_WRAPPER=""
export RUSTC="$rustc_bin"
export RUSTFLAGS="-Zsanitizer=thread${RUSTFLAGS:+ $RUSTFLAGS}"
export TSAN_OPTIONS="${TSAN_OPTIONS:-halt_on_error=1}"

echo "tsan-parallel: toolchain=$toolchain ($("$rustc_bin" --version))"
echo "tsan-parallel: target=$target target_dir=$target_dir"
echo "tsan-parallel: TSAN_OPTIONS=$TSAN_OPTIONS"
echo "tsan-parallel: filter=$filter"

rustup run "$toolchain" cargo nextest run \
    --profile tsan \
    -Zbuild-std \
    --target "$target" \
    -p neovm-eval \
    --lib \
    -E "$filter" \
    --no-fail-fast \
    --status-level fail \
    --final-status-level pass

if (( passes > 1 )) && [[ -z ${TSAN_FILTER:-} ]]; then
    for (( pass = 2; pass <= passes; pass++ )); do
        echo "tsan-parallel: multi-owner retirement stress pass $pass/$passes"
        rustup run "$toolchain" cargo nextest run \
            --profile tsan \
            -Zbuild-std \
            --target "$target" \
            -p neovm-eval \
            --lib \
            -E "$MULTI_OWNER_SUBSET" \
            --no-fail-fast \
            --status-level fail \
            --final-status-level pass
    done
fi

echo "tsan-parallel: PASS"
