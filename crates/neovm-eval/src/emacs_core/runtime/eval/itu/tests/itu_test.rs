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
