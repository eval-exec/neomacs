use super::freshness_tests::eval_with_json_parser;
use super::*;
use neovm_value::error::FlowKind;

/// Shared rooted JSON parser/root fixture for GC-stress-safe treesit tests.
/// Roots `parser` and `root` in `eval`'s `eval_temp_roots` (leaving `specpdl`
/// depth untouched) so they stay live across `eval.eval_str(...)` calls under
/// `NEOVM_GC_STRESS=1`.
fn rooted_json_parser_and_root(text: &str) -> (super::super::eval::Context, Value, Value) {
    let (mut eval, parser) = eval_with_json_parser(text);
    let parser = root_val(&mut eval, parser);
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root");
    let root = root_val(&mut eval, root);
    (eval, parser, root)
}

fn root_val(eval: &mut super::super::eval::Context, value: Value) -> Value {
    if value.is_heap_object() {
        eval.push_eval_temp_root(value);
    }
    value
}

fn json_opening_bracket_node(eval: &mut super::super::eval::Context, parser: Value) -> Value {
    let root =
        builtin_treesit_parser_root_node(eval, &[parser]).expect("root node for json parser");
    let array = builtin_treesit_node_child(eval, &[root, Value::fixnum(0)]).expect("array node");
    builtin_treesit_node_child(eval, &[array, Value::fixnum(0)]).expect("opening bracket node")
}

fn expect_signal(result: EvalResult, symbol: &str) -> Box<neovm_value::error::SignalData> {
    match result.expect_err("expected signal").into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), symbol);
            sig
        }
        other => panic!("expected {symbol} signal, got {other:?}"),
    }
}

fn captured_texts(
    eval: &mut super::super::eval::Context,
    parser: Value,
    query: Value,
) -> Vec<String> {
    let captures =
        builtin_treesit_query_capture(eval, &[parser, query]).expect("tree-sitter query captures");
    neovm_value::value::list_to_vec(&captures)
        .expect("capture list")
        .into_iter()
        .map(|capture| {
            let node_value = capture.cons_cdr();
            let node = ensure_current_node(eval, "test", node_value).expect("current node");
            let source =
                query_predicate_parser_source(eval, node.parser_id).expect("parser source");
            let raw = unsafe { tree_sitter::Node::from_raw(node.raw) };
            let text = source
                .slice(raw.start_byte(), raw.end_byte())
                .expect("captured node text");
            String::from_utf8_lossy(text.as_bytes()).into_owned()
        })
        .collect()
}

fn string_capture_query(predicate: Value) -> Value {
    Value::list(vec![Value::list(vec![
        Value::list(vec![Value::symbol("string")]),
        Value::symbol("@item"),
        predicate,
    ])])
}

#[test]
fn treesit_node_property_domain_matches_gnu_symbols() {
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("named"),
        Some(TreesitNodeProperty::Named)
    );
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("missing"),
        Some(TreesitNodeProperty::Missing)
    );
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("extra"),
        Some(TreesitNodeProperty::Extra)
    );
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("outdated"),
        Some(TreesitNodeProperty::Outdated)
    );
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("has-error"),
        Some(TreesitNodeProperty::HasError)
    );
    assert_eq!(
        TreesitNodeProperty::from_symbol_name("live"),
        Some(TreesitNodeProperty::Live)
    );
    assert_eq!(TreesitNodeProperty::from_symbol_name("anonymous"), None);
    assert_eq!(TreesitNodeProperty::HasError.name(), "has-error");
}

#[test]
fn treesit_query_compile_malformed_query_signals_query_error() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    let language_sym = Value::symbol("json")
        .as_bare_symbol_id()
        .expect("json symbol");
    eval.treesit.cache_loaded_language(
        language_sym,
        runtime::LoadedLanguage::from_loaded_parts(
            Language::new(tree_sitter_json::LANGUAGE),
            None,
            None,
        ),
    );

    let signal = expect_signal(
        builtin_treesit_query_compile(
            &mut eval,
            &[Value::symbol("json"), Value::string(")"), Value::T],
        ),
        "treesit-query-error",
    );
    assert_eq!(signal.symbol_name(), "treesit-query-error");
}

#[test]
fn treesit_query_compile_accepts_emacs_match_predicate_argument_order() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    let language_sym = Value::symbol("json")
        .as_bare_symbol_id()
        .expect("json symbol");
    eval.treesit.cache_loaded_language(
        language_sym,
        runtime::LoadedLanguage::from_loaded_parts(
            Language::new(tree_sitter_json::LANGUAGE),
            None,
            None,
        ),
    );
    let query = Value::list(vec![Value::list(vec![
        Value::list(vec![Value::symbol("string")]),
        Value::symbol("@doc"),
        Value::list(vec![
            Value::keyword(":match"),
            Value::string("\\`doc"),
            Value::symbol("@doc"),
        ]),
    ])]);

    let compiled =
        builtin_treesit_query_compile(&mut eval, &[Value::symbol("json"), query, Value::T]);

    assert!(
        compiled.is_ok(),
        "GNU accepts regexp-first `:match` predicates: {compiled:?}"
    );
}

#[test]
fn treesit_query_capture_filters_regex_first_match_with_emacs_regexp() {
    let (mut eval, parser) = eval_with_json_parser(r#"["doc", "other"]"#);
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":match"),
        Value::string("\\`\\\"doc"),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""doc""#]);
}

#[test]
fn treesit_query_match_is_case_sensitive_even_when_case_fold_search_is_true() {
    let (mut eval, parser) = eval_with_json_parser(r#"["DOC", "doc"]"#);
    eval.eval_str("(setq case-fold-search t)")
        .expect("enable case folding");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":match"),
        Value::string("doc"),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""doc""#]);
}

#[test]
fn treesit_query_match_uses_parser_buffer_point_for_at_point_anchor() {
    let (mut eval, parser) = eval_with_json_parser(r#"["doc"]"#);
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .goto_buffer_emacs_byte_pos(buffer_id, neovm_edit::buffer::EmacsBytePos::new(1));
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":match"),
        Value::string("\\="),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""doc""#]);
}

#[test]
fn treesit_query_capture_filters_equal_with_either_argument_kind() {
    let (mut eval, parser) = eval_with_json_parser(r#"["keep", "drop"]"#);
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":equal"),
        Value::string(r#""keep""#),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""keep""#]);
}

#[test]
fn treesit_query_capture_calls_emacs_predicate_with_captured_nodes() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first", "second"]"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-first-p (lambda (node) (= (treesit-node-start node) 2)))",
    )
    .expect("predicate function");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":pred"),
        Value::string("neomacs--treesit-first-p"),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""first""#]);
}

#[test]
fn treesit_query_predicate_runs_in_parser_buffer_and_restores_current_buffer() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-parser-buffer-p
           (lambda (node)
             (eq (current-buffer)
                 (treesit-parser-buffer (treesit-node-parser node)))))",
    )
    .expect("predicate function");
    let other_buffer = eval
        .edit
        .buffers
        .create_buffer(" *treesit-predicate-other*");
    eval.set_current_buffer_unrecorded(other_buffer)
        .expect("switch current buffer");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":pred"),
        Value::string("neomacs--treesit-parser-buffer-p"),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""first""#]);
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(other_buffer));
}

#[test]
fn treesit_query_predicate_restores_parser_buffer_after_callback_switches_away() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    let parser_buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("parser buffer");
    eval.edit.buffers.create_buffer(" *treesit-predicate-away*");
    eval.eval_str(
        "(defalias 'neomacs--treesit-switch-buffer-p
           (lambda (node) (set-buffer \" *treesit-predicate-away*\") t))",
    )
    .expect("predicate function");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":pred"),
        Value::string("neomacs--treesit-switch-buffer-p"),
        Value::symbol("@item"),
    ]));

    assert_eq!(captured_texts(&mut eval, parser, query), vec![r#""first""#]);
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(parser_buffer));
}

#[test]
fn treesit_query_predicate_receives_the_returned_capture_node() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-save-node-p
           (lambda (node)
             (setq neomacs--treesit-saved-node node)
             (garbage-collect)
             t))",
    )
    .expect("predicate function");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":pred"),
        Value::string("neomacs--treesit-save-node-p"),
        Value::symbol("@item"),
    ]));

    let captures =
        builtin_treesit_query_capture(&mut eval, &[parser, query]).expect("query captures");
    let returned_node =
        neovm_value::value::list_to_vec(&captures).expect("capture list")[0].cons_cdr();
    let saved_node = eval
        .eval_str("neomacs--treesit-saved-node")
        .expect("saved predicate node");
    assert_eq!(returned_node, saved_node);
}

fn reparse_predicate(eval: &mut super::super::eval::Context) -> Value {
    eval.eval_str(
        "(defalias 'neomacs--treesit-reparse-p \
           (lambda (node) \
             (insert \"x\") \
             (treesit-parser-root-node (treesit-node-parser node)) \
             nil))",
    )
    .expect("reparse predicate");
    Value::symbol("neomacs--treesit-reparse-p")
}

/// GNU `treesit_pred_with_guard` signals `treesit-buffer_changed` (data is
/// the predicate) when a function predicate reparses. Attested on Emacs 31.1
/// `a360712c9d` for `treesit-search-subtree`, `treesit-search-forward`, and
/// `treesit-induce-sparse-tree`.
#[test]
fn treesit_search_subtree_predicate_that_reparses_signals_buffer_changed() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = reparse_predicate(&mut eval);
    let sig = expect_signal(
        builtin_treesit_search_subtree(&mut eval, &[root, pred]),
        "treesit-buffer_changed",
    );
    assert_eq!(sig.data, vec![pred]);
}

#[test]
fn treesit_search_forward_predicate_that_reparses_signals_buffer_changed() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let child = builtin_treesit_node_child(&mut eval, &[root, Value::fixnum(0)]).expect("child");
    let child = root_val(&mut eval, child);
    let pred = reparse_predicate(&mut eval);
    let sig = expect_signal(
        builtin_treesit_search_forward(&mut eval, &[child, pred]),
        "treesit-buffer_changed",
    );
    assert_eq!(sig.data, vec![pred]);
}

#[test]
fn treesit_induce_sparse_tree_predicate_that_reparses_signals_buffer_changed() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = reparse_predicate(&mut eval);
    let sig = expect_signal(
        builtin_treesit_induce_sparse_tree(&mut eval, &[root, pred]),
        "treesit-buffer_changed",
    );
    assert_eq!(sig.data, vec![pred]);
}

fn dotted_reparse_predicate(eval: &mut super::super::eval::Context) -> Value {
    eval.eval_str(
        "(defalias 'neomacs--treesit-dotted-reparse-p \
           (lambda (node) \
             (insert \"x\") \
             (treesit-parser-root-node (treesit-node-parser node)) \
             nil))",
    )
    .expect("dotted reparse predicate");
    eval.eval_str("(cons \"document\" 'neomacs--treesit-dotted-reparse-p)")
        .expect("dotted predicate")
}

/// GNU `treesit_traverse_match_predicate` calls a dotted `(string . function)`
/// predicate with `calln`, not `treesit_pred_with_guard`. Attested on Emacs
/// 31.1 `a360712c9d`: `treesit-search-subtree` returns nil and does not signal
/// when that function inserts and reparses.
#[test]
fn treesit_search_subtree_dotted_predicate_that_reparses_does_not_signal() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = dotted_reparse_predicate(&mut eval);
    let found = builtin_treesit_search_subtree(&mut eval, &[root, pred]).expect("no signal");
    assert!(found.is_nil());
    assert_eq!(
        eval.eval_str("(buffer-string)").expect("buffer text"),
        Value::string("{\"a\": 1}x")
    );
}

#[test]
fn treesit_search_subtree_string_predicate_returns_a_live_node() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root");
    let found = builtin_treesit_search_subtree(&mut eval, &[root, Value::string("number")])
        .expect("number node");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[found]).expect("node type"),
        Value::string("number")
    );
}

fn edit_only_nil_predicate(eval: &mut super::super::eval::Context) -> Value {
    eval.eval_str("(defalias 'neomacs--treesit-edit-only-p (lambda (_n) (insert \"x\") nil))")
        .expect("edit-only predicate");
    Value::symbol("neomacs--treesit-edit-only-p")
}

/// GNU `treesit_pred_with_guard` lets an edit through when it does not reparse
/// (`src/treesit.c:2232-2245`). Attested on Emacs 31.1 `a360712c9d`:
/// `(treesit-search-subtree root (lambda (_n) (insert "x") nil))` => nil.
#[test]
fn treesit_search_subtree_edit_only_predicate_returns_nil() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = edit_only_nil_predicate(&mut eval);
    let found = builtin_treesit_search_subtree(&mut eval, &[root, pred]).expect("no signal");
    assert!(found.is_nil());
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[root]).expect("root stays current"),
        Value::string("document")
    );
}

/// Attested: `(treesit-search-forward child (lambda (_n) (insert "x") nil))` => nil.
#[test]
fn treesit_search_forward_edit_only_predicate_returns_nil() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let child = builtin_treesit_node_child(&mut eval, &[root, Value::fixnum(0)]).expect("child");
    let child = root_val(&mut eval, child);
    let pred = edit_only_nil_predicate(&mut eval);
    let found = builtin_treesit_search_forward(&mut eval, &[child, pred]).expect("no signal");
    assert!(found.is_nil());
}

/// Attested: `(treesit-induce-sparse-tree root (lambda (_n) (insert "x") nil))` => nil.
#[test]
fn treesit_induce_sparse_tree_edit_only_predicate_returns_nil() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = edit_only_nil_predicate(&mut eval);
    let tree = builtin_treesit_induce_sparse_tree(&mut eval, &[root, pred]).expect("no signal");
    assert!(tree.is_nil());
}

/// Attested: `(treesit-induce-sparse-tree root "pair" (lambda (n) (insert "x") (treesit-node-type n)))`
/// => `(nil ("pair"))`.
#[test]
fn treesit_induce_sparse_tree_edit_only_process_fn_returns_pair() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-edit-type \
           (lambda (n) (insert \"x\") (treesit-node-type n)))",
    )
    .expect("process fn");
    let tree = builtin_treesit_induce_sparse_tree(
        &mut eval,
        &[
            root,
            Value::string("pair"),
            Value::symbol("neomacs--treesit-edit-type"),
        ],
    )
    .expect("no signal");
    assert!(tree.cons_car().is_nil());
    let pair = tree.cons_cdr().cons_car();
    assert_eq!(pair.cons_car(), Value::string("pair"));
    assert!(pair.cons_cdr().is_nil());
    assert!(tree.cons_cdr().cons_cdr().is_nil());
}

/// Attested: `(treesit-node-match-p root (lambda (_n) (insert "x") t))` => t.
#[test]
fn treesit_node_match_p_edit_only_predicate_returns_t() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    eval.eval_str("(defalias 'neomacs--treesit-edit-true-p (lambda (_n) (insert \"x\") t))")
        .expect("edit-only true predicate");
    let matched = builtin_treesit_node_match_p(
        &mut eval,
        &[root, Value::symbol("neomacs--treesit-edit-true-p")],
    )
    .expect("no signal");
    assert_eq!(matched, Value::T);
}

/// GNU walks the live tree here and is UB after the dotted reparse. Neomacs
/// must stay sound: the second arm runs on a clone and matches `"document"`.
#[test]
fn treesit_node_match_p_dotted_reparse_inside_or_stays_sound() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = eval
        .eval_str(
            "(progn \
               (defalias 'neomacs--treesit-or-reparse-p \
                 (lambda (node) \
                   (insert \"x\") \
                   (treesit-parser-root-node (treesit-node-parser node)) \
                   nil)) \
               (list 'or (cons \"document\" 'neomacs--treesit-or-reparse-p) \"document\"))",
        )
        .expect("or predicate");
    let matched = builtin_treesit_node_match_p(&mut eval, &[root, pred]).expect("no signal");
    assert_eq!(matched, Value::T);
}

/// Neomacs-only. GNU segfaults if a dotted predicate returns t after a reparse
/// (`ts_tree_delete` then `ts_language_symbol_name`). Neomacs path-remaps the
/// clone node onto the live tree. The returned node is the document root.
#[test]
fn treesit_search_subtree_dotted_reparse_returning_t_remaps_onto_live_tree() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let pred = eval
        .eval_str(
            "(progn \
               (defalias 'neomacs--treesit-dotted-reparse-t \
                 (lambda (node) \
                   (insert \"x\") \
                   (treesit-parser-root-node (treesit-node-parser node)) \
                   t)) \
               (cons \"document\" 'neomacs--treesit-dotted-reparse-t))",
        )
        .expect("dotted predicate");
    let found = builtin_treesit_search_subtree(&mut eval, &[root, pred]).expect("no signal");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[found]).expect("remapped node"),
        Value::string("document")
    );
}

fn order_log_entries(mut log: Value) -> Vec<(Value, Value)> {
    let mut entries = Vec::new();
    while log.is_cons() {
        let item = log.cons_car();
        entries.push((item.cons_car(), item.cons_cdr().cons_car()));
        log = log.cons_cdr();
    }
    entries
}

/// Attested on Emacs 31.1 `a360712c9d`: an edit outside a walk leaves the
/// node's positions stale and `outdated` nil. Row 7 of the e150 bounce.
/// `(2 8 nil 2 8 "pair")` after inserting three spaces at point-min.
#[test]
fn treesit_node_keeps_stale_positions_after_edit_outside_a_walk() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    let pair =
        builtin_treesit_search_subtree(&mut eval, &[root, Value::string("pair")]).expect("pair");
    let pair = root_val(&mut eval, pair);
    assert_eq!(
        builtin_treesit_node_start(&mut eval, &[pair]).expect("start"),
        Value::fixnum(2)
    );
    assert_eq!(
        builtin_treesit_node_end(&mut eval, &[pair]).expect("end"),
        Value::fixnum(8)
    );
    eval.eval_str("(progn (goto-char (point-min)) (insert \"   \"))")
        .expect("insert before the pair");
    assert!(
        builtin_treesit_node_check(&mut eval, &[pair, Value::symbol("outdated")])
            .expect("outdated")
            .is_nil()
    );
    assert_eq!(
        builtin_treesit_node_start(&mut eval, &[pair]).expect("stale start"),
        Value::fixnum(2)
    );
    assert_eq!(
        builtin_treesit_node_end(&mut eval, &[pair]).expect("stale end"),
        Value::fixnum(8)
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[pair]).expect("type"),
        Value::string("pair")
    );
}

/// Attested on Emacs 31.1 `a360712c9d`: a search result whose predicate only
/// edited is the pair at its pre-edit positions. Row 11 of the e150 bounce.
#[test]
fn treesit_search_subtree_edit_inside_walk_keeps_stale_pair_positions() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-insert-pair-p \
           (lambda (n) (insert \"x\") (equal (treesit-node-type n) \"pair\")))",
    )
    .expect("edit predicate");
    let found = builtin_treesit_search_subtree(
        &mut eval,
        &[root, Value::symbol("neomacs--treesit-insert-pair-p")],
    )
    .expect("no signal");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[found]).expect("type"),
        Value::string("pair")
    );
    assert_eq!(
        builtin_treesit_node_start(&mut eval, &[found]).expect("stale start"),
        Value::fixnum(2)
    );
    assert_eq!(
        builtin_treesit_node_end(&mut eval, &[found]).expect("stale end"),
        Value::fixnum(8)
    );
}

/// Attested on Emacs 31.1 `a360712c9d`: `treesit_build_sparse_tree` calls
/// `process_fn` before visiting children (`src/treesit.c:4941-4950`). Row 12.
#[test]
fn treesit_induce_sparse_tree_calls_process_fn_before_children() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    eval.eval_str(
        "(progn \
           (setq neomacs--treesit-order nil) \
           (defalias 'neomacs--treesit-order-pred \
             (lambda (n) \
               (setq neomacs--treesit-order \
                     (cons (list 'pred (treesit-node-type n)) neomacs--treesit-order)) \
               (member (treesit-node-type n) '(\"object\" \"pair\")))) \
           (defalias 'neomacs--treesit-order-proc \
             (lambda (n) \
               (setq neomacs--treesit-order \
                     (cons (list 'proc (treesit-node-type n)) neomacs--treesit-order)) \
               (treesit-node-type n))))",
    )
    .expect("order callbacks");
    builtin_treesit_induce_sparse_tree(
        &mut eval,
        &[
            root,
            Value::symbol("neomacs--treesit-order-pred"),
            Value::symbol("neomacs--treesit-order-proc"),
        ],
    )
    .expect("no signal");
    let entries = order_log_entries(
        eval.eval_str("(nreverse neomacs--treesit-order)")
            .expect("order log"),
    );
    let prefix: Vec<(Value, Value)> = entries.into_iter().take(6).collect();
    assert_eq!(
        prefix,
        vec![
            (Value::symbol("pred"), Value::string("document")),
            (Value::symbol("pred"), Value::string("object")),
            (Value::symbol("proc"), Value::string("object")),
            (Value::symbol("pred"), Value::string("{")),
            (Value::symbol("pred"), Value::string("pair")),
            (Value::symbol("proc"), Value::string("pair")),
        ]
    );
}

/// Attested on Emacs 31.1 `a360712c9d`: `treesit_build_sparse_tree` visits
/// children only when `limit > 0` (`src/treesit.c:4957`). A negative DEPTH
/// still matches ROOT and does not walk downward, so a document root and
/// `"pair"` return nil.
#[test]
fn treesit_induce_sparse_tree_negative_depth_returns_nil() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1, "b": 2}"#);
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root");
    let tree = builtin_treesit_induce_sparse_tree(
        &mut eval,
        &[root, Value::string("pair"), Value::NIL, Value::fixnum(-1)],
    )
    .expect("no signal");
    assert!(tree.is_nil(), "negative DEPTH must return nil, got {tree}");
}

/// Attested on Emacs 31.1 `a360712c9d`: `treesit-parser-set-included-ranges`
/// inside a search predicate leaves the matched node live and not outdated.
/// Row 13 of the e150 bounce. `("pair" nil)`.
#[test]
fn treesit_search_subtree_set_included_ranges_inside_predicate_stays_current() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    eval.eval_str(
        "(defalias 'neomacs--treesit-ranges-p \
           (lambda (n) \
             (narrow-to-region 2 (point-max)) \
             (treesit-parser-set-included-ranges (treesit-node-parser n) nil) \
             (equal (treesit-node-type n) \"pair\")))",
    )
    .expect("ranges predicate");
    let found = builtin_treesit_search_subtree(
        &mut eval,
        &[root, Value::symbol("neomacs--treesit-ranges-p")],
    )
    .expect("no signal");
    let found = root_val(&mut eval, found);
    eval.eval_str("(widen)").expect("widen");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[found]).expect("type"),
        Value::string("pair")
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[found, Value::symbol("outdated")])
            .expect("outdated")
            .is_nil()
    );
}

/// Attested on Emacs 31.1 `a360712c9d`: `("pair" nil)`.
///
/// Row 13b. The ranges slot changes, so `treesit-parser-set-included-ranges`
/// reaches `ts_tree_edit` while the walk clone is alive. Regression guard:
/// the closure is the single `edit_tree` and the plan-only sync.
#[test]
fn treesit_search_subtree_changed_included_ranges_inside_predicate_stays_current() {
    let (mut eval, parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    let ranges = eval
        .eval_str("(list (cons (point-min) (point-max)))")
        .expect("full-buffer ranges");
    builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]).expect("arm ranges");
    eval.eval_str(
        "(defalias 'neomacs--treesit-clear-ranges-p \
           (lambda (n) \
             (narrow-to-region 2 (point-max)) \
             (treesit-parser-set-included-ranges (treesit-node-parser n) nil) \
             (equal (treesit-node-type n) \"pair\")))",
    )
    .expect("ranges predicate");
    let found = builtin_treesit_search_subtree(
        &mut eval,
        &[root, Value::symbol("neomacs--treesit-clear-ranges-p")],
    )
    .expect("no signal");
    let found = root_val(&mut eval, found);
    eval.eval_str("(widen)").expect("widen");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[found]).expect("type"),
        Value::string("pair")
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[found, Value::symbol("outdated")])
            .expect("outdated")
            .is_nil()
    );
}

/// Attested on Emacs 31.1 `a360712c9d`: `("pair" 10 16 nil)`.
///
/// Row 15. The predicate saves each pair, then inserts two spaces at
/// point-min, and the search returns nil. The saved node is the second
/// pair, published before that in-walk edit. Reading it after the walk
/// drops the clone. The unit runtime has no `when`, so the body is `if`.
#[test]
fn treesit_search_subtree_saved_pair_keeps_stale_positions_after_point_min_insert() {
    let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": 1, "b": 2}"#);
    eval.eval_str(
        "(progn \
           (setq neomacs--treesit-saved nil) \
           (defalias 'neomacs--treesit-save-pair-p \
             (lambda (n) \
               (if (equal (treesit-node-type n) \"pair\") \
                   (progn \
                     (setq neomacs--treesit-saved n) \
                     (goto-char (point-min)) \
                     (insert \"  \"))) \
               nil)))",
    )
    .expect("save predicate");
    let found = builtin_treesit_search_subtree(
        &mut eval,
        &[root, Value::symbol("neomacs--treesit-save-pair-p")],
    )
    .expect("no signal");
    assert!(found.is_nil());
    let saved = eval.eval_str("neomacs--treesit-saved").expect("saved pair");
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[saved]).expect("type"),
        Value::string("pair")
    );
    assert_eq!(
        builtin_treesit_node_start(&mut eval, &[saved]).expect("stale start"),
        Value::fixnum(10)
    );
    assert_eq!(
        builtin_treesit_node_end(&mut eval, &[saved]).expect("stale end"),
        Value::fixnum(16)
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[saved, Value::symbol("outdated")])
            .expect("outdated")
            .is_nil()
    );
}

#[test]
fn treesit_query_predicate_rejects_parser_buffer_mutation() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    eval.eval_str("(defalias 'neomacs--treesit-mutating-p (lambda (node) (insert \"x\") t))")
        .expect("predicate function");
    let query = string_capture_query(Value::list(vec![
        Value::keyword(":pred"),
        Value::string("neomacs--treesit-mutating-p"),
        Value::symbol("@item"),
    ]));

    expect_signal(
        builtin_treesit_query_capture(&mut eval, &[parser, query]),
        "treesit-query-error",
    );
}

#[test]
fn treesit_query_capture_rejects_predicates_gnu_does_not_support() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    let query = Value::string(r#"(string) @item (#not-eq? @item "\"other\"")"#);

    expect_signal(
        builtin_treesit_query_capture(&mut eval, &[parser, query]),
        "treesit-query-error",
    );
}

#[test]
fn treesit_query_capture_empty_range_at_buffer_start_returns_no_matches() {
    let (mut eval, parser) = eval_with_json_parser(r#"["first"]"#);
    let query = Value::string("(string) @item");

    let captures = builtin_treesit_query_capture(
        &mut eval,
        &[parser, query, Value::fixnum(1), Value::fixnum(1)],
    )
    .expect("empty range query");

    assert!(captures.is_nil());
}

#[test]
fn treesit_predicate_domain_matches_gnu_symbols() {
    assert_eq!(
        TreesitBuiltinPredicate::from_symbol_value(
            Value::symbol("named"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        Some(TreesitBuiltinPredicate::Named)
    );
    assert_eq!(
        TreesitBuiltinPredicate::from_symbol_value(
            Value::symbol("anonymous"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        Some(TreesitBuiltinPredicate::Anonymous)
    );
    assert_eq!(
        TreesitBuiltinPredicate::from_symbol_value(
            Value::symbol("missing"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        None
    );
    assert_eq!(TreesitBuiltinPredicate::Anonymous.name(), "anonymous");

    assert_eq!(
        TreesitBooleanPredicate::from_symbol_value(
            Value::symbol("not"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        Some(TreesitBooleanPredicate::Not)
    );
    assert_eq!(
        TreesitBooleanPredicate::from_symbol_value(
            Value::symbol("or"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        Some(TreesitBooleanPredicate::Or)
    );
    assert_eq!(
        TreesitBooleanPredicate::from_symbol_value(
            Value::symbol("and"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        Some(TreesitBooleanPredicate::And)
    );
    assert_eq!(
        TreesitBooleanPredicate::from_symbol_value(
            Value::symbol("named"),
            neovm_value::tagged::SymbolMode::Bare
        ),
        None
    );
    assert_eq!(TreesitBooleanPredicate::And.name(), "and");
}

#[test]
fn treesit_node_match_resolves_a_single_thing_definition_from_gnu_alist_shape() {
    let (mut eval, parser) = eval_with_json_parser(r#"[\"first\"]"#);
    eval.eval_str("(setq treesit-thing-settings '((json (sentence \"array\"))))")
        .expect("single tree-sitter thing definition");
    let root =
        builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root node for json parser");
    let array =
        builtin_treesit_node_child(&mut eval, &[root, Value::fixnum(0)]).expect("array node");

    let matched =
        builtin_treesit_node_match_p(&mut eval, &[array, Value::symbol("sentence"), Value::NIL])
            .expect("defined thing predicate");

    assert_eq!(matched, Value::T);
}

#[test]
fn treesit_node_match_accepts_rx_bracket_character_class() {
    let (mut eval, parser) = eval_with_json_parser("[]");
    let opening_bracket = json_opening_bracket_node(&mut eval, parser);
    // GNU `rx` emits this valid Emacs regexp for `(rx (or "[" "("))`.
    // C mode uses the same bracket character-class form in its tree-sitter
    // thing settings (issue #176).
    let pattern = Value::string("[([]");

    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[opening_bracket])
            .expect("opening bracket node type"),
        Value::string("[")
    );
    assert_eq!(pattern.as_str_owned().as_deref(), Some("[([]"));
    assert_eq!(
        builtin_treesit_node_match_p(&mut eval, &[opening_bracket, pattern])
            .expect("Emacs regexp should match anonymous node type"),
        Value::T
    );
}

#[test]
fn treesit_node_match_dotted_predicate_accepts_rx_bracket_character_class() {
    let (mut eval, parser) = eval_with_json_parser("[]");
    let opening_bracket = json_opening_bracket_node(&mut eval, parser);
    let predicate = Value::cons(Value::string("[([]"), Value::symbol("identity"));

    assert_eq!(
        builtin_treesit_node_match_p(&mut eval, &[opening_bracket, predicate])
            .expect("Emacs regexp should gate the callable predicate"),
        Value::T
    );
}

#[test]
fn treesit_pattern_keyword_domain_matches_gnu_symbols() {
    assert_eq!(pattern_keyword_expansion(":anchor"), Some("."));
    assert_eq!(pattern_keyword_expansion(":?"), Some("?"));
    assert_eq!(pattern_keyword_expansion(":*"), Some("*"));
    assert_eq!(pattern_keyword_expansion(":+"), Some("+"));
    assert_eq!(pattern_keyword_expansion(":equal"), Some("#eq?"));
    assert_eq!(pattern_keyword_expansion(":eq?"), Some("#eq?"));
    assert_eq!(pattern_keyword_expansion(":match"), Some("#match?"));
    assert_eq!(pattern_keyword_expansion(":match?"), Some("#match?"));
    assert_eq!(pattern_keyword_expansion(":pred"), Some("#pred?"));
    assert_eq!(pattern_keyword_expansion(":pred?"), Some("#pred?"));
    assert_eq!(pattern_keyword_expansion(":capture"), None);

    assert_eq!(
        TreesitPatternKeyword::from_symbol_name(":match?"),
        Some(TreesitPatternKeyword::MatchQuestion)
    );
    assert_eq!(TreesitPatternKeyword::EqQuestion.name(), ":eq?");
}

/// GNU `Ftreesit_parser_set_included_ranges` returns before touching the
/// parser when `Fequal` says the new list matches the saved one
/// (`src/treesit.c:2737-2738`). A freshly built equal list is that case.
#[test]
fn treesit_parser_set_included_ranges_equal_list_does_not_reparse() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    reset_treesit_reparse_count();
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("parse");
    let ranges = Value::list(vec![Value::cons(Value::fixnum(1), Value::fixnum(3))]);
    builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]).expect("set");
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("reparse after ranges");
    let after_change = treesit_reparse_count();
    let fresh = Value::list(vec![Value::cons(Value::fixnum(1), Value::fixnum(3))]);
    assert!(
        !neovm_value::value::eq_value(&ranges, &fresh),
        "the second list is a different object"
    );
    builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, fresh]).expect("equal set");
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root after equal set");
    assert_eq!(
        treesit_reparse_count(),
        after_change,
        "an equal range list must not mark the parser for reparse"
    );
}

fn long_included_range_list(count: i64) -> Value {
    Value::list(
        (1..=count)
            .map(|start| Value::cons(Value::fixnum(start), Value::fixnum(start + 1)))
            .collect(),
    )
}

/// GNU `Fequal` walks a list spine in a loop, so length does not count as
/// nesting. `Value ==` returns false once that spine passes depth 200.
/// Attested oracle form `(equal <300 fresh conses> <300 fresh conses>)` is
/// `t` on Emacs 31.1. A fresh list of 250 ranges is the same shape.
#[test]
fn treesit_parser_set_included_ranges_long_equal_list_does_not_reparse() {
    let text = format!("\"{}\"", "x".repeat(260));
    let (mut eval, parser) = eval_with_json_parser(&text);
    reset_treesit_reparse_count();
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("parse");
    let ranges = long_included_range_list(250);
    builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]).expect("set");
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("reparse after ranges");
    let after_change = treesit_reparse_count();
    let fresh = long_included_range_list(250);
    assert!(
        !neovm_value::value::eq_value(&ranges, &fresh),
        "the second list is a different object"
    );
    builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, fresh]).expect("equal set");
    builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root after equal set");
    assert_eq!(
        treesit_reparse_count(),
        after_change,
        "250 equal ranges must not mark the parser for reparse"
    );
}

#[test]
fn treesit_parser_set_included_ranges_accepts_valid_fixnum_ranges() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let ranges = Value::list(vec![Value::cons(Value::fixnum(1), Value::fixnum(3))]);

    assert_eq!(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges])
            .expect("valid included ranges"),
        Value::NIL
    );
    assert_eq!(
        builtin_treesit_parser_included_ranges(&mut eval, &[parser]).expect("included ranges"),
        ranges
    );
}

/// GNU `CHECK_CONS` (`src/treesit.c:2734-2735`) runs before `Fequal` when
/// ranges is non-nil. A symbol signals `(wrong-type-argument consp X)`.
#[test]
fn treesit_parser_set_included_ranges_requires_proper_list() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let bad_ranges = Value::symbol("not-a-list");

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, bad_ranges]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("consp"), bad_ranges]);
}

/// A dotted list is a cons, so `CHECK_CONS` passes. `CHECK_LIST_END`
/// (`lisp.h`) then signals `listp` on the whole ranges object.
#[test]
fn treesit_parser_set_included_ranges_rejects_dotted_list() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let ranges = Value::cons(
        Value::cons(Value::fixnum(1), Value::fixnum(2)),
        Value::symbol("dot"),
    );

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("listp"), ranges]);
}

#[test]
fn treesit_parser_set_included_ranges_requires_range_cons() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let bad_range = Value::fixnum(1);
    let ranges = Value::list(vec![bad_range]);

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("consp"), bad_range]);
}

#[test]
fn treesit_parser_set_included_ranges_requires_fixnum_endpoints() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let marker = neovm_edit::emacs_core::marker::make_registered_buffer_marker(
        &mut eval.edit.buffers,
        buffer_id,
        LispCharPos1::new(1),
        false,
    );
    let ranges = Value::list(vec![Value::cons(marker, Value::fixnum(3))]);

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("integerp"), marker]);
}

#[test]
fn treesit_parser_set_included_ranges_rejects_overlapping_ranges() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let ranges = Value::list(vec![
        Value::cons(Value::fixnum(1), Value::fixnum(3)),
        Value::cons(Value::fixnum(2), Value::fixnum(3)),
    ]);

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]),
        "treesit-range-invalid",
    );
    assert_eq!(
        sig.data,
        vec![
            Value::string("RANGE is either overlapping, out-of-order or out-of-range"),
            ranges,
        ]
    );
}

#[test]
fn treesit_parser_set_included_ranges_rejects_out_of_range_endpoint() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let ranges = Value::list(vec![Value::cons(Value::fixnum(1), Value::fixnum(4))]);

    let sig = expect_signal(
        builtin_treesit_parser_set_included_ranges(&mut eval, &[parser, ranges]),
        "treesit-range-invalid",
    );
    assert_eq!(
        sig.data,
        vec![
            Value::string("RANGE is either overlapping, out-of-order or out-of-range"),
            ranges,
        ]
    );
}

#[test]
fn treesit_node_position_apis_reject_markers_like_gnu() {
    let (mut eval, parser) = eval_with_json_parser("{}");
    let root =
        builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root node for json parser");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let marker = neovm_edit::emacs_core::marker::make_registered_buffer_marker(
        &mut eval.edit.buffers,
        buffer_id,
        LispCharPos1::new(1),
        false,
    );

    let sig = expect_signal(
        builtin_treesit_node_first_child_for_pos(&mut eval, &[root, marker]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("integerp"), marker]);

    let sig = expect_signal(
        builtin_treesit_node_descendant_for_range(&mut eval, &[root, marker, Value::fixnum(2)]),
        "wrong-type-argument",
    );
    assert_eq!(sig.data, vec![Value::symbol("integerp"), marker]);
}

#[test]
fn treesit_linecol_at_accepts_markers_like_gnu() {
    let (mut eval, _parser) = eval_with_json_parser("{}");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let marker = neovm_edit::emacs_core::marker::make_registered_buffer_marker(
        &mut eval.edit.buffers,
        buffer_id,
        LispCharPos1::new(1),
        false,
    );

    // GNU `Ftreesit__linecol_at` calls `treesit_check_position` -> `fix_position`,
    // accepting integers and pointed markers alike (`src/treesit.c:5199-5203`).
    let linecol = builtin_treesit_linecol_at(&mut eval, &[marker])
        .expect("treesit--linecol-at should accept a pointed marker");
    assert_eq!(linecol, Value::cons(Value::fixnum(0), Value::fixnum(1)));
}

#[test]
fn treesit_insert_node_rejects_foreign_and_clone_tree_nodes() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    // Force an initial parse so the parser holds a live tree.
    let _root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root node");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let epoch = eval
        .treesit
        .parser(parser_id)
        .expect("live parser")
        .reparse_epoch();

    // Build an unrelated temporary tree using the same grammar.
    let mut other_parser = tree_sitter::Parser::new();
    other_parser
        .set_language(&Language::new(tree_sitter_json::LANGUAGE))
        .expect("set json language");
    let foreign_tree = other_parser.parse("[1, 2]", None).expect("foreign tree");

    let foreign_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eval.treesit
            .insert_node(parser_id, foreign_tree.root_node(), epoch)
    }));
    assert!(
        foreign_result.is_err(),
        "insert_node must reject a node belonging to a foreign tree"
    );

    let clone = eval
        .treesit
        .parser(parser_id)
        .expect("live parser")
        .walk_clone()
        .expect("walk clone");
    let clone_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        eval.treesit
            .insert_node(parser_id, clone.root_node(), epoch)
    }));
    assert!(
        clone_result.is_err(),
        "insert_node must reject a node belonging to a WalkClone rather than the parser's live tree"
    );

    let live_root_raw = eval
        .treesit
        .parser(parser_id)
        .expect("live parser")
        .root_raw()
        .expect("live root");
    // SAFETY: `live_root_raw` belongs to `parser_id`'s current live tree and
    // is not mutated before `insert_node` returns.
    let live_root = unsafe { tree_sitter::Node::from_raw(live_root_raw) };
    let inserted_id = eval.treesit.insert_node(parser_id, live_root, epoch);
    assert!(
        eval.treesit.node(inserted_id).is_some(),
        "insert_node must accept a node belonging to the parser's own live tree"
    );
}

#[test]
fn treesit_induce_sparse_tree_roots_payload_and_children_across_gc() {
    // Direct Rust call: unrooted `pred`/`process_fn` plus `build_sparse_tree`'s
    // `payload` and accumulated `children` must survive forced GC + heap churn.
    {
        let (mut eval, _parser, root) =
            rooted_json_parser_and_root(r#"{"a": [1, 2, 3], "b": [4, 5, 6]}"#);
        let pred = eval
            .eval_str(
                r#"(lambda (n)
                     (garbage-collect)
                     (let ((i 0))
                       (while (< i 200)
                         (cons i (concat "junk-" (number-to-string i)))
                         (setq i (1+ i))))
                     (or (equal (treesit-node-type n) "array")
                         (equal (treesit-node-type n) "number")))"#,
            )
            .expect("sparse tree predicate");
        let pred = root_val(&mut eval, pred);
        let process_fn = eval
            .eval_str(
                r#"(lambda (n)
                     (garbage-collect)
                     (let ((i 0))
                       (while (< i 200)
                         (cons i (concat "proc-junk-" (number-to-string i)))
                         (setq i (1+ i))))
                     (cons (concat "tag-" (treesit-node-type n))
                           (treesit-node-start n)))"#,
            )
            .expect("sparse tree process_fn");

        let before = eval.specpdl_len_for_test();
        let tree = builtin_treesit_induce_sparse_tree(&mut eval, &[root, pred, process_fn])
            .expect("induce sparse tree across GC");
        assert_eq!(eval.specpdl_len_for_test(), before);
        let tree = root_val(&mut eval, tree);
        let expected = eval
            .eval_str(
                r#"(quote (nil
                           (("tag-array" . 7)
                            (("tag-number" . 8))
                            (("tag-number" . 11))
                            (("tag-number" . 14)))
                           (("tag-array" . 23)
                            (("tag-number" . 24))
                            (("tag-number" . 27))
                            (("tag-number" . 30)))))"#,
            )
            .expect("expected sparse tree");
        assert!(
            neovm_value::value::equal_value(&tree, &expected, 0),
            "sparse tree corrupted across GC: got {tree:?}"
        );
    }

    // Pure-Lisp `eval_str`: Lisp roots `pred`/`process_fn`, so only
    // `build_sparse_tree`'s internal `payload` and `children` are tested.
    {
        let (mut eval, parser) = eval_with_json_parser(r#"{"x": [10, 20]}"#);
        eval.set_variable("neomacs--gc-parser", parser);
        let lisp_sparse = eval
            .eval_str(
                r#"(treesit-induce-sparse-tree
                     (treesit-parser-root-node neomacs--gc-parser)
                     (lambda (n)
                       (garbage-collect)
                       (let ((i 0))
                         (while (< i 200)
                           (cons i (concat "lisp-junk-" (number-to-string i)))
                           (setq i (1+ i))))
                       (or (equal (treesit-node-type n) "array")
                           (equal (treesit-node-type n) "number")))
                     (lambda (n)
                       (garbage-collect)
                       (cons (concat "p-" (treesit-node-type n))
                             (treesit-node-start n))))"#,
            )
            .expect("pure-Lisp sparse tree across GC");
        let lisp_sparse = root_val(&mut eval, lisp_sparse);
        let expected_lisp_sparse = eval
            .eval_str(r#"(quote (nil (("p-array" . 7) (("p-number" . 8)) (("p-number" . 12)))))"#)
            .expect("expected pure-Lisp sparse tree");
        assert!(
            neovm_value::value::equal_value(&lisp_sparse, &expected_lisp_sparse, 0),
            "pure-Lisp sparse tree corrupted across GC: got {lisp_sparse:?}"
        );
    }
}

#[test]
fn treesit_predicate_or_and_not_roots_thing_settings_across_gc() {
    // `or` via `treesit-thing-settings` cleared + GC in branch 1.
    {
        let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"[1, 2]"#);
        eval.eval_str(
            r#"(set (make-local-variable 'treesit-thing-settings)
                 (list
                  (list 'json
                        (list 'gc-thing
                              (list 'or
                                    (lambda (n)
                                      (if (equal (treesit-node-type n) "number")
                                          (progn
                                            (setq treesit-thing-settings nil)
                                            (garbage-collect)
                                            (let ((i 0))
                                              (while (< i 200)
                                                (cons i (concat "or-junk-" (number-to-string i)))
                                                (setq i (1+ i))))))
                                      nil)
                                    (eval '(let ((target (concat "num" "ber")))
                                             (lambda (n)
                                               (equal (treesit-node-type n) target)))
                                          t))))))"#,
        )
        .expect("install thing settings");
        let found = builtin_treesit_search_subtree(&mut eval, &[root, Value::symbol("gc-thing")])
            .expect("search subtree with gc-thing");
        assert!(
            !found.is_nil(),
            "expected second `or` branch to match number"
        );
        let found_type = builtin_treesit_node_type(&mut eval, &[found]).expect("found node type");
        assert_eq!(
            found_type.as_utf8_str(),
            Some("number"),
            "expected number node from second `or` branch"
        );
    }

    // `and` + `not` via `treesit-thing-settings` in `treesit-search-forward`.
    {
        let (mut eval, parser) = eval_with_json_parser(r#"{"x": [10, 20]}"#);
        eval.set_variable("neomacs--gc-parser", parser);
        let lisp_fwd = eval
            .eval_str(
                r#"(let* ((root (treesit-parser-root-node neomacs--gc-parser))
                          (first-num (treesit-search-subtree root "number")))
                     (set (make-local-variable 'treesit-thing-settings)
                       (list
                        (list 'json
                              (list 'and-thing
                                    (list 'and
                                          (list 'not
                                                (lambda (n)
                                                  (if (equal (treesit-node-type n) "number")
                                                      (progn
                                                        (setq treesit-thing-settings nil)
                                                        (garbage-collect)))
                                                  nil))
                                          (eval '(let ((want (concat "num" "ber")))
                                                   (lambda (n)
                                                     (equal (treesit-node-type n) want)))
                                                t))))))
                     (let ((next (treesit-search-forward first-num 'and-thing)))
                       (and next (list (treesit-node-type next) (treesit-node-start next)))))"#,
            )
            .expect("pure-Lisp search-forward with and/not across GC");
        let lisp_fwd = root_val(&mut eval, lisp_fwd);
        let expected_fwd = eval
            .eval_str(r#"(quote ("number" 12))"#)
            .expect("expected search-forward result");
        assert!(
            neovm_value::value::equal_value(&lisp_fwd, &expected_fwd, 0),
            "search-forward and/not predicate corrupted across GC: got {lisp_fwd:?}"
        );
    }
}

#[test]
fn treesit_parser_changed_regions_roots_regions_and_notifiers_across_gc() {
    let (mut eval, parser) = eval_with_json_parser(r#"[1]"#);
    eval.eval_str("(setq neomacs--gc-notifier-log nil)")
        .expect("init notifier log");
    eval.eval_str(
        r#"(defalias 'neomacs--gc-notifier-2
             (eval '(let ((marker (concat "seen-" "n2")))
                      (lambda (ranges _parser)
                        (setq neomacs--gc-notifier-log
                              (list marker (car (car ranges)) (cdr (car ranges))))))
                   t))"#,
    )
    .expect("notifier2");
    eval.eval_str(
        r#"(defalias 'neomacs--gc-notifier-1
             (lambda (_ranges parser)
               (treesit-parser-remove-notifier parser 'neomacs--gc-notifier-2)
               (garbage-collect)
               (let ((i 0))
                 (while (< i 200)
                   (cons i (concat "notif-junk-" (number-to-string i)))
                   (setq i (1+ i))))))"#,
    )
    .expect("notifier1");
    builtin_treesit_parser_add_notifier(
        &mut eval,
        &[parser, Value::symbol("neomacs--gc-notifier-2")],
    )
    .expect("add notifier2");
    builtin_treesit_parser_add_notifier(
        &mut eval,
        &[parser, Value::symbol("neomacs--gc-notifier-1")],
    )
    .expect("add notifier1");
    eval.eval_str("(goto-char 3) (insert \", 2\")")
        .expect("edit json buffer");
    let before = eval.specpdl_len_for_test();
    let regions =
        builtin_treesit_parser_changed_regions(&mut eval, &[parser]).expect("changed regions");
    assert_eq!(eval.specpdl_len_for_test(), before);
    assert!(
        regions.is_cons() && regions.cons_car().is_cons(),
        "returned regions corrupted across GC: {regions:?}"
    );
    let log = eval
        .eval_str("neomacs--gc-notifier-log")
        .expect("read notifier log");
    let log_items = neovm_value::value::list_to_vec(&log).expect("notifier log list");
    assert_eq!(log_items.len(), 3);
    assert_eq!(log_items[0].as_utf8_str(), Some("seen-n2"));
    assert!(log_items[1].is_fixnum() && log_items[2].is_fixnum());
}

#[test]
fn treesit_induce_sparse_tree_wide_callback_keeps_specpdl_depth_bounded() {
    // On a wide flat array of 80 numbers, `build_sparse_tree` must keep
    // `specpdl` usage O(matching_depth) rather than growing linearly with
    // sibling match count (O(M)), for both pure-regexp and Lisp-callback walks.
    let nums = (1..=80)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let source = format!("[{nums}]");

    // Pure-regexp `(or "array" "number")` fast path: must push 0 specpdl slots.
    {
        let (mut eval, parser) = eval_with_json_parser(&source);
        let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root");
        let before = eval.specpdl_len_for_test();
        reset_sparse_tree_peak_specpdl(before);
        let tree = builtin_treesit_induce_sparse_tree(
            &mut eval,
            &[
                root,
                Value::list(vec![
                    Value::symbol("or"),
                    Value::string("array"),
                    Value::string("number"),
                ]),
            ],
        )
        .expect("pure-regexp sparse tree");
        assert_eq!(eval.specpdl_len_for_test(), before);
        assert_eq!(
            sparse_tree_peak_specpdl() - before,
            0,
            "pure-regexp sparse tree must push 0 specpdl root slots"
        );
        let array_entry = tree.cons_cdr().cons_car();
        let number_entries =
            neovm_value::value::list_to_vec(&array_entry.cons_cdr()).expect("list");
        assert_eq!(number_entries.len(), 80);
    }

    // Callback predicate + `process_fn` triggering GC every 10th number:
    // verifies all 80 payloads survive in exact order under single-slot
    // `SpecpdlRootSlot` rooting, peak `specpdl` growth stays O(matching_depth)
    // (<= 5 entry + 2 * D_m = 7 slots on D_m = 1, well below O(M) = 80+), and
    // `specpdl` is restored cleanly.
    {
        let (mut eval, _parser, root) = rooted_json_parser_and_root(&source);
        let pred = eval
            .eval_str(
                r#"(lambda (n)
                     (or (equal (treesit-node-type n) "array")
                         (equal (treesit-node-type n) "number")))"#,
            )
            .expect("wide callback pred");
        let pred = root_val(&mut eval, pred);
        let process_fn = eval
            .eval_str(
                r#"(progn
                     (setq neomacs--wide-count 0)
                     (lambda (n)
                       (setq neomacs--wide-count (1+ neomacs--wide-count))
                       (if (= 0 (% neomacs--wide-count 10))
                           (progn
                             (garbage-collect)
                             (let ((i 0))
                               (while (< i 50)
                                 (cons i (concat "wide-junk-" (number-to-string i)))
                                 (setq i (1+ i))))))
                       (cons (concat "w-"
                                     (buffer-substring-no-properties
                                      (treesit-node-start n)
                                      (treesit-node-end n)))
                             neomacs--wide-count)))"#,
            )
            .expect("wide callback process_fn");
        let before = eval.specpdl_len_for_test();
        reset_sparse_tree_peak_specpdl(before);
        let tree = builtin_treesit_induce_sparse_tree(&mut eval, &[root, pred, process_fn])
            .expect("callback sparse tree");
        assert_eq!(eval.specpdl_len_for_test(), before);
        let peak_delta = sparse_tree_peak_specpdl() - before;
        assert!(
            peak_delta <= 10,
            "expected O(matching_depth) specpdl peak on 80-sibling array (<= 5 entry + 2 * D_m = 7), got {peak_delta}"
        );
        let array_entry = tree.cons_cdr().cons_car();
        let number_entries =
            neovm_value::value::list_to_vec(&array_entry.cons_cdr()).expect("list");
        assert_eq!(number_entries.len(), 80);
        for (idx, entry) in number_entries.iter().enumerate() {
            let expected_label = format!("w-{}", idx + 1);
            let payload = entry.cons_car();
            assert_eq!(
                payload.cons_car().as_utf8_str(),
                Some(expected_label.as_str()),
                "wide callback sparse tree payload corrupted at index {idx}: {payload:?}"
            );
            assert_eq!(payload.cons_cdr().as_fixnum(), Some((idx + 2) as i64));
        }
    }
}

#[test]
fn treesit_language_remap_alist_is_buffer_local_and_validates_targets_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    let json_sym = Value::symbol("json")
        .as_bare_symbol_id()
        .expect("json symbol");
    eval.treesit.cache_loaded_language(
        json_sym,
        runtime::LoadedLanguage::from_loaded_parts(
            Language::new(tree_sitter_json::LANGUAGE),
            None,
            None,
        ),
    );

    // GNU `src/treesit.c:5442`: `treesit-language-remap-alist` is buffer-local.
    assert_eq!(
        eval.eval_str("(local-variable-if-set-p 'treesit-language-remap-alist)")
            .expect("local-variable-if-set-p"),
        Value::T
    );

    // GNU `src/treesit.c:913`: `treesit-language-available-p` does not consult
    // `treesit-language-remap-alist`.
    let remap_dotted = Value::list(vec![Value::cons(
        Value::symbol("alias-json"),
        Value::symbol("json"),
    )]);
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", remap_dotted);
    assert_eq!(
        builtin_treesit_language_available_p(&mut eval, &[Value::symbol("alias-json")])
            .expect("available-p"),
        Value::NIL
    );

    // GNU `src/treesit.c:2387-2388` & `:2182-2189`: non-symbol remap targets.
    let remap_bad = Value::list(vec![Value::cons(
        Value::symbol("bad-lang"),
        Value::fixnum(123),
    )]);
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", remap_bad);
    let parser_err = expect_signal(
        builtin_treesit_parser_create(
            &mut eval,
            &[Value::symbol("bad-lang"), Value::NIL, Value::T, Value::NIL],
        ),
        "wrong-type-argument",
    );
    assert_eq!(
        parser_err.data,
        vec![Value::symbol("symbolp"), Value::fixnum(123)]
    );
    let query_err = expect_signal(
        builtin_treesit_query_compile(
            &mut eval,
            &[
                Value::symbol("bad-lang"),
                Value::string("(string) @s"),
                Value::T,
            ],
        ),
        "treesit-query-error",
    );
    assert_eq!(
        query_err.data,
        vec![Value::string("Invalid language symbol"), Value::fixnum(123)]
    );
}

#[test]
fn treesit_query_capture_uncompiled_uses_parser_loaded_language_after_remap_cleared() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(r#"{"k": 1}"#);
    let json_sym = Value::symbol("json")
        .as_bare_symbol_id()
        .expect("json symbol");
    eval.treesit.cache_loaded_language(
        json_sym,
        runtime::LoadedLanguage::from_loaded_parts(
            Language::new(tree_sitter_json::LANGUAGE),
            None,
            None,
        ),
    );

    // GNU `src/treesit.c:656-662, 2387-2428`: dotted-pair remap creates a
    // parser whose Lisp-visible language stays unremapped (`alias-json`) while
    // loading the remapped `TSLanguage` (`json`).
    let remap_dotted = Value::list(vec![Value::cons(
        Value::symbol("alias-json"),
        Value::symbol("json"),
    )]);
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", remap_dotted);
    let parser = builtin_treesit_parser_create(
        &mut eval,
        &[
            Value::symbol("alias-json"),
            Value::NIL,
            Value::T,
            Value::NIL,
        ],
    )
    .expect("remapped parser creation");
    assert_eq!(
        builtin_treesit_parser_language(&mut eval, &[parser]).expect("parser language"),
        Value::symbol("alias-json")
    );

    // GNU `src/treesit.c:4063-4064, 3965-3988`: uncompiled query capture must
    // compile against the parser's loaded `TSLanguage`, even after
    // `treesit-language-remap-alist` is cleared to `nil`.
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", Value::NIL);
    assert_eq!(
        captured_texts(&mut eval, parser, Value::string("(string) @s")),
        vec![r#""k""#.to_string()]
    );
}

#[test]
fn treesit_query_capture_compiled_matches_loaded_tslanguage_across_remap() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    eval.edit
        .buffers
        .current_buffer_mut()
        .expect("current buffer")
        .insert(r#"{"k": 1}"#);
    let json_sym = Value::symbol("json")
        .as_bare_symbol_id()
        .expect("json symbol");
    eval.treesit.cache_loaded_language(
        json_sym,
        runtime::LoadedLanguage::from_loaded_parts(
            Language::new(tree_sitter_json::LANGUAGE),
            None,
            None,
        ),
    );

    let remap_dotted = Value::list(vec![Value::cons(
        Value::symbol("alias-json"),
        Value::symbol("json"),
    )]);
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", remap_dotted);
    let parser = builtin_treesit_parser_create(
        &mut eval,
        &[
            Value::symbol("alias-json"),
            Value::NIL,
            Value::T,
            Value::NIL,
        ],
    )
    .expect("remapped parser creation");

    // Compiled query compiled for `'json` shares the loaded `TSLanguage` with
    // the `'alias-json` parser and must succeed instead of failing on
    // unremapped Lisp symbol inequality.
    eval.obarray
        .set_symbol_value("treesit-language-remap-alist", Value::NIL);
    let compiled_json = builtin_treesit_query_compile(
        &mut eval,
        &[
            Value::symbol("json"),
            Value::string("(string) @s"),
            Value::T,
        ],
    )
    .expect("compile json query");
    assert_eq!(
        captured_texts(&mut eval, parser, compiled_json),
        vec![r#""k""#.to_string()]
    );
}

#[test]
fn treesit_language_remap_alist_circular_signals_circular_list_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    let parser_res = eval
        .eval_str(
            r#"(let ((c (list (cons 'a 'b))))
                 (setcdr c c)
                 (let ((treesit-language-remap-alist c))
                   (condition-case e (treesit-parser-create 'z) (error (car e)))))"#,
        )
        .expect("circular remap parser-create");
    assert_eq!(parser_res, Value::symbol("circular-list"));

    let query_res = eval
        .eval_str(
            r#"(let ((c (list (cons 'a 'b))))
                 (setcdr c c)
                 (let ((treesit-language-remap-alist c))
                   (condition-case e (treesit-query-compile 'z "(string) @s" t) (error (car e)))))"#,
        )
        .expect("circular remap query-compile");
    assert_eq!(query_res, Value::symbol("circular-list"));
}

#[test]
fn treesit_language_remap_alist_improper_signals_whole_alist_datum_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = super::super::eval::Context::new(crate::test_utils::unit_runtime());
    let parser_res = eval
        .eval_str(
            r#"(let ((treesit-language-remap-alist '((a . b) . 42)))
                 (condition-case e (treesit-parser-create 'c) (error (prin1-to-string e))))"#,
        )
        .expect("improper remap parser-create");
    assert_eq!(
        parser_res,
        Value::string("(wrong-type-argument listp ((a . b) . 42))")
    );

    let query_res = eval
        .eval_str(
            r#"(let ((treesit-language-remap-alist '((a . b) . 42)))
                 (condition-case e (treesit-query-compile 'c "(string) @s" t) (error (prin1-to-string e))))"#,
        )
        .expect("improper remap query-compile");
    assert_eq!(
        query_res,
        Value::string("(wrong-type-argument listp ((a . b) . 42))")
    );
}

#[test]
fn treesit_search_dotted_reparse_error_restores_specpdl_roots() {
    // Lisp callers unwind `specpdl` through their outer `condition-case` /
    // `apply` frame, so this early-return leak is only observable to direct
    // Rust callers of `builtin_treesit_search_subtree` and
    // `builtin_treesit_search_forward` (leaking up to 3 `SpecBinding::GcRoot`
    // entries when a dotted `(string . fn)` predicate reparses to a smaller
    // tree and `project_node_to_parser` returns `None`).
    {
        let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": [1, 2, 3]}"#);
        let pred = eval
            .eval_str(
                r#"(progn
                     (defalias 'neomacs--treesit-shrink-on-num
                       (lambda (node)
                         (delete-region (point-min) (point-max))
                         (insert "{}")
                         (treesit-parser-root-node (treesit-node-parser node))
                         t))
                     (cons "number" 'neomacs--treesit-shrink-on-num))"#,
            )
            .expect("dotted shrink predicate");
        let before = eval.specpdl_len_for_test();
        let _sig = expect_signal(
            builtin_treesit_search_subtree(&mut eval, &[root, pred]),
            "treesit-buffer_changed",
        );
        assert_eq!(
            eval.specpdl_len_for_test(),
            before,
            "builtin_treesit_search_subtree leaked specpdl roots on dotted-reparse error"
        );
    }

    {
        let (mut eval, _parser, root) = rooted_json_parser_and_root(r#"{"a": [1, 2, 3]}"#);
        let first_num = builtin_treesit_search_subtree(&mut eval, &[root, Value::string("number")])
            .expect("first number");
        let first_num = root_val(&mut eval, first_num);
        let pred = eval
            .eval_str(
                r#"(progn
                     (defalias 'neomacs--treesit-shrink-on-num-fwd
                       (lambda (node)
                         (delete-region (point-min) (point-max))
                         (insert "{}")
                         (treesit-parser-root-node (treesit-node-parser node))
                         t))
                     (cons "number" 'neomacs--treesit-shrink-on-num-fwd))"#,
            )
            .expect("dotted shrink predicate");
        let before = eval.specpdl_len_for_test();
        let _sig = expect_signal(
            builtin_treesit_search_forward(&mut eval, &[first_num, pred]),
            "treesit-buffer_changed",
        );
        assert_eq!(
            eval.specpdl_len_for_test(),
            before,
            "builtin_treesit_search_forward leaked specpdl roots on dotted-reparse error"
        );
    }
}

#[test]
fn treesit_reparse_parser_clears_stale_nodes_before_walk_clone_edit() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    let _root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root node");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let (orig_buffer_id, epoch0, child_raw) = {
        let entry = eval.treesit.parser(parser_id).expect("live parser");
        let child_raw = entry
            .node_raw_at_index_path(&[0])
            .expect("non-root child node on initial tree");
        (entry.orig_buffer_id(), entry.reparse_epoch(), child_raw)
    };
    // SAFETY: `child_raw` belongs to `parser_id`'s current live tree and the
    // tree is not mutated before `insert_node` returns.
    let child_node = unsafe { tree_sitter::Node::from_raw(child_raw) };
    let stale_id = eval.treesit.insert_node(parser_id, child_node, epoch0);
    assert!(
        eval.treesit.node(stale_id).is_some(),
        "precondition: non-root child node stored before reparse"
    );

    // Direct safe-API `reparse_parser` call without any external eval-layer
    // `clear_nodes_for_parser`: TreeSitterManager owns node invalidation when
    // replacing the parser's TSTree.
    let (visible, revision) = {
        let buffer = eval
            .edit
            .buffers
            .get(orig_buffer_id)
            .expect("parser buffer");
        (
            buffer.accessible_emacs_byte_range(),
            runtime::ParserInputRevision::for_buffer(buffer),
        )
    };
    let reparsed_src = br#"{"a": 2}"#;
    let mut read_reparsed = |byte_offset: usize, _position: Point| {
        if byte_offset >= reparsed_src.len() {
            &[][..]
        } else {
            &reparsed_src[byte_offset..]
        }
    };
    eval.treesit
        .reparse_parser(
            parser_id,
            visible,
            revision,
            false,
            false,
            &mut read_reparsed,
        )
        .expect("direct reparse_parser succeeds");

    // Observable #1: stale node from the freed TSTree must already be gone
    // before any subsequent walk_clone + edit_parser_keeping_walk_clone runs.
    assert!(
        eval.treesit.node(stale_id).is_none(),
        "reparse_parser must clear stale nodes for parser_id when replacing TSTree"
    );

    let (epoch1, fresh_child_raw) = {
        let entry = eval.treesit.parser(parser_id).expect("live parser");
        assert!(
            entry.reparse_epoch() > epoch0,
            "reparse_parser must advance reparse_epoch"
        );
        let child_raw = entry
            .node_raw_at_index_path(&[0])
            .expect("non-root child node on reparsed tree");
        (entry.reparse_epoch(), child_raw)
    };
    // SAFETY: `fresh_child_raw` belongs to `parser_id`'s reparsed live tree.
    let fresh_child = unsafe { tree_sitter::Node::from_raw(fresh_child_raw) };
    let fresh_id = eval.treesit.insert_node(parser_id, fresh_child, epoch1);

    // Exercise the exact walk_clone + edit_parser_keeping_walk_clone sequence
    // via begin_buffer_edit / finish_buffer_edit while a WalkClone is live.
    let walk_clone = eval
        .treesit
        .parser(parser_id)
        .expect("live parser")
        .walk_clone()
        .expect("walk clone on reparsed tree");
    {
        let buffer = eval
            .edit
            .buffers
            .get(orig_buffer_id)
            .expect("parser buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit
            .begin_buffer_edit(orig_buffer_id, buffer, EmacsByteRange::new(end, end));
    }
    {
        let buffer = eval
            .edit
            .buffers
            .get_mut(orig_buffer_id)
            .expect("parser buffer mut");
        buffer.insert(" ");
    }
    let new_end = {
        let buffer = eval
            .edit
            .buffers
            .get(orig_buffer_id)
            .expect("parser buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit.finish_buffer_edit(orig_buffer_id, buffer, end);
        end
    };
    let _ = new_end;
    drop(walk_clone);

    assert!(
        eval.treesit.node(stale_id).is_none(),
        "stale pre-reparse node must stay absent after walk-clone edit"
    );
    let live_tree_ptr = eval
        .treesit
        .parser(parser_id)
        .expect("live parser")
        .root_raw()
        .expect("live root after edit")
        .tree;
    let fresh_entry = eval
        .treesit
        .node(fresh_id)
        .expect("fresh post-reparse node should be retargeted on walk-clone edit");
    assert_eq!(fresh_entry.reparse_epoch(), epoch1);
    assert_eq!(fresh_entry.raw().tree, live_tree_ptr);
}

#[test]
fn treesit_circular_boolean_predicate_signals_circular_list() {
    // Regression test for F1 + N1 + F2:
    // 1. A circular `cdr` chain in a boolean predicate (1-cycle, 2-cycle, rho-cycle,
    //    nested under `not`/`or`/`and`, or via `treesit-thing-settings`) must never
    //    hang in the pure-predicate classifier; it must signal `(circular-list TAIL)`
    //    with exact 1-element payload `(null (cdr (cdr err)))` and exact `GnuTailCycle`
    //    tail datum matching GNU Emacs 31.1 (`src/treesit.c:4546, 4570`).
    // 2. Improper-but-acyclic tails must match GNU Emacs 31.1 (`src/treesit.c:4535-4579`):
    //    - `or`/`and` with cons cdr stop at a non-cons terminator (no error).
    //    - `not` with an improper cons cdr signals `(wrong-type-argument listp TAIL)`.
    //    - non-cons cdr (`(or . "x")`, `(not . "x")`), empty `(or)`, and multi-arg `not`
    //      signal `treesit-invalid-predicate`.
    // 3. Upfront whole-predicate validation (`treesit_traverse_validate_predicate`,
    //    `src/treesit.c:4826, 4901, 5041, 5098`) rejects cycles nested behind
    //    short-circuiting or side-effecting `or`/`and` branches before any node
    //    matches or callback/process-fn runs (`hits == 0`).
    let (mut eval, parser) = eval_with_json_parser(r#"[1, 2]"#);
    eval.set_variable("neomacs--ring-parser", parser);
    let results = eval
        .eval_str(
            r#"(let* ((root (treesit-parser-root-node neomacs--ring-parser))
                      (ring (list "number"))
                      (ring2 (list "document" "number"))
                      (rho nil))
                 (setcdr ring ring)
                 (setcdr (cdr ring2) ring2)
                 (setq rho (cons "bogus" ring))
                 (set (make-local-variable 'treesit-thing-settings)
                   (list (list 'json (list 'ring-thing (cons 'or ring)))))
                 (list
                  (condition-case err
                      (treesit-induce-sparse-tree root (cons 'or ring))
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root (list 'not (cons 'or ring)))
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root (list 'or (cons 'and ring)))
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root 'ring-thing)
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root (cons 'not ring))
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root (cons 'or rho))
                    (circular-list (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))))))
                  (condition-case err
                      (treesit-search-subtree root (cons 'or ring2))
                    (circular-list (list (car err) (eq (car (cdr err)) ring2) (null (cdr (cdr err))))))))"#,
        )
        .expect("circular boolean predicates must signal (circular-list TAIL)");
    let items = neovm_value::value::list_to_vec(&results).expect("result list");
    assert_eq!(items.len(), 7);
    for (idx, item) in items.iter().enumerate() {
        let fields = neovm_value::value::list_to_vec(item).expect("3-tuple");
        assert_eq!(
            fields[0].as_symbol_name(eval.symbol_mode()),
            Some("circular-list"),
            "case {idx} did not signal circular-list: got {item:?}"
        );
        assert!(
            fields[1].is_t(),
            "case {idx} circular-list datum did not match expected cycle tail: got {item:?}"
        );
        assert!(
            fields[2].is_t(),
            "case {idx} circular-list payload was not exactly 1 element ((null (cdr (cdr err)))): got {item:?}"
        );
    }

    // Companion check (F1): improper-but-acyclic predicates match attested GNU 31.1.
    let improper_or_and = eval
        .eval_str(
            r#"(let ((root (treesit-parser-root-node neomacs--ring-parser)))
                 (list
                  (treesit-node-type (treesit-search-subtree root '(or "number" . "array")))
                  (treesit-search-subtree root '(or "nonexistent" . "array"))
                  (treesit-node-type (treesit-search-subtree root '(and "number" . "array")))
                  (condition-case err
                      (treesit-search-subtree root '(not "number" . "array"))
                    (wrong-type-argument (list (car err) (car (cdr err)) (car (cdr (cdr err))) (null (cdr (cdr (cdr err)))))))))"#,
        )
        .expect("improper or/and/not must match GNU 31.1");
    let improper_items = neovm_value::value::list_to_vec(&improper_or_and).expect("improper list");
    assert_eq!(improper_items.len(), 4);
    assert_eq!(
        improper_items[0].as_utf8_str(),
        Some("number"),
        "GNU accepts '(or \"number\" . \"array\") and matches number"
    );
    assert!(
        improper_items[1].is_nil(),
        "GNU accepts '(or \"nonexistent\" . \"array\") and returns nil"
    );
    assert_eq!(
        improper_items[2].as_utf8_str(),
        Some("number"),
        "GNU accepts '(and \"number\" . \"array\") and matches number"
    );
    let not_wta = neovm_value::value::list_to_vec(&improper_items[3]).expect("wta fields");
    assert_eq!(
        not_wta[0].as_symbol_name(eval.symbol_mode()),
        Some("wrong-type-argument"),
        "GNU signals wrong-type-argument on '(not \"number\" . \"array\"): got {not_wta:?}"
    );
    assert_eq!(
        not_wta[1].as_symbol_name(eval.symbol_mode()),
        Some("listp"),
        "GNU signals listp on '(not \"number\" . \"array\"): got {not_wta:?}"
    );
    assert_eq!(
        not_wta[2].as_utf8_str(),
        Some("array"),
        "GNU signals terminating cdr \"array\" on '(not \"number\" . \"array\"): got {not_wta:?}"
    );
    assert!(
        not_wta[3].is_t(),
        "wrong-type-argument payload has 2 elements"
    );

    let invalid_results = eval
        .eval_str(
            r#"(let ((root (treesit-parser-root-node neomacs--ring-parser)))
                 (list
                  (condition-case err
                      (treesit-search-subtree root '(or . "number"))
                    (treesit-invalid-predicate (car err)))
                  (condition-case err
                      (treesit-search-subtree root '(not . "number"))
                    (treesit-invalid-predicate (car err)))
                  (condition-case err
                      (treesit-search-subtree root '(or))
                    (treesit-invalid-predicate (car err)))
                  (condition-case err
                      (treesit-search-subtree root '(and))
                    (treesit-invalid-predicate (car err)))
                  (condition-case err
                      (treesit-search-subtree root '(not))
                    (treesit-invalid-predicate (car err)))
                  (condition-case err
                      (treesit-search-subtree root '(not "number" "array"))
                    (treesit-invalid-predicate (car err)))))"#,
        )
        .expect("malformed predicates must signal treesit-invalid-predicate");
    let invalid_items = neovm_value::value::list_to_vec(&invalid_results).expect("invalid list");
    assert_eq!(invalid_items.len(), 6);
    for (idx, item) in invalid_items.iter().enumerate() {
        assert_eq!(
            item.as_symbol_name(eval.symbol_mode()),
            Some("treesit-invalid-predicate"),
            "malformed case {idx} did not signal treesit-invalid-predicate: got {item:?}"
        );
    }

    // Companion check (F2): upfront whole-predicate validation rejects nested cycles
    // behind short-circuiting or side-effecting branches before any node matches or
    // callback/process-fn runs (`hits == 0`, `proc-hits == 0`).
    let upfront_results = eval
        .eval_str(
            r#"(let* ((root (treesit-parser-root-node neomacs--ring-parser))
                      (ring (list "number")))
                 (setcdr ring ring)
                 (list
                  (let ((hits 0))
                    (condition-case err
                        (treesit-search-subtree
                         root
                         (list 'or (lambda (_n) (setq hits (1+ hits)) t) (cons 'and ring)))
                      (circular-list
                       (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))) hits))))
                  (condition-case err
                      (treesit-search-subtree root (list 'or "document" (cons 'and ring)))
                    (circular-list
                     (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))) 0)))
                  (condition-case err
                      (treesit-search-subtree root (list 'and "nonexistent" (cons 'or ring)))
                    (circular-list
                     (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))) 0)))
                  (let ((pred-hits 0)
                        (proc-hits 0))
                    (condition-case err
                        (treesit-induce-sparse-tree
                         root
                         (list 'or (lambda (_n) (setq pred-hits (1+ pred-hits)) t) (cons 'and ring))
                         (lambda (_n) (setq proc-hits (1+ proc-hits)) nil))
                      (circular-list
                       (list (car err) (eq (car (cdr err)) ring) (null (cdr (cdr err))) pred-hits proc-hits))))))"#,
        )
        .expect("upfront validation must reject nested cycles before matching");
    let upfront_items = neovm_value::value::list_to_vec(&upfront_results).expect("upfront list");
    assert_eq!(upfront_items.len(), 4);
    for (idx, item) in upfront_items.iter().enumerate() {
        let fields = neovm_value::value::list_to_vec(item).expect("upfront tuple");
        assert_eq!(
            fields[0].as_symbol_name(eval.symbol_mode()),
            Some("circular-list"),
            "upfront case {idx} did not signal circular-list: got {item:?}"
        );
        assert!(
            fields[1].is_t(),
            "upfront case {idx} tail mismatch: {item:?}"
        );
        assert!(
            fields[2].is_t(),
            "upfront case {idx} payload != 1 elem: {item:?}"
        );
        assert_eq!(
            fields[3].as_fixnum(),
            Some(0),
            "upfront case {idx} ran predicate callback before rejecting cycle: {item:?}"
        );
        if let Some(proc_hits) = fields.get(4) {
            assert_eq!(
                proc_hits.as_fixnum(),
                Some(0),
                "upfront case {idx} ran process-fn before rejecting cycle: {item:?}"
            );
        }
    }
}

#[test]
fn treesit_pure_predicate_parser_rejects_lisp_and_cyclic_shapes() {
    let (mut eval, _parser) = eval_with_json_parser(r#"[1, 2]"#);
    let pure_cases = [
        r#""number""#,
        r#"'named"#,
        r#"'anonymous"#,
        r#"'(or "array" (not "string") (and named "number"))"#,
    ];
    for expr in pure_cases {
        let val = eval.eval_str(expr).expect("eval pure pred");
        assert!(
            PurePredicate::try_parse(&eval, val).is_some(),
            "expected PurePredicate::try_parse to accept {expr}"
        );
    }

    let impure_cases = [
        r#"(lambda (_n) t)"#,
        r#"(cons "number" (lambda (_n) t))"#,
        r#"'my-thing"#,
        r#"(list 'or "array" (lambda (_n) t))"#,
        r#"'(or "array" . "number")"#,
        r#"'(or)"#,
        r#"'(not "array" "number")"#,
        r#"(let ((r (list "number"))) (setcdr r r) (cons 'or r))"#,
    ];
    for expr in impure_cases {
        let val = eval.eval_str(expr).expect("eval impure pred");
        assert!(
            PurePredicate::try_parse(&eval, val).is_none(),
            "expected PurePredicate::try_parse to reject {expr} so it takes the rooted &mut Context path"
        );
    }
}

/// Source contract: pinned GNU treesit.c compares timestamp for `outdated`
/// before treesit_check_node. Attested GNU 31.1 also checks live/type errors
/// after reparsing; the internal invalidation case tests the epoch invariant.
#[test]
fn treesit_outdated_predicate_survives_reparse_raw_retirement() {
    let (mut eval, parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let node_id = runtime::node_id(root).expect("intrinsic node id");
    let (generation0, epoch0) = {
        let entry = eval.treesit.parser(parser_id).expect("parser");
        (entry.generation(), entry.reparse_epoch())
    };
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("initial outdated predicate")
            .is_nil()
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("live")])
            .expect("initial live predicate"),
        Value::T
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[root]).expect("initial type"),
        Value::string("document")
    );

    eval.eval_str("(progn (goto-char (point-max)) (insert \" \"))")
        .expect("edit without forcing a reparse");
    {
        let entry = eval.treesit.parser(parser_id).expect("edited parser");
        assert!(entry.generation() > generation0);
        assert_eq!(
            entry.reparse_epoch(),
            epoch0,
            "editing alone is not a reparse"
        );
    }
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("edited node remains epoch-current")
            .is_nil()
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("live")])
            .expect("edited live predicate"),
        Value::T
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[root]).expect("edited type"),
        Value::string("document")
    );

    builtin_treesit_parser_changed_regions(&mut eval, &[parser]).expect("force reparse");
    {
        let entry = eval.treesit.parser(parser_id).expect("reparsed parser");
        assert!(entry.generation() > generation0);
        assert!(entry.reparse_epoch() > epoch0);
    }
    assert!(
        eval.treesit.node(node_id).is_none(),
        "retired raw node must stay absent"
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("metadata-only outdated predicate after raw retirement"),
        Value::T
    );
    expect_signal(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("live")]),
        "treesit-node-outdated",
    );
    expect_signal(
        builtin_treesit_node_type(&mut eval, &[root]),
        "treesit-node-outdated",
    );

    let fresh = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("fresh root");
    assert!(
        builtin_treesit_node_check(&mut eval, &[fresh, Value::symbol("outdated")])
            .expect("fresh outdated predicate")
            .is_nil()
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[fresh, Value::symbol("live")])
            .expect("fresh live predicate"),
        Value::T
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[fresh]).expect("fresh type"),
        Value::string("document")
    );
    assert!(
        eval.treesit.node(node_id).is_none(),
        "observing predicates cannot restore stale raw nodes"
    );
}

/// Losing safe raw access is distinct from advancing the GNU node timestamp.
#[test]
fn treesit_outdated_predicate_uses_epoch_after_raw_invalidation_without_reparse() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("initial root");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let node_id = runtime::node_id(root).expect("intrinsic node id");
    let (buffer_id, generation0, epoch0) = {
        let entry = eval.treesit.parser(parser_id).expect("parser");
        (
            entry.orig_buffer_id(),
            entry.generation(),
            entry.reparse_epoch(),
        )
    };
    // Deliberately bypass the normal edit seam for the first change. The next
    // edit must take BufferEditAction::Invalidate because the tree's accepted
    // content revision no longer matches the pending edit's starting revision.
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert(" ");
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit
            .begin_buffer_edit(buffer_id, buffer, EmacsByteRange::new(end, end));
    }
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .insert(" ");
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
        eval.treesit.finish_buffer_edit(
            buffer_id,
            buffer,
            buffer.accessible_emacs_byte_range().end(),
        );
    }
    {
        let entry = eval.treesit.parser(parser_id).expect("invalidated parser");
        assert!(entry.generation() > generation0);
        assert_eq!(
            entry.reparse_epoch(),
            epoch0,
            "invalidation alone is not reparse"
        );
    }
    assert!(
        eval.treesit.node(node_id).is_none(),
        "safety invalidation purges raw entry"
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("timestamp predicate is independent of raw availability")
            .is_nil()
    );
    expect_signal(
        builtin_treesit_node_type(&mut eval, &[root]),
        "treesit-node-outdated",
    );
    builtin_treesit_parser_changed_regions(&mut eval, &[parser]).expect("force reparse");
    assert!(
        eval.treesit
            .parser(parser_id)
            .expect("parser")
            .reparse_epoch()
            > epoch0
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("actual reparse makes old node outdated"),
        Value::T
    );
    assert!(
        eval.treesit.node(node_id).is_none(),
        "metadata checks never resurrect raw entries"
    );
}

#[test]
fn treesit_node_identity_metadata_keeps_full_u64_epoch() {
    let (_eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    for epoch in [0, u64::MAX] {
        let node_id = runtime::TreesitNodeId::new(123).expect("non-zero");
        let node = runtime::make_node_value(node_id, parser, epoch);
        let metadata =
            runtime::node_metadata(node).expect("intrinsic metadata without raw registry");
        assert_eq!(metadata.parser(), parser);
        assert_eq!(metadata.reparse_epoch(), epoch);
        assert_eq!(runtime::node_id(node), Some(node_id));
    }
}

#[test]
fn treesit_unchanged_edit_clean_keeps_nodes_current() {
    let (mut eval, parser) = eval_with_json_parser(r#"{"a": 1}"#);
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("initial root");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let node_id = runtime::node_id(root).expect("node id");
    let (buffer_id, generation, epoch, freshness) = {
        let entry = eval.treesit.parser(parser_id).expect("parser");
        assert!(matches!(entry.freshness(), ParserFreshness::Clean(_)));
        (
            entry.orig_buffer_id(),
            entry.generation(),
            entry.reparse_epoch(),
            entry.freshness(),
        )
    };
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit
            .begin_buffer_edit(buffer_id, buffer, EmacsByteRange::new(end, end));
    }
    assert!(eval.treesit.has_pending_edit(buffer_id));
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("unchanged buffer");
        eval.treesit.finish_buffer_edit(
            buffer_id,
            buffer,
            buffer.accessible_emacs_byte_range().end(),
        );
    }
    assert!(
        !eval.treesit.has_pending_edit(buffer_id),
        "unchanged edit still consumes its transaction"
    );
    {
        let entry = eval
            .treesit
            .parser(parser_id)
            .expect("parser after unchanged edit");
        assert_eq!(
            entry.generation(),
            generation,
            "unchanged clean edit must not advance generation"
        );
        assert_eq!(entry.reparse_epoch(), epoch);
        assert_eq!(
            entry.freshness(),
            freshness,
            "unchanged edit must leave parser clean"
        );
    }
    assert!(
        eval.treesit.node(node_id).is_some(),
        "unchanged edit retains current raw node"
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("current node")
            .is_nil()
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[root]).expect("node remains readable"),
        Value::string("document")
    );
    assert!(
        builtin_treesit_parser_changed_regions(&mut eval, &[parser])
            .expect("unchanged regions")
            .is_nil()
    );
    assert_eq!(
        eval.treesit
            .parser(parser_id)
            .expect("clean parser")
            .reparse_epoch(),
        epoch
    );
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("still current after parse request")
            .is_nil()
    );
}

#[test]
fn treesit_unchanged_edit_keeps_prior_reparse_pending() {
    let (mut eval, parser, root) = rooted_json_parser_and_root(r#"{"a": 1}"#);
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let epoch = eval
        .treesit
        .parser(parser_id)
        .expect("parser")
        .reparse_epoch();
    eval.eval_str(r#"(progn (goto-char (point-max)) (insert " "))"#)
        .expect("real tracked edit");
    let (buffer_id, generation, pending) = {
        let entry = eval.treesit.parser(parser_id).expect("edited parser");
        assert!(matches!(
            entry.freshness(),
            ParserFreshness::ReparsePending(_)
        ));
        (
            entry.orig_buffer_id(),
            entry.generation(),
            entry.freshness(),
        )
    };
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit
            .begin_buffer_edit(buffer_id, buffer, EmacsByteRange::new(end, end));
    }
    assert!(eval.treesit.has_pending_edit(buffer_id));
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("unchanged buffer");
        eval.treesit.finish_buffer_edit(
            buffer_id,
            buffer,
            buffer.accessible_emacs_byte_range().end(),
        );
    }
    assert!(!eval.treesit.has_pending_edit(buffer_id));
    {
        let entry = eval.treesit.parser(parser_id).expect("pending parser");
        assert_eq!(
            entry.generation(),
            generation,
            "unchanged pending edit must not advance generation"
        );
        assert_eq!(
            entry.freshness(),
            pending,
            "no-op must preserve prior reparse pending state"
        );
        assert_eq!(entry.reparse_epoch(), epoch);
    }
    assert!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("real edit has not reparsed yet")
            .is_nil()
    );
    builtin_treesit_parser_changed_regions(&mut eval, &[parser]).expect("complete prior real edit");
    assert!(
        eval.treesit
            .parser(parser_id)
            .expect("reparsed parser")
            .reparse_epoch()
            > epoch
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("real edit still causes eventual reparse"),
        Value::T
    );

    // Cancelling a pending edit removes the reservation without touching parser state.
    {
        let buffer = eval.edit.buffers.get(buffer_id).expect("buffer");
        let end = buffer.accessible_emacs_byte_range().end();
        eval.treesit
            .begin_buffer_edit(buffer_id, buffer, EmacsByteRange::new(end, end));
    }
    assert!(eval.treesit.has_pending_edit(buffer_id));
    eval.treesit.cancel_buffer_edit(buffer_id);
    assert!(
        !eval.treesit.has_pending_edit(buffer_id),
        "cancel_buffer_edit must clear unfinished pending edit reservation"
    );
}

#[test]
fn deleted_treesit_parsers_are_reclaimed_by_gc() {
    let (mut eval, live_parser) = eval_with_json_parser("[1, 2, 3]");
    let live_parser = root_val(&mut eval, live_parser);
    let live_parser_id = runtime::parser_id(live_parser).expect("live parser id");
    let _live_root =
        builtin_treesit_parser_root_node(&mut eval, &[live_parser]).expect("live root");

    let mut deleted_ids = Vec::new();
    for _ in 0..64 {
        let parser = builtin_treesit_parser_create(
            &mut eval,
            &[Value::symbol("json"), Value::NIL, Value::T],
        )
        .expect("create temporary parser");
        let parser_id = runtime::parser_id(parser).expect("temp parser id");
        let _root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("temp root");
        builtin_treesit_parser_delete(&mut eval, &[parser]).expect("delete temporary parser");
        deleted_ids.push(parser_id);
    }

    // Deleted parsers are immediately unrooted so the next GC can collect them.
    let roots = eval.treesit.roots();
    assert!(
        roots.contains(&live_parser),
        "live attached parser must stay rooted"
    );
    assert_eq!(
        roots.iter().filter(|v| runtime::is_parser(**v)).count(),
        1,
        "deleted parsers must not remain rooted in TreeSitterManager::roots()"
    );

    eval.gc_collect_exact();

    assert!(
        eval.treesit.parser(live_parser_id).is_some(),
        "live parser must survive GC"
    );
    for id in deleted_ids {
        assert!(
            eval.treesit.parser(id).is_none(),
            "unreachable deleted parser {id} must be reclaimed by GC"
        );
    }
}

#[test]
fn deleted_parser_stays_alive_while_node_is_reachable_then_reclaims() {
    let (mut eval, parser) = eval_with_json_parser("[1, 2, 3]");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let root = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("root");
    let root_id = runtime::node_id(root).expect("root node id");

    // Root only the node, not the parser, then delete the parser.
    let root_slot = eval.save_eval_temp_roots();
    let root = root_val(&mut eval, root);
    builtin_treesit_parser_delete(&mut eval, &[parser]).expect("delete parser");

    eval.gc_collect_exact();

    // GNU 31.1: the node keeps its deleted parser alive while reachable.
    assert!(
        eval.treesit.parser(parser_id).is_some(),
        "deleted parser referenced by a reachable node must stay alive across GC"
    );
    assert!(
        eval.treesit.node(root_id).is_some(),
        "reachable node entry must stay alive across GC"
    );
    assert_eq!(
        builtin_treesit_node_type(&mut eval, &[root]).expect("node type on deleted parser"),
        Value::string("document")
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("outdated")])
            .expect("node outdated check"),
        Value::NIL
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[root, Value::symbol("live")])
            .expect("node live check"),
        Value::NIL
    );

    // Drop the node root; GC must now reclaim both node and parser.
    eval.restore_eval_temp_roots(root_slot);
    eval.gc_collect_exact();

    assert!(
        eval.treesit.parser(parser_id).is_none(),
        "deleted parser must be reclaimed once its last referencing node is gone"
    );
    assert!(
        eval.treesit.node(root_id).is_none(),
        "node entry must be reclaimed once its node and parser are gone"
    );
}

#[test]
fn treesit_parse_string_detaches_parser_and_gc_kills_temp_buffer() {
    let (mut eval, _seed) = eval_with_json_parser("[]");
    let root_slot = eval.save_eval_temp_roots();
    let node =
        builtin_treesit_parse_string(&mut eval, &[Value::string("[1, 2]"), Value::symbol("json")])
            .expect("treesit-parse-string");
    let node = root_val(&mut eval, node);
    let parser = builtin_treesit_node_parser(&[node]).expect("node parser");
    let parser_id = runtime::parser_id(parser).expect("parser id");
    let buf_val = builtin_treesit_parser_buffer(&mut eval, &[parser]).expect("parser buffer");
    let buf_id = buf_val.as_buffer_id().expect("buffer id");

    // GNU 31.1 (`src/treesit.c:2885`): temp buffer's parser list is nil.
    let listed = builtin_treesit_parser_list(&mut eval, &[buf_val]).expect("parser list");
    assert_eq!(
        listed,
        Value::NIL,
        "treesit-parse-string must detach its parser from the temp buffer's parser list"
    );
    assert!(eval.edit.buffers.get(buf_id).is_some());

    // Dropping the returned node leaves parser unreachable -> GC kills temp buffer.
    eval.restore_eval_temp_roots(root_slot);
    eval.gc_collect_exact();

    assert!(
        eval.treesit.parser(parser_id).is_none(),
        "unreachable treesit-parse-string parser must be reclaimed by GC"
    );
    assert!(
        eval.edit.buffers.get(buf_id).is_none(),
        "temp buffer created by treesit-parse-string must be killed when parser is GC'd"
    );
}

#[test]
fn killed_buffer_detaches_parsers_and_reclaims_unreachable_ones_while_preserving_held_parser() {
    let (mut eval, _seed) = eval_with_json_parser("[]");
    let doomed = eval
        .edit
        .buffers
        .create_buffer_with_hook_inhibition(" *ts-kill-test*", true);
    eval.edit
        .buffers
        .get_mut(doomed)
        .expect("doomed buffer")
        .insert("[1, 2]");

    // Create two parsers on `doomed`: one unreachable after kill, one held by Lisp.
    let unheld = builtin_treesit_parser_create(
        &mut eval,
        &[Value::symbol("json"), Value::make_buffer(doomed), Value::T],
    )
    .expect("create unheld parser");
    let unheld_id = runtime::parser_id(unheld).expect("unheld id");
    let _unheld_root = builtin_treesit_parser_root_node(&mut eval, &[unheld]).expect("unheld root");

    let held_slot = eval.save_eval_temp_roots();
    let held = builtin_treesit_parser_create(
        &mut eval,
        &[Value::symbol("json"), Value::make_buffer(doomed), Value::T],
    )
    .expect("create held parser");
    let held = root_val(&mut eval, held);
    let held_id = runtime::parser_id(held).expect("held id");
    let held_root = builtin_treesit_parser_root_node(&mut eval, &[held]).expect("held root");
    let held_root = root_val(&mut eval, held_root);

    // Kill the buffer and notify treesit (as `builtin_kill_buffer` does).
    assert!(eval.edit.buffers.kill_buffer(doomed));
    eval.treesit
        .on_buffers_killed(&[runtime::KilledBuffer::new(doomed, doomed)]);
    eval.gc_collect_exact();

    assert!(
        eval.treesit.parser(unheld_id).is_none(),
        "unreachable parser of killed buffer must be reclaimed by GC"
    );
    assert!(
        eval.treesit.parser(held_id).is_some(),
        "held parser of killed buffer must survive GC while reachable"
    );
    // GNU 31.1: held parser still reports its language and deletes once; node signals buffer-killed.
    assert_eq!(
        builtin_treesit_parser_language(&mut eval, &[held]).expect("language on killed buffer"),
        Value::symbol("json")
    );
    expect_signal(
        builtin_treesit_node_type(&mut eval, &[held_root]),
        "treesit-node-buffer-killed",
    );
    assert_eq!(
        builtin_treesit_node_check(&mut eval, &[held_root, Value::symbol("outdated")])
            .expect("outdated check on killed buffer"),
        Value::NIL
    );
    builtin_treesit_parser_delete(&mut eval, &[held]).expect("first delete on killed buffer");
    expect_signal(
        builtin_treesit_parser_delete(&mut eval, &[held]),
        "treesit-parser-deleted",
    );

    // Drop the Lisp roots; GC must now reclaim the held parser and its node too.
    eval.restore_eval_temp_roots(held_slot);
    eval.gc_collect_exact();
    assert!(
        eval.treesit.parser(held_id).is_none(),
        "held parser of killed buffer must be reclaimed once unrooted"
    );
}

#[test]
fn unreachable_nodes_and_compiled_queries_are_reclaimed_by_gc() {
    let (mut eval, parser, live_root) = rooted_json_parser_and_root("[1, 2, 3]");
    let live_root_id = runtime::node_id(live_root).expect("live root id");

    // Allocate many transient nodes on a live parser without reparsing, plus
    // transient compiled queries.
    let mut dead_node_ids = Vec::new();
    for _ in 0..64 {
        let n = builtin_treesit_parser_root_node(&mut eval, &[parser]).expect("transient root");
        dead_node_ids.push(runtime::node_id(n).expect("transient node id"));
    }
    let mut dead_query_ids = Vec::new();
    for _ in 0..32 {
        let q = builtin_treesit_query_compile(
            &mut eval,
            &[
                Value::symbol("json"),
                Value::string("(number) @n"),
                Value::T,
            ],
        )
        .expect("eagerly compile transient query");
        let qid = runtime::query_id(q).expect("transient query id");
        assert!(
            eval.treesit
                .query(qid)
                .and_then(|entry| entry.compiled())
                .is_some(),
            "eager query compilation must populate the native compiled query before GC"
        );
        dead_query_ids.push(qid);
    }

    eval.gc_collect_exact();

    assert!(
        eval.treesit.node(live_root_id).is_some(),
        "rooted node on live parser must survive GC"
    );
    for id in dead_node_ids {
        assert!(
            eval.treesit.node(id).is_none(),
            "unreachable node {id} on live parser must be reclaimed by GC"
        );
    }
    for id in dead_query_ids {
        assert!(
            eval.treesit.query(id).is_none(),
            "unreachable compiled query {id} must be reclaimed by GC"
        );
    }
    assert_eq!(eval.treesit.node_count(), 1);
    assert_eq!(eval.treesit.query_count(), 0);
}

#[test]
fn gc_reclaiming_parse_string_scratch_buffer_when_current_or_indirect_keeps_live_current_buffer() {
    let (mut eval, _seed) = eval_with_json_parser("[]");
    let survivor = eval.edit.buffers.current_buffer_id().expect("survivor");
    let root_slot = eval.save_eval_temp_roots();
    let node =
        builtin_treesit_parse_string(&mut eval, &[Value::string("[1, 2]"), Value::symbol("json")])
            .expect("treesit-parse-string");
    let node = root_val(&mut eval, node);
    let parser = builtin_treesit_node_parser(&[node]).expect("node parser");
    let scratch_id = builtin_treesit_parser_buffer(&mut eval, &[parser])
        .expect("scratch buffer")
        .as_buffer_id()
        .expect("scratch buffer id");
    // Make an indirect child of the scratch buffer, attach a parser to it, and
    // select the indirect child as the current buffer before dropping the node.
    let indirect_id = eval
        .edit
        .buffers
        .create_indirect_buffer(scratch_id, " *ts-parse-string-indirect*", false)
        .expect("indirect buffer");
    let ind_parser = builtin_treesit_parser_create(
        &mut eval,
        &[
            Value::symbol("json"),
            Value::make_buffer(indirect_id),
            Value::T,
        ],
    )
    .expect("indirect parser");
    let ind_parser_id = runtime::parser_id(ind_parser).expect("indirect parser id");
    eval.set_current_buffer_unrecorded(indirect_id)
        .expect("select indirect child");

    // Drop the node root and collect: scratch buffer + indirect child must both
    // die cleanly, current buffer must switch to a live survivor, and the
    // indirect buffer's unheld parser must be detached (and reclaimed on the
    // next collection).
    eval.restore_eval_temp_roots(root_slot);
    eval.gc_collect_exact();
    assert!(
        eval.edit.buffers.get(scratch_id).is_none(),
        "scratch buffer must be retired on parser GC"
    );
    assert!(
        eval.edit.buffers.get(indirect_id).is_none(),
        "indirect child of scratch buffer must be retired with it"
    );
    let current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("GC scratch retirement must preserve a live current buffer");
    assert_eq!(current, survivor);
    assert!(eval.edit.buffers.get(current).is_some());

    eval.gc_collect_exact();
    assert!(
        eval.treesit.parser(ind_parser_id).is_none(),
        "parser detached when indirect scratch child died must be reclaimed on subsequent GC"
    );
}

#[test]
fn indirect_buffer_edits_propagate_incrementally_and_child_kill_preserves_base_parser() {
    let (mut eval, base_parser) = eval_with_json_parser("[1, 2]");
    let base_parser = root_val(&mut eval, base_parser);
    let base_parser_id = runtime::parser_id(base_parser).expect("base parser id");
    let base_id = eval.edit.buffers.current_buffer_id().expect("base buffer");
    let _ =
        builtin_treesit_parser_root_node(&mut eval, &[base_parser]).expect("base initial parse");

    let ind_id = eval
        .edit
        .buffers
        .create_indirect_buffer(base_id, " *ts-ind-edit*", false)
        .expect("indirect buffer");
    let ind_parser = builtin_treesit_parser_create(
        &mut eval,
        &[Value::symbol("json"), Value::make_buffer(ind_id), Value::T],
    )
    .expect("indirect parser");
    let ind_parser = root_val(&mut eval, ind_parser);
    let ind_parser_id = runtime::parser_id(ind_parser).expect("indirect parser id");
    let _ = builtin_treesit_parser_root_node(&mut eval, &[ind_parser]).expect("ind initial parse");

    // Edit base buffer via EditHost hooks: indirect parser must transition to
    // ReparsePending (incremental edit applied), NOT stay Clean or fall back to
    // FullReparseRequired.
    let end = eval
        .edit
        .buffers
        .get(base_id)
        .expect("base")
        .accessible_emacs_byte_range()
        .end();
    neovm_edit::emacs_core::edit_host::EditHost::treesit_begin_buffer_edit(
        &mut eval,
        base_id,
        EmacsByteRange::new(end, end),
    );
    eval.edit
        .buffers
        .get_mut(base_id)
        .expect("base")
        .insert(" ");
    let new_end = eval
        .edit
        .buffers
        .get(base_id)
        .expect("base")
        .accessible_emacs_byte_range()
        .end();
    neovm_edit::emacs_core::edit_host::EditHost::treesit_finish_buffer_edit(
        &mut eval, base_id, new_end,
    );
    assert!(
        matches!(
            eval.treesit
                .parser(ind_parser_id)
                .expect("ind parser")
                .freshness(),
            ParserFreshness::ReparsePending(_)
        ),
        "editing base buffer must incrementally update indirect buffer's parser"
    );

    // Reparse both, then edit via the indirect buffer: base parser must also
    // receive ReparsePending incrementally.
    let _ = builtin_treesit_parser_root_node(&mut eval, &[base_parser]).expect("base reparse");
    let _ = builtin_treesit_parser_root_node(&mut eval, &[ind_parser]).expect("ind reparse");
    let ind_end = eval
        .edit
        .buffers
        .get(ind_id)
        .expect("ind")
        .accessible_emacs_byte_range()
        .end();
    neovm_edit::emacs_core::edit_host::EditHost::treesit_begin_buffer_edit(
        &mut eval,
        ind_id,
        EmacsByteRange::new(ind_end, ind_end),
    );
    eval.edit.buffers.get_mut(ind_id).expect("ind").insert(" ");
    let ind_new_end = eval
        .edit
        .buffers
        .get(ind_id)
        .expect("ind")
        .accessible_emacs_byte_range()
        .end();
    neovm_edit::emacs_core::edit_host::EditHost::treesit_finish_buffer_edit(
        &mut eval,
        ind_id,
        ind_new_end,
    );
    assert!(
        matches!(
            eval.treesit
                .parser(base_parser_id)
                .expect("base parser")
                .freshness(),
            ParserFreshness::ReparsePending(_)
        ),
        "editing indirect buffer must incrementally update base buffer's parser"
    );

    // Killing only the indirect buffer detaches ONLY the indirect parser while
    // keeping base_parser attached and live in treesit-parser-list.
    assert!(eval.edit.buffers.kill_buffer(ind_id));
    eval.treesit
        .on_buffers_killed(&[runtime::KilledBuffer::new(ind_id, base_id)]);
    assert_eq!(eval.treesit.live_parser_count(), 1);
    let base_list = builtin_treesit_parser_list(&mut eval, &[Value::make_buffer(base_id)])
        .expect("base parser list");
    assert_eq!(
        neovm_value::value::list_to_vec(&base_list),
        Some(vec![base_parser])
    );
    let killed_list = builtin_treesit_parser_list(&mut eval, &[Value::make_buffer(ind_id)])
        .expect("killed indirect buffer parser list");
    assert_eq!(killed_list, Value::NIL);
}
