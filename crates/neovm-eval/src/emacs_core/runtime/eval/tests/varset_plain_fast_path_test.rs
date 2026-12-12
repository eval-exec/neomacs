//! `setq` of a special variable (`Op::VarSet`, GNU `Bvarset`) through the
//! plain-cell fast path, `Context::try_set_plain_variable`.
//!
//! The fast path is one store; the general path is ~800 instructions. Every
//! shape the general path treats specially must be refused by the fast path,
//! or a write silently skips a constant check, a watcher, an alias, a
//! buffer-local cell or a host projection. Each case below writes through
//! bytecode `VarSet` on BOTH the interpreter and the JIT baseline shim, and
//! checks what Lisp observes afterwards.

use crate::emacs_core::bytecode::{ByteCodeFunction, Vm};
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::error::{FlowKind, FlowResultExt};
use neovm_value::intern::intern;
use neovm_value::value::{LambdaParams, Value};

/// `(lambda (v) (setq SYM v) nil)` as bytecode.
fn setter(sym: Value) -> (Vec<crate::emacs_core::bytecode::opcode::Op>, Vec<Value>) {
    use crate::emacs_core::bytecode::opcode::Op;
    (
        vec![Op::StackRef(0), Op::VarSet(0), Op::Nil, Op::Return],
        vec![sym],
    )
}

#[derive(Clone, Copy, Debug)]
enum Engine {
    Interpreter,
    #[cfg(feature = "jit")]
    Jit,
}

const ENGINES: &[Engine] = &[
    Engine::Interpreter,
    #[cfg(feature = "jit")]
    Engine::Jit,
];

/// Run `(setq SYM value)` on `engine`; `Err(signal name)` if it signals.
fn run_setq(ev: &mut Context, engine: Engine, sym: Value, value: Value) -> Result<(), String> {
    let (ops, constants) = setter(sym);
    match engine {
        Engine::Interpreter => {
            let mut f = ByteCodeFunction::new(LambdaParams {
                required: vec![intern("v")],
                optional: Vec::new(),
                rest: None,
            });
            f.set_lexical(true);
            f.set_ops(ops);
            f.set_constants(constants.into());
            f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(8));
            let mut vm = Vm::from_context(ev);
            match vm.execute(&f, vec![value]).kinded() {
                Ok(_) => Ok(()),
                Err(FlowKind::Signal(sig)) => Err(sig.symbol_name().to_string()),
                Err(other) => Err(format!("{other:?}")),
            }
        }
        #[cfg(feature = "jit")]
        Engine::Jit => {
            use crate::emacs_core::jit::compile::{NativeRun, lower_leaf, take_pending_flow};
            let leaf = lower_leaf(&ops, &constants, 1).expect("setter lowers");
            let ctx = ev as *mut Context as *mut u8;
            match unsafe { leaf.call(ctx, &[value]) } {
                NativeRun::Ok(_) => Ok(()),
                NativeRun::Signal => {
                    match take_pending_flow().map(neovm_value::error::Flow::into_kind) {
                        Some(FlowKind::Signal(sig)) => Err(sig.symbol_name().to_string()),
                        other => Err(format!("{other:?}")),
                    }
                }
                other => Err(format!("unexpected {other:?}")),
            }
        }
    }
}

/// Run `(setq SYM value)` on `engine` and return how many plain value cells
/// were written through the store-only path. The general path writes through
/// `set_symbol_value_id` and never counts, so 1 means the fast path ran — at
/// the call site the engine uses, since `assign_var_id` does not offer it.
fn fast_path_visits(ev: &mut Context, engine: Engine, sym: Value, value: Value) -> usize {
    use neovm_value::symbol::plain_value_slot_visits;
    use neovm_value::test_support::authority::reset_plain_value_slot_visits;
    reset_plain_value_slot_visits();
    run_setq(ev, engine, sym, value).expect("setq succeeds");
    plain_value_slot_visits()
}

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(v) => print_value(&v).into_lisp_text(),
        Err(e) => format!("ERR {e:?}"),
    }
}

#[test]
fn a_plain_special_takes_the_fast_path_and_is_set() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(&mut ev, "(defvar vfp-plain 0)");
    let sym = Value::symbol("vfp-plain");
    assert!(
        ev.try_set_plain_variable(intern("vfp-plain"), Value::make_int(1)),
        "a plain defvar is the fast path's shape"
    );
    for (i, &engine) in ENGINES.iter().enumerate() {
        let n = 10 + i as i64;
        assert_eq!(
            fast_path_visits(&mut ev, engine, sym, Value::make_int(n)),
            1,
            "{engine:?}: a plain special is written by the store-only path"
        );
        assert_eq!(eval(&mut ev, "vfp-plain"), n.to_string(), "{engine:?}");
    }
    // An unbound special is still a plain cell: the store binds it.
    eval(&mut ev, "(defvar vfp-unbound)");
    for &engine in ENGINES {
        eval(&mut ev, "(makunbound 'vfp-unbound)");
        assert_eq!(
            fast_path_visits(
                &mut ev,
                engine,
                Value::symbol("vfp-unbound"),
                Value::make_int(3)
            ),
            1,
            "{engine:?}: an unbound plain special too"
        );
        assert_eq!(eval(&mut ev, "vfp-unbound"), "3", "{engine:?}");
    }
    // A let binding is undone by the unbind, whatever the setq inside did.
    for &engine in ENGINES {
        eval(&mut ev, "(setq vfp-plain 1)");
        let depth = ev.specpdl.len();
        ev.try_specbind(intern("vfp-plain"), Value::make_int(2))
            .expect("let");
        assert_eq!(
            fast_path_visits(&mut ev, engine, sym, Value::make_int(7)),
            1,
            "{engine:?}: and under a let"
        );
        assert_eq!(eval(&mut ev, "vfp-plain"), "7", "{engine:?}");
        ev.unbind_to(depth);
        assert_eq!(
            eval(&mut ev, "vfp-plain"),
            "1",
            "{engine:?}: the let restores"
        );
    }
}

/// Interpreted `setq` (`sf_setq`), not bytecode `VarSet`. The store-only path
/// has to be the one `assign_setq_dynamic_by_id` takes for a plain special;
/// the general path writes through `set_symbol_value_id` and does not count.
#[test]
fn interpreted_setq_of_a_plain_special_uses_the_store_only_path() {
    use neovm_value::symbol::plain_value_slot_visits;
    use neovm_value::test_support::authority::reset_plain_value_slot_visits;

    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.set_lexical_binding(true);
    eval(&mut ev, "(defvar vfp-ispecial 0)");

    reset_plain_value_slot_visits();
    assert_eq!(eval(&mut ev, "(setq vfp-ispecial 4)"), "4");
    assert_eq!(
        plain_value_slot_visits(),
        1,
        "interpreted setq of a plain special is one plain store"
    );

    reset_plain_value_slot_visits();
    assert_eq!(
        eval(&mut ev, "(let ((vfp-ilex 1)) (setq vfp-ilex 2) vfp-ilex)"),
        "2"
    );
    assert_eq!(
        plain_value_slot_visits(),
        0,
        "a lexical setq does not write the value cell"
    );
    assert_eq!(eval(&mut ev, "(boundp 'vfp-ilex)"), "nil");

    eval(
        &mut ev,
        "(progn (defvar vfp-ibase 0) (defvaralias 'vfp-ialias 'vfp-ibase))",
    );
    reset_plain_value_slot_visits();
    assert_eq!(eval(&mut ev, "(setq vfp-ialias 5)"), "5");
    assert_eq!(
        plain_value_slot_visits(),
        0,
        "an alias stays on the checked path"
    );
    assert_eq!(eval(&mut ev, "vfp-ibase"), "5");

    reset_plain_value_slot_visits();
    let refused = eval(&mut ev, "(setq nil 1)");
    assert!(
        refused.contains("setting-constant") || refused.contains("SettingConstant"),
        "{refused}"
    );
    assert_eq!(plain_value_slot_visits(), 0, "nil is not a plain store");

    // A lambda parameter named nil is a real dynamic binding of a constant.
    // The fast path must refuse it; the checked path performs the assignment.
    assert_eq!(
        eval(&mut ev, "(funcall (lambda (nil) (setq nil 8) nil) 8)"),
        "8"
    );
}

#[test]
fn constants_keep_the_setting_constant_rule() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    for &engine in ENGINES {
        assert_eq!(
            run_setq(&mut ev, engine, Value::NIL, Value::make_int(1)),
            Err("setting-constant".to_string()),
            "{engine:?}: (setq nil 1)"
        );
        assert_eq!(
            run_setq(&mut ev, engine, Value::T, Value::make_int(1)),
            Err("setting-constant".to_string()),
            "{engine:?}: (setq t 1)"
        );
        let kw = Value::keyword("vfp-key");
        // A keyword given a property still has an obarray slot; it must stay
        // a constant.
        eval(&mut ev, "(put :vfp-key 'vfp-prop 1)");
        assert!(!ev.try_set_plain_variable(intern(":vfp-key"), Value::make_int(1)));
        assert_eq!(
            run_setq(&mut ev, engine, kw, Value::make_int(1)),
            Err("setting-constant".to_string()),
            "{engine:?}: (setq :vfp-key 1)"
        );
        assert_eq!(
            run_setq(&mut ev, engine, kw, kw),
            Ok(()),
            "{engine:?}: a keyword set to itself is a silent no-op"
        );
        eval(&mut ev, "(defconst vfp-const 5)");
        // `defconst` is not `SYMBOL_NOWRITE` in GNU either: setq succeeds.
        assert_eq!(
            run_setq(
                &mut ev,
                engine,
                Value::symbol("vfp-const"),
                Value::make_int(6)
            ),
            Ok(())
        );
    }
}

#[test]
fn watchers_aliases_and_buffer_locals_keep_the_general_path() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn
           (defvar vfp-watched 0)
           (defvar vfp-events nil)
           (add-variable-watcher 'vfp-watched
             (lambda (sym newval op where) (setq vfp-events (cons (list sym newval op) vfp-events))))
           (defvar vfp-base 0)
           (defvaralias 'vfp-alias 'vfp-base)
           (defvar vfp-local 1))",
    );
    for (i, &engine) in ENGINES.iter().enumerate() {
        let n = 20 + i as i64;
        // Watched: the watcher sees the write.
        run_setq(
            &mut ev,
            engine,
            Value::symbol("vfp-watched"),
            Value::make_int(n),
        )
        .expect("setq");
        assert_eq!(
            eval(&mut ev, "(car vfp-events)"),
            format!("(vfp-watched {n} set)"),
            "{engine:?}: the watcher ran"
        );
        // Alias: the write lands on the target.
        assert_eq!(
            fast_path_visits(
                &mut ev,
                engine,
                Value::symbol("vfp-alias"),
                Value::make_int(n)
            ),
            0,
            "{engine:?}: an alias takes the general path"
        );
        assert_eq!(
            eval(&mut ev, "vfp-base"),
            n.to_string(),
            "{engine:?}: alias target"
        );
        // Buffer-local: the local cell changes, the default does not.
        eval(&mut ev, "(make-local-variable 'vfp-local)");
        run_setq(
            &mut ev,
            engine,
            Value::symbol("vfp-local"),
            Value::make_int(n),
        )
        .expect("setq");
        assert_eq!(
            eval(&mut ev, "vfp-local"),
            n.to_string(),
            "{engine:?}: local"
        );
        assert_eq!(
            eval(&mut ev, "(default-value 'vfp-local)"),
            "1",
            "{engine:?}: default"
        );
    }
    assert!(!ev.try_set_plain_variable(intern("vfp-watched"), Value::NIL));
    assert!(!ev.try_set_plain_variable(intern("vfp-alias"), Value::NIL));
    assert!(!ev.try_set_plain_variable(intern("vfp-local"), Value::NIL));
}

#[test]
fn host_projected_variables_are_still_republished() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    for &engine in ENGINES {
        // The cached quit state.
        assert_eq!(
            fast_path_visits(&mut ev, engine, Value::symbol("inhibit-quit"), Value::T),
            0,
            "{engine:?}: a projected variable takes the publishing path"
        );
        assert!(
            ev.inhibit_quit.is_truthy(),
            "{engine:?}: inhibit-quit republished"
        );
        run_setq(&mut ev, engine, Value::symbol("inhibit-quit"), Value::NIL).expect("setq");
        assert!(
            ev.inhibit_quit.is_nil(),
            "{engine:?}: inhibit-quit republished"
        );
        // The evaluator depth limit.
        run_setq(
            &mut ev,
            engine,
            Value::symbol("max-lisp-eval-depth"),
            Value::make_int(4321),
        )
        .expect("setq");
        assert_eq!(
            ev.max_depth, 4321,
            "{engine:?}: max-lisp-eval-depth republished"
        );
        // A display variable marks redisplay and carries the dedicated
        // `display_affecting` byte inside `SYMCELL_INLINE_WRITE_MASK` so both
        // `setq` and `let` bind/unwind refuse the untrapped fast tiers with
        // zero extra instructions on non-display variables, without setting
        // `SymbolFlags::runtime_projected` (preserving parallel admission).
        assert!(
            !ev.obarray
                .is_plain_value_cell_id(intern("glyphless-char-display")),
            "{engine:?}: display variable must carry display_affecting so fast tiers refuse it"
        );
        assert!(
            ev.obarray
                .is_display_affecting_id(intern("glyphless-char-display")),
            "{engine:?}: glyphless-char-display must be marked display_affecting"
        );
        assert!(
            !ev.obarray
                .get_by_id(intern("glyphless-char-display"))
                .is_some_and(|sym| sym.flags().runtime_projected()),
            "{engine:?}: plain display variable must not set runtime_projected"
        );
        let before = ev.display_var_change_count;
        assert_eq!(
            fast_path_visits(
                &mut ev,
                engine,
                Value::symbol("glyphless-char-display"),
                Value::NIL
            ),
            0,
            "{engine:?}: a plain display variable takes the publishing path"
        );
        assert!(
            ev.display_var_change_count > before,
            "{engine:?}: a plain display variable's write reaches redisplay"
        );
        let before = ev.display_var_change_count;
        run_setq(
            &mut ev,
            engine,
            Value::symbol("truncate-partial-width-windows"),
            Value::make_int(50),
        )
        .expect("setq");
        assert!(
            ev.display_var_change_count > before,
            "{engine:?}: a display variable write reaches redisplay"
        );
    }
    for name in [
        "inhibit-quit",
        "quit-flag",
        "max-lisp-eval-depth",
        "gc-cons-threshold",
        "gc-cons-percentage",
        "input-decode-map",
        "local-function-key-map",
        "truncate-partial-width-windows",
        "glyphless-char-display",
        "buffer-undo-list",
    ] {
        assert!(
            !ev.try_set_plain_variable(intern(name), Value::NIL),
            "{name} must take the publishing path"
        );
    }
}

#[test]
fn display_vars_are_marked_display_affecting_and_bump_epoch_on_every_transition() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());

    // Every display-invalidating `WindowLayoutVariable` carries the dedicated
    // `display_affecting` byte; an ordinary variable does not, keeping the
    // `let` fast path free of extra checks while leaving `runtime_projected`
    // (and parallel admission) untouched for plain display variables.
    for var in neovm_value::display_vocab::WindowLayoutVariable::display_invalidating_vars() {
        let id = var.sym_id();
        let name = var.name();
        assert!(
            ev.obarray.is_display_affecting_id(id),
            "display variable {name} must be marked display_affecting"
        );
        assert!(
            !ev.obarray.is_plain_value_cell_id(id),
            "display variable {name} must be refused by plain fast path"
        );
        assert!(
            ev.runtime_binding_has_projection(id),
            "display variable {name} must be in runtime_projection_mask"
        );
    }
    for plain_display in [
        "char-property-alias-alist",
        "standard-display-table",
        "nobreak-char-display",
        "glyphless-char-display",
    ] {
        let id = intern(plain_display);
        assert!(
            !ev.obarray
                .get_by_id(id)
                .is_some_and(|sym| sym.flags().runtime_projected()),
            "plain display variable {plain_display} must not set runtime_projected"
        );
    }
    let ordinary = intern("neomacs--ordinary-non-display-var");
    ev.obarray
        .intern_member("neomacs--ordinary-non-display-var");
    ev.set_variable("neomacs--ordinary-non-display-var", Value::fixnum(1));
    assert!(
        !ev.obarray.is_display_affecting_id(ordinary)
            && !ev
                .obarray
                .get_by_id(ordinary)
                .is_some_and(|sym| sym.flags().runtime_projected()),
        "ordinary variable must stay unprojected and non-display on the fast path"
    );
    let before_ordinary = ev.display_var_change_count;
    assert!(ev.specbind_plain_untrapped_fast(ordinary, Value::fixnum(2)));
    assert_eq!(ev.display_var_change_count, before_ordinary);
    ev.unbind_to(0);
    assert_eq!(ev.display_var_change_count, before_ordinary);

    // Helper: assert `specbind_resolved` bumps on bind AND `unbind_to` bumps on unwind.
    let assert_let_bind_and_unwind_bump = |ev: &mut Context, sym_name: &str, val: Value| {
        let id = intern(sym_name);
        let depth = ev.specpdl.len();
        let before_bind = ev.display_var_change_count;
        ev.specbind_resolved(id, val).expect("specbind");
        let after_bind = ev.display_var_change_count;
        assert!(
            after_bind > before_bind,
            "{sym_name}: let bind must bump display_var_change_count ({before_bind} -> {after_bind})"
        );
        let _ = ev
            .unbind_to_with_result(depth, Ok(Value::NIL))
            .expect("unbind");
        let after_unwind = ev.display_var_change_count;
        assert!(
            after_unwind > after_bind,
            "{sym_name}: let unwind must bump display_var_change_count ({after_bind} -> {after_unwind})"
        );
    };

    // 1. BufferObjFwd (default + buffer-local): truncate-lines, word-wrap, tab-width, line-spacing
    assert_let_bind_and_unwind_bump(&mut ev, "truncate-lines", Value::T);
    ev.eval_str("(set (make-local-variable 'truncate-lines) nil)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "truncate-lines", Value::T);
    ev.eval_str("(set (make-local-variable 'word-wrap) t)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "word-wrap", Value::NIL);
    ev.eval_str("(set (make-local-variable 'tab-width) 4)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "tab-width", Value::fixnum(16));
    ev.eval_str("(set (make-local-variable 'line-spacing) nil)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "line-spacing", Value::fixnum(10));

    // 2. Localized (default + buffer-local): face-remapping-alist, display-line-numbers
    ev.eval_str("(set (make-local-variable 'face-remapping-alist) '((default :height 2.0)))")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "face-remapping-alist", Value::NIL);
    ev.eval_str("(set (make-local-variable 'display-line-numbers) t)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "display-line-numbers", Value::NIL);

    // 3. Plainval global + S1 layout-read variables:
    // truncate-partial-width-windows, standard-display-table,
    // large-hscroll-threshold, fill-column, neomacs-visual-cursors,
    // neomacs-cursor-effect
    ev.eval_str("(setq truncate-partial-width-windows 50)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "truncate-partial-width-windows", Value::NIL);
    assert_let_bind_and_unwind_bump(&mut ev, "standard-display-table", Value::NIL);
    assert_let_bind_and_unwind_bump(&mut ev, "large-hscroll-threshold", Value::fixnum(500));
    assert_let_bind_and_unwind_bump(&mut ev, "fill-column", Value::fixnum(40));
    assert_let_bind_and_unwind_bump(&mut ev, "neomacs-visual-cursors", Value::T);
    assert_let_bind_and_unwind_bump(&mut ev, "neomacs-cursor-effect", Value::NIL);

    // 3b. makunbound on a plain display variable must invalidate redisplay and
    // bump display_var_change_count.
    ev.eval_str("(setq neomacs-visual-cursors t)").unwrap();
    let before_makunbound = (ev.redisplay_generation(), ev.display_var_change_count);
    ev.eval_str("(makunbound 'neomacs-visual-cursors)").unwrap();
    assert!(
        ev.redisplay_generation() > before_makunbound.0
            && ev.display_var_change_count > before_makunbound.1,
        "makunbound on display variable neomacs-visual-cursors must invalidate redisplay and bump epoch"
    );
    ev.eval_str("(setq neomacs-visual-cursors nil)").unwrap();

    // 3c. Compiled bytecode VM + native JIT `let` bind + unwind path
    // (`Op::VarBind` + `Op::Unbind` -> `pop_simple_specpdl_suffix_compiled`
    // and Cranelift JIT `lower_leaf` refusing inline bind/unbind for display
    // variables).
    {
        use crate::emacs_core::bytecode::opcode::Op;
        for (sym_name, val) in [
            ("truncate-lines", Value::T),
            ("face-remapping-alist", Value::NIL),
            ("truncate-partial-width-windows", Value::NIL),
            ("neomacs-visual-cursors", Value::T),
        ] {
            let sym_val = Value::symbol(sym_name);
            let ops = vec![
                Op::Constant(0),
                Op::VarBind(1),
                Op::Constant(2),
                Op::Unbind(1),
                Op::Return,
            ];
            let constants = vec![val, sym_val, Value::fixnum(1)];
            let mut f = ByteCodeFunction::new(LambdaParams {
                required: Vec::new(),
                optional: Vec::new(),
                rest: None,
            });
            f.set_lexical(true);
            f.set_ops(ops.clone());
            f.set_constants(constants.clone().into());
            f.set_max_stack(crate::emacs_core::bytecode::StackDepth::for_test(4));
            let before_bc = ev.display_var_change_count;
            let mut vm = Vm::from_context(&mut ev);
            let res = vm.execute(&f, vec![]).expect("compiled let");
            assert_eq!(res, Value::fixnum(1));
            assert!(
                ev.display_var_change_count >= before_bc + 2,
                "bytecode VM let bind+unwind on {sym_name} must bump display_var_change_count twice ({before_bc} -> {})",
                ev.display_var_change_count
            );
            #[cfg(feature = "jit")]
            {
                use crate::emacs_core::jit::compile::{NativeRun, lower_leaf};
                if let Ok(leaf) = lower_leaf(&ops, &constants, 0) {
                    let before_jit = ev.display_var_change_count;
                    let ctx = &mut ev as *mut Context as *mut u8;
                    // SAFETY: leaf takes 0 args on a live Context.
                    let run = unsafe { leaf.call(ctx, &[]) };
                    assert!(
                        matches!(run, NativeRun::Ok(v) if v == Value::fixnum(1).bits()),
                        "JIT let bind+unwind on {sym_name} returned {run:?}"
                    );
                    assert!(
                        ev.display_var_change_count >= before_jit + 2,
                        "JIT let bind+unwind on {sym_name} must bump display_var_change_count twice ({before_jit} -> {})",
                        ev.display_var_change_count
                    );
                }
            }
        }
    }

    // 4. Variable alias targeting a display variable
    ev.eval_str("(defvaralias 'neomacs--test-trunc-alias 'truncate-lines)")
        .unwrap();
    assert_let_bind_and_unwind_bump(&mut ev, "neomacs--test-trunc-alias", Value::T);

    // 5. kill-local-variable (BufferObjFwd & Localized) and kill-all-local-variables
    // Under GNU redisplay scoping, buffer-local display-var writes and kills
    // invalidate only the target buffer's `body_redisplay_revision` without
    // bumping global `display_var_change_count` (which would wake unrelated windows).
    {
        let other_buf = ev.edit.buffers.create_buffer("*kalv-other*");
        let current_buf = ev.edit.buffers.current_buffer_id().expect("current buffer");
        let probe_win = neovm_edit::emacs_core::display_metrics::WindowId(1);

        let before_current_body = ev.body_redisplay_revision(probe_win, current_buf);
        let before_other_body = ev.body_redisplay_revision(probe_win, other_buf);
        let before_display_var = ev.display_var_change_count;
        ev.eval_str("(kill-local-variable 'truncate-lines)")
            .unwrap();
        assert_ne!(
            ev.body_redisplay_revision(probe_win, current_buf),
            before_current_body,
            "kill-local-variable on BufferObjFwd display var must bump current buffer's body_redisplay_revision"
        );
        assert_eq!(
            ev.body_redisplay_revision(probe_win, other_buf),
            before_other_body,
            "kill-local-variable on BufferObjFwd display var must not disturb other buffers"
        );
        assert_eq!(
            ev.display_var_change_count, before_display_var,
            "kill-local-variable on BufferObjFwd display var must not bump global display_var_change_count"
        );

        let before_current_body = ev.body_redisplay_revision(probe_win, current_buf);
        let before_other_body = ev.body_redisplay_revision(probe_win, other_buf);
        let before_display_var = ev.display_var_change_count;
        ev.eval_str("(kill-local-variable 'face-remapping-alist)")
            .unwrap();
        assert_ne!(
            ev.body_redisplay_revision(probe_win, current_buf),
            before_current_body,
            "kill-local-variable on Localized display var must bump current buffer's body_redisplay_revision"
        );
        assert_eq!(
            ev.body_redisplay_revision(probe_win, other_buf),
            before_other_body,
            "kill-local-variable on Localized display var must not disturb other buffers"
        );
        assert_eq!(
            ev.display_var_change_count, before_display_var,
            "kill-local-variable on Localized display var must not bump global display_var_change_count"
        );

        // Buffer-local display-var writes (such as `font-lock-change-mode`'s
        // `(setq-local char-property-alias-alist ...)` during
        // `kill-all-local-variables`) must invalidate only the target buffer
        // without bumping global `display_var_change_count`.
        let before_current_body = ev.body_redisplay_revision(probe_win, current_buf);
        let before_other_body = ev.body_redisplay_revision(probe_win, other_buf);
        let before_display_var = ev.display_var_change_count;
        ev.eval_str(
            "(set (make-local-variable 'char-property-alias-alist) '((face font-lock-face)))",
        )
        .unwrap();
        assert_ne!(
            ev.body_redisplay_revision(probe_win, current_buf),
            before_current_body,
            "buffer-local char-property-alias-alist write must bump current buffer's body_redisplay_revision"
        );
        assert_eq!(
            ev.body_redisplay_revision(probe_win, other_buf),
            before_other_body,
            "buffer-local char-property-alias-alist write must not disturb other buffers"
        );
        assert_eq!(
            ev.display_var_change_count, before_display_var,
            "buffer-local display-var write under GNU policy must not bump global display_var_change_count"
        );

        ev.eval_str("(set (make-local-variable 'word-wrap) t)")
            .unwrap();
        let before_current_body = ev.body_redisplay_revision(probe_win, current_buf);
        let before_other_body = ev.body_redisplay_revision(probe_win, other_buf);
        let before_display_var = ev.display_var_change_count;
        ev.eval_str("(kill-all-local-variables)").unwrap();
        assert_ne!(
            ev.body_redisplay_revision(probe_win, current_buf),
            before_current_body,
            "kill-all-local-variables must bump buffer-scoped body_redisplay_revision for current buffer"
        );
        assert_eq!(
            ev.body_redisplay_revision(probe_win, other_buf),
            before_other_body,
            "kill-all-local-variables must not disturb unrelated buffers' body_redisplay_revision"
        );
        assert_eq!(
            ev.display_var_change_count, before_display_var,
            "kill-all-local-variables must not bump global display_var_change_count (wakes other windows)"
        );
    }

    // 6. Thread-switch suspend/resume of let-bound display variables (local + plain)
    ev.eval_str("(set (make-local-variable 'truncate-lines) nil)")
        .unwrap();
    let depth = ev.specpdl.len();
    ev.specbind_resolved(intern("truncate-lines"), Value::T)
        .unwrap();
    ev.specbind_resolved(intern("truncate-partial-width-windows"), Value::NIL)
        .unwrap();
    let before_suspend = ev.display_var_change_count;
    let token = ev
        .suspend_dynamic_bindings_for_thread_switch()
        .expect("suspend");
    let after_suspend = ev.display_var_change_count;
    assert!(
        after_suspend > before_suspend,
        "thread-switch suspend of display vars must bump display_var_change_count"
    );
    ev.resume_dynamic_bindings_for_thread_switch(token)
        .expect("resume");
    let after_resume = ev.display_var_change_count;
    assert!(
        after_resume > after_suspend,
        "thread-switch resume of display vars must bump display_var_change_count"
    );
    let _ = ev.unbind_to_with_result(depth, Ok(Value::NIL)).unwrap();
}
