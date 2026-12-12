#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use neovm_eval::emacs_core::eval::Context;
use neovm_system::emacs_core::callproc::*;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};

fn find_bin(name: &str) -> String {
    for dir in ["/bin", "/usr/bin", "/run/current-system/sw/bin"] {
        let path = format!("{dir}/{name}");
        if std::path::Path::new(&path).exists() {
            return path;
        }
    }
    if let Ok(output) = std::process::Command::new("which").arg(name).output()
        && output.status.success()
    {
        return String::from_utf8_lossy(&output.stdout).trim().to_string();
    }
    name.to_string()
}

#[cfg(unix)]
fn raw_temp_path(scratch: &neomacs_test_env::TestScratchDir, label: &[u8]) -> std::path::PathBuf {
    let mut bytes = scratch.path().as_os_str().as_bytes().to_vec();
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(label);
    std::path::PathBuf::from(std::ffi::OsString::from_vec(bytes))
}

#[cfg(unix)]
fn raw_path_value(path: &std::path::Path) -> Value {
    Value::heap_string(LispString::from_unibyte(
        path.as_os_str().as_bytes().to_vec(),
    ))
}

/// The platform file system cannot store a raw-byte name.
///
/// GNU's primitives pass the encoded bytes to the kernel and report the
/// failed call through `report_file_errno` (src/callproc.c:338-340 for the
/// input file, :584-594 for the output file), so the Lisp-visible result is a
/// `file-error` carrying the operation string, the platform `strerror` text
/// and the file name -- never a fabricated success.
#[cfg(unix)]
fn assert_raw_path_file_error(
    flow: neovm_value::error::Flow,
    operation: &str,
    name: &std::path::Path,
) {
    let (symbol, data) = crate::test_utils::signal_data_bytes(flow);
    assert_eq!(symbol, "file-error");
    assert_eq!(
        data[0],
        operation.as_bytes(),
        "GNU report_file_errno operation string"
    );
    assert_eq!(
        data[1],
        crate::emacs_core::errno::emacs_strerror(libc::EILSEQ).as_bytes(),
        "the error text is the platform C library's strerror (EILSEQ)"
    );
    assert_eq!(data.len(), 3, "GNU includes the file name: {data:?}");
    assert_eq!(
        data[2],
        name.as_os_str().as_bytes(),
        "the raw name survives"
    );
}

/// GNU's `report_file_errno` shape for an open-for-read failure.
///
/// `report_file_errno` maps ENOENT to `file-missing` (src/fileio.c:264-283).
/// On APFS GNU 31.1 reaches ENOENT for a raw-byte input name and answers
/// `(file-missing "Opening process input file" "No such file or directory"
/// NAME)`; an output *create* is the one that fails with EILSEQ instead.
#[cfg(unix)]
fn assert_raw_path_missing_file(
    flow: neovm_value::error::Flow,
    operation: &str,
    name: &std::path::Path,
) {
    let (symbol, data) = crate::test_utils::signal_data_bytes(flow);
    assert_eq!(symbol, "file-missing");
    assert_eq!(data[0], operation.as_bytes());
    assert_eq!(data[1], b"No such file or directory");
    assert_eq!(data.len(), 3, "GNU includes the file name: {data:?}");
    assert_eq!(
        data[2],
        name.as_os_str().as_bytes(),
        "the raw name survives"
    );
}

#[cfg(unix)]
fn raw_names_rejected() -> bool {
    crate::emacs_core::platform_facts::RAW_BYTE_FILENAMES
        == crate::emacs_core::platform_facts::RawByteFilenames::Rejected
}

#[cfg(unix)]
#[test]
fn builtin_call_process_preserves_raw_unibyte_argument_and_output_path_bytes() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "builtin_call_process_preserves_raw_unibyte_argument_and_outp",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let printf = find_bin("printf");
    let out = raw_temp_path(&scratch, b"neomacs-callproc-out-\xFF");
    let _ = std::fs::remove_file(&out);

    if raw_names_rejected() {
        let flow = builtin_call_process(
            &mut eval,
            vec![
                Value::string(printf),
                Value::NIL,
                Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
                Value::NIL,
                Value::string("%s"),
                Value::heap_string(LispString::from_unibyte(vec![0xFF])),
            ],
        )
        .expect_err("a filesystem that rejects raw-byte names cannot open this output");
        assert_raw_path_file_error(flow, "Opening process output file", &out);
        return;
    }

    let result = builtin_call_process(
        &mut eval,
        vec![
            Value::string(printf),
            Value::NIL,
            Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
            Value::NIL,
            Value::string("%s"),
            Value::heap_string(LispString::from_unibyte(vec![0xFF])),
        ],
    )
    .expect("call-process");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(std::fs::read(&out).expect("read output"), vec![0xFF]);
    let _ = std::fs::remove_file(&out);
}

#[cfg(unix)]
#[test]
fn builtin_call_process_buffer_output_signals_one_semantic_change() {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let setup = eval.eval_str(
        r#"(progn
             (setq hook-log nil)
             (setq before-change-functions
                   (list (lambda (beg end)
                           (setq hook-log
                                 (cons (list :before beg end) hook-log)))))
             (setq after-change-functions
                   (list (lambda (beg end old-len)
                           (setq hook-log
                                 (cons (list :after beg end old-len) hook-log)))))
             t)"#,
    );
    assert_eq!(
        neovm_eval::emacs_core::print::format_eval_result(&setup),
        "OK t",
        "install change hooks"
    );

    let status = builtin_call_process(
        &mut eval,
        vec![
            Value::string(find_bin("printf")),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::string("abc"),
        ],
    )
    .expect("call-process");
    assert_eq!(status.as_fixnum(), Some(0));

    let observed = eval.eval_str("(list (buffer-string) (nreverse hook-log))");
    assert_eq!(
        neovm_eval::emacs_core::print::format_eval_result(&observed),
        r#"OK ("abc" ((:before 1 1) (:after 1 4 0)))"#
    );
}

#[cfg(unix)]
#[test]
fn builtin_call_process_preserves_raw_unibyte_infile_path_bytes() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "builtin_call_process_preserves_raw_unibyte_infile_path_bytes",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let cat = find_bin("cat");
    let infile = raw_temp_path(&scratch, b"neomacs-callproc-in-\xFF");
    let out = raw_temp_path(&scratch, b"neomacs-callproc-copy-\xFE");
    let _ = std::fs::remove_file(&infile);
    let _ = std::fs::remove_file(&out);

    if raw_names_rejected() {
        // GNU opens the input file first (src/callproc.c:338-340), so the
        // missing capability is reported against the input path.
        let flow = builtin_call_process(
            &mut eval,
            vec![
                Value::string(cat),
                raw_path_value(&infile),
                Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
                Value::NIL,
            ],
        )
        .expect_err("a filesystem that rejects raw-byte names cannot open this input");
        assert_raw_path_missing_file(flow, "Opening process input file", &infile);
        return;
    }

    std::fs::write(&infile, b"raw infile bytes").expect("write infile");

    let result = builtin_call_process(
        &mut eval,
        vec![
            Value::string(cat),
            raw_path_value(&infile),
            Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
            Value::NIL,
        ],
    )
    .expect("call-process");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        std::fs::read(&out).expect("read copied output"),
        b"raw infile bytes"
    );
    let _ = std::fs::remove_file(&infile);
    let _ = std::fs::remove_file(&out);
}

#[cfg(unix)]
#[test]
fn builtin_call_process_region_preserves_raw_unibyte_string_input_bytes() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "builtin_call_process_region_preserves_raw_unibyte_string_inp",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let cat = find_bin("cat");
    let out = raw_temp_path(&scratch, b"neomacs-callproc-region-\xFD");
    let _ = std::fs::remove_file(&out);

    if raw_names_rejected() {
        let flow = builtin_call_process_region(
            &mut eval,
            vec![
                Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A', 0x80])),
                Value::NIL,
                Value::string(cat),
                Value::NIL,
                Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
                Value::NIL,
            ],
        )
        .expect_err("a filesystem that rejects raw-byte names cannot open this output");
        assert_raw_path_file_error(flow, "Opening process output file", &out);
        return;
    }

    let result = builtin_call_process_region(
        &mut eval,
        vec![
            Value::heap_string(LispString::from_unibyte(vec![0xFF, b'A', 0x80])),
            Value::NIL,
            Value::string(cat),
            Value::NIL,
            Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
            Value::NIL,
        ],
    )
    .expect("call-process-region");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        std::fs::read(&out).expect("read region output"),
        vec![0xFF, b'A', 0x80]
    );
    let _ = std::fs::remove_file(&out);
}

#[cfg(unix)]
#[test]
fn builtin_call_process_region_extracts_byte8_buffer_input_bytes() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "builtin_call_process_region_extracts_byte8_buffer_input_byte",
    )
    .expect("create owned test scratch");
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let cat = find_bin("cat");
    let out = raw_temp_path(&scratch, b"neomacs-callproc-region-byte8-\xFD");
    let _ = std::fs::remove_file(&out);

    let buffer_id = eval.edit.buffers.create_buffer("byte8-region-source");
    assert!(eval.edit.buffers.switch_current(buffer_id));
    eval.edit
        .buffers
        .insert_lisp_string_into_buffer(
            buffer_id,
            &LispString::from_unibyte(vec![b'I', b':', b' ', 0xC3, 0xA9]),
        )
        .expect("insert byte8 source");

    // The region is validated against the buffer above, so the output-path
    // rejection must run with that buffer current — otherwise the region
    // check fires first (args-out-of-range) and never reaches the file.
    if raw_names_rejected() {
        let flow = builtin_call_process_region(
            &mut eval,
            vec![
                Value::fixnum(1),
                Value::fixnum(6),
                Value::string(cat),
                Value::NIL,
                Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
                Value::NIL,
            ],
        )
        .expect_err("a filesystem that rejects raw-byte names cannot open this output");
        assert_raw_path_file_error(flow, "Opening process output file", &out);
        return;
    }

    let result = builtin_call_process_region(
        &mut eval,
        vec![
            Value::fixnum(1),
            Value::fixnum(6),
            Value::string(cat),
            Value::NIL,
            Value::list(vec![Value::keyword(":file"), raw_path_value(&out)]),
            Value::NIL,
        ],
    )
    .expect("call-process-region");

    assert_eq!(result.as_fixnum(), Some(0));
    assert_eq!(
        std::fs::read(&out).expect("read region output"),
        b"I: \xC3\xA9"
    );
    let _ = std::fs::remove_file(&out);
}

#[test]
fn shell_command_with_legacy_args_matches_gnu_mapconcat_shape() {
    crate::test_utils::init_test_tracing();
    let command = Value::string("printf %s");
    let extra = Value::string("a b");
    let combined =
        shell_command_with_legacy_args(&command, &[extra]).expect("shell command with args");

    assert_eq!(combined.as_bytes(), b"printf %s a b");
}

#[test]
fn shell_command_with_legacy_args_preserves_raw_unibyte_string_bytes() {
    crate::test_utils::init_test_tracing();
    let command = Value::heap_string(LispString::from_unibyte(vec![0xFF]));
    let extra = Value::heap_string(LispString::from_unibyte(vec![0xFE, b'!']));
    let combined =
        shell_command_with_legacy_args(&command, &[extra]).expect("shell command with args");

    assert!(!combined.is_multibyte());
    assert_eq!(combined.as_bytes(), &[0xFF, b' ', 0xFE, b'!']);
}

/// `call-process-region` must not deadlock on a region larger than a pipe
/// buffer, and the child's stdin must be SEEKABLE.
///
/// Piping the region in deadlocks: the parent blocks writing stdin while the
/// child blocks writing stdout that nothing is draining yet, because the only
/// drain (`wait_with_output`) comes after the write finishes. Anything past
/// the pipe buffer (~64KB) hung forever with no `C-g` escape -- `M-|` through
/// `tr` over a 256KB region never returned.
///
/// GNU does not pipe at all: `Fcall_process_region' writes the region to a
/// temp file and passes it as INFILE (src/callproc.c:1063-1094). The `tail`
/// case pins the consequence that a writer thread would NOT have preserved --
/// `tail` seeks, so it needs a real file rather than a pipe, and it answers
/// the last two lines under GNU.
///
/// The region here is deliberately far past the pipe buffer: at 64KB or less
/// the old code passed.
#[cfg(unix)]
#[test]
fn call_process_region_handles_a_region_larger_than_a_pipe_buffer() {
    crate::test_utils::init_test_tracing();
    // The booted evaluator, not `crate::emacs_core::eval_hook_installers::new_context()`: `with-temp-buffer` is a
    // subr.el macro and a bare context does not have it.
    let cat = find_bin("cat");
    let tail = find_bin("tail");

    let program = format!(
        r#"(list
             (with-temp-buffer
               (dotimes (i 20000) (insert (format "line %d abcdefghij\n" i)))
               (let ((before (buffer-size)))
                 (call-process-region (point-min) (point-max) {cat:?} t t nil)
                 (list before (buffer-size) (= before (buffer-size)))))
             (with-temp-buffer
               (dotimes (i 5000) (insert (format "L%d\n" i)))
               (call-process-region (point-min) (point-max) {tail:?} t t nil "-2")
               (buffer-string)))"#
    );
    let observed = crate::test_utils::runtime_startup_eval_one(&program);
    assert_eq!(observed, "OK ((428890 428890 t) \"L4998\nL4999\n\")");
}
