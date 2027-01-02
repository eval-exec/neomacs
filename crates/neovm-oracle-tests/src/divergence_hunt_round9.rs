//! GNU Emacs 31.1 parity for Round 9 runtime behavioral divergences.
//!
//! Round 9 records executable Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `defconst` is an unevaluated special form with minimum arity 2
/// (`src/eval.c:1018`).  `eval_sub` checks that arity before calling the
/// special form (`src/eval.c:2645-2649`), so `(defconst 0)` signals
/// `wrong-number-of-arguments`.
#[test]
fn oracle_defconst_one_arg_signals_wrong_number_of_arguments() {
    let form = r#"(condition-case err
         (defconst 0)
       (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-number-of-arguments defconst 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `load-average` with a non-nil USE-FLOATS argument returns the raw
/// `getloadavg` floats (`src/fns.c:3708-3712`).  Those floats keep more
/// than two decimal places on this host.
#[test]
fn oracle_load_average_floats_keep_getloadavg_precision() {
    let form = r#"(> (apply #'max
            (mapcar (lambda (x) (length (prin1-to-string x)))
                    (load-average 0)))
         4)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// When RAW is non-nil, GNU `re--describe-compiled` returns the compiled
/// regexp bytecode even without `--enable-checking` (`src/search.c:3389-3391`).
#[test]
fn oracle_re_describe_compiled_raw_returns_bytecode() {
    let form = r#"(append (re--describe-compiled "a" t) nil)"#;
    let expect = expect_test::expect![[r#""OK (2 1 97 1)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU reports each buffer object's size as `sizeof (struct buffer)`
/// (`src/alloc.c:6062-6063`).  On this linux-gtk3 oracle that size is 1064.
#[test]
fn oracle_garbage_collect_reports_gnu_buffer_object_size() {
    let form = r#"(nth 1 (assq 'buffers (garbage-collect)))"#;
    let expect = expect_test::expect![[r#""OK 1064""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `memory-use-counts` includes consing performed while loading the
/// dumped Lisp image (`src/alloc.c:7176-7191`).  After `--batch -Q` the
/// cons counter is already above 100000.
#[test]
fn oracle_memory_use_counts_conses_exceed_startup_floor() {
    let form = r#"(> (car (memory-use-counts)) 100000)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `garbage-collect-heapsize` reports the last collection's live-object
/// counts (`src/alloc.c:6018-6041`).  Before the first collection those
/// counts are still zero.
#[test]
fn oracle_heapsize_before_first_gc_reports_zero_live_conses() {
    let form = r#"(nth 2 (assq 'conses (garbage-collect-heapsize)))"#;
    let expect = expect_test::expect![[r#""OK 0""#]];
    assert_oracle_parity_expect(form, expect);
}

/// After a full collection, GNU's live symbol count is the dumped image's
/// interned symbols (`src/alloc.c:6042-6043`).  On this oracle that count
/// is not below 1000.
#[test]
fn oracle_live_symbols_after_gc_are_not_below_one_thousand() {
    let form = r#"(progn
         (garbage-collect)
         (< (nth 2 (assq 'symbols (garbage-collect))) 1000))"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU leaves `installation-directory` nil in an installed Emacs
/// (`src/emacs.c:551`, `src/emacs.c:3565-3571`).  The attested oracle is
/// installed under `tmp/gnu-emacs-oracle`, so the variable is nil.
#[test]
fn oracle_installed_emacs_leaves_installation_directory_nil() {
    let form = r#"installation-directory"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}
