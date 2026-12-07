#!/usr/bin/env bash
# Negative-control harness for the production era-scoped stop-free cons block
# pool protocol (`crates/neovm-value/src/tagged/gc/era_cons_pool/protocol.rs`).
#
# Activates each of the 4 fault-injection knobs one at a time via
# `--cfg loom_negative_*` (active ONLY inside this Loom crate because only
# `build.rs` emits `cfg(era_cons_pool_loom_harness)`) and verifies that the
# paired Loom test FAILS with BOTH nextest exit code 100 AND the exact expected
# invariant-violation panic string (rejecting compile errors, missing tests,
# timeouts, or Loom branch-limit panics). Exits non-zero if ANY knob fails to
# produce the expected counterexample.
set -euo pipefail

dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
manifest="$dir/Cargo.toml"

declare -a KNOBS=(
    "loom_negative_non_atomic_budget_reserve|concurrent_owners_respect_atomic_pacing_budget|INVARIANT VIOLATION: pacing budget over-allocated by concurrent owners"
    "loom_negative_skip_frozen_recheck|owner_handout_racing_keeper_freeze_preserves_adoption_and_budget|INVARIANT VIOLATION: unadopted block committed after begin_stop_adoption froze the pool"
    "loom_negative_skip_budget_refund_on_freeze|owner_handout_racing_keeper_freeze_preserves_adoption_and_budget|INVARIANT VIOLATION: aborted freeze handout leaked pacing budget"
    "loom_negative_skip_aba_generation_check|aba_freeze_refresh_unfreeze_during_phase_1d_aborts_stale_handout_without_inflating_budget|INVARIANT VIOLATION: ABA freeze/refresh/unfreeze committed stale handout or inflated new-cycle budget"
)

tmp_out=$(mktemp "${TMPDIR:-/tmp}/era-cons-pool-neg-ctrl.XXXXXX")
trap 'rm -f "$tmp_out"' EXIT

failed=0
for spec in "${KNOBS[@]}"; do
    IFS='|' read -r knob test_name expected_panic <<<"$spec"
    echo "era-cons-pool-negative-control: checking $knob -> $test_name (must FAIL with rc=100 + '$expected_panic')"
    : >"$tmp_out"
    set +e
    RUSTFLAGS="--cfg $knob" ERA_CONS_POOL_PREEMPTIONS="${ERA_CONS_POOL_PREEMPTIONS:-2}" \
        cargo nextest run \
        --manifest-path "$manifest" \
        --locked \
        --cargo-profile release \
        --test-threads=1 \
        --failure-output immediate-final \
        -E "test(=$test_name)" >"$tmp_out" 2>&1
    rc=$?
    set -e
    cat "$tmp_out"
    if ((rc == 100)) && grep -qF "$expected_panic" "$tmp_out"; then
        echo "era-cons-pool-negative-control: OK $knob produced expected counterexample (rc=100, matched '$expected_panic')"
    else
        echo "ERROR: negative control $knob failed check (rc=$rc, expected rc=100 and panic text '$expected_panic' for $test_name)" >&2
        failed=$((failed + 1))
    fi
done

if ((failed > 0)); then
    echo "era-cons-pool-negative-control: FAILED ($failed/${#KNOBS[@]} knobs did not produce expected counterexamples)" >&2
    exit 1
fi

echo "era-cons-pool-negative-control: PASS (${#KNOBS[@]}/${#KNOBS[@]} knobs produced expected counterexamples)"
