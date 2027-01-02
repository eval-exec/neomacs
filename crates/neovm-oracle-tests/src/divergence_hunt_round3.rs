//! GNU Emacs 31.1 parity for Round 3 runtime behavioral divergences.
//!
//! Display-frontend, X/GTK startup, and feature-presence cases were
//! removed after the Round 6 audit.  Remaining cases look up special
//! events that GNU binds in `src/keyboard.c`.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU binds `iconify-frame` in `special-event-map` to `ignore`
/// (`src/keyboard.c:14562-14563`).
#[test]
fn oracle_special_event_map_binds_iconify_frame_to_ignore() {
    let form = r#"(lookup-key special-event-map [iconify-frame])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU binds `make-frame-visible` in `special-event-map` to `ignore`
/// (`src/keyboard.c:14564-14565`).
#[test]
fn oracle_special_event_map_binds_make_frame_visible_to_ignore() {
    let form = r#"(lookup-key special-event-map [make-frame-visible])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU binds `save-session` in `special-event-map` to
/// `handle-save-session` (`src/keyboard.c:14572-14573`).
#[test]
fn oracle_special_event_map_binds_save_session() {
    let form = r#"(lookup-key special-event-map [save-session])"#;
    let expect = expect_test::expect![[r#""OK handle-save-session""#]];
    assert_oracle_parity_expect(form, expect);
}
