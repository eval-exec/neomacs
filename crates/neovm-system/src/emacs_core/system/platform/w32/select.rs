//! Windows clipboard integration — Rust port of GNU Emacs `src/w32select.c`.
//!
//! GNU links `w32select.o` into every Windows build (`src/Makefile.in:483`) and
//! `lisp/loadup.el` preloads `term/w32-win.el` and `term/w32-nt.el` on
//! `windows-nt`, so GUI, `-nw`, and `--batch` all share this single backend:
//! - `w32-set-clipboard-data`
//! - `w32-get-clipboard-data`
//! - `w32-selection-exists-p`
//! - `w32-selection-targets`
//! - `w32--get-clipboard-data-media`
//!
//! Dumped startup calls [`globals_of_w32select`] from `new_context` and again
//! from `post_image_init` after a pdump restore, seeding
//! `selection-coding-system` to `utf-16le-dos` on Windows NT regardless of
//! frontend (`src/emacs.c:2516`, `src/w32select.c:1349-1363`).

use std::sync::{Mutex, OnceLock};

use neovm_eval::emacs_core::eval::Context;
use neovm_text::emacs_core::coding::{
    builtin_coding_system_base, builtin_coding_system_eol_type, builtin_coding_system_p,
};
use neovm_text::encoding::{
    builtin_decode_coding_string_in_context, builtin_encode_coding_string_in_context,
};
use neovm_value::error::{EvalResult, Flow, LispCondition, signal};
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::Value;

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const CF_TEXT: u32 = 1;
pub(crate) const CF_OEMTEXT: u32 = 7;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const CF_UNICODETEXT: u32 = 13;
pub(crate) const CF_LOCALE: u32 = 16;
pub(crate) const CF_DIBV5: u32 = 17;
pub(crate) const CF_MAX: u32 = 18;

const DEFAULT_ANSI_CP: u32 = 1252;
const DEFAULT_OEM_CP: u32 = 437;
#[cfg_attr(feature = "test-support", visibility::make(pub))]
const DEFAULT_US_LCID: u32 = 0x0409;

/// GNU `stdfmt_name[]` (`src/w32select.c:803-822`): Xlib-like upper-case names
/// for standard Windows clipboard formats `0..CF_MAX`.
const STDFMT_NAME: [&str; CF_MAX as usize] = [
    "UNDEFINED",
    "STRING",
    "BITMAP",
    "METAFILE",
    "SYMLINK",
    "DIF",
    "TIFF",
    "OEM_STRING",
    "DIB",
    "PALETTE",
    "PENDATA",
    "RIFF",
    "WAVE",
    "UTF8_STRING",
    "ENHMETAFILE",
    "FILE_NAMES",
    "LOCALE",
    "DIBV5",
];

/// Abstract Win32 clipboard operations so production code uses the real OS
/// clipboard while tests and isolated parallel oracle workers (`NEOMACS_W32_ISOLATED_CLIPBOARD=1`)
/// run the exact same `w32select` subr logic against an in-memory clipboard
/// without racing on the shared desktop clipboard.
pub(crate) trait W32ClipboardBackend: Send {
    fn default_lcid(&self) -> u32;
    fn ansicp(&self) -> u32;
    fn oemcp(&self) -> u32;
    fn cp_from_locale(&self, lcid: u32, format: u32) -> u32;
    fn is_owned_by_us(&self) -> bool;
    fn set_formats(&mut self, entries: &[(u32, Vec<u8>)]) -> bool;
    fn get_text_format(&mut self, format: u32) -> Option<Vec<u8>>;
    fn get_locale(&mut self) -> Option<u32>;
    fn get_raw_format(&mut self, format: u32) -> Option<Vec<u8>>;
    fn enum_formats(&mut self) -> Vec<(u32, Option<String>)>;
}

static W32_CLIPBOARD_BACKEND: OnceLock<Mutex<Box<dyn W32ClipboardBackend>>> = OnceLock::new();

fn isolated_clipboard_env_enabled() -> bool {
    std::env::var_os("NEOMACS_W32_ISOLATED_CLIPBOARD")
        .is_some_and(|value| !value.is_empty() && value != "0")
}

/// `0` is the explicit real-clipboard opt-out (`clipboard_windows.rs`).
/// Any other set value, and every `test` / `test-support` build, uses the
/// in-memory backend. Spawned production editors are not `test-support`;
/// `CanonicalEnvironment` sets the variable to `1` for them. A Lisp
/// `setenv` does not retarget this process: the choice is read once, here,
/// from the process environment.
fn use_in_memory_clipboard() -> bool {
    if std::env::var_os("NEOMACS_W32_ISOLATED_CLIPBOARD").is_some_and(|value| value == "0") {
        return false;
    }
    isolated_clipboard_env_enabled() || cfg!(any(test, feature = "test-support"))
}

fn default_backend() -> Box<dyn W32ClipboardBackend> {
    #[cfg(windows)]
    {
        if use_in_memory_clipboard() {
            Box::new(InMemoryW32Clipboard::new())
        } else {
            Box::new(Win32ClipboardBackend::new())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = use_in_memory_clipboard();
        Box::new(InMemoryW32Clipboard::new())
    }
}

fn with_backend<R>(f: impl FnOnce(&mut dyn W32ClipboardBackend) -> R) -> R {
    let lock = W32_CLIPBOARD_BACKEND.get_or_init(|| Mutex::new(default_backend()));
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    f(guard.as_mut())
}

/// Convert LF (`\n`) to CRLF (`\r\n`) while preserving any lone CR (`\r`),
/// matching GNU `convert_to_handle_as_ascii` (`src/w32select.c:269`) and
/// `utf-16le-dos` encoding.
pub(crate) fn encode_windows_crlf(bytes: &[u8]) -> Vec<u8> {
    let extra = bytes.iter().filter(|&&b| b == b'\n').count();
    let mut out = Vec::with_capacity(bytes.len() + extra);
    for &b in bytes {
        if b == b'\n' {
            out.push(b'\r');
        }
        out.push(b);
    }
    out
}

/// Convert CRLF (`\r\n`) to LF (`\n`) while preserving lone CR (`\r`),
/// matching GNU `Fw32_get_clipboard_data`'s pure-ASCII `CF_TEXT` branch
/// (`src/w32select.c:1131-1166`).
pub(crate) fn strip_crlf_preserve_lone_cr(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Extract UTF-16LE bytes up to the first NUL code unit (`0x0000`).
pub(crate) fn extract_utf16le_bytes_before_nul(raw: &[u8]) -> &[u8] {
    let even_len = raw.len() & !1;
    let mut i = 0;
    while i + 1 < even_len {
        if raw[i] == 0 && raw[i + 1] == 0 {
            return &raw[..i];
        }
        i += 2;
    }
    &raw[..even_len]
}

/// Extract C-string bytes up to the first NUL byte (`0x00`).
pub(crate) fn extract_cstr_bytes_before_nul(raw: &[u8]) -> &[u8] {
    match raw.iter().position(|&b| b == 0) {
        Some(pos) => &raw[..pos],
        None => raw,
    }
}

/// Append a NUL terminator appropriate for the clipboard format (`u16` NUL for
/// `CF_UNICODETEXT`, `u8` NUL for `CF_TEXT`/`CF_OEMTEXT`).
fn nul_terminate_format(format: u32, mut bytes: Vec<u8>) -> Vec<u8> {
    if format == CF_UNICODETEXT {
        if !bytes.len().is_multiple_of(2) {
            bytes.push(0);
        }
        bytes.push(0);
        bytes.push(0);
    } else {
        bytes.push(0);
    }
    bytes
}

/// Mirror GNU `coding_from_cp` (`src/w32select.c:620-628`).
pub(crate) fn coding_from_cp(codepage: u32) -> String {
    format!("cp{codepage}-dos")
}

/// Mirror GNU `setup_config`'s symbol-name dispatch (`src/w32select.c:524-568`).
///
/// Checks the FIRST occurrence of `"utf-16"` (matching GNU's `strstr`), then
/// `"cp<digits>"` / `"windows-<digits>"` with at least 2 digits.
pub(crate) fn parse_w32_coding_config(coding_name: &str, ansicp: u32, oemcp: u32) -> (u32, u32) {
    if let Some(idx) = coding_name.find("utf-16")
        && (idx == 0 || coding_name.as_bytes()[idx - 1] == b'-')
    {
        return (CF_UNICODETEXT, ansicp);
    }

    let tail = coding_name
        .strip_prefix("cp")
        .filter(|_| coding_name.len() >= 4)
        .or_else(|| {
            coding_name
                .strip_prefix("windows-")
                .filter(|_| coding_name.len() >= 10)
        });

    if let Some(digits_start) = tail {
        let digit_len = digits_start
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digit_len >= 2
            && let Ok(cp) = digits_start[..digit_len].parse::<u32>()
            && cp != 0
        {
            if cp == oemcp && cp != ansicp {
                return (CF_OEMTEXT, cp);
            }
            return (CF_TEXT, cp);
        }
    }

    (CF_TEXT, ansicp)
}

#[derive(Clone, Copy, Debug)]
struct ResolvedConfig {
    dos_coding_system: Value,
    clipboard_type: u32,
    codepage: u32,
}

/// Mirror GNU `validate_coding_system` (`src/w32select.c:630-656`).
fn validate_coding_system(ctx: &Context, coding_system: Value) -> Result<Option<Value>, Flow> {
    let mode = ctx.symbol_mode();
    let is_cs = builtin_coding_system_p(ctx.coding_systems(), vec![coding_system], mode)?;
    if is_cs.is_nil() {
        return Ok(None);
    }

    let mut eol_type =
        builtin_coding_system_eol_type(ctx.coding_systems(), &[coding_system], mode)?;
    if eol_type.as_fixnum() == Some(1) {
        return Ok(Some(coding_system));
    }

    if !eol_type.is_vector() {
        let base = builtin_coding_system_base(ctx.coding_systems(), vec![coding_system], mode)?;
        eol_type = builtin_coding_system_eol_type(ctx.coding_systems(), &[base], mode)?;
        if !eol_type.is_vector() {
            return Ok(None);
        }
    }

    let dos_variant = eol_type.as_vector_data().and_then(|v| v.get(1));
    Ok(dos_variant.filter(|v| !v.is_nil()))
}

/// Mirror GNU `setup_config` (`src/w32select.c:491-568`).
fn setup_config(ctx: &Context) -> Result<ResolvedConfig, Flow> {
    let selection_cs = ctx.visible_variable_value_or_nil("selection-coding-system");
    if !selection_cs.is_symbol(ctx.symbol_mode()) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), selection_cs],
        ));
    }

    let next_cs = ctx.visible_variable_value_or_nil("next-selection-coding-system");
    let requested = if next_cs.is_nil() {
        selection_cs
    } else {
        next_cs
    };

    let Some(dos_coding_system) = validate_coding_system(ctx, requested)? else {
        return Err(signal(
            LispCondition::Error,
            vec![
                Value::string(
                    "Coding system is invalid or doesn't have an eol variant for dos line ends",
                ),
                requested,
            ],
        ));
    };

    let coding_name = dos_coding_system
        .as_symbol_name(ctx.symbol_mode())
        .unwrap_or("");
    let (ansicp, oemcp) = with_backend(|b| (b.ansicp(), b.oemcp()));
    let (clipboard_type, codepage) = parse_w32_coding_config(coding_name, ansicp, oemcp);
    Ok(ResolvedConfig {
        dos_coding_system,
        clipboard_type,
        codepage,
    })
}

/// Mirror GNU `globals_of_w32select` (`src/w32select.c:1349-1363`, called from
/// `src/emacs.c:2516`): on Windows NT, every frontend (GUI, `-nw`, `--batch`)
/// starts with `selection-coding-system` set to `utf-16le-dos`.
#[cfg_attr(not(windows), allow(dead_code))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn globals_of_w32select(ctx: &mut Context) {
    ctx.set_variable("selection-coding-system", Value::symbol("utf-16le-dos"));
}

/// Encode `string` using `coding_system` without clobbering
/// `last-coding-system-used` on intermediate conversions.
fn encode_string_bytes_with_coding(
    ctx: &mut Context,
    string: Value,
    coding_system: Value,
) -> Result<Vec<u8>, Flow> {
    let saved_last = ctx.visible_variable_value_or_nil("last-coding-system-used");
    let result =
        builtin_encode_coding_string_in_context(ctx, vec![string, coding_system, Value::T]);
    ctx.set_variable("last-coding-system-used", saved_last);
    let encoded = result?;
    let Some(ls) = encoded.as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), encoded],
        ));
    };
    Ok(ls.as_bytes().to_vec())
}

/// Mirror GNU `Fw32_set_clipboard_data` (`src/w32select.c:681-798`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn w32_set_clipboard_data(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    w32_set_clipboard_data_slice(ctx, &args)
}

pub(crate) fn w32_set_clipboard_data_slice(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let string = args[0];
    let Some(ls) = string.as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), string],
        ));
    };
    let bytes = ls.as_bytes().to_vec();

    let cfg = setup_config(ctx)?;
    let requires_encoding = bytes.iter().any(|&b| b >= 0x80 || b == 0);

    let (effective_coding, format_entries) = if !requires_encoding {
        // Pure ASCII (`src/w32select.c:727-734`): `last-coding-system-used` is
        // `raw-text`, and LF -> CRLF while preserving lone CR. Write both
        // CF_TEXT and CF_UNICODETEXT eagerly so external Windows readers see
        // exact CRLF bytes without requiring a hidden-HWND delayed-render loop.
        let crlf_ascii = encode_windows_crlf(&bytes);
        let mut utf16 = Vec::with_capacity(crlf_ascii.len() * 2 + 2);
        for &b in &crlf_ascii {
            utf16.extend_from_slice(&(b as u16).to_le_bytes());
        }
        let entries = vec![
            (CF_TEXT, nul_terminate_format(CF_TEXT, crlf_ascii)),
            (CF_UNICODETEXT, nul_terminate_format(CF_UNICODETEXT, utf16)),
        ];
        (Value::symbol("raw-text"), entries)
    } else {
        let mut entries = Vec::with_capacity(3);
        let primary_bytes = encode_string_bytes_with_coding(ctx, string, cfg.dos_coding_system)?;
        entries.push((
            cfg.clipboard_type,
            nul_terminate_format(cfg.clipboard_type, primary_bytes),
        ));
        // GNU advertises CF_UNICODETEXT for delayed rendering
        // (`src/w32select.c:765`) and `render` encodes that request with
        // `utf-16le-dos` when it is not the primary format
        // (`src/w32select.c:268-270`). An eager writer has to store those
        // bytes itself. Leaving the format absent lets Windows synthesize
        // CF_UNICODETEXT from CF_TEXT with CP_ACP, so a `utf-8-dos` "café"
        // pastes as "cafÃ©".
        if cfg.clipboard_type != CF_UNICODETEXT {
            let utf16 =
                encode_string_bytes_with_coding(ctx, string, Value::symbol("utf-16le-dos"))?;
            entries.push((CF_UNICODETEXT, nul_terminate_format(CF_UNICODETEXT, utf16)));
        }
        (cfg.dos_coding_system, entries)
    };

    let ok = with_backend(|b| b.set_formats(&format_entries));
    if ok {
        ctx.set_variable("last-coding-system-used", effective_coding);
        // GNU clears `next-selection-coding-system` only after OpenClipboard
        // succeeds (`src/w32select.c:784`). The `goto error` at line 737
        // skips that reset.
        ctx.set_variable("next-selection-coding-system", Value::NIL);
    }
    Ok(if ok { string } else { Value::NIL })
}

/// Mirror GNU `Fw32_get_clipboard_data` (`src/w32select.c:965-1180`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn w32_get_clipboard_data(ctx: &mut Context, _args: Vec<Value>) -> EvalResult {
    w32_get_clipboard_data_slice(ctx, &_args)
}

pub(crate) fn w32_get_clipboard_data_slice(ctx: &mut Context, _args: &[Value]) -> EvalResult {
    // GNU `src/w32select.c:979-982`: return nil when this Emacs owns the
    // clipboard (kill-ring handles own kills without round-tripping through
    // the OS clipboard).
    if with_backend(|b| b.is_owned_by_us()) {
        return Ok(Value::NIL);
    }

    let cfg = setup_config(ctx)?;
    let mut actual_type = cfg.clipboard_type;
    let mut use_configured_coding_system = true;

    let (raw_opt, locale_opt, default_lcid) = with_backend(|b| {
        let mut data = b.get_text_format(actual_type);
        if data.is_none()
            && actual_type == CF_UNICODETEXT
            && let Some(fallback) = b.get_text_format(CF_TEXT)
        {
            actual_type = CF_TEXT;
            use_configured_coding_system = false;
            data = Some(fallback);
        }
        let locale = if actual_type != CF_UNICODETEXT && data.is_some() {
            b.get_locale()
        } else {
            None
        };
        (data, locale, b.default_lcid())
    });

    let Some(raw) = raw_opt else {
        return Ok(Value::NIL);
    };

    let require_decoding = if actual_type == CF_UNICODETEXT {
        true
    } else {
        raw.iter().any(|&b| b >= 0x80)
    };

    if require_decoding {
        let next_cs = ctx.visible_variable_value_or_nil("next-selection-coding-system");
        let mut coding_system = Value::NIL;

        if use_configured_coding_system && !next_cs.is_nil() {
            coding_system = next_cs;
        } else if actual_type != CF_UNICODETEXT {
            let lcid = locale_opt.unwrap_or(default_lcid);
            if !use_configured_coding_system || lcid != default_lcid {
                let cp = with_backend(|b| b.cp_from_locale(lcid, actual_type));
                if !use_configured_coding_system || cp != cfg.codepage {
                    coding_system = Value::from_sym_id(intern(&coding_from_cp(cp)));
                }
            }
        }

        if coding_system.is_nil() {
            coding_system = ctx.visible_variable_value_or_nil("selection-coding-system");
        }
        ctx.set_variable("next-selection-coding-system", Value::NIL);

        let Some(dos_cs) = validate_coding_system(ctx, coding_system)? else {
            return Ok(Value::NIL);
        };

        let raw_val = Value::heap_string(LispString::from_unibyte(raw));
        let decoded =
            builtin_decode_coding_string_in_context(ctx, vec![raw_val, dos_cs, Value::T])?;
        ctx.set_variable("last-coding-system-used", dos_cs);
        Ok(decoded)
    } else {
        // Pure ASCII CF_TEXT / CF_OEMTEXT (`src/w32select.c:1121-1168`):
        // strip CR only before LF, preserve lone CR, set
        // `last-coding-system-used` to `raw-text`, and do NOT reset
        // `next-selection-coding-system`.
        let stripped = strip_crlf_preserve_lone_cr(&raw);
        ctx.set_variable("last-coding-system-used", Value::symbol("raw-text"));
        Ok(Value::heap_string(LispString::from_unibyte(stripped)))
    }
}

/// Mirror GNU `Fw32_selection_exists_p` (`src/w32select.c:1184-1226`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn w32_selection_exists_p(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    w32_selection_exists_p_slice(ctx, &args)
}

pub(crate) fn w32_selection_exists_p_slice(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let selection = args.first().copied().unwrap_or(Value::NIL);
    if !selection.is_symbol(ctx.symbol_mode()) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), selection],
        ));
    }
    if selection.as_symbol_name(ctx.symbol_mode()) != Some("CLIPBOARD") {
        return Ok(Value::NIL);
    }

    let cfg = setup_config(ctx)?;
    let exists = with_backend(|b| {
        b.enum_formats()
            .into_iter()
            .any(|(fmt, _)| fmt == cfg.clipboard_type || fmt == CF_TEXT)
    });
    Ok(if exists { Value::T } else { Value::NIL })
}

/// Mirror GNU `Fw32_selection_targets` (`src/w32select.c:1230-1310`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn w32_selection_targets(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    w32_selection_targets_slice(ctx, &args)
}

pub(crate) fn w32_selection_targets_slice(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let selection = args.first().copied().unwrap_or(Value::NIL);
    if !selection.is_symbol(ctx.symbol_mode()) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), selection],
        ));
    }
    if selection.as_symbol_name(ctx.symbol_mode()) != Some("CLIPBOARD") {
        return Ok(Value::NIL);
    }

    let _cfg = setup_config(ctx)?;
    let formats = with_backend(|b| b.enum_formats());
    let mut symbols = Vec::new();
    for (fmt, custom_name) in formats {
        if fmt == CF_LOCALE {
            continue;
        }
        if (fmt as usize) < STDFMT_NAME.len() {
            symbols.push(Value::from_sym_id(intern(STDFMT_NAME[fmt as usize])));
        } else if let Some(name) = custom_name
            && !name.is_empty()
        {
            symbols.push(Value::from_sym_id(intern(&name)));
        }
    }
    if symbols.is_empty() {
        Ok(Value::NIL)
    } else {
        Ok(Value::vector(symbols))
    }
}

/// Mirror GNU `Fw32__get_clipboard_data_media` (`src/w32select.c:880-963`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[inline]
pub(crate) fn w32_get_clipboard_data_media(ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    w32_get_clipboard_data_media_slice(ctx, &args)
}

pub(crate) fn w32_get_clipboard_data_media_slice(ctx: &mut Context, args: &[Value]) -> EvalResult {
    let formats = args[0];
    let temp_file = args[1];
    let is_textual = args[2];

    if !formats.is_list() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), formats],
        ));
    }
    if !temp_file.is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), temp_file],
        ));
    }

    let wanted: Vec<String> = neovm_value::value::list_to_vec(&formats)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_symbol_name(ctx.symbol_mode()).map(str::to_owned))
        .collect();
    if wanted.is_empty() {
        return Ok(Value::NIL);
    }

    let found = with_backend(|b| {
        for (fmt, custom_name) in b.enum_formats() {
            let name = if (fmt as usize) < STDFMT_NAME.len() {
                STDFMT_NAME[fmt as usize].to_owned()
            } else {
                custom_name.unwrap_or_default()
            };
            if !wanted.iter().any(|w| w == &name) {
                continue;
            }
            if fmt < CF_MAX && fmt != CF_DIBV5 {
                continue;
            }
            if name == "DIBV5" {
                // GDI+ DIBV5->PNG conversion is not wired yet; return nil so
                // callers fall through cleanly.
                return None;
            }
            if let Some(data) = b.get_raw_format(fmt) {
                return Some(data);
            }
            break;
        }
        None
    });

    let Some(data) = found else {
        return Ok(Value::NIL);
    };

    if is_textual.is_nil() {
        Ok(Value::heap_string(LispString::from_unibyte(data)))
    } else {
        // GNU `make_string` (`src/alloc.c:2214-2219`): valid multibyte stays
        // multibyte; a byte sequence that is not valid multibyte becomes a
        // unibyte string, so the original bytes survive. `from_utf8_lossy`
        // would replace them with U+FFFD.
        Ok(Value::heap_string(lisp_string_like_make_string(data)))
    }
}

/// Mirror GNU `make_string` (`src/alloc.c:2209-2222`).
fn lisp_string_like_make_string(data: Vec<u8>) -> LispString {
    let mut nchars = 0usize;
    let mut multibyte_nbytes = 0usize;
    let mut index = 0usize;
    while index < data.len() {
        let (input_bytes, output_bytes) =
            neovm_value::emacs_char::str_as_multibyte_span(&data[index..]);
        index += input_bytes;
        multibyte_nbytes += output_bytes;
        nchars += 1;
    }
    if data.len() == nchars || data.len() != multibyte_nbytes {
        LispString::from_unibyte(data)
    } else {
        match String::from_utf8(data) {
            Ok(text) => LispString::from_utf8(&text),
            // The metric said the bytes were valid multibyte. If they are
            // not UTF-8, keep them as eight-bit characters rather than
            // substituting U+FFFD.
            Err(err) => LispString::from_unibyte(err.into_bytes()),
        }
    }
}

// ---------------------------------------------------------------------------
// Real Win32 clipboard backend (`#[cfg(windows)]`)
// ---------------------------------------------------------------------------

/// Lossless Win32 clipboard ownership + write-deduplication state.
///
/// Pairing the finalized `GetClipboardSequenceNumber()` with the written
/// `(format, bytes)` entries makes it impossible for sequence ownership and
/// cached payloads to drift out of sync.
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct Win32WriteCache {
    last: Option<(u32, Vec<(u32, Vec<u8>)>)>,
}

#[cfg(any(windows, test))]
impl Win32WriteCache {
    fn is_owned_by_us(&self, current_seq: u32, owner_is_null: bool) -> bool {
        owner_is_null && matches!(self.last, Some((seq, _)) if seq == current_seq)
    }

    fn is_unchanged(
        &self,
        current_seq: u32,
        owner_is_null: bool,
        entries: &[(u32, Vec<u8>)],
    ) -> bool {
        owner_is_null
            && matches!(
                &self.last,
                Some((seq, cached)) if *seq == current_seq && cached.as_slice() == entries
            )
    }

    fn record(&mut self, seq: u32, entries: &[(u32, Vec<u8>)]) {
        self.last = Some((seq, entries.to_vec()));
    }

    fn clear(&mut self) {
        self.last = None;
    }
}

#[cfg(windows)]
struct Win32ClipboardBackend {
    write_cache: Win32WriteCache,
}

#[cfg(windows)]
impl Win32ClipboardBackend {
    fn new() -> Self {
        Self {
            write_cache: Win32WriteCache::default(),
        }
    }

    /// Open the Win32 clipboard with `NULL` owner HWND.
    ///
    /// Why `NULL` is safe here (and preferred over an unpumped hidden HWND in
    /// `--batch` and `-nw` sessions):
    /// 1. All formats are rendered eagerly with real `GlobalAlloc(GMEM_MOVEABLE)`
    ///    handles, never delayed (`NULL` data handles), so Windows never needs
    ///    to dispatch `WM_RENDERFORMAT` or `WM_RENDERALLFORMATS` to an owner
    ///    window message loop.
    /// 2. Ownership expiration (GNU's `WM_DESTROYCLIPBOARD` clearing
    ///    `current_text`) is tracked by recording `GetClipboardSequenceNumber()`
    ///    **after** `CloseClipboard()`. Windows 11 bumps the sequence number
    ///    while synthesizing formats during close, so a sample taken while the
    ///    clipboard is still open misses our own finalized number. A second
    ///    NULL-owner writer that runs between `drop(guard)` and that sample
    ///    can be recorded as ours; the window is one query wide.
    /// 3. Yields briefly on contention if another process momentarily holds
    ///    the clipboard lock (never calls blocking `thread::sleep` while a
    ///    QSBR mutator is registered, matching GNU `src/w32select.c:735-741`
    ///    which never sleeps inside `open_clipboard`).
    fn open_clipboard_with_retry() -> Option<Win32OpenClipboardGuard> {
        use windows_sys::Win32::System::DataExchange::OpenClipboard;
        for attempt in 0..16 {
            // SAFETY: OpenClipboard(NULL) is a standard Win32 call; the
            // returned guard pairs every successful open with CloseClipboard.
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Some(Win32OpenClipboardGuard);
            }
            if attempt + 1 < 16 {
                std::thread::yield_now();
            }
        }
        None
    }
}

#[cfg(windows)]
struct Win32OpenClipboardGuard;

#[cfg(windows)]
impl Drop for Win32OpenClipboardGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::DataExchange::CloseClipboard;
        // SAFETY: Paired with a successful OpenClipboard in this guard.
        unsafe {
            CloseClipboard();
        }
    }
}

#[cfg(windows)]
fn read_win32_hglobal(format: u32) -> Option<Vec<u8>> {
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    // SAFETY: Caller holds Win32OpenClipboardGuard.
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle);
        if size == 0 {
            return Some(Vec::new());
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle);
        Some(slice)
    }
}

#[cfg(windows)]
fn write_win32_hglobal(format: u32, bytes: &[u8]) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::SetClipboardData;
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };

    // SAFETY: Caller holds Win32OpenClipboardGuard. On SetClipboardData
    // success, Windows takes ownership of the HGLOBAL; on failure we free it.
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if hmem.is_null() {
            return false;
        }
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            GlobalFree(hmem);
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        GlobalUnlock(hmem);
        if SetClipboardData(format, hmem).is_null() {
            GlobalFree(hmem);
            return false;
        }
        true
    }
}

#[cfg(windows)]
impl W32ClipboardBackend for Win32ClipboardBackend {
    fn default_lcid(&self) -> u32 {
        use windows_sys::Win32::Globalization::GetUserDefaultLCID;
        // Drop sort order (`SORT_DEFAULT` = 0, low 16 bits = LANGID).
        // SAFETY: Stateless Win32 query.
        unsafe { GetUserDefaultLCID() & 0xFFFF }
    }

    fn ansicp(&self) -> u32 {
        use windows_sys::Win32::Globalization::GetACP;
        // SAFETY: Stateless Win32 query.
        unsafe { GetACP() }
    }

    fn oemcp(&self) -> u32 {
        use windows_sys::Win32::Globalization::GetOEMCP;
        // SAFETY: Stateless Win32 query.
        unsafe { GetOEMCP() }
    }

    fn cp_from_locale(&self, lcid: u32, format: u32) -> u32 {
        use windows_sys::Win32::Globalization::{
            GetLocaleInfoW, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_IDEFAULTCODEPAGE,
        };
        let variant = if format == CF_TEXT {
            LOCALE_IDEFAULTANSICODEPAGE
        } else {
            LOCALE_IDEFAULTCODEPAGE
        };
        let mut buf = [0u16; 32];
        // SAFETY: buf is a valid writable UTF-16 buffer of length 32.
        let len = unsafe { GetLocaleInfoW(lcid, variant, buf.as_mut_ptr(), buf.len() as i32) };
        if len > 1 {
            let text = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
            if let Ok(cp) = text.trim().parse::<u32>() {
                if cp == 0 {
                    return self.ansicp();
                }
                if cp == 1 {
                    return self.oemcp();
                }
                return cp;
            }
        }
        if format == CF_OEMTEXT {
            self.oemcp()
        } else {
            self.ansicp()
        }
    }

    fn is_owned_by_us(&self) -> bool {
        use windows_sys::Win32::System::DataExchange::{
            GetClipboardOwner, GetClipboardSequenceNumber,
        };
        // SAFETY: Stateless Win32 queries. We write with `OpenClipboard(NULL)`
        // (owner HWND is NULL), so checking both the post-close sequence number
        // and NULL owner rejects any external GUI app or NULL-owner writer.
        let (seq, owner_is_null) =
            unsafe { (GetClipboardSequenceNumber(), GetClipboardOwner().is_null()) };
        self.write_cache.is_owned_by_us(seq, owner_is_null)
    }

    fn set_formats(&mut self, entries: &[(u32, Vec<u8>)]) -> bool {
        use windows_sys::Win32::System::DataExchange::{
            EmptyClipboard, GetClipboardOwner, GetClipboardSequenceNumber,
        };
        // Fast lossless dedup: if no external process changed the Windows
        // clipboard since our last write and every encoded format is identical,
        // skip `OpenClipboard`/`EmptyClipboard`/`SetClipboardData` and avoid
        // flooding Win+V / RDP clipboard viewers with redundant updates.
        // SAFETY: Stateless Win32 queries.
        let (current_seq, owner_is_null) =
            unsafe { (GetClipboardSequenceNumber(), GetClipboardOwner().is_null()) };
        if self
            .write_cache
            .is_unchanged(current_seq, owner_is_null, entries)
        {
            return true;
        }
        let Some(guard) = Self::open_clipboard_with_retry() else {
            self.write_cache.clear();
            return false;
        };
        // SAFETY: Clipboard is open via `guard`.
        if unsafe { EmptyClipboard() } == 0 {
            self.write_cache.clear();
            return false;
        }
        for (format, bytes) in entries {
            if !write_win32_hglobal(*format, bytes) {
                self.write_cache.clear();
                return false;
            }
        }
        // Close the clipboard BEFORE sampling `GetClipboardSequenceNumber()`:
        // Windows synthesizes `CF_UNICODETEXT`/`CF_OEMTEXT` during
        // `CloseClipboard()` and advances the sequence number on close, so
        // sampling before close misses our own finalized sequence number.
        drop(guard);
        // SAFETY: Stateless Win32 query right after CloseClipboard.
        let finalized_seq = unsafe { GetClipboardSequenceNumber() };
        self.write_cache.record(finalized_seq, entries);
        true
    }

    fn get_text_format(&mut self, format: u32) -> Option<Vec<u8>> {
        let _guard = Self::open_clipboard_with_retry()?;
        let raw = read_win32_hglobal(format)?;
        if format == CF_UNICODETEXT {
            Some(extract_utf16le_bytes_before_nul(&raw).to_vec())
        } else {
            Some(extract_cstr_bytes_before_nul(&raw).to_vec())
        }
    }

    fn get_locale(&mut self) -> Option<u32> {
        let _guard = Self::open_clipboard_with_retry()?;
        let raw = read_win32_hglobal(CF_LOCALE)?;
        if raw.len() >= 4 {
            let lcid = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Some(lcid & 0xFFFF)
        } else {
            None
        }
    }

    fn get_raw_format(&mut self, format: u32) -> Option<Vec<u8>> {
        let _guard = Self::open_clipboard_with_retry()?;
        read_win32_hglobal(format)
    }

    fn enum_formats(&mut self) -> Vec<(u32, Option<String>)> {
        use windows_sys::Win32::System::DataExchange::{
            EnumClipboardFormats, GetClipboardFormatNameW,
        };
        let Some(_guard) = Self::open_clipboard_with_retry() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut fmt = 0u32;
        loop {
            // SAFETY: Clipboard is open via `_guard`.
            fmt = unsafe { EnumClipboardFormats(fmt) };
            if fmt == 0 {
                break;
            }
            let name = if fmt >= CF_MAX {
                let mut buf = [0u16; 256];
                // SAFETY: buf is a valid writable UTF-16 buffer.
                let len =
                    unsafe { GetClipboardFormatNameW(fmt, buf.as_mut_ptr(), buf.len() as i32) };
                if len > 0 {
                    Some(String::from_utf16_lossy(&buf[..len as usize]))
                } else {
                    None
                }
            } else {
                None
            };
            out.push((fmt, name));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// In-memory Win32 clipboard backend (for NEOMACS_W32_ISOLATED_CLIPBOARD=1 and
// cross-platform unit tests)
// ---------------------------------------------------------------------------

pub(crate) struct InMemoryW32Clipboard {
    sequence: u32,
    owned_sequence: Option<u32>,
    formats: Vec<(u32, Option<String>, Vec<u8>)>,
    locale: Option<u32>,
    ansicp: u32,
    oemcp: u32,
    default_lcid: u32,
    synthesize_text_formats: bool,
}

impl InMemoryW32Clipboard {
    pub(crate) fn new() -> Self {
        Self {
            sequence: 1,
            owned_sequence: None,
            formats: Vec::new(),
            locale: None,
            ansicp: DEFAULT_ANSI_CP,
            oemcp: DEFAULT_OEM_CP,
            default_lcid: DEFAULT_US_LCID,
            synthesize_text_formats: true,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn set_foreign_formats(
        &mut self,
        entries: Vec<(u32, Option<String>, Vec<u8>)>,
        locale: Option<u32>,
        synthesize: bool,
    ) {
        self.sequence = self.sequence.wrapping_add(1);
        self.formats = entries;
        self.locale = locale;
        self.synthesize_text_formats = synthesize;
    }

    fn find_format(&self, format: u32) -> Option<&[u8]> {
        self.formats
            .iter()
            .find(|(f, _, _)| *f == format)
            .map(|(_, _, data)| data.as_slice())
    }
}

impl W32ClipboardBackend for InMemoryW32Clipboard {
    fn default_lcid(&self) -> u32 {
        self.default_lcid
    }

    fn ansicp(&self) -> u32 {
        self.ansicp
    }

    fn oemcp(&self) -> u32 {
        self.oemcp
    }

    fn cp_from_locale(&self, _lcid: u32, format: u32) -> u32 {
        if format == CF_OEMTEXT {
            self.oemcp
        } else {
            self.ansicp
        }
    }

    fn is_owned_by_us(&self) -> bool {
        self.owned_sequence == Some(self.sequence)
    }

    fn set_formats(&mut self, entries: &[(u32, Vec<u8>)]) -> bool {
        self.sequence = self.sequence.wrapping_add(1);
        self.formats = entries
            .iter()
            .map(|(fmt, data)| (*fmt, None, data.clone()))
            .collect();
        self.locale = Some(self.default_lcid);
        self.owned_sequence = Some(self.sequence);
        true
    }

    fn get_text_format(&mut self, format: u32) -> Option<Vec<u8>> {
        if let Some(raw) = self.find_format(format) {
            return Some(if format == CF_UNICODETEXT {
                extract_utf16le_bytes_before_nul(raw).to_vec()
            } else {
                extract_cstr_bytes_before_nul(raw).to_vec()
            });
        }
        if !self.synthesize_text_formats {
            return None;
        }
        // Mirror Windows synthesized clipboard formats between CF_UNICODETEXT
        // and CF_TEXT/CF_OEMTEXT.
        if format == CF_UNICODETEXT {
            let ansi = self.find_format(CF_TEXT)?;
            let trimmed = extract_cstr_bytes_before_nul(ansi);
            let mut out = Vec::with_capacity(trimmed.len() * 2);
            for &b in trimmed {
                out.extend_from_slice(&(b as u16).to_le_bytes());
            }
            return Some(out);
        }
        if format == CF_TEXT || format == CF_OEMTEXT {
            let u16_raw = self.find_format(CF_UNICODETEXT)?;
            let trimmed = extract_utf16le_bytes_before_nul(u16_raw);
            let units: Vec<u16> = trimmed
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let text = String::from_utf16_lossy(&units);
            let bytes: Vec<u8> = text
                .chars()
                .map(|ch| if (ch as u32) <= 0xFF { ch as u8 } else { b'?' })
                .collect();
            return Some(bytes);
        }
        None
    }

    fn get_locale(&mut self) -> Option<u32> {
        self.locale
    }

    fn get_raw_format(&mut self, format: u32) -> Option<Vec<u8>> {
        self.find_format(format).map(|s| s.to_vec())
    }

    fn enum_formats(&mut self) -> Vec<(u32, Option<String>)> {
        let mut out: Vec<(u32, Option<String>)> = self
            .formats
            .iter()
            .map(|(fmt, name, _)| (*fmt, name.clone()))
            .collect();
        if self.locale.is_some() && !out.iter().any(|(f, _)| *f == CF_LOCALE) {
            out.push((CF_LOCALE, None));
        }
        out
    }
}

#[cfg(feature = "test-support")]
pub(crate) fn reset_in_memory_clipboard_for_test(
    entries: Vec<(u32, Option<String>, Vec<u8>)>,
    locale: Option<u32>,
    synthesize: bool,
) {
    let lock = W32_CLIPBOARD_BACKEND.get_or_init(|| Mutex::new(default_backend()));
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let mut mem = InMemoryW32Clipboard::new();
    mem.set_foreign_formats(entries, locale, synthesize);
    *guard = Box::new(mem);
}

#[cfg(feature = "test-support")]
pub fn read_backend_text_format_for_test(format: u32) -> Option<Vec<u8>> {
    with_backend(|b| b.get_text_format(format))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_w32_coding_config_matches_gnu_strstr_and_codepage_rules() {
        assert_eq!(
            parse_w32_coding_config("utf-16le-dos", 1252, 437),
            (CF_UNICODETEXT, 1252)
        );
        assert_eq!(
            parse_w32_coding_config("mule-utf-16be-dos", 1252, 437),
            (CF_UNICODETEXT, 1252)
        );
        // "myutf-16-dos" has no '-' before "utf-16", so GNU selects CF_TEXT.
        assert_eq!(
            parse_w32_coding_config("myutf-16-dos", 1252, 437),
            (CF_TEXT, 1252)
        );
        assert_eq!(
            parse_w32_coding_config("utf-8-dos", 1252, 437),
            (CF_TEXT, 1252)
        );
        assert_eq!(
            parse_w32_coding_config("cp437-dos", 1252, 437),
            (CF_OEMTEXT, 437)
        );
        assert_eq!(
            parse_w32_coding_config("windows-1252-dos", 1252, 437),
            (CF_TEXT, 1252)
        );
    }

    #[test]
    fn encode_and_strip_crlf_preserve_lone_cr() {
        assert_eq!(encode_windows_crlf(b"a\nb\rc\n"), b"a\r\nb\rc\r\n");
        assert_eq!(strip_crlf_preserve_lone_cr(b"a\r\nb\rc\r\n"), b"a\nb\rc\n");
        assert_eq!(strip_crlf_preserve_lone_cr(b"lone\rcr"), b"lone\rcr");
    }

    #[test]
    fn win32_write_cache_dedups_only_when_owned_and_identical() {
        let mut cache = Win32WriteCache::default();
        let entry_a = vec![(CF_UNICODETEXT, b"a\0\0\0".to_vec())];
        let entry_b = vec![(CF_UNICODETEXT, b"b\0\0\0".to_vec())];

        assert!(!cache.is_owned_by_us(42, true));
        assert!(!cache.is_unchanged(42, true, &entry_a));

        cache.record(42, &entry_a);
        assert!(cache.is_owned_by_us(42, true));
        assert!(cache.is_unchanged(42, true, &entry_a));
        // Distinct payload always writes.
        assert!(!cache.is_unchanged(42, true, &entry_b));
        // Foreign clipboard write (bumped sequence or non-null owner) invalidates dedup.
        assert!(!cache.is_owned_by_us(43, true));
        assert!(!cache.is_unchanged(43, true, &entry_a));
        assert!(!cache.is_owned_by_us(42, false));
        assert!(!cache.is_unchanged(42, false, &entry_a));

        cache.clear();
        assert!(!cache.is_owned_by_us(42, true));
        assert!(!cache.is_unchanged(42, true, &entry_a));
    }
}
