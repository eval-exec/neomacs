#!/usr/bin/env bash
# Negative-control harness for the production G6 QSBR/epoch protocol
# (`crates/neovm-value/src/tagged/gc/qsbr_reclaim/protocol.rs`).
#
# Removes each of the 5 required fences one at a time via `--cfg loom_negative_*`
# (which is active ONLY inside this Loom crate because only `build.rs` emits
# `cfg(qsbr_loom_harness)`) and verifies that the paired Loom test FAILS with a
# real UAF counterexample: BOTH nextest exit code 100 AND the exact expected
# UAF assertion panic string (rejecting compile errors, missing tests, timeouts,
# or Loom branch-limit panics). Exits non-zero if ANY knob fails to produce the
# expected UAF counterexample.
set -euo pipefail

dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
manifest="$dir/Cargo.toml"

declare -a KNOBS=(
    "loom_negative_register_fence|qsbr_register_seqcst_handshake_prevents_inline_free_uaf|UAF: newly registered participant observed inline-freed B0"
    "loom_negative_pin_fence|qsbr_pin_unpin_and_try_advance_prevents_uaf|UAF: reader observed freed B0 while pinned"
    "loom_negative_publish_fence|qsbr_register_seqcst_handshake_prevents_inline_free_uaf|UAF: newly registered participant observed inline-freed B0"
    "loom_negative_advance_fence|qsbr_separate_advancer_try_advance_prevents_uaf|UAF: separate advancer freed B0 while reader pinned"
    "loom_negative_refresh_fence|qsbr_refresh_slot_prevents_uaf|UAF: reader observed freed B0 after refresh_slot"
)

tmp_out=$(mktemp "${TMPDIR:-/tmp}/qsbr-neg-ctrl.XXXXXX")
trap 'rm -f "$tmp_out"' EXIT

failed=0
for spec in "${KNOBS[@]}"; do
    IFS='|' read -r knob test_name expected_panic <<<"$spec"
    echo "qsbr-negative-control: checking $knob -> $test_name (must FAIL with rc=100 + '$expected_panic')"
    : >"$tmp_out"
    set +e
    RUSTFLAGS="--cfg $knob" QSBR_PREEMPTIONS="${QSBR_PREEMPTIONS:-2}" \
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
        echo "qsbr-negative-control: OK $knob produced expected UAF counterexample (rc=100, matched '$expected_panic')"
    else
        echo "ERROR: negative control $knob failed check (rc=$rc, expected rc=100 and panic text '$expected_panic' for $test_name)" >&2
        failed=$((failed + 1))
    fi
done

if ((failed > 0)); then
    echo "qsbr-negative-control: FAILED ($failed/${#KNOBS[@]} knobs did not produce expected UAF counterexamples)" >&2
    exit 1
fi

echo "qsbr-negative-control: PASS (${#KNOBS[@]}/${#KNOBS[@]} knobs produced expected UAF counterexamples)"
