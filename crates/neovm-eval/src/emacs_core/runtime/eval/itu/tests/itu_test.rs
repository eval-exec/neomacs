use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval_str(ctx: &mut Context, src: &str) -> String {
    let val = ctx.eval_str(src).unwrap_or_else(|e| {
        panic!("unexpected eval error on `{src}`: {e:?}");
    });
    print_value(&val)
}

fn new_itu_ctx(mode: ItuMode, trigger: ItuTrigger) -> Context {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_itu_mode_for_test(Some(mode));
    ctx.set_itu_trigger_for_test(Some(trigger));
    ctx
}

#[test]
fn knob_parsing_defaults_and_variants() {
    assert_eq!(parse_itu_knob(None), ItuMode::Off);
    assert_eq!(parse_itu_knob(Some("")), ItuMode::Off);
    assert_eq!(parse_itu_knob(Some("off")), ItuMode::Off);
    assert_eq!(parse_itu_knob(Some("0")), ItuMode::Off);
    assert_eq!(parse_itu_knob(Some("stats")), ItuMode::Stats);
    assert_eq!(parse_itu_knob(Some("on")), ItuMode::On);
    assert_eq!(parse_itu_knob(Some("1")), ItuMode::On);
    assert_eq!(parse_itu_knob(Some("verify")), ItuMode::Verify);
    assert_eq!(parse_itu_knob(Some("bogus")), ItuMode::Off);

    assert_eq!(parse_itu_trigger_knob(None), ItuTrigger::Hybrid);
    assert_eq!(parse_itu_trigger_knob(Some("hybrid")), ItuTrigger::Hybrid);
    assert_eq!(parse_itu_trigger_knob(Some("call1")), ItuTrigger::Call1);
    assert_eq!(parse_itu_trigger_knob(Some("call2")), ItuTrigger::Call2);
    assert_eq!(parse_itu_trigger_knob(Some("bogus")), ItuTrigger::Hybrid);
}

#[test]
fn hybrid_trigger_compiles_loop_on_call1_and_nonloop_on_call2() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Hybrid);
    eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-nonloop (eval '(function (lambda (x) (+ x 1))) t))
             (fset 'itu-loop
                   (eval '(function
                           (lambda (n)
                             (let ((i 0) (s 0))
                               (while (< i n)
                                 (setq s (+ s i))
                                 (setq i (1+ i)))
                               s)))
                         t)))"#,
    );
    ctx.clear_itu_cache_for_test();

    // Non-looping function: call #1 does NOT compile under hybrid.
    assert_eq!(eval_str(&mut ctx, "(itu-nonloop 5)"), "6");
    assert_eq!(ctx.itu_compiled_count_for_test(), 0);
    // Call #2 compiles it!
    assert_eq!(eval_str(&mut ctx, "(itu-nonloop 5)"), "6");
    assert_eq!(ctx.itu_compiled_count_for_test(), 1);
    // Call #3 hits cache!
    assert_eq!(eval_str(&mut ctx, "(itu-nonloop 5)"), "6");
    assert!(ctx.itu_stats_for_test().cache_hits >= 1);

    // Loop-containing function: compiles immediately on call #1!
    ctx.clear_itu_cache_for_test();
    assert_eq!(eval_str(&mut ctx, "(itu-loop 10)"), "45");
    assert_eq!(ctx.itu_compiled_count_for_test(), 1);
}

#[test]
fn lexical_dynamic_and_raw_cons_lambda_core_forms() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             ;; 1. Lexical closure with env=(t)
             (fset 'itu-lex
                   (eval '(function
                           (lambda (a &optional b &rest r)
                             (let ((x (+ a (or b 10)))
                                   (y (* a 2)))
                               (let* ((z (+ x y))
                                      (w (cond ((< z 0) 'neg)
                                               ((= z 0) 'zero)
                                               (t (prog1 z (setq y 99))))))
                                 (list w y (length r))))))
                         t))
             ;; 2. Dynamic closure with env=nil
             (fset 'itu-dyn-reader (make-interpreted-closure '() '((+ itu-dyn-var 1)) nil))
             (fset 'itu-dyn
                   (make-interpreted-closure
                    '(x)
                    '((let ((itu-dyn-var (* x 3)))
                        (itu-dyn-reader)))
                    nil))
             ;; 3. Raw cons-lambda
             (let ((raw '(lambda (n)
                           (let ((acc 0) (i 1))
                             (while (<= i n)
                               (setq acc (+ acc i) i (1+ i)))
                             acc))))
               (list (itu-lex 3)
                     (itu-lex 3 4 'a 'b)
                     (itu-dyn 7)
                     (funcall raw 5)
                     (funcall raw 10))))"#,
    );
    assert_eq!(out, "((19 99 0) (13 99 2) 22 15 55)");
    assert!(ctx.itu_stats_for_test().compiled >= 4);
}

#[test]
fn catch_unwind_protect_and_multi_clause_condition_case() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             (defvar itu-log nil)
             (fset 'itu-ctrl
                   (eval '(function
                           (lambda (mode)
                             (catch 'escape
                               (condition-case err
                                   (unwind-protect
                                       (cond
                                        ((eq mode 'throw) (throw 'escape 'thrown-val))
                                        ((eq mode 'arith) (/ 1 0))
                                        ((eq mode 'type) (car 42))
                                        (t 'ok))
                                     (setq itu-log (cons 'cleaned itu-log)))
                                 (arith-error (list 'caught-arith (car err)))
                                 (error (list 'caught-other (car err)))))))
                         t))
             (list (itu-ctrl 'ok)
                   (itu-ctrl 'throw)
                   (itu-ctrl 'arith)
                   (itu-ctrl 'type)
                   (length itu-log)))"#,
    );
    assert_eq!(
        out,
        "(ok thrown-val (caught-arith arith-error) (caught-other wrong-type-argument) 4)"
    );
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert!(ctx.itu_stats_for_test().cache_hits >= 3);
}

#[test]
fn zero_observable_leaks_and_error_data_identity() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-id (eval '(function (lambda (x y) (+ x y))) t))
             (let* ((r1 (itu-id 1 2))
                    (r2 (itu-id 3 4))
                    (fn (symbol-function 'itu-id))
                    (err1 (condition-case e (itu-id 1)
                            (wrong-number-of-arguments
                             (list (eq (car (cdr e)) fn) (car (cdr (cdr e)))))))
                    (err2 (condition-case e (funcall '(lambda (a) a) 1 2)
                            (wrong-number-of-arguments
                             (list (consp (car (cdr e))) (car (cdr (cdr e))))))))
               (list r1 r2
                     (interpreted-function-p fn)
                     (byte-code-function-p fn)
                     err1 err2
                     (get-buffer "*Compile-Log*"))))"#,
    );
    assert_eq!(out, "(3 7 t nil (t 1) (t 2) nil)");
}

#[test]
fn quoted_payload_mutation_preserves_compiled_entry_and_literal_identity() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let definition = r#"(fset 'itu-quoted-payload
                 (eval '(function (lambda () '(old tail))) t))"#;
    let first_call = "(setq itu-quoted-payload-object (itu-quoted-payload))";
    let repeated_call = "(eq itu-quoted-payload-object (itu-quoted-payload))";
    let mutation_probe = r#"(progn
                 (setcar itu-quoted-payload-object 'new)
                 (list (car itu-quoted-payload-object)
                       (eq itu-quoted-payload-object (itu-quoted-payload))
                       (car (itu-quoted-payload))))"#;
    eval_str(&mut ctx, definition);
    ctx.clear_itu_cache_for_test();

    assert_eq!(eval_str(&mut ctx, first_call), "(old tail)");
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert_eq!(ctx.itu_compiled_count_for_test(), 1);
    assert_eq!(eval_str(&mut ctx, repeated_call), "t");
    let before = ctx.itu_stats_for_test();
    assert!(before.cache_hits >= 1);

    let neo = eval_str(&mut ctx, mutation_probe);
    assert_eq!(neo, "(new t new)");
    let after = ctx.itu_stats_for_test();
    let mode = neomacs_test_oracle::gnu::OracleMode::from_env()
        .expect("valid explicit oracle mode for quoted-payload comparison");
    eprintln!("ITU quoted payload: mode={mode:?}, Neo={neo:?}, before={before:?}, after={after:?}");
    match mode {
        neomacs_test_oracle::gnu::OracleMode::Snapshot => {
            eprintln!("ITU quoted payload: UNATTESTED snapshot; all Context assertions still run");
        }
        neomacs_test_oracle::gnu::OracleMode::Verify
        | neomacs_test_oracle::gnu::OracleMode::Live => {
            let oracle = crate::test_utils::gnu_oracle();
            let owner = crate::test_utils::CanonicalTestSpawn::new("itu-quoted-payload");
            let form =
                format!("(progn {definition} {first_call} {repeated_call} {mutation_probe})");
            let printed_form = format!("(prin1 {form})");
            let output = owner
                .gnu_probe_command()
                .args(["--batch", "--quick", "--eval", &printed_form])
                .output()
                .expect("run checked GNU quoted-payload comparison");
            assert!(
                output.status.success(),
                "GNU quoted-payload comparison failed: {output:?}"
            );
            let gnu = String::from_utf8(output.stdout).expect("GNU printed UTF-8 result");
            eprintln!(
                "ITU quoted payload GNU: {}\n{}\nform={form}\nGNU={:?}, Neo={neo:?}, compiled_before={}, compiled_after={}",
                oracle.stamp(),
                oracle.recipe_check_output(),
                gnu.trim(),
                before.compiled,
                after.compiled,
            );
            assert_eq!(gnu.trim(), neo);
        }
        neomacs_test_oracle::gnu::OracleMode::Refresh => {
            panic!("quoted-payload comparison requires snapshot, verify or live, never refresh");
        }
    }
    assert_eq!(after.cons_invalidations - before.cons_invalidations, 0);
    assert_eq!(after.compiled, before.compiled);
    assert_eq!(after.cache_hits - before.cache_hits, 2);
    assert_eq!(ctx.itu_compiled_count_for_test(), 1);
}

#[test]
fn live_invalidation_on_defvar_fset_and_setcar() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             ;; 1. defvar after tiering
             (fset 'itu-read-v
                   (eval '(function (lambda () (if (boundp 'itu-late-v) itu-late-v 'unbound))) t))
             (fset 'itu-bind-v
                   (eval '(function (lambda (x) (let ((itu-late-v x)) (list (itu-read-v) itu-late-v)))) t))
             (let ((before (itu-bind-v 10)))
               (defvar itu-late-v 'global)
               (let ((after (itu-bind-v 20)))
                 ;; 2. fset redefinition after tiering
                 (fset 'itu-helper (eval '(function (lambda (n) (+ n 1))) t))
                 (fset 'itu-caller (eval '(function (lambda (n) (itu-helper n))) t))
                 (let ((c1 (itu-caller 5)))
                   (fset 'itu-helper (eval '(function (lambda (n) (* n 10))) t))
                   (let ((c2 (itu-caller 5)))
                     ;; 3. self-modifying body via setcar
                     (fset 'itu-smc (eval '(function (lambda () (let ((x 1)) (+ x 10)))) t))
                     (let ((s1 (itu-smc))
                           (body (aref (symbol-function 'itu-smc) 1)))
                       (setcar (cdr (cdr (nth 2 (car body)))) 100)
                       (let ((s2 (itu-smc)))
                         (list before after c1 c2 s1 s2))))))))"#,
    );
    assert_eq!(out, "((unbound 10) (20 20) 6 50 11 101)");
    assert!(ctx.itu_stats_for_test().epoch_invalidations >= 2);
    assert!(ctx.itu_stats_for_test().cons_invalidations >= 1);
}

#[test]
fn lazy_frame_reconstruction_mapbacktrace_locals_and_eval() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-probe
                   (eval '(function
                           (lambda ()
                             (let ((frames nil))
                               (mapbacktrace
                                (function
                                 (lambda (evald fun args _flags)
                                   (setq frames
                                         (cons (list evald fun (if (listp args) (length args) args))
                                               frames))))
                                'itu-probe)
                               (let* ((rev (nreverse frames))
                                      (top4 (list (nth 0 rev) (nth 1 rev) (nth 2 rev) (nth 3 rev))))
                                 (list top4
                                       (backtrace--locals 1 'itu-probe)
                                       (backtrace--locals 2 'itu-probe)
                                       (backtrace--locals 3 'itu-probe)
                                       (backtrace-eval '(list x y) 1 'itu-probe)
                                       (backtrace-eval 'x 2 'itu-probe))))))
                         t))
             (fset 'itu-bt-fn
                   (eval '(function
                           (lambda (x)
                             (let ((y (+ x 1)))
                               (if (> y 0)
                                   (itu-probe)
                                 nil))))
                         t))
             (itu-bt-fn 10))"#,
    );
    assert_eq!(
        out,
        "(((t itu-probe 0) (nil if 3) (nil let 2) (t itu-bt-fn 1)) nil ((x . 10) (y . 11)) ((x . 10)) (10 11) 10)"
    );
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert!(ctx.itu_stats_for_test().reconstructed_frames >= 1);
}

#[test]
fn faulting_inlined_add_reconstructs_frames_with_debug_on_error_no_gate() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-err-fn
                   (eval '(function
                           (lambda (x)
                             (let ((y (+ x 1)))
                               (+ y 'bad))))
                         t))
             (let ((captured nil)
                   (debug-on-error t)
                   (signal-hook-function
                    (eval '(function
                            (lambda (err _data)
                              (let ((signal-hook-function nil)
                                    (frames nil))
                                (mapbacktrace
                                 (function
                                  (lambda (evald fun args _flags)
                                    (setq frames (cons (list evald fun args) frames)))))
                                (let ((rev (nreverse frames))
                                      (found nil))
                                  (while (and rev (null found))
                                    (if (eq (nth 1 (car rev)) '+)
                                        (setq found (list (nth 0 rev) (nth 1 rev) (nth 2 rev))))
                                    (setq rev (cdr rev)))
                                  (setq captured (list err found))))))
                          nil)))
               (condition-case nil (itu-err-fn 10) (error nil))
               (condition-case nil (itu-err-fn 20) (error nil))
               captured))"#,
    );
    assert_eq!(
        out,
        "(wrong-type-argument ((t + (21 bad)) (nil let (((y (+ x 1))) (+ y 'bad))) (t itu-err-fn (20))))"
    );
    // Proves NO `debug-on-error` entry gate: ITU compiled and hit cache with debug-on-error=t!
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert!(ctx.itu_stats_for_test().cache_hits >= 1);
}

#[test]
fn jit_warmed_deopt_reconstructs_faulting_inlined_add_frames() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let out = eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-jit-add
                   (eval '(function
                           (lambda (x z)
                             (let ((y (+ x 1)))
                               (+ y z))))
                         t))
             ;; Warm up well past Cranelift JIT compilation threshold on fixnums.
             (let ((i 0) (sum 0))
               (while (< i 300)
                 (setq sum (+ sum (itu-jit-add i 2)))
                 (setq i (1+ i))))
             ;; Now pass a non-number to force JIT precise deopt -> VM -> signal!
             (let ((captured nil)
                   (signal-hook-function
                    (eval '(function
                            (lambda (err _data)
                              (let ((signal-hook-function nil)
                                    (frames nil))
                                (mapbacktrace
                                 (function
                                  (lambda (evald fun args _flags)
                                    (setq frames (cons (list evald fun args) frames)))))
                                (let ((rev (nreverse frames))
                                      (found nil))
                                  (while (and rev (null found))
                                    (if (eq (nth 1 (car rev)) '+)
                                        (setq found (list (nth 0 rev) (nth 1 rev) (nth 2 rev))))
                                    (setq rev (cdr rev)))
                                  (setq captured (list err found))))))
                          nil)))
               (condition-case nil (itu-jit-add 10 'bad) (error nil))
               captured))"#,
    );
    assert_eq!(
        out,
        "(wrong-type-argument ((t + (11 bad)) (nil let (((y (+ x 1))) (+ y z))) (t itu-jit-add (10 bad))))"
    );
    assert!(ctx.itu_stats_for_test().cache_hits >= 299);
}

#[test]
fn eligibility_refuses_macros_eval_edebug_and_captured_env() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-test-mac
                   (cons 'macro
                         (eval '(function (lambda (x) (eval (list 'list ''+ (list 'quote x) 1)))) t)))
             (fset 'itu-uses-mac (eval '(function (lambda (x) (itu-test-mac x))) t))
             (fset 'itu-uses-eval (eval '(function (lambda (x) (eval (list '+ x 1)))) t))
             (fset 'itu-uses-env (eval '(function (lambda () internal-interpreter-environment)) t))
             (fset 'itu-uses-defvar (eval '(function (lambda (x) (defvar itu-local-dyn) (+ x 1))) t))
             (fset 'itu-make-cap
                   (eval '(function (lambda (a) (function (lambda (b) (+ a b))))) t)))"#,
    );
    ctx.clear_itu_cache_for_test();
    assert_eq!(eval_str(&mut ctx, "(itu-uses-mac 5)"), "6");
    assert_eq!(eval_str(&mut ctx, "(itu-uses-eval 5)"), "6");
    let _ = eval_str(
        &mut ctx,
        "(condition-case nil (itu-uses-env) (void-variable nil))",
    );
    assert_eq!(eval_str(&mut ctx, "(itu-uses-defvar 5)"), "6");
    assert_eq!(eval_str(&mut ctx, "(funcall (itu-make-cap 10) 5)"), "15");
    assert_eq!(ctx.itu_compiled_count_for_test(), 0);
    assert!(ctx.itu_stats_for_test().refused >= 4);
}

fn require_itu_call_pc(ctx: &mut Context) -> EvalResult {
    let frame = ctx.itu.active_frames.last().expect("nested ITU activation");
    assert!(frame.bc_frame_base.is_some(), "hidden frame entered the VM");
    assert!(
        frame.active_pc.is_some(),
        "ITU call site recorded before native entry"
    );
    Ok(Value::T)
}

fn require_no_itu_activation(ctx: &mut Context) -> EvalResult {
    assert!(
        ctx.itu.active_frames_is_empty(),
        "child activation retired before parent resumes"
    );
    Ok(Value::T)
}

fn disable_itu_mode_in_active_frame(ctx: &mut Context) -> EvalResult {
    ctx.set_itu_mode_for_test(Some(ItuMode::Off));
    // Clear the prior call's marker so the next call must publish its own PC.
    ctx.itu
        .active_frames
        .last_mut()
        .expect("live activation")
        .active_pc = None;
    Ok(Value::NIL)
}

#[test]
fn bytecode_driver_reenters_with_itu_and_resumes_without_activation() {
    use crate::emacs_core::subr::SubrSpec;
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    ctx.register_subr(SubrSpec::fixed0("itu-entry-pc-probe", require_itu_call_pc));
    ctx.register_subr(SubrSpec::fixed0(
        "itu-idle-probe",
        require_no_itu_activation,
    ));
    eval_str(
        &mut ctx,
        r#"(progn
        (setq debug-on-error t)
        (fset 'itu-entry-child (eval '(function (lambda () (itu-entry-pc-probe))) t)))"#,
    );
    // An ordinary bytecode driver starts without ITU. Its first Bcall enters
    // an ITU child; after return its second Bcall must see no child activation.
    let out = eval_str(
        &mut ctx,
        r#"(funcall
        (make-byte-code 0 "\300\040\210\301\040\207"
                        [itu-entry-child itu-idle-probe] 1))"#,
    );
    assert_eq!(out, "t");
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert!(ctx.itu.active_frames_is_empty());
}

#[test]
fn bytecode_driver_keeps_live_itu_tracking_after_mode_override_off() {
    use crate::emacs_core::subr::SubrSpec;
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    ctx.register_subr(SubrSpec::fixed0("itu-entry-pc-probe", require_itu_call_pc));
    ctx.register_subr(SubrSpec::fixed0(
        "itu-entry-disable",
        disable_itu_mode_in_active_frame,
    ));
    let out = eval_str(
        &mut ctx,
        r#"(progn
        (setq debug-on-error t)
        (fset 'itu-entry-changing
              (eval '(function (lambda () (itu-entry-disable) (itu-entry-pc-probe))) t))
        (itu-entry-changing))"#,
    );
    assert_eq!(out, "t");
    assert_eq!(ctx.itu.mode(), ItuMode::Off);
    assert!(ctx.itu_stats_for_test().compiled >= 1);
    assert!(ctx.itu.active_frames_is_empty());
}

#[test]
fn quoted_spine_mutation_invalidates_via_world_sink() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(fset 'itu-quote-spine (eval '(function (lambda () (quote (old tail)))) t))"#,
    );
    ctx.clear_itu_cache_for_test();

    assert_eq!(eval_str(&mut ctx, "(itu-quote-spine)"), "(old tail)");
    assert_eq!(ctx.itu_compiled_count_for_test(), 1);
    let before_stats = ctx.itu_stats_for_test();
    let before_sink = ctx.itu_sink_stats_for_test();
    assert_eq!(before_sink.cons_invalidations, 0);
    assert_eq!(before_sink.active_reservations, 0);

    // Mutate the `(quote ...)` spine cell `(cdr qform)` itself: this changes
    // what literal object the compiled code returns and MUST invalidate via the
    // World-owned ConsWriteSink.
    eval_str(
        &mut ctx,
        r#"(let* ((body (aref (symbol-function 'itu-quote-spine) 1))
                  (qform (car body)))
             (setcar (cdr qform) '(replaced)))"#,
    );
    let after_mut_sink = ctx.itu_sink_stats_for_test();
    assert!(after_mut_sink.prepared_reserved >= 1);
    assert!(after_mut_sink.premarked >= 1);
    assert!(after_mut_sink.published >= 1);
    assert!(after_mut_sink.cons_invalidations >= 1);
    assert_eq!(after_mut_sink.active_reservations, 0);

    assert_eq!(eval_str(&mut ctx, "(itu-quote-spine)"), "(replaced)");
    assert!(ctx.itu_stats_for_test().compiled > before_stats.compiled);
}

#[test]
fn two_world_isolation_unengaged_peer_and_separate_sinks() {
    use std::sync::{Arc, Barrier};

    // Each OS thread owns its own independent World and TaggedHeap. Synchronize
    // both Worlds across three phases to verify per-World sink isolation while
    // both heaps are simultaneously live.
    let phase1_a_engaged = Arc::new(Barrier::new(2));
    let phase2_b_unengaged_done = Arc::new(Barrier::new(2));
    let phase3_b_engaged = Arc::new(Barrier::new(2));
    let phase4_a_mutated = Arc::new(Barrier::new(2));

    let b1 = Arc::clone(&phase1_a_engaged);
    let b2 = Arc::clone(&phase2_b_unengaged_done);
    let b3 = Arc::clone(&phase3_b_engaged);
    let b4 = Arc::clone(&phase4_a_mutated);

    let thread_b = std::thread::spawn(move || {
        let mut ctx_b = new_itu_ctx(ItuMode::Off, ItuTrigger::Call1);
        b1.wait();
        assert!(!ctx_b.tagged_heap.is_itu_cons_engaged());

        // Phase 2: mutate cons cells in unengaged World B while World A is engaged.
        let b_out = eval_str(
            &mut ctx_b,
            r#"(let ((p (cons 'a 'b)))
                 (setcar p 'x)
                 (setcdr p 'y)
                 p)"#,
        );
        assert_eq!(b_out, "(x . y)");
        b2.wait();

        // Phase 3: engage World B as well and compile a function in World B.
        ctx_b.set_itu_mode_for_test(Some(ItuMode::Verify));
        eval_str(
            &mut ctx_b,
            r#"(fset 'itu-iso-b (eval '(function (lambda () (let ((x 2)) (+ x 20)))) t))"#,
        );
        ctx_b.clear_itu_cache_for_test();
        assert_eq!(eval_str(&mut ctx_b, "(itu-iso-b)"), "22");
        assert!(ctx_b.tagged_heap.is_itu_cons_engaged());
        let b_hits_before = ctx_b.itu_stats_for_test().cache_hits;
        b3.wait();

        // Phase 4: after World A mutates its own watched cell, World B's sink
        // and cache must remain completely untouched.
        b4.wait();
        assert_eq!(ctx_b.itu_sink_stats_for_test().cons_invalidations, 0);
        assert_eq!(ctx_b.itu_sink_stats_for_test().prepared_reserved, 0);
        assert_eq!(eval_str(&mut ctx_b, "(itu-iso-b)"), "22");
        assert_eq!(ctx_b.itu_stats_for_test().cache_hits, b_hits_before + 1);
    });

    let mut ctx_a = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    eval_str(
        &mut ctx_a,
        r#"(fset 'itu-iso-a (eval '(function (lambda () (let ((x 1)) (+ x 10)))) t))"#,
    );
    ctx_a.clear_itu_cache_for_test();
    assert_eq!(eval_str(&mut ctx_a, "(itu-iso-a)"), "11");
    assert!(ctx_a.tagged_heap.is_itu_cons_engaged());
    phase1_a_engaged.wait();

    // Wait for World B's unengaged mutations; World A's sink must stay quiet.
    phase2_b_unengaged_done.wait();
    assert_eq!(ctx_a.itu_sink_stats_for_test().prepared_reserved, 0);
    assert_eq!(ctx_a.itu_sink_stats_for_test().cons_invalidations, 0);
    assert_eq!(ctx_a.itu_sink_stats_for_test().active_reservations, 0);
    let a_hits_before = ctx_a.itu_stats_for_test().cache_hits;
    assert_eq!(eval_str(&mut ctx_a, "(itu-iso-a)"), "11");
    assert_eq!(ctx_a.itu_stats_for_test().cache_hits, a_hits_before + 1);

    // Wait for World B to engage, then mutate World A's watched body cons.
    phase3_b_engaged.wait();
    eval_str(
        &mut ctx_a,
        r#"(let ((body (aref (symbol-function 'itu-iso-a) 1)))
             (setcar (cdr (cdr (nth 2 (car body)))) 100))"#,
    );
    assert!(ctx_a.itu_sink_stats_for_test().cons_invalidations >= 1);
    assert_eq!(eval_str(&mut ctx_a, "(itu-iso-a)"), "101");
    phase4_a_mutated.wait();

    thread_b.join().expect("World B thread succeeded");
}

#[test]
fn world_itu_write_state_reservation_overflow_and_u64_max_saturation() {
    use super::write_state::{RESERVATION_RING_CAP, WorldItuWriteState};
    use neovm_value::tagged::mutate::{ConsPrepareDecision, ConsSlot, ConsWriteRoute};

    let state = WorldItuWriteState::new();
    let watched_addr = 0x1000usize;
    let unwatched_addr = 0x2000usize;
    let proto = state.register_proto(vec![watched_addr]);
    assert!(!state.is_proto_invalidated(&proto));
    assert_eq!(
        state.hook_prepare(unwatched_addr, ConsSlot::Car),
        ConsPrepareDecision::Unwatched
    );

    // Exhaust all RESERVATION_RING_CAP slots.
    let mut tickets = Vec::with_capacity(RESERVATION_RING_CAP);
    for _ in 0..RESERVATION_RING_CAP {
        match state.hook_prepare(watched_addr, ConsSlot::Car) {
            ConsPrepareDecision::Watched(ConsWriteRoute::Reserved(ticket)) => {
                tickets.push(ticket);
            }
            other => panic!("expected Reserved ticket, got {other:?}"),
        }
    }
    assert_eq!(
        state.stats_snapshot().active_reservations,
        RESERVATION_RING_CAP
    );

    // 65th concurrent reservation must take the Overflow route.
    assert_eq!(
        state.hook_prepare(watched_addr, ConsSlot::Cdr),
        ConsPrepareDecision::Watched(ConsWriteRoute::Overflow)
    );
    assert_eq!(state.stats_snapshot().prepared_overflow, 1);

    // Overflow bump increments overflow_gen, premarks subscribers, and tracks
    // active_overflow_writers until complete_overflow closes the interval.
    state.hook_bump_overflow(watched_addr, ConsSlot::Cdr);
    assert_eq!(state.overflow_gen(), 1);
    assert_eq!(state.stats_snapshot().active_overflow_writers, 1);
    assert!(state.is_proto_invalidated(&proto));
    state.hook_complete_overflow(watched_addr, ConsSlot::Cdr);
    assert_eq!(state.stats_snapshot().active_overflow_writers, 0);
    assert_eq!(state.stats_snapshot().overflow_bumps, 1);
    assert_eq!(state.stats_snapshot().overflow_completions, 1);

    // Drain held tickets (half cancel, half premark+publish) and verify ring recycles.
    for (i, ticket) in tickets.into_iter().enumerate() {
        if i % 2 == 0 {
            state.hook_cancel(ticket);
        } else {
            state.hook_premark(watched_addr, ConsSlot::Car, ticket);
            state.hook_publish(watched_addr, ConsSlot::Car, ticket);
        }
    }
    assert_eq!(state.stats_snapshot().active_reservations, 0);
    let recycled = state.hook_prepare(watched_addr, ConsSlot::Car);
    let ConsPrepareDecision::Watched(ConsWriteRoute::Reserved(ticket)) = recycled else {
        panic!("expected recycled Reserved ticket, got {recycled:?}");
    };
    state.hook_cancel(ticket);
    assert_eq!(state.stats_snapshot().active_reservations, 0);

    // AM2 r6 N6: overflow_gen saturates at u64::MAX and never wraps to 0.
    state.set_overflow_gen_for_test(u64::MAX - 1);
    state.hook_bump_overflow(watched_addr, ConsSlot::Car);
    assert_eq!(state.overflow_gen(), u64::MAX);
    state.hook_bump_overflow(watched_addr, ConsSlot::Car);
    assert_eq!(state.overflow_gen(), u64::MAX);
    state.hook_complete_overflow(watched_addr, ConsSlot::Car);
    state.hook_complete_overflow(watched_addr, ConsSlot::Car);
    assert_eq!(state.stats_snapshot().active_overflow_writers, 0);

    // After saturating at u64::MAX, even a newly registered proto is fail-closed.
    let post_sat = state.register_proto(vec![watched_addr]);
    assert!(state.is_proto_invalidated(&post_sat));
}
