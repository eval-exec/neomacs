//! PVM step 5a: a parallel owner reads plain special variables without a
//! ticket (`parallel_exec::plain_reads`), and a byte-code body runs
//! owner-locally only when every variable opcode in it is a `varref` of an
//! admitted variable (`owner_ports::body_verdict`); any other body runs whole
//! under one ticket per call, with a typed, counted reason.
//!
//! The byte strings are GNU bytecode (bytecode.c opcodes), hand-assembled
//! through `make-byte-code` as in `owner_local_test`, so the rows do not
//! depend on `bytecomp` in the unit runtime. Each is the code GNU's compiler
//! emits for the lexical form in its comment (a `let`-bound counter lives on
//! the stack, so only the specials are variable opcodes). `p5a-last` is
//!
//! ```elisp
//! (lambda (n) (let ((acc nil) (i 0)) (while (< i n) (setq acc SYM) (setq i (1+ i))) acc))
//! ```
//!
//! one `varref` of SYM per iteration (byte 10, `Bvarref+2`), returning SYM's
//! last value. Its constants are `[nil 0 SYM]`.

use super::driver_core::{
    OwnerEntryRefusal, PlainRefusal, TicketEscapeClass, TurnStatsSnapshot, VarBodyOp,
};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;

fn green_context() -> Context {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.start_green_threads()
        .expect("start Green threads on Main");
    ctx
}

fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let val = ctx
        .eval_str(src)
        .unwrap_or_else(|err| panic!("eval failed for `{src}`: {err:?}"));
    print_value(&val)
}

const PRELUDE: &str = r#"(progn
  (fset 'p4-bc (lambda (arglist bytes consts depth)
                 (make-byte-code arglist (apply #'unibyte-string bytes) consts depth)))
  ;; (lambda () (FN . ARGS)) as a 0-arg byte-code thread function.
  (fset 'p4-thunk
        (lambda (fn &rest args)
          (let* ((n (length args)) (k n) (bytes nil))
            (while (>= k 0) (setq bytes (cons (+ 192 k) bytes)) (setq k (1- k)))
            (p4-bc 0 (append bytes (list (+ 32 n) 135)) (vconcat (cons fn args)) (+ n 2)))))
  (fset 'p4-run
        (lambda (fn &rest args)
          (let ((th (neomacs-make-parallel-thread (apply #'p4-thunk fn args) "p5a")))
            (list (condition-case e (thread-join th) (error (list 'join-error e)))
                  (neomacs-thread-parallel-p th)))))
  ;; The `p5a-last' loop over SYM (module documentation).
  (fset 'p5a-last
        (lambda (sym)
          (p4-bc 257 '(192 193 137 3 87 131 15 0 10 178 2 84 130 2 0 1 135)
                 (vector nil 0 sym) 5)))
  (defvar p5a-g 41)
  (fset 'p5a-last-g (p5a-last 'p5a-g))
  ;; Warm the callee's iterative admission cell on Main, as
  ;; `owner_local_test' does.
  (p5a-last-g 1)
  ;; The rows' dynamic `let' variables get their own projections now: the
  ;; first binding of a void variable leaves the shared VOID descriptor and
  ;; moves the shape clock, which would make an owner running beside that
  ;; `let' take one `:stale-generation' ticket.
  (setq th nil a nil b nil e nil fn nil args nil r nil l nil ok nil)
  t)"#;

fn with_prelude() -> Context {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, PRELUDE), "t");
    ctx
}

fn stats(ctx: &Context) -> TurnStatsSnapshot {
    ctx.parallel_turn_stats_snapshot().unwrap_or_default()
}

/// The per-op `varref`/`varset`/`varbind`/`unbind` refusal deltas between
/// two snapshots (`:plain-refusals`).
fn refusals(before: &TurnStatsSnapshot, after: &TurnStatsSnapshot) -> Vec<(PlainRefusal, u64)> {
    PlainRefusal::ALL
        .into_iter()
        .map(|reason| {
            let i = reason as usize;
            (reason, after.plain_refusals[i] - before.plain_refusals[i])
        })
        .filter(|(_, n)| *n != 0)
        .collect()
}

/// The whole-body refusal deltas by variable opcode (`:var-body-refusals`).
fn var_body(before: &TurnStatsSnapshot, after: &TurnStatsSnapshot) -> Vec<(VarBodyOp, u64)> {
    VarBodyOp::ALL
        .into_iter()
        .map(|op| {
            let i = op as usize;
            (op, after.var_body_refusals[i] - before.var_body_refusals[i])
        })
        .filter(|(_, n)| *n != 0)
        .collect()
}

/// The `varref` share of the whole-body refusals, by the variable's reason
/// (`:var-body-varref-refusals`).
fn var_body_varref(
    before: &TurnStatsSnapshot,
    after: &TurnStatsSnapshot,
) -> Vec<(PlainRefusal, u64)> {
    PlainRefusal::ALL
        .into_iter()
        .map(|reason| {
            let i = reason as usize;
            (
                reason,
                after.var_body_varref_refusals[i] - before.var_body_varref_refusals[i],
            )
        })
        .filter(|(_, n)| *n != 0)
        .collect()
}

fn specials_escapes(before: &TurnStatsSnapshot, after: &TurnStatsSnapshot) -> u64 {
    let i = TicketEscapeClass::Specials as usize;
    after.escape_class_count[i] - before.escape_class_count[i]
}

fn entry_refusals(
    before: &TurnStatsSnapshot,
    after: &TurnStatsSnapshot,
    reason: OwnerEntryRefusal,
) -> u64 {
    let i = reason as usize;
    after.entry_refusals[i] - before.entry_refusals[i]
}

/// Open the era and run one owner first, so the measured runs see warm
/// admission cells and a published table.
fn open_era(ctx: &mut Context) {
    assert_eq!(eval_printed(ctx, "(p4-run 'p5a-last-g 1)"), "(41 t)");
}

/// The headline row: N `varref`s of an admitted special on an owner run
/// with no ticket at all and give the right value; nothing is refused. The
/// body's admission memo holds the "admitted reads" answer for the current
/// shape clock, and a second run classifies nothing again.
#[test]
fn p5a_owner_varref_loop_of_an_admitted_special_takes_no_ticket() {
    use super::super::parallel_exec::owner_ports::{
        MemoAnswer, OwnerAdmissionKey, callee_admission_scans_for_test, memo_answer_for_test,
    };
    use super::super::parallel_exec::plain_reads::owner_read_hits_for_test;
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 5000;
    let before = stats(&ctx);
    let hits_before = owner_read_hits_for_test();
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})")),
        "(41 t)"
    );
    let after = stats(&ctx);
    let hits_after = owner_read_hits_for_test();
    // Every read was served by the resolved slot (lead #23240), none by the
    // table read: the slot path is what this row measures, not only the
    // value (the table read returns the same value with no ticket).
    assert_eq!(
        (hits_after.0 - hits_before.0, hits_after.1 - hits_before.1),
        (n, 0),
        "(resolved-slot hits, table-read hits)"
    );
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    assert_eq!(after.escapes - before.escapes, 0, "{after:?}");
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 8 * n,
        "the loop's opcodes ran owner-locally: {after:?}"
    );
    let g = neovm_value::intern::intern("p5a-g");
    assert_eq!(ctx.plain_shape_for_test(g), Ok(()));
    let table = ctx
        .plain_admission_table_for_test()
        .expect("the spawn published a table");
    assert!(table.admitted_len_for_test() > 0);
    let function = ctx
        .eval_str("(symbol-function 'p5a-last-g)")
        .expect("symbol-function");
    let bc = function
        .bytecode_data_if_materialized()
        .expect("p5a-last-g is compiled");
    assert_eq!(
        memo_answer_for_test(bc, OwnerAdmissionKey::current(&ctx.obarray)),
        Some(MemoAnswer::AdmittedVars)
    );
    let scans = callee_admission_scans_for_test();
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})")),
        "(41 t)"
    );
    assert_eq!(
        callee_admission_scans_for_test() - scans,
        1,
        "the memo under the current key answered for the reader; only the \
         fresh thunk `p4-run` makes was classified, at its entry"
    );
    ctx.green_teardown();
}

/// The mutation control for the headline row: a classifier forced to refuse
/// every shape keeps the body off the owner: it runs whole under ONE
/// ticket (one specials escape, not one per `varref`), counted as a `varref`
/// body refusal (`:unadmitted`), and the Lisp result is identical.
#[test]
fn p5a_forced_refusal_runs_the_body_whole_under_one_ticket_with_the_identical_result() {
    use crate::emacs_core::eval::parallel_exec::plain_reads::force_unadmitted_for_test;
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 300;
    force_unadmitted_for_test(true);
    ctx.obarray.note_variable_shape_change_for_test();
    assert!(ctx.publish_plain_admission_if_stale());
    let before = stats(&ctx);
    let out = eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})"));
    let after = stats(&ctx);
    force_unadmitted_for_test(false);
    assert_eq!(out, "(41 t)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarRef, 1)],
        "{after:?}"
    );
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::Unadmitted, 1)],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 1, "{after:?}");
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p5a-last-g {n})")),
        "41",
        "Main's serial answer"
    );
    ctx.green_teardown();
}

/// Each refused shape: a body reading it runs whole under one ticket per
/// call, counted under the shape's reason, and the Lisp result is Main's.
/// One owner calls the reader three times: three tickets, not one per read.
#[test]
fn p5a_each_refused_shape_runs_its_reader_whole_under_one_ticket_per_call() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-bl 'bl-default)
           (make-variable-buffer-local 'p5a-bl)
           (defvar p5a-base 'base-value)
           (defvaralias 'p5a-al 'p5a-base)
           (defvar p5a-w 'watched-value)
           (add-variable-watcher 'p5a-w (lambda (&rest _) nil))
           (fset 'p5a-last-bl (p5a-last 'p5a-bl))
           (fset 'p5a-last-al (p5a-last 'p5a-al))
           (fset 'p5a-last-w (p5a-last 'p5a-w))
           (fset 'p5a-last-k (p5a-last :p5a-k))
           (fset 'p5a-last-cfs (p5a-last 'case-fold-search))
           (fset 'p5a-last-depth (p5a-last 'max-lisp-eval-depth))
           (p5a-last-bl 1) (p5a-last-al 1) (p5a-last-w 1) (p5a-last-k 1)
           (p5a-last-cfs 1) (p5a-last-depth 1)
           ;; (lambda () (list (F 10) (F 10) (F 10))):
           ;; Const0 F, Const1 10, Bcall1, three times, Blist3, Return.
           (fset 'p5a-thrice
                 (lambda (f) (p4-bc 0 '(192 193 33 192 193 33 192 193 33 69 135) (vector f 10) 4)))
           t)",
    );
    open_era(&mut ctx);
    // A C `DEFVAR` that is neither per-buffer nor host-mirrored: the first
    // of these the classifier refuses as forwarded.
    let forwarded = [
        "gc-cons-threshold",
        "print-length",
        "debug-on-error",
        "load-path",
        "standard-output",
    ]
    .into_iter()
    .find(|name| {
        ctx.plain_shape_for_test(neovm_value::intern::intern(name)) == Err(PlainRefusal::Forwarded)
    })
    .expect("a forwarded C variable");
    eval_printed(
        &mut ctx,
        &format!("(progn (fset 'p5a-last-fwd (p5a-last '{forwarded})) (p5a-last-fwd 1))"),
    );
    for (function, reason) in [
        ("p5a-last-bl", PlainRefusal::BufferLocal),
        ("p5a-last-al", PlainRefusal::Alias),
        ("p5a-last-w", PlainRefusal::Watched),
        ("p5a-last-k", PlainRefusal::Constant),
        // A `DEFVAR_PER_BUFFER` variable is a buffer-local record here.
        ("p5a-last-cfs", PlainRefusal::BufferLocal),
        // A host-mirrored C variable.
        ("p5a-last-depth", PlainRefusal::HostProjected),
        ("p5a-last-fwd", PlainRefusal::Forwarded),
    ] {
        let main = eval_printed(&mut ctx, &format!("({function} 10)"));
        let before = stats(&ctx);
        let owner = eval_printed(
            &mut ctx,
            &format!(
                "(let ((th (neomacs-make-parallel-thread (p5a-thrice '{function}) \"p5a-3\")))
                   (thread-join th))"
            ),
        );
        let after = stats(&ctx);
        assert_eq!(owner, format!("({main} {main} {main})"), "{function}");
        assert_eq!(refusals(&before, &after), [], "{function}: {after:?}");
        assert_eq!(
            var_body(&before, &after),
            [(VarBodyOp::VarRef, 3)],
            "{function}: {after:?}"
        );
        assert_eq!(
            var_body_varref(&before, &after),
            [(reason, 3)],
            "{function}: {after:?}"
        );
        assert_eq!(specials_escapes(&before, &after), 3, "{function}");
        // The same count through `neomacs-parallel-stats'.
        let key = reason.keyword_name();
        let total = eval_printed(
            &mut ctx,
            &format!(
                "(plist-get (plist-get (neomacs-parallel-stats) :var-body-varref-refusals) {key})"
            ),
        );
        assert_eq!(
            total,
            after.var_body_varref_refusals[reason as usize].to_string()
        );
    }
    ctx.green_teardown();
}

/// GNU (`src/thread.c:87-127`): a thread does not see its creator's `let`.
/// The owner reads the canonical value owner-locally while Main's `let` is
/// in force.
#[test]
fn p5a_owner_does_not_see_its_creators_let_and_reads_without_a_ticket() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(let ((p5a-g 7)) (list p5a-g (car (p4-run 'p5a-last-g 20)) p5a-g))"
        ),
        "(7 41 7)"
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// A thread function that binds an admitted special: since PVM step 5b it
/// is admitted and runs owner-locally (it ran whole under one ticket,
/// `:variable-op` / `:varbind`, in step 5a), and its reads see the binding
/// while Main's global is unchanged.
#[test]
fn p5a_a_thread_function_that_binds_an_admitted_special_runs_owner_locally() {
    let mut ctx = with_prelude();
    // (lambda () (let ((p5a-g 99)) (p5a-last-g 10))):
    // Const0 99, Bvarbind1, Const2 p5a-last-g, Const3 10, Bcall1, Bunbind1, Return.
    eval_printed(
        &mut ctx,
        "(fset 'p5a-let-g (p4-bc 0 '(192 25 194 195 33 41 135) [99 p5a-g p5a-last-g 10] 3))",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-let-g) \"p5a-let\")))
           (list (thread-join th) (neomacs-thread-parallel-p th) p5a-g))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "(99 t 41)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    assert_eq!(
        entry_refusals(&before, &after, OwnerEntryRefusal::VariableOp),
        0,
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    ctx.green_teardown();
}

/// R-Q1: a `setq` of a special is never owner-local before step 5c, so a
/// body with one runs whole under one ticket, typed `:varset`, a global
/// `setq` and a `setq` of the body's own `let` alike (since step 5b the
/// `varbind` before it is admitted, so the `varset` is the reason).
#[test]
fn p5a_a_setq_body_runs_whole_under_one_ticket_typed_varset() {
    let mut ctx = with_prelude();
    // (lambda () (setq p5a-g 5) p5a-g): Const0 5, Bvarset1, Bvarref1, Return.
    // (lambda () (let ((p5a-g 99)) (setq p5a-g 6) p5a-g)):
    // Const0 99, Bvarbind1, Const2 6, Bvarset1, Bvarref1, Bunbind1, Return.
    eval_printed(
        &mut ctx,
        "(progn
           (fset 'p5a-set-g (p4-bc 0 '(192 17 9 135) [5 p5a-g] 2))
           (fset 'p5a-let-set-g (p4-bc 0 '(192 25 194 17 9 41 135) [99 p5a-g 6] 2))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-set-g) \"p5a-set\")))
           (list (thread-join th) p5a-g))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "(5 5)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarSet, 1)],
        "{after:?}"
    );
    let before = after;
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-let-set-g) \"p5a-lset\")))
           (list (thread-join th) p5a-g))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "(6 5)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarSet, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// The MEDIUM-1 storm row: `(dotimes (_ n) (setq p5a-gs (1+ p5a-gs)))` as
/// byte-code, called once by an owner with N = 1000, runs whole under ONE
/// ticket (one specials escape, not N), typed `:varset`, with the right
/// value.
///
/// ```elisp
/// (lambda (n) (let ((i 0)) (while (< i n) (setq p5a-gs (1+ p5a-gs)) (setq i (1+ i))) p5a-gs))
/// ```
/// Const0 0; L1: Bdup, Bstack_ref2, Blss, Bgotoifnil END; Bvarref1, Badd1,
/// Bvarset1, Badd1, Bgoto L1; END: Bvarref1, Return.
#[test]
fn p5a_a_global_setq_loop_runs_whole_under_one_ticket_per_call() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (defvar p5a-gs 0)
                (fset 'p5a-gsetq (p4-bc 257 '(192 137 2 87 131 14 0 9 84 17 84 130 1 0 9 135)
                                        [0 p5a-gs] 4))
                (p5a-gsetq 1) (setq p5a-gs 0) t)",
    );
    open_era(&mut ctx);
    let n = 1000;
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        &format!("(list (car (p4-run 'p5a-gsetq {n})) p5a-gs)"),
    );
    let after = stats(&ctx);
    assert_eq!(out, format!("({n} {n})"));
    assert_eq!(specials_escapes(&before, &after), 1, "{after:?}");
    assert!(
        after.escapes - before.escapes <= 2,
        "one whole-callee ticket (and at most the cold memo's warm ticket), not {n}: {after:?}"
    );
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarSet, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// The second storm row: `(dotimes (_ n) (let ((case-fold-search nil))
/// (p5a-foo)))` as byte-code runs whole under one ticket per call (it took
/// two per iteration), typed `:varbind` (a buffer-local variable: its `let`
/// is not owner-local in step 5b either).
///
/// ```elisp
/// (lambda (n) (let ((i 0)) (while (< i n) (let ((case-fold-search nil)) (p5a-foo)) (setq i (1+ i))) i))
/// ```
/// Const0 0; L1: Bdup, Bstack_ref2, Blss, Bgotoifnil END; Const1 nil,
/// Bvarbind2, Const3 p5a-foo, Bcall0, Bdiscard, Bunbind1, Badd1, Bgoto L1;
/// END: Return.
#[test]
fn p5a_a_let_of_case_fold_search_loop_runs_whole_under_one_ticket_per_call() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (fset 'p5a-foo (p4-bc 0 '(192 135) [1] 1))
                (fset 'p5a-cfs-loop
                      (p4-bc 257 '(192 137 2 87 131 17 0 193 26 195 32 136 41 84 130 1 0 135)
                             [0 nil case-fold-search p5a-foo] 4))
                (p5a-cfs-loop 1) t)",
    );
    open_era(&mut ctx);
    let n = 1000;
    for call in 0..2 {
        let before = stats(&ctx);
        let out = eval_printed(&mut ctx, &format!("(p4-run 'p5a-cfs-loop {n})"));
        let after = stats(&ctx);
        assert_eq!(out, format!("({n} t)"), "call {call}");
        assert_eq!(
            specials_escapes(&before, &after),
            1,
            "call {call}: {after:?}"
        );
        assert_eq!(refusals(&before, &after), [], "call {call}: {after:?}");
        assert_eq!(
            var_body(&before, &after),
            [(VarBodyOp::VarBind, 1)],
            "call {call}: {after:?}"
        );
    }
    ctx.green_teardown();
}

/// K2: a body that reads a void variable is refused (`:void`), runs whole
/// under one ticket and signals `void-variable` on the serial path; as in
/// GNU (`src/thread.c:754-758`, `:1118-1144`), the error is the thread's
/// last error and `thread-join` returns nil (only `thread-signal` makes a
/// join signal).
#[test]
fn p5a_owner_void_read_signals_void_variable_and_join_returns_nil() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (defvar p5a-void) (fset 'p5a-last-void (p5a-last 'p5a-void)) t)",
    );
    open_era(&mut ctx);
    eval_printed(&mut ctx, "(thread-last-error t)");
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (p4-thunk 'p5a-last-void 3) \"p5a-void\")))
           (list (condition-case e (thread-join th) (error (list 'join-error e)))
                 (thread-last-error t)))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "(nil (void-variable p5a-void))");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::Void, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// Shape transition by Main inside one admitted body: the owner reads a
/// plain special, waits (under a ticket) while Main makes it buffer-local
/// and sets the local, then reads again. The second read finds the shape
/// clock moved past the body's admission, takes the per-op fail-safe ticket
/// (`:stale-generation`) and returns the buffer-local value, as GNU's
/// thread in that buffer does. A reader called afterwards is refused as
/// buffer-local and runs whole under one ticket.
#[test]
fn p5a_make_local_variable_by_main_between_owner_reads_escapes_the_next_read() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-stage nil)
           (defvar p5a-s 'global)
           (fset 'p5a-wait (lambda ()
                             (setq p5a-stage 'waiting)
                             (while (null (eq p5a-stage 'go)) (thread-yield))
                             'waited))
           ;; (lambda () (list p5a-s (p5a-wait) p5a-s)):
           ;; Bvarref0, Const1 p5a-wait, Bcall0, Bvarref0, Blist3, Return.
           (fset 'p5a-around-wait (p4-bc 0 '(8 193 32 8 69 135) [p5a-s p5a-wait] 4))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-around-wait) \"p5a-mlv\")))
           (while (null (eq p5a-stage 'waiting)) (thread-yield))
           (make-local-variable 'p5a-s)
           (setq p5a-s 'local)
           (setq p5a-stage 'go)
           (list (thread-join th) (neomacs-thread-parallel-p th) (default-value 'p5a-s)))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((global waited local) t global)");
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    eval_printed(
        &mut ctx,
        "(fset 'p5a-last-s (p5a-last 'p5a-s)) (p5a-last-s 1)",
    );
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(car (p4-run 'p5a-last-s 4))"),
        "local"
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::BufferLocal, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// A shape change between two calls re-admits: an owner calls an admitted
/// reader of `p5a-x` (no ticket), waits under a ticket while Main makes
/// `p5a-x` buffer-local, and calls the reader again. The reader's memo is
/// keyed on the shape clock, so the second call is classified again: the
/// owner's table is behind the clock, so the call runs whole under one ticket
/// (`:stale-generation`, which republishes), with the buffer-local value.
/// The next call is refused as buffer-local from the memo.
#[test]
fn p5a_a_shape_change_between_two_calls_re_admits_the_callee() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-stage2 nil)
           (defvar p5a-x 'global)
           (fset 'p5a-last-x (p5a-last 'p5a-x))
           (p5a-last-x 1)
           (fset 'p5a-wait2 (lambda ()
                              (setq p5a-stage2 'waiting)
                              (while (null (eq p5a-stage2 'go)) (thread-yield))
                              'waited))
           ;; (lambda () (list (p5a-last-x 3) (p5a-wait2) (p5a-last-x 3))):
           ;; Const0, Const1 3, Bcall1, Const2, Bcall0, Const0, Const1, Bcall1,
           ;; Blist3, Return.
           (fset 'p5a-call-wait-call
                 (p4-bc 0 '(192 193 33 194 32 192 193 33 69 135) [p5a-last-x 3 p5a-wait2] 5))
           t)",
    );
    open_era(&mut ctx);
    // Warm the reader's memo under the current key on an owner.
    assert_eq!(
        eval_printed(&mut ctx, "(p4-run 'p5a-last-x 3)"),
        "(global t)"
    );
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-call-wait-call) \"p5a-re\")))
           (while (null (eq p5a-stage2 'waiting)) (thread-yield))
           (make-local-variable 'p5a-x)
           (setq p5a-x 'local)
           (setq p5a-stage2 'go)
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((global waited local) t)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarRef, 1)],
        "{after:?}"
    );
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    let before = after;
    assert_eq!(
        eval_printed(&mut ctx, "(p4-run 'p5a-last-x 3)"),
        "(local t)"
    );
    let after = stats(&ctx);
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::BufferLocal, 1)],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 1, "{after:?}");
    ctx.green_teardown();
}

/// Shape transition by an owner under its ticket: the owner's own
/// `add-variable-watcher` (a serial call) moves the clock, and its next read
/// of the variable escapes (`:stale-generation`) with the right value.
#[test]
fn p5a_add_variable_watcher_under_an_owner_ticket_escapes_the_next_read() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-s2 'plain)
           (fset 'p5a-watch (lambda ()
                              (add-variable-watcher 'p5a-s2 (lambda (&rest _) nil))
                              'watching))
           ;; (lambda () (list p5a-s2 (p5a-watch) p5a-s2))
           (fset 'p5a-around-watch (p4-bc 0 '(8 193 32 8 69 135) [p5a-s2 p5a-watch] 4))
           (fset 'p5a-last-s2 (p5a-last 'p5a-s2))
           (p5a-last-s2 1)
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-around-watch) \"p5a-aw\")))
           (list (thread-join th) (neomacs-thread-parallel-p th)))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((plain watching plain) t)");
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    let before = after;
    assert_eq!(
        eval_printed(&mut ctx, "(car (p4-run 'p5a-last-s2 3))"),
        "plain"
    );
    let after = stats(&ctx);
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::Watched, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// Main changes the global (`setq`, `set-default`) between owner runs: each
/// owner reads the value in force when it ran, owner-locally (a value write
/// does not move the shape clock).
#[test]
fn p5a_main_changes_the_global_between_owner_runs() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (progn (setq p5a-g 1) (car (p4-run 'p5a-last-g 50)))
                   (progn (set-default 'p5a-g 2) (car (p4-run 'p5a-last-g 50)))
                   (progn (setq p5a-g 3) (car (p4-run 'p5a-last-g 50))))"
        ),
        "(1 2 3)"
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// Two owners read the same special concurrently while Main `set-default`s
/// it between their runs. Every owner returns the value set before it
/// started, and no read takes a ticket.
#[test]
fn p5a_two_owners_read_one_special_concurrently_across_main_set_defaults() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (defvar p5a-shared 0) (fset 'p5a-last-shared (p5a-last 'p5a-shared))
                (p5a-last-shared 1) t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    for round in 1..=4 {
        let value = round * 100;
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(progn
                   (set-default 'p5a-shared {value})
                   (let ((a (neomacs-make-parallel-thread (p4-thunk 'p5a-last-shared 3000) \"p5a-a\"))
                         (b (neomacs-make-parallel-thread (p4-thunk 'p5a-last-shared 3000) \"p5a-b\")))
                     (list (thread-join a) (thread-join b)
                           (neomacs-thread-parallel-p a) (neomacs-thread-parallel-p b))))"
            ),
        );
        assert_eq!(out, format!("({value} {value} t t)"));
    }
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// The concurrent-writer row (NIT-3; run under TSan with the default
/// filter): an owner reads a special in a loop, owner-locally, while Main
/// `set-default`s it under its own turn. Every read sees the old or the new
/// value, never anything else, and no read takes a ticket.
///
/// ```elisp
/// (lambda (n)
///   (let ((i 0) (old 0) (new 0) (bad 0))
///     (while (< i n)
///       (let ((v p5a-cw))
///         (if (eq v 'old) (setq old (1+ old))
///           (if (eq v 'new) (setq new (1+ new)) (setq bad (1+ bad)))))
///       (setq i (1+ i)))
///     (list old new bad)))
/// ```
/// Constants `[0 p5a-cw old new]`; the counters live on the stack.
#[test]
fn p5a_owner_reads_see_old_or_new_across_a_concurrent_main_set_default() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-cw 'old)
           (fset 'p5a-count-cw
                 (p4-bc 257 '(192 192 192 192 3 5 87 131 48 0 9 137 194 61 131 25 0
                              136 2 84 178 3 130 41 0 195 61 131 37 0 1 84 178 2 130 41 0
                              137 84 178 1 3 84 178 4 130 4 0 2 2 2 69 135)
                        [0 p5a-cw old new] 8))
           (p5a-count-cw 10)
           t)",
    );
    assert_eq!(eval_printed(&mut ctx, "(p5a-count-cw 10)"), "(10 0 0)");
    open_era(&mut ctx);
    let n = 200_000;
    let before = stats(&ctx);
    for round in 0..4 {
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(progn
                   (set-default 'p5a-cw 'old)
                   (let ((th (neomacs-make-parallel-thread (p4-thunk 'p5a-count-cw {n}) \"p5a-cw\")))
                     (thread-yield)
                     (set-default 'p5a-cw 'new)
                     (thread-yield)
                     (list (thread-join th) (neomacs-thread-parallel-p th))))"
            ),
        );
        let counts: Vec<u64> = out
            .trim_start_matches("((")
            .split(')')
            .next()
            .expect("the owner's counts")
            .split_whitespace()
            .map(|n| n.parse().expect("a count"))
            .collect();
        assert!(out.ends_with(" t)"), "round {round}: {out}");
        assert_eq!(counts.len(), 3, "round {round}: {out}");
        assert_eq!(
            counts[2], 0,
            "round {round}: a read saw neither value: {out}"
        );
        assert_eq!(counts[0] + counts[1], n, "round {round}: {out}");
    }
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// The GC row (NIT-3, design row 5; run with `NEOVM_GC_STRESS=1` too): an
/// owner reads a cons-valued special owner-locally in a loop that allocates
/// (`cons` from its book), while collections run; the value it read is the
/// live list, intact, and every element it took from it is right.
///
/// ```elisp
/// (lambda (n)
///   (let ((i 0) (acc nil))
///     (while (< i n) (setq acc (cons (car p5a-cons) acc)) (setq i (1+ i)))
///     (cons p5a-cons acc)))
/// ```
#[test]
fn p5a_owner_read_cons_valued_special_survives_collections() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5a-cons (list 'a 'b 'c))
           (fset 'p5a-gc
                 (p4-bc 257 '(192 193 1 3 87 131 21 0 10 64 1 66 178 1 1 84 178 2 130 2 0
                              10 1 66 135)
                        [0 nil p5a-cons] 5))
           (p5a-gc 3)
           t)",
    );
    open_era(&mut ctx);
    let n = 2000;
    let before = stats(&ctx);
    for round in 0..3 {
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(progn
                   (garbage-collect)
                   (setq r (car (p4-run 'p5a-gc {n})))
                   (garbage-collect)
                   (setq l (cdr r) ok t)
                   (while l (if (eq (car l) 'a) nil (setq ok nil)) (setq l (cdr l)))
                   (list (eq (car r) p5a-cons) (length (cdr r)) ok
                         (equal p5a-cons '(a b c))))"
            ),
        );
        assert_eq!(out, format!("(t {n} t t)"), "round {round}");
    }
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// nmjit: a `varref` body is an admitted callee that reaches the owner's
/// `nmjit` runner. The runner never compiles it
/// (`ssa_compiler::classify_opaque_op`): the owner interprets it through
/// the resolved slots, with no native dispatch and no ticket.
#[test]
fn p5a_nmjit_never_compiles_a_varref_loop_on_an_owner() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 200_000;
    // Warm it as the owner would see it, twice, so a tier-up has every chance.
    for _ in 0..2 {
        assert_eq!(
            eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})")),
            "(41 t)"
        );
    }
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})")),
        "(41 t)"
    );
    let after = stats(&ctx);
    assert_eq!(
        after.nmjit_dispatches - before.nmjit_dispatches,
        0,
        "{after:?}"
    );
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 8 * n,
        "{after:?}"
    );
    ctx.green_teardown();
}

/// The generation rule (owner_ports.rs), the stale-memo row: a `varref`
/// body whose memo says "admitted" under generation 5 (step 5a's rule)
/// reads as cold under generation 6 (step 5b's), and the owner's first call
/// classifies it again under the new key (policy, shape clock): "admitted
/// variables", with its slots resolved.
#[test]
fn p5a_a_varref_body_memoized_under_generation_five_is_classified_again() {
    use super::super::parallel_exec::owner_ports::{
        CalleeAdmission, MemoAnswer, OWNER_ADMISSION_POLICY, OwnerAdmissionKey,
        memo_answer_for_test, peek_callee_admission,
    };
    use super::super::parallel_exec::plain_reads::ShapeView;
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    use neovm_value::tagged::bytecode::chunk::OwnerAdmissionGeneration;
    let mut ctx = with_prelude();
    assert_eq!(OWNER_ADMISSION_POLICY, OwnerAdmissionGeneration::new(6));
    let function = ctx
        .eval_str("(symbol-function 'p5a-last-g)")
        .expect("symbol-function");
    let bc = function
        .bytecode_data_if_materialized()
        .expect("p5a-last-g is compiled");
    let lazy = bc.lazy_gnu_code().as_ref().expect("a decoded LazyGnuCode");
    let old = OwnerAdmissionKey {
        policy: OwnerAdmissionGeneration::new(5),
        shape_epoch: ctx.obarray.variable_shape_epoch(),
    };
    // SAFETY: under generation 5 the body was admitted, and no generation-6
    // reader trusts a generation-5 word.
    unsafe { lazy.publish_owner_admission_word(old.word(MemoAnswer::Admitted).unwrap()) };
    let table = ctx.plain_table_at_stop();
    let view = ShapeView::Detached {
        clock: table.epoch(),
        table: Some(&table),
    };
    assert!(
        matches!(peek_callee_admission(bc, &view), CalleeAdmission::Cold),
        "a generation-5 answer reads as unknown under {OWNER_ADMISSION_POLICY:?}"
    );
    drop(table);
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p5a-last-g 30)"), "(41 t)");
    assert_eq!(
        memo_answer_for_test(bc, OwnerAdmissionKey::current(&ctx.obarray)),
        Some(MemoAnswer::AdmittedVars),
        "the owner's first call classified the body again and admitted it"
    );
    assert!(lazy.owner_var_cells().is_some(), "its slots are resolved");
    ctx.green_teardown();
}

/// The renew rows' prelude: readers of `p5a-r1` and `p5a-r2`, an
/// interpreted waiter, and the thread function
///
/// ```elisp
/// (lambda () (list (p5a-last-r1 3) (p5a-wait3) (p5a-last-r1 3) (p5a-last-r2 3)))
/// ```
/// Const0, Const1 3, Bcall1; Const2, Bcall0; Const0, Const1, Bcall1; Const3,
/// Const1, Bcall1; Blist4, Return. Both readers and the thread function are
/// warmed on an owner (memos at the current shape clock) before the row.
fn renew_prelude(ctx: &mut Context) {
    eval_printed(
        ctx,
        "(progn
           (defvar p5a-stage3 nil)
           (defvar p5a-r1 'one)
           (defvar p5a-r2 'two)
           (defvar p5a-u 'u)
           (fset 'p5a-last-r1 (p5a-last 'p5a-r1))
           (fset 'p5a-last-r2 (p5a-last 'p5a-r2))
           (p5a-last-r1 1) (p5a-last-r2 1)
           (fset 'p5a-wait3 (lambda ()
                              (setq p5a-stage3 'waiting)
                              (while (null (eq p5a-stage3 'go)) (thread-yield))
                              'waited))
           (fset 'p5a-renew-t
                 (p4-bc 0 '(192 193 33 194 32 192 193 33 195 193 33 70 135)
                        [p5a-last-r1 3 p5a-wait3 p5a-last-r2] 5))
           t)",
    );
    open_era(ctx);
    // Warm both readers' memos and the thread function's on owners, with no
    // shape change while it waits.
    assert_eq!(eval_printed(ctx, "(p4-run 'p5a-last-r1 3)"), "(one t)");
    assert_eq!(eval_printed(ctx, "(p4-run 'p5a-last-r2 3)"), "(two t)");
    assert_eq!(run_renew_row(ctx, ""), "((one waited one two) t)");
}

/// Run the renew thread function, making MAIN-CHANGE on Main while it waits
/// between its two calls of the first reader.
fn run_renew_row(ctx: &mut Context, main_change: &str) -> String {
    eval_printed(
        ctx,
        &format!(
            "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5a-renew-t) \"p5a-renew\")))
               (while (null (eq p5a-stage3 'waiting)) (thread-yield))
               {main_change}
               (setq p5a-stage3 'go)
               (list (thread-join th) (neomacs-thread-parallel-p th)))"
        ),
    )
}

/// r2 LOW-1, the renew path (`owner_ports::peek_callee_admission` and
/// `ByteCodeFunctionExt::renew_owner_admission`): the shape clock moves
/// between calls for an UNRELATED variable (Main makes `p5a-u` buffer-local
/// while the owner waits). The owner's first reader call finds its table
/// behind the clock and runs whole under one ticket, which republishes the
/// table; the second reader's memo is then renewed at the new clock on the
/// detached owner, with no ticket: exactly one specials escape, one renewal,
/// and the second reader's memo is "admitted reads" at the new clock.
#[test]
fn p5a_an_unrelated_shape_change_renews_the_second_reader_without_a_ticket() {
    use super::super::parallel_exec::owner_ports::{
        MemoAnswer, OwnerAdmissionKey, memo_answer_for_test, memo_renewals_for_test,
    };
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    let mut ctx = with_prelude();
    renew_prelude(&mut ctx);
    let before = stats(&ctx);
    let renewals = memo_renewals_for_test();
    let out = run_renew_row(&mut ctx, "(make-local-variable 'p5a-u)");
    let after = stats(&ctx);
    assert_eq!(out, "((one waited one two) t)");
    assert_eq!(memo_renewals_for_test() - renewals, 1, "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 1, "{after:?}");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body_varref(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    let r2 = ctx
        .eval_str("(symbol-function 'p5a-last-r2)")
        .expect("symbol-function");
    let bc = r2.bytecode_data_if_materialized().expect("compiled");
    assert_eq!(
        memo_answer_for_test(bc, OwnerAdmissionKey::current(&ctx.obarray)),
        Some(MemoAnswer::AdmittedVars)
    );
    ctx.green_teardown();
}

/// The renew row's control: in the same clock move, the second reader's OWN
/// variable becomes buffer-local (with a local value in the thread's
/// buffer). Its resolved slot no longer holds, so it is NOT renewed: it
/// goes cold, the warm ticket classifies it `:buffer-local`, and it runs
/// whole under one ticket and reads the local value, as GNU's thread in that
/// buffer does (`oracle_green_threads`'
/// `green_p5a_reader_of_a_variable_made_buffer_local_mid_thread_reads_the_local`).
#[test]
fn p5a_a_reader_whose_own_variable_became_buffer_local_is_not_renewed() {
    use super::super::parallel_exec::owner_ports::memo_renewals_for_test;
    let mut ctx = with_prelude();
    renew_prelude(&mut ctx);
    let before = stats(&ctx);
    let renewals = memo_renewals_for_test();
    let out = run_renew_row(
        &mut ctx,
        "(make-local-variable 'p5a-r2) (setq p5a-r2 'local)",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((one waited one local) t)");
    assert_eq!(memo_renewals_for_test() - renewals, 0, "{after:?}");
    assert_eq!(
        var_body_varref(&before, &after),
        [
            (PlainRefusal::StaleGeneration, 1),
            (PlainRefusal::BufferLocal, 1)
        ],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 2, "{after:?}");
    ctx.green_teardown();
}
