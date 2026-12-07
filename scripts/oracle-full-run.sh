#!/usr/bin/env bash
# Whole-host oracle run at a batch tip.
#
#   scripts/oracle-full-run.sh [LOGDIR]
#
# Runs the ENTIRE neovm-oracle-tests package against a real, pinned GNU Emacs
# 31.1 on this host, with the release pdump Neomacs binary.  This is the
# reproducible replacement for ad-hoc "cargo nextest run" batches: it fixes
# the binary (release pdump, never debug), the oracle mode (VERIFY, so the
# host's own GNU is spawned instead of comparing against a stored expectation
# recorded on another OS), and the frozen-clock interposer. Every engine-matrix
# arm is an independent test under the ordinary oracle watchdog.
#
# Environment:
#   NEOVM_FORCE_ORACLE_PATH  Pinned GNU Emacs 31.1 binary; defaults to emacs.
#   NEOVM_BINARY_PATH        Optimized pdump Neomacs binary; defaults to
#                            $CARGO_TARGET_DIR/release-fast/neomacs (or
#                            target/release-fast/neomacs).
#   NEOVM_ORACLE_MODE        Defaults to verify; snapshot is refused.
#   NEOVM_LIBFAKETIME_SO     libfaketime library for frozen-clock tests.
#   ORACLE_FULL_PHASE        both (default) runs the whole package once.
#                            Legacy 1/2 selectors run the non-matrix/matrix
#                            subsets, both with the ordinary default profile.
#
# Outputs, in LOGDIR (default target/oracle-full-run/<UTC timestamp>):
#   header.txt, selected phase log(s), summary.txt
set -u

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root" || exit 1
logdir="${1:-$root/target/oracle-full-run/$(date -u +%Y%m%dT%H%M%SZ)}"
mkdir -p "$logdir" || exit 1

die() {
    echo "oracle-full-run: $*" >&2
    exit 2
}

# --- GNU Emacs 31.1 oracle -------------------------------------------------
oracle="${NEOVM_FORCE_ORACLE_PATH:-$(command -v emacs 2>/dev/null || true)}"
[ -n "$oracle" ] || die "no GNU Emacs oracle found: set NEOVM_FORCE_ORACLE_PATH to the pinned GNU Emacs 31.1 binary"
[ -x "$oracle" ] || die "NEOVM_FORCE_ORACLE_PATH=$oracle is not executable"
oracle_version="$("$oracle" --version 2>/dev/null | head -1)"
case "$oracle_version" in
    *"GNU Emacs 31.1"*) ;;
    *) die "oracle $oracle reports '$oracle_version'; this recipe requires GNU Emacs 31.1 (pinned a360712c9d272d950d8d8255ef74570f7e90b7d9)" ;;
esac

# --- release pdump binary --------------------------------------------------
target_dir="${CARGO_TARGET_DIR:-$root/target}"
binary="${NEOVM_BINARY_PATH:-$target_dir/release-fast/neomacs}"
[ -x "$binary" ] || die "Neomacs binary not found at $binary (run 'cargo xtask fresh-build --profile release-fast' or set NEOVM_BINARY_PATH)"
case "$binary" in
    */debug/*)
        die "NEOVM_BINARY_PATH=$binary is a debug binary. The oracle recipe requires the release pdump binary: debug builds have no pdump, boot through loadup (10-30x slower) and SIGABRT on arm64 deep recursion." ;;
esac
[ -f "$binary.pdump" ] || die "no pdump at $binary.pdump; build with 'cargo xtask fresh-build --profile release-fast' and point NEOVM_BINARY_PATH at its release-fast/neomacs"

# --- frozen clock ----------------------------------------------------------
[ -n "${NEOVM_LIBFAKETIME_SO:-}" ] || die "NEOVM_LIBFAKETIME_SO is unset; the frozen-clock oracle tests need libfaketime (run inside 'nix develop', or set it to the shared object)"

# --- mode ------------------------------------------------------------------
mode="${NEOVM_ORACLE_MODE:-verify}"
case "$mode" in
    snapshot|snap|expected)
        die "NEOVM_ORACLE_MODE=$mode compares Neomacs against the stored (Linux-recorded) expectation and never spawns this host's GNU. A whole-host oracle run must use verify." ;;
    verify|live|refresh) ;;
    *) die "unknown NEOVM_ORACLE_MODE=$mode; use verify (recommended), live or refresh" ;;
esac

export NEOVM_BINARY_PATH="$binary"
# The oracle package also contains MELPA-support probes: the treesit grammar
# family resolves its Neomacs runtime through neomacs_binary(), which reads
# NEOMACS_BIN and falls back to <workspace>/target/release-fast/neomacs.  The
# recipe's release binary can live in an external CARGO_TARGET_DIR, outside
# the workspace, so export the same artifact under that name as well; without
# it those tests fail to spawn their editor (Launch NotFound) and never reach
# a parity comparison.  NEOMACS_RUNTIME_ROOT mirrors the CI convention.
export NEOMACS_BIN="$binary"
export NEOMACS_RUNTIME_ROOT="$root"
export NEOVM_FORCE_ORACLE_PATH="$oracle"
export NEOVM_ORACLE_MODE="$mode"
export TMPDIR="${TMPDIR:-/tmp}"
export RUST_LOG="${RUST_LOG:-error}"

matrix_filter='package(neovm-oracle-tests) and (test(inlined_call_semantics::) or test(backtrace_frame_semantics::oracle_inline_) or test(debug_on_next_call::oracle_inline_) or test(closure::fixed_slot_speculation_public::))'

# --- fresh-build attestation ----------------------------------------------
# The binary and the Lisp tree it loads must come from the SAME
# `cargo xtask fresh-build --profile release-fast` run.  A sync can silently strip the
# built .elc files (rsync --delete removes build outputs that are not in the
# source worktree), and the editor then loads Lisp sources instead of the
# compiled product: macroexpansion order, gensym counters, docstring
# references and preloaded state all change.  The preflight verifies the
# binary's sha256 and the whole generated-Lisp manifest against the stamp the
# build wrote beside the binary, and requires a .elc for every .el that
# loadup.el preloads.  The test harnesses enforce the same attestation at
# their startup; this run makes the refusal happen once, before anything is
# measured.  NEOVM_SKIP_FRESH_BUILD_STAMP=<non-empty> is the one override.
echo "# fresh-build preflight"
cargo xtask oracle-preflight --binary "$binary" --lisp-root "$root/lisp" \
    2>&1 | tee "$logdir/preflight.log"
preflight_rc=${PIPESTATUS[0]}
if [ "$preflight_rc" -ne 0 ]; then
    die "fresh-build preflight refused (see $logdir/preflight.log): the binary and the Lisp tree are not from the same fresh build. Run 'cargo xtask fresh-build --profile release-fast' for this binary."
fi

{
    echo "# oracle-full-run"
    echo "# start   $(date -u +%FT%TZ)"
    echo "# host    $(hostname)"
    echo "# tree    $root"
    if head="$(git -C "$root" rev-parse HEAD 2>/dev/null)"; then
        echo "# head    $head"
    else
        echo "# head    unknown (tree has no .git)"
    fi
    echo "# oracle  $oracle ($oracle_version)"
    echo "# binary  $binary ($(sha256sum "$binary" | cut -d' ' -f1))"
    echo "# pdump   $binary.pdump ($(sha256sum "$binary.pdump" | cut -d' ' -f1))"
    echo "# mode    $mode"
    echo "# matrix  $matrix_filter"
} | tee "$logdir/header.txt"

phase="${ORACLE_FULL_PHASE:-both}"
case "$phase" in
    both|1|2) ;;
    *) die "unknown ORACLE_FULL_PHASE=$phase; use both, 1 or 2" ;;
esac
rc1=0
rc2=0
logs=()

if [ "$phase" = "both" ]; then
    echo "# whole oracle package: default profile, independently scheduled matrix arms"
    python3 scripts/with-oracle-zygotes.py cargo nextest run --cargo-profile release-fast --profile default --user-config-file none \
        -p neovm-oracle-tests --no-fail-fast -E 'package(neovm-oracle-tests)' \
        --final-status-level slow 2>&1 | tee "$logdir/phase1.log"
    rc1=${PIPESTATUS[0]}
    logs+=("$logdir/phase1.log")
elif [ "$phase" = "1" ]; then
    echo "# legacy phase 1: non-matrix tests, default profile"
    python3 scripts/with-oracle-zygotes.py cargo nextest run --cargo-profile release-fast --profile default --user-config-file none \
        -p neovm-oracle-tests --no-fail-fast -E "not ($matrix_filter)" \
        --final-status-level slow 2>&1 | tee "$logdir/phase1.log"
    rc1=${PIPESTATUS[0]}
    logs+=("$logdir/phase1.log")
else
    echo "# legacy phase 2: independent matrix arms, default profile"
    python3 scripts/with-oracle-zygotes.py cargo nextest run --cargo-profile release-fast --profile default --user-config-file none \
        -p neovm-oracle-tests --no-fail-fast -E "$matrix_filter" \
        --final-status-level all 2>&1 | tee "$logdir/phase2.log"
    rc2=${PIPESTATUS[0]}
    logs+=("$logdir/phase2.log")
fi

{
    echo "# oracle-full-run summary"
    echo "# end     $(date -u +%FT%TZ)"
    echo "# phase1_rc=$rc1 phase2_rc=$rc2"
    grep -hE "^ +Summary|tests run:" "${logs[@]}" 2>/dev/null | sed 's/\x1b\[[0-9;]*m//g' | tail -4
} | tee "$logdir/summary.txt"

[ "$rc1" -eq 0 ] && [ "$rc2" -eq 0 ]
