use super::*;

/// #949: GNU's GT_NOCREATE goes through w32.c::stat_worker, which reports
/// invalid native names as ENOENT. Name generation keeps the exact spelling;
/// actually creating a file or directory still rejects the invalid name.
#[test]
fn windows_make_temp_name_preserves_invalid_filename_prefixes() {
    crate::test_utils::init_test_tracing();
    let directory = workspace_temp_dir();
    let invalid = directory.path().join("*dirvish-batch*probe");
    assert_eq!(
        fs::symlink_metadata(&invalid)
            .expect_err("Win32 must reject the control filename")
            .raw_os_error(),
        Some(123),
        "the regression must exercise ERROR_INVALID_NAME"
    );

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    for prefix in ["*dirvish-batch*", "question?"] {
        let full_name = directory.path().join(prefix).display().to_string();
        for (operation, result) in [
            (
                "file-exists-p",
                builtin_file_exists_p(&mut eval, vec![Value::string(&full_name)]),
            ),
            (
                "file-attributes",
                crate::emacs_core::dired::builtin_file_attributes(
                    &mut eval,
                    vec![Value::string(&full_name)],
                ),
            ),
            (
                "file-directory-p",
                builtin_file_directory_p(&mut eval, vec![Value::string(&full_name)]),
            ),
            (
                "file-symlink-p",
                builtin_file_symlink_p(&mut eval, vec![Value::string(&full_name)]),
            ),
        ] {
            assert_eq!(
                result.expect(operation),
                Value::NIL,
                "{operation}: {full_name}"
            );
        }
        let expanded =
            builtin_expand_file_name(&mut eval, vec![Value::string(&full_name), Value::NIL])
                .expect("expand-file-name is a spelling operation, not a stat");
        assert!(expanded.as_utf8_str().unwrap().ends_with(prefix));
        eprintln!(
            "#949 predicate audit {prefix:?}: exists=nil attributes=nil directory=nil symlink=nil; expand preserves prefix"
        );
    }
    for prefix in [
        "*dirvish-batch*",
        "question?",
        "pipe|",
        "less<",
        "greater>",
        "quote\"",
        "colon:",
    ] {
        let name = builtin_make_temp_name(&eval, vec![Value::string(prefix)])
            .expect("make-temp-name must preserve a non-file prefix")
            .as_utf8_str()
            .expect("ASCII prefix and suffix")
            .to_owned();
        assert!(name.starts_with(prefix), "prefix changed: {name:?}");
        assert_eq!(name.len(), prefix.len() + 6);
        assert!(
            name[prefix.len()..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        );

        let full_prefix = directory.path().join(prefix).display().to_string();
        let suffix = ".suffix";
        let result = builtin_make_temp_file_internal(
            &mut eval,
            vec![
                Value::string(&full_prefix),
                Value::fixnum(0),
                Value::string(suffix),
                Value::NIL,
            ],
        )
        .expect("shared DIR-FLAG zero mode must only generate a name");
        let name = result.as_utf8_str().expect("ASCII path");
        assert!(name.starts_with(&full_prefix));
        assert!(name.ends_with(suffix));
        assert_eq!(name.len(), full_prefix.len() + 6 + suffix.len());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);

        for kind in [Value::NIL, Value::T] {
            builtin_make_temp_file_internal(
                &mut eval,
                vec![
                    Value::string(&full_prefix),
                    kind,
                    Value::string(""),
                    Value::NIL,
                ],
            )
            .expect_err("actual file and directory creation must still fail");
        }
    }
}

fn workspace_temp_dir() -> tempfile::TempDir {
    let parent = crate::test_utils::workspace_root()
        .as_path()
        .join("target")
        .join("neovm-core-fileio-tests");
    std::fs::create_dir_all(&parent).expect("create workspace test directory");
    tempfile::Builder::new()
        .prefix("windows-fileio-")
        .tempdir_in(parent)
        .expect("create Windows fileio fixture")
}

/// GNU opens the target with FILE_WRITE_ATTRIBUTES rather than generic write
/// access (src/w32.c:5998-6034), so the Windows read-only attribute does not
/// prevent `set-file-times' from updating timestamps.
#[test]
fn windows_set_file_times_does_not_require_content_write_access() {
    crate::test_utils::init_test_tracing();
    let directory = workspace_temp_dir();
    let file = directory.path().join("read-only.txt");
    std::fs::write(&file, "contents").expect("create file-time fixture");

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let file_name = Value::string(file.display().to_string());
    builtin_set_file_modes(
        &mut eval,
        vec![file_name, Value::fixnum(0), Value::symbol("nofollow")],
    )
    .expect("make fixture read-only");

    let result = builtin_set_file_times(
        &mut eval,
        vec![file_name, Value::fixnum(0), Value::symbol("nofollow")],
    );

    // Restore writability before asserting so a red test still cleans up on
    // Windows, where deleting a read-only file can otherwise fail.
    builtin_set_file_modes(
        &mut eval,
        vec![file_name, Value::fixnum(0o600), Value::symbol("nofollow")],
    )
    .expect("restore fixture writability");
    assert_eq!(result.expect("set times on read-only file"), Value::T);
}

/// GNU's Windows implementation treats an existing directory as writable,
/// including the trailing-separator form produced by `file-name-directory`,
/// even though opening that directory as a regular file for content writes is
/// invalid (`src/fileio.c:Ffile_writable_p`).  `backup-buffer` relies on this
/// contract to select rename-based backups.
#[test]
fn windows_file_writable_p_accepts_existing_directory_forms() {
    crate::test_utils::init_test_tracing();
    let directory = workspace_temp_dir();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();

    for directory_name in [
        directory.path().display().to_string(),
        format!("{}/", directory.path().display()),
    ] {
        let result = builtin_file_writable_p(&mut eval, vec![Value::string(directory_name)])
            .expect("query directory writability");
        assert_eq!(result, Value::T);
    }
}

/// CopyFileW preserves the source modification time.  GNU explicitly resets
/// both destination timestamps to now when copy-file's KEEP-TIME argument is
/// nil (`src/w32.c:w32_copy_file`), so the default copy must not retain an old
/// source timestamp.
#[test]
fn windows_copy_file_without_keep_time_refreshes_timestamps() {
    crate::test_utils::init_test_tracing();
    let directory = workspace_temp_dir();
    let source = directory.path().join("source.txt");
    let destination = directory.path().join("destination.txt");
    std::fs::write(&source, "contents").expect("create copy source");

    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(86_400);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&source)
        .expect("open copy source")
        .set_times(
            std::fs::FileTimes::new()
                .set_accessed(old)
                .set_modified(old),
        )
        .expect("age copy source");

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    builtin_copy_file(
        &mut eval,
        vec![
            Value::string(source.display().to_string()),
            Value::string(destination.display().to_string()),
        ],
    )
    .expect("copy file without KEEP-TIME");

    let destination_modified = std::fs::metadata(&destination)
        .expect("stat copied file")
        .modified()
        .expect("copied file modification time");
    assert!(
        destination_modified > old + std::time::Duration::from_secs(86_400),
        "copy-file retained the source timestamp despite nil KEEP-TIME: \
         source={old:?}, destination={destination_modified:?}"
    );
}

/// Regression for GitHub #917: Win32 `ERROR_NOT_SAME_DEVICE` (17) collides with
/// UCRT POSIX `EEXIST` (17).  `is_cross_device_rename_error` must translate it
/// via `Errno::from_io` to `EXDEV` and run GNU `Frename_file`'s copy-then-delete
/// fallback (`src/fileio.c:2813-2849`, `src/w32.c:4873-4885`) for both regular
/// files and directories, while still refusing to overwrite an existing
/// destination with `file-already-exists` when `ok_if_exists` is false.
#[test]
fn windows_rename_file_cross_device_error_not_same_device_takes_copy_fallback() {
    const ERROR_NOT_SAME_DEVICE: i32 = 17;

    crate::test_utils::init_test_tracing();
    let directory = workspace_temp_dir();

    // 1. Regular file across drives: copy fallback writes destination and deletes source.
    let src = directory.path().join("cross-drive-src.txt");
    let dst = directory.path().join("cross-drive-dst.txt");
    fs::write(&src, b"cross-drive payload").expect("write regular source");
    rename_path_with_cross_device_fallback(&src, &dst, false, |from, to| {
        assert_eq!(from, src.as_path());
        assert_eq!(to, dst.as_path());
        Err(io::Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE))
    })
    .expect("ERROR_NOT_SAME_DEVICE must trigger copy-then-delete fallback");
    assert!(!src.exists(), "source must be removed after fallback copy");
    assert_eq!(
        fs::read(&dst).expect("read copied destination"),
        b"cross-drive payload"
    );

    // 2. Existing destination with ok_if_exists = true overwrites destination and removes source.
    let src_overwrite = directory.path().join("overwrite-src.txt");
    fs::write(&src_overwrite, b"updated payload").expect("write overwrite source");
    rename_path_with_cross_device_fallback(&src_overwrite, &dst, true, |_, _| {
        Err(io::Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE))
    })
    .expect("ok_if_exists=true must overwrite existing destination on EXDEV fallback");
    assert!(!src_overwrite.exists());
    assert_eq!(
        fs::read(&dst).expect("read overwritten destination"),
        b"updated payload"
    );

    // 3. Existing destination with ok_if_exists = false refuses with file-already-exists.
    let src_blocked = directory.path().join("blocked-src.txt");
    fs::write(&src_blocked, b"do not overwrite").expect("write blocked source");
    let err = rename_path_with_cross_device_fallback(&src_blocked, &dst, false, |_, _| {
        Err(io::Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE))
    })
    .expect_err("ok_if_exists=false must reject existing destination");
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert!(src_blocked.exists(), "blocked source must remain intact");
    assert_eq!(
        fs::read(&dst).expect("destination must remain untouched"),
        b"updated payload"
    );

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let flow =
        signal_file_action_error_value(err, "Renaming", Value::string(dst.display().to_string()));
    match flow.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "file-already-exists"),
        other => panic!("expected file-already-exists signal, got {other:?}"),
    }
    let builtin_err = builtin_rename_file(
        &mut eval,
        vec![
            Value::string(src_blocked.display().to_string()),
            Value::string(dst.display().to_string()),
        ],
    )
    .expect_err("builtin rename-file with nil ok-if-already-exists must signal");
    match builtin_err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "file-already-exists"),
        other => panic!("expected file-already-exists signal from builtin, got {other:?}"),
    }

    // 4. Directory source across drives: recursive copy-directory then delete-directory
    // (GNU src/fileio.c:2826-2827, 2844-2845; src/w32.c:4873-4885).
    let src_dir = directory.path().join("src-dir");
    let nested_dir = src_dir.join("nested");
    let dst_dir = directory.path().join("dst-dir");
    fs::create_dir_all(&nested_dir).expect("create source directory tree");
    fs::write(nested_dir.join("leaf.txt"), b"dir payload").expect("write nested file");
    rename_path_with_cross_device_fallback(&src_dir, &dst_dir, false, |_, _| {
        Err(io::Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE))
    })
    .expect("cross-device directory rename must recursively copy then delete source");
    assert!(!src_dir.exists(), "source directory must be removed");
    assert!(dst_dir.is_dir(), "destination directory must exist");
    assert_eq!(
        fs::read(dst_dir.join("nested").join("leaf.txt")).expect("read copied nested file"),
        b"dir payload"
    );
}
