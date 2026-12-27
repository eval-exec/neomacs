//! Phase 0 step 2, round 3b: the owner-aware variable API answers the
//! running owner's binding of a projected variable, and canonical storage
//! (what every other owner sees) otherwise.

use super::super::owner_bindings::Channel;
use super::VariableView;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::intern::intern;
use neovm_value::symbol::CanonicalAccess;
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn context(projected: bool) -> Context {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (defvar tva-v 5)
                (defvar tva-auto 5) (make-variable-buffer-local 'tva-auto))",
    );
    if projected {
        for name in ["tva-v", "tva-auto"] {
            ev.project_thread_variable_for_test(intern(name))
                .unwrap_or_else(|| panic!("{name} projects"));
        }
    }
    ev
}

fn show(value: Option<Value>) -> String {
    value.map_or_else(|| "void".to_owned(), |value| print_value(&value))
}

fn canonical(ev: &mut Context, name: &str) -> String {
    print_value(&ev.owner_canonical_value(intern(name), Channel::Default))
}

#[test]
fn a_dormant_context_reads_and_writes_canonical_storage() {
    for projected in [false, true] {
        let mut ev = context(projected);
        assert_eq!(show(ev.default_value_only_by_name("tva-v")), "5");
        ev.store_variable_by_name("tva-v", Value::fixnum(6));
        assert_eq!(eval(&mut ev, "tva-v"), "6");
        assert_eq!(canonical(&mut ev, "tva-v"), "6");
        assert!(ev.variables().boundp_by_name("tva-v"));
        eval(&mut ev, "(makunbound \'tva-v)");
        assert_eq!(eval(&mut ev, "(boundp 'tva-v)"), "nil");
        assert_eq!(show(ev.default_value_only_by_name("tva-v")), "void");
    }
}

#[test]
fn reads_answer_the_owner_binding() {
    let mut ev = context(true);
    let count = ev.specpdl.len();
    ev.try_specbind(intern("tva-v"), Value::fixnum(7))
        .expect("bind");
    assert_eq!(show(ev.default_value_only_by_name("tva-v")), "7");
    assert_eq!(
        print_value(&ev.variable_value_or_nil_without_buffer(
            neovm_value::symbol::BufferlessAccess::Test,
            intern("tva-v"),
        )),
        "7"
    );
    assert_eq!(show(ev.variables().default_value(intern("tva-v"))), "7");
    assert!(ev.variables().boundp(intern("tva-v")));
    let canonical_view = VariableView::canonical(CanonicalAccess::TEST, &ev.obarray);
    assert_eq!(
        show(canonical_view.value_without_buffer(
            neovm_value::symbol::BufferlessAccess::Test,
            intern("tva-v"),
        )),
        "void",
        "a projected cell's canonical half answers void; the owner answers"
    );
    assert_eq!(canonical(&mut ev, "tva-v"), "5");
    ev.unbind_to(count);
    assert_eq!(show(ev.default_value_only_by_name("tva-v")), "5");
}

#[test]
fn writes_under_a_binding_stay_the_owner_s() {
    let mut ev = context(true);
    let count = ev.specpdl.len();
    ev.try_specbind(intern("tva-v"), Value::fixnum(7))
        .expect("bind");
    ev.store_variable_by_name("tva-v", Value::fixnum(8));
    assert_eq!(eval(&mut ev, "tva-v"), "8");
    assert_eq!(canonical(&mut ev, "tva-v"), "5");
    eval(&mut ev, "(makunbound \'tva-v)");
    assert_eq!(eval(&mut ev, "(boundp 'tva-v)"), "nil");
    assert_eq!(canonical(&mut ev, "tva-v"), "5");
    ev.unbind_to(count);
    assert_eq!(eval(&mut ev, "tva-v"), "5");
}

#[test]
fn a_write_with_no_binding_reaches_canonical_storage() {
    let mut ev = context(true);
    let count = ev.specpdl.len();
    // A slab exists, but this owner binds nothing of tva-v.
    ev.try_specbind(intern("tva-auto"), Value::fixnum(1))
        .expect("bind another variable");
    ev.store_variable_by_name("tva-v", Value::fixnum(9));
    assert_eq!(canonical(&mut ev, "tva-v"), "9");
    ev.unbind_to(count);
    assert_eq!(eval(&mut ev, "tva-v"), "9");
}

#[test]
fn buffer_reads_answer_the_owner_local_binding() {
    let mut ev = context(true);
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" tva-b\")) (setq tva-auto 6))",
    );
    let count = ev.specpdl.len();
    ev.try_specbind(intern("tva-auto"), Value::fixnum(11))
        .expect("bind the local");
    let buffer = ev.edit.buffers.current_buffer();
    assert_eq!(
        show(ev.variables().value_in_buffer(buffer, intern("tva-auto"))),
        "11"
    );
    assert_eq!(
        show(ev.variable_value_in_current_buffer(intern("tva-auto"))),
        "11"
    );
    assert_eq!(show(ev.variables().default_value(intern("tva-auto"))), "5");
    ev.unbind_to(count);
    let buffer = ev.edit.buffers.current_buffer();
    assert_eq!(
        show(ev.variables().value_in_buffer(buffer, intern("tva-auto"))),
        "6"
    );
}

#[test]
fn the_reader_shorthand_cell_read_falls_through_to_the_owner() {
    // `read_symbol_shorthands_value` reads the variable's cell directly; a
    // projected cell answers void there, so the read takes the general,
    // owner-aware lookup.
    let mut ev = context(false);
    let id = intern("read-symbol-shorthands");
    ev.project_thread_variable_for_test(id)
        .expect("read-symbol-shorthands projects");
    let shorthands = |ev: &Context| {
        print_value(&crate::emacs_core::builtins::symbols::read_symbol_shorthands_value(ev))
    };
    assert_eq!(shorthands(&ev), "nil");
    let count = ev.specpdl.len();
    let binding = ev
        .eval_str("'((\"tva-\" . \"tvb-\"))")
        .expect("shorthand alist");
    ev.try_specbind(id, binding).expect("bind");
    assert_eq!(shorthands(&ev), "((\"tva-\" . \"tvb-\"))");
    ev.unbind_to(count);
    assert_eq!(shorthands(&ev), "nil");
}

#[test]
fn value_in_buffer_preserves_void_buffer_local_binding() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let void_buf = ev.edit.buffers.create_buffer("tva-void-local");
    let other_buf = ev.edit.buffers.create_buffer("tva-other");
    ev.edit.buffers.set_current(void_buf);
    eval(
        &mut ev,
        "(progn
           (makunbound 'tva-void-local-var)
           (make-local-variable 'tva-void-local-var)
           (set-default 'tva-void-local-var 'global-default))",
    );
    let sym = intern("tva-void-local-var");
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(void_buf), sym)
        ),
        "void"
    );
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(other_buf), sym)
        ),
        "global-default"
    );
}

/// GNU minibuf.c:1370-1383: HIST `t`, alone or as the car of `(t . POS)`,
/// stays `t`; only a nil HISTVAR becomes `minibuffer-history`.
#[test]
fn minibuffer_history_spec_keeps_hist_t() {
    use crate::emacs_core::reader::minibuffer_history_spec;
    let _ev = Context::new(crate::test_utils::unit_runtime());
    let alone = minibuffer_history_spec(Some(&Value::T));
    assert_eq!(alone.variable_value.bits(), Value::T.bits());
    assert_eq!(alone.history_name, None);
    let with_position = minibuffer_history_spec(Some(&Value::cons(Value::T, Value::fixnum(3))));
    assert_eq!(with_position.variable_value.bits(), Value::T.bits());
    assert_eq!(with_position.history_name, None);
    assert_eq!(with_position.position.bits(), Value::fixnum(3).bits());
    let nil_car = minibuffer_history_spec(Some(&Value::cons(Value::NIL, Value::fixnum(2))));
    assert_eq!(
        nil_car.variable_value.bits(),
        Value::symbol("minibuffer-history").bits()
    );
}

/// GNU `read_minibuf` calls `add-to-history` through its function cell with
/// no `fboundp` check (minibuf.c:973-974), passing the history variable as
/// given (`t` included) and the string object itself.
#[test]
fn add_minibuffer_history_after_unwind_calls_the_add_to_history_cell() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert!(!ev.obarray().fboundp("add-to-history"));
    let spec = crate::emacs_core::reader::minibuffer_history_spec(Some(&Value::symbol("tva-hist")));
    let entry = Value::string("first");
    let unbound =
        crate::emacs_core::reader::add_minibuffer_history_after_unwind(&mut ev, spec, entry)
            .expect_err("an unbound add-to-history signals");
    assert_eq!(
        unbound.as_signal().map(|signal| signal.symbol_name()),
        Some("void-function")
    );

    eval(
        &mut ev,
        "(progn (defvar tva-calls nil) \
           (fset 'add-to-history \
                 (function (lambda (var elt) (setq tva-calls (cons (list var elt) tva-calls))))))",
    );
    crate::emacs_core::reader::add_minibuffer_history_after_unwind(&mut ev, spec, entry)
        .expect("symbol history");
    let t_spec = crate::emacs_core::reader::minibuffer_history_spec(Some(&Value::T));
    crate::emacs_core::reader::add_minibuffer_history_after_unwind(&mut ev, t_spec, entry)
        .expect("t history");
    assert_eq!(
        eval(&mut ev, "tva-calls"),
        r#"((t "first") (tva-hist "first"))"#
    );
    let recorded = ev
        .eval_str("(car (cdr (car tva-calls)))")
        .expect("recorded entry");
    assert_eq!(
        recorded.bits(),
        entry.bits(),
        "the entry is the same string object"
    );
}

#[test]
fn value_in_buffer_follows_defvaralias_to_buffer_locals() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let local_buf = ev.edit.buffers.create_buffer("tva-alias-local");
    let other_buf = ev.edit.buffers.create_buffer("tva-alias-other");
    ev.edit.buffers.set_current(local_buf);
    eval(
        &mut ev,
        r#"(progn
             (defvar tva-alias-target '("global"))
             (defvaralias 'tva-alias-name 'tva-alias-target)
             (set (make-local-variable 'tva-alias-target) '("local"))
             (defvaralias 'tva-cfs-alias 'case-fold-search)
             (setq case-fold-search nil))"#,
    );

    let alias_sym = intern("tva-alias-name");
    let cfs_alias = intern("tva-cfs-alias");
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(local_buf), alias_sym)
        ),
        r#"("local")"#
    );
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(other_buf), alias_sym)
        ),
        r#"("global")"#
    );
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(local_buf), cfs_alias)
        ),
        "nil"
    );
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(other_buf), cfs_alias)
        ),
        "t"
    );

    // Acyclic alias chains longer than 50 links resolve consistently through
    // buffer-aware, owner-routed, and canonical readers without an arbitrary
    // hop cap.
    let mut prev = "tva-alias-target".to_owned();
    for i in 0..55 {
        let next = format!("tva-alias-chain-{i}");
        eval(&mut ev, &format!("(defvaralias '{next} '{prev})"));
        prev = next;
    }
    let long_chain_sym = intern(&prev);
    assert_eq!(
        show(
            ev.variables()
                .value_in_buffer(ev.edit.buffers.get(local_buf), long_chain_sym)
        ),
        r#"("local")"#
    );
    assert_eq!(
        show(
            ev.variables()
                .value_without_buffer(neovm_value::symbol::BufferlessAccess::Test, long_chain_sym,)
        ),
        r#"("global")"#
    );
    assert_eq!(
        show(
            ev.obarray()
                .canonical_value(CanonicalAccess::TEST, long_chain_sym)
        ),
        r#"("global")"#
    );
}
