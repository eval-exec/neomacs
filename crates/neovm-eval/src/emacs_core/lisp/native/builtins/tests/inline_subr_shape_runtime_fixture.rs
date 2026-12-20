//! Private inline-subr registration fixture for the re-homed core test.
//!
//! Core supplies the real canonical Context factory. The classification
//! state and original assertions stay inside eval, with no new public type.

use crate::emacs_core::eval::Context;
use neovm_value::intern::intern;

pub(crate) fn run_inline_subr_kinds_follow_the_gnu_inline_opcode_shape_fixture(
    make_context: fn() -> Context,
) {
    use crate::emacs_core::eval::{InlineSubrKind, inline_subr};
    crate::test_utils::init_test_tracing();
    let mut eval = make_context();
    let kind = |name: &str| inline_subr(intern(name)).kind;
    assert_eq!(kind("point"), InlineSubrKind::Point);
    assert_eq!(kind("point-min"), InlineSubrKind::PointMin);
    assert_eq!(kind("point-max"), InlineSubrKind::PointMax);
    assert_eq!(kind("current-buffer"), InlineSubrKind::CurrentBuffer);
    for name in [
        "aset",
        "fillarray",
        "car",
        "char-after",
        "goto-char",
        "widen",
        "bolp",
        "get-char-property",
        "maphash",
        "garbage-collect",
    ] {
        assert_eq!(kind(name), InlineSubrKind::Direct, "{name}");
    }
    for name in ["re-search-forward", "put-text-property", "no-such-subr-xyz"] {
        assert_eq!(kind(name), InlineSubrKind::Generic, "{name}");
    }

    assert_core_identity_matches_canonical_descriptor(&mut eval);
    assert_core_base64_encode_string_matches_canonical_descriptor(&mut eval);
    assert_core_bobp_matches_canonical_descriptor(&mut eval);
    assert_core_buffer_line_statistics_matches_canonical_descriptor(&mut eval);
    assert_core_classification_matches_canonical_descriptors(&mut eval);
    assert_core_completions_match_canonical_descriptors(&mut eval);
    assert_core_reverse_matches_canonical_descriptor(&mut eval);
    assert_core_subrp_matches_canonical_descriptor(&mut eval);
    assert_core_hash_table_count_matches_canonical_descriptor(&mut eval);
    assert_core_string_to_multibyte_matches_canonical_descriptor(&mut eval);
    assert_core_bufferp_matches_canonical_descriptor(&mut eval);
    assert_core_number_to_string_matches_canonical_descriptor(&mut eval);
    assert_core_make_char_table_matches_canonical_descriptor(&mut eval);
    assert_core_standard_syntax_table_matches_canonical_descriptor(&mut eval);
    assert_core_copy_marker_matches_canonical_descriptor(&mut eval);
    assert_core_sleep_for_matches_canonical_descriptor(&mut eval);
    assert_core_char_table_subtype_matches_canonical_descriptor(&mut eval);
    assert_core_set_char_table_range_matches_canonical_descriptor(&mut eval);
    assert_core_set_syntax_table_matches_canonical_descriptor(&mut eval);
    assert_core_copy_syntax_table_matches_canonical_descriptor(&mut eval);
    assert_core_substring_matches_canonical_descriptor(&mut eval);
    assert_core_make_indirect_buffer_matches_canonical_descriptor(&mut eval);
}

fn assert_core_identity_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_pure::IDENTITY_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = IDENTITY_SUBR;
    let id = intern("identity");
    let actual = lookup_global_subr_entry(id).expect("core registered identity");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("identity uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "identity");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("identity", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let object = Value::vector(vec![Value::fixnum(17)]);
    let returned = actual_fn(context, object).expect("core identity body");
    assert_eq!(returned.bits(), object.bits());
}

fn assert_core_classification_matches_canonical_descriptors(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::{COMMAND_MODES_SUBR, COMMANDP_SUBR};
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;

    let command = context
        .eval_str(
            r#"(setq core-r0-classification-command
                     '(lambda ()
                        (interactive (error "interactive SPEC must remain unevaluated")
                                     text-mode prog-mode)))"#,
        )
        .expect("root the quoted command without evaluating its interactive SPEC");
    for (name, expected, min, max) in [
        ("commandp", COMMANDP_SUBR, 1, Some(2)),
        ("command-modes", COMMAND_MODES_SUBR, 1, Some(1)),
    ] {
        let id = intern(name);
        let actual = lookup_global_subr_entry(id).expect("core registered classification entry");
        assert_eq!(expected.name(), name);
        assert_eq!(expected.arity(), SubrArity::new(min, max));
        assert_eq!(
            (actual.min_args, actual.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(
            context
                .obarray_view()
                .get_property(name, "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert!(expected.leaf_spec().is_none());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
        match (name, expected.function(), actual.function) {
            ("commandp", Some(SubrFn::A2(expected_fn)), Some(SubrFn::A2(actual_fn))) => {
                assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
                assert_eq!(actual_fn(context, command, Value::NIL).unwrap(), Value::T);
                assert_eq!(
                    actual_fn(context, Value::symbol("forward-char"), Value::NIL).unwrap(),
                    Value::T
                );
                let keyboard_macro = Value::string("x");
                assert_eq!(
                    actual_fn(context, keyboard_macro, Value::NIL).unwrap(),
                    Value::T
                );
                assert_eq!(
                    actual_fn(context, keyboard_macro, Value::T).unwrap(),
                    Value::NIL
                );
                assert_eq!(
                    actual_fn(context, Value::fixnum(7), Value::NIL).unwrap(),
                    Value::NIL
                );
                let error = context
                    .apply(Value::symbol("commandp"), vec![])
                    .expect_err("commandp requires one argument");
                let FlowRef::Signal(signal) = error.kind() else {
                    panic!("commandp wrong arity is a signal");
                };
                assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
            }
            ("command-modes", Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) => {
                assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
                assert_eq!(
                    actual_fn(context, command).unwrap(),
                    Value::list(vec![Value::symbol("text-mode"), Value::symbol("prog-mode")])
                );
                assert_eq!(actual_fn(context, Value::fixnum(7)).unwrap(), Value::NIL);
                let error = context
                    .apply(Value::symbol("command-modes"), vec![])
                    .expect_err("command-modes requires exactly one argument");
                let FlowRef::Signal(signal) = error.kind() else {
                    panic!("command-modes wrong arity is a signal");
                };
                assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
            }
            _ => panic!("{name} retains its original production ABI"),
        }
    }
}

fn assert_core_completions_match_canonical_descriptors(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::{
        ALL_COMPLETIONS_SUBR, TEST_COMPLETION_SUBR, TRY_COMPLETION_SUBR,
    };
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;

    let collection = context
        .eval_str("(setq core-r0-completion-list '(\"alpha\" \"alpine\" \"beta\"))")
        .expect("root the ordinary completion collection");
    let roots = context.save_specpdl_roots();
    for (name, expected) in [
        ("try-completion", TRY_COMPLETION_SUBR),
        ("all-completions", ALL_COMPLETIONS_SUBR),
        ("test-completion", TEST_COMPLETION_SUBR),
    ] {
        let id = intern(name);
        let actual = lookup_global_subr_entry(id).expect("core registered completion entry");
        let (Some(SubrFn::A3(expected_fn)), Some(SubrFn::A3(actual_fn))) =
            (expected.function(), actual.function)
        else {
            panic!("{name} uses the production fixed3 ABI");
        };
        assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
        assert_eq!(expected.name(), name);
        assert_eq!(expected.arity(), SubrArity::new(2, Some(3)));
        assert_eq!(
            (actual.min_args, actual.max_args),
            (expected.arity().min(), expected.arity().max())
        );
        assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
        assert!(actual.interactive_spec.is_none());
        assert!(expected.interactive_spec().is_none());
        assert_eq!(no_eval_policy(id), expected.no_eval_policy());
        assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
        assert_eq!(expected.command_default(), CommandDefault::Enabled);
        assert!(
            context
                .obarray_view()
                .get_property(name, "disabled")
                .unwrap_or(Value::NIL)
                .is_nil()
        );
        assert!(expected.leaf_spec().is_none());
        assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

        let input = Value::string(if name == "test-completion" {
            "alpha"
        } else {
            "al"
        });
        context.push_specpdl_root(input);
        let result =
            actual_fn(context, input, collection, Value::NIL).expect("actual core completion body");
        context.push_specpdl_root(result);
        match name {
            "try-completion" => assert_eq!(result.as_utf8_str(), Some("alp")),
            "all-completions" => assert_eq!(
                result,
                Value::list(vec![Value::string("alpha"), Value::string("alpine")])
            ),
            "test-completion" => {
                assert_eq!(result, Value::T);
                assert_eq!(
                    actual_fn(context, Value::string("al"), collection, Value::NIL).unwrap(),
                    Value::NIL
                );
            }
            _ => unreachable!(),
        }
        let error = context
            .apply(
                Value::symbol(name),
                vec![input, collection, Value::NIL, Value::NIL],
            )
            .expect_err("completion entries retain the legacy three-argument maximum");
        let FlowRef::Signal(signal) = error.kind() else {
            panic!("completion wrong arity is a signal");
        };
        assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));

        // GNU's scanning entries bypass commandp's function cell; test-completion
        // invokes that cell normally. The real lower classifier must serve the
        // scanning route even while the Lisp-visible function is rebound.
        let table = context
            .eval_str(
                r#"(progn
                     (setq core-r0-completion-obarray (obarray-make))
                     (intern "core-r0-non-command" core-r0-completion-obarray)
                     (setq core-r0-original-commandp (symbol-function 'commandp))
                     (fset 'commandp (lambda (_) t))
                     core-r0-completion-obarray)"#,
            )
            .expect("root the obarray and temporarily rebind commandp");
        let result = actual_fn(
            context,
            Value::string("core-r0-non-command"),
            table,
            Value::symbol("commandp"),
        );
        context
            .eval_str("(fset 'commandp core-r0-original-commandp)")
            .expect("restore commandp before checking the pointer result");
        assert_eq!(
            result.expect("actual core completion predicate route"),
            if name == "test-completion" {
                Value::T
            } else {
                Value::NIL
            },
            "only scanning completions bypass the rebound commandp function cell"
        );
    }
    context.restore_specpdl_roots(roots);
}

fn assert_core_reverse_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_pure::REVERSE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = REVERSE_SUBR;
    let id = intern("reverse");
    let actual = lookup_global_subr_entry(id).expect("core registered reverse");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("reverse uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "reverse");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("reverse", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let elements = vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)];
    let input = Value::vector(elements.clone());
    let returned = actual_fn(context, input).expect("core reverse body");
    assert_ne!(returned.bits(), input.bits());
    assert_eq!(
        returned.as_vector_data().expect("reversed vector").to_vec(),
        vec![Value::fixnum(3), Value::fixnum(2), Value::fixnum(1)]
    );
    assert_eq!(
        input.as_vector_data().expect("original vector").to_vec(),
        elements
    );
}

fn assert_core_subrp_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_pure::SUBRP_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;

    let expected = SUBRP_SUBR;
    let id = intern("subrp");
    let actual = lookup_global_subr_entry(id).expect("core registered subrp");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("subrp uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "subrp");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("subrp", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let primitive = context
        .eval_str("(symbol-function 'identity)")
        .expect("actual core primitive function object");
    assert_eq!(actual_fn(context, primitive).unwrap(), Value::T);
    assert_eq!(
        actual_fn(context, Value::symbol("identity")).unwrap(),
        Value::NIL
    );
    assert_eq!(actual_fn(context, Value::fixnum(7)).unwrap(), Value::NIL);
    let error = context
        .apply(Value::symbol("subrp"), vec![])
        .expect_err("subrp requires its argument");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("subrp wrong arity is a signal");
    };
    assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
}

fn assert_core_hash_table_count_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::collections::HASH_TABLE_COUNT_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;

    let expected = HASH_TABLE_COUNT_SUBR;
    let id = intern("hash-table-count");
    let actual = lookup_global_subr_entry(id).expect("core registered hash-table-count");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("hash-table-count uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "hash-table-count");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("hash-table-count", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert_eq!(
        expected.leaf_spec().map(|leaf| leaf.id),
        Some(crate::emacs_core::builtins::leaves::HASH_TABLE_COUNT.id)
    );
    assert_eq!(
        crate::emacs_core::subr::leaf::subr_leaf(id).map(|leaf| leaf.id),
        Some(crate::emacs_core::builtins::leaves::HASH_TABLE_COUNT.id)
    );

    let table = context
        .eval_str("(let ((h (make-hash-table))) (puthash 'a 1 h) (puthash 'b 2 h) h)")
        .expect("actual core hash table with two entries");
    assert_eq!(actual_fn(context, table).unwrap(), Value::fixnum(2));
    let error =
        actual_fn(context, Value::fixnum(7)).expect_err("hash-table-count rejects a non-table");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("hash-table-count wrong type is a signal");
    };
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(
        signal.data,
        vec![Value::symbol("hash-table-p"), Value::fixnum(7)]
    );
}

fn assert_core_string_to_multibyte_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::strings::STRING_TO_MULTIBYTE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::heap_types::LispString;
    use neovm_value::value::Value;

    let expected = STRING_TO_MULTIBYTE_SUBR;
    let id = intern("string-to-multibyte");
    let actual = lookup_global_subr_entry(id).expect("core registered string-to-multibyte");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("string-to-multibyte uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "string-to-multibyte");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("string-to-multibyte", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let unicode = Value::string("λ🙂");
    let unchanged = actual_fn(context, unicode).expect("core Unicode conversion");
    assert_eq!(unchanged.bits(), unicode.bits());
    let byte_cases: [(&[u8], &[u8]); 2] = [
        (&[0x80, 0xff], &[0xc0, 0x80, 0xc1, 0xbf]),
        (&[0xc3, 0xa9], &[0xc1, 0x83, 0xc0, 0xa9]),
    ];
    for (bytes, expected_bytes) in byte_cases {
        let input = Value::heap_string(LispString::from_unibyte_slice(bytes));
        let converted = actual_fn(context, input).expect("core byte8 conversion");
        assert_ne!(converted.bits(), input.bits());
        let string = converted.as_lisp_string().expect("multibyte string");
        assert!(string.is_multibyte());
        assert_eq!(string.as_bytes(), expected_bytes);
    }
    let error =
        actual_fn(context, Value::fixnum(7)).expect_err("string-to-multibyte rejects a non-string");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("string-to-multibyte wrong type is a signal");
    };
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(
        signal.data,
        vec![Value::symbol("stringp"), Value::fixnum(7)]
    );
}

fn assert_core_bufferp_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::types::BUFFERP_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = BUFFERP_SUBR;
    let id = intern("bufferp");
    let actual = lookup_global_subr_entry(id).expect("core registered bufferp");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("bufferp uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "bufferp");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("bufferp", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let buffer = context
        .eval_str("(current-buffer)")
        .expect("core current buffer");
    assert!(buffer.is_buffer(), "real Context supplies a buffer object");
    assert_eq!(
        actual_fn(context, buffer).expect("core bufferp buffer"),
        Value::T
    );
    assert_eq!(
        actual_fn(context, Value::NIL).expect("core bufferp nonbuffer"),
        Value::NIL
    );
}

fn assert_core_number_to_string_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::strings::NUMBER_TO_STRING_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;

    let expected = NUMBER_TO_STRING_SUBR;
    let id = intern("number-to-string");
    let actual = lookup_global_subr_entry(id).expect("core registered number-to-string");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("number-to-string uses the production fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "number-to-string");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("number-to-string", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());

    let bignum = context
        .eval_str("18446744073709551616")
        .expect("core bignum literal");
    assert!(bignum.as_bignum().is_some());
    for (number, expected) in [
        (Value::fixnum(-42), "-42"),
        (Value::make_float(1.25), "1.25"),
        (bignum, "18446744073709551616"),
    ] {
        let result = actual_fn(context, number).expect("actual core number printer");
        let string = result.as_lisp_string().expect("number-to-string result");
        assert_eq!(string.as_bytes(), expected.as_bytes());
        assert!(!string.is_multibyte());
    }
    let formatted = context
        .eval_str("(let ((float-output-format \"%.2f\")) (number-to-string 1.23456789))")
        .expect("core dynamic float-output-format");
    assert_eq!(formatted.as_lisp_string().unwrap().as_bytes(), b"1.23");
    let error = actual_fn(context, Value::NIL).expect_err("number-to-string rejects a non-number");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("number-to-string wrong type is a signal");
    };
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(signal.data, vec![Value::symbol("numberp"), Value::NIL]);
}

fn assert_core_make_char_table_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::MAKE_CHAR_TABLE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::chartab::{
        builtin_char_table_subtype, char_table_default, ct_ref, is_char_table,
    };
    use neovm_value::value::Value;

    let expected = MAKE_CHAR_TABLE_SUBR;
    let id = intern("make-char-table");
    let actual = lookup_global_subr_entry(id).expect("core registered make-char-table");
    let (Some(SubrFn::A2(expected_fn)), Some(SubrFn::A2(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("make-char-table uses the production fixed2 ABI");
    };
    assert!(
        std::ptr::fn_addr_eq(actual_fn, expected_fn),
        "actual={actual_fn:p} expected={expected_fn:p} delta={:#x}",
        (actual_fn as usize).abs_diff(expected_fn as usize)
    );
    assert_eq!(expected.name(), "make-char-table");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("make-char-table", "disabled")
            .is_none_or(|value| value.is_nil())
    );
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(expected.leaf_spec().is_none());

    let purpose = Value::symbol("r0-make-char-table-purpose");
    let init = Value::fixnum(17);
    let table = actual_fn(context, purpose, init).expect("core constructor body");
    assert!(is_char_table(&table));
    assert_eq!(builtin_char_table_subtype(vec![table]).unwrap(), purpose);
    assert_eq!(char_table_default(&table), init);
    assert_eq!(ct_ref(&table, 65), init);
    let defaulted = context
        .apply(Value::symbol("make-char-table"), vec![purpose])
        .expect("core optional initializer");
    assert!(is_char_table(&defaulted));
    assert_eq!(char_table_default(&defaulted), Value::NIL);
}

fn assert_core_standard_syntax_table_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_pure::STANDARD_SYNTAX_TABLE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::chartab::{builtin_char_table_subtype, is_char_table};
    use neovm_value::tagged::header::SubrDispatchKind;
    use neovm_value::value::Value;

    let expected = STANDARD_SYNTAX_TABLE_SUBR;
    let id = intern("standard-syntax-table");
    let actual = lookup_global_subr_entry(id).expect("core registered standard-syntax-table");
    let (Some(SubrFn::A0(expected_fn)), Some(SubrFn::A0(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("standard-syntax-table uses the production fixed0 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "standard-syntax-table");
    assert_eq!(expected.arity(), SubrArity::new(0, Some(0)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert_eq!(expected.dispatch_kind(), SubrDispatchKind::Builtin);
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert_eq!(
        context
            .obarray_view()
            .get_property("standard-syntax-table", "disabled")
            .unwrap_or(Value::NIL),
        Value::NIL
    );

    let table = actual_fn(context).expect("core standard syntax body");
    assert!(is_char_table(&table));
    assert_eq!(
        builtin_char_table_subtype(vec![table]).unwrap(),
        Value::symbol("syntax-table")
    );
    let again = actual_fn(context).expect("core cached standard syntax");
    assert_eq!(
        again.bits(),
        table.bits(),
        "the standard table is canonical"
    );
}

fn assert_core_copy_marker_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::COPY_MARKER_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_edit::buffer::{EmacsBytePos, LispCharPos1};
    use neovm_edit::emacs_core::marker::{make_registered_buffer_marker, marker_logical_fields};
    use neovm_value::value::Value;

    let expected = COPY_MARKER_SUBR;
    let id = intern("copy-marker");
    let actual = lookup_global_subr_entry(id).expect("core registered copy-marker");
    let (Some(SubrFn::A2(expected_fn)), Some(SubrFn::A2(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("copy-marker uses the production fixed2 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "copy-marker");
    assert_eq!(expected.arity(), SubrArity::new(0, Some(2)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert!(expected.leaf_spec().is_none());
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("copy-marker", "disabled")
            .is_none_or(|value| value.is_nil())
    );

    let detached =
        actual_fn(context, Value::NIL, Value::NIL).expect("registered no-argument marker copy");
    let second = actual_fn(context, Value::NIL, Value::NIL).expect("registered nil marker copy");
    assert!(detached.is_marker() && second.is_marker());
    assert_ne!(
        detached.bits(),
        second.bits(),
        "each copy allocates a fresh marker"
    );
    assert_eq!(marker_logical_fields(&detached), Some((None, None, false)));
    let advancing = actual_fn(context, Value::NIL, Value::T)
        .expect("registered detached marker with insertion type");
    assert_eq!(marker_logical_fields(&advancing), Some((None, None, true)));

    let current = context
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let source_buffer = context
        .edit
        .buffers
        .create_buffer("*registered-copy-marker-source*");
    assert_ne!(
        source_buffer, current,
        "copy must keep a noncurrent source buffer"
    );
    context
        .edit
        .buffers
        .get_mut(source_buffer)
        .unwrap()
        .insert("a中b");
    let source = make_registered_buffer_marker(
        &mut context.edit.buffers,
        source_buffer,
        LispCharPos1::new(2),
        true,
    );
    let copied = actual_fn(context, source, Value::NIL).expect("registered marker source copy");
    let typed = actual_fn(context, source, Value::T).expect("registered typed marker copy");
    assert_ne!(copied.bits(), source.bits());
    assert_ne!(typed.bits(), source.bits());
    assert_ne!(typed.bits(), copied.bits());
    assert_eq!(
        marker_logical_fields(&copied),
        Some((Some(source_buffer), Some(LispCharPos1::new(2)), false)),
        "an omitted insertion type is nil, not inherited from the source"
    );
    assert_eq!(
        marker_logical_fields(&typed),
        Some((Some(source_buffer), Some(LispCharPos1::new(2)), true))
    );
    // All three marker objects must be on the actual source buffer's chain.
    let buffer = context.edit.buffers.get_mut(source_buffer).unwrap();
    buffer.goto_emacs_byte_pos(EmacsBytePos::new(1));
    buffer.insert("X");
    assert_eq!(
        marker_logical_fields(&source).unwrap().1,
        Some(LispCharPos1::new(3))
    );
    assert_eq!(
        marker_logical_fields(&copied).unwrap().1,
        Some(LispCharPos1::new(2))
    );
    assert_eq!(
        marker_logical_fields(&typed).unwrap().1,
        Some(LispCharPos1::new(3))
    );

    assert_eq!(context.edit.buffers.current_buffer_id(), Some(current));
    let full_end = context.edit.buffers.get(current).unwrap().z_lisp_char_pos();
    let numeric = actual_fn(
        context,
        Value::fixnum(Value::MOST_POSITIVE_FIXNUM),
        Value::NIL,
    )
    .expect("registered numeric copy in the current buffer");
    assert_eq!(
        marker_logical_fields(&numeric),
        Some((Some(current), Some(full_end), false))
    );
}

macro_rules! same_core_subr_entry {
    ($expected:expr, $actual:expr) => {{
        use crate::emacs_core::eval::subr_abi::SubrFn;
        match ($expected.function(), $actual.function) {
            (Some(SubrFn::ManySlice(a)), Some(SubrFn::ManySlice(b))) => a as usize == b as usize,
            (Some(SubrFn::A0(a)), Some(SubrFn::A0(b))) => a as usize == b as usize,
            (Some(SubrFn::A1(a)), Some(SubrFn::A1(b))) => a as usize == b as usize,
            (Some(SubrFn::A2(a)), Some(SubrFn::A2(b))) => a as usize == b as usize,
            (Some(SubrFn::A3(a)), Some(SubrFn::A3(b))) => a as usize == b as usize,
            (Some(SubrFn::A4(a)), Some(SubrFn::A4(b))) => a as usize == b as usize,
            (Some(SubrFn::A5(a)), Some(SubrFn::A5(b))) => a as usize == b as usize,
            (Some(SubrFn::A6(a)), Some(SubrFn::A6(b))) => a as usize == b as usize,
            (Some(SubrFn::A7(a)), Some(SubrFn::A7(b))) => a as usize == b as usize,
            (Some(SubrFn::A8(a)), Some(SubrFn::A8(b))) => a as usize == b as usize,
            _ => false,
        }
    }};
}

fn assert_core_sleep_for_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::SLEEP_FOR_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};

    let expected = SLEEP_FOR_SUBR;
    let id = intern("sleep-for");
    let actual = lookup_global_subr_entry(id).expect("core registered sleep-for");
    assert!(
        same_core_subr_entry!(expected, actual),
        "core registration is not the canonical sleep-for static"
    );
    assert_eq!(expected.name(), "sleep-for");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert!(expected.leaf_spec().is_none());
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("sleep-for", "disabled")
            .is_none_or(|value| value.is_nil())
    );

    assert_eq!(
        context
            .eval_str("(sleep-for 0)")
            .expect("production zero-length sleep"),
        neovm_value::value::Value::NIL
    );
}

fn assert_core_char_table_subtype_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_pure::CHAR_TABLE_SUBTYPE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::chartab::make_char_table_value;
    use neovm_value::value::Value;

    let expected = CHAR_TABLE_SUBTYPE_SUBR;
    let id = intern("char-table-subtype");
    let actual = lookup_global_subr_entry(id).expect("core registered char-table-subtype");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("char-table-subtype uses the production fixed1 ABI");
    };
    assert!(
        std::ptr::fn_addr_eq(actual_fn, expected_fn),
        "actual={actual_fn:p} expected={expected_fn:p} delta={:#x}",
        (actual_fn as usize).abs_diff(expected_fn as usize)
    );
    assert_eq!(expected.name(), "char-table-subtype");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(no_eval_policy(id), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("char-table-subtype", "disabled")
            .is_none_or(|value| value.is_nil())
    );
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(expected.leaf_spec().is_none());

    let purpose = Value::symbol("round4-subtype-purpose");
    let table = make_char_table_value(purpose, Value::fixnum(23));
    let result = actual_fn(context, table).expect("registered subtype body");
    assert_eq!(result, purpose);
    let nil_purpose = make_char_table_value(Value::NIL, Value::NIL);
    assert_eq!(actual_fn(context, nil_purpose).unwrap(), Value::NIL);
    let bad = Value::fixnum(9);
    let error = actual_fn(context, bad).unwrap_err();
    let signal = error.as_signal().expect("wrong-type signal");
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(signal.data, vec![Value::symbol("char-table-p"), bad]);
    let error = context
        .apply(Value::symbol("char-table-subtype"), vec![])
        .unwrap_err();
    let signal = error.as_signal().expect("arity signal");
    assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
    assert_eq!(signal.data.len(), 2);
    assert_eq!(signal.data[0].as_subr_id(), Some(id));
    assert_eq!(signal.data[1], Value::fixnum(0));
}

fn assert_core_set_char_table_range_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::SET_CHAR_TABLE_RANGE_SUBR;
    use crate::emacs_core::eval::data::window_state::current_char_table_layout_revision;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::chartab::{char_table_default, ct_ref, make_char_table_value};
    use neovm_value::value::{Value, char_table_write_tick};
    let expected = SET_CHAR_TABLE_RANGE_SUBR;
    let id = intern("set-char-table-range");
    let actual = lookup_global_subr_entry(id).expect("core registered range setter");
    let (Some(SubrFn::A3(expected_fn)), Some(SubrFn::A3(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("range setter uses fixed3 ABI");
    };
    assert!(
        std::ptr::fn_addr_eq(actual_fn, expected_fn),
        "actual={actual_fn:p} expected={expected_fn:p} delta={:#x}",
        (actual_fn as usize).abs_diff(expected_fn as usize)
    );
    assert_eq!(expected.name(), "set-char-table-range");
    assert_eq!(expected.arity(), SubrArity::new(3, Some(3)));
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(expected.interactive_spec().is_none());
    assert!(actual.interactive_spec.is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("set-char-table-range", "disabled")
            .is_none_or(|value| value.is_nil())
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    // These direct lower calls allocate without evaluator safepoints.
    let table = make_char_table_value(Value::symbol("round4-range-purpose"), Value::fixnum(1));
    let before_tick = char_table_write_tick();
    let before_layout = current_char_table_layout_revision();
    assert_eq!(
        actual_fn(context, table, Value::NIL, Value::fixnum(42)).unwrap(),
        Value::fixnum(42)
    );
    assert_eq!(char_table_default(&table), Value::fixnum(42));
    assert_ne!(char_table_write_tick(), before_tick);
    assert_ne!(current_char_table_layout_revision(), before_layout);
    assert_eq!(
        actual_fn(context, table, Value::T, Value::fixnum(7)).unwrap(),
        Value::fixnum(7)
    );
    assert_eq!(
        char_table_default(&table),
        Value::fixnum(42),
        "t retains the default slot"
    );
    assert_eq!(ct_ref(&table, 65), Value::fixnum(7));
    assert_eq!(ct_ref(&table, 0x3f_ffff), Value::fixnum(7));
    assert_eq!(
        actual_fn(context, table, Value::fixnum(0x4e2d), Value::fixnum(9)).unwrap(),
        Value::fixnum(9)
    );
    assert_eq!(ct_ref(&table, 0x4e2d), Value::fixnum(9));

    let payload = Value::vector(vec![Value::fixnum(17)]);
    let range = Value::cons(Value::fixnum(126), Value::fixnum(129));
    let returned = actual_fn(context, table, range, payload).unwrap();
    assert_eq!(returned.bits(), payload.bits());
    for ch in 126..=129 {
        assert_eq!(ct_ref(&table, ch).bits(), payload.bits());
    }
    assert_eq!(ct_ref(&table, 125), Value::fixnum(7));
    assert_eq!(ct_ref(&table, 130), Value::fixnum(7));
    let reverse = Value::cons(Value::fixnum(90), Value::fixnum(65));
    assert_eq!(
        actual_fn(context, table, reverse, Value::fixnum(10)).unwrap(),
        Value::fixnum(10)
    );
    assert_eq!(ct_ref(&table, 65), Value::fixnum(7));

    let tick = char_table_write_tick();
    let error = context
        .apply(Value::symbol("set-char-table-range"), vec![])
        .unwrap_err();
    let signal = error.as_signal().expect("arity signal");
    assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
    assert_eq!(signal.data.len(), 2);
    assert_eq!(signal.data[0].as_subr_id(), Some(id));
    assert_eq!(signal.data[1], Value::fixnum(0));
    assert_eq!(
        char_table_write_tick(),
        tick,
        "arity errors precede the write tick"
    );

    let bad_table = Value::fixnum(9);
    let bad_range = Value::string("invalid");
    let tick = char_table_write_tick();
    let layout = current_char_table_layout_revision();
    let error = actual_fn(context, bad_table, bad_range, Value::NIL).unwrap_err();
    let signal = error.as_signal().expect("table validation signal");
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(signal.data, vec![Value::symbol("char-table-p"), bad_table]);
    assert_ne!(
        char_table_write_tick(),
        tick,
        "the original error-side tick is retained"
    );
    assert_eq!(current_char_table_layout_revision(), layout);

    for (car, cdr, offending) in [
        (Value::fixnum(-1), Value::fixnum(65), Value::fixnum(-1)),
        (Value::fixnum(65), bad_range, bad_range),
    ] {
        let pair = Value::cons(car, cdr);
        let layout = current_char_table_layout_revision();
        let error = actual_fn(context, table, pair, Value::NIL).unwrap_err();
        let signal = error.as_signal().expect("endpoint validation signal");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(signal.data, vec![Value::symbol("characterp"), offending]);
        assert_eq!(current_char_table_layout_revision(), layout);
    }

    // Exercise the real TextHost variable view, not the no-view style helper.
    let previous_style = context
        .variables()
        .value_in_buffer(
            context.edit.buffers.current_buffer(),
            intern("text-quoting-style"),
        )
        .unwrap_or(Value::NIL);
    for (style, message) in [
        ("grave", "Invalid RANGE argument to `set-char-table-range'"),
        (
            "straight",
            "Invalid RANGE argument to 'set-char-table-range'",
        ),
        (
            "curve",
            "Invalid RANGE argument to \u{2018}set-char-table-range\u{2019}",
        ),
    ] {
        context.set_variable("text-quoting-style", Value::from_sym_id(intern(style)));
        let table = make_char_table_value(Value::NIL, Value::NIL);
        for bad in [Value::fixnum(-1), Value::string("invalid")] {
            let layout = current_char_table_layout_revision();
            let error = actual_fn(context, table, bad, Value::NIL).unwrap_err();
            let signal = error.as_signal().expect("invalid-range signal");
            assert_eq!(signal.symbol, intern("error"));
            assert_eq!(signal.data.len(), 1);
            assert_eq!(signal.data[0].as_utf8_str(), Some(message));
            assert_eq!(current_char_table_layout_revision(), layout);
        }
    }
    context.set_variable("text-quoting-style", previous_style);
}

fn assert_core_set_syntax_table_matches_canonical_descriptor(
    context: &mut crate::emacs_core::eval::Context,
) {
    use crate::emacs_core::builtins::misc_eval::SET_SYNTAX_TABLE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::intern::intern;
    use neovm_value::value::Value;
    let expected = SET_SYNTAX_TABLE_SUBR;
    assert_eq!(expected.name(), "set-syntax-table");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(1)));
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert!(expected.interactive_spec().is_none());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    let id = intern("set-syntax-table");
    let actual = lookup_global_subr_entry(id).expect("actual registered set-syntax-table");
    let (Some(SubrFn::A1(actual_fn)), Some(SubrFn::A1(expected_fn))) =
        (actual.function, expected.function())
    else {
        panic!("original registered A1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("set-syntax-table", "disabled")
            .is_none_or(|value| value.is_nil())
    );
    use neovm_edit::buffer::buffer::BUFFER_SLOT_SYNTAX_TABLE;
    use neovm_value::chartab::make_char_table_value;
    let current = context
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let original =
        context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()];
    let original_local = context
        .edit
        .buffers
        .get(current)
        .unwrap()
        .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE);
    let other = context
        .edit
        .buffers
        .create_buffer("*round4-set-syntax-other*");
    let other_original =
        context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()];
    let other_original_local = context
        .edit
        .buffers
        .get(other)
        .unwrap()
        .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE);
    let table = make_char_table_value(Value::symbol("syntax-table"), Value::NIL);
    assert_eq!(actual_fn(context, table).unwrap().bits(), table.bits());
    assert_eq!(
        context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()].bits(),
        table.bits()
    );
    assert!(
        context
            .edit
            .buffers
            .get(current)
            .unwrap()
            .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE)
    );
    assert_eq!(
        context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()],
        other_original
    );
    assert_eq!(
        context
            .edit
            .buffers
            .get(other)
            .unwrap()
            .slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE),
        other_original_local
    );
    let other_table = make_char_table_value(Value::symbol("syntax-table"), Value::NIL);
    context.edit.buffers.set_current(other);
    assert_eq!(
        actual_fn(context, other_table).unwrap().bits(),
        other_table.bits()
    );
    assert_eq!(
        context.edit.buffers.get(other).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()].bits(),
        other_table.bits()
    );
    assert_eq!(
        context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()].bits(),
        table.bits()
    );
    context.edit.buffers.set_current(current);
    for bad in [
        Value::fixnum(9),
        make_char_table_value(Value::symbol("not-syntax-table"), Value::NIL),
    ] {
        let error = actual_fn(context, bad).unwrap_err();
        let signal = error.as_signal().expect("wrong type");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(signal.data, vec![Value::symbol("syntax-table-p"), bad]);
        assert_eq!(
            context.edit.buffers.get(current).unwrap().slots()[BUFFER_SLOT_SYNTAX_TABLE.index()]
                .bits(),
            table.bits()
        );
    }
    // Existing public policy field: exercise the exact selected generic method read.
    let original_mode = context.symbols_with_pos_enabled;
    let positioned_purpose = context
        .tagged_heap
        .alloc_symbol_with_pos(Value::symbol("syntax-table"), Value::fixnum(17));
    let positioned = make_char_table_value(positioned_purpose, Value::NIL);
    context.symbols_with_pos_enabled = false;
    let error = actual_fn(context, positioned).unwrap_err();
    let signal = error
        .as_signal()
        .expect("bare policy rejects positioned purpose");
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(
        signal.data,
        vec![Value::symbol("syntax-table-p"), positioned]
    );
    context.symbols_with_pos_enabled = true;
    assert_eq!(
        actual_fn(context, positioned).unwrap().bits(),
        positioned.bits()
    );
    context.symbols_with_pos_enabled = original_mode;
    // Keep later existing R0 helpers independent of this body fixture's slot writes.
    context.edit.buffers.get_mut(current).unwrap().slots_mut()[BUFFER_SLOT_SYNTAX_TABLE.index()] =
        original;
    context
        .edit
        .buffers
        .get_mut(current)
        .unwrap()
        .set_slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE, original_local);
    context.edit.buffers.get_mut(other).unwrap().slots_mut()[BUFFER_SLOT_SYNTAX_TABLE.index()] =
        other_original;
    context
        .edit
        .buffers
        .get_mut(other)
        .unwrap()
        .set_slot_local_flag(BUFFER_SLOT_SYNTAX_TABLE, other_original_local);
    assert_eq!(context.edit.buffers.current_buffer_id(), Some(current));
}

fn assert_core_copy_syntax_table_matches_canonical_descriptor(
    context: &mut crate::emacs_core::eval::Context,
) {
    use crate::emacs_core::builtins::misc_eval::COPY_SYNTAX_TABLE_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::intern::intern;
    use neovm_value::value::Value;
    let expected = COPY_SYNTAX_TABLE_SUBR;
    assert_eq!(expected.name(), "copy-syntax-table");
    assert_eq!(expected.arity(), SubrArity::new(0, Some(1)));
    assert_eq!(
        expected.dispatch_kind(),
        neovm_value::tagged::header::SubrDispatchKind::Builtin
    );
    assert!(expected.interactive_spec().is_none());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    let id = intern("copy-syntax-table");
    let actual = lookup_global_subr_entry(id).expect("actual registered copy-syntax-table");
    let (Some(SubrFn::A1(actual_fn)), Some(SubrFn::A1(expected_fn))) =
        (actual.function, expected.function())
    else {
        panic!("registered fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(
        (actual.min_args, actual.max_args),
        (expected.arity().min(), expected.arity().max())
    );
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("copy-syntax-table", "disabled")
            .is_none_or(|value| value.is_nil())
    );
    use neovm_value::chartab::{
        char_table_default, char_table_extra_slot_value, char_table_set_char_direct, ct_ref,
        is_char_table, make_char_table_value, make_char_table_with_extra_slots,
    };
    use neovm_value::tagged::SymbolMode;
    let current = context.edit.buffers.current_buffer_id();
    let standard = neovm_text::emacs_core::syntax::builtin_standard_syntax_table(vec![]).unwrap();
    let standard_a = ct_ref(&standard, 'a' as i64);
    let defaulted = context
        .apply(Value::symbol("copy-syntax-table"), vec![])
        .expect("default standard source");
    let nil_source = actual_fn(context, Value::NIL).expect("nil standard source");
    assert!(is_char_table(&defaulted) && is_char_table(&nil_source));
    assert_ne!(defaulted.bits(), standard.bits());
    assert_ne!(nil_source.bits(), standard.bits());
    assert_ne!(nil_source.bits(), defaulted.bits());
    assert!(char_table_default(&defaulted).is_nil());
    assert!(char_table_default(&nil_source).is_nil());
    assert_eq!(
        defaulted.as_char_table_obj().unwrap().parent().bits(),
        standard.bits()
    );
    assert_eq!(
        nil_source.as_char_table_obj().unwrap().parent().bits(),
        standard.bits()
    );
    assert_eq!(ct_ref(&defaulted, 'a' as i64).bits(), standard_a.bits());
    let purpose = Value::symbol("syntax-table");
    let parent = make_char_table_value(purpose, Value::fixnum(77));
    let source = make_char_table_with_extra_slots(purpose, Value::fixnum(31), 2);
    let shared = Value::cons(Value::fixnum(2), Value::NIL);
    source
        .with_char_table_mut(|object| {
            object.set_parent(parent);
            object.set_extra(0, shared);
            object.set_extra(1, Value::fixnum(9));
        })
        .unwrap();
    char_table_set_char_direct(source, 0x1234, shared, SymbolMode::Bare);
    let copied = actual_fn(context, source).expect("explicit source");
    assert_ne!(copied.bits(), source.bits());
    assert_eq!(
        copied.as_char_table_obj().unwrap().purpose().bits(),
        purpose.bits()
    );
    assert!(char_table_default(&copied).is_nil());
    assert_eq!(char_table_default(&source), Value::fixnum(31));
    assert_eq!(
        copied.as_char_table_obj().unwrap().parent().bits(),
        parent.bits()
    );
    assert_eq!(
        char_table_extra_slot_value(&copied, 0).unwrap().bits(),
        shared.bits()
    );
    assert_eq!(
        char_table_extra_slot_value(&copied, 1),
        Some(Value::fixnum(9))
    );
    assert_eq!(char_table_extra_slot_value(&copied, 2), None);
    assert_eq!(
        ct_ref(&copied, 0x1234).bits(),
        shared.bits(),
        "ordinary leaf Values remain shared"
    );
    assert_ne!(
        copied
            .as_char_table_obj()
            .unwrap()
            .content(0)
            .unwrap()
            .bits(),
        source
            .as_char_table_obj()
            .unwrap()
            .content(0)
            .unwrap()
            .bits(),
        "subtable storage must be fresh"
    );
    char_table_set_char_direct(copied, 0x1234, Value::fixnum(44), SymbolMode::Bare);
    assert_eq!(ct_ref(&source, 0x1234).bits(), shared.bits());
    assert_eq!(ct_ref(&copied, 0x1234), Value::fixnum(44));
    char_table_set_char_direct(defaulted, 'a' as i64, Value::fixnum(45), SymbolMode::Bare);
    assert_eq!(ct_ref(&standard, 'a' as i64).bits(), standard_a.bits());
    for bad in [
        Value::fixnum(9),
        make_char_table_value(Value::symbol("not-syntax-table"), Value::NIL),
    ] {
        let error = actual_fn(context, bad).unwrap_err();
        let signal = error.as_signal().expect("wrong type");
        assert_eq!(signal.symbol, intern("wrong-type-argument"));
        assert_eq!(signal.data, vec![Value::symbol("syntax-table-p"), bad]);
    }
    let error = context
        .apply(
            Value::symbol("copy-syntax-table"),
            vec![Value::NIL, Value::NIL],
        )
        .unwrap_err();
    let signal = error.as_signal().expect("wrong arity");
    assert_eq!(signal.symbol, intern("wrong-number-of-arguments"));
    assert_eq!(signal.data.len(), 2);
    assert_eq!(signal.data[0].as_subr_id(), Some(id));
    assert_eq!(signal.data[1], Value::fixnum(2));
    let original_mode = context.symbols_with_pos_enabled;
    let positioned_purpose = context
        .tagged_heap
        .alloc_symbol_with_pos(purpose, Value::fixnum(17));
    let positioned = make_char_table_value(positioned_purpose, Value::NIL);
    context.symbols_with_pos_enabled = false;
    let error = actual_fn(context, positioned).unwrap_err();
    let signal = error
        .as_signal()
        .expect("bare policy rejects positioned purpose");
    assert_eq!(signal.symbol, intern("wrong-type-argument"));
    assert_eq!(
        signal.data,
        vec![Value::symbol("syntax-table-p"), positioned]
    );
    context.symbols_with_pos_enabled = true;
    let positioned_copy =
        actual_fn(context, positioned).expect("positioned policy projects purpose");
    assert_eq!(
        positioned_copy
            .as_char_table_obj()
            .unwrap()
            .purpose()
            .bits(),
        positioned_purpose.bits()
    );
    context.symbols_with_pos_enabled = original_mode;
    assert_eq!(context.edit.buffers.current_buffer_id(), current);
}

fn assert_core_buffer_line_statistics_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::buffer_subrs::BUFFER_LINE_STATISTICS_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = BUFFER_LINE_STATISTICS_SUBR;
    let id = intern("buffer-line-statistics");
    let actual = lookup_global_subr_entry(id).expect("core registered buffer-line-statistics");
    let (Some(SubrFn::A1(expected_fn)), Some(SubrFn::A1(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("buffer-line-statistics uses fixed1 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "buffer-line-statistics");
    assert_eq!(expected.arity(), SubrArity::new(0, Some(1)));
    assert_eq!((actual.min_args, actual.max_args), (0, Some(1)));
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("buffer-line-statistics", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );

    context
        .eval_str("(progn (erase-buffer) (insert \"a\\nbb\"))")
        .expect("statistics fixture");
    let result = actual_fn(context, Value::NIL).expect("core statistics body");
    assert_eq!(crate::emacs_core::print::print_value(&result), "(2 2 1.5)");
    let result_defaulted = context
        .apply(Value::symbol("buffer-line-statistics"), vec![])
        .expect("core statistics defaulted body");
    assert_eq!(
        crate::emacs_core::print::print_value(&result_defaulted),
        "(2 2 1.5)"
    );
}

fn assert_core_bobp_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::buffer_subrs::BOBP_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = BOBP_SUBR;
    let id = intern("bobp");
    let actual = lookup_global_subr_entry(id).expect("core registered bobp");
    let (Some(SubrFn::A0(expected_fn)), Some(SubrFn::A0(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("bobp retains fixed0 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "bobp");
    assert_eq!(expected.arity(), SubrArity::new(0, Some(0)));
    assert_eq!((actual.min_args, actual.max_args), (0, Some(0)));
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("bobp", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );

    assert_eq!(actual_fn(context).unwrap(), Value::T);
    context.eval_str("(insert \"x\")").expect("advance point");
    assert_eq!(actual_fn(context).unwrap(), Value::NIL);
}

fn assert_core_base64_encode_string_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::strings::BASE64_ENCODE_STRING_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    use neovm_value::value::Value;

    let expected = BASE64_ENCODE_STRING_SUBR;
    let id = intern("base64-encode-string");
    let actual = lookup_global_subr_entry(id).expect("core registered base64-encode-string");
    let (Some(SubrFn::A2(expected_fn)), Some(SubrFn::A2(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("base64-encode-string uses fixed2 ABI");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "base64-encode-string");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(2)));
    assert_eq!((actual.min_args, actual.max_args), (1, Some(2)));
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(actual.interactive_spec.is_none());
    assert!(expected.interactive_spec().is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    assert!(
        context
            .obarray_view()
            .get_property("base64-encode-string", "disabled")
            .unwrap_or(Value::NIL)
            .is_nil()
    );

    let result = actual_fn(context, Value::string("abc"), Value::T).expect("core base64 body");
    assert_eq!(crate::emacs_core::print::print_value(&result), r#""YWJj""#);
}

fn assert_core_substring_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::strings::SUBSTRING_SUBR;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    let expected = SUBSTRING_SUBR;
    let id = intern("substring");
    let actual = lookup_global_subr_entry(id).expect("core registered substring");
    let (Some(SubrFn::A3(expected_fn)), Some(SubrFn::A3(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("substring uses fixed3");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "substring");
    assert_eq!(expected.arity(), SubrArity::new(1, Some(3)));
    assert_eq!((actual.min_args, actual.max_args), (1, Some(3)));
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    assert!(expected.interactive_spec().is_none());
    assert!(actual.interactive_spec.is_none());
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::Native);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("substring", "disabled")
            .unwrap_or(neovm_value::value::Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    let call = |context: &mut Context, args: Vec<neovm_value::value::Value>| {
        actual_fn(
            context,
            args.first()
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
            args.get(1)
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
            args.get(2)
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
        )
    };
    use neovm_value::error::FlowRef;
    use neovm_value::heap_types::LispString;
    use neovm_value::value::Value;

    let multi = Value::string("aλb");
    let result = call(context, vec![multi, Value::fixnum(1), Value::fixnum(2)]).unwrap();
    assert_eq!(result.as_lisp_string().unwrap().as_bytes(), "λ".as_bytes());
    assert!(result.as_lisp_string().unwrap().is_multibyte());

    let raw = Value::heap_string(LispString::from_unibyte(vec![0xff, b'a', 0xfe]));
    let result = call(context, vec![raw, Value::fixnum(0), Value::fixnum(1)]).unwrap();
    assert_eq!(result.as_lisp_string().unwrap().as_bytes(), &[0xff]);
    assert!(!result.as_lisp_string().unwrap().is_multibyte());

    let vector = Value::vector(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(3)]);
    let result = call(context, vec![vector, Value::fixnum(-2), Value::NIL]).unwrap();
    let elements = result.as_vector_data().expect("substring vector result");
    assert_eq!(elements.len(), 2);
    assert_eq!(elements.at(0), Value::fixnum(2));
    assert_eq!(elements.at(1), Value::fixnum(3));
    assert!(!neovm_value::value::eq_value(&result, &vector));

    let source = Value::string("abcd");
    let face = Value::symbol("face");
    let bold = Value::symbol("bold");
    let mut properties = neovm_edit::buffer::text_props::TextPropertyTable::new();
    assert!(properties.put_property_in_char_range(
        neovm_edit::buffer::CharRange::from_usize(1, 3),
        face,
        bold,
    ));
    neovm_value::value::set_string_text_properties_table_for_value(source, properties);
    let result = call(context, vec![source, Value::fixnum(1), Value::fixnum(3)]).unwrap();
    assert_eq!(result.as_lisp_string().unwrap().as_bytes(), b"bc");
    let properties = neovm_value::value::get_string_text_properties_table_for_value(result)
        .expect("substring copies string properties");
    let intervals = properties.intervals_snapshot();
    assert_eq!(intervals.len(), 1);
    assert_eq!((intervals[0].start, intervals[0].end), (0, 2));
    assert_eq!(intervals[0].properties.get(&face), Some(&bold));
    let copied = call(context, vec![source]).unwrap();
    assert!(!neovm_value::value::eq_value(&copied, &source));
    assert_eq!(copied.as_lisp_string().unwrap().as_bytes(), b"abcd");

    let error = call(context, vec![source, Value::fixnum(2), Value::fixnum(1)])
        .expect_err("substring rejects reversed bounds");
    let FlowRef::Signal(signal) = error.kind() else {
        panic!("bounds error is a signal");
    };
    assert_eq!(
        signal.symbol,
        neovm_value::intern::intern("args-out-of-range")
    );
    assert_eq!(
        signal.data,
        vec![source, Value::fixnum(2), Value::fixnum(1)]
    );
}

fn assert_core_make_indirect_buffer_matches_canonical_descriptor(context: &mut Context) {
    use crate::emacs_core::builtins::misc_eval::MAKE_INDIRECT_BUFFER_SUBR;
    use crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec;
    use crate::emacs_core::eval::lookup_global_subr_entry;
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::{CommandDefault, NoEvalPolicy, SubrArity, no_eval_policy};
    let expected = MAKE_INDIRECT_BUFFER_SUBR;
    let id = intern("make-indirect-buffer");
    let actual = lookup_global_subr_entry(id).expect("core registered make-indirect-buffer");
    let (Some(SubrFn::A4(expected_fn)), Some(SubrFn::A4(actual_fn))) =
        (expected.function(), actual.function)
    else {
        panic!("make-indirect-buffer uses fixed4");
    };
    assert!(std::ptr::fn_addr_eq(actual_fn, expected_fn));
    assert_eq!(expected.name(), "make-indirect-buffer");
    assert_eq!(expected.arity(), SubrArity::new(2, Some(4)));
    assert_eq!((actual.min_args, actual.max_args), (2, Some(4)));
    assert_eq!(actual.dispatch_kind, expected.dispatch_kind());
    let (
        Some(BuiltinInteractiveSpec::String(expected_prompt)),
        Some(BuiltinInteractiveSpec::String(actual_prompt)),
    ) = (expected.interactive_spec(), actual.interactive_spec)
    else {
        panic!("indirect descriptor retains its String interactive spec");
    };
    assert_eq!(
        expected_prompt,
        "bMake indirect buffer (to buffer): \nBName of indirect buffer: "
    );
    assert_eq!(actual_prompt, expected_prompt);
    assert_eq!(no_eval_policy(id), expected.no_eval_policy());
    assert_eq!(expected.no_eval_policy(), NoEvalPolicy::RequiresEvalState);
    assert_eq!(expected.command_default(), CommandDefault::Enabled);
    assert!(
        context
            .obarray_view()
            .get_property("make-indirect-buffer", "disabled")
            .unwrap_or(neovm_value::value::Value::NIL)
            .is_nil()
    );
    assert!(expected.leaf_spec().is_none());
    assert!(crate::emacs_core::subr::leaf::subr_leaf(id).is_none());
    let call = |context: &mut Context, args: Vec<neovm_value::value::Value>| {
        actual_fn(
            context,
            args.first()
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
            args.get(1)
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
            args.get(2)
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
            args.get(3)
                .copied()
                .unwrap_or(neovm_value::value::Value::NIL),
        )
    };
    use neovm_edit::emacs_core::buffer::{
        builtin_buffer_base_buffer, builtin_goto_char_1, builtin_point_0, builtin_set_buffer_1,
    };
    use neovm_value::error::FlowRef;
    use neovm_value::value::Value;
    let saved_current = context
        .buffer_manager()
        .current_buffer_id()
        .expect("current buffer");
    let base_id = context
        .buffer_manager_mut()
        .create_buffer("*libeval-indirect-base*");
    let base = Value::make_buffer(base_id);
    builtin_set_buffer_1(context, base).unwrap();
    context
        .buffer_manager_mut()
        .insert_into_buffer(base_id, "abcd")
        .expect("base text");
    builtin_goto_char_1(context, Value::fixnum(2)).unwrap();
    let indirect = call(
        context,
        vec![
            base,
            Value::string("*libeval-indirect-child*"),
            Value::NIL,
            Value::T,
        ],
    )
    .unwrap();
    let indirect_id = indirect.as_buffer_id().expect("indirect buffer result");
    assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));
    assert_eq!(
        builtin_buffer_base_buffer(context.buffer_manager_mut(), vec![indirect]).unwrap(),
        base
    );
    assert!(
        context
            .buffer_manager()
            .get(base_id)
            .unwrap()
            .shares_text_storage_with(context.buffer_manager().get(indirect_id).unwrap(),)
    );
    builtin_set_buffer_1(context, indirect).unwrap();
    builtin_goto_char_1(context, Value::fixnum(4)).unwrap();
    builtin_set_buffer_1(context, base).unwrap();
    assert_eq!(
        builtin_point_0(context.buffer_manager_mut()).unwrap(),
        Value::fixnum(2)
    );
    builtin_goto_char_1(context, Value::fixnum(1)).unwrap();
    context
        .buffer_manager_mut()
        .insert_into_buffer(base_id, "zz")
        .expect("shared mutation");
    assert_eq!(
        context
            .buffer_manager()
            .get(indirect_id)
            .unwrap()
            .buffer_string(),
        "zzabcd"
    );
    let second = call(
        context,
        vec![
            indirect,
            Value::string("*libeval-indirect-second*"),
            Value::NIL,
            Value::T,
        ],
    )
    .unwrap();
    assert_eq!(
        builtin_buffer_base_buffer(context.buffer_manager_mut(), vec![second]).unwrap(),
        base
    );

    context
        .eval_str("(setq libeval-indirect-clone-current nil libeval-indirect-list-ran nil)")
        .unwrap();
    let cloned = context
        .eval_str(
            r#"(let ((clone-indirect-buffer-hook
                 (list (lambda () (setq libeval-indirect-clone-current (current-buffer)))))
                (buffer-list-update-hook
                 (list (lambda () (setq libeval-indirect-list-ran t)))))
             (make-indirect-buffer "*libeval-indirect-base*" "*libeval-indirect-clone*" t t))"#,
        )
        .unwrap();
    assert_eq!(
        context.eval_str("libeval-indirect-clone-current").unwrap(),
        cloned
    );
    assert_eq!(
        context.eval_str("libeval-indirect-list-ran").unwrap(),
        Value::NIL
    );
    assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));
    context.eval_str(r#"(let ((buffer-list-update-hook
                 (list (lambda () (setq libeval-indirect-list-ran t)))))
             (make-indirect-buffer "*libeval-indirect-base*" "*libeval-indirect-listed*" nil nil))"#).unwrap();
    assert_eq!(
        context.eval_str("libeval-indirect-list-ran").unwrap(),
        Value::T
    );
    assert_eq!(context.buffer_manager().current_buffer_id(), Some(base_id));

    for name in ["", "*libeval-indirect-child*"] {
        let error = call(
            context,
            vec![base, Value::string(name), Value::NIL, Value::T],
        )
        .expect_err("invalid name");
        let FlowRef::Signal(signal) = error.kind() else {
            panic!("name error is a signal");
        };
        assert_eq!(signal.symbol, neovm_value::intern::intern("error"));
    }
    builtin_set_buffer_1(context, Value::make_buffer(saved_current)).unwrap();
}
