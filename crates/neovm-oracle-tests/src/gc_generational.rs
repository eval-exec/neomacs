//! Explicit-GC contracts and old-object weak/finalizer lifecycles.
//!
//! ONE nextest test runs thirteen independent oracle cases sequentially. This
//! keeps expect-test's RT/Patchwork in one process when refreshing this file.
//! Generate every expectation from the attested GNU 31.1 binary:
//! NEOVM_FORCE_ORACLE_PATH=/path/to/attested/emacs
//! NEOVM_ORACLE_MODE=refresh UPDATE_EXPECT=1
//! Select gc_generational_contract_and_old_lifecycle_match_gnu in isolation.
//!
//! Return-field checks cover category/shape/type contracts. Absolute USED,
//! FREE, and SIZE parity is outside this battery: Neomacs currently reports
//! cumulative USED and zero FREE, and its object layouts differ from GNU's.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

const GENERATIONAL_MODES: &[&[(&str, &str)]] = &[&[], &[("NEOVM_GC_MAJOR_MAX_MINORS", "0")]];

fn check_case(label: &str, form: &str, expected: expect_test::Expect) {
    tracing::info!(case = label, "starting generational GNU oracle case");
    crate::common::assert_oracle_parity_under_envs_expect(form, GENERATIONAL_MODES, expected);
    tracing::info!(case = label, "completed generational GNU oracle case");
}

fn old_weak_entries_form(weakness: &str) -> String {
    format!(
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  ;; Finish the initial partition before creating session objects. They
  ;; must become ordinary old objects, rather than loadup permanents.
  (garbage-collect)
  (defun u34b--weak-setup ()
    (let ((table (make-hash-table :test 'eq :weakness '{weakness}))
          (hold (make-vector 8 nil))
          (i 0))
      (while (< i 4)
        (let ((key (cons i nil))
              (value (vector i)))
          (aset hold (* 2 i) key)
          (aset hold (1+ (* 2 i)) value)
          (puthash key value table))
        (setq i (1+ i)))
      (vector table hold)))
  (defun u34b--weak-release-selected (state)
    (let ((hold (aref state 1)))
      ;; Entry 0 keeps both roots; entry 1 keeps only its key; entry 2
      ;; keeps only its value; entry 3 loses both external roots.
      (aset hold 3 nil)
      (aset hold 4 nil)
      (aset hold 6 nil)
      (aset hold 7 nil))
    nil)
  (defun u34b--weak-release-all (state)
    (fillarray (aref state 1) nil)
    nil)
  ;; The setup frame has returned. The state vector roots the table and
  ;; every key/value while three explicit collections age them.
  (let ((state (u34b--weak-setup)))
    (garbage-collect)
    (garbage-collect)
    (garbage-collect)
    (let ((before (hash-table-count (aref state 0))))
      (u34b--weak-release-selected state)
      ;; Release frames have returned before reclamation. No dead key or
      ;; value remains in an evaluator argument array or lexical binding.
      (garbage-collect)
      (let ((selected (hash-table-count (aref state 0))))
        (u34b--weak-release-all state)
        (garbage-collect)
        (list (hash-table-weakness (aref state 0))
              before selected (hash-table-count (aref state 0)))))))
"#
    )
}

#[test]
fn gc_generational_contract_and_old_lifecycle_match_gnu() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Case 1: preserve the GNU return contract without disguising the
    // pre-existing cumulative-USED/zero-FREE statistics divergence.
    check_case(
        "explicit_gc_return_contract",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (let ((stats (garbage-collect)))
    (mapcar
     (lambda (name)
       (let ((bucket (assq name stats)))
         (list name
               (length bucket)
               (eq (car bucket) name)
               (integerp (cadr bucket))
               (> (cadr bucket) 0)
               (mapcar (lambda (count)
                         (and (integerp count) (>= count 0)))
                       (cddr bucket)))))
     '(conses symbols strings string-bytes vectors vector-slots
              floats intervals buffers))))
"#,
        expect_test::expect![[
            r#""OK ((conses 4 t t t (t t)) (symbols 4 t t t (t t)) (strings 4 t t t (t t)) (string-bytes 3 t t t (t)) (vectors 3 t t t (t)) (vector-slots 4 t t t (t t)) (floats 4 t t t (t t)) (intervals 4 t t t (t t)) (buffers 3 t t t (t)))""#
        ]],
    );

    // Case 2: compile before sampling. Consume the constructed list so the
    // byte compiler cannot discard an unused cons expression. The control
    // exposes the snapshot list's own allocation instead of guessing it away.
    check_case(
        "exact_compiled_cons_memory_deltas",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (require 'bytecomp)
  (let ((probe
         (byte-compile
          '(lambda (n)
             (let ((i 0) (tail nil) (before (car (memory-use-counts))))
               (while (< i n)
                 (setq tail (cons i tail))
                 (setq i (1+ i)))
               (cons (- (car (memory-use-counts)) before)
                     (length tail)))))))
    (garbage-collect)
    (let ((control (funcall probe 0))
          (small (funcall probe 17))
          (region-crossing (funcall probe 257)))
      (list control small region-crossing
            (- (car small) (car control))
            (- (car region-crossing) (car control))))))
"#,
        expect_test::expect![[r#""OK ((7 . 0) (24 . 17) (264 . 257) 17 257)""#]],
    );

    // Case 3: sample completed counters after setup/priming and exercise
    // both evaluator and bytecode explicit-GC builtin entries.
    check_case(
        "explicit_gcs_done_deltas",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (require 'bytecomp)
  (let ((collect (byte-compile '(lambda () (garbage-collect)))))
    (garbage-collect)
    (let ((before gcs-done))
      (garbage-collect)
      (let ((after-eval gcs-done))
        (funcall collect)
        (let ((after-bytecode gcs-done))
          (garbage-collect)
          (list (- after-eval before)
                (- after-bytecode before)
                (- gcs-done before)))))))
"#,
        expect_test::expect![[r#""OK (1 2 3)""#]],
    );

    // Case 4: install the callback after priming. The hook does not
    // recursively collect or allocate a result list inside the observation.
    check_case(
        "post_gc_hook_once_per_explicit_collection",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (defvar u34b-hook-count 0)
  (defun u34b--post-hook ()
    (setq u34b-hook-count (1+ u34b-hook-count)))
  (garbage-collect)
  (setq u34b-hook-count 0)
  (setq post-gc-hook (list #'u34b--post-hook))
  (let ((before gcs-done))
    (garbage-collect)
    (garbage-collect)
    (garbage-collect)
    (list u34b-hook-count (- gcs-done before))))
"#,
        expect_test::expect![[r#""OK (3 3)""#]],
    );

    // Cases 5-8: each has a fresh process/sandbox, its own independent
    // objects, three aging GCs, and both selective/all-root drop phases.
    check_case(
        "old_weak_key_after_explicit_major",
        &old_weak_entries_form("key"),
        expect_test::expect![[r#""OK (key 4 2 0)""#]],
    );
    check_case(
        "old_weak_value_after_explicit_major",
        &old_weak_entries_form("value"),
        expect_test::expect![[r#""OK (value 4 2 0)""#]],
    );
    check_case(
        "old_weak_key_or_value_after_explicit_major",
        &old_weak_entries_form("key-or-value"),
        expect_test::expect![[r#""OK (key-or-value 4 3 0)""#]],
    );
    check_case(
        "old_weak_key_and_value_after_explicit_major",
        &old_weak_entries_form("key-and-value"),
        expect_test::expect![[r#""OK (key-and-value 4 1 0)""#]],
    );

    // Case 9: GNU runs a finalizer when the collector decides the object is
    // unreachable, and GNU's collector scans the C stack conservatively: a
    // stale stack slot can keep the object alive for an unspecified number of
    // collections, and which slot survives depends on the C compiler's frame
    // layout.  The previous form asserted (0 1 1) from the -O3 build; the
    // pinned default build answers (0 0 0) for the same source.  That timing
    // is undefined, so this case pins the defined half: a finalizer that
    // stays rooted is never run, and the object reports type `finalizer'.
    // Neo's precise-collector "runs once after unreachable" contract is
    // covered by neovm-core's own unit tests, not by an oracle comparison.
    check_case(
        "rooted_finalizer_never_runs",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (garbage-collect)
  (defvar u34b-finalizer-count 0)
  (defvar u34b-finalizer-root nil)
  (setq u34b-finalizer-count 0)
  (setq u34b-finalizer-root
        (make-finalizer
         (lambda ()
           (setq u34b-finalizer-count (1+ u34b-finalizer-count)))))
  (garbage-collect)
  (garbage-collect)
  (garbage-collect)
  (list (type-of u34b-finalizer-root) u34b-finalizer-count))
"#,
        expect_test::expect![[r#""OK (finalizer 0)""#]],
    );

    // Case 10: ordering a finalizer against `post-gc-hook' is only observable
    // when the finalizer runs in that collection, which Case 9 shows is
    // undefined under GNU's conservative stack scan.  Pin the defined
    // creation contract instead: GNU's `Fmake_finalizer' type-checks its
    // argument with FUNCTIONP before allocating it (src/alloc.c), so a
    // non-function is rejected at creation rather than ignored when the
    // callback would finally run.
    check_case(
        "finalizer_creation_type_check",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (garbage-collect)
  (list (type-of (make-finalizer #'ignore))
        (condition-case err (make-finalizer 1) (error (list (car err) (cdr err))))
        (condition-case err (make-finalizer "x") (error (list (car err) (cdr err))))))
"#,
        expect_test::expect![[
            r#""OK (finalizer (wrong-type-argument (functionp 1)) (wrong-type-argument (functionp \"x\")))""#
        ]],
    );

    // Case 11: GNU `run_finalizer_function` (src/alloc.c:3924-3933) specbinds
    // `inhibit-quit` to t around the protected call, so a finalizer observes
    // t, and `run_finalizer_handler` (src/alloc.c:3913-3918) reports a
    // signalled error with `add_to_log ("finalizer failed: %S")`. `vadd_to_log`
    // (src/xdisp.c) formats through `format-message` and writes the line with
    // `message_dolog`, so the diagnostic lands in the messages buffer without
    // reaching the echo area and obeys `message-log-max`. The finalizer is
    // created and dropped inside a function that returns nil, so GNU's
    // conservative stack scan does not retain it; binding
    // `messages-buffer-name` isolates this case's log.
    check_case(
        "failing_finalizer_inhibits_quit_and_logs_to_messages",
        r#"
;;; -*- lexical-binding: t -*-
(defvar u34b-finrun-seen nil)
(defun u34b-finrun-make ()
  (make-finalizer
   (lambda ()
     (push (list 'ran inhibit-quit) u34b-finrun-seen)
     (error "boom")))
  nil)
(let ((messages-buffer-name " *u34b-finrun-log*"))
  (setq u34b-finrun-seen nil)
  (u34b-finrun-make)
  (garbage-collect)
  (garbage-collect)
  (list u34b-finrun-seen
        (with-current-buffer (get-buffer-create " *u34b-finrun-log*")
          (buffer-string))))
"#,
        expect_test::expect![[r#""OK (((ran t)) \"finalizer failed: (error \\\"boom\\\")\\n\")""#]],
    );

    // Case 12: GNU's `run_finalizer_function` protects the call with
    // `internal_condition_case_1`, which catches SIGNALS only (src/alloc.c:
    // 3921-3932). A `throw` to a live catch therefore unwinds through it,
    // through `unbind_to`, and out of `garbage_collect` to that catch.
    check_case(
        "finalizer_throw_reaches_a_live_catch",
        r#"
;;; -*- lexical-binding: t -*-
(defun u34b-fin12-make (tag)
  (make-finalizer (lambda () (throw tag 'thrown)))
  nil)
(catch 'done
  (u34b-fin12-make 'done)
  (garbage-collect)
  'not-thrown)
"#,
        expect_test::expect![[r#""OK thrown""#]],
    );

    // Case 13: GNU `run_finalizers` (src/alloc.c:3934-3951) unchains ONE
    // finalizer at a time. The first doomed finalizer throws to a live catch;
    // the second is still on `doomed_finalizers`, so it runs only after the
    // next collection and is not observable in the log before it.
    check_case(
        "finalizer_throw_leaves_the_rest_of_the_batch_queued",
        r#"
;;; -*- lexical-binding: t -*-
(defvar u34b-fin13-log nil)
(defun u34b-fin13-make (tag)
  (make-finalizer (lambda () (push 'first u34b-fin13-log) (throw tag 'thrown)))
  (make-finalizer (lambda () (push 'second u34b-fin13-log)))
  nil)
(setq u34b-fin13-log nil)
(let ((escaped (catch 'done
                 (u34b-fin13-make 'done)
                 (garbage-collect)
                 'not-thrown))
      after-first)
  (setq after-first u34b-fin13-log)
  (garbage-collect)
  (list escaped after-first u34b-fin13-log))
"#,
        expect_test::expect![[r#""OK (thrown (first) (second first))""#]],
    );
}

/// Issue #1014: weak hash tables are ephemerons, not GC roots. After a weak
/// table becomes unreachable, no entry in it may mark its live-keyed value or
/// resurrect the table through a value back-pointer. This exercises tables
/// created before a collection, then observed through weak-key count tables
/// across two collections after their strong references are dropped.
#[test]
fn oracle_unreachable_weak_table_does_not_retain_values_or_resurrect() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    check_case(
        "unreachable_weak_table_ephemeron_semantics",
        r#"
(let ((gc-cons-threshold most-positive-fixnum)
      (gc-cons-percentage 1000)
      (post-gc-hook nil))
  (defun u1014--prepare ()
    (setq u1014-live-key (cons 'live-key nil)
          u1014-nested-key (cons 'nested-key nil)
          u1014-outer (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-t1 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-v1 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-t2 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-v2 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-t3 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-v3 (make-hash-table :test 'eq :weakness 'key)
          u1014-obs-nv (make-hash-table :test 'eq :weakness 'key)
          u1014-hold-t1 nil u1014-hold-t2 nil u1014-hold-t3 nil)
    (let ((t1 (make-hash-table :test 'eq :weakness 'key))
          (v1 (cons 'only-v1 nil))
          (t2 (make-hash-table :test 'eq :weakness 'key))
          (v2 (cons 'only-v2 nil))
          (t3 (make-hash-table :test 'eq :weakness 'key))
          (inner (make-hash-table :test 'eq :weakness 'key))
          (nv (cons 'nested-val nil)))
      (puthash u1014-live-key v1 t1)
      (puthash u1014-live-key (cons t2 v2) t2)
      (puthash u1014-nested-key nv inner)
      (puthash u1014-live-key inner u1014-outer)
      (puthash t1 't u1014-obs-t1)
      (puthash v1 't u1014-obs-v1)
      (puthash t2 't u1014-obs-t2)
      (puthash v2 't u1014-obs-v2)
      (puthash t3 't u1014-obs-t3)
      (puthash nv 't u1014-obs-nv)
      (setq u1014-hold-t1 t1 u1014-hold-t2 t2 u1014-hold-t3 t3))
    nil)
  (defun u1014--dirty-and-drop ()
    (let ((v3 (cons 'dirty-v3 nil)))
      (puthash u1014-live-key v3 u1014-hold-t3)
      (puthash v3 't u1014-obs-v3))
    (setq u1014-hold-t1 nil u1014-hold-t2 nil u1014-hold-t3 nil)
    nil)
  (defun u1014--snapshot ()
    (list (hash-table-count u1014-obs-t1)
          (hash-table-count u1014-obs-v1)
          (hash-table-count u1014-obs-t2)
          (hash-table-count u1014-obs-v2)
          (hash-table-count u1014-obs-t3)
          (hash-table-count u1014-obs-v3)
          (hash-table-count u1014-obs-nv)))
  (u1014--prepare)
  (garbage-collect)
  (u1014--dirty-and-drop)
  (garbage-collect)
  (let ((first (u1014--snapshot)))
    (garbage-collect)
    (list first (u1014--snapshot))))
"#,
        expect_test::expect![[r#""OK ((0 0 0 0 0 0 1) (0 0 0 0 0 0 1))""#]],
    );
}
