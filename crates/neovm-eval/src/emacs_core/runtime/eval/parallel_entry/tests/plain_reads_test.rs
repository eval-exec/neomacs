//! PVM step 5a: a parallel owner reads plain special variables without a
//! ticket (`parallel_exec::plain_reads`), and every other variable
//! operation takes a per-op ticket with a typed, counted reason.
//!
//! The byte strings are GNU bytecode (bytecode.c opcodes), hand-assembled
//! through `make-byte-code` as in `owner_local_test`, so the rows do not
//! depend on `bytecomp` in the unit runtime. `p5a-last` is
//!
//! ```elisp
//! (lambda (n) (let ((acc nil) (i 0)) (while (< i n) (setq acc SYM) (setq i (1+ i))) acc))
//! ```
//!
//! one `varref` of SYM per iteration (byte 10, `Bvarref+2`), returning SYM's
//! last value. Its constants are `[nil 0 SYM]`.

use super::driver_core::{PlainRefusal, TicketEscapeClass, TurnStatsSnapshot};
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
  ;; Warm the callee's admission cell on Main, as `owner_local_test' does.
  (p5a-last-g 1)
  ;; The rows' dynamic `let' variables get their own projections now: the
  ;; first binding of a void variable leaves the shared VOID descriptor and
  ;; moves the shape clock, which would make an owner running beside that
  ;; `let' take one `:stale-generation' ticket.
  (setq th nil a nil b nil e nil fn nil args nil)
  t)"#;

fn with_prelude() -> Context {
    let mut ctx = green_context();
    assert_eq!(eval_printed(&mut ctx, PRELUDE), "t");
    ctx
}

fn stats(ctx: &Context) -> TurnStatsSnapshot {
    ctx.parallel_turn_stats_snapshot().unwrap_or_default()
}

/// The per-reason refusal deltas between two snapshots.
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

fn specials_escapes(before: &TurnStatsSnapshot, after: &TurnStatsSnapshot) -> u64 {
    let i = TicketEscapeClass::Specials as usize;
    after.escape_class_count[i] - before.escape_class_count[i]
}

/// Open the era and run one owner first, so the measured runs see warm
/// admission cells and a published table.
fn open_era(ctx: &mut Context) {
    assert_eq!(eval_printed(ctx, "(p4-run 'p5a-last-g 1)"), "(41 t)");
}

/// The headline row: N `varref`s of an admitted special on an owner run
/// with no ticket at all and give the right value; nothing is refused.
#[test]
fn p5a_owner_varref_loop_of_an_admitted_special_takes_no_ticket() {
    let mut ctx = with_prelude();
    open_era(&mut ctx);
    let n = 5000;
    let before = stats(&ctx);
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p4-run 'p5a-last-g {n})")),
        "(41 t)"
    );
    let after = stats(&ctx);
    assert_eq!(refusals(&before, &after), [], "{after:?}");
    assert_eq!(specials_escapes(&before, &after), 0, "{after:?}");
    assert_eq!(after.escapes - before.escapes, 0, "{after:?}");
    assert!(
        after.owner_local_dispatches - before.owner_local_dispatches >= 8 * n,
        "the loop's opcodes ran owner-locally: {after:?}"
    );
    // The table the owner read admits the special.
    let table = ctx
        .plain_admission_table_for_test()
        .expect("the spawn published a table");
    let g = neovm_value::intern::intern("p5a-g");
    assert_eq!(table.admits_for_test(g), Ok(()));
    assert!(table.admitted_len_for_test() > 0);
    ctx.green_teardown();
}

/// The mutation control for the headline row: a classifier forced to refuse
/// every shape sends each of the N reads through a ticket, counted as
/// `:unadmitted`, and the Lisp result is identical.
#[test]
fn p5a_forced_refusal_takes_one_ticket_per_varref_with_the_identical_result() {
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
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::Unadmitted, n)],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), n, "{after:?}");
    assert_eq!(
        eval_printed(&mut ctx, &format!("(p5a-last-g {n})")),
        "41",
        "Main's serial answer"
    );
    ctx.green_teardown();
}

/// Each refused shape: the owner's reads take tickets counted under the
/// shape's reason, and the Lisp result is Main's.
#[test]
fn p5a_each_refused_shape_escapes_with_its_reason_and_main_s_value() {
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
           t)",
    );
    open_era(&mut ctx);
    // A C `DEFVAR` that is neither per-buffer nor host-mirrored: the first
    // of these the published table classifies as forwarded.
    let table = ctx
        .plain_admission_table_for_test()
        .expect("the spawn published a table");
    let forwarded = [
        "gc-cons-threshold",
        "print-length",
        "debug-on-error",
        "load-path",
        "standard-output",
    ]
    .into_iter()
    .find(|name| {
        table.admits_for_test(neovm_value::intern::intern(name)) == Err(PlainRefusal::Forwarded)
    })
    .expect("a forwarded C variable");
    eval_printed(
        &mut ctx,
        &format!("(progn (fset 'p5a-last-fwd (p5a-last '{forwarded})) (p5a-last-fwd 1))"),
    );
    let n = 10;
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
        let main = eval_printed(&mut ctx, &format!("({function} {n})"));
        let before = stats(&ctx);
        let owner = eval_printed(&mut ctx, &format!("(car (p4-run '{function} {n}))"));
        let after = stats(&ctx);
        assert_eq!(owner, main, "{function}: the owner's value is Main's");
        assert_eq!(
            refusals(&before, &after),
            [(reason, n)],
            "{function}: {after:?}"
        );
        assert_eq!(specials_escapes(&before, &after), n, "{function}");
        // The same count through `neomacs-parallel-stats'.
        let key = reason.keyword_name();
        let total = eval_printed(
            &mut ctx,
            &format!("(plist-get (plist-get (neomacs-parallel-stats) :plain-refusals) {key})"),
        );
        assert_eq!(total, after.plain_refusals[reason as usize].to_string());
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
    ctx.green_teardown();
}

/// The owner's own `let` (a ticketed `varbind`, PVM step 5b's work) is what
/// its owner-local reads see: the slab is read before the canonical word.
/// The bind and the unbind are counted; the reads are not.
#[test]
fn p5a_owner_reads_its_own_let_binding_owner_locally() {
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
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::Bind, 1), (PlainRefusal::Unbind, 1)],
        "{after:?}"
    );
    assert_eq!(specials_escapes(&before, &after), 2, "{after:?}");
    ctx.green_teardown();
}

/// R-Q1: a `setq` of a global from an owner keeps its ticket
/// (`:global-write`, until PVM step 10), and so does a `setq` of the owner's
/// own binding (`:binding-local-set`, until 5c). The value written is read
/// back owner-locally: a value write does not move the shape clock.
#[test]
fn p5a_owner_setq_takes_a_ticket_typed_global_write_or_binding_local_set() {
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
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::GlobalWrite, 1)],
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
    assert_eq!(
        refusals(&before, &after),
        [
            (PlainRefusal::Bind, 1),
            (PlainRefusal::Unbind, 1),
            (PlainRefusal::BindingLocalSet, 1)
        ],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// K2: a void variable read on an owner is refused (`:void`) and signals
/// `void-variable` on the serial path; as in GNU (`src/thread.c:754-758`,
/// `:1118-1144`), the error is the thread's last error and `thread-join`
/// returns nil (only `thread-signal` makes a join signal).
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
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::Void, 1)],
        "{after:?}"
    );
    ctx.green_teardown();
}

/// Shape transition by Main: the owner reads a plain special, waits (under a
/// ticket) while Main makes it buffer-local and sets the local, then reads
/// again. The second read finds the shape clock moved, takes a ticket
/// (`:stale-generation`) and returns the buffer-local value, as GNU's
/// thread in that buffer does.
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
    // The republished table refuses it as buffer-local from now on.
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
    assert_eq!(
        refusals(&before, &after),
        [(PlainRefusal::BufferLocal, 4)],
        "{after:?}"
    );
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
        refusals(&before, &after),
        [(PlainRefusal::Watched, 3)],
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
    ctx.green_teardown();
}

/// The TSan row: two owners read the same special concurrently while Main
/// `set-default`s it between their runs. Every owner returns the value set
/// before it started, and no read takes a ticket.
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

/// nmjit: the variable opcodes are owner-local now, so a `varref` loop is an
/// admitted callee that reaches the owner's `nmjit` runner. The runner never
/// compiles it (`ssa_compiler::classify_opaque_op`): the owner interprets it
/// through the one accessor, with no native dispatch and no ticket.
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

/// The generation rule (owner_ports.rs): a `varref` body whose memo says
/// "refused" under generation 3 (step 5a's predecessor, where the variable
/// opcodes were refused) reads as cold under generation 4, and the owner's
/// first call re-scans it and admits it.
#[test]
fn p5a_a_varref_body_refused_under_generation_three_is_rescanned_and_admitted() {
    use super::super::parallel_exec::owner_ports::{
        CalleeAdmission, OWNER_ADMISSION_POLICY, peek_callee_admission,
    };
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    use neovm_value::tagged::bytecode::chunk::OwnerAdmissionGeneration;
    let mut ctx = with_prelude();
    assert_eq!(OWNER_ADMISSION_POLICY, OwnerAdmissionGeneration::new(4));
    let function = ctx
        .eval_str("(symbol-function 'p5a-last-g)")
        .expect("symbol-function");
    let bc = function
        .bytecode_data_if_materialized()
        .expect("p5a-last-g is compiled");
    let lazy = bc.lazy_gnu_code().as_ref().expect("a decoded LazyGnuCode");
    // SAFETY: a refusal (`false`) is always a sound answer, and it is
    // generation 3's real answer for a body with `VarRef`.
    unsafe { lazy.publish_owner_admission(OwnerAdmissionGeneration::new(3), false) };
    assert!(
        matches!(peek_callee_admission(bc), CalleeAdmission::Cold),
        "a generation-3 refusal reads as unknown under {OWNER_ADMISSION_POLICY:?}"
    );
    assert_eq!(eval_printed(&mut ctx, "(p4-run 'p5a-last-g 30)"), "(41 t)");
    assert_eq!(
        lazy.peek_owner_admission(OWNER_ADMISSION_POLICY),
        Some(true),
        "the owner's first call re-scanned the body and admitted it"
    );
    ctx.green_teardown();
}
