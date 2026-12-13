#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::*;
use crate::emacs_core::error::FlowKind;
use crate::emacs_core::value::ValueKind;
use std::io::Write;

// Each helper call constructs one Context, runs the builtin, then parks
// it. Parking clears the slot so the next call is not a second active
// Context, and keeps that heap allocated so earlier return values stay
// readable. Arguments are built by the caller before the call; with the
// slot empty they land on the armed test fallback, which `Context::new`
// may replace.
use std::cell::RefCell;
thread_local! {
    static DIRED_TEST_CTX: RefCell<
        Vec<
            neovm_value::thread_exit_leak::ThreadExitLeak<
                neovm_eval::emacs_core::eval::parked_context::ParkedContext,
            >,
        >,
    > = const { RefCell::new(Vec::new()) };
}

/// Test helper: create a fresh eval context for dired tests.
fn test_eval_ctx() -> super::super::eval::Context {
    crate::test_utils::new_context()
}

fn call_with_fresh_context(
    invoke: impl FnOnce(&mut super::super::eval::Context) -> EvalResult,
) -> EvalResult {
    let mut ctx = crate::test_utils::new_context();
    let result = invoke(&mut ctx);
    DIRED_TEST_CTX.with(|slot| {
        slot.borrow_mut()
            .push(neovm_value::thread_exit_leak::ThreadExitLeak::new(
                ctx.park_for_test(),
            ))
    });
    result
}

fn call_directory_files_and_attributes(args: Vec<Value>) -> EvalResult {
    call_with_fresh_context(|ctx| builtin_directory_files_and_attributes(ctx, args))
}

fn call_file_name_all_completions(args: Vec<Value>) -> EvalResult {
    call_with_fresh_context(|ctx| builtin_file_name_all_completions(ctx, args))
}

fn call_file_attributes(args: Vec<Value>) -> EvalResult {
    call_with_fresh_context(|ctx| builtin_file_attributes(ctx, args))
}

fn make_test_dir(
    scratch: &neomacs_test_env::TestScratchDir,
    name: &str,
) -> (std::path::PathBuf, String) {
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!("neovm_dired_test_{}", name))
            .expect("relative test fixture path"),
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let dir_str = dir.to_string_lossy().to_string();
    (dir, dir_str)
}

fn create_file(dir: &std::path::Path, name: &str, content: &str) {
    let path = dir
        .join(::neomacs_test_env::RelativeTestPath::new(name).expect("relative test fixture path"));
    let mut f = fs::File::create(&path).unwrap();
    f.write_all(content.as_bytes()).unwrap();
}

// -----------------------------------------------------------------------
// directory-files-and-attributes
// -----------------------------------------------------------------------

#[test]
fn test_directory_files_and_attributes_basic() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("test_directory_files_and_attributes_basic")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "dfa_basic");
    create_file(&dir, "test.txt", "hello");

    let result = call_directory_files_and_attributes(vec![Value::string(&dir_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();

    // Find our file.
    let mut found = false;
    for item in &items {
        if item.is_cons() {
            let pair_car = item.cons_car();
            let pair_cdr = item.cons_cdr();
            if pair_car.as_utf8_str() == Some("test.txt") {
                found = true;
                // cdr should be a list (the attributes).
                assert!(pair_cdr.is_cons() || pair_cdr.is_nil());
            }
        }
    }
    assert!(found, "test.txt not found in results");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn directory_files_and_attributes_decodes_names_before_matching_and_returning_them() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "directory_files_and_attributes_decodes_names_before_matching",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "neovm_dfa_unicode_{}",
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("Übung – Lösung.zip"), "").unwrap();

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "default-file-name-coding-system",
        Value::symbol("utf-8-unix"),
    );
    let result = builtin_directory_files_and_attributes(
        &mut eval,
        vec![
            Value::string(dir.to_string_lossy().to_string()),
            Value::NIL,
            Value::string("Übung"),
        ],
    )
    .unwrap();

    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    let name_value = items[0].cons_car();
    let name = name_value.as_lisp_string().unwrap();
    assert!(name.is_multibyte());
    assert_eq!(name.as_utf8_str(), Some("Übung – Lösung.zip"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_directory_files_and_attributes_order_and_count() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_directory_files_and_attributes_order_and_count",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "dfa_count");
    create_file(&dir, "alpha.txt", "");
    create_file(&dir, "beta.txt", "");
    create_file(&dir, "z.txt", "");

    let unsorted = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::T,
    ])
    .unwrap();
    let unsorted_items = list_to_vec(&unsorted).unwrap();
    let unsorted_names: Vec<String> = unsorted_items
        .iter()
        .map(|pair| {
            if pair.is_cons() {
                pair.cons_car().as_utf8_str().unwrap().to_string()
            } else {
                panic!("expected cons pair");
            }
        })
        .collect();
    assert!(unsorted_names.contains(&".".to_string()));
    assert!(unsorted_names.contains(&"..".to_string()));

    let unsorted_limited = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::T,
        Value::NIL,
        Value::fixnum(2),
    ])
    .unwrap();
    let unsorted_limited_names: Vec<String> = list_to_vec(&unsorted_limited)
        .unwrap()
        .iter()
        .map(|pair| {
            if pair.is_cons() {
                pair.cons_car().as_utf8_str().unwrap().to_string()
            } else {
                panic!("expected cons pair");
            }
        })
        .collect();
    let tail = &unsorted_names[unsorted_names.len() - 2..];
    assert_eq!(unsorted_limited_names.as_slice(), tail);

    let sorted_limited = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::fixnum(2),
    ])
    .unwrap();
    let sorted_limited_names: Vec<String> = list_to_vec(&sorted_limited)
        .unwrap()
        .iter()
        .map(|pair| {
            if pair.is_cons() {
                pair.cons_car().as_utf8_str().unwrap().to_string()
            } else {
                panic!("expected cons pair");
            }
        })
        .collect();
    let mut sorted_from_unsorted = unsorted_limited_names.clone();
    sorted_from_unsorted.sort();
    assert_eq!(sorted_limited_names, sorted_from_unsorted);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_directory_files_and_attributes_count_and_id_format() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_directory_files_and_attributes_count_and_id_format",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "dfa_types");
    create_file(&dir, "alpha.txt", "");

    let result = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::fixnum(-1),
    ]);
    assert!(result.is_err());

    let result = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::string("x"),
    ]);
    assert!(result.is_err());

    let result = call_directory_files_and_attributes(vec![
        Value::string(&dir_str),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::T,
        Value::fixnum(1),
    ])
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    let attrs = if items[0].is_cons() {
        items[0].cons_cdr()
    } else {
        panic!("expected cons pair");
    };
    let attrs_items = list_to_vec(&attrs).unwrap();
    assert!(attrs_items[2].is_string());
    assert!(attrs_items[3].is_string());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_id_format_domain_matches_gnu_dired() {
    crate::test_utils::init_test_tracing();
    let integer_name: &'static str = FileIdFormat::Integer.into();
    let string_name: &'static str = FileIdFormat::String.into();

    assert_eq!(integer_name, "integer");
    assert_eq!(string_name, "string");
    assert_eq!(
        FileIdFormat::from_id_format_arg(None),
        FileIdFormat::Integer
    );
    assert_eq!(
        FileIdFormat::from_id_format_arg(Some(&Value::NIL)),
        FileIdFormat::Integer
    );
    assert_eq!(
        FileIdFormat::from_id_format_arg(Some(&Value::symbol("integer"))),
        FileIdFormat::Integer
    );
    assert_eq!(
        FileIdFormat::from_id_format_arg(Some(&Value::symbol("string"))),
        FileIdFormat::String
    );
    assert_eq!(
        FileIdFormat::from_id_format_arg(Some(&Value::symbol("other"))),
        FileIdFormat::String
    );
    assert_eq!(
        FileIdFormat::from_id_format_arg(Some(&Value::string("integer"))),
        FileIdFormat::String
    );
}

#[test]
fn test_directory_files_and_attributes_eval_respects_default_directory() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_directory_files_and_attributes_eval_respects_default_di",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let base = scratch.path().to_path_buf().join("neovm_dfa_eval_builtin");
    let fixture = base.join("fixtures");
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&fixture).unwrap();
    fs::write(fixture.join("alpha.txt"), "").unwrap();
    fs::write(fixture.join("beta.el"), "").unwrap();

    let mut eval = crate::test_utils::new_context();
    let base_str = format!("{}/", base.to_string_lossy());
    eval.set_variable("default-directory", Value::string(&base_str));

    let result = builtin_directory_files_and_attributes(
        &mut eval,
        vec![
            Value::string("fixtures"),
            Value::NIL,
            Value::string("\\.el$"),
        ],
    )
    .unwrap();

    let names: Vec<String> = list_to_vec(&result)
        .unwrap()
        .iter()
        .map(|pair| {
            if pair.is_cons() {
                pair.cons_car().as_utf8_str().unwrap().to_string()
            } else {
                panic!("expected cons pair");
            }
        })
        .collect();
    assert_eq!(names, vec!["beta.el"]);

    let _ = fs::remove_dir_all(&base);
}

// -----------------------------------------------------------------------
// file-name-completion
// -----------------------------------------------------------------------

#[test]
fn test_file_name_completion_basic() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_name_completion_basic")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_basic");
    create_file(&dir, "foobar.txt", "");
    create_file(&dir, "foobaz.txt", "");

    // "foo" should complete to "fooba" (longest common prefix).
    let result = builtin_file_name_completion(
        &mut ctx,
        vec![Value::string("foo"), Value::string(&dir_str)],
    )
    .unwrap();
    assert_eq!(result.as_utf8_str(), Some("fooba"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_name_completion_decodes_the_common_prefix_before_returning_it() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "file_name_completion_decodes_the_common_prefix_before_return",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_unicode");
    create_file(&dir, "Übung – Lösung.pdf", "");
    create_file(&dir, "Übung – Lösung.tex", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "default-file-name-coding-system",
        Value::symbol("utf-8-unix"),
    );
    let result = builtin_file_name_completion(
        &mut eval,
        vec![Value::string("Übung"), Value::string(&dir_str)],
    )
    .unwrap();

    let completion = result.as_lisp_string().unwrap();
    assert!(completion.is_multibyte());
    assert_eq!(completion.as_utf8_str(), Some("Übung – Lösung."));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_name_all_completions_decodes_names_before_returning_them() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "file_name_all_completions_decodes_names_before_returning_the",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_unicode");
    create_file(&dir, "Übung – Lösung.zip", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "default-file-name-coding-system",
        Value::symbol("utf-8-unix"),
    );
    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string("Übung"), Value::string(&dir_str)],
    )
    .unwrap();

    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    let completion = items[0].as_lisp_string().unwrap();
    assert!(completion.is_multibyte());
    assert_eq!(completion.as_utf8_str(), Some("Übung – Lösung.zip"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_exact() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_name_completion_exact")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_exact");
    create_file(&dir, "unique.txt", "");

    let result = builtin_file_name_completion(
        &mut ctx,
        vec![Value::string("unique.txt"), Value::string(&dir_str)],
    )
    .unwrap();
    // Exact and unique match returns t.
    assert!(result.is_truthy());
    // In Emacs, exact unique match returns t.
    match result.kind() {
        ValueKind::T => {} // correct
        _ => panic!("Expected t for exact match, got {:?}", result),
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_no_match() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_name_completion_no_match")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_none");
    create_file(&dir, "hello.txt", "");

    let result = builtin_file_name_completion(
        &mut ctx,
        vec![Value::string("xyz"), Value::string(&dir_str)],
    )
    .unwrap();
    assert!(result.is_nil());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_dot_and_slash_behavior() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("test_file_name_completion_dot_and_slash_behavior")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut ctx = test_eval_ctx();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_dot_slash");
    create_file(&dir, ".hidden", "");
    fs::create_dir(dir.join("subdir")).unwrap();

    let dot =
        builtin_file_name_completion(&mut ctx, vec![Value::string("."), Value::string(&dir_str)])
            .unwrap();
    assert_eq!(dot.as_utf8_str(), Some(".hidden"));

    let dotdot =
        builtin_file_name_completion(&mut ctx, vec![Value::string(".."), Value::string(&dir_str)])
            .unwrap();
    assert_eq!(dotdot.as_utf8_str(), Some("../"));

    let slash =
        builtin_file_name_completion(&mut ctx, vec![Value::string("./"), Value::string(&dir_str)])
            .unwrap();
    assert!(slash.is_nil());

    let subdir_prefix = builtin_file_name_completion(
        &mut ctx,
        vec![Value::string("sub"), Value::string(&dir_str)],
    )
    .unwrap();
    assert_eq!(subdir_prefix.as_utf8_str(), Some("subdir/"));

    let subdir_with_slash = builtin_file_name_completion(
        &mut ctx,
        vec![Value::string("subdir/"), Value::string(&dir_str)],
    )
    .unwrap();
    assert!(subdir_with_slash.is_nil());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_predicate_with_eval() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("test_file_name_completion_predicate_with_eval")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_predicate");
    create_file(&dir, "alpha.txt", "");
    fs::create_dir(dir.join("subdir")).unwrap();

    let mut eval = crate::test_utils::new_context();
    eval.set_variable("default-directory", Value::string("/tmp/"));

    let dirs_only_none = builtin_file_name_completion(
        &mut eval,
        vec![
            Value::string("a"),
            Value::string(&dir_str),
            Value::symbol("file-directory-p"),
        ],
    )
    .unwrap();
    assert!(dirs_only_none.is_nil());

    let dirs_only_match = builtin_file_name_completion(
        &mut eval,
        vec![
            Value::string("s"),
            Value::string(&dir_str),
            Value::symbol("file-directory-p"),
        ],
    )
    .unwrap();
    assert_eq!(dirs_only_match.as_utf8_str(), Some("subdir/"));

    let bad_pred = builtin_file_name_completion(
        &mut eval,
        vec![
            Value::string("a"),
            Value::string(&dir_str),
            Value::fixnum(123),
        ],
    );
    assert!(bad_pred.is_err());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_eval_relative_directory() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("test_file_name_completion_eval_relative_directory")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (base, base_str) = make_test_dir(&scratch, "fnc_eval_relative");
    let fixture_dir = base.join("fixtures");
    fs::create_dir(&fixture_dir).unwrap();
    create_file(&fixture_dir, "alpha.txt", "");
    fs::create_dir(fixture_dir.join("subdir")).unwrap();

    let mut eval = crate::test_utils::new_context();
    eval.set_variable(
        "default-directory",
        Value::string(ensure_trailing_slash(&base_str)),
    );

    let result = builtin_file_name_completion(
        &mut eval,
        vec![Value::string("sub"), Value::string("fixtures/")],
    )
    .unwrap();
    assert_eq!(result.as_utf8_str(), Some("subdir/"));

    let _ = fs::remove_dir_all(&base);
}

// -----------------------------------------------------------------------
// file-name-all-completions
// -----------------------------------------------------------------------

#[test]
fn test_file_name_all_completions() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_name_all_completions")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac");
    create_file(&dir, "abc.txt", "");
    create_file(&dir, "abd.txt", "");
    create_file(&dir, "xyz.txt", "");

    let result =
        call_file_name_all_completions(vec![Value::string("ab"), Value::string(&dir_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 2);
    let names: Vec<&str> = items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert!(names.contains(&"abc.txt"));
    assert!(names.contains(&"abd.txt"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_honors_completion_regexp_list() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_all_completions_honors_completion_regexp_list",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_completion_regexp_list");
    create_file(&dir, "config.el", "");
    create_file(&dir, "config.neoc", "");
    create_file(&dir, "custom.el", "");
    create_file(&dir, "init.el", "");
    create_file(&dir, "packages.el", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("con")]),
    );

    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str)],
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    let names: Vec<&str> = items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert_eq!(items.len(), 2);
    assert!(names.contains(&"config.el"));
    assert!(names.contains(&"config.neoc"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_regexps_fold_when_completion_ignore_case() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_all_completions_regexps_fold_when_completion_",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_completion_regexp_case_fold");
    create_file(&dir, "CONCAP.el", "");
    create_file(&dir, "config.el", "");
    create_file(&dir, "custom.el", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut()
        .set_symbol_value("completion-ignore-case", Value::T);
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("con")]),
    );

    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str)],
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    let names: Vec<&str> = items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert_eq!(items.len(), 2);
    assert!(names.contains(&"CONCAP.el"));
    assert!(names.contains(&"config.el"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_matches_directory_regex_before_slash() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_all_completions_matches_directory_regex_befor",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_completion_regexp_dir");
    fs::create_dir(dir.join("subdir")).unwrap();

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("subdir$")]),
    );

    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str)],
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].as_utf8_str(), Some("subdir/"));

    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("subdir/$")]),
    );
    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str)],
    )
    .unwrap();
    assert!(result.is_nil());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_honors_completion_regexp_list() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_completion_honors_completion_regexp_list",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_completion_regexp_list");
    create_file(&dir, "config.el", "");
    create_file(&dir, "custom.el", "");
    create_file(&dir, "init.el", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("con")]),
    );

    let result = builtin_file_name_completion(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str), Value::NIL],
    )
    .unwrap();
    assert_eq!(result.as_utf8_str(), Some("config.el"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_completion_regexps_fold_when_completion_ignore_case() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_completion_regexps_fold_when_completion_ignor",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_completion_regexp_case_fold");
    create_file(&dir, "CONCAP.el", "");
    create_file(&dir, "config.el", "");
    create_file(&dir, "custom.el", "");

    let mut eval = crate::test_utils::new_context();
    eval.obarray_view_mut()
        .set_symbol_value("completion-ignore-case", Value::T);
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("con")]),
    );

    let result = builtin_file_name_completion(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str), Value::NIL],
    )
    .unwrap();
    // GNU builds the completion from the first matching directory entry and
    // only then truncates the common prefix, so `completion-ignore-case`
    // folds the MATCH but the returned spelling keeps that entry's case.
    // Measured on GNU 31.1 with these three files: a readdir order starting
    // at CONCAP.el answers "CON", one starting at config.el answers "con".
    // Directory order is the host's, not the fixture's (the CI runner's TMPDIR
    // yields CON-first), so pin the folded prefix, not its spelling.
    assert_eq!(
        result.as_utf8_str().map(str::to_ascii_lowercase),
        Some("con".to_string())
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_empty() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_name_all_completions_empty")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_empty");
    create_file(&dir, "hello.txt", "");

    let result =
        call_file_name_all_completions(vec![Value::string("zzz"), Value::string(&dir_str)])
            .unwrap();
    assert!(result.is_nil());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_special_entries() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("test_file_name_all_completions_special_entries")
            .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnac_special");
    create_file(&dir, ".hidden", "");
    fs::create_dir(dir.join("subdir")).unwrap();

    let dot =
        call_file_name_all_completions(vec![Value::string("."), Value::string(&dir_str)]).unwrap();
    let dot_items = list_to_vec(&dot).unwrap();
    let dot_names: Vec<&str> = dot_items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert!(dot_names.contains(&"./"));
    assert!(dot_names.contains(&"../"));
    assert!(dot_names.contains(&".hidden"));

    let dotdot =
        call_file_name_all_completions(vec![Value::string(".."), Value::string(&dir_str)]).unwrap();
    let dotdot_items = list_to_vec(&dotdot).unwrap();
    assert_eq!(dotdot_items.len(), 1);
    assert_eq!(dotdot_items[0].as_utf8_str(), Some("../"));

    let slash =
        call_file_name_all_completions(vec![Value::string("./"), Value::string(&dir_str)]).unwrap();
    assert!(slash.is_nil());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_name_all_completions_eval_relative_directory() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_name_all_completions_eval_relative_directory",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (base, base_str) = make_test_dir(&scratch, "fnac_eval_relative");
    let fixture_dir = base.join("fixtures");
    fs::create_dir(&fixture_dir).unwrap();
    create_file(&fixture_dir, "alpha.txt", "");
    fs::create_dir(fixture_dir.join("subdir")).unwrap();

    let mut eval = crate::test_utils::new_context();
    eval.set_variable(
        "default-directory",
        Value::string(ensure_trailing_slash(&base_str)),
    );

    let result = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string("sub"), Value::string("fixtures/")],
    )
    .unwrap();
    let items = list_to_vec(&result).unwrap();
    let names: Vec<&str> = items.iter().map(|v| v.as_utf8_str().unwrap()).collect();
    assert_eq!(names, vec!["subdir/"]);

    let _ = fs::remove_dir_all(&base);
}

// -----------------------------------------------------------------------
// file-attributes
// -----------------------------------------------------------------------

#[test]
fn test_file_attributes_regular_file() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_attributes_regular_file")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, _dir_str) = make_test_dir(&scratch, "fa_reg");
    let path = dir.join("test.txt");
    let path_str = path.to_string_lossy().to_string();
    create_file(&dir, "test.txt", "hello");

    let result = call_file_attributes(vec![Value::string(&path_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 12);

    // TYPE should be nil for regular file.
    assert!(items[0].is_nil());
    // SIZE should be 5.
    assert_eq!(items[7].as_int(), Some(5));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_attributes_directory() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_attributes_directory")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, _dir_str) = make_test_dir(&scratch, "fa_dir");
    let sub = dir.join("subdir");
    fs::create_dir_all(&sub).unwrap();
    let sub_str = sub.to_string_lossy().to_string();

    let result = call_file_attributes(vec![Value::string(&sub_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();

    // TYPE should be t for directory.
    assert!(items[0].is_t());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_attributes_nonexistent() {
    crate::test_utils::init_test_tracing();
    let result = call_file_attributes(vec![Value::string("/nonexistent_file_xyz_99999")]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn test_file_attributes_non_string_returns_nil_like_gnu() {
    crate::test_utils::init_test_tracing();
    assert!(
        call_file_attributes(vec![Value::fixnum(42)])
            .unwrap()
            .is_nil()
    );
    assert!(call_file_attributes(vec![Value::NIL]).unwrap().is_nil());
}

#[test]
fn test_file_attributes_accepts_raw_unibyte_filename_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let raw = Value::heap_string(crate::heap_types::LispString::from_unibyte(vec![0xFF]));
    let result = builtin_file_attributes(&mut eval, vec![raw]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn test_file_attributes_time_tuple_shape_and_gid_changep() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_attributes_time_tuple_shape_and_gid_changep",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, _) = make_test_dir(&scratch, "fa_time");
    let path = dir.join("time.txt");
    let path_str = path.to_string_lossy().to_string();
    create_file(&dir, "time.txt", "hello");

    let result = call_file_attributes(vec![Value::string(&path_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 12);

    for idx in [4usize, 5usize, 6usize] {
        let tm = list_to_vec(&items[idx]).expect("time tuple must be a list");
        assert_eq!(tm.len(), 4);
        assert!(tm.iter().all(|v| v.is_fixnum()));
    }

    // Emacs commonly reports non-nil here on Unix.
    #[cfg(unix)]
    assert!(items[9].is_truthy());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_attributes_id_format_string() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_file_attributes_id_format_string")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, _) = make_test_dir(&scratch, "fa_idfmt");
    let path = dir.join("idtest.txt");
    let path_str = path.to_string_lossy().to_string();
    create_file(&dir, "idtest.txt", "x");

    let result =
        call_file_attributes(vec![Value::string(&path_str), Value::symbol("integer")]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(items[2].is_fixnum());
    assert!(items[3].is_fixnum());

    let result =
        call_file_attributes(vec![Value::string(&path_str), Value::symbol("string")]).unwrap();
    let items = list_to_vec(&result).unwrap();
    // UID (index 2) should be a string.
    assert!(items[2].is_string());
    // GID (index 3) should be a string.
    assert!(items[3].is_string());

    let result =
        call_file_attributes(vec![Value::string(&path_str), Value::symbol("other")]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(items[2].is_string());
    assert!(items[3].is_string());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_file_attributes_eval_respects_default_directory() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_attributes_eval_respects_default_directory",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fa_eval");
    create_file(&dir, "alpha.txt", "x");

    let mut eval = crate::test_utils::new_context();
    eval.set_variable(
        "default-directory",
        Value::string(ensure_trailing_slash(&dir_str)),
    );

    let result = builtin_file_attributes(&mut eval, vec![Value::string("alpha.txt")]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 12);
    assert!(items[0].is_nil());
    assert_eq!(items[7].as_int(), Some(1));

    let _ = fs::remove_dir_all(&dir);
}

// GNU `file_attributes` (src/dired.c) does a single
// `emacs_fstatat (..., AT_SYMLINK_NOFOLLOW)` (an lstat) and reports every
// field — including SIZE (`s.st_size`) — from that lstat.  For a symlink the
// lstat size is the byte length of the link-target string, NOT the resolved
// target's size.  Regression test for following the link when sizing.
#[cfg(unix)]
#[test]
fn test_file_attributes_symlink_size_is_link_string_length_like_gnu() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "test_file_attributes_symlink_size_is_link_string_length_like",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, _dir_str) = make_test_dir(&scratch, "fa_symlink_size");

    // 12-byte regular file; a symlink whose target string "alpha.txt" is 9 bytes.
    create_file(&dir, "alpha.txt", "123456789012");
    let link = dir.join("link_to_alpha");
    std::os::unix::fs::symlink("alpha.txt", &link).unwrap();
    let link_str = link.to_string_lossy().to_string();

    let result = call_file_attributes(vec![Value::string(&link_str)]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert_eq!(items.len(), 12);

    // TYPE (nth 0) for a symlink is the target string.
    assert_eq!(items[0].as_str_owned().as_deref(), Some("alpha.txt"));
    // MODES (nth 8) comes from the same lstat, formatted with GNU's
    // filemodestring (src/dired.c:file_attributes reads st_mode from its one
    // AT_SYMLINK_NOFOLLOW stat).  The permission bits are the filesystem's:
    // ext4 lstats symlinks as 0777 while APFS reports 0755, and GNU on each
    // platform prints what lstat returned, so derive the expectation from the
    // same lstat rather than pinning one filesystem's bits.
    use std::os::unix::fs::PermissionsExt;
    let link_meta = fs::symlink_metadata(&link).expect("lstat the symlink");
    let expected_modes = format_mode_string(link_meta.permissions().mode(), &link_meta);
    assert_eq!(
        items[8].as_str_owned().as_deref(),
        Some(expected_modes.as_str())
    );
    // SIZE (nth 7) must be the link-string byte length (9), NOT the target's 12.
    assert_eq!(items[7].as_int(), Some(9));

    let _ = fs::remove_dir_all(&dir);
}

// -----------------------------------------------------------------------
// file-attributes-lessp
// -----------------------------------------------------------------------

#[test]
fn test_file_attributes_lessp() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let f1 = Value::cons(Value::string("alpha.txt"), Value::NIL);
    let f2 = Value::cons(Value::string("beta.txt"), Value::NIL);

    let result = builtin_file_attributes_lessp(&mut eval, vec![f1, f2]).unwrap();
    assert!(result.is_truthy());

    let result = builtin_file_attributes_lessp(&mut eval, vec![f2, f1]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn test_file_attributes_lessp_equal() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let f1 = Value::cons(Value::string("same.txt"), Value::NIL);
    let f2 = Value::cons(Value::string("same.txt"), Value::NIL);

    let result = builtin_file_attributes_lessp(&mut eval, vec![f1, f2]).unwrap();
    assert!(result.is_nil()); // not less than
}

#[test]
fn test_file_attributes_lessp_bad_args_match_gnu_order() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    let err = builtin_file_attributes_lessp(
        &mut eval,
        vec![Value::string("alpha"), Value::string("beta")],
    )
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0].as_bare_symbol_name(), Some("listp"));
            // The reference GNU's C compiler decides which `Fcar` ran first:
            // GCC x86-64 names the second argument, Apple Clang the first.
            let offending = match crate::emacs_core::platform_facts::C_ARGUMENT_EVALUATION {
                crate::emacs_core::platform_facts::CArgumentEvaluation::RightToLeft => "beta",
                crate::emacs_core::platform_facts::CArgumentEvaluation::LeftToRight => "alpha",
            };
            assert_eq!(sig.data[1].as_str_owned().as_deref(), Some(offending));
        }
        other => panic!("expected signal, got {other:?}"),
    }
}

// GNU `Ffile_attributes_lessp` is just `Fstring_lessp (Fcar (f1), Fcar (f2))`.
// It does NOT type-check the cars: `string-lessp` accepts symbols (including
// `nil`) via SYMBOL_NAME, so a non-string car like `nil` is coerced, not
// rejected.  `(file-attributes-lessp '(nil 1) '(nil 2))` => nil (because
// `(string-lessp nil nil)` => nil), not a `(wrong-type-argument stringp ...)`.
#[test]
fn test_file_attributes_lessp_coerces_nil_car_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();
    // Both cars are nil -> string-lessp "nil" "nil" -> nil (no error).
    let f1 = Value::cons(Value::NIL, Value::cons(Value::fixnum(1), Value::NIL));
    let f2 = Value::cons(Value::NIL, Value::cons(Value::fixnum(2), Value::NIL));
    let result = builtin_file_attributes_lessp(&mut eval, vec![f1, f2]).unwrap();
    assert!(result.is_nil());

    // A symbol car is likewise coerced via SYMBOL_NAME: "abc" < "xyz" -> t.
    let g1 = Value::cons(Value::symbol("abc"), Value::NIL);
    let g2 = Value::cons(Value::symbol("xyz"), Value::NIL);
    assert!(
        builtin_file_attributes_lessp(&mut eval, vec![g1, g2])
            .unwrap()
            .is_truthy()
    );

    // A nil argument (not a cons) -> Fcar(nil) = nil -> string-lessp nil nil -> nil.
    assert!(
        builtin_file_attributes_lessp(&mut eval, vec![Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );

    // A fixnum car is still rejected, exactly like GNU's string-lessp.
    let h1 = Value::cons(Value::fixnum(1), Value::NIL);
    let h2 = Value::cons(Value::fixnum(2), Value::NIL);
    let err = builtin_file_attributes_lessp(&mut eval, vec![h1, h2]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected signal, got {other:?}"),
    }
}

// -----------------------------------------------------------------------
// system-users / system-groups
// -----------------------------------------------------------------------

#[test]
fn test_system_users() {
    crate::test_utils::init_test_tracing();
    let result = builtin_system_users(vec![]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(!items.is_empty());
    assert!(items[0].is_string());
}

#[test]
fn test_system_groups_ignores_override_path() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_system_groups_ignores_override_path")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let baseline = builtin_system_groups(vec![]).unwrap();
    let baseline_names = list_to_vec(&baseline).unwrap();

    let dir = scratch.path().to_path_buf().join("neovm_group_override");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("group");
    fs::write(&file, "tmpgroup:x:0:\n").unwrap();
    unsafe { std::env::set_var("NEOVM_GROUP_PATH", &file) };
    let result = builtin_system_groups(vec![]).unwrap();
    let names = list_to_vec(&result).unwrap();
    assert_eq!(names, baseline_names);
    unsafe { std::env::remove_var("NEOVM_GROUP_PATH") };
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_system_groups() {
    crate::test_utils::init_test_tracing();
    let result = builtin_system_groups(vec![]).unwrap();
    let items = list_to_vec(&result).unwrap();
    assert!(!items.is_empty());
    assert!(items[0].is_string());
}

#[test]
fn test_system_users_ignores_override_path() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_system_users_ignores_override_path")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let baseline = builtin_system_users(vec![]).unwrap();
    let baseline_names = list_to_vec(&baseline).unwrap();

    let dir = scratch.path().to_path_buf().join("neovm_passwd_override");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("passwd");
    fs::write(&file, "tmpuser:x:0:0::/tmp:/bin/sh\n").unwrap();
    unsafe { std::env::set_var("NEOVM_PASSWD_PATH", &file) };
    let result = builtin_system_users(vec![]).unwrap();
    let names = list_to_vec(&result).unwrap();
    assert_eq!(names, baseline_names);
    unsafe { std::env::remove_var("NEOVM_PASSWD_PATH") };
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_parse_colon_file_names_reverses_order() {
    crate::test_utils::init_test_tracing();
    let parsed = parse_colon_file_names(
        "root:x:0:0:root:/root:/bin/sh\nexec:x:1000:1000::/home/exec:/bin/sh\n",
    );
    assert_eq!(parsed, vec!["exec".to_string(), "root".to_string()]);
}

#[test]
fn test_parse_colon_file_names_skips_comments_and_blanks() {
    crate::test_utils::init_test_tracing();
    let parsed = parse_colon_file_names("\n# comment\nuser1:x:1000\n\nuser2:x:1001\n");
    assert_eq!(parsed, vec!["user2".to_string(), "user1".to_string()]);
}

#[test]
fn test_parse_colon_file_names_repels_malformed_entries() {
    crate::test_utils::init_test_tracing();
    let parsed = parse_colon_file_names("nocolon\n:empty\nvalid:x:1000\n");
    assert_eq!(parsed, vec!["valid".to_string()]);
}

#[test]
fn test_parse_colon_file_names_trims_spaces() {
    crate::test_utils::init_test_tracing();
    let parsed = parse_colon_file_names("  spaced :x:0:0\nnormal:x:0:0\n");
    assert_eq!(parsed, vec!["normal".to_string(), "spaced".to_string()]);
}

#[test]
fn test_parse_colon_file_names_handles_crlf_lines() {
    crate::test_utils::init_test_tracing();
    let parsed = parse_colon_file_names("first:x:0:0\r\nsecond:x:0:0\r\n");
    assert_eq!(parsed, vec!["second".to_string(), "first".to_string()]);
}

#[test]
fn test_read_colon_file_names_reads_file() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_read_colon_file_names_reads_file")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let dir = scratch.path().to_path_buf();
    let path = dir.join("neovm_dired_users.txt");
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "alpha:x:1000:1000::/home/alpha:/bin/sh\nbeta:x:1001:1001::/home/beta:/bin/sh\n",
    )
    .unwrap();

    let names = read_colon_file_names(&path.to_string_lossy());
    assert_eq!(names, vec!["beta".to_string(), "alpha".to_string()]);

    let _ = fs::remove_file(&path);
}

#[test]
fn test_read_colon_file_names_missing_file_returns_empty() {
    crate::test_utils::init_test_tracing();
    let dir = std::env::temp_dir();
    let path = dir.join("neovm_dired_missing.txt");
    let _ = fs::remove_file(&path);
    let names = read_colon_file_names(&path.to_string_lossy());
    assert!(names.is_empty());
}

// -----------------------------------------------------------------------
// Argument validation
// -----------------------------------------------------------------------

#[test]
fn test_directory_files_and_attributes_wrong_args() {
    crate::test_utils::init_test_tracing();
    // No args.
    assert!(call_directory_files_and_attributes(vec![]).is_err());
    // Too many args.
    assert!(
        call_directory_files_and_attributes(vec![
            Value::string("/tmp"),
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::NIL, // 7th arg
        ])
        .is_err()
    );
}

#[test]
fn test_file_attributes_wrong_args() {
    crate::test_utils::init_test_tracing();
    assert!(call_file_attributes(vec![]).is_err());
    assert!(call_file_attributes(vec![Value::string("/tmp"), Value::NIL, Value::NIL,]).is_err());
}

#[test]
fn test_system_users_wrong_args() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_system_users(vec![Value::NIL]).is_err());
}

#[test]
fn test_system_groups_wrong_args() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_system_groups(vec![Value::NIL]).is_err());
}

#[cfg(unix)]
#[test]
fn test_format_mode_string() {
    let scratch = neomacs_test_env::TestScratchDir::new("test_format_mode_string")
        .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    // Regular file with 0o644.
    let dir = scratch.path().to_path_buf().join("neovm_mode_test");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("modefile.txt");
    {
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(b"test").unwrap();
    }
    let meta = fs::symlink_metadata(&path).unwrap();
    let mode_str = format_mode_string(0o100644, &meta);
    assert_eq!(&mode_str[0..1], "-");
    assert_eq!(&mode_str[1..4], "rw-");
    assert_eq!(&mode_str[4..7], "r--");
    assert_eq!(&mode_str[7..10], "r--");

    let _ = fs::remove_dir_all(&dir);
}

/// Task #26: GNU `file_name_completion` (`src/dired.c:756`) and
/// `Ffile_name_all_completions` filter through `fast_string_match_internal`,
/// so `\sw` in `completion-regexp-list` classifies by the CURRENT BUFFER's
/// syntax table. Measured GNU 31 (buffer-local copy of the standard table,
/// `?z` made whitespace, files abc + zzz): file-name-completion → "abc",
/// file-name-all-completions → ("abc").
#[test]
fn file_name_completion_reads_current_buffer_syntax_table() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "file_name_completion_reads_current_buffer_syntax_table",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "fnc_syntax_table");
    create_file(&dir, "abc", "");
    create_file(&dir, "zzz", "");

    let mut eval = test_eval_ctx();
    eval.eval_str("(set-syntax-table (copy-syntax-table (standard-syntax-table)))")
        .expect("set-syntax-table");
    eval.eval_str("(modify-syntax-entry ?z \" \")")
        .expect("modify-syntax-entry");
    eval.obarray_view_mut().set_symbol_value(
        "completion-regexp-list",
        Value::list(vec![Value::string("\\`\\sw+\\'")]),
    );

    let all = builtin_file_name_all_completions(
        &mut eval,
        vec![Value::string(""), Value::string(&dir_str)],
    )
    .unwrap();
    let names: Vec<String> = list_to_vec(&all)
        .expect("completion list")
        .iter()
        .map(|v| v.as_utf8_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["abc"],
        "file-name-all-completions: \\sw must classify by the buffer's syntax table"
    );

    let one =
        builtin_file_name_completion(&mut eval, vec![Value::string(""), Value::string(&dir_str)])
            .unwrap();
    assert_eq!(
        one.as_utf8_str(),
        Some("abc"),
        "file-name-completion must filter zzz through the buffer's syntax table"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Task #26: the `directory-files-and-attributes` MATCH argument runs GNU
/// `fast_string_match_internal` (`src/dired.c:311`) under the current
/// buffer's syntax table. Measured GNU 31 (buffer-local table, `?z` made
/// whitespace, files abc + zzz): → ("abc") — "." ".." and "zzz" all fail
/// `\`\sw+\'`.
#[test]
fn directory_files_and_attributes_match_reads_current_buffer_syntax_table() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "directory_files_and_attributes_match_reads_current_buffer_sy",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let (dir, dir_str) = make_test_dir(&scratch, "dfaa_syntax_table");
    create_file(&dir, "abc", "");
    create_file(&dir, "zzz", "");

    let mut eval = test_eval_ctx();
    eval.eval_str("(set-syntax-table (copy-syntax-table (standard-syntax-table)))")
        .expect("set-syntax-table");
    eval.eval_str("(modify-syntax-entry ?z \" \")")
        .expect("modify-syntax-entry");

    let result = builtin_directory_files_and_attributes(
        &mut eval,
        vec![
            Value::string(&dir_str),
            Value::NIL,
            Value::string("\\`\\sw+\\'"),
            Value::NIL,
        ],
    )
    .unwrap();
    let names: Vec<String> = list_to_vec(&result)
        .expect("entry list")
        .iter()
        .map(|entry| entry.cons_car().as_utf8_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["abc"],
        "directory-files-and-attributes MATCH must consult the buffer's syntax table"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn completion_ignored_extensions_is_special_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::test_utils::new_context();

    // GNU `syms_of_dired` (src/dired.c) registers this with DEFVAR_LISP and
    // initializes it to nil; lisp/bindings.el then `setq's the real list.
    // DEFVAR_LISP makes the symbol special, so a `let' around it under
    // lexical binding is seen by callees such as
    // `completion-pcm--filename-try-filter'. Without the declaration the
    // `let' binds lexically and file-name completion silently consults the
    // global list instead.
    assert_eq!(
        crate::emacs_core::format_eval_result(&eval.eval_str(
            "(list (special-variable-p 'completion-ignored-extensions)
                   (default-value 'completion-ignored-extensions)
                   (let ((completion-ignored-extensions '(\".bak\")))
                     (default-value 'completion-ignored-extensions)))"
        )),
        "OK (t nil (\".bak\"))"
    );
}

/// `file-attributes` resolves owner and group NAMES only for `id-format'
/// `string'. Every other format wants the numeric ids, which are already in
/// the `stat` result.
///
/// Resolving a name goes through the system name service, and doing it
/// unconditionally made `file-attributes` 146x GNU (3044ms vs 21ms over 2000
/// calls with `id-format' `integer') and `directory-files-and-attributes'
/// 125x. The shape of GNU's own timings is the tell: GNU is slow ONLY for
/// `string', because that is the only format for which it pays.
///
/// This pins the answers rather than the speed: the ids must be integers for
/// every non-`string' format, strings for `string', and the two must describe
/// the same principal -- so skipping the lookup cannot change a result.
///
/// Expectations measured under GNU Emacs 31.1 (`tmp/rr/fattr-oracle.el`).
#[test]
fn file_attributes_resolves_names_only_for_the_string_id_format_like_gnu() {
    crate::test_utils::init_test_tracing();
    let result = crate::test_utils::runtime_startup_eval_one(
        r#"(let ((f (expand-file-name "lisp/subr.el" source-directory)))
             (list
              (let ((a (file-attributes f 'integer))) (list (integerp (nth 2 a)) (integerp (nth 3 a))))
              (let ((a (file-attributes f 'string)))  (list (stringp (nth 2 a)) (stringp (nth 3 a))))
              (let ((a (file-attributes f)))          (list (integerp (nth 2 a)) (integerp (nth 3 a))))
              (let ((a (file-attributes f nil)))      (list (integerp (nth 2 a)) (integerp (nth 3 a))))
              (equal (nth 2 (file-attributes f 'integer)) (nth 2 (file-attributes f)))
              (equal (nth 3 (file-attributes f 'integer)) (nth 3 (file-attributes f)))
              (let ((s (nth 2 (file-attributes f 'string)))
                    (i (nth 2 (file-attributes f 'integer))))
                (or (equal s (user-login-name i)) (equal s (number-to-string i))))))"#,
    );
    assert_eq!(result, "OK ((t t) (t t) (t t) (t t) t t t)");
}

#[cfg(test)]
#[path = "compare_case_table_test.rs"]
mod compare_case_table;

#[cfg(all(test, unix))]
mod count_nil;

#[cfg(all(test, unix))]
mod count_zero_open;

#[cfg(all(test, unix))]
mod directory_error_data;

#[cfg(all(test, unix))]
mod streaming_quit;

#[cfg(all(test, unix))]
mod attribute_failures;

#[cfg(test)]
mod attribute_failure_seams;

#[cfg(all(test, unix))]
mod readdir_order;
