//! GNU Emacs 31.1 parity for valid-input divergences, round 20.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::assert_oracle_parity_expect;

/// GNU `file-attributes` (`src/dired.c:953-968`, `src/dired.c:1108-1131`)
/// stores an `ls -l` mode string produced by `filemodestring`
/// (`lib/filemode.c:25-55`).  A character device such as `/dev/null`
/// therefore starts with `c`, and `file-attribute-modes`
/// (`lisp/files.el:9247-9250`) returns that string.
#[test]
fn oracle_file_attribute_modes_dev_null_is_character_device() {
    if !std::path::Path::new("/dev/null").exists() {
        eprintln!("skipping /dev/null mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/null")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `filemodestring` (`lib/filemode.c:54-55`) likewise marks the
/// character device `/dev/zero` with a leading `c`.
#[test]
fn oracle_file_attribute_modes_dev_zero_is_character_device() {
    if !std::path::Path::new("/dev/zero").exists() {
        eprintln!("skipping /dev/zero mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/zero")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Ffile_attributes` (`src/dired.c:1102-1108`) still formats the
/// mode string with `filemodestring` when ID-FORMAT is `string`.
/// `/dev/null` therefore still reports `crw-rw-rw-`.
#[test]
fn oracle_file_attribute_modes_dev_null_string_ids_keep_type() {
    if !std::path::Path::new("/dev/null").exists() {
        eprintln!("skipping /dev/null string-id mode check: device node is absent");
        return;
    }
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/null" 'string)) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attribute-modes` (`lisp/files.el:9247-9250`) returns the
/// ten-character mode string.  The first character of `/dev/null` is
/// `c` (`lib/filemode.c:54-55`).
#[test]
fn oracle_file_attribute_modes_dev_null_type_letter_is_c() {
    let form = r#"(aref (file-attribute-modes (file-attributes "/dev/null")) 0)"#;
    let expect = expect_test::expect![[r#""OK 99""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `filemodestring` (`lib/filemode.c:58-59`) marks a FIFO with a
/// leading `p`.  A freshly created named pipe therefore reports a mode
/// string that starts with `p`.
#[test]
fn oracle_file_attribute_modes_fifo_is_named_pipe() {
    let form = r#"(let ((dir (make-temp-file "r20fifo" t)))
  (unwind-protect
      (progn
        (call-process "mkfifo" nil nil nil (expand-file-name "fifo" dir))
        (file-attribute-modes (file-attributes (expand-file-name "fifo" dir))))
    (delete-directory dir t)))"#;
    let expect = expect_test::expect![[r#""OK \"prw-r--r--\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attribute-modes` (`lisp/files.el:9247-9250`) returns the
/// FIFO mode string whose first character is `p`
/// (`lib/filemode.c:58-59`).
#[test]
fn oracle_file_attribute_modes_fifo_type_letter_is_p() {
    let form = r#"(let ((dir (make-temp-file "r20fifo" t)))
  (unwind-protect
      (progn
        (call-process "mkfifo" nil nil nil (expand-file-name "fifo" dir))
        (aref (file-attribute-modes (file-attributes (expand-file-name "fifo" dir))) 0))
    (delete-directory dir t)))"#;
    let expect = expect_test::expect![[r#""OK 112""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `filemodestring` (`lib/filemode.c:62-63`) marks a socket with a
/// leading `s`.  A local server socket therefore reports a mode string
/// that starts with `s`.
#[test]
fn oracle_file_attribute_modes_unix_socket_is_socket() {
    let form = r#"(let* ((dir (make-temp-file "r20sock" t))
       (path (expand-file-name "sock" dir)))
  (unwind-protect
      (progn
        (make-network-process :name "r20sock" :family 'local :server t :service path)
        (file-attribute-modes (file-attributes path)))
    (ignore-errors (delete-process "r20sock"))
    (delete-directory dir t)))"#;
    let expect = expect_test::expect![[r#""OK \"srwxr-xr-x\"""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `file-attribute-modes` (`lisp/files.el:9247-9250`) returns the
/// socket mode string whose first character is `s`
/// (`lib/filemode.c:62-63`).
#[test]
fn oracle_file_attribute_modes_unix_socket_type_letter_is_s() {
    let form = r#"(let* ((dir (make-temp-file "r20sock" t))
       (path (expand-file-name "sock" dir)))
  (unwind-protect
      (progn
        (make-network-process :name "r20sock" :family 'local :server t :service path)
        (aref (file-attribute-modes (file-attributes path)) 0))
    (ignore-errors (delete-process "r20sock"))
    (delete-directory dir t)))"#;
    let expect = expect_test::expect![[r#""OK 115""#]];
    assert_oracle_parity_expect(form, expect);
}
