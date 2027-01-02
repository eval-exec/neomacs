//! GNU Emacs 31.1 parity for Round 1 runtime behavioral divergences.
//!
//! Display-frontend and frontend-dependency cases were removed after the
//! Round 6 audit.  Remaining cases call a function on concrete inputs.
//! The checked-in expectations are GNU's printed results from the attested
//! linux-gtk3 oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `keyboard.c` binds `sleep-event` in `special-event-map` to
/// `ignore` (`src/keyboard.c:14607-14608`).
#[test]
fn oracle_special_event_map_binds_sleep_event_to_ignore() {
    let form = r#"(lookup-key special-event-map [sleep-event])"#;
    let expect = expect_test::expect![[r#""OK ignore""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `gnutls-macs` returns the library MAC list
/// (`src/gnutls.c:2697-2708`).  The attested linux-gtk3 oracle
/// includes `OMAC-MAGMA` and more than the five SHA algorithms.
#[test]
fn oracle_gnutls_macs_includes_library_omac_magma() {
    let form = r#"(list (> (length (gnutls-macs)) 5)
      (and (assq 'OMAC-MAGMA (gnutls-macs)) t))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}
