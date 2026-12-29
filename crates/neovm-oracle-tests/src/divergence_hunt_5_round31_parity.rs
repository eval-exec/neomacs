//! GNU Emacs 31.1 parity for runtime divergences, round 31.
//!
//! Each case is a deterministic `--batch -Q` form.  The checked-in
//! expectations are GNU's printed results from the attested linux-gtk3
//! oracle at mirror commit `a360712c9d272d950d8d8255ef74570f7e90b7d9`.

use crate::common::{assert_oracle_parity_expect, assert_oracle_parity_with_case_workdir_expect};

/// GNU `inflate` returns `Z_STREAM_END` at the end of the first gzip
/// member (`src/decompress.c:315-318`).  A second concatenated member
/// is left unused, so ALLOW-PARTIAL still reports success and the
/// buffer holds only the first payload.
#[test]
fn oracle_zlib_decompress_region_concatenated_gzip_keeps_first_member() {
    let form = r#"(let ((z (with-temp-buffer
             (set-buffer-multibyte nil)
             (call-process-region "hello" nil "gzip" nil t)
             (buffer-string))))
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert z z)
    (list (zlib-decompress-region (point-min) (point-max) t)
          (equal (buffer-string) "hello"))))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// The same first-member stop happens when ALLOW-PARTIAL is omitted.
/// Two gzip members with payloads `aa` and `bb` leave the buffer as
/// `"aa"`.
#[test]
fn oracle_zlib_decompress_region_concatenated_gzip_aa_bb_keeps_aa() {
    let form = r#"(let ((a (with-temp-buffer
             (set-buffer-multibyte nil)
             (call-process-region "aa" nil "gzip" nil t)
             (buffer-string)))
      (b (with-temp-buffer
           (set-buffer-multibyte nil)
           (call-process-region "bb" nil "gzip" nil t)
           (buffer-string))))
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert a b)
    (list (zlib-decompress-region (point-min) (point-max))
          (equal (buffer-string) "aa"))))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// Concatenated gzip members also succeed without ALLOW-PARTIAL,
/// because `Z_STREAM_END` is treated as complete success
/// (`src/decompress.c:318-324`).
#[test]
fn oracle_zlib_decompress_region_concatenated_gzip_succeeds_without_partial() {
    let form = r#"(let ((z (with-temp-buffer
             (set-buffer-multibyte nil)
             (call-process-region "hello" nil "gzip" nil t)
             (buffer-string))))
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (insert z z)
    (list (zlib-decompress-region (point-min) (point-max))
          (equal (buffer-string) "hello"))))"#;
    let expect = expect_test::expect![[r#""OK (t t)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fobarrayp` (`src/lread.c:5109-5113`) returns t only for an
/// obarray object.  The empty vector `[]` is not an obarray.
#[test]
fn oracle_obarrayp_empty_vector_is_nil() {
    let form = r#"(obarrayp [])"#;
    let expect = expect_test::expect![[r#""OK nil""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fsqlite_open` (`src/sqlite.c:307-308`) expands a non-nil FILE
/// with `expand-file-name`.  The string `":memory:"` is therefore a
/// file path, and `print_object` (`src/print.c:2110-2121`) prints that
/// expanded name.
#[test]
fn oracle_sqlite_open_memory_string_prints_expanded_path() {
    let form = r#"(let ((db (sqlite-open ":memory:")))
  (unwind-protect
      (and (string-match-p "name=.*/:memory:" (prin1-to-string db)) t)
    (ignore-errors (sqlite-close db))
    (ignore-errors (delete-file (expand-file-name ":memory:")))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_with_case_workdir_expect(form, expect);
}

/// GNU `Fsqlite_open` (`src/sqlite.c:307-308`) stores the expanded
/// FILE name.  An absolute path is printed after `name=`.
#[test]
fn oracle_sqlite_open_tmp_file_prints_expanded_path() {
    let form = r#"(let ((path (make-temp-file "hunt31-oracle" nil ".sqlite")))
  (unwind-protect
      (and (string-match-p
            (concat "name=" (regexp-quote path))
            (prin1-to-string (sqlite-open path)))
           t)
    (ignore-errors (delete-file path))))"#;
    let expect = expect_test::expect![[r#""OK t""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `xd_get_connection_address` (`src/dbusbind.c:1033-1040`)
/// signals `dbus-error` with the bus when no connection is
/// registered.  `XD_SIGNAL2` (`src/dbusbind.c:75-81`) includes
/// `:system` in the error data.
#[test]
fn oracle_dbus_get_unique_name_system_error_includes_bus() {
    let form = r#"(condition-case err
    (dbus-get-unique-name :system)
  (dbus-error err))"#;
    let expect = expect_test::expect![[r#""OK (dbus-error \"No connection to bus\" :system)""#]];
    assert_oracle_parity_expect(form, expect);
}

/// GNU `Fdbus_message_internal` (`src/dbusbind.c:1373`) checks the
/// message type with `CHECK_FIXNAT`, which signals `wholenump`.
#[test]
fn oracle_dbus_message_internal_rejects_non_wholenump_type() {
    let form = r#"(condition-case err
    (dbus-message-internal :system "org.freedesktop.DBus" "/"
                           "org.freedesktop.DBus" "GetId")
  (error err))"#;
    let expect = expect_test::expect![[r#""OK (wrong-type-argument wholenump :system)""#]];
    assert_oracle_parity_expect(form, expect);
}
