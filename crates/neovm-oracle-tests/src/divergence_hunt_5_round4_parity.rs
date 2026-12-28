//! GNU Emacs 31.1 parity for valid-input divergences, round 4.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `apply_modifiers` (`src/keyboard.c:7639-7655`) stores modified
/// event symbols on the base symbol's `modifier-cache` property.  The
/// dumped keyboard maps leave that cache populated for `backspace`.
#[test]
fn oracle_backspace_modifier_cache_is_present() {
    let form = r#"(and (get 'backspace 'modifier-cache) t)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU leaves `event-kind` unset on `backspace`.  `src/keyboard.c:13543`
/// defines the property, and the dumped startup does not put
/// `function-key` on that symbol.
#[test]
fn oracle_backspace_event_kind_is_nil() {
    let form = r#"(get 'backspace 'event-kind)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU leaves `event-kind` unset on `f1`.
#[test]
fn oracle_f1_event_kind_is_nil() {
    let form = r#"(get 'f1 'event-kind)"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/frame.el:3748-3775` watches `bidi-display-reordering` with
/// `set-buffer-redisplay`.
#[test]
fn oracle_bidi_display_reordering_has_redisplay_watcher() {
    let form = r#"(get 'bidi-display-reordering 'watchers)"#;
    let expect = expect_test::expect![[r#""OK (#<subr set-buffer-redisplay>)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `src/alloc.c:7542-7547` watches `gc-cons-threshold` with
/// `watch_gc_cons_threshold`.
#[test]
fn oracle_gc_cons_threshold_has_watcher() {
    let form = r#"(get 'gc-cons-threshold 'watchers)"#;
    let expect = expect_test::expect![[r#""OK (#<subr watch_gc_cons_threshold>)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `lisp/frame.el:3748-3760` watches `mode-line-format` with
/// `set-buffer-redisplay`.
#[test]
fn oracle_mode_line_format_has_redisplay_watcher() {
    let form = r#"(get 'mode-line-format 'watchers)"#;
    let expect = expect_test::expect![[r#""OK (#<subr set-buffer-redisplay>)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `defalias` (`src/data.c:971-989`) records `function-history` when
/// `touch-screen.el` replaces the `loaddefs.el` autoload for
/// `touch-screen-hold` (`lisp/ldefs-boot.el:34912`, `lisp/loadup.el:306`).
#[test]
fn oracle_touch_screen_hold_function_history_records_autoload() {
    let form = r#"(list (car (get 'touch-screen-hold 'function-history)) (nth 1 (cadr (get 'touch-screen-hold 'function-history))))"#;
    let expect = expect_test::expect![[r#""OK (\"touch-screen.elc\" \"touch-screen\")""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same `function-history` record exists for
/// `touch-screen-translate-touch` (`lisp/ldefs-boot.el:34919`).
#[test]
fn oracle_touch_screen_translate_touch_function_history_records_autoload() {
    let form = r#"(list (car (get 'touch-screen-translate-touch 'function-history)) (nth 1 (cadr (get 'touch-screen-translate-touch 'function-history))))"#;
    let expect = expect_test::expect![[r#""OK (\"touch-screen.elc\" \"touch-screen\")""#]];
    assert_oracle_parity_expect(form, expect);
}
