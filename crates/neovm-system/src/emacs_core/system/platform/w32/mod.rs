//! Windows platform integration.
//!
//! GNU Emacs registers the MS-Windows Lisp surface from `syms_of_w32*`
//! functions before `lisp/loadup.el` loads `term/w32-win.el`,
//! `term/w32-nt.el`, and `w32-fns.el`.  Keep the same shape here:
//! platform variables are registered only for Windows builds, while the Lisp
//! files can remain direct GNU sources.

pub(crate) mod filesystem;
#[cfg(windows)]
pub(crate) use neovm_value::system_vocab::w32_security as security;
#[cfg(all(windows, not(feature = "test-support")))]
pub(crate) mod select;
// TEST-SUPPORT-VIS: core's re-homed w32 tests exercise the full
// `Context`-backed clipboard subrs on all platforms via the in-memory backend.
#[cfg(feature = "test-support")]
pub mod select;
#[cfg(windows)]
pub(crate) use select::{
    w32_get_clipboard_data_media_slice, w32_get_clipboard_data_slice, w32_selection_exists_p_slice,
    w32_selection_targets_slice, w32_set_clipboard_data_slice,
};
#[cfg(not(feature = "test-support"))]
mod shell;
// TEST-SUPPORT-VIS: core's re-homed w32 tests call the pure URL-rewrite
// helper; the module path is public only in the test-support build and the
// helper itself is widened below.
#[cfg(feature = "test-support")]
pub mod shell;
#[cfg(windows)]
pub(crate) use shell::w32_shell_execute_slice;
#[cfg(windows)]
#[doc(hidden)]
pub mod subrs;
#[cfg(all(test, windows))]
pub(crate) use subrs::SUBRS;
#[cfg(windows)]
pub(crate) use subrs::register_subrs;

use neovm_value::intern::intern;
use neovm_value::symbol::Obarray;
use neovm_value::value::Value;

#[cfg(windows)]
use neovm_eval::emacs_core::eval::Context;
#[cfg(windows)]
use neovm_value::error::{EvalResult, Flow, LispCondition, signal};
#[cfg(windows)]
use neovm_value::value::ValueKind;

#[cfg(windows)]
thread_local! {
    static W32_VALID_CODEPAGES: std::cell::RefCell<Vec<i64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Register GNU's w32 `syms_of_w32*` DEFVARs/DEFSYMs at bootstrap.
///
/// Public because core installs it in the evaluator's platform boot hook; the
/// platform module itself stays above eval, which never names it.
pub fn register_bootstrap_symbols(obarray: &mut Obarray) {
    register_w32term_symbols(obarray);
    register_w32proc_symbols(obarray);
    register_w32fns_symbols(obarray);
    register_w32font_symbols(obarray);
    register_w32dwrite_symbols(obarray);
    register_w32console_symbols(obarray);
    register_w32select_symbols(obarray);
    register_windows_dynamic_library_versions(obarray);
}

/// Dumped-startup half of `globals_of_w32select` (`src/w32select.c:1349`).
///
/// `register_bootstrap_symbols` is the undumped `syms_of_w32select` nil.
/// GNU calls this on every dumped startup (`src/emacs.c:2516`), including
/// batch and tty. `apply_post_image_init` repeats it after a pdump restore,
/// which can put the syms-of nil back.
#[cfg(windows)]
pub fn globals_of_w32select(ctx: &mut Context) {
    select::globals_of_w32select(ctx);
}

fn register_w32select_symbols(obarray: &mut Obarray) {
    // GNU `syms_of_w32select` (`src/w32select.c:1316-1343`): runtime startup
    // (`globals_of_w32select` via `post_image_init`) upgrades
    // `selection-coding-system` to `utf-16le-dos` on Windows NT.
    defsym(obarray, "CLIPBOARD");
    defsym(obarray, "utf-16le-dos");
    defvar_lisp(obarray, "selection-coding-system", Value::NIL);
    defvar_lisp(obarray, "next-selection-coding-system", Value::NIL);
}

#[cfg(windows)]
fn w32_short_file_name(ctx: &mut Context, filename: Value) -> EvalResult {
    let expanded = expand_w32_filename(ctx, filename)?;
    match w32_get_short_filename(&expanded) {
        Some(mut shortname) => {
            normalize_filename(&mut shortname, '/');
            Ok(Value::string(shortname))
        }
        None => Ok(Value::NIL),
    }
}

#[cfg(windows)]
fn w32_long_file_name(ctx: &mut Context, filename: Value) -> EvalResult {
    let original = expect_string_runtime(&filename)?;
    let drive_only = original.as_bytes().len() == 2 && original.as_bytes()[1] == b':';
    let expanded = expand_w32_filename(ctx, filename)?;
    match w32_get_long_filename(&expanded) {
        Some(mut longname) => {
            normalize_filename(&mut longname, '/');
            if drive_only {
                let bytes = longname.as_bytes();
                if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'/' {
                    longname.truncate(2);
                }
            }
            Ok(Value::heap_string(
                neovm_value::strings_core::plain_str_to_lisp_string(
                    &longname,
                    !longname.is_ascii(),
                ),
            ))
        }
        None => Ok(Value::NIL),
    }
}

#[cfg(windows)]
fn expand_w32_filename(ctx: &mut Context, filename: Value) -> Result<String, Flow> {
    let expanded = super::fileio::builtin_expand_file_name(ctx, vec![filename, Value::NIL])?;
    expect_string_runtime(&expanded)
}

#[cfg(windows)]
fn expect_string_runtime(value: &Value) -> Result<String, Flow> {
    match value.kind() {
        ValueKind::String => Ok(neovm_value::emacs_char::to_utf8_lossy(
            value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload")
                .as_bytes(),
        )),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *value],
        )),
    }
}

#[cfg(windows)]
fn w32_get_short_filename(name: &str) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    const MAX_PATH_WCHARS: usize = 260;

    let mut dos_name = name.to_owned();
    normalize_filename(&mut dos_name, '\\');
    let wide_name = wide_nul(&dos_name);
    let mut short_name = [0u16; MAX_PATH_WCHARS];
    let len = unsafe {
        GetShortPathNameW(
            wide_name.as_ptr(),
            short_name.as_mut_ptr(),
            short_name.len() as u32,
        )
    };
    if len == 0 || len as usize >= short_name.len() {
        return None;
    }
    String::from_utf16(&short_name[..len as usize]).ok()
}

#[cfg(windows)]
fn w32_get_long_filename(name: &str) -> Option<String> {
    let mut full = name.to_owned();
    normalize_filename(&mut full, '\\');

    let root_len = parse_root_len(&full);
    let mut out = full.get(..root_len)?.to_owned();
    let mut pos = root_len;

    while pos < full.len() {
        let rest = full.get(pos..)?;
        let next_sep = rest.find('\\').map(|offset| pos + offset);
        let component_end = next_sep.unwrap_or(full.len());
        let lookup = full.get(..component_end)?;
        let basename = w32_get_long_basename(lookup)?;
        out.push_str(&basename);
        match next_sep {
            Some(sep) => {
                out.push('\\');
                pos = sep + 1;
            }
            None => break,
        }
    }

    Some(out)
}

#[cfg(windows)]
fn w32_get_long_basename(name: &str) -> Option<String> {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW},
    };

    if name
        .bytes()
        .any(|byte| matches!(byte, b'*' | b'?' | b'|' | b'<' | b'>' | b'"'))
    {
        return None;
    }

    let wide_name = wide_nul(name);
    let mut find_data = WIN32_FIND_DATAW::default();
    let handle = unsafe { FindFirstFileW(wide_name.as_ptr(), &mut find_data) };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    unsafe {
        FindClose(handle);
    }
    let end = find_data
        .cFileName
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(find_data.cFileName.len());
    String::from_utf16(&find_data.cFileName[..end]).ok()
}

#[cfg(windows)]
fn parse_root_len(name: &str) -> usize {
    let bytes = name.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let mut len = 2;
        if bytes.get(2).is_some_and(|byte| is_directory_sep(*byte)) {
            len += 1;
        }
        return len;
    }

    if bytes.len() >= 2 && is_directory_sep(bytes[0]) && is_directory_sep(bytes[1]) {
        let mut index = 2;
        let mut slashes = 2;
        while index < bytes.len() {
            if is_directory_sep(bytes[index]) {
                slashes -= 1;
                if slashes == 0 {
                    break;
                }
            }
            index += 1;
        }
        if bytes.get(index).is_some_and(|byte| is_directory_sep(*byte)) {
            index += 1;
        }
        return index;
    }

    0
}

#[cfg(windows)]
fn normalize_filename(name: &mut String, path_sep: char) {
    let mut out = String::with_capacity(name.len());
    let mut chars = name.chars();
    if let (Some(first), Some(second)) = (chars.next(), chars.next()) {
        if second == ':' && first.is_ascii_uppercase() {
            out.push(first.to_ascii_lowercase());
        } else {
            out.push(if is_directory_sep_char(first) {
                path_sep
            } else {
                first
            });
        }
        out.push(if is_directory_sep_char(second) {
            path_sep
        } else {
            second
        });
        for ch in chars {
            out.push(if is_directory_sep_char(ch) {
                path_sep
            } else {
                ch
            });
        }
    } else {
        for ch in name.chars() {
            out.push(if is_directory_sep_char(ch) {
                path_sep
            } else {
                ch
            });
        }
    }
    *name = out;
}

#[cfg(windows)]
fn is_directory_sep(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

#[cfg(windows)]
fn is_directory_sep_char(ch: char) -> bool {
    ch == '/' || ch == '\\'
}

#[cfg(windows)]
fn wide_nul(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn w32_get_valid_codepages(_ctx: &mut Context) -> EvalResult {
    use windows_sys::Win32::Globalization::{CP_SUPPORTED, EnumSystemCodePagesA};

    W32_VALID_CODEPAGES.with(|codepages| codepages.borrow_mut().clear());
    unsafe {
        EnumSystemCodePagesA(Some(enum_codepage_fn), CP_SUPPORTED);
    }
    let codepages = W32_VALID_CODEPAGES.with(|codepages| codepages.borrow().clone());
    Ok(Value::list(
        codepages.into_iter().map(Value::fixnum).collect(),
    ))
}

#[cfg(windows)]
unsafe extern "system" fn enum_codepage_fn(codepage_num: windows_sys::core::PCSTR) -> i32 {
    if !codepage_num.is_null() {
        if let Ok(text) = unsafe { std::ffi::CStr::from_ptr(codepage_num.cast()) }.to_str() {
            if let Ok(codepage) = text.parse::<i64>() {
                W32_VALID_CODEPAGES.with(|codepages| codepages.borrow_mut().push(codepage));
            }
        }
    }
    1
}

#[cfg(windows)]
fn w32_get_console_codepage(_ctx: &mut Context) -> EvalResult {
    use windows_sys::Win32::System::Console::GetConsoleCP;

    Ok(Value::fixnum(unsafe { GetConsoleCP() } as i64))
}

#[cfg(windows)]
fn w32_set_console_codepage(_ctx: &mut Context, cp: Value) -> EvalResult {
    use windows_sys::Win32::{
        Globalization::IsValidCodePage,
        System::Console::{GetConsoleCP, SetConsoleCP},
    };

    let cp = expect_fixnump(&cp)?;
    let Some(cp) = codepage_u32(cp) else {
        return Ok(Value::NIL);
    };
    unsafe {
        if IsValidCodePage(cp) == 0 || SetConsoleCP(cp) == 0 {
            return Ok(Value::NIL);
        }
        Ok(Value::fixnum(GetConsoleCP() as i64))
    }
}

#[cfg(windows)]
fn w32_get_console_output_codepage(_ctx: &mut Context) -> EvalResult {
    use windows_sys::Win32::System::Console::GetConsoleOutputCP;

    Ok(Value::fixnum(unsafe { GetConsoleOutputCP() } as i64))
}

#[cfg(windows)]
fn w32_set_console_output_codepage(_ctx: &mut Context, cp: Value) -> EvalResult {
    use windows_sys::Win32::{
        Globalization::IsValidCodePage,
        System::Console::{GetConsoleOutputCP, SetConsoleOutputCP},
    };

    let cp = expect_fixnump(&cp)?;
    let Some(cp) = codepage_u32(cp) else {
        return Ok(Value::NIL);
    };
    unsafe {
        if IsValidCodePage(cp) == 0 || SetConsoleOutputCP(cp) == 0 {
            return Ok(Value::NIL);
        }
        Ok(Value::fixnum(GetConsoleOutputCP() as i64))
    }
}

#[cfg(windows)]
fn w32_get_codepage_charset(_ctx: &mut Context, cp: Value) -> EvalResult {
    use windows_sys::Win32::Globalization::{
        CHARSETINFO, IsValidCodePage, TCI_SRCCODEPAGE, TranslateCharsetInfo,
    };

    let cp = expect_fixnump(&cp)?;
    let Some(cp) = codepage_u32(cp) else {
        return Ok(Value::NIL);
    };
    unsafe {
        if IsValidCodePage(cp) == 0 {
            return Ok(Value::NIL);
        }
        let mut info = std::mem::zeroed::<CHARSETINFO>();
        if TranslateCharsetInfo(cp as usize as *mut u32, &mut info, TCI_SRCCODEPAGE) != 0 {
            Ok(Value::fixnum(info.ciCharset as i64))
        } else {
            Ok(Value::NIL)
        }
    }
}

#[cfg(windows)]
fn codepage_u32(cp: i64) -> Option<u32> {
    u32::try_from(cp).ok()
}

#[cfg(windows)]
fn expect_fixnump(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), *value],
        )),
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32term_symbols(obarray: &mut Obarray) {
    for name in [
        "vendor-specific-keysyms",
        "added",
        "removed",
        "modified",
        "renamed-from",
        "renamed-to",
        "application",
        "winlogo",
        "x-use-underline-position-properties",
        "x-underline-at-descent-line",
    ] {
        defsym(obarray, name);
    }

    defvar_lisp(obarray, "x-wait-for-event-timeout", Value::make_float(0.1));
    defvar_int(obarray, "w32-num-mouse-buttons", 2);
    defvar_lisp(obarray, "w32-swap-mouse-buttons", Value::NIL);
    defvar_lisp(obarray, "w32-grab-focus-on-raise", Value::T);
    defvar_lisp(obarray, "w32-capslock-is-shiftlock", Value::NIL);
    defvar_lisp(obarray, "w32-recognize-altgr", Value::T);
    defvar_bool(obarray, "w32-use-visible-system-caret", false);
    defvar_bool(obarray, "x-use-underline-position-properties", false);
    defvar_bool(obarray, "x-underline-at-descent-line", false);
    defvar_lisp(obarray, "x-toolkit-scroll-bars", Value::T);
    defvar_bool(obarray, "w32-unicode-filenames", true);
    defvar_bool(obarray, "w32-use-native-image-API", false);
    defvar_bool(obarray, "w32-yes-no-dialog-show-cancel", true);
    defvar_bool(obarray, "w32-add-wrapped-menu-bar-lines", true);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32proc_symbols(obarray: &mut Obarray) {
    for name in ["high", "low", "cygwin", "msys", "w32-native"] {
        defsym(obarray, name);
    }

    defvar_lisp(obarray, "w32-quote-process-args", Value::T);
    defvar_lisp(obarray, "w32-start-process-show-window", Value::NIL);
    defvar_lisp(obarray, "w32-start-process-share-console", Value::NIL);
    defvar_lisp(obarray, "w32-start-process-inherit-error-mode", Value::T);
    defvar_int(obarray, "w32-pipe-read-delay", 0);
    defvar_int(obarray, "w32-pipe-buffer-size", 0);
    defvar_lisp(obarray, "w32-downcase-file-names", Value::NIL);
    defvar_lisp(
        obarray,
        "w32-get-true-file-attributes",
        Value::symbol("local"),
    );
    defvar_lisp(obarray, "w32-collate-ignore-punctuation", Value::NIL);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32fns_symbols(obarray: &mut Obarray) {
    for name in [
        "undefined-color",
        "cancel-timer",
        "hyper",
        "super",
        "meta",
        "alt",
        "ctrl",
        "control",
        "shift",
        "font-parameter",
        "geometry",
        "workarea",
        "mm-size",
        "frames",
        "tip-frame",
        "assq-delete-all",
        "unicode-sip",
        "read-file-name-internal",
        ":icon",
        ":tip",
        ":level",
        "info",
        "warning",
        ":title",
        ":body",
        "HKCR",
        "HKCU",
        "HKLM",
        "HKU",
        "HKCC",
        "gnutls",
        "libxml2",
        "serif",
        "zlib",
        "lcms2",
        "json",
        "not-useful",
        "pseudo-color",
        "static-gray",
        "static-color",
        "true-color",
        "asterisk",
        "exclamation",
        "question",
        "ok",
        "silent",
        "data-directory",
        "run-at-time",
        "x-hide-tip",
        "capslock",
        "kp-numlock",
        "scroll",
        "informational",
        "critical",
    ] {
        defsym(obarray, name);
    }

    obarray
        .put_property(
            "undefined-color",
            "error-conditions",
            Value::list(vec![
                Value::symbol("undefined-color"),
                Value::symbol("error"),
            ]),
        )
        .expect("undefined-color error-conditions property must be valid");
    obarray
        .put_property(
            "undefined-color",
            "error-message",
            Value::string("Undefined color"),
        )
        .expect("undefined-color error-message property must be valid");

    defvar_lisp(obarray, "w32-color-map", Value::NIL);
    defvar_lisp(obarray, "w32-pass-alt-to-system", Value::NIL);
    defvar_lisp(obarray, "w32-alt-is-meta", Value::T);
    defvar_int(obarray, "w32-quit-key", 0);
    defvar_lisp(obarray, "w32-pass-lwindow-to-system", Value::T);
    defvar_lisp(obarray, "w32-pass-rwindow-to-system", Value::T);
    defvar_lisp(obarray, "w32-phantom-key-code", Value::fixnum(255));
    defvar_lisp(obarray, "w32-enable-num-lock", Value::T);
    defvar_lisp(obarray, "w32-enable-caps-lock", Value::T);
    defvar_lisp(obarray, "w32-scroll-lock-modifier", Value::NIL);
    defvar_lisp(obarray, "w32-lwindow-modifier", Value::NIL);
    defvar_lisp(obarray, "w32-rwindow-modifier", Value::NIL);
    defvar_lisp(obarray, "w32-apps-modifier", Value::NIL);
    defvar_bool(obarray, "w32-enable-synthesized-fonts", false);
    defvar_lisp(obarray, "w32-enable-palette", Value::T);
    defvar_int(
        obarray,
        "w32-mouse-button-tolerance",
        w32_mouse_button_tolerance_default(),
    );
    defvar_int(obarray, "w32-mouse-move-interval", 0);
    defvar_bool(obarray, "w32-pass-extra-mouse-buttons-to-system", false);
    defvar_bool(obarray, "w32-pass-multimedia-buttons-to-system", true);
    defvar_lisp(obarray, "x-cursor-fore-pixel", Value::NIL);
    defvar_lisp(obarray, "x-max-tooltip-size", Value::NIL);
    defvar_lisp(obarray, "x-no-window-manager", Value::NIL);
    defvar_lisp(obarray, "x-pixel-size-width-font-regexp", Value::NIL);
    defvar_bool(obarray, "w32-strict-painting", true);
    defvar_bool(obarray, "w32-use-fallback-wm-chars-method", false);
    defvar_bool(obarray, "w32-disable-new-uniscribe-apis", false);
    defvar_lisp(obarray, "w32-tooltip-extra-pixels", Value::T);
    defvar_bool(obarray, "w32-disable-abort-dialog", false);
    defvar_bool(obarray, "w32-ignore-modifiers-on-IME-input", true);
    defvar_int(obarray, "w32-ansi-code-page", w32_ansi_code_page());
    defvar_int(
        obarray,
        "w32-multibyte-code-page",
        w32_multibyte_code_page(),
    );
    defvar_bool(obarray, "w32-disable-double-buffering", false);
    defvar_bool(obarray, "w32-follow-system-dark-mode", true);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32font_symbols(obarray: &mut Obarray) {
    defvar_lisp(obarray, "w32-charset-info-alist", Value::NIL);
    for name in [
        "w32-charset-ansi",
        "w32-charset-symbol",
        "w32-charset-default",
        "w32-charset-shiftjis",
        "w32-charset-hangeul",
        "w32-charset-chinesebig5",
        "w32-charset-gb2312",
        "w32-charset-oem",
        "w32-charset-johab",
        "w32-charset-easteurope",
        "w32-charset-turkish",
        "w32-charset-baltic",
        "w32-charset-russian",
        "w32-charset-arabic",
        "w32-charset-greek",
        "w32-charset-hebrew",
        "w32-charset-vietnamese",
        "w32-charset-thai",
        "w32-charset-mac",
        "w32-non-USB-fonts",
    ] {
        defsym(obarray, name);
    }
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32dwrite_symbols(obarray: &mut Obarray) {
    defvar_bool(obarray, "w32-inhibit-dwrite", false);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_w32console_symbols(obarray: &mut Obarray) {
    defvar_bool(obarray, "w32-use-full-screen-buffer", false);
    defvar_bool(obarray, "w32--terminal-is-conhost", false);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn register_windows_dynamic_library_versions(obarray: &mut Obarray) {
    defvar_int(obarray, "libpng-version", -1);
    defvar_int(obarray, "libgif-version", -1);
    defvar_int(obarray, "libjpeg-version", -1);
    defvar_int(obarray, "libgnutls-version", -1);
    defvar_int(
        obarray,
        "tree-sitter--library-abi",
        tree_sitter::LANGUAGE_VERSION as i64,
    );
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn defsym(obarray: &mut Obarray, name: &str) {
    let id = intern(name);
    obarray.ensure_interned_global_id(id);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn defvar_lisp(obarray: &mut Obarray, name: &str, value: Value) {
    obarray.seed_value(name, value);
    obarray.make_special(name);
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn defvar_int(obarray: &mut Obarray, name: &str, value: i64) {
    defvar_lisp(obarray, name, Value::fixnum(value));
}

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn defvar_bool(obarray: &mut Obarray, name: &str, value: bool) {
    defvar_lisp(obarray, name, if value { Value::T } else { Value::NIL });
}

#[cfg(windows)]
fn w32_mouse_button_tolerance_default() -> i64 {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() as i64 / 2 }
}

#[cfg(not(windows))]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn w32_mouse_button_tolerance_default() -> i64 {
    250
}

#[cfg(windows)]
fn w32_ansi_code_page() -> i64 {
    unsafe { windows_sys::Win32::Globalization::GetACP() as i64 }
}

#[cfg(not(windows))]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn w32_ansi_code_page() -> i64 {
    0
}

#[cfg(windows)]
fn w32_multibyte_code_page() -> i64 {
    unsafe extern "C" {
        fn _getmbcp() -> std::ffi::c_int;
    }

    unsafe { _getmbcp() as i64 }
}

#[cfg(not(windows))]
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn w32_multibyte_code_page() -> i64 {
    0
}
