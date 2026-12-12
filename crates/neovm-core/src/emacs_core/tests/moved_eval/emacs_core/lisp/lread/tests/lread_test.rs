use crate::emacs_core::keyboard::input_entries::{builtin_read_char_exclusive, builtin_read_event};
use crate::emacs_core::minibuffer::read_entries::{
    builtin_read_coding_system, builtin_read_non_nil_coding_system,
};
use crate::test_utils::LispValuePrint as _;
use neovm_eval::emacs_core::lread::test_support::*;
use neovm_eval::emacs_core::lread::*;
use neovm_value::intern::SymId;
use neovm_value::symbol::CanonicalAccess;
use neovm_value::value::{Value, list_to_vec};

// API-drift shim: the pre-split tests used the crate-local test-only Obarray
// helpers. The same calls are provided here through the public canonical
// accessors (storage reason), so the test bodies stay byte-identical.
trait ObarrayTestAccess {
    fn symbol_value_copied(&self, name: &str) -> Option<Value>;
    fn set_symbol_value(&mut self, name: &str, value: Value);
    fn set_symbol_value_id(&mut self, id: SymId, value: Value);
    fn set_internal(&mut self, id: SymId, value: Value);
    fn makunbound(&mut self, name: &str);
    fn makunbound_id(&mut self, id: SymId);
}

impl ObarrayTestAccess for neovm_eval::emacs_core::eval::ObarrayView {
    fn symbol_value_copied(&self, name: &str) -> Option<Value> {
        self.canonical_value_by_name(CanonicalAccess::STORAGE, name)
    }
    fn set_symbol_value(&mut self, name: &str, value: Value) {
        self.set_canonical_value_by_name(CanonicalAccess::STORAGE, name, value);
    }
    fn set_symbol_value_id(&mut self, id: SymId, value: Value) {
        self.set_canonical_value(CanonicalAccess::STORAGE, id, value);
    }
    fn set_internal(&mut self, id: SymId, value: Value) {
        self.set_canonical_value(CanonicalAccess::STORAGE, id, value);
    }
    fn makunbound(&mut self, name: &str) {
        self.makunbound_canonical_by_name(CanonicalAccess::STORAGE, name);
    }
    fn makunbound_id(&mut self, id: SymId) {
        self.makunbound_canonical(CanonicalAccess::STORAGE, id);
    }
}
use crate::emacs_core::eval::Context;
use crate::host_input::HostInputPublisher;
use malachite::integer::Integer;
use neovm_value::error::{FlowKind, FlowRef, FlowResultExt as _};

/// Test helper: create a fresh eval context for locate-file tests.
fn test_eval_ctx() -> Context {
    crate::test_utils::new_context()
}

#[test]
fn eval_buffer_evaluates_current_buffer_forms() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-eb-a 11)\n(setq lread-eb-b (+ lread-eb-a 1))");
    }
    let result = builtin_eval_buffer(&mut ev, vec![]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-eb-a"),
        Some(Value::fixnum(11))
    );
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-eb-b"),
        Some(Value::fixnum(12))
    );
}

/// GNU's reader consults `read-symbol-shorthands` while reading
/// (src/lread.c:4956-5010), so `eval-buffer` applies a buffer-local or
/// dynamically bound value, not only the file-load path (issue #658).
#[test]
fn eval_buffer_applies_read_symbol_shorthands_from_the_current_binding() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("(setq oi-unit-local 7)");
    ev.eval_str(
        "(progn
           (make-local-variable 'read-symbol-shorthands)
           (set 'read-symbol-shorthands '((\"oi-\" . \"gptel-openrouter-\"))))",
    )
    .expect("install buffer-local shorthands");
    builtin_eval_buffer(&mut ev, vec![]).expect("eval-buffer");
    assert_eq!(
        ev.obarray()
            .symbol_value_copied("gptel-openrouter-unit-local"),
        Some(Value::fixnum(7)),
        "a buffer-local shorthand must rewrite the evaluated symbol"
    );
    assert_eq!(
        ev.obarray().symbol_value_copied("oi-unit-local"),
        None,
        "the short spelling must not be interned as a variable"
    );

    ev.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("(setq zz-unit-dynamic 9)");
    ev.eval_str(
        "(let ((read-symbol-shorthands '((\"zz-\" . \"longzz-\"))))
           (eval-buffer))",
    )
    .expect("eval-buffer under a dynamic binding");
    assert_eq!(
        ev.obarray().symbol_value_copied("longzz-unit-dynamic"),
        Some(Value::fixnum(9)),
        "a dynamically bound shorthand must rewrite the evaluated symbol"
    );
    assert_eq!(ev.obarray().symbol_value_copied("zz-unit-dynamic"), None);
}

#[test]
fn eval_buffer_refreshes_read_symbol_shorthands_between_forms() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(
            "(setq aa-unit-midbuffer 1)\n\
             (setq read-symbol-shorthands '((\"bb-\" . \"longbb-\")))\n\
             (setq bb-unit-midbuffer 2)\n",
        );
    ev.eval_str(
        "(progn
           (make-local-variable 'read-symbol-shorthands)
           (set 'read-symbol-shorthands '((\"aa-\" . \"longaa-\"))))",
    )
    .expect("install buffer-local shorthands");
    builtin_eval_buffer(&mut ev, vec![]).expect("eval-buffer");
    assert_eq!(
        ev.obarray().symbol_value_copied("longaa-unit-midbuffer"),
        Some(Value::fixnum(1)),
        "the first form must use the binding in effect when it is read"
    );
    assert_eq!(
        ev.obarray().symbol_value_copied("longbb-unit-midbuffer"),
        Some(Value::fixnum(2)),
        "a form that changes the binding must affect the forms after it"
    );
    assert_eq!(ev.obarray().symbol_value_copied("aa-unit-midbuffer"), None);
    assert_eq!(ev.obarray().symbol_value_copied("bb-unit-midbuffer"), None);
}

#[test]
fn eval_buffer_read_uses_the_current_read_symbol_shorthands() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(
            "(setq read-symbol-shorthands '((\"rd-\" . \"longrd-\")))\n\
             (setq gptel-unit-captured (symbol-name (read)))\n\
             rd-unit-live\n",
        );
    ev.eval_str(
        "(progn
           (make-local-variable 'read-symbol-shorthands)
           (set 'read-symbol-shorthands '((\"aa-\" . \"longaa-\"))))",
    )
    .expect("install buffer-local shorthands");
    builtin_eval_buffer(&mut ev, vec![]).expect("eval-buffer");
    assert_eq!(
        ev.obarray().symbol_value_copied("gptel-unit-captured"),
        Some(Value::string("longrd-unit-live")),
        "(read) must consult the binding that is current when it runs"
    );
}

#[test]
fn eval_buffer_with_custom_reader_eagerly_expands_compiler_macros_in_lexical_functions() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    eval.eval_str("(setq load-read-function (symbol-function 'read))")
        .expect("install a custom Lisp form reader");
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(
            ";;; -*- lexical-binding: t; -*-\n\
             (defun lread-eager-compiler-macro-probe ()\n\
               (let ((items nil))\n\
                 (add-to-list 'items \"value\" t)\n\
                 items))\n",
        );

    builtin_eval_buffer(&mut eval, vec![]).expect("evaluate lexical source buffer");

    assert_eq!(
        crate::emacs_core::format_eval_result(&eval.eval_str("(lread-eager-compiler-macro-probe)"),),
        "OK (\"value\")",
        "source loading must expand add-to-list before its quoted target becomes lexical",
    );
}

#[test]
fn eval_buffer_incomplete_form_signals_source_buffer_like_gnu_emacs() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let buffer_id = ev
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    ev.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert("(defun incomplete (");

    let result = builtin_eval_buffer(&mut ev, vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "end-of-file"
                && sig.data == vec![Value::make_buffer(buffer_id)]
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn eval_buffer_preserves_unibyte_string_literals() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.set_multibyte_value(false);
        buf.insert_lisp_string(&neovm_value::heap_types::LispString::from_unibyte(vec![
            b'(', b's', b'e', b't', b'q', b' ', b'l', b'r', b'e', b'a', b'd', b'-', b'e', b'b',
            b'-', b'r', b'a', b'w', b' ', b'"', 0xFF, b'"', b')',
        ]));
    }

    let result = builtin_eval_buffer(&mut ev, vec![]).unwrap();
    assert!(result.is_nil());
    let value = ev
        .obarray()
        .symbol_value_copied("lread-eb-raw")
        .expect("setq should bind lread-eb-raw");
    let text = value
        .as_lisp_string()
        .expect("setq target should be a string");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF]);
}

#[test]
fn eval_buffer_accepts_shebang_reader_prefix() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("#!/usr/bin/env emacs --script\n(setq lread-eb-shebang 'ok)\n");
    }
    let result = builtin_eval_buffer(&mut ev, vec![]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-eb-shebang"),
        Some(Value::symbol("ok"))
    );
}

#[test]
fn eval_buffer_single_line_shebang_signals_end_of_file() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("#!/usr/bin/env emacs --script");
    }
    let result = builtin_eval_buffer(&mut ev, vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "end-of-file" && sig.data.is_empty()
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn eval_buffer_preserves_utf8_bom_reader_error_shape() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("\u{feff}(setq lread-eb-bom 'ok)\n");
    }
    let result = builtin_eval_buffer(&mut ev, vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "void-variable" && sig.data.len() == 1
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn eval_buffer_uses_source_text_without_switching_current() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let target = ev.edit.buffers.create_buffer("*lread-eval-buffer-target*");
    {
        let target_buf = ev.edit.buffers.get_mut(target).expect("target buffer");
        target_buf.insert("(setq lread-eb-current-name (buffer-name))");
    }
    let caller = ev.edit.buffers.create_buffer("*lread-eval-buffer-caller*");
    ev.edit.buffers.set_current(caller);

    let result = builtin_eval_buffer(&mut ev, vec![Value::make_buffer(target)]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-eb-current-name"),
        Some(Value::string("*lread-eval-buffer-caller*"))
    );
}

#[test]
fn eval_buffer_restores_current_buffer_after_source_switches_buffer() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let target = ev
        .edit
        .buffers
        .create_buffer("*lread-eval-buffer-switch-source*");
    {
        let target_buf = ev.edit.buffers.get_mut(target).expect("target buffer");
        target_buf.insert("(set-buffer (get-buffer-create \"*lread-eval-buffer-switched*\"))");
    }
    let caller = ev.edit.buffers.create_buffer("*lread-eval-buffer-caller*");
    ev.edit.buffers.set_current(caller);

    let result = builtin_eval_buffer(&mut ev, vec![Value::make_buffer(target)]).unwrap();

    assert!(result.is_nil());
    assert_eq!(ev.edit.buffers.current_buffer_id(), Some(caller));
}

#[test]
fn eval_buffer_preserves_unibyte_filename_in_load_state() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-eb-current-load-list current-load-list)");
    }

    let filename =
        neovm_value::heap_types::LispString::from_unibyte(vec![b'/', b't', b'm', b'p', b'/', 0xFF]);
    let result = builtin_eval_buffer(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::heap_string(filename.clone())],
    )
    .unwrap();
    assert!(result.is_nil());

    let current_load_list = ev
        .obarray()
        .symbol_value_copied("lread-eb-current-load-list")
        .expect("eval-buffer should capture current-load-list");
    let current_load_items =
        list_to_vec(&current_load_list).expect("current-load-list should be a list");
    assert_eq!(current_load_items.len(), 1);
    let current_load_name = current_load_items[0]
        .as_lisp_string()
        .expect("current-load-list filename should stay a Lisp string");
    assert_eq!(current_load_name.as_bytes(), filename.as_bytes());
    assert!(!current_load_name.is_multibyte());

    let load_history = ev
        .obarray()
        .symbol_value_copied("load-history")
        .expect("eval-buffer should update load-history");
    let load_history_entries = list_to_vec(&load_history).expect("load-history should be a list");
    let first_entry = load_history_entries
        .first()
        .copied()
        .expect("load-history should contain one entry");
    let load_history_name_value = first_entry.cons_car();
    let load_history_name = load_history_name_value
        .as_lisp_string()
        .expect("load-history filename should stay a Lisp string");
    assert_eq!(load_history_name.as_bytes(), filename.as_bytes());
    assert!(!load_history_name.is_multibyte());
}

#[test]
fn eval_buffer_load_in_progress_preserves_unibyte_current_load_list() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.set_variable("load-in-progress", Value::T);
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert(
            "(setq lread-eb-load-file-name load-file-name \
                   lread-eb-load-true-file-name load-true-file-name \
                   lread-eb-current-load-list current-load-list)",
        );
    }

    let filename = neovm_value::heap_types::LispString::from_unibyte(vec![
        b'/', b't', b'm', b'p', b'/', 0xFF, b'.', b'e', b'l',
    ]);
    let result = builtin_eval_buffer(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::heap_string(filename.clone())],
    )
    .unwrap();
    assert!(result.is_truthy());

    for symbol_name in ["lread-eb-load-file-name", "lread-eb-load-true-file-name"] {
        let value = ev
            .obarray()
            .symbol_value_copied(symbol_name)
            .unwrap_or_else(|| panic!("eval-buffer should bind {symbol_name}"));
        assert!(
            value.is_nil(),
            "{symbol_name} should remain nil for GNU-shaped eval-buffer loads"
        );
    }

    let current_load_list = ev
        .obarray()
        .symbol_value_copied("lread-eb-current-load-list")
        .expect("eval-buffer should capture current-load-list");
    let current_load_items =
        list_to_vec(&current_load_list).expect("current-load-list should be a list");
    assert_eq!(current_load_items.len(), 1);
    let current_load_name = current_load_items[0]
        .as_lisp_string()
        .expect("current-load-list filename should stay a Lisp string");
    assert_eq!(current_load_name.as_bytes(), filename.as_bytes());
    assert!(!current_load_name.is_multibyte());
}

#[test]
fn eval_buffer_reports_designator_and_arity_errors() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();

    let missing = builtin_eval_buffer(&mut ev, vec![Value::string("*no-such-buffer*")]);
    assert!(if matches!(
        missing.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error" && sig.data == vec![Value::string("No such buffer")]
    ) {
        drop(missing);
        true
    } else {
        false
    });

    let bad_type = builtin_eval_buffer(&mut ev, vec![Value::fixnum(1)]);
    assert!(if matches!(
        bad_type.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data == vec![Value::symbol("stringp"), Value::fixnum(1)]
    ) {
        drop(bad_type);
        true
    } else {
        false
    });

    let arity = builtin_eval_buffer(
        &mut ev,
        vec![
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(if matches!(
        arity.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-number-of-arguments"
                && sig.data == vec![Value::symbol("eval-buffer"), Value::fixnum(6)]
    ) {
        drop(arity);
        true
    } else {
        false
    });
}

#[test]
fn eval_region_evaluates_forms_in_range() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-a 1)\n(setq lread-er-b (+ lread-er-a 2))");
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };

    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-a"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-b"),
        Some(Value::fixnum(3))
    );
}

#[test]
fn eval_region_uses_read_function_result_instead_of_source_text() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.eval_str(
        r#"(fset 'lread-er-read-function
                 (lambda (stream)
                   (setq lread-er-read-function-got-buffer (bufferp stream))
                   (goto-char (point-max))
                   '(setq lread-er-read-function-result 'transformed)))"#,
    )
    .expect("define eval-region read function");
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-read-function-result 'source)");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };

    let result = builtin_eval_region(
        &mut ev,
        vec![
            Value::fixnum(1),
            end,
            Value::NIL,
            Value::symbol("lread-er-read-function"),
        ],
    )
    .expect("eval-region with read function");

    assert!(result.is_nil());
    assert_eq!(
        ev.obarray()
            .symbol_value_copied("lread-er-read-function-result"),
        Some(Value::symbol("transformed"))
    );
    assert_eq!(
        ev.obarray()
            .symbol_value_copied("lread-er-read-function-got-buffer"),
        Some(Value::T)
    );
    assert_eq!(
        ev.edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .point_lisp_char_pos()
            .as_i64(),
        1,
        "eval-region preserves point"
    );
}

#[test]
fn eval_region_advances_from_reader_point_before_evaluating_returned_form() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.eval_str(
        r#"(progn
             (setq lread-er-point-reader-count 0)
             (fset 'lread-er-point-reader
                   (lambda (stream)
                     (setq lread-er-point-reader-count
                           (1+ lread-er-point-reader-count))
                     (let ((form (read stream)))
                       (list 'progn
                             '(goto-char (point-min))
                             form)))))"#,
    )
    .expect("define point-moving eval-region reader");
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-point-a 1)\n(setq lread-er-point-b 2)");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };

    let eval_result = builtin_eval_region(
        &mut ev,
        vec![
            Value::fixnum(1),
            end,
            Value::NIL,
            Value::symbol("lread-er-point-reader"),
        ],
    );
    if let Err(flow) = eval_result {
        match flow.into_kind() {
            FlowKind::Signal(signal) => panic!(
                "eval-region must keep the reader's stream point across evaluation: {} {:?}",
                signal.symbol_name(),
                signal.data
            ),
            other => panic!(
                "eval-region must keep the reader's stream point across evaluation: {other:?}"
            ),
        }
    }

    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-point-a"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-point-b"),
        Some(Value::fixnum(2))
    );
    assert_eq!(
        ev.obarray()
            .symbol_value_copied("lread-er-point-reader-count"),
        Some(Value::fixnum(2))
    );
    assert_eq!(
        ev.edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .point_lisp_char_pos()
            .as_i64(),
        1,
        "eval-region preserves point even when returned forms move it"
    );
}

#[test]
fn eval_region_preserves_unibyte_string_literals() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.set_multibyte_value(false);
        buf.insert_lisp_string(&neovm_value::heap_types::LispString::from_unibyte(vec![
            b'(', b's', b'e', b't', b'q', b' ', b'l', b'r', b'e', b'a', b'd', b'-', b'e', b'r',
            b'-', b'r', b'a', b'w', b' ', b'"', 0xFF, b'"', b')',
        ]));
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };

    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]).unwrap();
    assert!(result.is_nil());
    let value = ev
        .obarray()
        .symbol_value_copied("lread-er-raw")
        .expect("setq should bind lread-er-raw");
    let text = value
        .as_lisp_string()
        .expect("setq target should be a string");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF]);
}

#[test]
fn eval_region_nil_or_reversed_bounds_are_noop() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-noop 9)");
    }
    ev.obarray_view_mut()
        .set_symbol_value("lread-er-noop", Value::fixnum(0));

    let nil_bounds = builtin_eval_region(&mut ev, vec![Value::NIL, Value::NIL]).unwrap();
    assert!(nil_bounds.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-noop"),
        Some(Value::fixnum(0))
    );

    let point_max = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        buf.z_lisp_char_pos().as_i64()
    };
    let reversed =
        builtin_eval_region(&mut ev, vec![Value::fixnum(point_max), Value::fixnum(1)]).unwrap();
    assert!(reversed.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-noop"),
        Some(Value::fixnum(0))
    );
}

#[test]
fn eval_region_accepts_marker_bounds_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-marker 17)");
    }
    let buffer_id = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let start = neovm_edit::emacs_core::marker::make_registered_buffer_marker(
        &mut ev.edit.buffers,
        buffer_id,
        neovm_edit::buffer::LispCharPos1::new(1),
        false,
    );
    let end = {
        let point_max = ev
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .z_lisp_char_pos();
        neovm_edit::emacs_core::marker::make_registered_buffer_marker(
            &mut ev.edit.buffers,
            buffer_id,
            point_max,
            false,
        )
    };

    let result = builtin_eval_region(&mut ev, vec![start, end]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-marker"),
        Some(Value::fixnum(17))
    );
}

#[test]
fn eval_region_reports_type_range_and_arity_errors() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(+ 1 2)");
    }
    let point_max = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        buf.z_lisp_char_pos().as_i64()
    };

    let bad_start =
        builtin_eval_region(&mut ev, vec![Value::string("1"), Value::fixnum(point_max)]);
    assert!(if matches!(
        bad_start.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data
                    == vec![Value::symbol("integer-or-marker-p"), Value::string("1")]
    ) {
        drop(bad_start);
        true
    } else {
        false
    });

    let bad_end = builtin_eval_region(&mut ev, vec![Value::fixnum(1), Value::string("2")]);
    assert!(if matches!(
        bad_end.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data
                    == vec![Value::symbol("integer-or-marker-p"), Value::string("2")]
    ) {
        drop(bad_end);
        true
    } else {
        false
    });

    let big = Value::make_integer(Integer::from(1u64) << 100u32);
    let bad_big = builtin_eval_region(&mut ev, vec![big, Value::fixnum(point_max)]);
    assert!(if matches!(
        bad_big.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data.first() == Some(&Value::symbol("integer-or-marker-p"))
    ) {
        drop(bad_big);
        true
    } else {
        false
    });

    let range = builtin_eval_region(&mut ev, vec![Value::fixnum(1), Value::fixnum(999)]);
    assert!(if matches!(
        range.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "args-out-of-range"
                && sig.data == vec![Value::fixnum(1), Value::fixnum(999)]
    ) {
        drop(range);
        true
    } else {
        false
    });

    let arity_low = builtin_eval_region(&mut ev, vec![]);
    assert!(if matches!(
        arity_low.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-number-of-arguments"
                && sig.data == vec![Value::symbol("eval-region"), Value::fixnum(0)]
    ) {
        drop(arity_low);
        true
    } else {
        false
    });

    let arity_high = builtin_eval_region(
        &mut ev,
        vec![
            Value::fixnum(1),
            Value::fixnum(point_max),
            Value::NIL,
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(if matches!(
        arity_high.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-number-of-arguments"
                && sig.data == vec![Value::symbol("eval-region"), Value::fixnum(5)]
    ) {
        drop(arity_high);
        true
    } else {
        false
    });
}

#[test]
fn eval_region_keeps_point_stable_without_side_effects() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("(setq lread-er-point 1)");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };
    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]).unwrap();
    assert!(result.is_nil());
    let point = ev
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .point_char_pos()
        .get() as i64
        + 1;
    assert_eq!(point, 1);
}

#[test]
fn eval_region_accepts_shebang_reader_prefix() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("#!/usr/bin/env emacs --script\n(setq lread-er-shebang 'ok)\n");
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };
    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]).unwrap();
    assert!(result.is_nil());
    assert_eq!(
        ev.obarray().symbol_value_copied("lread-er-shebang"),
        Some(Value::symbol("ok"))
    );
}

#[test]
fn eval_region_single_line_shebang_signals_end_of_file() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("#!/usr/bin/env emacs --script");
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };
    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "end-of-file" && sig.data.is_empty()
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn eval_region_preserves_utf8_bom_reader_error_shape() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    {
        let buf = ev
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("\u{feff}(setq lread-er-bom 'ok)\n");
    }
    let end = {
        let buf = ev.edit.buffers.current_buffer().expect("current buffer");
        Value::fixnum(buf.z_lisp_char_pos().as_i64())
    };
    let result = builtin_eval_region(&mut ev, vec![Value::fixnum(1), end]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "void-variable" && sig.data.len() == 1
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_event_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn read_event_without_inherited_input_method_preserves_raw_tty_bytes() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let tx = HostInputPublisher::install(&mut ev);

    tx.send(crate::keyboard::InputEvent::raw_tty_bytes(
        "é".as_bytes().to_vec(),
        0,
    ))
    .expect("queue UTF-8 terminal bytes");

    let first = builtin_read_event(&mut ev, vec![]).expect("read first raw terminal event");
    let second = builtin_read_event(&mut ev, vec![]).expect("read second raw terminal event");

    assert_eq!([first, second], [Value::fixnum(0xc3), Value::fixnum(0xa9)]);
}

#[test]
fn read_event_with_inherited_input_method_decodes_tty_bytes() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    // A UTF-8 locale's keyboard coding (`set-locale-environment`); a bare
    // context has GNU `create_terminal`'s `no-conversion`.
    ev.eval_str("(set-keyboard-coding-system-internal 'utf-8-unix)")
        .expect("set the keyboard coding");
    let tx = HostInputPublisher::install(&mut ev);

    tx.send(crate::keyboard::InputEvent::raw_tty_bytes(
        "é".as_bytes().to_vec(),
        0,
    ))
    .expect("queue UTF-8 terminal bytes");

    let event = builtin_read_event(&mut ev, vec![Value::NIL, Value::T])
        .expect("read keyboard-decoded terminal event");

    assert_eq!(event, Value::fixnum('é' as i64));
}

#[test]
fn read_event_consumes_executing_keyboard_macro_event_without_input_receiver() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.begin_executing_kbd_macro_runtime(vec![Value::char('a')]);

    let result = builtin_read_event(&mut ev, vec![]).expect("read-event");

    assert_eq!(result, Value::fixnum('a' as i64));
    assert_eq!(ev.read_command_keys(), &[Value::char('a')]);
}

#[test]
fn read_event_rejects_non_string_prompt() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_event(&mut ev, vec![Value::fixnum(123)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-type-argument"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_event_consumes_unread_command_event() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(ev.recent_input_events(), &[Value::fixnum(97)]);
}

#[test]
fn read_event_sets_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let _ = builtin_read_event(&mut ev, vec![]).unwrap();
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_event_preserves_existing_command_keys_context() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.set_read_command_keys(vec![Value::fixnum(97)]);
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::list(vec![Value::symbol("mouse-1")])]),
    );
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert!(result.is_cons());
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_event_echoes_invoking_keys_and_new_event_after_gnu_delay() {
    use crate::test_utils::input_wait::{
        InputGateOwner, Readiness, WaitWitness, install_after_redisplay,
    };
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.assign("noninteractive", Value::NIL);
    ev.assign("echo-keystrokes", Value::make_float(0.005));
    ev.assign("echo-keystrokes-help", Value::T);
    ev.assign("help-char", Value::fixnum(8));
    ev.assign("help-event-list", Value::list(vec![Value::symbol("help")]));
    ev.set_read_command_keys(vec![Value::fixnum(17)]); // C-q

    const DECORATED: &str = "C-q- (C-h for help)";
    let input_owner = InputGateOwner::install(&mut ev);
    let (gate, publication) = input_owner.gate(vec![crate::keyboard::InputEvent::key_press(
        crate::keyboard::KeyEvent::char('1'),
    )]);
    install_after_redisplay(&mut ev, gate, |context| {
        match context.current_message_text() {
            Some(text) if text == DECORATED => Readiness::Ready(WaitWitness::EchoDecoration(text)),
            Some(_) | None => Readiness::Pending,
        }
    });

    let event = builtin_read_event(&mut ev, vec![]);
    let observed = publication
        .finish()
        .expect("required observed wait publication");
    let event = event.expect("read-event");
    assert_eq!(
        observed.witness,
        WaitWitness::EchoDecoration(DECORATED.to_owned())
    );
    assert!(observed.entry.requested_timeout() > std::time::Duration::ZERO);
    assert!(matches!(
        observed.entry.interest(),
        crate::emacs_core::process::ProcessWaitBackendInterest::NotificationsOnly
            | crate::emacs_core::process::ProcessWaitBackendInterest::NotificationsAndProcesses
    ));

    assert_eq!(event, Value::fixnum('1' as i64));
    // While read-event waits past `echo-keystrokes', echo_now shows the
    // invoking keys with echo_dash's "- (C-h for help)" decoration.  When the
    // key arrives, GNU's read_char records it and calls echo_update
    // (keyboard.c:3382), which rebuilds the echo from the command keys
    // without the dash (keyboard.c:601-626); the dash only returns when the
    // next read starts to wait.
    assert_eq!(ev.current_message_text().as_deref(), Some("C-q 1"));
}

#[test]
fn read_event_with_seconds_does_not_set_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let _ = builtin_read_event(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(0)]).unwrap();
    assert_eq!(ev.read_command_keys(), &[]);
}

#[test]
fn read_event_with_positive_seconds_does_not_set_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let _ = builtin_read_event(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(1)]).unwrap();
    assert_eq!(ev.read_command_keys(), &[]);
}

#[test]
fn read_event_with_float_seconds_does_not_set_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let _ = builtin_read_event(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::make_float(0.25)],
    )
    .unwrap();
    assert_eq!(ev.read_command_keys(), &[]);
}

#[test]
fn read_event_with_interactive_timeout_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let tx = HostInputPublisher::install(&mut ev);

    let start = std::time::Instant::now();
    let result = builtin_read_event(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::make_float(0.01)],
    )
    .unwrap();
    drop(tx);

    assert!(result.is_nil());
    assert!(start.elapsed() < std::time::Duration::from_millis(250));
}

#[test]
fn read_event_with_timeout_waits_without_input_source() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();

    let start = std::time::Instant::now();
    let result = builtin_read_event(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::make_float(0.02)],
    )
    .unwrap();

    assert!(result.is_nil());
    assert!(start.elapsed() >= std::time::Duration::from_millis(10));
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
}

#[test]
fn read_event_with_non_nil_seconds_preserves_existing_command_keys_context() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.set_read_command_keys(vec![Value::fixnum(97)]);
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(98)]),
    );
    let _ = builtin_read_event(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::make_float(0.25)],
    )
    .unwrap();
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_event_with_nil_seconds_sets_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let _ = builtin_read_event(&mut ev, vec![Value::NIL, Value::NIL, Value::NIL]).unwrap();
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_event_consumes_non_character_event_and_preserves_tail() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::symbol("foo"), Value::fixnum(97)]),
    );
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert_eq!(result, Value::symbol("foo"));
    assert_eq!(
        ev.obarray().symbol_value_copied("unread-command-events"),
        Some(Value::list(vec![Value::fixnum(97)]))
    );
}

#[test]
fn read_event_consumes_character_event() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut()
        .set_symbol_value("unread-command-events", Value::list(vec![Value::char('a')]));
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(
        ev.obarray().symbol_value_copied("unread-command-events"),
        Some(Value::NIL)
    );
}

#[test]
fn read_event_preserves_trailing_events_after_non_character() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::symbol("foo"), Value::char('a')]),
    );
    let result = builtin_read_event(&mut ev, vec![]).unwrap();
    assert_eq!(result, Value::symbol("foo"));
    assert_eq!(
        ev.obarray().symbol_value_copied("unread-command-events"),
        Some(Value::list(vec![Value::char('a')]))
    );
}

#[test]
fn read_event_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_event(
        &mut ev,
        vec![
            Value::string("key: "),
            Value::NIL,
            Value::fixnum(0),
            Value::NIL,
        ],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_char_exclusive_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_char_exclusive(&mut ev, vec![]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn read_char_exclusive_consumes_executing_keyboard_macro_event_without_input_receiver() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.begin_executing_kbd_macro_runtime(vec![Value::char('a')]);

    let result = builtin_read_char_exclusive(&mut ev, vec![]).expect("read-char-exclusive");

    assert_eq!(result, Value::fixnum('a' as i64));
    assert_eq!(ev.read_command_keys(), &[Value::char('a')]);
}

#[test]
fn read_char_exclusive_rejects_non_string_prompt() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_char_exclusive(&mut ev, vec![Value::fixnum(123)]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-type-argument"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_char_exclusive_consumes_unread_command_event() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let result = builtin_read_char_exclusive(&mut ev, vec![]).unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_char_exclusive_with_seconds_does_not_set_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let result =
        builtin_read_char_exclusive(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(0)])
            .unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(ev.read_command_keys(), &[]);
}

#[test]
fn read_char_exclusive_with_timeout_waits_without_input_source() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();

    let start = std::time::Instant::now();
    let result = builtin_read_char_exclusive(
        &mut ev,
        vec![Value::NIL, Value::NIL, Value::make_float(0.02)],
    )
    .unwrap();

    assert!(result.is_nil());
    assert!(start.elapsed() >= std::time::Duration::from_millis(10));
    assert!(start.elapsed() < std::time::Duration::from_millis(500));
}

#[test]
fn read_char_exclusive_with_nil_seconds_sets_command_keys_when_empty() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(97)]),
    );
    let result =
        builtin_read_char_exclusive(&mut ev, vec![Value::NIL, Value::NIL, Value::NIL]).unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_char_exclusive_preserves_existing_command_keys_context() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.set_read_command_keys(vec![Value::fixnum(97)]);
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::fixnum(98)]),
    );
    let result =
        builtin_read_char_exclusive(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(0)])
            .unwrap();
    assert_eq!(result.as_int(), Some(98));
    assert_eq!(ev.read_command_keys(), &[Value::fixnum(97)]);
}

#[test]
fn read_char_exclusive_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    let result = builtin_read_char_exclusive(
        &mut ev,
        vec![
            Value::string("key: "),
            Value::NIL,
            Value::fixnum(0),
            Value::NIL,
        ],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_char_exclusive_skips_non_character_events() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::symbol("foo"), Value::fixnum(97)]),
    );
    let result = builtin_read_char_exclusive(&mut ev, vec![]).unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(
        ev.recent_input_events(),
        &[Value::symbol("foo"), Value::fixnum(97)]
    );
}

#[test]
fn read_char_exclusive_skips_non_character_and_empty_tail() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![Value::symbol("foo"), Value::fixnum(97)]),
    );
    let result =
        builtin_read_char_exclusive(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(0)])
            .unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(
        ev.obarray().symbol_value_copied("unread-command-events"),
        Some(Value::NIL),
    );
}

#[test]
fn read_char_exclusive_skips_non_character_and_leaves_tail() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "unread-command-events",
        Value::list(vec![
            Value::symbol("foo"),
            Value::fixnum(97),
            Value::fixnum(98),
        ]),
    );
    let result =
        builtin_read_char_exclusive(&mut ev, vec![Value::NIL, Value::NIL, Value::fixnum(0)])
            .unwrap();
    assert_eq!(result.as_int(), Some(97));
    assert_eq!(
        ev.obarray().symbol_value_copied("unread-command-events"),
        Some(Value::list(vec![Value::fixnum(98)])),
    );
}

#[test]
fn get_load_suffixes_returns_list() {
    crate::test_utils::init_test_tracing();
    let ev = crate::test_utils::new_context();
    // GNU syms_of_lread starts from (".elc" ".el"), conses MODULES_SUFFIX and
    // then MODULES_SECONDARY_SUFFIX (src/lread.c:5623-5629).  On darwin the
    // secondary `.so` is therefore the FIRST startup suffix, and the build's
    // own table is the only correct expectation.
    let expected = load_suffixes_startup_values_for_os(std::env::consts::OS);
    let result = builtin_get_load_suffixes(ev.variables(), vec![]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), expected.len());
    for (item, suffix) in items.iter().zip(&expected) {
        assert_eq!(item.as_utf8_str(), Some(*suffix));
    }
}

#[test]
fn get_load_suffixes_cross_products_rep_suffixes() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut().set_symbol_value(
        "load-file-rep-suffixes",
        Value::list(vec![Value::string(""), Value::string(".gz")]),
    );
    ev.obarray_view_mut().set_symbol_value(
        "jka-compr-load-suffixes",
        Value::list(vec![Value::string(".gz")]),
    );

    let result = builtin_get_load_suffixes(ev.variables(), vec![]).unwrap();
    let rendered = list_to_vec(&result)
        .unwrap()
        .into_iter()
        .map(|v| v.as_utf8_str().unwrap().to_string())
        .collect::<Vec<_>>();

    // Mirror GNU Fget_load_suffixes (src/lread.c:967-990): every load suffix
    // is concatenated with every representation suffix, except a non-empty
    // representation of a module suffix when that representation is in
    // `jka-compr-load-suffixes`.  Both MODULES_SUFFIX and (on darwin)
    // MODULES_SECONDARY_SUFFIX take part in that test.
    let module_suffixes = module_suffixes();
    let mut expected = Vec::new();
    for suffix in load_suffixes_startup_values_for_os(std::env::consts::OS) {
        for representation in ["", ".gz"] {
            if !representation.is_empty()
                && module_suffixes.matches(suffix.as_bytes())
                && representation == ".gz"
            {
                continue;
            }
            expected.push(format!("{suffix}{representation}"));
        }
    }
    assert_eq!(rendered, expected);
}

#[test]
fn get_load_suffixes_returns_nil_when_representation_suffixes_are_nil() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut()
        .set_symbol_value("load-file-rep-suffixes", Value::NIL);

    let result = builtin_get_load_suffixes(ev.variables(), vec![]).unwrap();

    assert!(result.is_nil());
}

#[test]
fn get_load_suffixes_ignores_irrelevant_non_string_jka_members() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.obarray_view_mut()
        .set_symbol_value("load-suffixes", Value::list(vec![Value::string(".el")]));
    ev.obarray_view_mut().set_symbol_value(
        "load-file-rep-suffixes",
        Value::list(vec![Value::string("")]),
    );
    ev.obarray_view_mut().set_symbol_value(
        "jka-compr-load-suffixes",
        Value::list(vec![Value::symbol("not-a-string")]),
    );

    let result = builtin_get_load_suffixes(ev.variables(), vec![])
        .expect("GNU only consults jka members for represented module suffixes");

    assert_eq!(
        list_to_vec(&result)
            .expect("suffix list")
            .into_iter()
            .map(|value| value.as_utf8_str().expect("string suffix").to_owned())
            .collect::<Vec<_>>(),
        vec![".el"]
    );
}

#[test]
fn get_load_suffixes_rejects_over_arity() {
    crate::test_utils::init_test_tracing();
    let ev = crate::test_utils::new_context();
    let result = builtin_get_load_suffixes(ev.variables(), vec![Value::NIL]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn locate_file_finds_first_matching_suffix() {
    let scratch = neomacs_test_env::TestScratchDir::new("locate_file_finds_first_matching_suffix")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm-locate-file-{unique}"))
            .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("probe.el"), "(setq vm-locate 1)\n").expect("write .el");
    fs::write(dir.join("probe.elc"), "compiled").expect("write .elc");

    let result = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::list(vec![Value::string(".el"), Value::string(".elc")]),
        ],
    )
    .expect("locate-file should succeed");
    let found = result
        .as_utf8_str()
        .expect("locate-file should return path");
    assert!(
        found.ends_with("probe.el"),
        "expected first matching suffix (.el), got {found}",
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_respects_symbol_predicates() {
    let scratch = neomacs_test_env::TestScratchDir::new("locate_file_respects_symbol_predicates")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm-locate-file-predicate-{unique}"))
            .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("probe.el"), "(setq vm-locate 1)\n").expect("write .el");

    let regular = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::list(vec![Value::string(".el")]),
            Value::symbol("file-regular-p"),
        ],
    )
    .expect("locate-file with file-regular-p should evaluate");
    assert!(
        regular.as_utf8_str().is_some(),
        "regular-file predicate should accept candidate",
    );

    let directory = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::list(vec![Value::string(".el")]),
            Value::symbol("file-directory-p"),
        ],
    )
    .expect("locate-file with file-directory-p should evaluate");
    assert!(directory.is_nil(), "directory predicate should reject file");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn locate_file_respects_integer_access_predicates() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("locate_file_respects_integer_access_predicates")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm-locate-file-access-{unique}"))
            .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    let script = dir.join("script");
    let data = dir.join("data");
    fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write script");
    fs::write(&data, "not executable\n").expect("write data");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&data, fs::Permissions::from_mode(0o644)).unwrap();

    let executable = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("script"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::NIL,
            Value::fixnum(1),
        ],
    )
    .expect("locate-file with access predicate should evaluate");
    assert!(
        executable.as_utf8_str().is_some(),
        "X_OK predicate should accept executable files"
    );

    let non_executable = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("data"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::NIL,
            Value::fixnum(1),
        ],
    )
    .expect("locate-file with access predicate should evaluate");
    assert!(
        non_executable.is_nil(),
        "X_OK predicate should reject non-executable files"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_treats_invalid_path_entries_as_no_match() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "locate_file_treats_invalid_path_entries_as_no_match",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm-locate-file-path-edge-{unique}"))
            .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("probe"), "x\n").expect("write probe");

    let non_list_path = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::fixnum(42),
            Value::NIL,
            Value::NIL,
        ],
    )
    .expect("locate-file should evaluate");
    assert!(non_list_path.is_nil());

    let invalid_entry_path = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::fixnum(42)]),
            Value::NIL,
            Value::NIL,
        ],
    )
    .expect("locate-file should evaluate");
    assert!(invalid_entry_path.is_nil());

    let mixed_path = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![
                Value::fixnum(42),
                Value::string(dir.to_string_lossy()),
            ]),
            Value::NIL,
            Value::NIL,
        ],
    )
    .expect("locate-file should evaluate");
    assert!(mixed_path.as_utf8_str().is_some());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_unknown_predicate_defaults_to_truthy_match() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "locate_file_unknown_predicate_defaults_to_truthy_match",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "neovm-locate-file-bad-predicate-{unique}"
        ))
        .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("probe.el"), "(setq vm-locate 1)\n").expect("write .el");

    let result = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::list(vec![Value::string(".el")]),
            Value::symbol("definitely-not-a-real-predicate"),
        ],
    )
    .expect("locate-file should evaluate");
    let found = result
        .as_utf8_str()
        .expect("unknown predicate should not prevent match");
    assert!(found.ends_with("probe.el"), "unexpected result: {found}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_internal_returns_nil_when_missing() {
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let result = builtin_locate_file_internal(
        &mut ctx,
        vec![
            Value::string("definitely-missing-neovm-file"),
            Value::list(vec![Value::string(".")]),
            Value::list(vec![Value::string(".el")]),
        ],
    )
    .expect("locate-file-internal should evaluate");
    assert!(result.is_nil());
}

#[test]
fn locate_file_internal_finds_requested_suffix() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("locate_file_internal_finds_requested_suffix")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm-locate-file-internal-{unique}"))
            .expect("relative test fixture path"),
    );
    fs::create_dir_all(&dir).expect("create temp dir");
    fs::write(dir.join("probe.elc"), "compiled").expect("write .elc");

    let result = builtin_locate_file_internal(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(dir.to_string_lossy())]),
            Value::list(vec![Value::string(".elc")]),
        ],
    )
    .expect("locate-file-internal should succeed");
    let found = result
        .as_utf8_str()
        .expect("locate-file-internal should return path");
    assert!(
        found.ends_with("probe.elc"),
        "expected .elc resolution, got {found}",
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_internal_rejects_tilde_prefixed_directory_without_dir_ok() {
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let home = std::env::var("HOME").expect("HOME must exist for locate-file tilde test");
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_nanos();
    let dir = std::path::Path::new(&home).join(format!("neovm-locate-file-home-{unique}"));
    fs::create_dir_all(&dir).expect("create temp dir in HOME");

    let tilde_name = format!(
        "~/{}",
        dir.file_name()
            .expect("temp dir basename")
            .to_string_lossy()
    );

    let result = builtin_locate_file_internal(
        &mut ctx,
        vec![
            Value::string(&tilde_name),
            Value::list(vec![Value::string("./")]),
            Value::NIL,
            Value::symbol("file-directory-p"),
        ],
    )
    .expect("locate-file-internal tilde path should evaluate");

    assert!(
        result.is_nil(),
        "GNU openp rejects directories unless the predicate returns dir-ok"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn locate_file_accepts_raw_unibyte_path_and_suffix_lists() {
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let raw_path = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));
    let raw_suffix = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFE,
    ]));

    let result = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![raw_path]),
            Value::list(vec![raw_suffix]),
        ],
    )
    .unwrap();

    assert!(result.is_nil());
}

#[test]
fn locate_file_rejects_over_arity() {
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let result = builtin_locate_file(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(".")]),
            Value::list(vec![Value::string(".el")]),
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn locate_file_internal_rejects_over_arity() {
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let result = builtin_locate_file_internal(
        &mut ctx,
        vec![
            Value::string("probe"),
            Value::list(vec![Value::string(".")]),
            Value::list(vec![Value::string(".el")]),
            Value::NIL,
            Value::NIL,
        ],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "wrong-number-of-arguments"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_coding_system_signals_batch_eof() {
    crate::test_utils::init_test_tracing();
    // Mirrors GNU: `Fread_coding_system` -> `Fcompleting_read` ->
    // `read_minibuf_noninteractive`, which on empty stdin signals end-of-file
    // (the harness redirects stdin from /dev/null under test).
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_coding_system(&mut eval, vec![Value::string("")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "end-of-file"
                && sig.data == vec![Value::string("Error reading from stdin")]
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_coding_system_validates_prompt_type_and_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let bad_prompt = builtin_read_coding_system(&mut eval, vec![Value::fixnum(1)]);
    assert!(if matches!(
        bad_prompt.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data == vec![Value::symbol("stringp"), Value::fixnum(1)]
    ) {
        drop(bad_prompt);
        true
    } else {
        false
    });

    let arity =
        builtin_read_coding_system(&mut eval, vec![Value::string(""), Value::NIL, Value::NIL]);
    assert!(if matches!(
        arity.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-number-of-arguments"
                && sig.data == vec![Value::symbol("read-coding-system"), Value::fixnum(3)]
    ) {
        drop(arity);
        true
    } else {
        false
    });
}

#[test]
fn read_non_nil_coding_system_signals_batch_eof() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_non_nil_coding_system(&mut eval, vec![Value::string("")]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "end-of-file"
                && sig.data == vec![Value::string("Error reading from stdin")]
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn read_non_nil_coding_system_validates_prompt_type_and_arity() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let bad_prompt = builtin_read_non_nil_coding_system(&mut eval, vec![Value::fixnum(1)]);
    assert!(if matches!(
        bad_prompt.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-type-argument"
                && sig.data == vec![Value::symbol("stringp"), Value::fixnum(1)]
    ) {
        drop(bad_prompt);
        true
    } else {
        false
    });

    let arity = builtin_read_non_nil_coding_system(&mut eval, vec![Value::string(""), Value::NIL]);
    assert!(if matches!(
        arity.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "wrong-number-of-arguments"
                && sig.data
                    == vec![Value::symbol("read-non-nil-coding-system"), Value::fixnum(2)]
    ) {
        drop(arity);
        true
    } else {
        false
    });
}

// ---------------------------------------------------------------------------
// Dynamic-module suffixes (neomacs#193)
// ---------------------------------------------------------------------------

#[test]
fn module_suffixes_match_gnu_configure_per_operating_system() {
    // GNU configure.ac:
    //   case $opsys in
    //     cygwin|mingw32) DYNAMIC_LIB_SUFFIX=".dll" ;;
    //     darwin)         DYNAMIC_LIB_SUFFIX=".dylib" ;;
    //     *)              DYNAMIC_LIB_SUFFIX=".so" ;;
    //   esac
    //   case "${opsys}" in
    //     darwin) DYNAMIC_LIB_SECONDARY_SUFFIX='.so' ;;
    //     *)      DYNAMIC_LIB_SECONDARY_SUFFIX='' ;;
    //   esac
    //
    // macOS is the only platform with a SECONDARY suffix, and that is what
    // vterm needs: its build writes `vterm-module.so` even there (#193).
    assert_eq!(
        module_suffixes_for_os("macos"),
        neovm_eval::test_support::authority::module_suffixes_for_test(".dylib", Some(".so"))
    );
    assert_eq!(
        module_suffixes_for_os("windows"),
        neovm_eval::test_support::authority::module_suffixes_for_test(".dll", None)
    );
    for os in ["linux", "freebsd", "openbsd", "netbsd", "android"] {
        assert_eq!(
            module_suffixes_for_os(os),
            neovm_eval::test_support::authority::module_suffixes_for_test(".so", None),
            "{os} should use the default suffix"
        );
    }
}

#[test]
fn load_suffixes_put_the_secondary_module_suffix_first_like_gnu() {
    // GNU seeds `load-suffixes' as (".elc" ".el"), conses MODULES_SUFFIX, then
    // conses MODULES_SECONDARY_SUFFIX -- so on darwin the secondary lands FIRST.
    // Verified against GNU 31 on linux: (".so" ".elc" ".el").
    assert_eq!(
        load_suffixes_startup_values_for_os("macos"),
        vec![".so", ".dylib", ".elc", ".el"]
    );
    assert_eq!(
        load_suffixes_startup_values_for_os("linux"),
        vec![".so", ".elc", ".el"]
    );
    assert_eq!(
        load_suffixes_startup_values_for_os("windows"),
        vec![".dll", ".elc", ".el"]
    );
}

#[test]
fn dynamic_library_suffixes_always_carry_the_secondary_slot_like_gnu() {
    // GNU conses DYNAMIC_LIB_SECONDARY_SUFFIX unconditionally, so the empty
    // secondary shows up as "": verified against GNU 31 on linux, which reports
    // (".so" "").
    assert_eq!(
        dynamic_library_suffixes_for_os("macos"),
        vec![".dylib", ".so"]
    );
    assert_eq!(dynamic_library_suffixes_for_os("linux"), vec![".so", ""]);
    assert_eq!(dynamic_library_suffixes_for_os("windows"), vec![".dll", ""]);
}

#[test]
fn a_secondary_suffixed_file_is_still_a_module_on_darwin() {
    // GNU `load' decides between Lisp and a module with
    //   suffix_p (found, MODULES_SUFFIX) || suffix_p (found, MODULES_SECONDARY_SUFFIX)
    // (src/lread.c).  Testing only the primary suffix means a `vterm-module.so'
    // found on macOS would be read as Lisp instead of dlopen'd.
    assert!(path_has_module_suffix_for_os(
        "/tmp/vterm-module.dylib",
        "macos"
    ));
    assert!(path_has_module_suffix_for_os(
        "/tmp/vterm-module.so",
        "macos"
    ));
    assert!(!path_has_module_suffix_for_os("/tmp/vterm.el", "macos"));

    assert!(path_has_module_suffix_for_os("/tmp/mod.so", "linux"));
    // A `.dylib' is not a module on GNU/Linux: it is not in that platform's
    // suffix set at all.
    assert!(!path_has_module_suffix_for_os("/tmp/mod.dylib", "linux"));
    assert!(path_has_module_suffix_for_os("C:\\mod.dll", "windows"));
}

#[test]
fn the_running_platform_uses_its_own_suffixes() {
    // The compile-time answer must agree with the table above for THIS build,
    // which is what the macOS CI runner checks.
    let expected = module_suffixes_for_os(std::env::consts::OS);
    assert_eq!(module_file_suffix(), expected.primary_for_test());
    assert_eq!(
        module_suffixes().secondary_for_test(),
        expected.secondary_for_test()
    );

    #[cfg(target_os = "macos")]
    {
        assert_eq!(module_file_suffix(), ".dylib");
        assert_eq!(module_suffixes().secondary_for_test(), Some(".so"));
    }
    #[cfg(target_os = "linux")]
    {
        assert_eq!(module_file_suffix(), ".so");
        assert_eq!(module_suffixes().secondary_for_test(), None);
    }
}

// ---------------------------------------------------------------------------
// `eval-buffer' / `eval-region' must read through `load-read-function'
// ---------------------------------------------------------------------------

/// Define a counting reader that records, per call, whether it was handed the
/// buffer that is current at the time of the call.  Edebug's `edebug--read'
/// makes exactly that test (`(eq stream (current-buffer))',
/// lisp/emacs-lisp/edebug.el:457) before it instruments anything, so a fixture
/// that only counted calls would not pin what Edebug actually needs.
///
/// `load-read-function' is a dynamic binding, so nested file loads triggered
/// from inside the region under test legitimately go through it too -- GNU does
/// the same, and an unfiltered counter reads 124 instead of 2 there.  Loading a
/// source file goes through `load-source-file-function', i.e. `eval-buffer' on
/// a work buffer, in both editors, so filtering on "is a buffer" is not enough
/// either; the buffer under test carries a name only this fixture uses.  All
/// expectations below were taken by running this same fixture under GNU.
fn define_stream_recording_reader(eval: &mut Context) {
    eval.eval_str(
        "(progn (defvar lrf-eb-calls 0)
                (defvar lrf-eb-stream-is-current-buffer nil)
                (defun lrf-eb-read (&optional stream)
                  (when (and (bufferp stream)
                             (string-prefix-p \" lrf-eb-target\"
                                              (buffer-name stream)))
                    (setq lrf-eb-calls (1+ lrf-eb-calls))
                    (push (and (eq stream (current-buffer)) t)
                          lrf-eb-stream-is-current-buffer))
                  (read stream)))",
    )
    .expect("define the counting reader");
}

#[test]
fn eval_buffer_reads_each_form_through_load_read_function() {
    // GNU `Feval_buffer' calls `readevalloop' with the BUFFER as readcharfun
    // (src/lread.c:2417), and `readevalloop' reads every top-level form through
    // `load-read-function' when it is non-nil:
    //     else if (! NILP (Vload_read_function))
    //       val = calln (Vload_read_function, readcharfun);   (src/lread.c:2317-2318)
    //
    // Edebug installs itself exactly there --
    //     (add-function :around load-read-function #'edebug--read)
    // (lisp/emacs-lisp/edebug.el:556, run unconditionally at edebug.el:4632) --
    // and instruments only when the stream it is handed is the current buffer
    // (edebug.el:457).  An `eval-buffer' that reads the buffer text internally
    // never calls the hook, so `edebug-all-defs' silently does nothing.
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    define_stream_recording_reader(&mut eval);

    eval.eval_str(
        "(with-temp-buffer
           (rename-buffer \" lrf-eb-target\" t)
           (insert \"(setq lrf-eb-one 1)\\n(setq lrf-eb-two 2)\\n\")
           (let ((load-read-function #'lrf-eb-read)) (eval-buffer)))",
    )
    .expect("eval-buffer with the hook installed");

    assert_eq!(
        eval.eval_str("lrf-eb-calls")
            .expect("call count")
            .print_value(),
        "2",
        "`eval-buffer' must read each top-level form through `load-read-function'"
    );
    assert_eq!(
        eval.eval_str("lrf-eb-stream-is-current-buffer")
            .expect("recorded streams")
            .print_value(),
        "(t t)",
        "the hook must be handed the buffer being evaluated, and that buffer \
         must be current -- Edebug instruments on exactly that identity"
    );
    for (var, want) in [("lrf-eb-one", "1"), ("lrf-eb-two", "2")] {
        assert_eq!(
            eval.eval_str(var)
                .expect("evaluated variable")
                .print_value(),
            want,
            "the forms the hook returned must still be evaluated"
        );
    }
}

#[test]
fn eval_buffer_of_a_named_file_during_a_load_still_uses_load_read_function() {
    // Undercover's file handler evaluates the visited source file with
    //     (let ((edebug-all-defs t) (load-file-name ...) (load-in-progress t))
    //       (save-excursion (eval-buffer (find-file load-file-name))))
    // (undercover.el `undercover--load-file-handler'), so the buffer has a file
    // name and `load-in-progress' is t.  GNU takes no special branch for that:
    // `Feval_buffer' is one `readevalloop' over the buffer either way
    // (src/lread.c:2417).  Pin the hook on that shape too.
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    define_stream_recording_reader(&mut eval);

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("visited.el");
    std::fs::write(&file, "(setq lrf-eb-three 3)\n").expect("write file");

    let form = format!(
        "(let ((load-in-progress t) (load-file-name {path:?})
               (load-read-function #'lrf-eb-read))
           (with-temp-buffer
             (rename-buffer \" lrf-eb-target\" t)
             (insert-file-contents {path:?})
             (setq buffer-file-name {path:?})
             (unwind-protect (eval-buffer)
               (setq buffer-file-name nil))))",
        path = file.to_str().expect("utf8 path")
    );
    eval.eval_str(&form).expect("eval-buffer of a visited file");

    assert_eq!(
        eval.eval_str("lrf-eb-calls")
            .expect("call count")
            .print_value(),
        "1",
        "a file-visiting `eval-buffer' during a load must still consult the hook"
    );
    assert_eq!(
        eval.eval_str("lrf-eb-three")
            .expect("evaluated variable")
            .print_value(),
        "3"
    );
}

#[test]
fn eval_region_reads_through_load_read_function_when_no_read_function_is_passed() {
    // GNU `readevalloop' prefers an explicit READ-FUNCTION argument and falls
    // back to `load-read-function' (src/lread.c:2302-2318); `Feval_region'
    // passes the region's buffer as readcharfun (src/lread.c:2451).
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::runtime_startup_context();
    define_stream_recording_reader(&mut eval);

    eval.eval_str(
        "(with-temp-buffer
           (rename-buffer \" lrf-eb-target\" t)
           (insert \"(setq lrf-er-one 1)\\n(setq lrf-er-two 2)\\n\")
           (let ((load-read-function #'lrf-eb-read))
             (eval-region (point-min) (point-max))))",
    )
    .expect("eval-region with the hook installed");

    assert_eq!(
        eval.eval_str("lrf-eb-calls")
            .expect("call count")
            .print_value(),
        "2",
        "`eval-region' must fall back to `load-read-function'"
    );
    for (var, want) in [("lrf-er-one", "1"), ("lrf-er-two", "2")] {
        assert_eq!(
            eval.eval_str(var)
                .expect("evaluated variable")
                .print_value(),
            want
        );
    }
}
