//! GNU Emacs 31.1 parity for Round 12 functional behavioral divergences.
//!
//! Round 12 records valid-input Elisp operations whose return values or
//! signaled errors still diverge from the attested linux-gtk3 oracle at
//! mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.  The
//! checked-in expectations are GNU's printed results from that oracle.
//! These tests currently fail on NEO Emacs `main` because the observed
//! results still diverge.

use crate::common::assert_oracle_parity_expect;

/// GNU `prin1-to-string` prints into the hidden buffer named `" prin1"`
/// (`src/buffer.c:4924-4925`, `src/print.c:822-828`).  While that buffer is
/// current, `print_prepare` binds `print-escape-nonascii` for a multibyte
/// destination (`src/print.c:147-151`, `src/print.c:175-177`).  A variable
/// watcher therefore observes buffer name `" prin1"`.
#[test]
fn oracle_prin1_to_string_watcher_sees_prin1_buffer() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'print-escape-nonascii
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen (buffer-name)))))
  (prin1-to-string "a")
  seen)"#;
    let expect = expect_test::expect![[r#""OK \" prin1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `error-message-string` prints through the same `" prin1"` buffer
/// (`src/print.c:1055-1061`).  For an error whose data must be printed,
/// `print_prepare` binds `print-escape-nonascii`, so a watcher observes
/// buffer name `" prin1"`.
#[test]
fn oracle_error_message_string_watcher_sees_prin1_buffer() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'print-escape-nonascii
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen (buffer-name)))))
  (error-message-string '(wrong-type-argument stringp 1))
  seen)"#;
    let expect = expect_test::expect![[r#""OK \" prin1\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `signal_before_change` binds `inhibit-modification-hooks` while it
/// runs change hooks (`src/insdel.c:2325`).  A watcher therefore sees that
/// binding during `insert`.
#[test]
fn oracle_insert_binds_inhibit_modification_hooks() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'inhibit-modification-hooks
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen t))))
  (with-temp-buffer
    (insert "abc")
    (insert "d"))
  seen)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `call-process` binds `inhibit-modification-hooks` while it decodes
/// process output into the current buffer (`src/callproc.c:855-857`).
#[test]
fn oracle_call_process_decode_binds_inhibit_modification_hooks() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'inhibit-modification-hooks
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen t))))
  (with-temp-buffer
    (let ((coding-system-for-read 'utf-8))
      (call-process "printf" nil t nil "é"))
    seen))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU process output decoding binds `inhibit-modification-hooks` before
/// `decode_coding_c_string` (`src/process.c:6501-6503`).
#[test]
fn oracle_make_process_decode_binds_inhibit_modification_hooks() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'inhibit-modification-hooks
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen t))))
  (let ((p (make-process :name "r12-decode"
                         :command '("printf" "é")
                         :buffer (current-buffer)
                         :coding 'utf-8)))
    (while (process-live-p p)
      (accept-process-output p 1))
    (accept-process-output nil 0.1)
    seen))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU coding conversion into a buffer binds `inhibit-modification-hooks`
/// so nested change functions do not run from `produce_annotation`
/// (`src/coding.c:7374-7376`).
#[test]
fn oracle_encode_coding_region_binds_inhibit_modification_hooks() {
    let form = r#"(with-temp-buffer
  (insert "café")
  (let ((seen nil))
    (add-variable-watcher 'inhibit-modification-hooks
      (lambda (_sym _new op _where)
        (when (eq op 'let) (setq seen t))))
    (encode-coding-region 1 5 'utf-8)
    seen))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `replace-buffer-contents` binds `inhibit-modification-hooks` after
/// announcing one modification for the replaced region
/// (`src/editfns.c:2147-2151`).
#[test]
fn oracle_replace_buffer_contents_binds_inhibit_modification_hooks() {
    let form = r#"(let ((src (generate-new-buffer " r12-src")))
  (unwind-protect
      (progn
        (with-current-buffer src (insert "hello there"))
        (with-temp-buffer
          (insert "hello world")
          (let ((seen nil))
            (add-variable-watcher 'inhibit-modification-hooks
              (lambda (_sym _new op _where)
                (when (eq op 'let) (setq seen t))))
            (replace-buffer-contents src)
            seen)))
    (kill-buffer src)))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `temp_output_buffer_setup`, used by `with-output-to-string`, binds
/// `inhibit-modification-hooks` before erasing the output buffer
/// (`src/print.c:610-612`).
#[test]
fn oracle_with_output_to_string_binds_inhibit_modification_hooks() {
    let form = r#"(let ((seen nil))
  (add-variable-watcher 'inhibit-modification-hooks
    (lambda (_sym _new op _where)
      (when (eq op 'let) (setq seen t))))
  (with-output-to-string (princ "a"))
  seen)"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}
