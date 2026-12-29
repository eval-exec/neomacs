//! GNU Emacs 31.1 parity for valid-input divergences.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `Fsxhash_eq` (`src/fns.c:5610-5617`) returns
/// `reduce_emacs_uint_to_fixnum (sxhash_eq (obj))`.  `sxhash_eq`
/// (`src/fns.c:4766-4769`) hashes a symbol with `XHASH`.  On this
/// attested dump, `(sxhash-eq t)` is 15.
#[test]
fn oracle_sxhash_eq_t_is_15() {
    let form = r#"(sxhash-eq t)"#;
    let expect = expect_test::expect![[r#""OK 15""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsxhash_eq` (`src/fns.c:5610-5617`) hashes the dumped symbol
/// `emacs`.  On this attested dump the result is 6425.
#[test]
fn oracle_sxhash_eq_emacs_is_6425() {
    let form = r#"(sxhash-eq 'emacs)"#;
    let expect = expect_test::expect![[r#""OK 6425""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsxhash_eq` (`src/fns.c:5610-5617`) hashes the dumped symbol
/// `lambda`.  On this attested dump the result is 60.
#[test]
fn oracle_sxhash_eq_lambda_is_60() {
    let form = r#"(sxhash-eq 'lambda)"#;
    let expect = expect_test::expect![[r#""OK 60""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fprocess_attributes` on GNU/Linux (`src/sysdep.c:3588-3788`)
/// conses attributes onto an alist that starts with `euid` and ends
/// with `args`.  The printed key order is therefore `args` first and
/// `euid` last.
#[test]
fn oracle_process_attributes_key_order() {
    let form = r#"(mapcar #'car (process-attributes (emacs-pid)))"#;
    let expect = expect_test::expect![[
        r#""OK (args pmem rss vsize thcount nice pri pcpu etime start ctime cstime cutime time stime utime cmajflt cminflt majflt minflt tpgid ttname sess pgrp ppid state comm group egid user euid)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4150-4166`) stores
/// `unsplittable` and, on a tty frame, `menu-bar-lines`,
/// `tab-bar-lines`, `visibility`, and `no-accept-focus`.  It does not
/// store `icon-name` or `title` for a non-window frame.
#[test]
fn oracle_frame_parameters_sorted_keys() {
    let form = r#"(sort (mapcar #'car (frame-parameters)) #'string<)"#;
    let expect = expect_test::expect![[
        r#""OK (background-color background-mode buffer-list buried-buffer-list cursor-color display-type font foreground-color height menu-bar-lines minibuffer modeline name no-accept-focus tab-bar-lines unsplittable visibility width)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fframe_parameters` (`src/frame.c:4162-4166`) conses
/// `no-accept-focus` last on a tty frame, so that key is first in the
/// returned alist.
#[test]
fn oracle_frame_parameters_first_key_is_no_accept_focus() {
    let form = r#"(car (mapcar #'car (frame-parameters)))"#;
    let expect = expect_test::expect![[r#""OK no-accept-focus""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fcomposition_get_gstring` (`src/composite.c:1942-1946`) treats a
/// non-font FONT-OBJECT as a terminal designator and calls
/// `decode_live_terminal`.  `decode_live_terminal` (`src/terminal.c:238-243`)
/// signals `wrong-type-argument` `terminal-live-p` for a window.
#[test]
fn oracle_composition_get_gstring_window_signals_terminal_live_p() {
    let form = r#"(condition-case err
    (composition-get-gstring 1 2 (selected-window) nil)
  (error err))"#;
    let expect = expect_test::expect![[
        r#""OK (wrong-type-argument terminal-live-p #<window 1 on *scratch*>)""#
    ]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fgarbage_collect_heapsize` (`src/alloc.c:6018-6041`) reports
/// conses as `(conses SIZE USED FREE)`.  USED is
/// `gcst.total_conses`.  On this attested batch `-Q` startup the
/// recorded live-cons count is 0.
#[test]
fn oracle_garbage_collect_heapsize_conses_used_is_zero() {
    let form = r#"(nth 2 (assq 'conses (garbage-collect-heapsize)))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    assert_oracle_parity_expect(form, expect);
}
