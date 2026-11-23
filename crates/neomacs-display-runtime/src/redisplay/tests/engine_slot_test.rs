//! R2 red rows: the presentation engine is taken for the whole pass and
//! restored on every exit; `redisplaying_p` is derived from the slot.
//!
//! These rows are written before `with_engine`/`redisplaying_p` exist (red:
//! E0599). The implementation is `EngineSlot::{Idle, InPass}` plus a Drop
//! lease; a second pass while InPass returns early and never overrides the
//! owner marker.

use super::*;

#[test]
fn engine_slot_take_restore_and_redisplaying_p() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    assert!(
        !runtime.redisplaying_p(),
        "an idle runtime is not redisplaying"
    );

    let observed = runtime.with_engine(|_engine| {
        assert!(
            runtime.redisplaying_p(),
            "the whole-pass lease marks InPass"
        );
        assert!(
            runtime.with_engine(|_| ()).is_none(),
            "a second pass while InPass returns early"
        );
        FrameLayoutAttempt::Aborted
    });
    assert!(matches!(observed, Some(FrameLayoutAttempt::Aborted)));
    assert!(
        !runtime.redisplaying_p(),
        "the lease restored the idle engine"
    );
    assert!(
        runtime.with_engine(|_| ()).is_some(),
        "a later pass succeeds after the restore"
    );
}

#[test]
fn engine_slot_restores_after_panic() {
    let runtime = RedisplayRuntime::new_without_font_metrics();
    let abandoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        runtime.with_engine(|_| panic!("abandon the pass"));
    }));
    assert!(abandoned.is_err(), "the fixture pass panics");
    assert!(
        !runtime.redisplaying_p(),
        "an abandoned pass must not leave the slot InPass"
    );
    assert!(
        runtime.with_engine(|_| ()).is_some(),
        "a later pass succeeds after the owner-death-style abandon"
    );
}
