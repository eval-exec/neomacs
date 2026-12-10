# qsbr-reclaim-loom

Standalone Loom model checking suite for the production G6 QSBR/epoch reclamation
protocol (`crates/neovm-value/src/tagged/gc/qsbr_reclaim/protocol.rs`).

## Running

Set `QSBR_PREEMPTIONS` to override the per-test preemption bound (default `2` or `3`):

```bash
QSBR_PREEMPTIONS=2 cargo nextest run --manifest-path crates/neovm-core/tests/qsbr-reclaim-loom/Cargo.toml --locked --profile release
```

## Negative controls

`./check-negative-controls.sh` compiles the exact production `protocol.rs` under
each of the five fence-removal knobs (`loom_negative_register_fence`,
`loom_negative_pin_fence`, `loom_negative_publish_fence`,
`loom_negative_advance_fence`, `loom_negative_refresh_fence`) — gated on
`cfg(qsbr_loom_harness)` which only this crate's `build.rs` emits — and asserts
that every single knob produces a Loom counterexample (non-zero test failure).
`scripts/ci/run-loom-models.sh` invokes `check-negative-controls.sh` automatically.
