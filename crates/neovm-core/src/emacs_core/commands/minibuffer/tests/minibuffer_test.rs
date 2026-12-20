use super::*;
use crate::buffer::{BufferId, MinibufferDepth, PooledMinibuffer};
use crate::emacs_core::error::{FlowRef, FlowResultExt as _};
use crate::emacs_core::eval::data::minibuffer::MinibufferState;
use crate::emacs_core::eval::data::minibuffer_entry::{
    basic_match, compute_common_prefix, flex_match, prefix_match, substring_match,
};
use crate::emacs_core::intern::intern;
use crate::heap_types::LispString;

fn ls(text: &str) -> LispString {
    LispString::from_utf8(text)
}

#[test]
fn completion_directory_preserves_spelling_without_properties() {
    crate::test_utils::init_test_tracing();
    let _eval = crate::test_utils::new_context();
    for mut text in [
        LispString::from_utf8("dir-字-é"),
        LispString::from_unibyte(vec![0xff, b'A']),
    ] {
        text.intervals_mut().put_property_in_char_range(
            crate::buffer::CharRange::from_usize(0, 1),
            Value::symbol("directory-property"),
            Value::vector(vec![Value::fixnum(41)]),
        );
        let directory = CompletionDirectory::from(&text);
        assert_eq!(directory.as_ref().as_bytes(), text.as_bytes());
        assert_eq!(directory.as_ref().is_multibyte(), text.is_multibyte());
        assert!(!directory.as_ref().has_intervals());
    }
}

#[test]
fn minibuffer_copied_properties_have_only_manager_roots() {
    use crate::buffer::{CharPos0, CharRange};
    use crate::emacs_core::eval::Context;

    fn payload(probes: &mut Vec<usize>) -> Value {
        let value = Value::vector(vec![Value::fixnum(probes.len() as i64)]);
        probes.push(value.bits());
        value
    }
    fn text(probes: &mut Vec<usize>, key: Value) -> LispString {
        let mut text = LispString::from_utf8("owned");
        text.intervals_mut().put_property_in_char_range(
            CharRange::from_usize(0, 5),
            key,
            payload(probes),
        );
        text
    }

    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    neovm_eval::test_support::authority::set_gc_stress_for_test(&mut eval, false);
    eval.gc_collect_exact();
    // SAFETY: test-only owner-thread heap setup through the non-swappable mutable accessor contract; the view is used in place for allocation/policy and is never swapped or moved across Worlds.
    unsafe { eval.tagged_heap_mut() }.set_gc_threshold(usize::MAX);
    let key = Value::symbol("minibuffer-owned-property");
    let history = intern("minibuffer-owned-history");
    let (probes, discarded_directory_property) = eval.with_gc_inhibited(|eval| {
        let mut probes = Vec::new();
        eval.minibuffers_mut()
            .add_to_history_lisp(history, text(&mut probes, key), 8);
        let buffer = eval
            .edit
            .buffers
            .current_buffer_id()
            .expect("current buffer");
        let state: &mut MinibufferState = eval
            .minibuffers_mut()
            .read_from_minibuffer_lisp(
                PooledMinibuffer::for_test(MinibufferDepth::new(1), buffer),
                &text(&mut probes, key),
                None,
                None,
            )
            .expect("outer minibuffer");
        // Distinct payloads prevent one copied field from hiding another's
        // missing visitor. No buffer or Lisp variable gets these properties.
        state.initial_input = text(&mut probes, key);
        state.content = text(&mut probes, key);
        state.history.push(text(&mut probes, key));
        state.default_value = Some(text(&mut probes, key));
        state.require_match = payload(&mut probes);
        state.completion_table = Some(CompletionTable::List(vec![text(&mut probes, key)]));

        let state: &mut MinibufferState = eval
            .minibuffers_mut()
            .read_from_minibuffer_lisp(
                PooledMinibuffer::for_test(MinibufferDepth::new(2), buffer),
                &text(&mut probes, key),
                None,
                None,
            )
            .expect("inner minibuffer");
        state.completion_table = Some(CompletionTable::Alist(vec![(
            text(&mut probes, key),
            payload(&mut probes),
        )]));

        let state: &mut MinibufferState = eval
            .minibuffers_mut()
            .read_from_minibuffer_lisp(
                PooledMinibuffer::for_test(MinibufferDepth::new(3), buffer),
                &ls("Files: "),
                None,
                None,
            )
            .expect("directory minibuffer");
        let discarded = Value::vector(vec![Value::fixnum(999)]);
        let mut directory = ls("/tmp");
        directory.intervals_mut().put_property_in_char_range(
            CharRange::from_usize(0, 4),
            key,
            discarded,
        );
        state.completion_table = Some(CompletionTable::FileNames {
            directory: CompletionDirectory::from(&directory),
        });
        (probes, discarded.bits())
    });
    // Only integer snapshots escape setup; the World manager is the sole
    // owner of each property graph, including the suspended outer session.
    let check_live = |eval: &Context| {
        for bits in &probes {
            assert!(
                eval.tagged_heap()
                    .retains_veclike(unsafe { Value::from_bits(*bits) }),
                "minibuffer-only property vector was reclaimed"
            );
        }
        assert!(
            !eval
                .tagged_heap()
                .retains_veclike(unsafe { Value::from_bits(discarded_directory_property) }),
            "native directory retained a discarded property"
        );
        for (index, bits) in probes.iter().enumerate() {
            assert_eq!(
                unsafe { Value::from_bits(*bits) }
                    .as_vector_data()
                    .expect("live property vector"),
                &[Value::fixnum(index as i64)]
            );
        }
        assert_eq!(
            eval.minibuffers().history_for_test().get(history)[0]
                .intervals()
                .get_property_at_char_pos(CharPos0::ZERO, key)
                .expect("history property")
                .bits(),
            probes[0]
        );
    };

    let completed = eval.gc_count_for_test();
    assert!(eval.tagged_heap().should_run_minor(false, false));
    neovm_eval::test_support::authority::set_gc_pending_for_test(&mut eval, true);
    eval.gc_safe_point_exact();
    assert!(
        eval.tagged_heap().sweep_in_progress(),
        "expected minor sweep"
    );
    assert!(!eval.tagged_heap().concurrent_mark_running());
    for _ in 0..10_000 {
        if !eval.tagged_heap().sweep_in_progress() {
            break;
        }
        eval.gc_safe_point_exact();
    }
    assert!(!eval.tagged_heap().sweep_in_progress());
    assert!(!eval.tagged_heap().mark_in_progress());
    assert_eq!(eval.gc_count_for_test(), completed + 1);
    check_live(&eval);
    let completed = eval.gc_count_for_test();
    eval.gc_collect_exact();
    assert_eq!(eval.gc_count_for_test(), completed + 1);
    check_live(&eval);

    *eval.minibuffers_mut() = MinibufferManager::new();
    eval.gc_collect_exact();
    for bits in probes {
        assert!(
            !eval
                .tagged_heap()
                .retains_veclike(unsafe { Value::from_bits(bits) }),
            "retired minibuffer graph remained permanently rooted"
        );
    }
}

// -- completion--flex-cost-gotoh (GNU 31.0.90 parity) ---------------------

/// Flatten `(COST . MATCHES)` (or nil) into a `Vec<i64>` for comparison.
fn gotoh_flatten(v: Value) -> Option<Vec<i64>> {
    if v.is_nil() {
        return None;
    }
    let mut out = vec![v.cons_car().as_fixnum().expect("cost fixnum")];
    let mut rest = v.cons_cdr();
    while rest.is_cons() {
        out.push(rest.cons_car().as_fixnum().expect("match fixnum"));
        rest = rest.cons_cdr();
    }
    Some(out)
}

fn gotoh(eval: &mut crate::emacs_core::eval::Context, pat: &str, str: &str) -> Option<Vec<i64>> {
    let r = builtin_flex_cost_gotoh(eval, vec![Value::string(pat), Value::string(str)])
        .expect("flex-cost-gotoh");
    gotoh_flatten(r)
}

#[test]
fn flex_cost_gotoh_matches_gnu_31() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // Reference values captured from GNU Emacs 31.0.90 batch.
    assert_eq!(gotoh(&mut eval, "foo", "foobar"), Some(vec![0, 0, 1, 2]));
    assert_eq!(gotoh(&mut eval, "foo", "barfoo"), Some(vec![5, 3, 4, 5]));
    assert_eq!(gotoh(&mut eval, "abc", "axbxc"), Some(vec![20, 0, 2, 4]));
    assert_eq!(
        gotoh(&mut eval, "find-f", "find-file"),
        Some(vec![0, 0, 1, 2, 3, 4, 5])
    );
    assert_eq!(gotoh(&mut eval, "aa", "aXaXa"), Some(vec![10, 0, 2]));
    // No match / degenerate cases.
    assert_eq!(gotoh(&mut eval, "xyz", "find-file"), None);
    assert_eq!(gotoh(&mut eval, "", "abc"), None);
    assert_eq!(gotoh(&mut eval, "abc", ""), None);
}

#[test]
fn flex_cost_gotoh_honors_completion_ignore_case() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // Case-sensitive: "FOO" is not a subsequence of "foobar" -> nil.
    assert_eq!(gotoh(&mut eval, "FOO", "foobar"), None);
    // With completion-ignore-case, it matches like the lowercase form.
    eval.assign("completion-ignore-case", Value::T);
    assert_eq!(gotoh(&mut eval, "FOO", "foobar"), Some(vec![0, 0, 1, 2]));
}

// -- Completion matching --------------------------------------------------

#[test]
fn normalize_symbol_reader_default_uses_list_head_and_symbol_name() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        normalize_symbol_reader_default(Value::list(vec![
            Value::symbol("forward-char"),
            Value::symbol("backward-char"),
        ])),
        Value::string("forward-char")
    );
    assert_eq!(
        normalize_symbol_reader_default(Value::symbol("fill-column")),
        Value::string("fill-column")
    );
}

#[test]
fn normalize_buffer_reader_default_uses_list_head_and_live_buffer_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf_id = eval.edit.buffers.create_buffer(" minibuffer-default ");

    assert_eq!(
        normalize_buffer_reader_default(
            &eval.edit.buffers,
            Value::list(vec![Value::make_buffer(buf_id), Value::string("fallback")]),
        ),
        Value::string(" minibuffer-default ")
    );
    assert_eq!(
        normalize_buffer_reader_default(&eval.edit.buffers, Value::make_buffer(buf_id)),
        Value::string(" minibuffer-default ")
    );
}

#[test]
fn read_buffer_completing_args_use_live_buffer_names_and_normalized_default() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buf_id = eval.edit.buffers.create_buffer(" target-buffer ");
    let args = read_buffer_completing_args(
        eval.variables(),
        &eval.edit.buffers,
        &[
            Value::string("Buffer: "),
            Value::list(vec![Value::make_buffer(buf_id), Value::string("fallback")]),
            Value::T,
            Value::symbol("predicate"),
        ],
    );
    assert_eq!(args[0], Value::string("Buffer (default  target-buffer ): "));
    assert_eq!(args[2], Value::symbol("predicate"));
    assert_eq!(args[3], Value::T);
    assert_eq!(args[6], Value::string(" target-buffer "));
    let names = super::value_to_string_list(&args[1]);
    assert!(names.contains(&" target-buffer ".to_string()));
}

#[test]
fn read_buffer_completing_args_formats_default_prompt_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_mut()
        .set_symbol_value("minibuffer-default-prompt-format", Value::string(" [%s]"));

    let with_default = read_buffer_completing_args(
        eval.variables(),
        &eval.edit.buffers,
        &[
            Value::string("Switch to buffer: "),
            Value::string("*Messages*"),
        ],
    );
    assert_eq!(
        with_default[0],
        Value::string("Switch to buffer [*Messages*]: ")
    );

    let without_default = read_buffer_completing_args(
        eval.variables(),
        &eval.edit.buffers,
        &[Value::string("Switch to buffer: "), Value::NIL],
    );
    assert_eq!(without_default[0], Value::string("Switch to buffer: "));

    let empty_default = read_buffer_completing_args(
        eval.variables(),
        &eval.edit.buffers,
        &[Value::string("Switch to buffer: "), Value::string("")],
    );
    assert_eq!(empty_default[0], Value::string("Switch to buffer: "));
}

#[test]
fn finish_read_command_with_minibuffer_normalizes_default_and_interns_result() {
    crate::test_utils::init_test_tracing();
    let result = finish_read_command_with_minibuffer(
        &[
            Value::string("Command: "),
            Value::list(vec![
                Value::symbol("forward-char"),
                Value::symbol("backward-char"),
            ]),
        ],
        |minibuffer_args| {
            assert_eq!(
                minibuffer_args,
                &[
                    Value::string("Command: "),
                    Value::NIL,
                    Value::NIL,
                    Value::NIL,
                    Value::NIL,
                    Value::string("forward-char"),
                ]
            );
            Ok(Value::string("next-line"))
        },
    )
    .unwrap();
    assert_eq!(result, Value::symbol("next-line"));
}

#[test]
fn finish_read_variable_with_minibuffer_normalizes_default_and_interns_result() {
    crate::test_utils::init_test_tracing();
    let result = finish_read_variable_with_minibuffer(
        &[Value::string("Variable: "), Value::symbol("fill-column")],
        |minibuffer_args| {
            assert_eq!(
                minibuffer_args,
                &[
                    Value::string("Variable: "),
                    Value::NIL,
                    Value::NIL,
                    Value::NIL,
                    Value::NIL,
                    Value::string("fill-column"),
                ]
            );
            Ok(Value::string("tab-width"))
        },
    )
    .unwrap();
    assert_eq!(result, Value::symbol("tab-width"));
}

#[test]
fn finish_read_command_and_variable_substitute_default_on_empty_input() {
    crate::test_utils::init_test_tracing();
    let cmd_from_sym = finish_read_command_with_minibuffer(
        &[Value::string("Command: "), Value::symbol("forward-char")],
        |_| Ok(Value::string("")),
    )
    .unwrap();
    assert_eq!(cmd_from_sym, Value::symbol("forward-char"));

    let cmd_from_list = finish_read_command_with_minibuffer(
        &[
            Value::string("Command: "),
            Value::list(vec![
                Value::string("forward-char"),
                Value::string("backward-char"),
            ]),
        ],
        |_| Ok(Value::string("")),
    )
    .unwrap();
    assert_eq!(cmd_from_list, Value::symbol("forward-char"));

    let cmd_nil_default =
        finish_read_command_with_minibuffer(&[Value::string("Command: "), Value::NIL], |_| {
            Ok(Value::string(""))
        })
        .unwrap();
    assert_eq!(cmd_nil_default, Value::symbol(""));

    let var_from_sym = finish_read_variable_with_minibuffer(
        &[Value::string("Variable: "), Value::symbol("fill-column")],
        |_| Ok(Value::string("")),
    )
    .unwrap();
    assert_eq!(var_from_sym, Value::symbol("fill-column"));
}

#[test]
fn prefix_match_basic() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("apple"), ls("application"), ls("banana"), ls("apply")];
    let result = prefix_match(&ls("app"), &candidates);
    assert_eq!(result.len(), 3);
    assert!(result.contains(&ls("apple")));
    assert!(result.contains(&ls("application")));
    assert!(result.contains(&ls("apply")));
}

#[test]
fn prefix_match_case_insensitive() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("Apple"), ls("APPLY"), ls("banana")];
    let result = prefix_match(&ls("app"), &candidates);
    assert_eq!(result.len(), 2);
}

#[test]
fn prefix_match_empty_input() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("a"), ls("b"), ls("c")];
    let result = prefix_match(&ls(""), &candidates);
    assert_eq!(result.len(), 3);
}

#[test]
fn prefix_match_no_matches() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("apple"), ls("banana")];
    let result = prefix_match(&ls("zz"), &candidates);
    assert!(result.is_empty());
}

#[test]
fn substring_match_basic() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("foobar"), ls("bazfoo"), ls("hello"), ls("food")];
    let result = substring_match(&ls("foo"), &candidates);
    assert_eq!(result.len(), 3);
    assert!(result.contains(&ls("foobar")));
    assert!(result.contains(&ls("bazfoo")));
    assert!(result.contains(&ls("food")));
}

#[test]
fn flex_match_basic() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![
        ls("find-file"),
        ls("flycheck"),
        ls("first-foo"),
        ls("hello"),
    ];
    // "ff" should match strings where 'f' appears twice in order.
    let result = flex_match(&ls("ff"), &candidates);
    assert!(result.contains(&ls("find-file")));
    assert!(result.contains(&ls("first-foo")));
    assert!(!result.contains(&ls("hello")));
}

#[test]
fn flex_match_all_chars_in_order() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("abcdef"), ls("axbycz"), ls("zzz")];
    let result = flex_match(&ls("abc"), &candidates);
    assert_eq!(result.len(), 2);
    assert!(result.contains(&ls("abcdef")));
    assert!(result.contains(&ls("axbycz")));
}

#[test]
fn flex_match_case_insensitive() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("FindFile")];
    let result = flex_match(&ls("ff"), &candidates);
    assert_eq!(result.len(), 1);
}

#[test]
fn basic_match_case_sensitive() {
    crate::test_utils::init_test_tracing();
    let candidates = vec![ls("Apple"), ls("apple"), ls("application")];
    let result = basic_match(&ls("app"), &candidates);
    assert_eq!(result.len(), 2);
    assert!(result.contains(&ls("apple")));
    assert!(result.contains(&ls("application")));
    assert!(!result.contains(&ls("Apple")));
}

// -- Common prefix --------------------------------------------------------

#[test]
fn common_prefix_empty() {
    crate::test_utils::init_test_tracing();
    assert!(compute_common_prefix(&[]).is_none());
}

#[test]
fn common_prefix_single() {
    crate::test_utils::init_test_tracing();
    let strings = vec![ls("hello")];
    assert_eq!(compute_common_prefix(&strings), Some(ls("hello")));
}

#[test]
fn common_prefix_multiple() {
    crate::test_utils::init_test_tracing();
    let strings = vec![ls("application"), ls("apple"), ls("apply")];
    assert_eq!(compute_common_prefix(&strings), Some(ls("appl")));
}

#[test]
fn common_prefix_no_overlap() {
    crate::test_utils::init_test_tracing();
    let strings = vec![ls("abc"), ls("xyz")];
    assert_eq!(compute_common_prefix(&strings), Some(ls("")));
}

#[test]
fn common_prefix_identical() {
    crate::test_utils::init_test_tracing();
    let strings = vec![ls("test"), ls("test")];
    assert_eq!(compute_common_prefix(&strings), Some(ls("test")));
}

// -- History navigation ---------------------------------------------------

#[test]
fn history_navigation() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.add_to_history(intern("test-history"), "first", 100);
    mgr.add_to_history(intern("test-history"), "second", 100);
    mgr.add_to_history(intern("test-history"), "third", 100);

    // Enter minibuffer with history.
    mgr.read_from_minibuffer(
        PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
        "prompt: ",
        None,
        Some(intern("test-history")),
    )
    .unwrap();

    // Go back in history: should get "third" (most recent).
    let prev = mgr.history_previous();
    assert_eq!(prev, Some(ls("third")));

    // Go back again: "second".
    let prev = mgr.history_previous();
    assert_eq!(prev, Some(ls("second")));

    // Go forward: back to "third".
    let next = mgr.history_next();
    assert_eq!(next, Some(ls("third")));

    // Go forward again: back to original input (empty string).
    let next = mgr.history_next();
    assert_eq!(next, Some(ls("")));

    // Go forward past the start: None.
    let next = mgr.history_next();
    assert_eq!(next, None);

    // Clean up.
    mgr.exit_minibuffer();
}

#[test]
fn history_dedup() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.add_to_history(intern("h"), "same", 100);
    mgr.add_to_history(intern("h"), "same", 100);
    mgr.add_to_history(intern("h"), "same", 100);
    assert_eq!(mgr.history_for_test().get(intern("h")).len(), 1);

    mgr.add_to_history(intern("h"), "different", 100);
    assert_eq!(mgr.history_for_test().get(intern("h")).len(), 2);
    assert_eq!(
        crate::emacs_core::emacs_char::to_utf8_lossy(
            mgr.history_for_test().get(intern("h"))[0].as_bytes()
        )
        .as_str(),
        "different"
    );
    assert_eq!(
        crate::emacs_core::emacs_char::to_utf8_lossy(
            mgr.history_for_test().get(intern("h"))[1].as_bytes()
        )
        .as_str(),
        "same"
    );
}

// -- Recursive minibuffer depth -------------------------------------------

#[test]
fn recursive_depth() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    assert_eq!(mgr.depth(), 0);
    assert!(!mgr.is_active());

    mgr.read_from_minibuffer(
        PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
        "1: ",
        None,
        None,
    )
    .unwrap();
    assert_eq!(mgr.depth(), 1);
    assert!(mgr.is_active());

    mgr.read_from_minibuffer(
        PooledMinibuffer::for_test(MinibufferDepth::new(2), BufferId(2)),
        "2: ",
        None,
        None,
    )
    .unwrap();
    assert_eq!(mgr.depth(), 2);

    mgr.exit_minibuffer();
    assert_eq!(mgr.depth(), 1);

    mgr.exit_minibuffer();
    assert_eq!(mgr.depth(), 0);
    assert!(!mgr.is_active());
}

#[test]
fn exit_recursive_edit_rejects_top_level_command_loop_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.command_loop_mut().recursive_depth = 1;

    let result = builtin_exit_recursive_edit(&mut eval, vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(crate::emacs_core::error::FlowRef::Signal(sig))
            if sig.symbol_name() == "user-error"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn abort_recursive_edit_rejects_top_level_command_loop_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.command_loop_mut().recursive_depth = 1;

    let result = builtin_abort_recursive_edit(&mut eval, vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(crate::emacs_core::error::FlowRef::Signal(sig))
            if sig.symbol_name() == "user-error"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn recursive_disabled() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();

    mgr.read_from_minibuffer(
        PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
        "1: ",
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        mgr.prepare_entry(RecursiveMinibufferPolicy::Reject)
            .expect_err("nested entry should be rejected"),
        MinibufferEntryRejection::RecursiveDisabled
    );
}

// -- Minibuffer enter/exit lifecycle --------------------------------------

#[test]
fn enter_exit_lifecycle() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();

    {
        let state = mgr
            .read_from_minibuffer(
                PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
                "Enter: ",
                Some("init"),
                None,
            )
            .unwrap();
        assert_eq!(
            state.prompt,
            crate::heap_types::LispString::from_utf8("Enter: ")
        );
        assert_eq!(
            crate::emacs_core::emacs_char::to_utf8_lossy(state.content.as_bytes()),
            "init"
        );
        assert!(state.active);
        assert_eq!(state.depth().get(), 1);
    }

    // Modify content
    {
        let state = mgr.current_mut().unwrap();
        state.content = super::super::builtins::plain_str_to_lisp_string("modified", true);
    }

    let result = mgr.exit_minibuffer();
    assert_eq!(result, Some(ls("modified")));
    assert_eq!(mgr.depth(), 0);
}

#[test]
fn exit_with_default() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    {
        let state = mgr
            .read_from_minibuffer(
                PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
                "Enter: ",
                None,
                None,
            )
            .unwrap();
        state.default_value = Some(crate::heap_types::LispString::from_utf8("fallback"));
        // Content is empty, so default should be used.
    }
    let result = mgr.exit_minibuffer();
    assert_eq!(result, Some(ls("fallback")));
}

#[test]
fn abort_minibuffer_clears_state() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.read_from_minibuffer(
        PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
        "Enter: ",
        None,
        None,
    )
    .unwrap();
    assert_eq!(mgr.depth(), 1);
    mgr.abort_minibuffer();
    assert_eq!(mgr.depth(), 0);
    assert!(!mgr.is_active());
}

#[test]
fn exit_empty_stack() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    assert_eq!(mgr.exit_minibuffer(), None);
}

// -- MinibufferManager completion -----------------------------------------

#[test]
fn try_complete_with_table() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    {
        let state = mgr
            .read_from_minibuffer(
                PooledMinibuffer::for_test(MinibufferDepth::new(1), BufferId(1)),
                "M-x ",
                Some("find"),
                None,
            )
            .unwrap();
        state.completion_table = Some(CompletionTable::List(vec![
            ls("find-file"),
            ls("find-file-other-window"),
            ls("find-tag"),
            ls("forward-char"),
        ]));
    }
    let state = mgr.current().unwrap();
    let result = mgr.try_complete(state);
    assert_eq!(result.matches.len(), 3); // find-file, find-file-other-window, find-tag
    assert_eq!(result.common_prefix, Some(ls("find-")));
    mgr.exit_minibuffer();
}

#[test]
fn test_completion_exact_match() {
    crate::test_utils::init_test_tracing();
    let mgr = MinibufferManager::new();
    let table = CompletionTable::List(vec![ls("apple"), ls("banana"), ls("cherry")]);
    assert!(mgr.test_completion(&ls("apple"), &table));
    assert!(mgr.test_completion(&ls("banana"), &table));
    assert!(!mgr.test_completion(&ls("app"), &table));
    assert!(!mgr.test_completion(&ls("APPLE"), &table));
}

#[test]
fn try_completion_string_result() {
    crate::test_utils::init_test_tracing();
    let mgr = MinibufferManager::new();
    let table = CompletionTable::List(vec![ls("application"), ls("apple"), ls("apply")]);
    let result = mgr.try_completion_string(&ls("app"), &table);
    assert_eq!(result, Some(ls("appl")));
}

#[test]
fn all_completions_empty() {
    crate::test_utils::init_test_tracing();
    let mgr = MinibufferManager::new();
    let table = CompletionTable::List(vec![ls("foo"), ls("bar")]);
    let result = mgr.all_completions(&ls("zzz"), &table);
    assert!(result.is_empty());
}

// -- Completion with different styles -------------------------------------

#[test]
fn completion_style_substring() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.set_completion_style(CompletionStyle::Substring);
    let table = CompletionTable::List(vec![ls("find-file"), ls("describe-file"), ls("file-name")]);
    let result = mgr.all_completions(&ls("file"), &table);
    assert_eq!(result.len(), 3); // All contain "file"
}

#[test]
fn completion_style_flex() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.set_completion_style(CompletionStyle::Flex);
    let table = CompletionTable::List(vec![ls("find-file"), ls("forward-char"), ls("flycheck")]);
    // "ff" should flex-match "find-file" and "flycheck" (f...f? no, flycheck has no second f)
    // Actually: "find-file" has f...f, "flycheck" has f but only one f total.
    let result = mgr.all_completions(&ls("ff"), &table);
    assert!(result.contains(&ls("find-file")));
    // "flycheck" has only one 'f', so "ff" won't match it.
    assert!(!result.contains(&ls("flycheck")));
}

#[test]
fn completion_style_basic_case_sensitive() {
    crate::test_utils::init_test_tracing();
    let mut mgr = MinibufferManager::new();
    mgr.set_completion_style(CompletionStyle::Basic);
    let table = CompletionTable::List(vec![ls("Apple"), ls("apple"), ls("application")]);
    let result = mgr.all_completions(&ls("app"), &table);
    assert_eq!(result.len(), 2);
    assert!(result.contains(&ls("apple")));
    assert!(result.contains(&ls("application")));
}

// -- Alist completion table -----------------------------------------------

#[test]
fn alist_completion() {
    crate::test_utils::init_test_tracing();
    let mgr = MinibufferManager::new();
    let table = CompletionTable::Alist(vec![
        (ls("alpha"), Value::fixnum(1)),
        (ls("beta"), Value::fixnum(2)),
        (ls("alphabetical"), Value::fixnum(3)),
    ]);
    let result = mgr.all_completions(&ls("alph"), &table);
    assert_eq!(result.len(), 2);
}

#[test]
fn builtin_try_completion_unique_exact() {
    crate::test_utils::init_test_tracing();
    // Exact unique match should return t.
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("unique"), Value::string("other")]);
    let result = builtin_try_completion(&mut eval, vec![Value::string("unique"), coll]).unwrap();
    assert!(result.is_t());
}

#[test]
fn builtin_try_completion_common_prefix() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("application"), Value::string("apple")]);
    let result = builtin_try_completion(&mut eval, vec![Value::string("app"), coll]).unwrap();
    assert!(result.as_utf8_str().unwrap() == "appl");
}

#[test]
fn builtin_try_completion_ignore_case_matches_gnu_bestmatch_case() {
    crate::test_utils::init_test_tracing();
    // Faithful to GNU `Ftry_completion` (src/minibuf.c): with
    // completion-ignore-case the returned value carries the case pattern of
    // the candidate GNU selects as `bestmatch', not simply the first match.
    let mut eval = crate::test_utils::new_context();
    eval.assign("completion-ignore-case", Value::T);

    // (try-completion "A" '("abc" "ABC" "abd")) => "AB"  (GNU oracle).
    let coll = Value::list(vec![
        Value::string("abc"),
        Value::string("ABC"),
        Value::string("abd"),
    ]);
    let result = builtin_try_completion(&mut eval, vec![Value::string("A"), coll]).unwrap();
    assert_eq!(result.as_utf8_str().unwrap(), "AB");

    // coll = '("Alpha" "ALPHA" "alpha" "Beta").
    let coll = || {
        Value::list(vec![
            Value::string("Alpha"),
            Value::string("ALPHA"),
            Value::string("alpha"),
            Value::string("Beta"),
        ])
    };
    // (try-completion "a" coll) => "alpha"  (exact-case match preferred).
    let r = builtin_try_completion(&mut eval, vec![Value::string("a"), coll()]).unwrap();
    assert_eq!(r.as_utf8_str().unwrap(), "alpha");
    // (try-completion "A" coll) => "Alpha".
    let r = builtin_try_completion(&mut eval, vec![Value::string("A"), coll()]).unwrap();
    assert_eq!(r.as_utf8_str().unwrap(), "Alpha");

    // (try-completion "FOO" '("foobar" "FOOBAR")) => "FOOBAR".
    let coll = Value::list(vec![Value::string("foobar"), Value::string("FOOBAR")]);
    let r = builtin_try_completion(&mut eval, vec![Value::string("FOO"), coll]).unwrap();
    assert_eq!(r.as_utf8_str().unwrap(), "FOOBAR");
}

#[test]
fn builtin_try_completion_ignore_case_all_completions_lengths() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.assign("completion-ignore-case", Value::T);
    let coll = || {
        Value::list(vec![
            Value::string("Alpha"),
            Value::string("ALPHA"),
            Value::string("alpha"),
            Value::string("Beta"),
        ])
    };
    let a = builtin_all_completions(&mut eval, vec![Value::string("a"), coll()]).unwrap();
    let upper_a = builtin_all_completions(&mut eval, vec![Value::string("A"), coll()]).unwrap();
    assert_eq!(crate::emacs_core::value::list_to_vec(&a).unwrap().len(), 3);
    assert_eq!(
        crate::emacs_core::value::list_to_vec(&upper_a)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn builtin_try_completion_no_match() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("foo"), Value::string("bar")]);
    let result = builtin_try_completion(&mut eval, vec![Value::string("zzz"), coll]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn builtin_try_completion_handles_raw_unibyte_candidates_without_panicking() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let raw = Value::heap_string(crate::heap_types::LispString::from_unibyte(vec![0xFF]));
    let coll = Value::list(vec![raw]);
    let result = builtin_try_completion(&mut eval, vec![Value::string(""), coll]);
    assert!(result.is_ok(), "try-completion should return a Lisp result");
}

#[test]
fn builtin_try_completion_accepts_gnu_obarray_objects() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let obarray = Value::obarray(3);
    let buckets = vec![
        Value::NIL,
        Value::list(vec![Value::symbol("neo-obarray-beta")]),
        Value::list(vec![Value::symbol("neo-obarray-alpha")]),
    ];
    assert!(crate::emacs_core::builtins::symbols::replace_obarray_buckets(obarray, buckets));

    let result = builtin_try_completion(&mut eval, vec![Value::string("neo-obarray-"), obarray])
        .expect("try-completion should accept GNU obarray objects");
    assert_eq!(result.as_utf8_str().unwrap(), "neo-obarray-");
}

#[test]
fn builtin_try_completion_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("a")]);
    let result = builtin_try_completion(
        &mut eval,
        vec![Value::string(""), coll, Value::NIL, Value::NIL],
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
fn builtin_all_completions_returns_list() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![
        Value::string("apple"),
        Value::string("application"),
        Value::string("banana"),
    ]);
    let result = builtin_all_completions(&mut eval, vec![Value::string("app"), coll]).unwrap();
    let items = super::super::value::list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 2);
}

#[test]
fn builtin_all_completions_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("a")]);
    let result = builtin_all_completions(
        &mut eval,
        vec![Value::string(""), coll, Value::NIL, Value::NIL],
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
fn builtin_test_completion_match() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("alpha"), Value::string("beta")]);
    let result = builtin_test_completion(&mut eval, vec![Value::string("alpha"), coll]).unwrap();
    assert!(result.is_t());
}

#[test]
fn builtin_test_completion_no_match() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("alpha"), Value::string("beta")]);
    let result = builtin_test_completion(&mut eval, vec![Value::string("alp"), coll]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn builtin_test_completion_rejects_more_than_three_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let coll = Value::list(vec![Value::string("a")]);
    let result = builtin_test_completion(
        &mut eval,
        vec![Value::string(""), coll, Value::NIL, Value::NIL],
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
fn builtin_try_completion_returns_raw_unibyte_common_prefix() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let input = Value::heap_string(LispString::from_unibyte(vec![0xFF]));
    let coll = Value::list(vec![
        Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A'])),
        Value::heap_string(LispString::from_unibyte(vec![0xFF, b'B'])),
    ]);
    let result = builtin_try_completion(&mut eval, vec![input, coll]).unwrap();
    let string = result
        .as_lisp_string()
        .expect("raw completion result string");
    assert_eq!(
        crate::emacs_core::builtins::lisp_string_char_codes(string),
        vec![0xFF]
    );
}

#[test]
fn builtin_all_completions_preserves_raw_unibyte_candidates() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let input = Value::heap_string(LispString::from_unibyte(vec![0xFF]));
    let coll = Value::list(vec![
        Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A'])),
        Value::heap_string(LispString::from_unibyte(vec![0xFF, b'B'])),
        Value::heap_string(LispString::from_unibyte(vec![0xFE, b'C'])),
    ]);
    let result = builtin_all_completions(&mut eval, vec![input, coll]).unwrap();
    let items = crate::emacs_core::value::list_to_vec(&result).expect("completion list");
    assert_eq!(items.len(), 2);
    assert_eq!(
        crate::emacs_core::builtins::lisp_string_char_codes(
            items[0].as_lisp_string().expect("first raw completion")
        ),
        vec![0xFF, b'A' as u32]
    );
    assert_eq!(
        crate::emacs_core::builtins::lisp_string_char_codes(
            items[1].as_lisp_string().expect("second raw completion")
        ),
        vec![0xFF, b'B' as u32]
    );
}

#[test]
fn builtin_all_completions_honors_raw_unibyte_completion_regexps() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::heap_string(LispString::from_unibyte(vec![
            0xFF,
        ]))]),
    );
    let coll = Value::list(vec![
        Value::heap_string(LispString::from_unibyte(vec![0xFF])),
        Value::heap_string(LispString::from_unibyte(vec![0xFE])),
    ]);
    let result = builtin_all_completions(&mut eval, vec![Value::string(""), coll]).unwrap();
    let items = crate::emacs_core::value::list_to_vec(&result).expect("filtered completion list");
    assert_eq!(items.len(), 1);
    assert_eq!(
        crate::emacs_core::builtins::lisp_string_char_codes(
            items[0]
                .as_lisp_string()
                .expect("raw regexp-matched completion")
        ),
        vec![0xFF]
    );
}

#[test]
fn builtin_all_completions_completion_regexps_fold_when_completion_ignore_case() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut()
        .set_symbol_value("completion-ignore-case", Value::T);
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("con")]),
    );
    let coll = Value::list(vec![
        Value::string("CONCAP"),
        Value::string("config"),
        Value::string("custom"),
    ]);

    let result = builtin_all_completions(&mut eval, vec![Value::string(""), coll]).unwrap();
    let items = crate::emacs_core::value::list_to_vec(&result).expect("filtered completion list");
    let names: Vec<&str> = items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert_eq!(names, vec!["CONCAP", "config"]);
}

#[test]
fn builtin_all_completions_signals_invalid_completion_regexp() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("[")]),
    );
    let coll = Value::list(vec![Value::string("alpha")]);

    let err = builtin_all_completions(&mut eval, vec![Value::string(""), coll])
        .expect_err("invalid completion regexp should signal");
    let err = err.into_kind();
    let crate::emacs_core::error::FlowKind::Signal(signal) = err else {
        panic!("expected invalid-regexp signal, got {err:?}");
    };
    assert_eq!(
        crate::emacs_core::intern::resolve_sym(signal.symbol),
        "invalid-regexp"
    );
}

#[test]
fn builtin_minibuffer_depth_returns_zero() {
    crate::test_utils::init_test_tracing();
    let result = builtin_minibuffer_depth(vec![]).unwrap();
    assert!(result.is_fixnum());
}

#[test]
fn builtin_minibufferp_returns_nil() {
    crate::test_utils::init_test_tracing();
    let result = builtin_minibufferp(vec![]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn eval_minibuffer_runtime_state_tracks_active_prompt_and_contents() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let minibuf_id = eval.edit.buffers.create_buffer(" *Minibuf-1*");
    crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
        &mut eval.buffer_manager_view_mut(),
        minibuf_id,
        &crate::heap_types::LispString::from_utf8("Prompt: "),
        Some(&crate::heap_types::LispString::from_utf8("value")),
        crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
    );
    eval.edit.buffers.set_current(minibuf_id);
    let pooled_minibuffer = eval.edit.buffers.install_minibuffer_for_test(
        neovm_edit::buffer::MinibufferDepth::new(eval.minibuffers().depth() + 1),
        minibuf_id,
    );
    eval.minibuffers_mut()
        .read_from_minibuffer(pooled_minibuffer, "Prompt: ", Some("value"), None)
        .expect("enter minibuffer");

    assert_eq!(
        builtin_minibuffer_prompt_ctx(&mut eval, vec![]).unwrap(),
        Value::heap_string(crate::heap_types::LispString::from_utf8("Prompt: "))
    );
    assert_eq!(
        builtin_minibuffer_contents_ctx(&mut eval, vec![])
            .unwrap()
            .as_utf8_str(),
        Some("value")
    );
    assert_eq!(
        builtin_minibuffer_contents_no_properties_ctx(&mut eval, vec![])
            .unwrap()
            .as_utf8_str(),
        Some("value")
    );
    assert_eq!(
        builtin_minibuffer_depth_ctx(&mut eval, vec![]).unwrap(),
        Value::fixnum(1)
    );
    assert_eq!(
        builtin_minibufferp_ctx(&mut eval, vec![]).unwrap(),
        Value::T
    );
    assert_eq!(
        builtin_minibufferp_ctx(&mut eval, vec![Value::NIL, Value::T]).unwrap(),
        Value::T
    );
    // GNU's `abort-minibuffers` does not throw `exit` itself (that is
    // `abort-recursive-edit`, meaning a plain `quit`).  It delegates to the
    // Lisp `minibuffer-quit-recursive-edit`, which is undefined in this bare
    // harness -- so the void-function signal names the delegation target.
    assert!(matches!(
        builtin_abort_minibuffers_ctx(&mut eval, vec![]),
        Err(flow) if format!("{flow:?}").contains("minibuffer-quit-recursive-edit")
    ));
}

#[test]
fn eval_minibuffer_runtime_state_preserves_raw_unibyte_prompt_and_contents() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let minibuf_id = eval.edit.buffers.create_buffer(" *Minibuf-raw*");
    let raw_prompt = crate::heap_types::LispString::from_unibyte(vec![0xFF, b':', b' ']);
    crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
        &mut eval.buffer_manager_view_mut(),
        minibuf_id,
        &raw_prompt,
        Some(&crate::heap_types::LispString::from_utf8("value")),
        crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
    );
    eval.edit.buffers.set_current(minibuf_id);
    let pooled_minibuffer = eval.edit.buffers.install_minibuffer_for_test(
        neovm_edit::buffer::MinibufferDepth::new(eval.minibuffers().depth() + 1),
        minibuf_id,
    );
    eval.minibuffers_mut()
        .read_from_minibuffer_lisp(
            pooled_minibuffer,
            &raw_prompt,
            Some(&crate::heap_types::LispString::from_utf8("value")),
            None,
        )
        .expect("enter raw minibuffer");

    let prompt = builtin_minibuffer_prompt_ctx(&mut eval, vec![]).unwrap();
    assert_eq!(prompt.as_lisp_string().expect("prompt string"), &raw_prompt);

    let contents = builtin_minibuffer_contents_ctx(&mut eval, vec![]).unwrap();
    assert_eq!(contents.as_utf8_str(), Some("value"));
}

#[test]
fn install_minibuffer_buffer_text_applies_gnu_prompt_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let minibuf_id = eval.edit.buffers.create_buffer(" *Minibuf-props*");
    let prompt_end = crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
        &mut eval.buffer_manager_view_mut(),
        minibuf_id,
        &crate::heap_types::LispString::from_utf8("Prompt: "),
        Some(&crate::heap_types::LispString::from_utf8("value")),
        crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
    );
    let buf = eval
        .edit
        .buffers
        .get(minibuf_id)
        .expect("minibuffer buffer");

    assert_eq!(
        prompt_end,
        crate::buffer::EmacsBytePos::new("Prompt: ".len())
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(
            crate::buffer::EmacsBytePos::new(0),
            Value::symbol("field")
        ),
        Some(Value::T)
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(
            crate::buffer::EmacsBytePos::new(0),
            Value::symbol("front-sticky")
        ),
        Some(Value::T)
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(
            crate::buffer::EmacsBytePos::new(0),
            Value::symbol("rear-nonsticky")
        ),
        Some(Value::T)
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(
            crate::buffer::EmacsBytePos::new(0),
            Value::symbol("read-only")
        ),
        Some(Value::T)
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(
            crate::buffer::EmacsBytePos::new(0),
            Value::symbol("face")
        ),
        None
    );
    assert_eq!(
        buf.text_props_get_property_at_emacs_byte_pos(prompt_end, Value::symbol("read-only")),
        None
    );
}

#[test]
fn builtin_minibuffer_prompt_end_falls_back_to_point_min_without_prompt_field() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let minibuf_id = eval.edit.buffers.create_buffer(" *Minibuf-1*");
    {
        let prompt_end = crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
            &mut eval.buffer_manager_view_mut(),
            minibuf_id,
            &crate::heap_types::LispString::from_utf8("Prompt: "),
            Some(&crate::heap_types::LispString::from_utf8("vm-mini")),
            crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
        );
        let buf = eval
            .edit
            .buffers
            .get_mut(minibuf_id)
            .expect("minibuffer buffer");
        let _ = buf.text_props_remove_property_in_emacs_byte_range(
            crate::buffer::EmacsByteRange::new(crate::buffer::EmacsBytePos::new(0), prompt_end),
            Value::symbol("field"),
        );
    }
    eval.edit.buffers.set_current(minibuf_id);
    let pooled_minibuffer = eval.edit.buffers.install_minibuffer_for_test(
        neovm_edit::buffer::MinibufferDepth::new(eval.minibuffers().depth() + 1),
        minibuf_id,
    );
    eval.minibuffers_mut()
        .read_from_minibuffer(pooled_minibuffer, "Prompt: ", Some("vm-mini"), None)
        .expect("enter minibuffer");

    assert_eq!(
        builtin_minibuffer_prompt_end_ctx(&mut eval, vec![]).unwrap(),
        Value::fixnum(1)
    );
    assert_eq!(
        builtin_minibuffer_contents_ctx(&mut eval, vec![])
            .unwrap()
            .as_utf8_str(),
        Some("Prompt: vm-mini")
    );
}

#[test]
fn install_minibuffer_buffer_text_reuses_existing_buffer_via_buffer_edit_pipeline() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let minibuf_id = eval.edit.buffers.create_buffer(" *Minibuf-reinstall*");

    let first_prompt_end = crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
        &mut eval.buffer_manager_view_mut(),
        minibuf_id,
        &crate::heap_types::LispString::from_utf8("Prompt: "),
        Some(&crate::heap_types::LispString::from_utf8("stale")),
        crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
    );
    assert_eq!(
        first_prompt_end,
        crate::buffer::EmacsBytePos::new("Prompt: ".len())
    );
    assert_eq!(
        eval.edit
            .buffers
            .get(minibuf_id)
            .expect("minibuffer buffer")
            .point_emacs_byte_pos()
            .get(),
        "Prompt: stale".len()
    );

    let second_prompt_end = crate::emacs_core::minibuffer::install_minibuffer_buffer_text(
        &mut eval.buffer_manager_view_mut(),
        minibuf_id,
        &crate::heap_types::LispString::from_utf8("Switch to buffer: "),
        Some(&crate::heap_types::LispString::from_utf8("*Messages*")),
        crate::emacs_core::minibuffer::default_minibuffer_prompt_properties(),
    );

    assert_eq!(
        second_prompt_end,
        crate::buffer::EmacsBytePos::new("Switch to buffer: ".len())
    );
    let buf = eval
        .edit
        .buffers
        .get(minibuf_id)
        .expect("minibuffer buffer");
    assert_eq!(buf.buffer_string(), "Switch to buffer: *Messages*");
    assert_eq!(
        buf.point_emacs_byte_pos().get(),
        "Switch to buffer: *Messages*".len()
    );
}

#[test]
fn builtin_minibufferp_accepts_string_and_second_arg() {
    crate::test_utils::init_test_tracing();
    let result = builtin_minibufferp(vec![Value::string("x"), Value::NIL]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn builtin_minibufferp_rejects_non_buffer_like_values() {
    crate::test_utils::init_test_tracing();
    let result = builtin_minibufferp(vec![Value::fixnum(1)]);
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
fn builtin_minibufferp_rejects_more_than_two_args() {
    crate::test_utils::init_test_tracing();
    let result = builtin_minibufferp(vec![Value::NIL, Value::NIL, Value::NIL]);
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
fn builtin_recursive_edit_returns_nil() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_recursive_edit(&mut eval, vec![]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn builtin_recursive_edit_rejects_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_recursive_edit(&mut eval, vec![Value::NIL]);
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
fn builtin_top_level_throws_top_level_tag() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_top_level(&mut eval, vec![]);
    // top-level now throws 'top-level to exit all recursive edits
    // (mirrors GNU Emacs keyboard.c:1187 Ftop_level).
    assert!(matches!(
        result.kinded_ref(),
        Err(FlowRef::Throw(ref thrown))
            if thrown.tag.is_bare_symbol_named("top-level") && thrown.value.is_nil()
    ));
}

#[test]
fn builtin_top_level_rejects_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_top_level(&mut eval, vec![Value::NIL]);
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
fn builtin_exit_recursive_edit_signals_user_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_exit_recursive_edit(&mut eval, vec![]);
    // Not in a recursive edit → user-error
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "user-error"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn builtin_exit_recursive_edit_rejects_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_exit_recursive_edit(&mut eval, vec![Value::NIL]);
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
fn builtin_minibuffer_contents_returns_current_buffer_text() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("scratch buffer")
        .insert("probe");
    let result = builtin_minibuffer_contents_ctx(&mut eval, vec![]).unwrap();
    assert!(result.as_utf8_str().unwrap() == "probe");
}

#[test]
fn builtin_minibuffer_contents_respects_narrowing_in_current_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("scratch buffer");
        buf.insert("012345");
        buf.narrow_to_emacs_byte_range(crate::buffer::EmacsByteRange::from_usize(1, 4));
    }

    let contents = builtin_minibuffer_contents_ctx(&mut eval, vec![]).unwrap();
    assert_eq!(contents.as_utf8_str(), Some("123"));
    let plain = builtin_minibuffer_contents_no_properties_ctx(&mut eval, vec![]).unwrap();
    assert_eq!(plain.as_utf8_str(), Some("123"));
}

#[test]
fn builtin_minibuffer_contents_no_properties_drops_properties_from_current_buffer_text() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("scratch buffer");
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("scratch buffer")
        .insert("probe");
    eval.edit
        .buffers
        .put_buffer_text_property_in_emacs_byte_range(
            buffer_id,
            crate::buffer::EmacsByteRange::from_usize(0, 5),
            Value::symbol("face"),
            Value::symbol("bold"),
        )
        .expect("put buffer text property");

    let rich = builtin_minibuffer_contents_ctx(&mut eval, vec![]).unwrap();
    assert!(
        crate::emacs_core::value::get_string_text_properties_table_for_value(rich).is_some(),
        "minibuffer-contents should retain the buffer's properties"
    );
    let result = builtin_minibuffer_contents_no_properties_ctx(&mut eval, vec![]).unwrap();
    assert!(result.as_utf8_str().unwrap() == "probe");
    assert!(
        crate::emacs_core::value::get_string_text_properties_table_for_value(result).is_none(),
        "minibuffer-contents-no-properties should return an interval-free string"
    );
}

#[test]
fn builtin_minibuffer_contents_no_properties_rejects_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_minibuffer_contents_no_properties_ctx(&mut eval, vec![Value::NIL]);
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
fn builtin_exit_minibuffer_throws_exit_tag() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_exit_minibuffer(&mut eval, vec![]);
    assert!(matches!(
        result.kinded_ref(),
        Err(FlowRef::Throw(ref thrown))
            if thrown.tag.is_bare_symbol_named("exit") && thrown.value.is_nil()
    ));
}

#[test]
fn builtin_abort_minibuffers_signals_not_in_minibuffer_error() {
    crate::test_utils::init_test_tracing();
    let result = builtin_abort_minibuffers(vec![]);
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig))
            if sig.symbol_name() == "error"
                && matches!(sig.data.as_slice(), [val] if val.as_utf8_str().map(|s| s == "Not in a minibuffer").unwrap_or(false))
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn builtin_abort_minibuffers_rejects_args() {
    crate::test_utils::init_test_tracing();
    let result = builtin_abort_minibuffers(vec![Value::NIL]);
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
fn builtin_abort_recursive_edit_signals_user_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_abort_recursive_edit(&mut eval, vec![]);
    // Not in a recursive edit → user-error
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "user-error"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn builtin_abort_recursive_edit_rejects_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_abort_recursive_edit(&mut eval, vec![Value::NIL]);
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
fn builtin_read_buffer_signals_end_of_file() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_buffer(
        &mut eval,
        vec![Value::string("Buffer: "), Value::string("*scratch*")],
    );
    assert!(if matches!(
        result.kinded_ref(),
        Err(FlowRef::Signal(sig)) if sig.symbol_name() == "end-of-file"
    ) {
        drop(result);
        true
    } else {
        false
    });
}

#[test]
fn builtin_read_buffer_rejects_more_than_four_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_buffer(
        &mut eval,
        vec![
            Value::string("Buffer: "),
            Value::NIL,
            Value::NIL,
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
fn builtin_read_command_rejects_more_than_two_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_command(
        &mut eval,
        vec![Value::string("Command: "), Value::NIL, Value::NIL],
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
fn builtin_read_variable_rejects_more_than_two_args() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = builtin_read_variable(
        &mut eval,
        vec![Value::string("Variable: "), Value::NIL, Value::NIL],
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

// -- value_to_string_list -------------------------------------------------

#[test]
fn value_to_string_list_from_list() {
    crate::test_utils::init_test_tracing();
    let list = Value::list(vec![
        Value::string("foo"),
        Value::string("bar"),
        Value::string("baz"),
    ]);
    let result = value_to_string_list(&list);
    assert_eq!(result, vec!["foo", "bar", "baz"]);
}

#[test]
fn value_to_string_list_from_alist() {
    crate::test_utils::init_test_tracing();
    let alist = Value::list(vec![
        Value::cons(Value::string("key1"), Value::fixnum(1)),
        Value::cons(Value::string("key2"), Value::fixnum(2)),
    ]);
    let result = value_to_string_list(&alist);
    assert_eq!(result, vec!["key1", "key2"]);
}

#[test]
fn value_to_string_list_from_nil() {
    crate::test_utils::init_test_tracing();
    let result = value_to_string_list(&Value::NIL);
    assert!(result.is_empty());
}

#[test]
fn value_to_string_list_from_vector() {
    crate::test_utils::init_test_tracing();
    let vec = Value::vector(vec![Value::string("a"), Value::string("b")]);
    let result = value_to_string_list(&vec);
    assert_eq!(result, vec!["a", "b"]);
}

/// GNU `Fall_completions` converts symbol candidates with `Fsymbol_name`
/// (`src/minibuf.c`), so completion observes the exact mutable Lisp string
/// stored in the symbol rather than the immutable atom used for identity.
#[test]
fn symbol_completion_observes_the_lisp_visible_mutated_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval
        .eval_str(
            r##"(let* ((symbol (make-symbol "foo"))
         (name (symbol-name symbol))
         (global-name (copy-sequence "global-completion-name-probe"))
         (global-symbol (intern global-name)))
    (aset name 0 ?b)
    (aset global-name 0 ?X)
    (format "%S"
            (list (all-completions "b" (list symbol))
                  (try-completion "b" (list symbol))
                  (test-completion "boo" (list symbol))
                  (all-completions "f" (list symbol))
                  (all-completions "Xlobal-completion-name-probe"
                                   obarray))))"##,
        )
        .expect("mutable symbol-name completion program");

    assert_eq!(
        result.as_utf8_str(),
        Some("((\"boo\") \"boo\" t nil (\"Xlobal-completion-name-probe\"))")
    );
}

/// GNU `Fall_completions` conses the exact `Fsymbol_name` object into its
/// result.  Bootstrap/Rust-created symbols start from immutable name atoms in
/// Neomacs, but their first Lisp-visible completion must materialize and retain
/// one object rather than cloning the atom for every TAB.
#[test]
fn atom_backed_completion_returns_the_symbols_materialized_name_object() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut()
        .intern_member("atom-backed-completion-name-identity-probe");

    let result = eval
        .eval_str(
            r##"(let ((matches
                    (all-completions
                     "atom-backed-completion-name-identity-probe" obarray)))
                (eq (car matches)
                    (symbol-name 'atom-backed-completion-name-identity-probe)))"##,
        )
        .expect("atom-backed completion identity probe");

    assert_eq!(result, Value::T);
}

/// GNU `Fall_completions` (`src/minibuf.c`) advances one `obarray_iter_t`
/// entry at a time and constructs only the surviving completion result.  The
/// Neomacs ownership boundary needs one rooted candidate collection because a
/// Lisp predicate may run GC, but it must not first materialize parallel
/// full-obarray symbol and name collections.
#[test]
fn global_obarray_completion_has_no_pre_candidate_staging_collections() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();

    neovm_eval::test_support::authority::reset_global_obarray_symbol_value_materializations();
    eval.eval_str(r##"(all-completions "global-obarray-stage-probe" obarray)"##)
        .expect("global obarray completion");

    assert_eq!(
        crate::emacs_core::builtins::symbols::global_obarray_symbol_value_materializations(),
        0,
        "global obarray completion must stream cached ids and visible names directly into the rooted candidate set"
    );
}

/// GNU keeps these hot completion controls in predeclared
/// `completion_ignore_case` / `Vcompletion_regexp_list` C state. Reading them
/// for every TAB must use their cached symbol identities rather than returning
/// to the global string interner.
#[test]
fn completion_state_reads_use_predeclared_symbols() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.obarray_mut()
        .set_symbol_value("completion-ignore-case", Value::T);
    eval.obarray_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("neo")]),
    );

    assert!(completion_ignore_case(eval.variables(), &eval.edit.buffers));
    assert_eq!(
        completion_regexp_lisp_list(eval.variables(), &eval.edit.buffers),
        vec![LispString::from_unibyte(b"neo".to_vec())]
    );

    crate::emacs_core::intern::reset_intern_calls();
    assert!(completion_ignore_case(eval.variables(), &eval.edit.buffers));
    assert_eq!(
        completion_regexp_lisp_list(eval.variables(), &eval.edit.buffers),
        vec![LispString::from_unibyte(b"neo".to_vec())]
    );
    assert_eq!(
        crate::emacs_core::intern::intern_calls(),
        0,
        "completion state reads must use GNU-shaped predeclared identities"
    );
}

/// GNU's empty-prefix M-x scan walks predeclared symbol identities and function
/// cells; after initialization it does not return to the string interner for
/// each candidate.  Keep that invariant at the whole `all-completions` entry
/// point so a name-based helper cannot hide below `commandp` again.
#[test]
fn repeated_mx_completion_does_not_intern_during_candidate_scan() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let obarray = eval
        .obarray()
        .symbol_value_copied("obarray")
        .expect("global obarray proxy");
    let args = vec![
        Value::string(""),
        obarray,
        Value::from_sym_id(crate::emacs_core::interactive::CommandpSymbol::id()),
    ];

    let _ = builtin_all_completions(&mut eval, args.clone()).expect("warm M-x completion");
    crate::emacs_core::intern::reset_intern_calls();
    let _ = builtin_all_completions(&mut eval, args).expect("steady-state M-x completion");

    assert_eq!(
        crate::emacs_core::intern::intern_calls(),
        0,
        "steady-state M-x candidate scanning must use symbol identities; interned {:?}",
        crate::emacs_core::intern::intern_call_names()
    );
}

/// GNU `Ftry_completion` / `Fall_completions` compare the predicate with the
/// predeclared `Qcommandp` and call `Fcommandp` directly.  This is observable,
/// not merely an optimization: rebinding the symbol's function cell does not
/// replace the primitive predicate used for an obarray completion.  In
/// contrast, `Ftest_completion` has no such special case and must keep ordinary
/// Lisp function dispatch.  GNU 31 returns `(nil nil t)` for this probe.
#[test]
fn obarray_completion_uses_gnu_commandp_primitive_dispatch() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let result = eval
        .eval_str(
            r##"(let ((old (symbol-function 'commandp))
         (table (obarray-make)))
    (intern "not-a-command" table)
    (unwind-protect
        (progn
          (fset 'commandp (lambda (_) t))
          (list (try-completion "" table 'commandp)
                (all-completions "" table 'commandp)
                (test-completion "not-a-command" table 'commandp)))
      (fset 'commandp old)))"##,
        )
        .expect("commandp completion dispatch");

    assert_eq!(
        result,
        Value::list(vec![Value::NIL, Value::NIL, Value::T]),
        "only GNU's scanning completion primitives bypass commandp's rebound function cell"
    );
}

/// Task #26: GNU filters completion candidates against
/// `completion-regexp-list` through `fast_string_match_internal`
/// (`src/minibuf.c:1592` `match_regexps`, `Ftry_completion`), which arms
/// `re_match_object` = the candidate string and
/// `RE_SETUP_SYNTAX_TABLE_FOR_OBJECT` (`src/syntax.c:277`):
/// `SETUP_BUFFER_SYNTAX_TABLE` makes `\sw` classify by the CURRENT BUFFER's
/// syntax table, buffer-local table included. Measured GNU 31 (buffer-local
/// copy of the standard table, `?z` made whitespace): all-completions →
/// ("abc"), try-completion → "abc", test-completion "zzz" → nil.
#[test]
fn completion_regexp_list_reads_current_buffer_syntax_table() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    eval.eval_str("(set-syntax-table (copy-syntax-table (standard-syntax-table)))")
        .expect("set-syntax-table");
    eval.eval_str("(modify-syntax-entry ?z \" \")")
        .expect("modify-syntax-entry");
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("\\`\\sw+\\'")]),
    );

    let coll = Value::list(vec![Value::string("abc"), Value::string("zzz")]);
    let all = builtin_all_completions(&mut eval, vec![Value::string(""), coll]).unwrap();
    let names: Vec<String> = crate::emacs_core::value::list_to_vec(&all)
        .expect("completion list")
        .iter()
        .map(|v| v.as_utf8_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["abc"],
        "all-completions: \\sw must classify by the buffer's syntax table"
    );

    let coll = Value::list(vec![Value::string("abc"), Value::string("zzz")]);
    let tried = builtin_try_completion(&mut eval, vec![Value::string(""), coll]).unwrap();
    assert_eq!(
        tried.as_utf8_str(),
        Some("abc"),
        "try-completion must filter zzz through the buffer's syntax table"
    );

    let coll = Value::list(vec![Value::string("abc"), Value::string("zzz")]);
    let tested = builtin_test_completion(&mut eval, vec![Value::string("zzz"), coll]).unwrap();
    assert!(
        tested.is_nil(),
        "test-completion: zzz is not \\sw+ under the buffer table"
    );
}

/// Task #26: the candidate string's own `syntax-table` text properties apply
/// under `parse-sexp-lookup-properties`, exactly as for the Lisp-visible
/// `string-match` — GNU's `re_match_object` is the candidate string itself.
/// Measured GNU 31: gate off → 2 survivors, gate on → 1 ("abc"; class 6 =
/// expression prefix is not `\sw`).
#[test]
fn completion_regexp_list_reads_candidate_syntax_table_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let out = eval
        .eval_str(
            r#"(let ((cand (copy-sequence "zzz"))
      (completion-regexp-list '("\\`\\sw+\\'")))
  (put-text-property 0 3 'syntax-table '(6) cand)
  (format "%S"
          (list (length (all-completions "" (list cand "abc")))
                (length (let ((parse-sexp-lookup-properties t))
                          (all-completions "" (list cand "abc")))))))"#,
        )
        .expect("propertized completion program");
    assert_eq!(
        out.as_utf8_str(),
        Some("(2 1)"),
        "candidate syntax-table properties must be honored only under parse-sexp-lookup-properties"
    );
}

/// `test-completion` answers a hash-table collection with one direct lookup
/// where GNU does (`hash_find`, src/minibuf.c), walking the table only when
/// that misses. These pin the semantics the shortcut must not change.
///
/// Two rows carry the weight. `ALPHA` under `completion-ignore-case` is the
/// FALLBACK: the direct lookup misses and the walk still has to find the
/// differently cased key. And a predicate rejecting a DIRECT hit must answer
/// nil rather than resume scanning -- GNU commits to the key it found
/// (`goto found_matching_key`) and lets the predicate decide.
///
/// A `define-hash-table-test` table is included because its hash is a Lisp
/// function the direct lookup cannot call, so it must take the walk.
///
/// Expectations measured under GNU Emacs 31.1 (`tmp/rr/tc-oracle.el`).
#[test]
fn test_completion_answers_a_hash_table_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(let ((ht (make-hash-table :test 'equal))
                (sym (make-hash-table :test 'equal))
                (usr nil))
             (puthash "Alpha" 1 ht) (puthash "beta" 2 ht) (puthash "gamma" 3 ht)
             (puthash 'delta 4 sym) (puthash "eps" 5 sym)
             (define-hash-table-test 'tc-user
               (lambda (a b) (equal a b)) (lambda (k) (sxhash-equal k)))
             (setq usr (make-hash-table :test 'tc-user))
             (puthash "zeta" 6 usr)
             (list
              (test-completion "beta" ht)
              (test-completion "nope" ht)
              (let ((completion-ignore-case t)) (test-completion "ALPHA" ht))
              (let ((completion-ignore-case nil)) (test-completion "ALPHA" ht))
              (test-completion "beta" ht (lambda (k v) (= v 2)))
              (test-completion "beta" ht (lambda (k v) (= v 99)))
              (test-completion "delta" sym)
              (test-completion "eps" sym)
              (test-completion "zeta" usr)
              (let ((completion-regexp-list '("^b")))   (test-completion "beta" ht))
              (let ((completion-regexp-list '("^zzz"))) (test-completion "beta" ht))
              ;; A user test STRICTER than equal. GNU's fallback walk compares
              ;; keys with `compare-strings', NOT the table's own test, so an
              ;; equal-but-not-eq string still answers t.
              (progn
                (define-hash-table-test 'tc-eq (lambda (a b) (eq a b)) (lambda (_k) 0))
                (let* ((stored "zeta") (h (make-hash-table :test 'tc-eq)))
                  (puthash stored 6 h)
                  (list (test-completion stored h)
                        (test-completion (copy-sequence "zeta") h)
                        (test-completion "nope" h))))))"#,
    );
    assert_eq!(result, "OK (t nil t nil t nil t t t t nil (t t nil))");
}

/// `test-completion` over an obarray, pinned to GNU 31.1.
///
/// The direct `oblookup` shortcut must not change a single answer here: the
/// case-insensitive rows are the ones that still owe a walk, and the
/// predicate/regexp rows pin that a HIT is committed to rather than silently
/// upgraded to a match.
#[test]
fn test_completion_answers_an_obarray_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(list
             (test-completion "forward-char" obarray)
             (test-completion "no-such-symbol-xyzzy" obarray)
             (let ((completion-ignore-case t))   (test-completion "FORWARD-CHAR" obarray))
             (let ((completion-ignore-case nil)) (test-completion "FORWARD-CHAR" obarray))
             (test-completion "forward-char" obarray #'commandp)
             (test-completion "forward-char" obarray (lambda (_s) nil))
             (let ((completion-regexp-list '("^forward-c"))) (test-completion "forward-char" obarray))
             (let ((completion-regexp-list '("^zzz")))       (test-completion "forward-char" obarray))
             ;; Interned but never assigned: membership is the whole question.
             (progn (intern "tc-obarray-probe-unbound")
                    (test-completion "tc-obarray-probe-unbound" obarray))
             (let ((ob (obarray-make)))
               (intern "Alpha" ob) (intern "beta" ob)
               (list (test-completion "beta" ob)
                     (test-completion "nope" ob)
                     (let ((completion-ignore-case t))   (test-completion "ALPHA" ob))
                     (let ((completion-ignore-case nil)) (test-completion "ALPHA" ob))
                     (test-completion "beta" ob (lambda (s) (equal (symbol-name s) "beta")))
                     (test-completion "beta" ob (lambda (_s) nil))
                     (let ((completion-regexp-list '("^b"))) (test-completion "beta" ob))
                     (let ((completion-regexp-list '("^z"))) (test-completion "beta" ob)))))"#,
    );
    assert_eq!(
        result,
        "OK (t nil t nil t nil t nil t (t nil t nil t nil t nil))"
    );
}

#[test]
fn completion_primitives_observe_a_let_bound_buffer_local_case_policy() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(with-temp-buffer
              (setq-local completion-ignore-case nil)
              (let ((completion-ignore-case t)
                    (table '("*Messages*")))
                (list completion-ignore-case
                      (try-completion "*mes" table)
                      (all-completions "*mes" table)
                      (test-completion "*messages*" table)
                      (let ((completion-regexp-list '("mes")))
                        (all-completions "" table)))))"#,
    );
    assert_eq!(
        result,
        r#"OK (t "*Messages*" ("*Messages*") t ("*Messages*"))"#
    );
}

#[test]
fn completion_primitives_observe_buffer_local_regexp_filters() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(let ((completion-regexp-list '("Beta")))
              (with-temp-buffer
                (setq-local completion-regexp-list '("Alpha"))
                (let ((table '("Alpha" "Beta")))
                  (list (try-completion "" table)
                        (all-completions "" table)
                        (test-completion "Alpha" table)
                        (test-completion "Beta" table)))))"#,
    );
    assert_eq!(result, r#"OK ("Alpha" ("Alpha") t nil)"#);
}

/// GNU `barf_if_interaction_inhibited` (src/minibuf.c) runs first in `read-from-minibuffer` and in
/// `read-char`, `read-event` and `read-char-exclusive` (src/keyboard.c), so with
/// `inhibit-interaction` non-nil they signal `inhibited-interaction` without data, in batch mode
/// too. GNU `syms_of_data` makes it a plain `error`. This is GNU's test-inhibit-interaction.
#[test]
fn inhibit_interaction_stops_reads_before_they_read_input() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(let ((inhibit-interaction t))
  (list
   (get 'inhibited-interaction 'error-conditions)
   (get 'inhibited-interaction 'error-message)
   (mapcar (lambda (read)
             (condition-case err (progn (funcall read) 'no-error)
               (error err)))
           (list (lambda () (read-from-minibuffer "foo: "))
                 (lambda () (read-string "foo: "))
                 (lambda () (read-no-blanks-input "foo: "))
                 (lambda ()
                   (let ((completing-read-function nil))
                     (completing-read "foo: " '("a"))))
                 (lambda () (yes-or-no-p "Foo?"))
                 (lambda () (y-or-n-p "Foo?"))
                 #'read-char #'read-event #'read-char-exclusive))
   (condition-case nil (read-from-minibuffer "foo: ")
     (inhibited-interaction 'inhibit)
     (error nil))))"#,
    );
    assert_eq!(
        result,
        concat!(
            "OK ((inhibited-interaction error) \"User interaction while inhibited\"",
            " ((inhibited-interaction) (inhibited-interaction) (inhibited-interaction)",
            " (inhibited-interaction) (inhibited-interaction) (inhibited-interaction)",
            " (inhibited-interaction) (inhibited-interaction) (inhibited-interaction)) inhibit)"
        )
    );
}

/// With input coming from the command loop (here a keyboard macro), the readers that don't go
/// through `read-from-minibuffer`'s own check still stop before reading, as in GNU, where they
/// all reach `read_minibuf` through `Fread_from_minibuffer`.
#[test]
fn inhibit_interaction_stops_command_loop_minibuffer_reads() {
    crate::test_utils::init_test_tracing();
    let mut ev = crate::test_utils::new_context();
    ev.eval_str("(setq inhibit-interaction t)")
        .expect("set inhibit-interaction");
    ev.begin_executing_kbd_macro_runtime(vec![Value::char('a'), Value::char('\r')]);
    let result = ev
        .eval_str(
            r#"(mapcar (lambda (read) (condition-case err (funcall read) (error err)))
                (list (lambda () (read-string "foo: "))
                      (lambda ()
                        (let ((completing-read-function nil))
                          (completing-read "foo: " '("a"))))
                      (lambda () (yes-or-no-p "Foo?"))))"#,
        )
        .expect("eval reads");
    assert_eq!(
        crate::emacs_core::print::print_value(&result),
        "((inhibited-interaction) (inhibited-interaction) (inhibited-interaction))"
    );
}

/// Enter a depth-1 session on the pool's buffer at LEVEL.
fn enter_depth_one_at(
    eval: &mut crate::emacs_core::eval::Context,
    level: CommandLoopLevel,
) -> BufferId {
    let minibuffer = eval
        .edit
        .buffers
        .acquire_minibuffer(MinibufferDepth::new(1))
        .minibuffer();
    let permit = eval
        .minibuffers()
        .prepare_entry(RecursiveMinibufferPolicy::Allow)
        .expect("entry permit");
    eval.minibuffers_mut().enter_with_permit(
        permit,
        minibuffer,
        level,
        &LispString::from_utf8("Prompt: "),
        None,
        None,
    );
    minibuffer.buffer()
}

fn innermost_command_loop_p(
    eval: &mut crate::emacs_core::eval::Context,
    buffer: BufferId,
) -> Value {
    builtin_minibuffer_innermost_command_loop_p_ctx(eval, vec![Value::make_buffer(buffer)]).unwrap()
}

/// GNU `Fminibuffer_innermost_command_loop_p` (`src/minibuf.c:444-450`):
/// the buffer's active depth, found by identity, and the command-loop level
/// recorded when that depth was entered (`Vcommand_loop_level_list`).
#[test]
fn innermost_command_loop_p_finds_the_session_by_identity() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let level = eval.command_loop_level();
    let buffer = enter_depth_one_at(&mut eval, level);
    assert_eq!(innermost_command_loop_p(&mut eval, buffer), Value::T);
    eval.edit
        .buffers
        .rename_buffer(buffer, Value::string("renamed-minibuffer"))
        .expect("rename");
    assert_eq!(
        innermost_command_loop_p(&mut eval, buffer),
        Value::T,
        "the session is found by identity, not by name"
    );
    let lookalike = eval.edit.buffers.create_buffer(" *Minibuf-1*");
    assert_eq!(innermost_command_loop_p(&mut eval, lookalike), Value::NIL);
}

#[test]
fn innermost_command_loop_p_compares_the_level_recorded_at_entry() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let outer = CommandLoopLevel::new(eval.command_loop_level().get() + 1);
    let buffer = enter_depth_one_at(&mut eval, outer);
    assert_eq!(
        innermost_command_loop_p(&mut eval, buffer),
        Value::NIL,
        "a session entered at another command-loop level is not innermost"
    );
}
