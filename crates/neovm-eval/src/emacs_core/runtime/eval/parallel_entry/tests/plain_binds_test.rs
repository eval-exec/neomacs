//! PVM step 5b: a parallel owner `let`-binds and unbinds admitted plain
//! specials between tickets, through the one detached binding seam
//! (`owner_bindings::DetachedOwnerBindings`), and a byte-code body with
//! `varbind`/`unbind` of admitted variables runs owner-locally
//! (`owner_ports::body_verdict`, policy generation 6). A `let` of any other
//! shape keeps the body whole under one ticket per call; a shape that moved
//! mid-body sends the `varbind` or `unbind` to the serial path, which
//! restores what GNU restores.
//!
//! The byte strings are GNU bytecode (bytecode.c opcodes), hand-assembled
//! through `make-byte-code` as in `plain_reads_test`. `p5b-letloop` is
//!
//! ```elisp
//! (lambda (n) (let ((acc nil) (i 0))
//!   (while (< i n) (setq acc (let ((SYM i)) SYM)) (setq i (1+ i))) acc))
//! ```
//!
//! one `varbind` (byte 26, `Bvarbind+2`), one `varref` (10) and one `unbind`
//! (41) of SYM per iteration, returning the last value SYM was bound to.
//! Its constants are `[nil 0 SYM]`. `p5b-letcall` is the same loop with
//! `(READER)` in place of the `varref`, so the binding is read by a callee:
//! constants `[nil 0 SYM READER]`.

use super::driver_core::{PlainRefusal, TicketEscapeClass, TurnStatsSnapshot, VarBodyOp};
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
          (let ((th (neomacs-make-parallel-thread (apply #'p4-thunk fn args) "p5b")))
            (list (condition-case e (thread-join th) (error (list 'join-error e)))
                  (neomacs-thread-parallel-p th)))))
  ;; The `p5b-letloop' and `p5b-letcall' loops over SYM (module documentation).
  (fset 'p5b-letloop
        (lambda (sym)
          (p4-bc 257 '(192 193 137 3 87 131 18 0 137 26 10 41 178 2 84 130 2 0 1 135)
                 (vector nil 0 sym) 5)))
  (fset 'p5b-letcall
        (lambda (sym reader)
          (p4-bc 257 '(192 193 137 3 87 131 19 0 137 26 195 32 41 178 2 84 130 2 0 1 135)
                 (vector nil 0 sym reader) 5)))
  ;; (lambda () SYM): Bvarref0, Return.
  (fset 'p5b-reader (lambda (sym) (p4-bc 0 '(8 135) (vector sym) 1)))
  ;; (lambda () (let ((SYM V)) (MOVER) (list SYM (progn) ...))):
  ;; Const2 V, Bvarbind0, Const1 MOVER, Bcall0, Bdiscard, Bvarref0, Bunbind1,
  ;; Bvarref0, Blist2, Return: SYM inside the `let' after MOVER ran, and SYM
  ;; after the unbind.
  (fset 'p5b-around
        (lambda (sym mover v)
          (p4-bc 0 '(194 24 193 32 136 8 41 8 68 135) (vector sym mover v) 3)))
  ;; (lambda () (let ((SYM V)) (MOVER)) SYM): the shape moves as the last
  ;; thing in the `let' body, with no read of SYM between the change and
  ;; the unbind, so the unbind itself meets the moved shape.
  ;; Const2 V, Bvarbind0, Const1 MOVER, Bcall0, Bunbind1, Bdiscard,
  ;; Bvarref0, Return.
  (fset 'p5b-let-then
        (lambda (sym mover v)
          (p4-bc 0 '(194 24 193 32 41 136 8 135) (vector sym mover v) 3)))
  ;; (lambda () (MOVER) (list (let ((SYM V)) SYM) SYM)): the shape moves
  ;; before the `let'.
  ;; Const1 MOVER, Bcall0, Bdiscard, Const2 V, Bvarbind0, Bvarref0, Bunbind1,
  ;; Bvarref0, Blist2, Return.
  (fset 'p5b-before
        (lambda (sym mover v)
          (p4-bc 0 '(193 32 136 194 24 8 41 8 68 135) (vector sym mover v) 3)))
  ;; (lambda () (let ((SYM 1)) (MOVER) (let ((SYM 2)) (setq r SYM)) ...)):
  ;; Const2 1, Bvarbind0, Const1 MOVER, Bcall0, Bdiscard, Const3 2,
  ;; Bvarbind0, Bvarref0, Bunbind1, Bvarref0, Bunbind1, Bvarref0, Blist3,
  ;; Return: the inner binding, the outer one after the inner unbind, and
  ;; the global after both.
  (fset 'p5b-nested-mover
        (lambda (sym mover)
          (p4-bc 0 '(194 24 193 32 136 195 24 8 41 8 41 8 69 135)
                 (vector sym mover 1 2) 4)))
  ;; The same with ONE `unbind 2' (Bunbind2) for both bindings:
  ;; ... Const3 2, Bvarbind0, Bvarref0, Bunbind2, Bvarref0, Blist2, Return.
  (fset 'p5b-nested-mover-2
        (lambda (sym mover)
          (p4-bc 0 '(194 24 193 32 136 195 24 8 42 8 68 135)
                 (vector sym mover 1 2) 3)))
  (defvar p5b-x 'global)
  (defvar p5b-other 'other)
  (fset 'p5b-letloop-x (p5b-letloop 'p5b-x))
  (fset 'p5b-read-x (p5b-reader 'p5b-x))
  (fset 'p5b-letcall-x (p5b-letcall 'p5b-x 'p5b-read-x))
  ;; Warm the callees' iterative admission cells on Main.
  (p5b-letloop-x 1) (p5b-read-x) (p5b-letcall-x 1)
  ;; The rows' dynamic `let' variables get their own projections now.
  (setq th nil a nil b nil e nil fn nil args nil r nil)
  t)"#;

fn with_prelude() -> Context {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, PRELUDE), "t");
    ctx
}

fn stats(ctx: &Context) -> TurnStatsSnapshot {
    ctx.parallel_turn_stats_snapshot().unwrap_or_default()
}

/// The per-op refusal deltas (`:plain-refusals`).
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

/// The `varbind` share of the whole-body refusals, by the variable's reason
/// (`:var-body-varbind-refusals`).
fn var_body_varbind(
    before: &TurnStatsSnapshot,
    after: &TurnStatsSnapshot,
) -> Vec<(PlainRefusal, u64)> {
    PlainRefusal::ALL
        .into_iter()
        .map(|reason| {
            let i = reason as usize;
            (
                reason,
                after.var_body_varbind_refusals[i] - before.var_body_varbind_refusals[i],
            )
        })
        .filter(|(_, n)| *n != 0)
        .collect()
}

fn specials_escapes(before: &TurnStatsSnapshot, after: &TurnStatsSnapshot) -> u64 {
    let i = TicketEscapeClass::Specials as usize;
    after.escape_class_count[i] - before.escape_class_count[i]
}

/// Open the era and run one owner first, so the measured runs see warm
/// admission cells and a published table.
fn open_era(ctx: &mut Context) {
    assert_eq!(eval_printed(ctx, "(p4-run 'p5b-letloop-x 1)"), "(0 t)");
}

/// The headline row: N `let`s of an admitted special on an owner, each
/// read in its body and unbound, run with no ticket at all and give GNU's
/// value; the global is untouched; nothing is refused.
#[test]
fn p5b_owner_let_loop_of_an_admitted_special_takes_no_ticket() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 5000;
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            &format!("(list (p4-run 'p5b-letloop-x {n}) p5b-x)")
        ),
        format!("(({} t) global)", n - 1)
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    assert_eq!(after.escapes - before.escapes, 0, "{after:?}");
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 11 * n,
        "the loop's opcodes ran owner-locally: {after:?}"
    );
    ctx.green_teardown();
}

/// GNU's dynamic scope inside the owner: a callee reads the owner's own
/// `let` (the slab, owner-locally), and the binding is gone after the
/// unbind; no ticket either.
#[test]
fn p5b_a_callee_reads_the_owners_let_owner_locally() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 2000;
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            &format!("(list (p4-run 'p5b-letcall-x {n}) p5b-x)")
        ),
        format!("(({} t) global)", n - 1)
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    ctx.green_teardown();
}

/// The mutation control for the headline row: a classifier forced to refuse
/// every shape keeps the `let` body off the owner: it runs whole under ONE
/// ticket, counted as a `varbind` body refusal (`:unadmitted`), and the Lisp
/// result is identical.
#[test]
fn p5b_forced_refusal_runs_the_let_body_whole_under_one_ticket_with_the_identical_result() {
    use crate::emacs_core::eval::parallel_exec::plain_reads::force_unadmitted_for_test;
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 300;
    force_unadmitted_for_test(true);
    ctx.obarray.note_variable_shape_change_for_test();
    assert!(ctx.publish_plain_admission_if_stale());
    let before = stats(&ctx);
    let out = eval_printed(&mut ctx, &format!("(p4-run 'p5b-letloop-x {n})"));
    let after = stats(&ctx);
    force_unadmitted_for_test(false);
    assert_eq!(out, format!("({} t)", n - 1));
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(
        var_body(&before, &after),
        [(VarBodyOp::VarBind, 1)],
        "{after:?}"
    );
    assert_eq!(
        var_body_varbind(&before, &after),
        [(PlainRefusal::Unadmitted, 1)],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 1, "{after:?}");
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p5b-letloop-x {n})")),
        (n - 1).to_string(),
        "Main's serial answer"
    );
    ctx.green_teardown();
}

/// Each shape a `let` refuses keeps the body whole under one ticket per
/// call, typed `:varbind` with the shape's reason, and the Lisp result is
/// Main's. A constant keeps GNU's `setting-constant` on the serial path.
#[test]
fn p5b_each_refused_let_shape_runs_its_body_whole_under_one_ticket() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-bl 'bl-default)
           (make-variable-buffer-local 'p5b-bl)
           (defvar p5b-base 'base-value)
           (defvaralias 'p5b-al 'p5b-base)
           (defvar p5b-w 'watched-value)
           (defvar p5b-watch-log nil)
           (add-variable-watcher 'p5b-w (lambda (s n op _w)
                                          (setq p5b-watch-log (cons (list s n op) p5b-watch-log))))
           (fset 'p5b-ll-bl (p5b-letloop 'p5b-bl))
           (fset 'p5b-ll-al (p5b-letloop 'p5b-al))
           (fset 'p5b-ll-w (p5b-letloop 'p5b-w))
           (fset 'p5b-ll-cfs (p5b-letloop 'case-fold-search))
           ;; Never given a value or a binding: its cell is born on the
           ;; shared VOID descriptor, so a `let' of it materializes a
           ;; projection (a World write) and is refused as `:void'.
           (fset 'p5b-ll-void (p5b-letloop 'p5b-never))
           (p5b-ll-bl 1) (p5b-ll-al 1) (p5b-ll-w 1) (p5b-ll-cfs 1)
           (setq p5b-watch-log nil)
           t)",
    );
    open_era(&mut ctx);
    let forwarded = [
        "print-length",
        "debug-on-error",
        "gc-cons-threshold",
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
        &format!("(progn (fset 'p5b-ll-fwd (p5b-letloop '{forwarded})) (p5b-ll-fwd 1))"),
    );
    for (function, reason, n) in [
        ("p5b-ll-bl", PlainRefusal::BufferLocal, 5),
        ("p5b-ll-al", PlainRefusal::Alias, 5),
        ("p5b-ll-w", PlainRefusal::Watched, 2),
        ("p5b-ll-cfs", PlainRefusal::BufferLocal, 5),
        ("p5b-ll-fwd", PlainRefusal::Forwarded, 5),
    ] {
        let main = eval_printed(&mut ctx, &format!("({function} {n})"));
        let before = stats(&ctx);
        let owner = eval_printed(&mut ctx, &format!("(car (p4-run '{function} {n}))"));
        let after = stats(&ctx);
        assert_eq!(owner, main, "{function}: the owner's value is Main's");
        assert_eq!(refusals(&before, &after), [], "{function}: {after:?}");
        assert_eq!(
            var_body(&before, &after),
            [(VarBodyOp::VarBind, 1)],
            "{function}: {after:?}"
        );
        assert_eq!(
            var_body_varbind(&before, &after),
            [(reason, 1)],
            "{function}: {after:?}"
        );
        assert_eq!(specials_escapes(&before, &after), 1, "{function}");
        let key = reason.keyword_name();
        let total = eval_printed(
            &mut ctx,
            &format!(
                "(plist-get (plist-get (neomacs-parallel-stats) :var-body-varbind-refusals) {key})"
            ),
        );
        assert_eq!(
            total,
            after.var_body_varbind_refusals[reason as usize].to_string()
        );
    }
    // A never-bound variable: the owner runs first, and its answer is GNU's
    // (the last value bound); the run materialized the projection, so Main's
    // run after it is an ordinary `let'.
    let before = stats(&ctx);
    assert_eq!(eval_printed(&mut ctx, "(car (p4-run 'p5b-ll-void 5))"), "4");
    let after = stats(&ctx);
    assert_eq!(
        var_body_varbind(&before, &after),
        [(PlainRefusal::Void, 1)],
        "{after:?}"
    );
    assert_eq!(
        eval_printed(&mut ctx, "(list (p5b-ll-void 5) (boundp 'p5b-never))"),
        "(4 nil)"
    );
    // The watcher saw the same `let'/`unlet' pairs on Main and on the owner.
    assert_eq!(
        eval_printed(&mut ctx, "(length p5b-watch-log)"),
        "8",
        "two let/unlet pairs per run, Main and owner"
    );
    // A host-mirrored variable: `max-lisp-eval-depth'.
    eval_printed(
        &mut ctx,
        "(fset 'p5b-let-depth (p4-bc 0 '(193 24 8 41 135) [max-lisp-eval-depth 900] 2))
         (p5b-let-depth)",
    );
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(car (p4-run 'p5b-let-depth))"),
        "900"
    );
    let after = stats(&ctx);
    assert_eq!(
        var_body_varbind(&before, &after),
        [(PlainRefusal::HostProjected, 1)],
        "{after:?}"
    );
    // A constant: the body keeps the serial path, typed `:constant', and the
    // owner's answer is Main's serial `let' answer (the error, if any, is the
    // thread's last error and `thread-join' returns nil). GNU's `specbind'
    // signals `setting-constant' here (`do_specbind` -> `set_internal`,
    // src/eval.c:3618-3622); Neomacs's serial byte-code `varbind' of a
    // constant does not (`specbind_resolved' leaves the check to `sf_let'),
    // on Main and owner alike: a pre-existing serial-path divergence, filed
    // separately, that this row does not hide (it compares the two paths).
    // (lambda () (let ((nil 5)) nil)): Const0 5, Bvarbind1, Const1, Bunbind1,
    // Return.
    eval_printed(
        &mut ctx,
        "(progn (fset 'p5b-let-nil (p4-bc 0 '(192 25 193 41 135) [5 nil] 2))
                (thread-last-error t) t)",
    );
    let main = eval_printed(
        &mut ctx,
        "(condition-case e (list (p5b-let-nil) nil) (error (list nil e)))",
    );
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5b-let-nil) \"p5b-k\")))
               (list (thread-join th) (thread-last-error t)))"
        ),
        main
    );
    let after = stats(&ctx);
    assert_eq!(
        var_body_varbind(&before, &after),
        [(PlainRefusal::Constant, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// A `let` of a variable the Context republishes to a host mirror is
/// refused for the `let` (`:host-projected`) while its reads stay admitted:
/// the mirrored-binding mask is part of the table.
#[test]
fn p5b_a_mirrored_variable_is_read_admitted_but_let_refused() {
    use crate::emacs_core::eval::parallel_entry::driver_core::VarOpRefusal;
    use crate::emacs_core::eval::parallel_exec::plain_reads::{
        PendingVarOpRefusal, PlainAdmissionTable, ShapeView,
    };
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let x = neovm_value::intern::intern("p5b-x");
    let raw = x.to_raw() as usize;
    let mut mirrors = vec![0u64; raw / 64 + 1];
    mirrors[raw / 64] |= 1 << (raw % 64);
    let mirrored = PlainAdmissionTable::build_for_test(&ctx.obarray, &mirrors);
    let plain = PlainAdmissionTable::build_for_test(&ctx.obarray, &[]);
    for (table, bind) in [
        (&mirrored, Err(PlainRefusal::HostProjected)),
        (&plain, Ok(())),
    ] {
        let view = ShapeView::Detached {
            clock: table.epoch(),
            table: Some(table),
        };
        assert!(view.varref(x).is_ok());
        assert_eq!(
            view.varbind(x)
                .map(|_| ())
                .map_err(|pending| match pending {
                    PendingVarOpRefusal::Settled(VarOpRefusal::Bind(reason)) => reason,
                    other => panic!("{other:?}"),
                }),
            bind
        );
    }
    ctx.green_teardown();
}

/// GNU (`src/thread.c:87-127`): an owner's `let` is invisible to Main and
/// to another owner; Main's `set-default` between owner runs shows in the
/// next run's reads outside the `let`.
#[test]
fn p5b_owner_let_is_invisible_to_main_and_to_another_owner() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (fset 'p5b-read-loop (p4-bc 257 '(192 193 137 3 87 131 15 0 10 178 2 84 130 2 0 1 135)
                                            [nil 0 p5b-x] 5))
                (p5b-read-loop 1) t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(let ((a (neomacs-make-parallel-thread (p4-thunk 'p5b-letloop-x 20000) \"p5b-a\"))
               (b (neomacs-make-parallel-thread (p4-thunk 'p5b-read-loop 20000) \"p5b-b\")))
           (list (thread-join a) (thread-join b) p5b-x))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "(19999 global global)");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    let out = eval_printed(
        &mut ctx,
        "(list (progn (set-default 'p5b-x 'd1) (car (p4-run 'p5b-read-loop 10)))
               (car (p4-run 'p5b-letloop-x 10))
               p5b-x)",
    );
    assert_eq!(out, "(d1 9 d1)");
    ctx.green_teardown();
}

/// The TSan row: two owners `let`-bind the same special concurrently and
/// each reads only its own bindings, while Main `set-default`s it between
/// their runs; no operation takes a ticket.
#[test]
fn p5b_two_owners_let_bind_one_special_concurrently_across_main_set_defaults() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn (defvar p5b-shared 0)
                (fset 'p5b-ll-shared (p5b-letloop 'p5b-shared))
                (p5b-ll-shared 1) t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    for round in 1..=4 {
        let value = round * 100;
        let out = eval_printed(
            &mut ctx,
            &format!(
                "(progn
                   (set-default 'p5b-shared {value})
                   (let ((a (neomacs-make-parallel-thread (p4-thunk 'p5b-ll-shared 3000) \"p5b-a\"))
                         (b (neomacs-make-parallel-thread (p4-thunk 'p5b-ll-shared 3001) \"p5b-b\")))
                     (list (thread-join a) (thread-join b) p5b-shared
                           (neomacs-thread-parallel-p a) (neomacs-thread-parallel-p b))))"
            ),
        );
        assert_eq!(out, format!("(2999 3000 {value} t t)"));
    }
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// Shape transition during an owner's `let` (#23146 condition 1):
/// `make-local-variable` of the bound variable, made by the owner itself
/// under a ticket (a serial callee), moves the shape clock. The owner's
/// unbind finds the binding's clock behind (`:stale-generation`) and takes
/// the serial unbind, which restores what GNU's `do_one_unbind` restores for
/// a `SPECPDL_LET` whose variable is no longer `SYMBOL_PLAINVAL`
/// (`set_default_internal`, `src/eval.c:3859-3865`).
#[test]
fn p5b_make_local_variable_during_an_owner_let_unbinds_on_the_serial_path() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-m 'global)
           (defvar p5b-buf (get-buffer-create \" p5b-buf\"))
           (fset 'p5b-mlv (lambda ()
                            (save-current-buffer
                              (set-buffer p5b-buf)
                              (make-local-variable 'p5b-m)
                              (setq p5b-m 'local))))
           (fset 'p5b-around-mlv (p5b-around 'p5b-m 'p5b-mlv 'tlet))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(list (car (p4-run 'p5b-around-mlv))
               (default-value 'p5b-m)
               (buffer-local-value 'p5b-m p5b-buf))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((tlet global) global local)");
    // The read inside the `let' finds the table behind the clock and takes
    // the ticket; the variable's shape moved, so the frame keeps it, and its
    // unbind and last read run on the serial path under it.
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// Shape transition during an owner's `let`: `add-variable-watcher` on the
/// bound variable, made by the owner under a ticket. The unbind takes the
/// serial path, and the watcher sees GNU's `unlet` of the saved value
/// (`do_one_unbind` -> `set_internal`, `src/eval.c:3855`).
#[test]
fn p5b_add_variable_watcher_during_an_owner_let_notifies_unlet() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-v 'global)
           (defvar p5b-v-log nil)
           (fset 'p5b-watch (lambda ()
                              (add-variable-watcher
                               'p5b-v (lambda (s n op _w)
                                        (setq p5b-v-log (cons (list s n op) p5b-v-log))))))
           (fset 'p5b-around-watch (p5b-around 'p5b-v 'p5b-watch 'tlet))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(list (car (p4-run 'p5b-around-watch)) p5b-v (reverse p5b-v-log))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((tlet global) global ((p5b-v global unlet)))");
    // As for `make-local-variable': one stale read, then the held ticket.
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// The unbind itself meets the moved shape (5b review MEDIUM-1): the last
/// call of an owner's `let` body adds a watcher to the bound variable, and
/// nothing reads the variable between that change and the unbind. The
/// unbind is the first variable opcode after the stop, so it is the detached
/// seam's all-or-nothing check (`DetachedOwnerBindings::unbind_to`) that
/// finds the record made at the old shape clock and sends the unbind to the
/// serial path, where GNU's `do_one_unbind` notifies the watcher of the
/// `unlet` (`set_internal`, `src/eval.c:3855`). A pop before that check
/// would restore silently and lose the notification. GNU 31.1 prints the
/// same list for the byte-compiled form (oracle row
/// `green_p5b_a_shape_change_right_before_the_unbind_with_no_read_between`).
#[test]
fn p5b_a_watcher_added_right_before_the_unbind_notifies_unlet() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-w 'global)
           (defvar p5b-w-log nil)
           (fset 'p5b-watch-w (lambda ()
                                (add-variable-watcher
                                 'p5b-w (lambda (s n op _w)
                                          (setq p5b-w-log (cons (list s n op) p5b-w-log))))))
           (fset 'p5b-let-watch (p5b-let-then 'p5b-w 'p5b-watch-w 'tlet))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p5b-let-watch) p5b-w (reverse p5b-w-log))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((global t) global ((p5b-w global unlet)))");
    // The detached unbind refused the stale record; nothing else did.
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// The `make-local-variable` twin of the row above: the `let` body's last
/// call makes the bound variable buffer-local in another buffer and sets it
/// there; the unbind, with no read between, takes the serial path, which
/// restores the default (`do_one_unbind`'s `SPECPDL_LET` fall-through to
/// `set_default_internal`, `src/eval.c:3859-3865`) and leaves the
/// buffer-local value. GNU 31.1 prints the same list (oracle row
/// `green_p5b_a_shape_change_right_before_the_unbind_with_no_read_between`).
#[test]
fn p5b_make_local_variable_right_before_the_unbind_unbinds_on_the_serial_path() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-n 'global)
           (defvar p5b-nbuf (get-buffer-create \" p5b-nbuf\"))
           (fset 'p5b-mlv-n (lambda ()
                              (save-current-buffer
                                (set-buffer p5b-nbuf)
                                (make-local-variable 'p5b-n)
                                (setq p5b-n 'local))))
           (fset 'p5b-let-mlv (p5b-let-then 'p5b-n 'p5b-mlv-n 'tlet))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    let out = eval_printed(
        &mut ctx,
        "(list (p4-run 'p5b-let-mlv)
               (default-value 'p5b-n)
               (buffer-local-value 'p5b-n p5b-nbuf))",
    );
    let after = stats(&ctx);
    assert_eq!(out, "((global t) global local)");
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// The per-op typed reasons of a `let`/unbind that a shape change
/// mid-body sent to the serial path, and the order of a mixed unbind:
///
/// - an unrelated shape change (a watcher on `p5b-other`) between two
///   nested `let`s of `p5b-x`: the inner `let` finds the owner's table
///   behind the clock (`:stale-generation`) and binds on the serial path;
///   the inner unbind meets that serial binding (`:record-shape`), the outer
///   one a binding made at the old clock (`:stale-generation`); the values
///   are GNU's in GNU's order;
/// - the same with one `unbind 2` for both, which runs whole on the serial
///   path;
/// - `make-local-variable` of the variable before its `let`: the `let` is the
///   serial `SPECPDL_LET_DEFAULT` of a buffer-local variable, and since the
///   frame's own variable moved, the frame keeps that ticket to its return.
#[test]
fn p5b_a_shape_moved_mid_body_takes_typed_per_op_tickets_and_keeps_gnus_order() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-n 'global)
           (defvar p5b-b 'global)
           (defvar p5b-buf2 (get-buffer-create \" p5b-buf2\"))
           (defvar p5b-ignore (lambda (&rest _) nil))
           (fset 'p5b-touch (lambda () (add-variable-watcher 'p5b-other p5b-ignore)))
           (fset 'p5b-untouch (lambda () (remove-variable-watcher 'p5b-other p5b-ignore)))
           (fset 'p5b-mlv-b (lambda ()
                              (save-current-buffer
                                (set-buffer p5b-buf2)
                                (make-local-variable 'p5b-b))))
           (fset 'p5b-nest (p5b-nested-mover 'p5b-n 'p5b-touch))
           (fset 'p5b-nest-2 (p5b-nested-mover-2 'p5b-n 'p5b-untouch))
           (fset 'p5b-before-mlv (p5b-before 'p5b-b 'p5b-mlv-b 'tlet))
           t)",
    );
    open_era(&mut ctx);
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(list (car (p4-run 'p5b-nest)) p5b-n)"),
        "((2 1 global) global)"
    );
    let after = stats(&ctx);
    assert_eq!(
        refusals(&before, &after),
        [
            (PlainRefusal::StaleGeneration, 2),
            (PlainRefusal::RecordShape, 1)
        ],
        "{after:?}"
    );
    let before = after;
    assert_eq!(
        eval_printed(&mut ctx, "(list (car (p4-run 'p5b-nest-2)) p5b-n)"),
        "((2 global) global)"
    );
    let after = stats(&ctx);
    assert_eq!(
        refusals(&before, &after),
        [
            (PlainRefusal::StaleGeneration, 1),
            (PlainRefusal::RecordShape, 1)
        ],
        "{after:?}"
    );
    let before = after;
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(list (car (p4-run 'p5b-before-mlv)) (default-value 'p5b-b))"
        ),
        "((tlet global) global)"
    );
    let after = stats(&ctx);
    // The `let' finds the table behind the clock; the variable's shape moved,
    // so the frame keeps that ticket, and its reads and the unbind of the
    // serial `SPECPDL_LET_DEFAULT' run under it.
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// The seam's all-or-nothing unbind refuses a specpdl suffix holding an
/// entry that is not an owner binding (`:non-binding-entry`; in an admitted
/// body only a `varbind` pushes, so this is the fail-safe for an
/// unprojected variable's `SPECPDL_LET`) and changes nothing: the serial
/// unbind then pops every entry in GNU's order.
#[test]
fn p5b_the_detached_unbind_refuses_a_non_binding_entry_and_changes_nothing() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.setup_thread_locals();
    ctx.ensure_owner_slab();
    eval_printed(&mut ctx, "(defvar p5b-plain 'global)");
    let count = ctx.specpdl.len();
    ctx.try_specbind(
        neovm_value::intern::intern("p5b-plain"),
        neovm_value::value::Value::fixnum(7),
    )
    .expect("a plain let");
    assert_eq!(ctx.specpdl.len(), count + 1);
    assert_eq!(
        ctx.owner_plain_unbind(count),
        Err(PlainRefusal::NonBindingEntry)
    );
    assert_eq!(ctx.specpdl.len(), count + 1, "nothing was popped");
    assert_eq!(eval_printed(&mut ctx, "p5b-plain"), "7");
    assert_eq!(ctx.owner_plain_unbind(count + 1), Ok(()), "nothing to pop");
    ctx.unbind_to(count);
    assert_eq!(eval_printed(&mut ctx, "p5b-plain"), "global");
}

/// Non-local exits (#23146 condition 2). GNU's catch tags and handlers are
/// per thread, and an owner runs `catch`/`condition-case` only on the serial
/// path (they are World escapes), so an owner-local binding is unwound by a
/// signal or throw escaping the thread function, under the ticket the flow
/// takes:
///
/// - an error escaping the thread function with two nested owner `let`s in
///   force: the thread's last error is GNU's, `thread-join` returns nil, and
///   Main sees the global;
/// - a `throw` with no `catch` in the thread (Main's `catch` around the
///   `thread-join` is another thread's): `no-catch`, as in GNU;
/// - a `condition-case` in a serial callee of the owner catches an error
///   signalled under `let`s it made, and those bindings are unwound before
///   the handler runs.
#[test]
fn p5b_non_local_exits_unwind_owner_bindings() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (fset 'p5b-fail (lambda () (signal 'error (list (format \"p5b %S\" p5b-x)))))
           (fset 'p5b-throw (lambda () (throw 'p5b-tag p5b-x)))
           (fset 'p5b-err (p5b-nested-mover 'p5b-x 'p5b-fail))
           (fset 'p5b-thr (p5b-around 'p5b-x 'p5b-throw 'thrown))
           (fset 'p5b-cc (lambda ()
                           (condition-case e (p5b-err)
                             (error (list 'caught (car (cdr e)) p5b-x)))))
           (thread-last-error t)
           t)",
    );
    open_era(&mut ctx);
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(let ((th (neomacs-make-parallel-thread (symbol-function 'p5b-err) \"p5b-err\")))
               (list (thread-join th) (thread-last-error t) p5b-x))"
        ),
        "(nil (error \"p5b 1\") global)"
    );
    assert_eq!(
        eval_printed(
            &mut ctx,
            "(catch 'p5b-tag
               (let ((th (neomacs-make-parallel-thread (symbol-function 'p5b-thr) \"p5b-thr\")))
                 (list (thread-join th) (thread-last-error t) p5b-x)))"
        ),
        "(nil (no-catch p5b-tag thrown) global)"
    );
    assert_eq!(
        eval_printed(&mut ctx, "(list (car (p4-run 'p5b-cc)) p5b-x)"),
        "((caught \"p5b 1\" global) global)"
    );
    ctx.green_teardown();
}

/// `thread-signal` and quit across a detached `let` (5b review LOW-2): the
/// owner binds `p5b-x` owner-locally, calls `p5b-mark` (its one ticket:
/// Main sees the mark only after the `let` is bound), and spins in a
/// turn-free loop inside the `let` until Main signals it. The signal is
/// delivered at the owner's poll on the loop's back edge, inside the `let`;
/// the unwinder takes the ticket and pops the detached binding on the
/// serial path; `thread-join` re-signals the thread's error in the joiner
/// (GNU `Fthread_join`, `src/thread.c:1134-1141`), and the binding never
/// shows outside the owner. GNU cannot preempt a thread that never yields,
/// so this stays a unit row.
///
/// ```elisp
/// (lambda () (let ((p5b-x 'sig)) (p5b-mark) (while (null p5b-stop)) p5b-x))
/// ```
/// Const1 sig, Bvarbind0, Const3 p5b-mark, Bcall0, Bdiscard, Bvarref2,
/// Bgotoifnil 5, Bvarref0, Bunbind1, Return; constants
/// `[p5b-x sig p5b-stop p5b-mark]`. Main runs it once first (with
/// `p5b-stop` set, so it returns at once) to warm its admission cell, as
/// the prelude does for the loops: an unwarmed body would run whole under
/// one ticket and never let Main see the mark.
#[test]
fn p5b_thread_signal_and_quit_across_a_detached_let_unwind_it() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-stop nil)
           (defvar p5b-marked nil)
           (fset 'p5b-mark (lambda () (setq p5b-marked t)))
           (fset 'p5b-spin (p4-bc 0 '(193 24 195 32 136 10 131 5 0 8 41 135)
                                  (vector 'p5b-x 'sig 'p5b-stop 'p5b-mark) 2))
           (setq p5b-stop t) (p5b-spin) (setq p5b-stop nil)
           (fset 'p5b-signal-spinner
                 (lambda (sig data)
                   (setq p5b-marked nil)
                   (thread-last-error t)
                   (let ((th (neomacs-make-parallel-thread (symbol-function 'p5b-spin)
                                                           \"p5b-sig\"))
                         (k 0))
                     (while (and (null p5b-marked) (< k 100000))
                       (thread-yield)
                       (setq k (1+ k)))
                     (let ((marked p5b-marked)
                           (parallel (neomacs-thread-parallel-p th)))
                       (thread-signal th sig data)
                       (list marked parallel
                             (condition-case e (thread-join th) (t (list 'join e)))
                             (thread-last-error)
                             p5b-x (default-value 'p5b-x) (thread-live-p th))))))
           t)",
    );
    open_era(&mut ctx);
    for (sig, data, joined) in [
        (
            "error",
            "'(p5b-sig)",
            "(join (error p5b-sig)) (error p5b-sig)",
        ),
        ("quit", "nil", "(join (quit)) (quit)"),
    ] {
        let before = stats(&ctx);
        let out = eval_printed(&mut ctx, &format!("(p5b-signal-spinner '{sig} {data})"));
        let after = stats(&ctx);
        assert_eq!(out, format!("(t t {joined} global global nil)"), "{sig}");
        assert_eq!(refusals(&before, &after), [], "{sig}: {after:?}");
        assert_eq!(var_body(&before, &after), [], "{sig}: {after:?}");
    }
    // The owner's slab and specpdl are clean: a fresh `let' loop is
    // ticket-free and gives GNU's value.
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(list (p4-run 'p5b-letloop-x 100) p5b-x)"),
        "((99 t) global)"
    );
    let after = stats(&ctx);
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    ctx.green_teardown();
}

/// The mid-invocation storm (r2 LOW-4, LOCAL-ISSUES
/// "peer-5a-mid-function-varref-storm"): a shape change of a variable an
/// admitted frame uses, made while that frame runs (here by a serial callee
/// of the frame itself, at a stop, as Main's would be), used to send every
/// remaining `varref`/`varbind`/`unbind` of the invocation to its own
/// ticket. Now the first variable opcode that meets the moved shape takes
/// the ticket and the frame keeps it until it returns: N operations after
/// the change cost ONE ticket, and the values are GNU's. A change that does
/// not touch the frame's variables re-admits the body at the new clock, and
/// the frame goes on owner-locally.
///
/// ```elisp
/// (lambda (n) (MOVER) (let ((acc nil) (i 0)) (while (< i n) (setq acc SYM) (setq i (1+ i))) acc))
/// (lambda (n) (MOVER) (let ((acc nil) (i 0))
///   (while (< i n) (setq acc (let ((SYM i)) SYM)) (setq i (1+ i))) acc))
/// ```
/// Const3 MOVER, Bcall0, Bdiscard, then the `p5a-last` / `p5b-letloop`
/// loop (jump targets shifted by 3); constants `[nil 0 SYM MOVER]`.
#[test]
fn p5b_a_shape_change_mid_invocation_finishes_it_under_one_ticket() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (defvar p5b-s1 'global)
           (defvar p5b-s2 'global)
           (defvar p5b-s3 'global)
           (defvar p5b-buf3 (get-buffer-create \" p5b-buf3\"))
           (defvar p5b-ignore3 (lambda (&rest _) nil))
           (fset 'p5b-mlv-s1 (lambda ()
                               (save-current-buffer
                                 (set-buffer p5b-buf3) (make-local-variable 'p5b-s1))))
           (fset 'p5b-mlv-s2 (lambda ()
                               (save-current-buffer
                                 (set-buffer p5b-buf3) (make-local-variable 'p5b-s2))))
           (fset 'p5b-touch-other (lambda () (add-variable-watcher 'p5b-other p5b-ignore3)))
           (fset 'p5b-mid-reads
                 (p4-bc 257 '(195 32 136 192 193 137 3 87 131 18 0 10 178 2 84 130 5 0 1 135)
                        [nil 0 p5b-s1 p5b-mlv-s1] 5))
           (fset 'p5b-mid-lets
                 (p4-bc 257 '(195 32 136 192 193 137 3 87 131 21 0 137 26 10 41 178 2 84 130 5 0 1 135)
                        [nil 0 p5b-s2 p5b-mlv-s2] 5))
           (fset 'p5b-mid-unrelated
                 (p4-bc 257 '(195 32 136 192 193 137 3 87 131 18 0 10 178 2 84 130 5 0 1 135)
                        [nil 0 p5b-s3 p5b-touch-other] 5))
           t)",
    );
    open_era(&mut ctx);
    let n = 1000;
    for (function, expected) in [
        ("p5b-mid-reads", "global".to_owned()),
        ("p5b-mid-lets", (n - 1).to_string()),
    ] {
        let before = stats(&ctx);
        let out = eval_printed(&mut ctx, &format!("(car (p4-run '{function} {n}))"));
        let after = stats(&ctx);
        assert_eq!(out, expected, "{function}");
        assert_eq!(
            refusals(&before, &after),
            [(PlainRefusal::StaleGeneration, 1)],
            "{function}: one stale operation, then the held ticket: {after:?}"
        );
        assert_eq!(
            specials_escapes(&before, &after),
            1,
            "{function}: {after:?}"
        );
        assert!(
            after.escapes - before.escapes <= 3,
            "{function}: the mover's call, the held ticket and at most a warm \
             ticket, not {n}: {after:?}"
        );
    }
    // The `let' loop left the global default untouched.
    assert_eq!(eval_printed(&mut ctx, "(default-value 'p5b-s2)"), "global");
    // An unrelated shape change: one stale read re-warms the memo at the new
    // clock and the frame's remaining reads run owner-locally.
    let before = stats(&ctx);
    let out = eval_printed(&mut ctx, &format!("(car (p4-run 'p5b-mid-unrelated {n}))"));
    let after = stats(&ctx);
    assert_eq!(out, "global");
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::StaleGeneration, 1)],
        "{after:?}"
    );
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 7 * n,
        "the rest of the loop ran owner-locally: {after:?}"
    );
    ctx.green_teardown();
}

/// The GC rule (gcfix #23148), the live era: young, freshly allocated
/// strings held ONLY in an owner's slab, as the current value of its inner
/// `let` and as the saved value of the outer one, survive the collections
/// the owner's `garbage-collect` calls run (stopped, major: the only kind
/// a live era runs), and with `NEOVM_GC_STRESS=1` every collection the
/// owner's tickets reach.
///
/// ```elisp
/// (lambda () (let ((p5b-x (copy-sequence "aaaa")))
///   (let ((p5b-x (copy-sequence "bbbb"))) (garbage-collect) (setq r p5b-x))
///   (garbage-collect) (list r p5b-x)))
/// ```
/// Const3, Const1, Bcall1, Bvarbind0; Const3, Const2, Bcall1, Bvarbind0;
/// Const4, Bcall0, Bdiscard; Bvarref0; Bunbind1; Const4, Bcall0, Bdiscard;
/// Bvarref0; Bunbind1; Blist2; Return.
#[test]
fn p5b_young_values_held_only_by_an_owner_slab_survive_collections() {
    let mut ctx = with_prelude();
    eval_printed(
        &mut ctx,
        "(progn
           (fset 'p5b-gc (p4-bc 0 '(195 193 33 24 195 194 33 24 196 32 136 8 41
                                    196 32 136 8 41 68 135)
                                [p5b-x \"aaaa\" \"bbbb\" copy-sequence garbage-collect] 4))
           t)",
    );
    open_era(&mut ctx);
    for round in 0..3 {
        let before = stats(&ctx);
        let out = eval_printed(
            &mut ctx,
            "(let ((r (car (p4-run 'p5b-gc))))
               (garbage-collect)
               (list r (equal r '(\"bbbb\" \"aaaa\")) p5b-x))",
        );
        let after = stats(&ctx);
        assert_eq!(out, "((\"bbbb\" \"aaaa\") t global)", "round {round}");
        assert_eq!(refusals(&before, &after), [], "round {round}: {after:?}");
        assert_eq!(var_body(&before, &after), [], "round {round}: {after:?}");
    }
    ctx.green_teardown();
}

/// The GC rule, a stopped MINOR collection (and a stopped major after it):
/// the live era runs majors only, so this row drives the era collector's
/// `collect_stopped_minor` directly. A second owner slab of the World (not
/// the fixture Context's own, which its frozen legacy roots would cover)
/// holds two young vectors only through two nested `let` records: the inner
/// value in the slot, the outer one as the inner record's saved value. Both
/// survive the minor (promoted) and the major; an unbound control vector is
/// reclaimed by the minor. This also pins that the World root walk traces
/// owner slabs with no Green runtime installed.
#[test]
fn p5b_a_stopped_minor_and_major_keep_values_held_only_by_an_owner_slab() {
    use crate::emacs_core::eval::owner_bindings::{
        BindingKind, Channel, SlotState, SlotValue, UndoTarget,
    };
    use crate::emacs_core::eval::world::ParallelHeapEraWorldCollectExt;
    use neovm_value::tagged::header::{VecLikeHeader, VecLikeType, VectorObj};
    use neovm_value::tagged::value::{TAG_MASK, TaggedValue as Value};

    #[derive(Clone, Copy)]
    struct Words {
        inner: usize,
        outer: usize,
        control: usize,
    }

    fn vector_payload(word: usize) -> (i64, bool) {
        // SAFETY: WORD is the bits of a fixture vector; the caller checked
        // the heap still owns it, under AllStopped.
        unsafe {
            let ptr = (word & !TAG_MASK) as *const VecLikeHeader;
            assert_eq!((*ptr).type_tag, VecLikeType::Vector);
            let object = &*ptr.cast::<VectorObj>();
            let value = object.data.as_slice()[0]
                .as_fixnum()
                .expect("a fixnum payload");
            (value, (*ptr).gc.tenured)
        }
    }

    Context::with_test_collection_era(
        |context| {
            context.gc_stress = false;
            context.gc_collect_exact();
            context.tagged_heap.set_gc_threshold(usize::MAX);
            let sym = neovm_value::intern::intern("p5b-gc-minor-var");
            context.set_variable("p5b-gc-minor-var", Value::fixnum(0));
            let index = context
                .project_thread_variable_for_test(sym)
                .expect("project a plain test variable")
                .index();
            context.gc_collect_exact();
            let mut slab = context.register_owner_slab();
            context.with_gc_inhibited(|_| {
                let outer = Value::vector(vec![Value::fixnum(1)]);
                let inner = Value::vector(vec![Value::fixnum(2)]);
                let control = Value::vector(vec![Value::fixnum(3)]);
                // SAFETY: the slab was just registered in this World and is
                // reachable only through this pointer; nothing else runs.
                let slab = unsafe { slab.as_mut() };
                let old = slab.replace_default_slot(index, SlotState::Bound(SlotValue::new(outer)));
                assert!(matches!(old, SlotState::NoBinding));
                slab.push_record(
                    sym,
                    index,
                    BindingKind::Let,
                    Channel::Default,
                    UndoTarget::Inherited { suspended: None },
                );
                let old = slab.replace_default_slot(index, SlotState::Bound(SlotValue::new(inner)));
                let SlotState::Bound(saved) = old else {
                    panic!("the outer binding is bound");
                };
                slab.push_record(
                    sym,
                    index,
                    BindingKind::Let,
                    Channel::Default,
                    UndoTarget::Previous(saved),
                );
                Words {
                    inner: inner.bits(),
                    outer: outer.bits(),
                    control: control.bits(),
                }
            })
        },
        |era, words| {
            let mut owner = era
                .register(1516, 0)
                .unwrap()
                .activate(era.heap_identity(), 1516)
                .unwrap();
            // SAFETY (each `from_bits`): the words are `Value::bits()` of
            // fixture vectors; `owns_heap_value_for_test` is asked first.
            let owned = |heap: &neovm_value::tagged::gc::TaggedHeap, word: usize| {
                heap.owns_heap_value_for_test(unsafe { Value::from_bits(word) })
            };
            // A stopped minor.
            owner.enter_native(&[]).unwrap();
            let mut stopped = era.stop().unwrap();
            era.with_stopped_heap_for_test(&stopped, |heap| {
                for word in [words.inner, words.outer, words.control] {
                    assert!(owned(heap, word));
                    assert!(!vector_payload(word).1, "young before the minor");
                }
            })
            .unwrap();
            let report = ParallelHeapEraWorldCollectExt::collect_stopped_minor(&era, &mut stopped)
                .expect("stopped minor");
            assert!(!report.major);
            era.with_stopped_heap_for_test(&stopped, |heap| {
                assert!(owned(heap, words.inner), "the slot's value survived");
                assert!(owned(heap, words.outer), "the saved value survived");
                assert_eq!(vector_payload(words.inner), (2, true));
                assert_eq!(vector_payload(words.outer), (1, true));
                assert!(!owned(heap, words.control), "the unbound control died");
            })
            .unwrap();
            stopped.complete().unwrap();
            owner.leave_native().unwrap();
            // A stopped major.
            owner.enter_native(&[]).unwrap();
            let mut stopped = era.stop().unwrap();
            let report = ParallelHeapEraWorldCollectExt::collect_stopped(&era, &mut stopped)
                .expect("stopped major");
            assert!(report.major);
            era.with_stopped_heap_for_test(&stopped, |heap| {
                assert!(owned(heap, words.inner));
                assert!(owned(heap, words.outer));
                assert_eq!(vector_payload(words.inner).0, 2);
                assert_eq!(vector_payload(words.outer).0, 1);
            })
            .unwrap();
            stopped.complete().unwrap();
            owner.leave_native().unwrap();
            owner.retire_rooted(&[]).unwrap();
            let (collector, keeper) = era.finish().unwrap();
            drop(collector);
            drop(keeper);
        },
    );
}

/// nmjit: a `let` loop is an admitted callee that reaches the owner's
/// `nmjit` runner, which never compiles it
/// (`ssa_compiler::classify_opaque_op`: one rule, one accessor); the owner
/// interprets it through the detached binding seam, with no native dispatch
/// and no ticket.
#[test]
fn p5b_nmjit_never_compiles_a_let_loop_on_an_owner() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 100_000;
    for _ in 0..2 {
        assert_eq!(
            eval_printed(&mut ctx, &format!("(p4-run 'p5b-letloop-x {n})")),
            format!("({} t)", n - 1)
        );
    }
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-run 'p5b-letloop-x {n})")),
        format!("({} t)", n - 1)
    );
    let after = stats(&ctx);
    assert_eq!(
        after.nmjit_dispatches - before.nmjit_dispatches,
        0,
        "{after:?}"
    );
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    ctx.green_teardown();
}

/// The generation rule, the stale-memo row: a `let` body memoized as
/// refused (`:varbind`) under generation 5 (step 5a's rule) reads as cold
/// under generation 6, and the owner's first call classifies it again and
/// admits it, with its `varbind` slot resolved.
#[test]
fn p5b_a_let_body_refused_under_generation_five_is_admitted_under_six() {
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
        .eval_str("(symbol-function 'p5b-letloop-x)")
        .expect("symbol-function");
    let bc = function
        .bytecode_data_if_materialized()
        .expect("p5b-letloop-x is compiled");
    let lazy = bc.lazy_gnu_code().as_ref().expect("a decoded LazyGnuCode");
    // Generation 5's word for "refused: a `varbind`" (tag 5), as step 5a
    // memoized it.
    let old_word = (5u64 << 8) | 5;
    // SAFETY: under generation 5 the body was refused, and no generation-6
    // reader trusts a generation-5 word.
    unsafe { lazy.publish_owner_admission_word(old_word) };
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
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, "(p4-run 'p5b-letloop-x 30)"),
        "(29 t)"
    );
    let after = stats(&ctx);
    assert_eq!(var_body(&before, &after), [], "{after:?}");
    assert_eq!(
        memo_answer_for_test(bc, OwnerAdmissionKey::current(&ctx.obarray)),
        Some(MemoAnswer::AdmittedVars),
        "the owner's first call classified the body again and admitted it"
    );
    let x = neovm_value::intern::intern("p5b-x");
    assert!(
        lazy.owner_var_cells().is_some_and(|slots| slots
            .get(2)
            .copied()
            .flatten()
            .is_some_and(|s| s.sym() == x)),
        "the `varbind` constant's slot is resolved"
    );
    ctx.green_teardown();
}
