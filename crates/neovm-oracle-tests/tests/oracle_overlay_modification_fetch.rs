//! Overlay modification-hooks receive FETCH_START/FETCH_END.
//!
//! GNU `signal_before_change` calls `report_overlay_modification` with the
//! marker positions after `before-change-functions` (insdel.c:2357-2361).
//! A before-hook that inserts two characters at the start moves a deletion
//! of positions 2..5 to 4..7. Attested on the pinned oracle.
use crate::common;
use common::return_if_neovm_enable_oracle_proptest_not_set;

include!("change_hook_contract.rs");

/// See `oracle_coding_change_hooks::attested`. Refresh must rewrite the call.
#[track_caller]
fn attested(ok: &'static str) -> expect_test::Expect {
    let caller = std::panic::Location::caller();
    expect_test::Expect {
        position: expect_test::Position {
            file: caller.file(),
            line: caller.line(),
            column: caller.column(),
        },
        data: Box::leak(format!("{ok:?}").into_boxed_str()),
        indent: false,
    }
}

#[test]
fn overlay_modification_hooks_see_positions_after_before_change() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    common::assert_oracle_parity_expect(
        OVERLAY_FETCH_AFTER_INSERT,
        attested(OVERLAY_FETCH_AFTER_INSERT_OK),
    );
}
