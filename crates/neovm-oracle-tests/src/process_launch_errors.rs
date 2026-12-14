//! GNU's process-launch error contract, attested on the pinned oracle.
//!
//! `report_file_errno` chooses the condition from the errno
//! (`src/fileio.c:265-290`). The parent's program search fails before any
//! child exists and reports "Searching for program" with the program
//! (`src/callproc.c:516-526`); a failure after that, in the forked child's
//! `child_setup`/`exec`, reports `CHILD_SETUP_ERROR_DESC` ("Doing vfork",
//! `src/lisp.h:5205-5207`) with no filename (`src/callproc.c:704`,
//! `src/process.c:2307`). `Fmake_process` accepts an absolute non-directory
//! program without searching it (`src/process.c:2025-2038`), so its ENOENT
//! arrives in the child stage.

use crate::common::assert_oracle_parity_expect;

/// A text file with the execute bit set: `openp` accepts it, and the child's
/// `exec` fails with `ENOEXEC`.
const NOEXEC_FORM: &str = r#"
(let ((file (make-temp-file "neo-launch-noexec" nil ".txt")))
  (unwind-protect
      (progn
        (with-temp-file file (insert "not an executable"))
        (set-file-modes file #o755)
        (condition-case err
            (call-process file nil nil nil)
          (error err)))
    (delete-file file)))
"#;

#[test]
fn call_process_enoexec_reports_doing_vfork_file_error() {
    let expect =
        expect_test::expect![[r#""OK (file-error \"Doing vfork\" \"Exec format error\")""#]];
    assert_oracle_parity_expect(NOEXEC_FORM, expect);
}

#[test]
fn call_process_missing_shebang_interpreter_reports_doing_vfork_file_missing() {
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Doing vfork\" \"No such file or directory\")""#
    ]];
    assert_oracle_parity_expect(
        r##"
(let ((file (make-temp-file "neo-launch-shebang" nil ".sh")))
  (unwind-protect
      (progn
        (with-temp-file file (insert "#!/nonexistent/neo-interpreter\n"))
        (set-file-modes file #o755)
        (condition-case err
            (call-process file nil nil nil)
          (error err)))
    (delete-file file)))
"##,
        expect,
    );
}

#[test]
fn call_process_missing_absolute_program_reports_searching_for_program() {
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Searching for program\" \"No such file or directory\" \"/nonexistent/neo-probe-xyz\")""#
    ]];
    assert_oracle_parity_expect(
        r#"
(condition-case err
    (call-process "/nonexistent/neo-probe-xyz" nil nil nil)
  (error err))
"#,
        expect,
    );
}

#[test]
fn make_process_pipe_missing_absolute_program_reports_doing_vfork() {
    let expect = expect_test::expect![[
        r#""OK (file-missing \"Doing vfork\" \"No such file or directory\")""#
    ]];
    assert_oracle_parity_expect(
        r#"
(condition-case err
    (make-process :name "neo-probe-missing"
                  :command '("/nonexistent/neo-probe-xyz")
                  :connection-type 'pipe)
  (error err))
"#,
        expect,
    );
}

#[test]
fn make_process_pipe_enoexec_reports_doing_vfork_file_error() {
    let expect =
        expect_test::expect![[r#""OK (file-error \"Doing vfork\" \"Exec format error\")""#]];
    assert_oracle_parity_expect(
        r#"
(let ((file (make-temp-file "neo-launch-mp" nil ".txt")))
  (unwind-protect
      (progn
        (with-temp-file file (insert "not an executable"))
        (set-file-modes file #o755)
        (condition-case err
            (make-process :name "neo-probe-noexec"
                          :command (list file)
                          :connection-type 'pipe)
          (error err)))
    (delete-file file)))
"#,
        expect,
    );
}
