use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval_str(ctx: &mut Context, src: &str) -> String {
    let val = ctx.eval_str(src).unwrap_or_else(|e| {
        panic!("unexpected eval error on `{src}`: {e:?}");
    });
    print_value(&val).into_lisp_text()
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
fn lexical_formal_of_a_special_symbol_uses_a_lexical_slot() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(progn
             (defvar itu-special-formal 99)
             (let ((args '(itu-special-formal))
                   (body '((setq itu-special-formal (1+ itu-special-formal))
                           (list itu-special-formal (symbol-value 'itu-special-formal)))))
               (fset 'itu-lexical-special (make-interpreted-closure args body '(t)))
               (fset 'itu-dynamic-special (make-interpreted-closure args body nil))))"#,
    );
    ctx.clear_itu_cache_for_test();

    assert_eq!(
        eval_str(
            &mut ctx,
            "(list (itu-lexical-special 17) (itu-dynamic-special 17) itu-special-formal)"
        ),
        "((18 99) (18 18) 99)"
    );
    assert_eq!(ctx.itu_stats_for_test().compiled, 2);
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
fn running_body_resumes_after_a_watched_statement_changes() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(progn
             (defvar itu-statement-edit-active nil)
             (fset 'itu-statement-edit
                   (eval '(lambda ()
                            (if itu-statement-edit-active
                                (let ((body (aref (symbol-function 'itu-statement-target) 1)))
                                  (setcar (cdr (car (cdr body))) 9))))
                         t))
             (fset 'itu-statement-target (eval '(lambda () (itu-statement-edit) (list 1 2)) t)))"#,
    );
    ctx.clear_itu_cache_for_test();
    assert_eq!(eval_str(&mut ctx, "(itu-statement-target)"), "(1 2)");
    assert!(ctx.itu_stats_for_test().compiled > 0);
    assert_eq!(ctx.itu_stats_for_test().statement_resumes, 0);

    assert_eq!(
        eval_str(
            &mut ctx,
            "(progn (setq itu-statement-edit-active t)
                    (list (itu-statement-target) (itu-statement-target)))",
        ),
        "((9 2) (9 2))",
    );
    assert!(ctx.itu_stats_for_test().statement_resumes > 0);
}

#[test]
fn running_captured_body_resumes_with_bound_formals_and_shared_cells() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    let result = eval_str(
        &mut ctx,
        r#"(progn
          (defvar itu-active-capture-edits 0)
          (defvar itu-active-capture-mutate nil)
          (fset 'itu-active-capture-edit
                (eval '(lambda ()
                         (if itu-active-capture-mutate
                             (progn
                               (setq itu-active-capture-mutate nil
                                     itu-active-capture-edits (1+ itu-active-capture-edits))
                               (let* ((body (aref (symbol-function 'itu-active-capture) 1))
                                      (form (car (cdr (cdr body)))))
                                 (setcar (cdr (cdr (cdr (cdr (cdr form))))) '(quote after))))))
                      t))
          (let ((pair (eval '(let ((captured 10))
                               (list (lambda (delta &optional bias &rest extra)
                                       (setq captured (+ captured delta))
                                       (itu-active-capture-edit)
                                       (list captured delta bias extra 'before))
                                     (lambda () captured)))
                           t)))
            (fset 'itu-active-capture (car pair))
            (fset 'itu-active-capture-read (car (cdr pair))))
          (list (itu-active-capture 2 7 8 9)
                (progn
                  (setq itu-active-capture-mutate t)
                  (itu-active-capture 3))
                (itu-active-capture-read)
                (itu-active-capture -1 4 5)
                itu-active-capture-edits))"#,
    );

    assert_eq!(
        result,
        "((12 2 7 (8 9) before) (15 3 nil nil after) 15 (14 -1 4 (5) after) 1)"
    );
    assert_eq!(ctx.itu_stats_for_test().statement_resumes, 1);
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
fn eligibility_refuses_macros_eval_edebug_and_inner_closures() {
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
    let _ = eval_str(&mut ctx, "(itu-make-cap 10)");
    assert_eq!(ctx.itu_compiled_count_for_test(), 0);
    assert!(ctx.itu_stats_for_test().refused >= 4);
}

#[test]
fn inner_function_literals_allocate_and_share_interpreter_cells() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"
(progn
  (fset 'itu-inner-maker-dynamic
        (eval '(lambda () (function (lambda () 1))) nil))
  (fset 'itu-inner-maker-captured
        (eval '(let ((captured 10))
                 (lambda (delta)
                   (list (function (lambda () (setq captured (+ captured delta))))
                         (function (lambda () captured)))))
              t)))"#,
    );
    ctx.clear_itu_cache_for_test();

    let result = eval_str(
        &mut ctx,
        r#"
(let* ((a (itu-inner-maker-dynamic))
       (b (itu-inner-maker-dynamic))
       (pair (itu-inner-maker-captured 2))
       (writer (car pair))
       (reader (car (cdr pair))))
  (list (type-of a) (consp a) (eq a b) (funcall a)
        (funcall writer) (funcall reader) (type-of writer)
        (eq (assq 'captured (aref writer 2))
            (assq 'captured (aref reader 2)))))"#,
    );
    assert_eq!(
        result,
        "(interpreted-function nil nil 1 12 12 interpreted-function t)"
    );
    // Both makers, the first dynamic closure, and the captured siblings ran.
    assert_eq!(ctx.itu_stats_for_test().compiled, 5);
}

#[test]
fn captured_t_nil_and_keywords_look_up_live_lexical_bindings() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"
(progn
  (fset 'itu-read-captured-t
        (make-interpreted-closure nil '((list t 't)) '((t . 7) t)))
  (fset 'itu-read-captured-nil
        (make-interpreted-closure nil '((list nil 'nil)) '((nil . 9) t)))
  (fset 'itu-read-captured-keyword
        (make-interpreted-closure nil '((list :itu-bound ':itu-bound :itu-unbound))
                                  '((:itu-bound . 11) t)))
  (fset 'itu-read-captured-defaults
        (make-interpreted-closure nil '((list t nil)) '((other . 10) t))))"#,
    );
    ctx.clear_itu_cache_for_test();

    assert_eq!(
        eval_str(
            &mut ctx,
            "(list (itu-read-captured-t) (itu-read-captured-nil) (itu-read-captured-keyword) (itu-read-captured-defaults))"
        ),
        "((7 t) (9 nil) (11 :itu-bound :itu-unbound) (t nil))"
    );
    assert_eq!(ctx.itu_stats_for_test().compiled, 4);
}

#[test]
fn tiered_siblings_share_live_captured_binding_cells() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(setq itu-captured-pair
                 (eval '(let ((captured 10))
                          (list (lambda (delta) (setq captured (+ captured delta)))
                                (lambda () captured)))
                       t))"#,
    );
    ctx.clear_itu_cache_for_test();

    let result = eval_str(
        &mut ctx,
        r#"(let* ((writer (car itu-captured-pair))
                  (reader (car (cdr itu-captured-pair)))
                  (binding (assq 'captured (aref writer 2))))
             (list (funcall writer 2)
                   (funcall reader)
                   (cdr binding)
                   (progn (setcdr binding 40) (funcall writer 3))
                   (funcall reader)
                   (eq binding (assq 'captured (aref reader 2)))))"#,
    );

    assert_eq!(result, "(12 12 12 43 43 t)");
    assert_eq!(ctx.itu_compiled_count_for_test(), 2);
    assert_eq!(ctx.itu_stats_for_test().compiled, 2);
    assert_eq!(ctx.itu_stats_for_test().cache_hits, 2);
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
fn same_world_special_declaration_transitions_recompile_and_match_gnu() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let definition = r#"(progn
        (internal-make-var-non-special 'itu-epoch-local)
        (setq itu-epoch-local 40)
        (fset 'itu-epoch-fn
              (eval '(function
                      (lambda ()
                        (let ((itu-epoch-local 3))
                          (symbol-value 'itu-epoch-local)))) t)))"#;
    let call = "(itu-epoch-fn)";
    let declare = "(defvar itu-epoch-local 40)";
    let undeclare = "(internal-make-var-non-special 'itu-epoch-local)";
    eval_str(&mut ctx, definition);
    ctx.clear_itu_cache_for_test();
    let lexical = eval_str(&mut ctx, call);
    assert_eq!(lexical, "40");
    assert_eq!(eval_str(&mut ctx, call), "40");
    let before = ctx.itu_stats_for_test();
    assert!(before.cache_hits >= 1);
    let lexical_epoch = ctx.obarray.special_var_epoch();
    eval_str(&mut ctx, declare);
    assert_ne!(ctx.obarray.special_var_epoch(), lexical_epoch);
    let dynamic = eval_str(&mut ctx, call);
    assert_eq!(dynamic, "3");
    let after_declare = ctx.itu_stats_for_test();
    assert!(after_declare.compiled > before.compiled);
    assert!(after_declare.epoch_invalidations > before.epoch_invalidations);
    let dynamic_epoch = ctx.obarray.special_var_epoch();
    eval_str(&mut ctx, undeclare);
    assert_ne!(ctx.obarray.special_var_epoch(), dynamic_epoch);
    let lexical_again = eval_str(&mut ctx, call);
    assert_eq!(lexical_again, "40");
    let after = ctx.itu_stats_for_test();
    assert!(after.compiled > after_declare.compiled);
    assert!(after.epoch_invalidations > after_declare.epoch_invalidations);
    let neo = format!("({lexical} {dynamic} {lexical_again})");
    let form = format!(
        "(progn {definition} (let ((before {call})) {declare} (let ((special {call})) {undeclare} (list before special {call}))))"
    );
    let mode = neomacs_test_oracle::gnu::OracleMode::from_env()
        .expect("valid explicit declaration oracle mode");
    match mode {
        neomacs_test_oracle::gnu::OracleMode::Snapshot => {
            eprintln!("ITU declaration transitions: UNATTESTED snapshot; form={form}; Neo={neo}");
        }
        neomacs_test_oracle::gnu::OracleMode::Verify
        | neomacs_test_oracle::gnu::OracleMode::Live => {
            let oracle = crate::test_utils::gnu_oracle();
            let owner = crate::test_utils::CanonicalTestSpawn::new("itu-declaration-transitions");
            let printed_form = format!("(prin1 {form})");
            let output = owner
                .gnu_probe_command()
                .args(["--batch", "--quick", "--eval", &printed_form])
                .output()
                .expect("checked GNU declaration transitions");
            assert!(
                output.status.success(),
                "GNU declaration transitions: {output:?}"
            );
            let gnu = String::from_utf8(output.stdout).expect("GNU printed UTF-8");
            eprintln!(
                "ITU declaration transitions GNU: {}\n{}\nform={form}\nGNU={:?}, Neo={neo}; before={before:?}; after={after:?}",
                oracle.stamp(),
                oracle.recipe_check_output(),
                gnu.trim(),
            );
            assert_eq!(gnu.trim(), neo);
        }
        neomacs_test_oracle::gnu::OracleMode::Refresh => {
            panic!(
                "declaration transition comparison requires snapshot, verify or live, never refresh"
            );
        }
    }
}

#[test]
fn world_b_initialization_preserves_world_a_compiled_declaration_epoch() {
    use std::sync::mpsc;

    let (start_b, wait_for_a) = mpsc::channel();
    let (b_ready, wait_for_b) = mpsc::channel();
    let (finish_b, hold_b) = mpsc::channel();
    let thread_b = std::thread::spawn(move || {
        wait_for_a.recv().expect("World A compiled");
        let ctx_b = new_itu_ctx(ItuMode::Off, ItuTrigger::Call1);
        b_ready.send(()).expect("World B initialized");
        hold_b.recv().expect("World A checked cache");
        drop(ctx_b);
    });

    let mut ctx_a = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    eval_str(
        &mut ctx_a,
        "(fset 'itu-epoch-a (eval '(function (lambda () (let ((x 1)) (+ x 10)))) t))",
    );
    ctx_a.clear_itu_cache_for_test();
    assert_eq!(eval_str(&mut ctx_a, "(itu-epoch-a)"), "11");
    assert_eq!(ctx_a.itu_compiled_count_for_test(), 1);
    let before = ctx_a.itu_stats_for_test();
    let epoch_before = ctx_a.obarray.special_var_epoch();
    start_b.send(()).expect("start World B initialization");
    wait_for_b.recv().expect("World B is live");
    let epoch_after = ctx_a.obarray.special_var_epoch();
    let result = eval_str(&mut ctx_a, "(itu-epoch-a)");
    let after = ctx_a.itu_stats_for_test();
    // Retire the peer before asserting, including on the expected RED path.
    finish_b.send(()).expect("release World B");
    thread_b.join().expect("World B thread succeeded");

    assert_eq!(result, "11");
    assert_eq!(ctx_a.itu_sink_stats_for_test().cons_invalidations, 0);
    assert_eq!(ctx_a.itu_sink_stats_for_test().prepared_reserved, 0);
    assert_eq!(ctx_a.itu_sink_stats_for_test().active_reservations, 0);
    assert_eq!(
        after.cache_hits,
        before.cache_hits + 1,
        "special epoch {epoch_before} -> {epoch_after}; before={before:?}; after={after:?}",
    );
    assert_eq!(epoch_after, epoch_before);
    assert_eq!(after.compiled, before.compiled);
    assert_eq!(after.epoch_invalidations, before.epoch_invalidations);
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

#[test]
fn c3_1_green_owners_share_world_tagged_heap_and_cons_write_sink() {
    use crate::emacs_core::eval::ThreadingMode;
    use crate::emacs_core::subr::SubrSpec;

    fn probe_world_heap(ctx: &mut Context) -> EvalResult {
        let heap_id = ctx.tagged_heap.tagged_heap_identity();
        let heap_ptr = ctx.tagged_heap.heap_root().as_ptr() as usize;
        let write_state_ptr = ctx.world_lease().itu_write_state()
            as *const super::write_state::WorldItuWriteState as usize;
        Ok(Value::string(format!(
            "{heap_id:?}|0x{heap_ptr:x}|0x{write_state_ptr:x}"
        )))
    }

    // Run on a fresh OS thread so no other Context heap is installed.
    std::thread::spawn(|| {
        let mut ctx = Context::new_with_threading(
            ThreadingMode::Green,
            crate::test_utils::unit_runtime(),
        );
        ctx.set_itu_mode_for_test(Some(ItuMode::Verify));
        ctx.set_itu_trigger_for_test(Some(ItuTrigger::Call1));
        ctx.register_subr(SubrSpec::fixed0("itu-green-heap-probe", probe_world_heap));

        eval_str(
            &mut ctx,
            r#"(fset 'itu-green-fn (eval '(function (lambda () (let ((x 1)) (+ x 10)))) t))"#,
        );
        ctx.clear_itu_cache_for_test();
        assert_eq!(eval_str(&mut ctx, "(itu-green-fn)"), "11");
        assert!(ctx.tagged_heap.is_itu_cons_engaged());

        let main_probe = eval_str(&mut ctx, "(itu-green-heap-probe)");
        let worker_probe = eval_str(
            &mut ctx,
            r#"(thread-join
                 (make-thread
                   (lambda ()
                     (let ((info (itu-green-heap-probe))
                           (body (aref (symbol-function 'itu-green-fn) 1)))
                       ;; Mutate a watched cons from the Green worker thread:
                       ;; shares World's TaggedHeap and notifies the same sink
                       ;; without ForeignHeap.
                       (setcar (cdr (cdr (nth 2 (car body)))) 200)
                       info))))"#,
        );
        assert_eq!(
            worker_probe, main_probe,
            "Green worker Context must share World's HeapIdentity, TaggedHeap pointer, and WorldItuWriteState"
        );
        assert!(ctx.itu_sink_stats_for_test().cons_invalidations >= 1);
        assert_eq!(ctx.itu_sink_stats_for_test().active_reservations, 0);
        assert_eq!(eval_str(&mut ctx, "(itu-green-fn)"), "201");
    })
    .join()
    .expect("C3-1 Green thread test succeeded");
}

#[test]
fn c3_2_lisp_reachable_cons_mutations_under_itu_never_hit_foreign_heap_and_match_gnu() {
    let mut ctx = new_itu_ctx(ItuMode::Verify, ItuTrigger::Call1);
    let form = r#"(progn
        (fset 'itu-c3-quote (eval '(function (lambda () '(q1 q2))) t))
        (fset 'itu-c3-code (eval '(function (lambda () (+ 1 2))) t))
        (let* ((fresh (cons 'a 'b))
               (lst (list 1 2 3))
               (q (itu-c3-quote))
               (c1 (itu-c3-code))
               (body (aref (symbol-function 'itu-c3-code) 1))
               (raw '(lambda () (+ 10 20)))
               (r1 (funcall raw)))
          (setcar fresh 'a2)
          (setcdr fresh 'b2)
          (setcar (cdr lst) 22)
          (setcdr (cdr lst) '(33))
          (setcar q 'q1-mut)
          (setcdr q '(q2-mut))
          (setcar (cdr (car body)) 100)
          (setcar (cdr (car (cdr (cdr raw)))) 1000)
          (put 'itu-c3-plist-sym 'k1 'v1)
          (setcdr (symbol-plist 'itu-c3-plist-sym) '(v1-mut))
          (list fresh
                lst
                (itu-c3-quote)
                (eq q (itu-c3-quote))
                c1
                (itu-c3-code)
                r1
                (funcall raw)
                (get 'itu-c3-plist-sym 'k1))))"#;

    let neo = eval_str(&mut ctx, form);
    assert!(ctx.tagged_heap.is_itu_cons_engaged());
    assert_eq!(
        neo,
        "((a2 . b2) (1 22 33) (q1-mut q2-mut) t 3 102 30 1020 v1-mut)"
    );
    assert_eq!(ctx.itu_sink_stats_for_test().active_reservations, 0);

    let mode = neomacs_test_oracle::gnu::OracleMode::from_env()
        .expect("valid explicit oracle mode for C3-2 comparison");
    match mode {
        neomacs_test_oracle::gnu::OracleMode::Snapshot => {
            eprintln!("ITU C3-2: UNATTESTED snapshot; Neo={neo:?}");
        }
        neomacs_test_oracle::gnu::OracleMode::Verify
        | neomacs_test_oracle::gnu::OracleMode::Live => {
            let oracle = crate::test_utils::gnu_oracle();
            let owner = crate::test_utils::CanonicalTestSpawn::new("itu-c3-2-reachable-cons");
            let printed_form = format!("(prin1 {form})");
            let output = owner
                .gnu_probe_command()
                .args(["--batch", "--quick", "--eval", &printed_form])
                .output()
                .expect("run checked GNU C3-2 comparison");
            assert!(
                output.status.success(),
                "GNU C3-2 comparison failed: {output:?}"
            );
            let gnu = String::from_utf8(output.stdout).expect("GNU printed UTF-8 result");
            eprintln!(
                "ITU C3-2 GNU: {}\n{}\nform={form}\nGNU stdout={gnu:?}\nNeo={neo}",
                oracle.stamp(),
                oracle.recipe_check_output(),
            );
            assert_eq!(gnu.trim(), neo);
        }
        neomacs_test_oracle::gnu::OracleMode::Refresh => {
            panic!("C3-2 comparison requires snapshot, verify or live, never refresh");
        }
    }
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy, Debug)]
enum M3ConsStoreFixture {
    Handcrafted,
    GnuCompiledDup,
}

#[test]
#[cfg(feature = "jit")]
fn m3_p10_jit_cons_stores_under_engaged_itu_all_reach_shim_and_notify_sink() {
    m3_p10_cons_stores_with_exact_opt_fixture(M3ConsStoreFixture::Handcrafted);
}

#[test]
#[cfg(feature = "jit")]
fn m3_p10_gnu_compiled_dup_cons_store_under_engaged_itu_reaches_shim_and_notifies_sink() {
    m3_p10_cons_stores_with_exact_opt_fixture(M3ConsStoreFixture::GnuCompiledDup);
}

#[cfg(feature = "jit")]
fn m3_p10_cons_stores_with_exact_opt_fixture(fixture: M3ConsStoreFixture) {
    use crate::emacs_core::bytecode::ByteCodeFunctionExt;
    use crate::emacs_core::bytecode::opcode::Op;
    use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
    use crate::emacs_core::jit::compile::opt_census::SelectedTier;
    use neovm_value::intern::intern;
    use neovm_value::tagged::gc::{BarrierWindow, neovm_jit_unobserved_collection_owner};
    use neovm_value::tagged::value::TAG_MASK;

    let (proof_name, expected_raw, expected_ops, expected_depth, expected_store_pc): (
        &str,
        &[u8],
        &[Op],
        usize,
        usize,
    ) = match fixture {
        M3ConsStoreFixture::Handcrafted => (
            "p10-bc-opt-unknown-cons-setcar-fixnum",
            &[192, 160, 135],
            &[Op::Constant(0), Op::Setcar, Op::Return],
            2,
            1,
        ),
        M3ConsStoreFixture::GnuCompiledDup => (
            "p10-bc-opt-gnu-compiled-dup-setcar-fixnum",
            &[137, 192, 160, 135],
            &[Op::Dup, Op::Constant(0), Op::Setcar, Op::Return],
            3,
            2,
        ),
    };

    // 1. Start with ITU Off and warm seven ordinary hot-JIT controls.
    //    Compile a separate straightline fixture with an exact Opt witness below.
    let mut ctx = new_itu_ctx(ItuMode::Off, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(progn
             (defvar itu-p10-blv 0)
             (make-variable-buffer-local 'itu-p10-blv)
             (setq itu-p10-blv 1)
             (setq itu-p10-dummy (cons 'd1 'd2))
             (setq itu-p10-cell (cons 'init-a 'init-b))
             ;; 2-arg (c v): setcar (160) / setcdr (161)
             (fset 'p10-bc-setcar (make-byte-code 514 (unibyte-string 1 1 160 135) [] 6))
             (fset 'p10-bc-setcdr (make-byte-code 514 (unibyte-string 1 1 161 135) [] 6))
             ;; 1-arg (c): proven fixnum setcar (160) / setcdr (161)
             (fset 'p10-bc-setcar-fixnum (make-byte-code 257 (unibyte-string 137 192 160 135) [42] 6))
             (fset 'p10-bc-setcdr-fixnum (make-byte-code 257 (unibyte-string 137 192 161 135) [99] 6))
             ;; 1-arg (v): BLV varset and BLV varbind + unbind
             (fset 'p10-bc-blv-set (make-byte-code 257 (unibyte-string 137 16 8 135) [itu-p10-blv] 6))
             (fset 'p10-bc-blv-let (make-byte-code 257 (unibyte-string 137 24 8 41 135) [itu-p10-blv] 6))
             ;; 1-arg (xs): looping hot-JIT control. Its generic warm-up is not
             ;; an exact Opt witness; the separate straightline fixture is.
             ;;   0:137 dup; 1:58 consp; 2..4:131 13 0 goto-if-nil 13;
             ;;   5:137 dup; 6:192 const 77; 7:160 setcar; 8:136 discard;
             ;;   9:65 cdr; 10..12:130 0 0 goto 0; 13:135 return
             (fset 'p10-bc-opt-guarded-setcar
                   (make-byte-code 257
                     (unibyte-string 137 58 131 13 0 137 192 160 136 65 130 0 0 135)
                     [77] 6))
             ;; Separate straightline unknown-cons + 77 fixture. Initial stack [c].
             ;; Raw GNU byte / executable op PC:
             ;;   0 / 0: 192 Constant(0), [c] -> [c, 77]
             ;;   1 / 1: 160 Setcar,      [c, 77] -> [77]
             ;;   2 / 2: 135 Return,      result 77
             ;; The owner has no prior consp branch/refinement that could erase
             ;; the explicit adjacent CheckType(CONS) emitted for Setcar.
             (fset 'p10-bc-opt-unknown-cons-setcar-fixnum
                   (make-byte-code 257 (unibyte-string 192 160 135) [77] 2))
             ;; Exact GNU-compiled duplicate form captured by the attested oracle.
             ;; Initial stack [c]; dup keeps c beneath the returned stored value.
             ;; Byte / executable PC: 0 Dup, 1 Constant(0), 2 Setcar, 3 Return.
             ;; The maximum stack is [c, c, 77], so declared depth is 3.
             (fset 'p10-bc-opt-gnu-compiled-dup-setcar-fixnum
                   (make-byte-code 257 (unibyte-string 137 192 160 135) [77] 3)))"#,
    );
    let jit_names = [
        "p10-bc-setcar",
        "p10-bc-setcar-fixnum",
        "p10-bc-setcdr",
        "p10-bc-setcdr-fixnum",
        "p10-bc-blv-set",
        "p10-bc-blv-let",
        "p10-bc-opt-guarded-setcar",
    ];
    // Warm all seven generic controls while ITU is Off.
    {
        use crate::emacs_core::bytecode::ByteCodeFunctionExt;
        use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
        use crate::emacs_core::jit::RuntimeStateTieringExt;
        for name in jit_names {
            let func = ctx
                .obarray
                .symbol_function(name)
                .expect("registered bytecode function");
            let bc = func.get_bytecode_data().expect("bytecode data");
            bc.jit_runtime().set_hot_for_test();
        }
    }
    let warm_once = r#"(progn
        (p10-bc-setcar itu-p10-dummy 'x)
        (p10-bc-setcar-fixnum itu-p10-dummy)
        (p10-bc-setcdr itu-p10-dummy 'y)
        (p10-bc-setcdr-fixnum itu-p10-dummy)
        (p10-bc-blv-set 7)
        (p10-bc-blv-let 8)
        (p10-bc-opt-guarded-setcar (list 1 2)))"#;
    for _ in 0..200 {
        eval_str(&mut ctx, warm_once);
        if jit_names
            .iter()
            .all(|name| ctx.jit_function_compiled_for_test(name))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    for name in jit_names {
        assert!(
            ctx.jit_function_compiled_for_test(name),
            "expected `{name}` to be Cranelift JIT-compiled before ITU engages"
        );
    }
    assert!(!ctx.tagged_heap.is_itu_cons_engaged());

    // Exact Opt is a compile-producer fact, not a name or generic heat witness.
    // Own-crate tests call only the private origin, never the signed authority.
    let proof_function = ctx
        .obarray
        .symbol_function(proof_name)
        .expect("registered straightline proof fixture");
    let proof_store_pc = {
        let bc = proof_function
            .get_bytecode_data()
            .expect("straightline proof bytecode");
        assert_eq!(
            bc.gnu_bytecode_bytes()
                .expect("straightline proof GNU bytes")
                .as_slice(),
            expected_raw,
            "{fixture:?}: retain the exact GNU instruction bytes"
        );
        assert_eq!(
            bc.max_stack().get(),
            expected_depth,
            "{fixture:?}: declared depth"
        );
        assert_eq!(
            bc.constants().as_slice(),
            &[neovm_value::value::Value::fixnum(77)],
            "{fixture:?}: exact stored constant"
        );
        // Offset maps are optional for non-Switch streams. The complete raw
        // bytes and actual decoded sequence establish each fixture's source PC.
        let ops = bc.executable_ops();
        assert_eq!(
            ops, expected_ops,
            "{fixture:?}: exact executable instructions"
        );
        let store_pcs: Vec<_> = ops
            .iter()
            .enumerate()
            .filter_map(|(pc, op)| matches!(op, Op::Setcar).then_some(pc))
            .collect();
        assert_eq!(
            store_pcs,
            vec![expected_store_pc],
            "{fixture:?}: unique Setcar"
        );
        store_pcs[0]
    };
    let proof_leaf = crate::test_support::install_exact_tier_leaf_for_test(
        &mut ctx,
        proof_function,
        SelectedTier::Opt,
    );
    let selected_tier = proof_leaf.selected_tier();
    assert_eq!(
        selected_tier,
        SelectedTier::Opt,
        "{fixture:?}: M3 proof fixture requires the actual optimizing producer"
    );
    {
        let receipts = proof_leaf
            .obs
            .store_receipts
            .as_ref()
            .expect("actual Opt compilation must collect emission receipts")
            .borrow();
        assert_eq!(receipts.len(), 1, "one explicit store in this native leaf");
        let receipt = &receipts[0];
        assert_eq!(receipt.source_op_pc as usize, proof_store_pc);
        assert!(
            !receipt.is_cdr,
            "{fixture:?}: selected store must emit Setcar"
        );
        assert!(
            receipt.guarded_owner_exact_word,
            "actual emitted owner proof must be exact-word GuardedCons"
        );
        assert!(
            receipt.stored_fixnum_exact_word,
            "actual consumed value proof must be exact-word Fixnum"
        );
        eprintln!(
            "M3 fixture={fixture:?} name={proof_name} raw={expected_raw:?} depth={expected_depth} store_pc={proof_store_pc} selected_tier={selected_tier:?} receipts={receipts:?}"
        );
    }
    // These are cells of the retained native leaf, not a Context-wide total.
    let proof_entries = proof_leaf
        .obs
        .entry_counter()
        .expect("exact-tier compilation must emit native entry counting");
    let proof_exits = || {
        (
            proof_leaf.obs.deopt_at.get(),
            proof_leaf.obs.deopt_rerun.get(),
            proof_leaf.obs.chain_deopts.get(),
            proof_leaf.obs.signals.get(),
        )
    };
    let warm_entries = proof_entries.get();
    let warm_exits = proof_exits();
    assert_eq!(
        eval_str(&mut ctx, &format!("({proof_name} itu-p10-dummy)")),
        "77"
    );
    let warm_entries_after = proof_entries.get();
    let warm_exits_after = proof_exits();
    assert!(warm_entries_after > warm_entries);
    assert_eq!(
        warm_exits_after, warm_exits,
        "Off warm call must remain native"
    );

    // 2. Engage ITU and verify HEAP_JIT_BARRIER widens to BarrierWindow::ALL.
    ctx.set_itu_mode_for_test(Some(ItuMode::Verify));
    eval_str(
        &mut ctx,
        r#"(progn
             (fset 'itu-p10-engage (eval '(function (lambda () (+ 1 2))) t))
             (itu-p10-engage))"#,
    );
    assert!(ctx.tagged_heap.is_itu_cons_engaged());
    assert_eq!(
        ctx.tagged_heap.jit_barrier_window_for_test(),
        BarrierWindow::ALL
    );

    // 3. Watch `itu-p10-cell` and `itu-p10-blv`'s BLV valcell + defcell in
    //    WorldItuWriteState so every JIT cons store to them MUST notify the sink.
    let target_cell = ctx.eval_str("itu-p10-cell").expect("read itu-p10-cell");
    assert!(target_cell.is_cons());
    let blv_sym = intern("itu-p10-blv");
    let (blv_valcell, blv_defcell) = {
        let blv = ctx
            .obarray
            .blv(blv_sym)
            .expect("itu-p10-blv must be localized");
        (blv.valcell(), blv.defcell())
    };
    assert!(blv_valcell.is_cons());
    assert!(blv_defcell.is_cons());

    let _watch_handle = ctx.world_lease().itu_write_state().register_proto(vec![
        target_cell.bits() & !TAG_MASK,
        blv_valcell.bits() & !TAG_MASK,
        blv_defcell.bits() & !TAG_MASK,
    ]);

    // 4. Verify every already-JIT-compiled native cons store reaches the shim
    //    and notifies the World sink (including proven fixnum stores and BLV
    //    varset / varbind / unbind).
    let before = ctx.itu_sink_stats_for_test().published;
    assert_eq!(
        eval_str(&mut ctx, "(p10-bc-setcar itu-p10-cell 'sym1)"),
        "sym1"
    );
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 1);

    assert_eq!(
        eval_str(&mut ctx, "(p10-bc-setcar-fixnum itu-p10-cell)"),
        "42"
    );
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 2);

    assert_eq!(
        eval_str(&mut ctx, "(p10-bc-setcdr itu-p10-cell 'sym2)"),
        "sym2"
    );
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 3);

    assert_eq!(
        eval_str(&mut ctx, "(p10-bc-setcdr-fixnum itu-p10-cell)"),
        "99"
    );
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 4);

    assert_eq!(eval_str(&mut ctx, "(p10-bc-blv-set 123)"), "123");
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 5);

    // `let` binds (1 store) and unbinds (1 store) the BLV valcell.
    assert_eq!(eval_str(&mut ctx, "(p10-bc-blv-let 456)"), "456");
    assert_eq!(ctx.itu_sink_stats_for_test().published, before + 7);
    assert_eq!(eval_str(&mut ctx, "itu-p10-blv"), "123");

    // The already-compiled exact Opt fixture must enter this same native leaf
    // under ALL routing. Success obtained by deopt/interpreter fallback does
    // not qualify, even if it happens to notify the sink and return 77.
    let proof_published = ctx.itu_sink_stats_for_test().published;
    let proof_entries_before = proof_entries.get();
    let proof_exits_before = proof_exits();
    assert_eq!(
        eval_str(&mut ctx, &format!("({proof_name} itu-p10-cell)")),
        "77"
    );
    // No other Lisp evaluation may intervene before these native counters.
    let proof_entries_after = proof_entries.get();
    let proof_exits_after = proof_exits();
    let proof_sink_after = ctx.itu_sink_stats_for_test();
    assert!(
        proof_entries_after > proof_entries_before,
        "the retained exact Opt leaf must actually enter native code"
    );
    assert_eq!(
        proof_exits_after, proof_exits_before,
        "native entry followed by deopt/rerun/chain/signal is not M3 evidence"
    );
    assert_eq!(proof_sink_after.published, proof_published + 1);
    assert_eq!(proof_sink_after.active_reservations, 0);
    eprintln!(
        "M3 fixture={fixture:?} native Off(entries={warm_entries}->{warm_entries_after},exits={warm_exits:?}->{warm_exits_after:?}); engaged(entries={proof_entries_before}->{proof_entries_after},exits={proof_exits_before:?}->{proof_exits_after:?},published={proof_published}->{},active_reservations={})",
        proof_sink_after.published, proof_sink_after.active_reservations,
    );
    assert_eq!(eval_str(&mut ctx, "(car itu-p10-cell)"), "77");

    // Retain the looping hot-JIT publication control under engagement.
    // Reset the cdr to nil so it visits exactly `itu-p10-cell`.
    eval_str(&mut ctx, "(setcdr itu-p10-cell nil)");
    let before_opt = ctx.itu_sink_stats_for_test().published;
    assert_eq!(
        eval_str(&mut ctx, "(p10-bc-opt-guarded-setcar itu-p10-cell)"),
        "nil"
    );
    assert_eq!(eval_str(&mut ctx, "(car itu-p10-cell)"), "77");
    assert_eq!(ctx.itu_sink_stats_for_test().published, before_opt + 1);
    assert_eq!(ctx.itu_sink_stats_for_test().active_reservations, 0);

    // 5. L-b: `neovm_jit_unobserved_collection_owner` must return 0 and never
    //    re-narrow `HEAP_JIT_BARRIER` away from `BarrierWindow::ALL` while engaged.
    let refined = unsafe { neovm_jit_unobserved_collection_owner(target_cell.bits() as i64) };
    assert_eq!(refined, 0);
    assert_eq!(
        ctx.tagged_heap.jit_barrier_window_for_test(),
        BarrierWindow::ALL
    );
}

#[test]
fn running_operand_reads_next_argument_without_replaying_prefix() {
    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Call1);
    eval_str(
        &mut ctx,
        r#"(progn
             (defvar itu-operand-edits 0)
             (fset 'itu-operand-edit
                   (eval '(lambda ()
                            (setq itu-operand-edits (1+ itu-operand-edits))
                            (setcar (cdr (cdr (car (aref (symbol-function 'itu-operand-target) 1)))) 7))
                         t))
             (fset 'itu-operand-target (eval '(lambda () (list (itu-operand-edit) 1 2)) t)))"#,
    );
    ctx.clear_itu_cache_for_test();
    assert_eq!(
        eval_str(&mut ctx, "(list (itu-operand-target) itu-operand-edits)"),
        "((7 7 2) 1)",
    );
    assert!(ctx.itu_stats_for_test().compiled > 0);
}

/// A contained panic unwinds through `with_itu_activation` without its pop.
/// The boundary that recovers it into Lisp must drop the dead activations
/// above the boundary and keep the live frames below it.
#[test]
fn panic_recovery_truncates_to_the_boundary_activation_depth() {
    fn frame(owner_specpdl_index: usize) -> ItuActiveFrame {
        ItuActiveFrame {
            owner_specpdl_index,
            entry_specpdl_len: 0,
            cache_key: ItuKey {
                body_bits: 0,
                arglist_bits: 0,
                mode: ItuBindingMode::Dynamic,
            },
            hidden_bc_bits: 0,
            bc_frame_base: None,
            active_pc: None,
            entry_depth: 0,
            inlined_fault: None,
            frame_map: Arc::new(ItuFrameMap::new(
                SmallVec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                ItuBindingMode::Dynamic,
                SmallVec::new(),
            )),
            lexical: false,
            body_resume: None,
            virtual_debug_on_exit: SmallVec::new(),
        }
    }

    let mut ctx = new_itu_ctx(ItuMode::On, ItuTrigger::Hybrid);
    // The frame below the boundary belongs to a scope the panic did not
    // destroy: Lisp inside an activation can call a dynamic module.
    ctx.itu.active_frames.push(frame(0));
    let snapshot = ctx.module_boundary_snapshot();
    // The frame above the boundary belongs to the extent the panic destroyed.
    ctx.itu.active_frames.push(frame(1));
    assert_eq!(ctx.itu.active_frames().len(), 2);
    ctx.restore_module_boundary(&snapshot);
    let frames = ctx.itu.active_frames();
    assert_eq!(
        frames.len(),
        1,
        "panic recovery must drop only activations above the boundary"
    );
    assert_eq!(
        frames[0].owner_specpdl_index, 0,
        "the live activation below the boundary must survive"
    );
}
