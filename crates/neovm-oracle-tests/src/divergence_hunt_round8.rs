//! GNU Emacs 31.1 parity for Round 8 runtime behavioral divergences.
//!
//! Round 8 records startup, auto-mode, pcase, and event-symbol forms that
//! still diverge from the attested linux-gtk3 oracle at mirror commit
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The checked-in expectations
//! are GNU's printed results from that oracle.  These tests currently fail
//! on NEO Emacs `main` because the observed results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU keeps `no_site_lisp` as a C boolean (`src/emacs.c:220-221`,
/// `src/emacs.c:2034-2035`).  It is not a Lisp variable, so evaluating
/// `no-site-lisp` signals `void-variable`.
#[test]
fn oracle_no_site_lisp_is_void() {
    let form = r#"(condition-case err
         no-site-lisp
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (void-variable no-site-lisp)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU keeps `build_details` as a C boolean (`src/emacs.c:223-224`,
/// `src/emacs.c:2037-2038`).  It is not a Lisp variable, so evaluating
/// `build-details` signals `void-variable`.
#[test]
fn oracle_build_details_is_void() {
    let form = r#"(condition-case err
         build-details
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (void-variable build-details)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `files.el` defines `set-auto-mode--find-matching-alist-entry`
/// and does not define `set-auto-mode--from-matching-alist-entry`
/// (`lisp/files.el:3509-3546`, `lisp/files.el:3569-3570`).
#[test]
fn oracle_set_auto_mode_from_matching_alist_entry_is_unfbound() {
    let form = r#"(fboundp 'set-auto-mode--from-matching-alist-entry)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `pcase-defmacro` stores a `pcase-macroexpander` property on the
/// defined head (`lisp/emacs-lisp/pcase.el:560-572`).  The special form
/// `let` is not such a head, so `plist-member` of that property is nil.
#[test]
fn oracle_let_has_no_pcase_macroexpander_property() {
    let form = r#"(plist-member (symbol-plist 'let) 'pcase-macroexpander)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `eventp` of `f5` does not install an `event-symbol-elements`
/// property.  That property is written by `parse_modifiers`
/// (`src/keyboard.c:7591-7595`).
#[test]
fn oracle_f5_event_symbol_elements_after_eventp() {
    let form = r#"(progn
         (eventp 'f5)
         (get 'f5 'event-symbol-elements))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU caches modified event symbols on the unmodified symbol's
/// `modifier-cache` (`src/keyboard.c:13553-13556`,
/// `src/keyboard.c:7639-7655`).  After startup the `insert` cache
/// already maps the meta mask `134217728` to `M-insert`.
#[test]
fn oracle_insert_modifier_cache_includes_m_insert() {
    let form = r#"(cdr (assq 134217728 (get 'insert 'modifier-cache)))"#;
    let expect = expect_test::expect![[r#""OK M-insert""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU initializes `file-notify` as an event symbol
/// (`src/keyboard.c:13493-13494`) and binds it in `special-event-map`
/// (`src/keyboard.c:14591-14592`).  The dumped oracle therefore has
/// `event-symbol-elements` `(file-notify)`.
#[test]
fn oracle_file_notify_event_symbol_elements() {
    let form = r#"(get 'file-notify 'event-symbol-elements)"#;
    let expect = expect_test::expect![[r#""OK (file-notify)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU initializes `thread-event` as an event symbol when threads are
/// enabled (`src/keyboard.c:13484-13485`).  The dumped oracle therefore
/// has `event-symbol-elements` `(thread-event)`.
#[test]
fn oracle_thread_event_event_symbol_elements() {
    let form = r#"(get 'thread-event 'event-symbol-elements)"#;
    let expect = expect_test::expect![[r#""OK (thread-event)""#]];
    assert_oracle_parity_expect(form, expect);
}
