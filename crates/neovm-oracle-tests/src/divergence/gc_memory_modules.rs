//! Divergence tests: gc, memory info, dump-emacs, dynamic-modules.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn divergence_gc_functions() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'garbage-collect)
  (fboundp 'memory-info)
  (fboundp 'memory-use-counts)
  (consp (garbage-collect))
  (consp (memory-use-counts)))"#,
        expect,
    );
}

#[test]
fn divergence_gc_cons_threshold() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (integerp gc-cons-threshold)
  (> gc-cons-threshold 0)
  (integerp gc-cons-percentage)
  (>= gc-cons-percentage 0.0))"#,
        expect,
    );
}

#[test]
fn divergence_gc_elapsed() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (integerp gcs-done)
  (>= gcs-done 0)
  (numberp gc-elapsed)
  (>= gc-elapsed 0))"#,
        expect,
    );
}

#[test]
fn divergence_dynamic_modules() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil t t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (featurep 'dynamic-modules)
  (fboundp 'module-load)
  (fboundp 'load))"#,
        expect,
    );
}

#[test]
fn module_copy_string_contents_and_siblings_parity() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static BUILD_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = BUILD_SEQ.fetch_add(1, Ordering::Relaxed);
    let scratch = tempfile::tempdir().expect("create owned module parity fixture");
    let module_dir = neomacs_infra::crate_root!()
        .parent()
        .expect("crates dir")
        .join("neovm-core/tests/test-module");
    let target_dir = scratch.path().join(format!(
        "neovm-oracle-test-module-target-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&target_dir);
    let status = Command::new("cargo")
        .args(["build", "--release", "--target-dir"])
        .arg(&target_dir)
        .current_dir(&module_dir)
        .status()
        .expect("build test-module cdylib for oracle parity");
    assert!(status.success(), "test-module build failed");

    let release_dir = target_dir.join("release");
    let artifact: PathBuf = std::fs::read_dir(&release_dir)
        .expect("read release dir")
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n.starts_with("libneovm_test_module")
                    && (n.ends_with(".so") || n.ends_with(".dylib"))
            })
        })
        .expect("test-module cdylib artifact");
    let name = artifact
        .file_name()
        .expect("cdylib filename")
        .to_string_lossy()
        .into_owned();
    let module_path = scratch.path().join(format!(
        "neovm-oracle-test-module-{}-{seq}-{name}",
        std::process::id()
    ));
    neomacs_atomic_publish::publish_staged_path(&artifact, &module_path)
        .expect("move test-module cdylib");
    let _ = std::fs::remove_dir_all(&target_dir);

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(module_path.clone());

    let module_path_str = module_path.to_str().expect("utf-8 module path");
    let form = format!(
        r#"(progn
  (module-load {module_path_str:?})
  (let* ((inspect (lambda (s)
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
     ;; copy_string_contents: unibyte, NUL, high bytes, UTF-8-in-unibyte, multibyte, surrogate
     (funcall inspect (mod-test-copy-string-to-unibyte "hello"))
     (funcall inspect (mod-test-copy-string-to-unibyte (concat "a" "\0" "b")))
     (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 97 0 98)))
     (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 128)))
     (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 233)))
     (funcall inspect (mod-test-copy-string-to-unibyte (unibyte-string 255)))
     (funcall inspect (mod-test-copy-string-to-unibyte (encode-coding-string "◐" 'utf-8)))
     (funcall inspect (mod-test-copy-string-to-unibyte "◐"))
     (funcall inspect (mod-test-copy-string-to-unibyte (string #xd800)))
     ;; copy_string_contents: multibyte raw-byte, over-Unicode, non-string, short buffer, 1 MiB
     (funcall try (lambda ()
                    (mod-test-copy-string-to-unibyte
                     (decode-coding-string (unibyte-string 255) 'utf-8))))
     (funcall try (lambda () (mod-test-copy-string-to-unibyte (string ?a #x3fffff ?b))))
     (funcall try (lambda () (mod-test-copy-string-to-unibyte (string #x110000))))
     (funcall try (lambda () (mod-test-copy-string-to-unibyte 42)))
     (mod-test-copy-string-short-buf "hello" 2)
     (get 'memory-buffer-too-small 'error-conditions)
     (equal (mod-test-copy-string-to-unibyte big-uni) big-uni)
     (equal (mod-test-copy-string-to-unibyte big-multi)
            (encode-coding-string big-multi 'utf-8))
     ;; siblings: make_string, make_unibyte_string, intern, make_function docstring, funcall
     (funcall inspect (mod-test-make-string-from-bytes []))
     (funcall inspect (mod-test-make-string-from-bytes [#xed #xa0 #x80]))
     (funcall try (lambda () (mod-test-make-string-from-bytes [#xff])))
     (funcall try (lambda () (mod-test-make-string-from-bytes [#xf4 #x90 #x80 #x80])))
     (funcall try (lambda () (mod-test-make-string-from-bytes [] -1)))
     (funcall inspect (mod-test-make-unibyte-from-bytes [0 128 233 255]))
     (funcall try (lambda () (mod-test-make-unibyte-from-bytes [] -1)))
     (funcall inspect (symbol-name (mod-test-intern-bytes [#xc3 #xa9])))
     (funcall inspect (symbol-name (mod-test-intern-bytes [#xff])))
     (funcall inspect (documentation (mod-test-make-fn-doc-bytes [#xed #xa0 #x80])))
     (funcall try (lambda () (mod-test-make-fn-doc-bytes [#xff])))
     (funcall inspect (mod-test-funcall-1 #'identity (unibyte-string 128 233 255))))))"#
    );

    let expect = expect_test::expect![[
        r#""OK ((nil 5 5 [104 101 108 108 111]) (nil 3 3 [97 0 98]) (nil 3 3 [97 0 98]) (nil 1 1 [128]) (nil 1 1 [233]) (nil 1 1 [255]) (nil 3 3 [226 151 144]) (nil 3 3 [226 151 144]) (nil 3 3 [237 160 128]) (err wrong-type-argument (unicode-string-p (str t 2 [4194303]))) (err wrong-type-argument (unicode-string-p (str t 4 [97 4194303 98]))) (err wrong-type-argument (unicode-string-p (str t 4 [1114112]))) (err wrong-type-argument (stringp 42)) (nil 6 memory-buffer-too-small (2 6)) (memory-buffer-too-small error) t t (t 0 0 []) (t 1 3 [55296]) (err wrong-type-argument (utf-8-string-p (str t 2 [4194303]))) (err wrong-type-argument (utf-8-string-p (str t 4 [1114112]))) (err overflow-error nil) (nil 4 4 [0 128 233 255]) (err overflow-error nil) (nil 2 2 [195 169]) (nil 1 1 [255]) (t 1 3 [55296]) (err wrong-type-argument (utf-8-string-p (str t 2 [4194303]))) (nil 3 3 [128 233 255]))""#
    ]];
    crate::common::assert_oracle_parity_expect(&form, expect);
}

#[test]
fn divergence_dump_emacs() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'dump-emacs)
  (fboundp 'dump-mode)
  (fboundp 'pdumper-load))"#,
        expect,
    );
}

#[test]
fn divergence_pure_functions() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil nil nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (fboundp 'purecopy)
  (fboundp 'make-pure-string)
  (fboundp 'pure?)
  (listp pure-bytes-used))"#,
        expect,
    );
}

#[test]
fn divergence_memory_limits() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t t t t nil)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (integerp most-positive-fixnum)
  (integerp most-negative-fixnum)
  (> most-positive-fixnum 0)
  (< most-negative-fixnum 0)
  (= (1+ most-positive-fixnum) most-negative-fixnum))"#,
        expect,
    );
}

#[test]
fn divergence_bool_vector_ops() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""ERR (void-function bool-vector-count-matches)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((a (make-bool-vector 8 t))
        (b (make-bool-vector 8 nil)))
  (aset b 0 t)
  (aset b 3 t)
  (aset b 7 t)
  (list (bool-vector-count-matches a t)
        (bool-vector-count-matches b t)
        (bool-vector-count-matches a nil)
        (bool-vector-count-matches b nil)))"#,
        expect,
    );
}

#[test]
fn divergence_record_type_p() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t 4 cl-struct-tag 1 2 3)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(let ((r (record 'cl-struct-tag 1 2 3)))
  (list (recordp r)
        (length r)
        (aref r 0)
        (aref r 1)
        (aref r 2)
        (aref r 3)))"#,
        expect,
    );
}

#[test]
fn divergence_compiled_function_p() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let expect = expect_test::expect![[r#""OK (t nil nil t)""#]];
    crate::common::assert_oracle_parity_expect(
        r#"(list
  (compiled-function-p (symbol-function 'car))
  (compiled-function-p (lambda (x) x))
  (compiled-function-p 'not-a-function-xyz)
  (subrp (symbol-function 'car)))"#,
        expect,
    );
}
