use neovm_system::emacs_core::w32::shell::rewrite_file_url_document;
#[cfg(windows)]
use neovm_system::emacs_core::w32::shell::w32_shell_execute;
use neovm_system::emacs_core::w32::*;
use neovm_value::symbol::Obarray;
use neovm_value::value::Value;

#[test]
fn windows_symbol_registration_matches_gnu_bootstrap_shape() {
    crate::test_utils::init_test_tracing();
    let mut obarray = Obarray::new();
    register_bootstrap_symbols(&mut obarray);

    assert_eq!(
        obarray.symbol_value_copied("w32-quote-process-args"),
        Some(Value::T)
    );
    assert_eq!(
        obarray.symbol_value_copied("w32-get-true-file-attributes"),
        Some(Value::symbol("local"))
    );
    assert_eq!(
        obarray.symbol_value_copied("x-toolkit-scroll-bars"),
        Some(Value::T)
    );
    assert_eq!(
        obarray.symbol_value_copied("tree-sitter--library-abi"),
        Some(Value::fixnum(tree_sitter::LANGUAGE_VERSION as i64))
    );
    assert!(obarray.is_special("w32-quote-process-args"));
    assert!(obarray.is_special("tree-sitter--library-abi"));
    assert_eq!(
        obarray.symbol_value_copied("w32-use-full-screen-buffer"),
        Some(Value::NIL)
    );
    assert_eq!(
        obarray.symbol_value_copied("w32--terminal-is-conhost"),
        Some(Value::NIL)
    );
    assert!(obarray.is_special("w32--terminal-is-conhost"));
    assert!(obarray.intern_soft("w32-charset-shiftjis").is_some());
}

#[test]
fn undefined_color_has_gnu_error_properties() {
    crate::test_utils::init_test_tracing();
    let mut obarray = Obarray::new();
    register_bootstrap_symbols(&mut obarray);

    assert_eq!(
        obarray.get_property("undefined-color", "error-message"),
        Some(Value::string("Undefined color"))
    );
    assert_eq!(
        obarray.get_property("undefined-color", "error-conditions"),
        Some(Value::list(vec![
            Value::symbol("undefined-color"),
            Value::symbol("error"),
        ]))
    );
}

#[test]
fn shell_execute_rewrites_only_drive_letter_file_urls() {
    assert_eq!(
        rewrite_file_url_document("file:///C:/tmp/a.txt"),
        "C:/tmp/a.txt"
    );
    assert_eq!(
        rewrite_file_url_document("file:///c:\\tmp\\a.txt"),
        "c:\\tmp\\a.txt"
    );
    // No drive letter: a Unix path or a host name is not a local file URL.
    assert_eq!(
        rewrite_file_url_document("file:///tmp/a.txt"),
        "file:///tmp/a.txt"
    );
    assert_eq!(
        rewrite_file_url_document("file://server/share"),
        "file://server/share"
    );
    assert_eq!(
        rewrite_file_url_document("https://example.com/a"),
        "https://example.com/a"
    );
    // The separator after the colon is required.
    assert_eq!(rewrite_file_url_document("file:///C:"), "file:///C:");
}

#[cfg(windows)]
#[test]
fn shell_execute_requires_a_string_document() {
    use crate::emacs_core::error::FlowKind;

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    // (OPERATION DOCUMENT ...): DOCUMENT is the second argument and is the
    // only one GNU type-checks.
    let error = w32_shell_execute(&mut eval, vec![Value::string("open"), Value::fixnum(1)])
        .expect_err("a non-string document must signal");
    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "wrong-type-argument");
            assert_eq!(signal.data[0], Value::symbol("stringp"));
        }
        other => panic!("expected Flow::Signal, got {other:?}"),
    }
}

#[cfg(windows)]
#[test]
fn shell_execute_missing_local_file_signals_gnu_error() {
    use crate::emacs_core::error::FlowKind;

    let missing = std::env::temp_dir().join(format!(
        "neomacs-w32-shell-execute-missing-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&missing);

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    let error = w32_shell_execute(
        &mut eval,
        vec![
            Value::string("open"),
            Value::string(missing.to_string_lossy().to_string()),
        ],
    )
    .expect_err("a missing document must signal");
    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            let message = signal.data[0]
                .as_utf8_str()
                .expect("error message is a string");
            assert!(
                message.starts_with("ShellExecute failed: "),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected Flow::Signal, got {other:?}"),
    }
}

#[cfg(windows)]
#[test]
fn shell_execute_reads_operation_from_the_first_argument() {
    use crate::emacs_core::error::FlowKind;

    let missing = std::env::temp_dir().join(format!(
        "neomacs-w32-shell-execute-op-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&missing);

    let mut eval = crate::emacs_core::eval_hook_installers::new_context();
    // OPERATION is not type-checked; only DOCUMENT is. A non-string first
    // argument must therefore reach ShellExecute instead of signalling
    // wrong-type-argument, proving the first slot is read as OPERATION.
    let error = w32_shell_execute(
        &mut eval,
        vec![
            Value::fixnum(1),
            Value::string(missing.to_string_lossy().to_string()),
        ],
    )
    .expect_err("a missing document must signal");
    match error.into_kind() {
        FlowKind::Signal(signal) => {
            assert_eq!(signal.symbol_name(), "error");
            let message = signal.data[0]
                .as_utf8_str()
                .expect("error message is a string");
            assert!(
                message.starts_with("ShellExecute failed: "),
                "unexpected message: {message}"
            );
        }
        other => panic!("expected Flow::Signal, got {other:?}"),
    }
}

#[cfg(not(windows))]
#[test]
fn non_windows_context_does_not_leak_w32_surface() {
    let eval = crate::emacs_core::eval_hook_installers::new_context();
    let features = eval
        .obarray()
        .symbol_value_copied("features")
        .expect("features should be bound");
    let feature_list =
        neovm_value::value::list_to_vec(&features).expect("features should be a list");

    assert!(
        eval.obarray()
            .intern_soft("w32-quote-process-args")
            .is_none()
    );
    assert!(eval.obarray().intern_soft("w32-shell-execute").is_none());
    assert!(
        eval.obarray()
            .symbol_function("w32-get-clipboard-data")
            .is_none()
    );
    assert!(!feature_list.contains(&Value::symbol("w32")));
}

mod w32_select_tests {
    use super::*;
    use crate::emacs_core::error::FlowKind;
    use neovm_system::emacs_core::w32::select::{
        CF_TEXT, CF_UNICODETEXT, DEFAULT_US_LCID, globals_of_w32select,
        read_backend_text_format_for_test, w32_get_clipboard_data, w32_get_clipboard_data_media,
        w32_selection_exists_p, w32_selection_targets, w32_set_clipboard_data,
    };
    use neovm_system::test_support::authority::reset_in_memory_clipboard_for_test;

    fn eval_with_w32select() -> crate::emacs_core::eval::Context {
        let mut ctx = crate::emacs_core::eval_hook_installers::new_context();
        globals_of_w32select(&mut ctx);
        ctx
    }

    fn utf16le_nul(s: &str) -> Vec<u8> {
        let mut out: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        out.extend_from_slice(&[0, 0]);
        out
    }

    fn cstr_nul(b: &[u8]) -> Vec<u8> {
        let mut out = b.to_vec();
        out.push(0);
        out
    }

    /// `post_image_init` calls `globals_of_w32select` only on Windows
    /// (`src/emacs.c:2516`). Calling the function and then reading the
    /// variable it just wrote does not show that startup does it.
    #[cfg(windows)]
    #[test]
    fn fresh_context_seeds_utf16le_dos_after_image_init() {
        let ctx = crate::emacs_core::eval_hook_installers::new_context();
        assert_eq!(
            ctx.visible_variable_value_or_nil("selection-coding-system"),
            Value::symbol("utf-16le-dos")
        );
    }

    #[test]
    fn set_clipboard_own_read_returns_nil_and_updates_coding_vars() {
        reset_in_memory_clipboard_for_test(Vec::new(), None, true);
        let mut ctx = eval_with_w32select();
        ctx.set_variable(
            "next-selection-coding-system",
            Value::symbol("utf-16le-unix"),
        );

        // Pure ASCII write: returns input string, sets last-coding-system-used
        // to raw-text, clears next-selection-coding-system.
        let res = w32_set_clipboard_data(&mut ctx, vec![Value::string("a\nb\rc")])
            .expect("ascii set succeeds");
        assert_eq!(res.as_utf8_str(), Some("a\nb\rc"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("raw-text")
        );
        assert!(
            ctx.visible_variable_value_or_nil("next-selection-coding-system")
                .is_nil()
        );

        // GNU src/w32select.c:979-982: own clipboard read returns nil.
        let own = w32_get_clipboard_data(&mut ctx, vec![]).expect("own read");
        assert!(own.is_nil(), "own clipboard read must return nil like GNU");

        // Verify stored CRLF bytes in backend (LF->CRLF, lone CR preserved).
        let stored_text = read_backend_text_format_for_test(CF_TEXT).expect("CF_TEXT stored");
        assert_eq!(stored_text, b"a\r\nb\rc");

        // Non-ASCII write sets last-coding-system-used to validated DOS coding.
        ctx.set_variable(
            "next-selection-coding-system",
            Value::symbol("utf-16le-unix"),
        );
        let res = w32_set_clipboard_data(&mut ctx, vec![Value::string("café\n")])
            .expect("unicode set succeeds");
        assert_eq!(res.as_utf8_str(), Some("café\n"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("utf-16le-dos")
        );
        assert!(
            ctx.visible_variable_value_or_nil("next-selection-coding-system")
                .is_nil()
        );
    }

    #[test]
    fn utf8_dos_set_stores_utf16le_unicodetext_not_cp_acp_widened_utf8() {
        reset_in_memory_clipboard_for_test(Vec::new(), None, true);
        let mut ctx = eval_with_w32select();
        ctx.set_variable("next-selection-coding-system", Value::symbol("utf-8-dos"));

        let res = w32_set_clipboard_data(&mut ctx, vec![Value::string("café\n")])
            .expect("utf-8-dos set succeeds");
        assert_eq!(res.as_utf8_str(), Some("café\n"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("utf-8-dos")
        );

        let cf_text = read_backend_text_format_for_test(CF_TEXT).expect("CF_TEXT stored");
        assert_eq!(cf_text, "café\r\n".as_bytes());

        // GNU `render` (`src/w32select.c:269`) encodes this request as
        // UTF-16LE of "café\r\n", not as each UTF-8 byte widened to u16
        // (`c3 a9` -> U+00C3 U+00A9, which pastes as "cafÃ©").
        let unicode =
            read_backend_text_format_for_test(CF_UNICODETEXT).expect("CF_UNICODETEXT stored");
        let expected: Vec<u8> = "café\r\n"
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        assert_eq!(unicode, expected);
    }

    #[test]
    fn get_clipboard_cf_unicodetext_normalizes_crlf_preserves_lone_cr_and_honors_coding() {
        let mut ctx = eval_with_w32select();

        // 1. Foreign CF_UNICODETEXT with CRLF + Unicode + lone CR.
        reset_in_memory_clipboard_for_test(
            vec![(
                CF_UNICODETEXT,
                None,
                utf16le_nul("line1\r\nlone\rcr\r\ncafé"),
            )],
            None,
            true,
        );
        let got = w32_get_clipboard_data(&mut ctx, vec![]).expect("u16 read");
        assert_eq!(got.as_utf8_str(), Some("line1\nlone\rcr\ncafé"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("utf-16le-dos")
        );

        // 2. CF_TEXT-only owner with Windows synthesis: default utf-16le-dos
        // asks for CF_UNICODETEXT (synthesized by OS), NOT CF_TEXT.
        reset_in_memory_clipboard_for_test(
            vec![(CF_TEXT, None, cstr_nul(b"ascii\r\nline2\rlone"))],
            None,
            true,
        );
        ctx.set_variable(
            "next-selection-coding-system",
            Value::symbol("utf-16le-unix"),
        );
        let got = w32_get_clipboard_data(&mut ctx, vec![]).expect("synthesized u16 read");
        assert_eq!(got.as_utf8_str(), Some("ascii\nline2\rlone"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("utf-16le-dos")
        );
        assert!(
            ctx.visible_variable_value_or_nil("next-selection-coding-system")
                .is_nil()
        );

        // 3. When CF_UNICODETEXT is genuinely unavailable, fall back to CF_TEXT
        // pure ASCII -> last-coding-system-used = raw-text, next NOT cleared.
        reset_in_memory_clipboard_for_test(
            vec![(CF_TEXT, None, cstr_nul(b"ascii\r\nline2\rlone"))],
            None,
            false,
        );
        ctx.set_variable(
            "next-selection-coding-system",
            Value::symbol("utf-16le-unix"),
        );
        let got = w32_get_clipboard_data(&mut ctx, vec![]).expect("fallback cf_text read");
        assert_eq!(got.as_utf8_str(), Some("ascii\nline2\rlone"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("raw-text")
        );
        assert_eq!(
            ctx.visible_variable_value_or_nil("next-selection-coding-system"),
            Value::symbol("utf-16le-unix")
        );

        // 4. Non-UTF-16 coding (utf-8-unix -> CF_TEXT): pure ASCII takes the
        // no-decode path (raw-text, next-selection-coding-system NOT cleared).
        reset_in_memory_clipboard_for_test(
            vec![(CF_UNICODETEXT, None, utf16le_nul("a\r\nb\rc"))],
            None,
            true,
        );
        ctx.set_variable("next-selection-coding-system", Value::symbol("utf-8-unix"));
        let got = w32_get_clipboard_data(&mut ctx, vec![]).expect("utf-8-unix cf_text read");
        assert_eq!(got.as_utf8_str(), Some("a\nb\rc"));
        assert_eq!(
            ctx.visible_variable_value_or_nil("last-coding-system-used"),
            Value::symbol("raw-text")
        );
        assert_eq!(
            ctx.visible_variable_value_or_nil("next-selection-coding-system"),
            Value::symbol("utf-8-unix")
        );
    }

    #[test]
    fn invalid_coding_system_signals_gnu_two_element_error_on_read_and_write() {
        reset_in_memory_clipboard_for_test(
            vec![(CF_UNICODETEXT, None, utf16le_nul("x"))],
            None,
            true,
        );
        let mut ctx = eval_with_w32select();
        ctx.set_variable(
            "next-selection-coding-system",
            Value::symbol("no-conversion"),
        );

        for flow in [
            w32_get_clipboard_data(&mut ctx, vec![]).expect_err("read must signal"),
            w32_set_clipboard_data(&mut ctx, vec![Value::string("x")])
                .expect_err("write must signal"),
        ] {
            match flow.into_kind() {
                FlowKind::Signal(sig) => {
                    assert_eq!(sig.symbol_name(), "error");
                    assert_eq!(sig.data.len(), 2);
                    assert_eq!(
                        sig.data[0].as_utf8_str(),
                        Some(
                            "Coding system is invalid or doesn't have an eol variant for dos line ends"
                        )
                    );
                    assert_eq!(sig.data[1], Value::symbol("no-conversion"));
                }
                other => panic!("expected error signal, got {other:?}"),
            }
        }
    }

    #[test]
    fn selection_exists_targets_and_media_follow_w32select_contract() {
        reset_in_memory_clipboard_for_test(
            vec![
                (CF_UNICODETEXT, None, utf16le_nul("hi")),
                (CF_TEXT, None, cstr_nul(b"hi")),
                (
                    49200,
                    Some("HTML Format".to_string()),
                    b"<b>hi</b>".to_vec(),
                ),
            ],
            Some(DEFAULT_US_LCID),
            true,
        );
        let mut ctx = eval_with_w32select();

        assert_eq!(
            w32_selection_exists_p(&mut ctx, vec![Value::symbol("CLIPBOARD")]).unwrap(),
            Value::T
        );
        assert_eq!(
            w32_selection_exists_p(&mut ctx, vec![Value::symbol("PRIMARY")]).unwrap(),
            Value::NIL
        );

        // CF_LOCALE is skipped from w32-selection-targets.
        let targets = w32_selection_targets(&mut ctx, vec![Value::symbol("CLIPBOARD")]).unwrap();
        let names: Vec<&str> = targets
            .as_vector_data()
            .expect("vector")
            .iter()
            .filter_map(|v| v.as_symbol_name(ctx.symbol_mode()))
            .collect();
        assert_eq!(names, vec!["UTF8_STRING", "STRING", "HTML Format"]);

        let media = w32_get_clipboard_data_media(
            &mut ctx,
            vec![
                Value::list(vec![Value::symbol("HTML Format")]),
                Value::string("unused.tmp"),
                Value::T,
            ],
        )
        .unwrap();
        assert_eq!(media.as_utf8_str(), Some("<b>hi</b>"));

        // GNU `make_string` (`src/alloc.c:2214-2219`) keeps a non-UTF-8
        // textual format as raw eight-bit bytes.
        let raw = vec![0x66, 0xff, 0x67];
        reset_in_memory_clipboard_for_test(
            vec![(49200, Some("HTML Format".to_string()), raw.clone())],
            None,
            true,
        );
        let raw_media = w32_get_clipboard_data_media(
            &mut ctx,
            vec![
                Value::list(vec![Value::symbol("HTML Format")]),
                Value::string("unused.tmp"),
                Value::T,
            ],
        )
        .unwrap();
        assert_eq!(
            raw_media
                .as_lisp_string()
                .expect("textual media string")
                .as_bytes(),
            raw.as_slice()
        );
    }

    #[test]
    fn in_memory_clipboard_reset_stays_behind_the_authority_fence() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let select = std::fs::read_to_string(
            root.join("../neovm-system/src/emacs_core/system/platform/w32/select.rs"),
        )
        .expect("read select.rs");
        let authority =
            std::fs::read_to_string(root.join("../neovm-system/src/test_support/authority.rs"))
                .expect("read authority.rs");
        assert!(
            reset_fence_holds(&select, &authority),
            "reset_in_memory_clipboard_for_test must be pub(crate) in select.rs and pub in authority.rs"
        );
        let leaked = "pub fn reset_in_memory_clipboard_for_test(\n";
        assert!(!reset_fence_holds(leaked, &authority));
    }

    fn reset_fence_holds(select: &str, authority: &str) -> bool {
        !select.contains("\npub fn reset_in_memory_clipboard_for_test")
            && select.contains("pub(crate) fn reset_in_memory_clipboard_for_test")
            && authority.contains("pub fn reset_in_memory_clipboard_for_test")
    }
}
