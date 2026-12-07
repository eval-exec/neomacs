//! Oracle parity for calls between compiled leaves (design
//! `p1-1-direct-native-calls` §10): every form byte-compiles its functions
//! and runs under `NEOVM_JIT_THRESHOLD=1`, so they are native from their
//! first call and their calls to each other take the JIT's speculated call
//! path (GNU ignores the variable).

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

/// Every function compiled at its first call.
const JIT_ENV: &[(&str, &str)] = &[("NEOVM_JIT_THRESHOLD", "1")];

/// O6: a byte-compiled recursion under an unbounded `max-lisp-eval-depth`
/// ends in GNU's `setup_frame` error, "Bytecode stack overflow"
/// (src/bytecode.c:514-515), not in a crash, and the session runs on. The
/// depth differs (GNU's bytecode stack against the native one); the error
/// does not.
#[test]
fn oracle_jit_deep_recursion_signals_bytecode_stack_overflow() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defalias 'neovm--o6-deep
    (byte-compile (lambda (n) (if (= n 0) 0 (1+ (neovm--o6-deep (1- n)))))))
  (dotimes (_ 60) (neovm--o6-deep 100))
  (list (let ((max-lisp-eval-depth most-positive-fixnum))
          (condition-case err (neovm--o6-deep 100000000) (error err)))
        (neovm--o6-deep 500)))"#;
    let expect = expect_test::expect![[r#""OK ((error \"Bytecode stack overflow\") 500)""#]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

/// O1: `mapbacktrace` and `backtrace-frame` inside a chain of compiled
/// callers show the called SYMBOLS with the calls' own arguments -- one,
/// two and three of them -- as GNU's `Bcall` records them
/// (`record_in_backtrace (call_fun = TOP)`, src/bytecode.c:792-796), not
/// the byte-code objects the symbols name; `backtrace-frame` finds a frame
/// by its function's symbol.
#[test]
fn oracle_jit_speculated_call_frames_record_the_called_symbol() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar neovm--o1-seen nil)
  (defalias 'neovm--o1-show
    (byte-compile
     (lambda ()
       (let (fs)
         (mapbacktrace
          (lambda (_evald f args _flags)
            (unless (eq f 'mapbacktrace)
              (push (list (if (symbolp f) f (type-of f)) args) fs))))
         (setq neovm--o1-seen (nreverse fs))
         (list (backtrace-frame 0 'neovm--o1-show) (backtrace-frame 1 'neovm--o1-show))))))
  (defalias 'neovm--o1-inner
    (byte-compile (lambda (x) (if (eq x 'show) (neovm--o1-show) (+ x 1)))))
  (defalias 'neovm--o1-outer
    (byte-compile (lambda (x y) (if y (neovm--o1-inner x) 0))))
  (defalias 'neovm--o1-mid3
    (byte-compile (lambda (a b c) (list (neovm--o1-inner a) b c))))
  (defalias 'neovm--o1-top (byte-compile (lambda (x) (neovm--o1-mid3 x 1 2))))
  (dotimes (i 6000) (neovm--o1-outer i 1) (neovm--o1-top i))
  (list (neovm--o1-outer 'show 7) (seq-take neovm--o1-seen 3)
        (neovm--o1-top 'show) (seq-take neovm--o1-seen 3)))"#;
    let expect = expect_test::expect![[
        r#""OK (((t neovm--o1-show) (t neovm--o1-inner show)) ((neovm--o1-show nil) (neovm--o1-inner (show)) (neovm--o1-outer (show 7))) (((t neovm--o1-show) (t neovm--o1-inner show)) 1 2) ((neovm--o1-show nil) (neovm--o1-inner (show)) (neovm--o1-mid3 (show 1 2))))""#
    ]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

/// O2: `called-interactively-p` and a `backtrace-frame` BASE lookup through
/// compiled wrappers, both of which walk frames by function symbol.
#[test]
fn oracle_jit_speculated_calls_keep_called_interactively_p_and_frame_bases() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defalias 'neovm--o2-inner
    (byte-compile (lambda () (backtrace-frame 1 'neovm--o2-inner))))
  (defalias 'neovm--o2-cmd
    (byte-compile
     (lambda () (interactive) (list (called-interactively-p 'any) (neovm--o2-inner)))))
  (defalias 'neovm--o2-wrap (byte-compile (lambda () (neovm--o2-cmd))))
  (dotimes (_ 6000) (neovm--o2-wrap))
  (list (neovm--o2-wrap) (call-interactively 'neovm--o2-cmd)))"#;
    let expect = expect_test::expect![[r#""OK ((nil (t neovm--o2-cmd)) (t (t neovm--o2-cmd)))""#]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

/// A compiled activation whose symbol is redefined under it, followed by a
/// collection, keeps its function alive, as GNU's bytecode frame does
/// (`fp->fun`, src/bytecode.c:518): the object, held only weakly otherwise,
/// is still in the table.
#[test]
fn oracle_jit_running_function_survives_its_redefinition_and_a_collection() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar neovm--pin-tab (make-hash-table :test 'eq :weakness 'key))
  (defvar neovm--pin-armed nil)
  (defvar neovm--pin-during nil)
  (fset 'neovm--pin-f
        (byte-compile
         (lambda (n)
           (if (= n 0)
               (if neovm--pin-armed
                   (progn
                     (fset 'neovm--pin-f #'ignore)
                     (garbage-collect)
                     (setq neovm--pin-during (hash-table-count neovm--pin-tab))
                     0)
                 0)
             (1+ (neovm--pin-f (1- n)))))))
  (fset 'neovm--pin-g (byte-compile (lambda (n) (neovm--pin-f n))))
  (dotimes (_ 6000) (neovm--pin-g 3))
  (puthash (symbol-function 'neovm--pin-f) t neovm--pin-tab)
  (list (let ((neovm--pin-armed t)) (neovm--pin-g 3)) neovm--pin-during))"#;
    let expect = expect_test::expect![[r#""OK (3 1)""#]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

/// O7: speculated calls of `&rest` callees -- short of the optionals, an
/// empty tail, one and three tail elements, a callee with only `&rest` --
/// bind what the interpreter binds, and the callee's frame records the
/// called symbol with the call's own arguments (GNU `Bcall` records the
/// call before `setup_frame` conses the tail, src/bytecode.c:795, :546).
#[test]
fn oracle_jit_speculated_rest_calls_bind_and_frame_like_the_interpreter() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar neovm--o7-seen nil)
  (defalias 'neovm--o7-f
    (byte-compile
     (lambda (a &optional b &rest r)
       (when (eq a 'show)
         (mapbacktrace
          (lambda (_evald f args _flags)
            (when (and (symbolp f) (null neovm--o7-seen)
                       (string-prefix-p "neovm--o7-" (symbol-name f)))
              (setq neovm--o7-seen (list f args))))))
       (list a b r))))
  (defalias 'neovm--o7-only (byte-compile (lambda (&rest r) (if r (length r) r))))
  (defalias 'neovm--o7-call
    (byte-compile
     (lambda (x)
       (list (neovm--o7-f x) (neovm--o7-f x 2) (neovm--o7-f x 2 3)
             (neovm--o7-f x 2 3 4 5) (neovm--o7-only) (neovm--o7-only x x x x)))))
  (defalias 'neovm--o7-five (byte-compile (lambda (x) (neovm--o7-f x 2 3 4 5))))
  (dotimes (i 6000) (neovm--o7-call i) (neovm--o7-five i))
  (list (neovm--o7-call 1)
        (progn (setq neovm--o7-seen nil) (neovm--o7-five 'show) neovm--o7-seen)))"#;
    let expect = expect_test::expect![[
        r#""OK (((1 nil nil) (1 2 nil) (1 2 (3)) (1 2 (3 4 5)) nil 4) (neovm--o7-f (show 2 3 4 5)))""#
    ]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

/// O8: a speculated call its callee's arity rejects signals GNU's
/// `wrong-number-of-arguments` with the callee's frame already recorded --
/// the called symbol and the call's arguments -- as `Bcall` records it
/// before `setup_frame` checks the arity (src/bytecode.c:795, :539).
#[test]
fn oracle_jit_speculated_call_with_a_rejected_arity_frames_the_symbol() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let form = r#"(progn
  (defvar neovm--o8-seen nil)
  (defalias 'neovm--o8-one (byte-compile (lambda (x) (if x x 0))))
  (defalias 'neovm--o8-caller
    (byte-compile
     (lambda (x y) (if y (with-no-warnings (neovm--o8-one x y)) (neovm--o8-one x)))))
  (dotimes (i 6000) (neovm--o8-caller i nil))
  (list (condition-case err
            (handler-bind
                ((wrong-number-of-arguments
                  (lambda (_err)
                    (let (fs)
                      (mapbacktrace
                       (lambda (_evald f args _flags)
                         (when (and (symbolp f)
                                    (string-prefix-p "neovm--o8-" (symbol-name f)))
                           (push (list f args) fs))))
                      (setq neovm--o8-seen (nreverse fs))))))
              (neovm--o8-caller 1 2))
          (error err))
        neovm--o8-seen))"#;
    let expect = expect_test::expect![[
        r#""OK ((wrong-number-of-arguments (1 . 1) 2) ((neovm--o8-one (1 2)) (neovm--o8-caller (1 2))))""#
    ]];
    crate::common::assert_oracle_parity_with_env_expect(form, JIT_ENV, expect);
}

#[derive(Clone, Copy, Debug, Default)]
struct NmjitWitnessDeltaMin {
    dispatches: u64,
    poll_hits: u64,
    call_transitions: u64,
}

/// Helper running a pure Elisp form (`setup_form` followed by `tested_form`)
/// against both attested GNU Emacs 31.1 and Neomacs in an open live parallel
/// era (`NEOVM_THREADS=green`, `NEOVM_NMJIT_ERA=1`, `NEOVM_NMJIT_BG=off`).
/// Captures a before/after counter DELTA strictly around `tested_form` (never
/// counting warm-up inside `setup_form`) via an out-of-band witness file so
/// every parity row proves the tested call itself executed compiled `nmjit`.
fn assert_nmjit_parity_with_witness(
    setup_form: &str,
    tested_form: &str,
    min: NmjitWitnessDeltaMin,
    expected: expect_test::Expect,
) {
    const ERA_PRELUDE: &str = r#"(when (and (getenv "NEOVM_NMJIT_ERA")
                                            (fboundp 'neomacs-make-parallel-thread))
  (thread-join (neomacs-make-parallel-thread (lambda () 'era-open) "nmjit-oracle-era")))"#;

    let dir = tempfile::tempdir().expect("nmjit oracle witness tempdir");
    let witness_path = dir
        .path()
        .join("witness.txt")
        .to_string_lossy()
        .into_owned();
    let arm: &[(&str, &str)] = &[
        ("NEOVM_THREADS", "green"),
        ("NEOVM_NMJIT_ERA", "1"),
        ("NEOVM_NMJIT_BG", "off"),
        ("NEOVM_NMJIT_WITNESS", witness_path.as_str()),
    ];
    let wrapped = format!(
        r#"(eval
  '(progn
     {ERA_PRELUDE}
     {setup_form}
     (let ((neovm--nmjit-before-disp 0)
           (neovm--nmjit-before-polls 0)
           (neovm--nmjit-before-calls 0))
       (when (and (getenv "NEOVM_NMJIT_ERA")
                  (fboundp 'neomacs-parallel-stats))
         (let ((st (funcall 'neomacs-parallel-stats)))
           (setq neovm--nmjit-before-disp (or (plist-get st :nmjit-dispatches) 0)
                 neovm--nmjit-before-polls (or (plist-get st :nmjit-poll-hits) 0)
                 neovm--nmjit-before-calls (or (plist-get st :nmjit-call-transitions) 0))))
       (prog1
           {tested_form}
         (when (and (getenv "NEOVM_NMJIT_ERA")
                    (fboundp 'neomacs-parallel-stats))
           (let* ((path (getenv "NEOVM_NMJIT_WITNESS"))
                  (st (funcall 'neomacs-parallel-stats))
                  (d-disp (- (or (plist-get st :nmjit-dispatches) 0) neovm--nmjit-before-disp))
                  (d-polls (- (or (plist-get st :nmjit-poll-hits) 0) neovm--nmjit-before-polls))
                  (d-calls (- (or (plist-get st :nmjit-call-transitions) 0) neovm--nmjit-before-calls)))
             (when path
               (with-temp-file path
                 (insert (format "nmjit_dispatches_delta=%s\nnmjit_poll_hits_delta=%s\nnmjit_call_transitions_delta=%s\n"
                                 d-disp d-polls d-calls)))))))))
  t)"#
    );
    crate::common::assert_oracle_parity_under_envs_expect(&wrapped, &[arm], expected);

    if std::env::var("NEOVM_ORACLE_MODE").as_deref() == Ok("refresh") {
        return;
    }

    let witness = std::fs::read_to_string(&witness_path)
        .unwrap_or_else(|err| panic!("nmjit oracle arm left no witness at {witness_path} ({err})"));
    let parse_field = |key: &str| -> u64 {
        witness
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or_else(|| panic!("malformed nmjit witness (missing {key}): {witness:?}"))
    };
    let d_disp = parse_field("nmjit_dispatches_delta=");
    let d_polls = parse_field("nmjit_poll_hits_delta=");
    let d_calls = parse_field("nmjit_call_transitions_delta=");
    assert!(
        d_disp >= min.dispatches,
        "expected tested call nmjit_dispatches_delta >= {}, got {d_disp} (witness={witness:?})",
        min.dispatches
    );
    assert!(
        d_polls >= min.poll_hits,
        "expected tested call nmjit_poll_hits_delta >= {}, got {d_polls} (witness={witness:?})",
        min.poll_hits
    );
    assert!(
        d_calls >= min.call_transitions,
        "expected tested call nmjit_call_transitions_delta >= {}, got {d_calls} (witness={witness:?})",
        min.call_transitions
    );
}

/// B1 (`src/bytecode.c:781`): GNU executes `maybe_quit()` before EVERY `Bcall`.
/// When a Lisp callee sets `quit-flag` inside a hot loop that invokes a compiled
/// straight-line leaf via `DirectCall`, the leaf MUST NOT run on that iteration.
#[test]
fn oracle_nmjit_direct_call_honors_quit_flag_before_callee() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let setup = r#"(defalias 'neovm--nmjit-b1-leaf
       (make-byte-code 257
         (apply #'unibyte-string
           (append '(137 192 72)
                   (apply #'append (make-list 12 '(193 92 193 90)))
                   '(84 1 192 2 73 135)))
         [0 1] 10))
     (defalias 'neovm--nmjit-b1-arm
       (byte-compile (lambda () (setq quit-flag t) nil)))
     (defalias 'neovm--nmjit-b1-caller
       (byte-compile
        (lambda (v n)
          (let ((i 0))
            (while (< i n)
              (if (= i 5000) (neovm--nmjit-b1-arm))
              (neovm--nmjit-b1-leaf v)
              (aset v 1 i)
              (setq i (1+ i))))
          v)))
     ;; Warm both leaf and caller past hot_threshold (1000 calls) so DirectCall is active.
     (let ((warm (vector 0 0)))
       (dotimes (_ 1100) (neovm--nmjit-b1-leaf warm))
       (dotimes (_ 1100) (neovm--nmjit-b1-caller warm 2)))"#;
    let tested = r#"(let ((v (vector 0 0)))
       (condition-case nil
           (neovm--nmjit-b1-caller v 10000)
         (quit (aref v 0))))"#;
    let expect = expect_test::expect![[r#""OK 5000""#]];
    assert_nmjit_parity_with_witness(
        setup,
        tested,
        NmjitWitnessDeltaMin {
            dispatches: 0,
            poll_hits: 0,
            call_transitions: 1,
        },
        expect,
    );
}

/// B1' (`src/bytecode.c:861-866`): GNU checks `maybe_quit()` at loop back-edges.
/// When a `CallGeneral` callee sets `quit-flag` inside a compiled loop with NO
/// other call on the loop path, reloading `v_poll_ptr` after the call transition
/// ensures the back-edge poll fires `quit` promptly (matching GNU's <= 256
/// back-edge quit window instead of running to `n`).
#[test]
fn oracle_nmjit_back_edge_honors_quit_flag_after_call_general() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let setup = r#"(defalias 'neovm--nmjit-b1p-arm
       (byte-compile (lambda () (setq quit-flag t) nil)))
     (defalias 'neovm--nmjit-b1p-loop
       (byte-compile
        (lambda (v n)
          (let ((i 0))
            (while (< i n)
              (if (= i 5000) (neovm--nmjit-b1p-arm))
              (aset v 1 i)
              (setq i (1+ i)))
            (aref v 1)))))
     ;; Warm past hot_threshold (1000 calls) so loop executes natively.
     (let ((warm (vector 0 0)))
       (dotimes (_ 1100) (neovm--nmjit-b1p-loop warm 2)))"#;
    let tested = r#"(let ((v (vector 0 0)))
       (condition-case nil
           (progn (neovm--nmjit-b1p-loop v 10000) 'ran-to-end)
         (quit (let ((last (aref v 1)))
                 (and (>= last 5000) (<= last 5256))))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_nmjit_parity_with_witness(
        setup,
        tested,
        NmjitWitnessDeltaMin {
            dispatches: 1,
            poll_hits: 1,
            call_transitions: 1,
        },
        expect,
    );
}

/// S1 (`src/bytecode.c:783-788`): GNU's `Bcall` depth overflow signals
/// `(error "Lisp nesting exceeds ‘max-lisp-eval-depth’")`, NOT
/// `(excessive-lisp-nesting N)`.
#[test]
fn oracle_nmjit_call_general_depth_overflow_matches_gnu_error() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let setup = r#"(defalias 'neovm--nmjit-s1-rec
       (byte-compile
        (lambda (n v)
          (let ((i 0))
            (while (< i 20)
              (aset v 0 n)
              (setq i (1+ i))))
          (if (<= n 0) 0 (neovm--nmjit-s1-rec (1- n) v)))))
     ;; Warm past hot_threshold (1000 calls) into open-era nmjit before
     ;; overflowing max-lisp-eval-depth.
     (let ((warm (vector 0)))
       (dotimes (_ 1100) (neovm--nmjit-s1-rec 0 warm)))"#;
    let tested = r#"(let ((max-lisp-eval-depth 120))
       (condition-case e
           (neovm--nmjit-s1-rec 100000 (vector 0))
         (error e)))"#;
    let expect =
        expect_test::expect![[r#""OK (error \"Lisp nesting exceeds ‘max-lisp-eval-depth’\")""#]];
    assert_nmjit_parity_with_witness(
        setup,
        tested,
        NmjitWitnessDeltaMin {
            dispatches: 0,
            poll_hits: 0,
            call_transitions: 1,
        },
        expect,
    );
}
