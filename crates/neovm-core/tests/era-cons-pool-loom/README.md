# era-cons-pool-loom

Standalone Loom model checking suite for the production era-scoped stop-free
cons block pool protocol
(`crates/neovm-value/src/tagged/gc/era_cons_pool/protocol.rs`).

## Running

Set `ERA_CONS_POOL_PREEMPTIONS` to override the per-test preemption bound
(default `2`):

```bash
ERA_CONS_POOL_PREEMPTIONS=2 cargo nextest run --manifest-path crates/neovm-core/tests/era-cons-pool-loom/Cargo.toml --locked --cargo-profile release
```

## Negative controls

`./check-negative-controls.sh` compiles the exact production `protocol.rs`
under each of the four fault-injection knobs
(`loom_negative_skip_frozen_recheck`,
`loom_negative_non_atomic_budget_reserve`,
`loom_negative_skip_budget_refund_on_freeze`,
`loom_negative_skip_bytes_handed_out_reset`) — gated on
`cfg(era_cons_pool_loom_harness)` which only this crate's `build.rs` emits —
and verifies that each knob fails with nextest exit code `100` AND the exact
expected invariant-violation panic text. `scripts/ci/run-loom-models.sh`
invokes `check-negative-controls.sh` automatically.
