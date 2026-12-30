#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::*;
#[cfg(unix)]
#[test]
fn vanished_entries_do_not_consume_count_and_the_scan_stops_after_the_next_accepted_entry() {
    crate::test_utils::init_test_tracing();
    let root = crate::test_utils::workspace_root().join("tmp");
    std::fs::create_dir_all(&root).unwrap();
    let dir = tempfile::tempdir_in(root).unwrap();
    std::fs::write(dir.path().join("live"), b"").unwrap();
    std::fs::write(dir.path().join("extra"), b"").unwrap();
    let path = LispString::from_unibyte(dir.path().to_str().unwrap().as_bytes().to_vec());
    let mut ctx = crate::test_utils::new_context();
    let time = crate::emacs_core::timefns::lisp_time_output_from_context(&ctx).unwrap();
    let syntax =
        crate::emacs_core::builtins::search::FastStringMatchSyntax::for_current_buffer(&ctx);
    let args = vec![
        Value::heap_string(path.clone()),
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::NIL,
        Value::fixnum(1),
    ];
    let mut entries = ["gone", "live", "extra", "never-read"].into_iter();
    let mut reads = 0;
    let mut metadata_reads = 0;
    let result = directory_files_and_attributes_from_reader(
        &mut ctx,
        &args,
        &path,
        &crate::emacs_core::fileio::EncodedOsPath::from_encoded_bytes(path.as_bytes()),
        time,
        syntax,
        |_, bytes| Ok(LispString::from_unibyte(bytes.to_vec())),
        |_| {
            reads += 1;
            Ok(entries
                .next()
                .map(|s| LispString::from_unibyte(s.as_bytes().to_vec())))
        },
        |filename| {
            metadata_reads += 1;
            if filename.file_name().unwrap() == "gone" {
                Err(std::io::Error::from_raw_os_error(libc::ENOENT))
            } else {
                std::fs::symlink_metadata(filename)
            }
        },
    )
    .unwrap();
    let rows = list_to_vec(&result).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].cons_car().as_str_owned().as_deref(), Some("live"));
    assert!(rows[0].cons_cdr().is_cons());
    assert_eq!(reads, 3); // GNU checks COUNT after inspecting the next eligible entry.
    assert_eq!(metadata_reads, 3);
}
#[test]
fn metadata_errors_preserve_gnu_error_categories_and_entry_name() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::new_context();
    let time = crate::emacs_core::timefns::lisp_time_output_from_context(&ctx).unwrap();
    let path = std::path::Path::new("/not-accessed/entry");
    let name = LispString::from_unibyte(b"entry".to_vec());
    #[cfg(unix)]
    let missing_codes: &[i32] = &[libc::ENOENT, libc::ENOTDIR];
    #[cfg(windows)]
    let missing_codes: &[i32] = &[
        2,   // ERROR_FILE_NOT_FOUND -> ENOENT (UCRT; w32.c:4155)
        3,   // ERROR_PATH_NOT_FOUND -> ENOENT (GitHub #915; UCRT; w32.c:3804,4156)
        206, // ERROR_FILENAME_EXCED_RANGE -> ENOENT (UCRT)
        267, // ERROR_DIRECTORY -> ErrorKind::NotADirectory -> ENOTDIR
    ];
    for os_code in missing_codes {
        assert!(
            build_file_attributes_with_metadata(
                &mut ctx,
                path,
                FileIdFormat::Integer,
                time,
                &name,
                |_| Err(std::io::Error::from_raw_os_error(*os_code))
            )
            .unwrap()
            .is_none()
        );
    }

    #[cfg(unix)]
    let signal_cases: &[(i32, &str)] = &[
        (libc::EACCES, "permission-denied"),
        (libc::EIO, "file-error"),
        (libc::ELOOP, "file-error"),
    ];
    #[cfg(windows)]
    let signal_cases: &[(i32, &str)] = &[
        (5, "permission-denied"), // ERROR_ACCESS_DENIED -> EACCES
        (1117, "file-error"),     // ERROR_IO_DEVICE -> EIO
        (1921, "file-error"),     // ERROR_CANT_RESOLVE_FILENAME -> ELOOP
    ];
    for (os_code, symbol) in signal_cases {
        let error = build_file_attributes_with_metadata(
            &mut ctx,
            path,
            FileIdFormat::Integer,
            time,
            &name,
            |_| Err(std::io::Error::from_raw_os_error(*os_code)),
        )
        .unwrap_err();
        match error.into_kind() {
            FlowKind::Signal(signal) => {
                assert_eq!(signal.symbol_name(), *symbol);
                assert_eq!(
                    signal.data[0].as_str_owned().as_deref(),
                    Some("Getting attributes")
                );
                assert_eq!(signal.data[2].as_str_owned().as_deref(), Some("entry"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// Regression for GitHub #915 on Windows (and portable contract on all hosts):
/// a path under two missing parent directories fails Win32 metadata/open calls
/// with `ERROR_PATH_NOT_FOUND` (3), NOT `ERROR_FILE_NOT_FOUND` (2).  GNU Emacs
/// maps `ERROR_PATH_NOT_FOUND` to `ENOENT` (`src/w32.c`, `src/fileio.c:325-336`),
/// so `file-attributes`, `file-exists-p`, `file-directory-p`, `file-modes`, and
/// `delete-file-internal` return `nil`, while `insert-file-contents` and
/// `directory-files` signal `file-missing` ("No such file or directory") rather
/// than `file-error` ("No such process", `ESRCH = 3`).
fn assert_missing_parent_dir_file_ops_match_gnu() {
    crate::test_utils::init_test_tracing();
    let dir = tempfile::tempdir().expect("tempdir");
    let nested = dir
        .path()
        .join("missing-parent-1")
        .join("missing-parent-2")
        .join("target.txt");
    let escaped = nested.to_string_lossy().replace('\\', "/");

    let mut ctx = crate::test_utils::new_context();

    assert_eq!(
        ctx.eval_str(&format!(r#"(file-attributes "{escaped}")"#))
            .expect("file-attributes must return nil on missing parent, not signal"),
        Value::NIL
    );
    assert_eq!(
        ctx.eval_str(&format!(r#"(file-exists-p "{escaped}")"#))
            .expect("file-exists-p"),
        Value::NIL
    );
    assert_eq!(
        ctx.eval_str(&format!(r#"(file-directory-p "{escaped}")"#))
            .expect("file-directory-p"),
        Value::NIL
    );
    assert_eq!(
        ctx.eval_str(&format!(r#"(file-modes "{escaped}")"#))
            .expect("file-modes"),
        Value::NIL
    );
    assert_eq!(
        ctx.eval_str(&format!(r#"(delete-file-internal "{escaped}")"#))
            .expect("delete-file-internal"),
        Value::NIL
    );

    for (form, action) in [
        (
            format!(r#"(insert-file-contents "{escaped}")"#),
            "Opening input file",
        ),
        (
            format!(r#"(directory-files "{escaped}")"#),
            "Opening directory",
        ),
    ] {
        let err = ctx
            .eval_str(&form)
            .expect_err("missing parent open must signal file-missing");
        match err {
            crate::emacs_core::error::EvalError::Signal { symbol, data, .. } => {
                assert_eq!(
                    crate::emacs_core::intern::resolve_sym(symbol),
                    "file-missing",
                    "{form} must signal file-missing, not file-error (ESRCH)"
                );
                assert_eq!(data[0].as_str_owned().as_deref(), Some(action));
                assert_eq!(
                    data[1].as_str_owned().as_deref(),
                    Some("No such file or directory")
                );
            }
            other => panic!("expected EvalError::Signal for {form}, got {other:?}"),
        }
    }
}

#[test]
fn missing_parent_dir_file_ops_return_nil_or_file_missing() {
    assert_missing_parent_dir_file_ops_match_gnu();
}

#[cfg(windows)]
#[test]
fn windows_missing_parent_dir_file_ops_map_error_path_not_found_to_enoent() {
    assert_missing_parent_dir_file_ops_match_gnu();
}
