#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! Integration test for dynamic module loading and calling.
//!
//! Builds a Rust cdylib test module, loads it via `module-load`,
//! and exercises the key module API functions.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use neovm_core::emacs_core::eval::Context;
use neovm_core::emacs_core::format_eval_result_with_eval;
use neovm_core::emacs_core::load::apply_runtime_startup_state;
use neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_cached;

/// Build the test cdylib, returning the path to the artifact this process
/// alone can load.
///
/// The nested build is told where to put its output instead of being allowed
/// to inherit it.  `cargo` reads `CARGO_TARGET_DIR` from the environment, and
/// this test process inherits whatever the outer run was given -- so whenever
/// the outer build directs its artifacts elsewhere (every agent working in a
/// git worktree with a private target directory does exactly that), the module
/// landed there while the search below still looked under the crate, and all
/// fourteen tests here failed with a missing `.so`.  That misfire has been
/// reported as a regression three separate times.  `--target-dir` is the
/// argument form of the same setting and takes precedence over the variable,
/// so the build and the search cannot disagree.
///
/// The target directory is PRIVATE to this build request, not the crate's
/// shared `target/`: nextest runs every test in its own process, so fourteen
/// concurrent cargos in one directory relink the cdylib while other processes
/// are between their scan and `module-load`; the losing process then sees a
/// partial image ("void-function" on whichever module functions it lacks).
/// The module crate has no dependencies, so a private release build costs
/// about a second.
fn build_test_module(scratch: &neomacs_test_env::TestScratchDir) -> PathBuf {
    static BUILD_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = BUILD_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let module_dir = neomacs_infra::crate_root!().join("tests/test-module");
    let target_dir = scratch.path().to_path_buf().join(format!(
        "neovm-test-module-target-{}-{sequence}",
        std::process::id()
    ));
    // A recycled pid (or a previous per-process build in the same process)
    // could have left a tree behind; start clean.
    let _ = std::fs::remove_dir_all(&target_dir);
    let status = Command::new("cargo")
        .args(["build", "--release", "--target-dir"])
        .arg(&target_dir)
        .current_dir(&module_dir)
        .status()
        .expect("failed to build test module");
    assert!(status.success(), "test module build failed");

    let release_dir = target_dir.join("release");
    let artifact = find_module_cdylib(&release_dir)
        .unwrap_or_else(|| panic!("test module cdylib not found in {release_dir:?}"));
    let name = artifact
        .file_name()
        .expect("the cdylib has a file name")
        .to_string_lossy()
        .into_owned();
    // The caller owns the module filename through all evaluator calls and
    // assertions. Remove the private build tree after moving out the cdylib;
    // the shared library mapping remains process-owned after the file is unlinked.
    let module_path = scratch.path().to_path_buf().join(format!(
        "neovm-test-module-{}-{sequence}-{name}",
        std::process::id()
    ));
    std::fs::rename(&artifact, &module_path).expect("move the test module cdylib");
    let _ = std::fs::remove_dir_all(&target_dir);
    module_path
}

/// The test module's cdylib in `dir`, if present.
fn find_module_cdylib(dir: &std::path::Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with("libneovm_test_module")
            && (name_str.ends_with(".so") || name_str.ends_with(".dylib"))
        {
            return Some(entry.path());
        }
    }
    None
}

fn setup_eval() -> Context {
    let mut eval = create_bootstrap_evaluator_cached().expect("bootstrap");
    apply_runtime_startup_state(&mut eval).expect("startup");
    eval.set_lexical_binding(true);
    eval
}

fn eval_str(eval: &mut Context, form: &str) -> String {
    let result = eval.eval_str(form);
    format_eval_result_with_eval(eval, &result)
}

#[test]
fn test_module_load_and_sum() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_load_and_sum")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();

    let mut eval = setup_eval();

    // Load the module.
    let result = eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    assert_eq!(result, "OK t");

    // Test mod-test-sum.
    let result = eval_str(&mut eval, "(mod-test-sum 3 4)");
    assert_eq!(result, "OK 7");
}

#[test]
fn test_module_return_t() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_return_t")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-return-t)");
    assert_eq!(result, "OK t");
}

#[test]
fn test_module_make_string() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_make_string")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-make-string \"hello\")");
    assert_eq!(result, "OK \"hello\"");
}

#[test]
fn test_module_string_a_to_b() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_string_a_to_b")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-string-a-to-b \"abracadabra\")");
    assert_eq!(result, "OK \"bbrbcbdbbrb\"");
}

#[test]
fn test_module_userptr_make_and_get() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_userptr_make_and_get")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-userptr-get (mod-test-userptr-make))");
    assert_eq!(result, "OK 42");
}

#[test]
fn test_module_vector_fill() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_vector_fill")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-vector-fill (vector 1 2 3) 42)");
    assert_eq!(result, "OK [42 42 42]");
}

#[test]
fn test_module_vector_eq() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_vector_eq")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-vector-eq [1 2 3] [1 2 3])");
    assert_eq!(result, "OK t");
    let result = eval_str(&mut eval, "(mod-test-vector-eq [1 2 3] [4 5 6])");
    assert_eq!(result, "OK nil");
}

#[test]
fn test_module_global_ref() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_global_ref")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(mod-test-globref-make)");
    // Just verify it returns something without crashing.
    assert!(!result.is_empty());
}

#[test]
fn test_module_function_p() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_function_p")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(
        &mut eval,
        "(module-function-p (symbol-function 'mod-test-sum))",
    );
    assert_eq!(result, "OK t");
    let result = eval_str(&mut eval, "(module-function-p (symbol-function '+))");
    assert_eq!(result, "OK nil");
}

#[test]
fn test_module_user_ptrp() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_user_ptrp")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    let result = eval_str(&mut eval, "(user-ptrp (mod-test-userptr-make))");
    assert_eq!(result, "OK t");
    let result = eval_str(&mut eval, "(user-ptrp 42)");
    assert_eq!(result, "OK nil");
}

/// Nested module→elisp→module calls: module fn A (`mod-test-nested-outer`)
/// env->funcalls an elisp bridge which calls module fn B
/// (`mod-test-nested-inner`); after B returns, A's env must still reach the
/// evaluator for a second funcall. Regression for the clear-to-NULL
/// `MODULE_CTX` teardown, where the inner `apply_module_function` NULLed the
/// outer call's context and the second funcall signalled "no evaluator
/// context available for module funcall".
#[test]
fn test_module_nested_module_elisp_module_funcall() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("module-test_module_nested_module_elisp_module_f")
            .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    eval_str(
        &mut eval,
        "(defun mod-test-nested-bridge () (mod-test-nested-inner))",
    );
    // Inner returns 21; outer computes (+ 21 21) with its SECOND funcall.
    let result = eval_str(&mut eval, "(mod-test-nested-outer)");
    assert_eq!(result, "OK 42");
}

/// PS-T4 panic containment across the real module ABI: `mod-test-panic-host`
/// (module .so code) runs elisp via `env->funcall` that panics inside the
/// host evaluator. The panic must be contained at the module boundary and
/// surface as a `condition-case`-able `error` whose message carries the
/// "neomacs internal error" marker + the panic text — and the evaluator and
/// full GC must keep working afterwards. Loops twice: a second identical
/// round proves the first contained panic left no poisoned-lock cascade.
#[test]
fn test_module_panic_in_module_invoked_elisp_is_contained() {
    let scratch =
        neomacs_test_env::TestScratchDir::new("module-test_module_panic_in_module_invoked_elis")
            .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));

    for round in 0..2 {
        let caught = eval_str(
            &mut eval,
            "(condition-case err (mod-test-panic-host) (error (cadr err)))",
        );
        assert!(
            caught.contains("neomacs internal error") && caught.contains("neovm--internal-panic"),
            "round {round}: unexpected condition-case result: {caught}"
        );
        let sum = eval_str(&mut eval, "(+ 1 2)");
        assert_eq!(sum, "OK 3", "round {round}: evaluator must still work");
    }

    let gc = eval_str(&mut eval, "(garbage-collect)");
    assert!(
        gc.starts_with("OK"),
        "garbage-collect must succeed after contained panics: {gc}"
    );
}

#[test]
fn test_module_double_load_is_noop() {
    let scratch = neomacs_test_env::TestScratchDir::new("module-test_module_double_load_is_noop")
        .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    let result = eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    assert_eq!(result, "OK t");
    let result = eval_str(&mut eval, &format!("(module-load \"{}\")", so_path_str));
    assert_eq!(result, "OK t");
}

#[test]
fn test_module_file_suffix() {
    let mut eval = setup_eval();
    let result = eval_str(&mut eval, "module-file-suffix");
    assert!(!result.is_empty());
    assert!(result != "ERR");
}

#[test]
fn test_module_copy_string_contents_unibyte_and_multibyte() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "module-test_module_copy_string_contents_unibyte_and_multibyte",
    )
    .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    assert_eq!(
        eval_str(&mut eval, &format!("(module-load {:?})", so_path_str)),
        "OK t"
    );

    let form = r#"(let* ((inspect (lambda (s)
                       (list (multibyte-string-p s) (length s) (string-bytes s)
                             (vconcat s))))
           (try (lambda (f)
                  (condition-case err
                      (list 'ok (funcall f))
                    (error (list 'err (car err)
                                 (mapcar (lambda (x)
                                           (if (stringp x)
                                               (list 'str (multibyte-string-p x)
                                                     (string-bytes x) (vconcat x))
                                             x))
                                         (cdr err)))))))
           (big-uni (let ((s (make-string (* 1024 1024) 0)))
                      (fillarray s 233)
                      s))
           (big-multi (make-string 350000 ?◐)))
      (list
       (funcall inspect (mod-test-copy-string-to-unibyte "hello"))
       (funcall inspect (mod-test-copy-string-to-unibyte (concat "a" "\0" "b")))
       (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 97 0 98)))
       (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 128)))
       (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 233)))
       (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 255)))
       (funcall inspect (mod-test-copy-string-to-unibyte (encode-coding-string "◐" 'utf-8)))
       (funcall inspect (mod-test-copy-string-to-unibyte "◐"))
       (funcall inspect (mod-test-copy-string-to-unibyte (string #xd800)))
       (funcall try (lambda ()
                      (mod-test-copy-string-to-unibyte
                       (decode-coding-string (unibyte-string 255) 'utf-8))))
       (funcall try (lambda () (mod-test-copy-string-to-unibyte (string ?a #x3fffff ?b))))
       (funcall try (lambda () (mod-test-copy-string-to-unibyte (string #x110000))))
       (funcall try (lambda () (mod-test-copy-string-to-unibyte 42)))
       (mod-test-copy-string-short-buf "hello" 2)
       (equal (mod-test-copy-string-to-unibyte big-uni) big-uni)
       (equal (mod-test-copy-string-to-unibyte big-multi)
              (encode-coding-string big-multi 'utf-8))))"#;

    let result = eval_str(&mut eval, form);
    assert_eq!(
        result,
        "OK ((nil 5 5 [104 101 108 108 111]) \
             (nil 3 3 [97 0 98]) \
             (nil 3 3 [97 0 98]) \
             (nil 1 1 [128]) \
             (nil 1 1 [233]) \
             (nil 1 1 [255]) \
             (nil 3 3 [226 151 144]) \
             (nil 3 3 [226 151 144]) \
             (nil 3 3 [237 160 128]) \
             (err wrong-type-argument (unicode-string-p (str t 2 [4194303]))) \
             (err wrong-type-argument (unicode-string-p (str t 4 [97 4194303 98]))) \
             (err wrong-type-argument (unicode-string-p (str t 4 [1114112]))) \
             (err wrong-type-argument (stringp 42)) \
             (nil 6 memory-buffer-too-small (2 6)) \
             t t)"
    );
}

#[test]
fn test_module_string_siblings_intern_make_doc_funcall() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "module-test_module_string_siblings_intern_make_doc_funcall",
    )
    .expect("create owned module fixture");
    let so_path = build_test_module(&scratch);
    let so_path_str = so_path.to_str().unwrap();
    let mut eval = setup_eval();
    assert_eq!(
        eval_str(&mut eval, &format!("(module-load {:?})", so_path_str)),
        "OK t"
    );

    let form = r#"(let* ((inspect (lambda (s)
                       (list (multibyte-string-p s) (length s) (string-bytes s)
                             (vconcat s))))
           (try (lambda (f)
                  (condition-case err
                      (list 'ok (funcall f))
                    (error (list 'err (car err)
                                 (mapcar (lambda (x)
                                           (if (stringp x)
                                               (list 'str (multibyte-string-p x)
                                                     (string-bytes x) (vconcat x))
                                             x))
                                         (cdr err))))))))
      (list
       ;; make_string: empty, surrogate, invalid raw byte, over-Unicode, negative len
       (funcall inspect (mod-test-make-string-from-bytes []))
       (funcall inspect (mod-test-make-string-from-bytes [#xed #xa0 #x80]))
       (funcall try (lambda () (mod-test-make-string-from-bytes [#xff])))
       (funcall try (lambda () (mod-test-make-string-from-bytes [#xf4 #x90 #x80 #x80])))
       (funcall try (lambda () (mod-test-make-string-from-bytes [] -1)))
       ;; make_unibyte_string: high bytes + NUL, negative len
       (funcall inspect (mod-test-make-unibyte-from-bytes [0 128 233 255]))
       (funcall try (lambda () (mod-test-make-unibyte-from-bytes [] -1)))
       ;; intern: non-ASCII UTF-8 bytes and raw 0xFF stay unibyte symbol names
       (funcall inspect (symbol-name (mod-test-intern-bytes [#xc3 #xa9])))
       (funcall inspect (symbol-name (mod-test-intern-bytes [#xff])))
       ;; make_function docstring: surrogate accepted, invalid 0xFF signals multibyte payload
       (funcall inspect (documentation (mod-test-make-fn-doc-bytes [#xed #xa0 #x80])))
       (funcall try (lambda () (mod-test-make-fn-doc-bytes [#xff])))
       ;; funcall: unibyte high-byte string round-trips intact
       (funcall inspect (mod-test-funcall-1 #'identity (unibyte-string 128 233 255)))))"#;

    let result = eval_str(&mut eval, form);
    assert_eq!(
        result,
        "OK ((t 0 0 []) \
             (t 1 3 [55296]) \
             (err wrong-type-argument (utf-8-string-p (str t 2 [4194303]))) \
             (err wrong-type-argument (utf-8-string-p (str t 4 [1114112]))) \
             (err overflow-error nil) \
             (nil 4 4 [0 128 233 255]) \
             (err overflow-error nil) \
             (nil 2 2 [195 169]) \
             (nil 1 1 [255]) \
             (t 1 3 [55296]) \
             (err wrong-type-argument (utf-8-string-p (str t 2 [4194303]))) \
             (nil 3 3 [128 233 255]))"
    );
}
