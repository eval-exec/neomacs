use crate::emacs_char::EmacsChar;
use crate::error::LispCondition;
use crate::tagged::value::SymbolMode;
use crate::{
    error::{Flow, signal},
    intern::{intern, resolve_sym},
    value::{Value, ValueKind, VecLikeType, list_to_vec},
};

pub const KEY_CHAR_META: i64 = 0x8000000;
pub const KEY_CHAR_CTRL: i64 = 0x4000000;
pub const KEY_CHAR_SHIFT: i64 = 0x2000000;
pub const KEY_CHAR_SUPER: i64 = 0x0800000;
pub const KEY_CHAR_HYPER: i64 = 0x1000000;
pub const KEY_CHAR_ALT: i64 = 0x0400000;
pub const KEY_CHAR_MOD_MASK: i64 =
    KEY_CHAR_META | KEY_CHAR_CTRL | KEY_CHAR_SHIFT | KEY_CHAR_SUPER | KEY_CHAR_HYPER | KEY_CHAR_ALT;
pub const KEY_CHAR_CODE_MASK: i64 = 0x3FFFFF;
const EVENT_MOD_UP: i64 = 1 << 0;
const EVENT_MOD_DOWN: i64 = 1 << 1;
const EVENT_MOD_DRAG: i64 = 1 << 2;
const EVENT_MOD_CLICK: i64 = 1 << 3;
const EVENT_MOD_DOUBLE: i64 = 1 << 4;
const EVENT_MOD_TRIPLE: i64 = 1 << 5;

fn event_char_code(event: &Value) -> Option<i64> {
    match event.kind() {
        ValueKind::Fixnum(ch) => Some(i64::from(ch as u32)),
        _ => None,
    }
}

fn event_char_fits_in_gnu_event_string(code: i64) -> bool {
    let string_char_mask = KEY_CHAR_META - 1;
    (code & string_char_mask) < 0o200
}

pub fn make_event_array_value(events: &[Value]) -> Value {
    let mut bytes = Vec::with_capacity(events.len());

    for event in events {
        let Some(code) = event_char_code(event) else {
            return Value::vector(events.to_vec());
        };
        if !event_char_fits_in_gnu_event_string(code) {
            return Value::vector(events.to_vec());
        }

        let mut byte = (code & (KEY_CHAR_META - 1)) as u8;
        if (code & KEY_CHAR_META) != 0 {
            byte |= 0x80;
        }
        bytes.push(byte);
    }

    Value::heap_string(crate::heap_types::LispString::from_unibyte(bytes))
}

fn invalid_single_key_error() -> Flow {
    signal(
        "error",
        vec![Value::string(
            "KEY must be an integer, cons, symbol, or string",
        )],
    )
}

fn control_char_suffix(code: i64) -> Option<char> {
    match code {
        0 => Some('@'),
        1..=26 => char::from_u32((code as u32) + 96),
        28 => Some('\\'),
        29 => Some(']'),
        30 => Some('^'),
        31 => Some('_'),
        _ => None,
    }
}

fn named_char_name(code: i64) -> Option<&'static str> {
    match code {
        9 => Some("TAB"),
        13 => Some("RET"),
        27 => Some("ESC"),
        32 => Some("SPC"),
        127 => Some("DEL"),
        _ => None,
    }
}

pub fn split_symbol_modifiers(mut name: &str) -> (String, &str) {
    let mut prefix = String::new();
    let is_single_char = |s: &str| {
        let mut chars = s.chars();
        chars.next().is_some() && chars.next().is_none()
    };
    loop {
        if let Some(rest) = name.strip_prefix("C-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("C-");
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("M-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("M-");
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("S-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("S-");
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("s-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("s-");
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("H-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("H-");
            name = rest;
            continue;
        }
        if let Some(rest) = name.strip_prefix("A-") {
            if is_single_char(rest) {
                break;
            }
            prefix.push_str("A-");
            name = rest;
            continue;
        }
        break;
    }
    (prefix, name)
}

/// Describe a symbol key event, preserving GNU `Fsingle_key_description`'s
/// per-branch string shape (`src/keymap.c:2340-2364`).
///
/// With `no_angles` non-nil GNU returns `Fsymbol_name (key)` with its own
/// representation. Otherwise it scans the ASCII modifier prefix, inserts
/// `<`/`>`, and calls `build_string (buffer)`, whose `make_string` rule
/// classifies the bracketed bytes as unibyte/multibyte.
fn describe_symbol_key(name: &crate::heap_types::LispString, no_angles: bool) -> KeyDescription {
    if no_angles {
        return KeyDescription::from_lisp_string(name);
    }
    let sym = name.as_bytes();
    let mut i = 0;
    while i + 3 < sym.len() && sym[i + 1] == b'-' && b"CMSsHA".contains(&sym[i]) {
        i += 2;
    }
    let mut out = Vec::with_capacity(sym.len() + 2);
    out.extend_from_slice(&sym[..i]);
    out.push(b'<');
    out.extend_from_slice(&sym[i..]);
    out.push(b'>');
    KeyDescription::from_auto_emacs_bytes(out)
}

/// Append CODE to OUT in Emacs's internal multibyte encoding, GNU's
/// `CHAR_STRING` (character.c:101-140).
///
/// A key description is Emacs TEXT, not a Rust `String`: an eight-bit
/// raw-byte character (`#x3FFF80`..`#x3FFFFF`) and a non-Unicode code are
/// perfectly good Emacs characters but are not Unicode scalar values, so
/// pushing them through `char` or `String` is exactly the loss `EmacsChar`
/// exists to prevent (issue #131). GNU encodes a raw byte back to its single
/// byte via `CHAR_TO_BYTE8` + `BYTE8_STRING` and the description holds that
/// one character.
fn push_emacs_char(out: &mut Vec<u8>, code: EmacsChar) {
    let mut buf = [0u8; crate::emacs_char::MAX_MULTIBYTE_LENGTH];
    let len = code.char_string(&mut buf);
    out.extend_from_slice(&buf[..len]);
}

/// GNU `push_key_description` (`src/keymap.c:2189-2310`). Every integer has a
/// description: the bits above the meta bit mean nothing, and what is left
/// below the modifiers is always a character.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn describe_int_key(code: i64) -> Vec<u8> {
    let mods = code & KEY_CHAR_MOD_MASK;
    let base = code & KEY_CHAR_CODE_MASK;

    let ctrl = (mods & KEY_CHAR_CTRL) != 0;
    let meta = (mods & KEY_CHAR_META) != 0;

    let push_prefixes = |out: &mut Vec<u8>, with_ctrl: bool| {
        let effective = if with_ctrl {
            mods | KEY_CHAR_CTRL
        } else {
            mods & !KEY_CHAR_CTRL
        };
        for &(bit, prefix) in &KEY_MODIFIER_PREFIXES {
            if (effective & bit) != 0 {
                out.extend_from_slice(prefix.as_bytes());
            }
        }
    };

    let mut out = Vec::new();

    // Emacs renders M-TAB style integer events through control notation (`C-M-i`),
    // while plain/shift/super/alt TAB keeps named `TAB` rendering.
    let tab_meta_control_notation = base == 9 && meta;
    if !tab_meta_control_notation && let Some(name) = named_char_name(base) {
        push_prefixes(&mut out, ctrl);
        out.extend_from_slice(name.as_bytes());
        return out;
    }

    if let Some(sfx) = control_char_suffix(base) {
        push_prefixes(&mut out, true);
        out.push(sfx.to_ascii_lowercase() as u8);
        return out;
    }

    push_prefixes(&mut out, ctrl);
    // GNU reaches `CHAR_STRING` for every remaining code, raw byte or not
    // (keymap.c:2296-2301).
    match EmacsChar::from_code(base as u32) {
        Some(base_char) => push_emacs_char(&mut out, base_char),
        None => return format!("[{}]", mods | base).into_bytes(),
    }
    out
}

/// A single key event's description as Lisp text, mirroring GNU
/// `Fsingle_key_description`'s two string shapes (`keymap.c:2333-2366`).
///
/// Bytes rather than a `String` because a description can contain characters
/// that are not Unicode scalar values -- an eight-bit raw byte is the whole
/// point of ledger entry 56. The enum makes GNU's representation choice
/// explicit instead of carrying a boolean beside the bytes:
///
/// - [`Self::Multibyte`] is `make_specified_string (tem, -1, p - tem, 1)`:
///   integer character events (and fixnum intervals built from them) are
///   always multibyte, even when they contain only ASCII (`"a"`, `"TAB"`).
/// - [`Self::Unibyte`] is the result of `build_string`, `Fsymbol_name`, or
///   `Fcopy_sequence` whose contents/flag are unibyte (ASCII symbol events
///   such as `<tab>`, and copied unibyte string events).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyDescription {
    Unibyte(Vec<u8>),
    Multibyte(Vec<u8>),
}

impl KeyDescription {
    fn from_lisp_string(string: &crate::heap_types::LispString) -> Self {
        let bytes = string.as_bytes().to_vec();
        if string.is_multibyte() {
            Self::Multibyte(bytes)
        } else {
            Self::Unibyte(bytes)
        }
    }

    /// Classify raw Emacs bytes with GNU `make_string`'s rule (`alloc.c:2209`):
    /// valid non-ASCII multibyte sequences select `Multibyte`; ASCII-only or
    /// invalid byte sequences stay `Unibyte`.
    fn from_auto_emacs_bytes(bytes: Vec<u8>) -> Self {
        let metrics = crate::emacs_char::parse_str_as_multibyte(&bytes);
        if bytes.len() == metrics.chars || bytes.len() != metrics.nbytes {
            Self::Unibyte(bytes)
        } else {
            Self::Multibyte(bytes)
        }
    }

    /// Borrow the Emacs-encoded bytes, regardless of the multibyte flag.
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Unibyte(bytes) | Self::Multibyte(bytes) => bytes,
        }
    }

    /// Consume the description and return its Emacs-encoded bytes.
    pub fn into_bytes(self) -> Vec<u8> {
        match self {
            Self::Unibyte(bytes) | Self::Multibyte(bytes) => bytes,
        }
    }

    /// Whether GNU's result is a multibyte Lisp string.
    pub fn is_multibyte(&self) -> bool {
        matches!(self, Self::Multibyte(_))
    }

    /// GNU `concat` of two description components: the result is multibyte if
    /// either side is; a unibyte side's high bytes are promoted to eight-bit
    /// Emacs characters exactly as `LispString::concat` does.
    pub fn concat(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unibyte(mut left), Self::Unibyte(right)) => {
                left.extend_from_slice(&right);
                Self::Unibyte(left)
            }
            (Self::Unibyte(left), Self::Multibyte(right)) => {
                let mut bytes = crate::emacs_char::str_to_multibyte(&left);
                bytes.extend_from_slice(&right);
                Self::Multibyte(bytes)
            }
            (Self::Multibyte(mut left), Self::Unibyte(right)) => {
                left.extend_from_slice(&crate::emacs_char::str_to_multibyte(&right));
                Self::Multibyte(left)
            }
            (Self::Multibyte(mut left), Self::Multibyte(right)) => {
                left.extend_from_slice(&right);
                Self::Multibyte(left)
            }
        }
    }

    /// Join key-description components with an unibyte separator using
    /// `Fconcat` semantics: an empty sequence is `empty_unibyte_string`, and
    /// the result promotes only if a component is multibyte.
    pub fn join_with_unibyte_separator<I>(parts: I, separator: &[u8]) -> Self
    where
        I: IntoIterator<Item = Self>,
    {
        let mut iter = parts.into_iter();
        let Some(first) = iter.next() else {
            return Self::Unibyte(Vec::new());
        };
        let sep = || Self::Unibyte(separator.to_vec());
        let mut result = first;
        for part in iter {
            result = result.concat(sep()).concat(part);
        }
        result
    }

    /// Rebuild the exact Lisp string GNU returns, preserving representation.
    pub fn into_lisp_string(self) -> crate::heap_types::LispString {
        match self {
            Self::Unibyte(bytes) => crate::heap_types::LispString::from_unibyte(bytes),
            Self::Multibyte(bytes) => crate::heap_types::LispString::from_emacs_bytes(bytes),
        }
    }
}

/// A single key event's description, as Emacs-encoded BYTES.
///
/// Callers that need Lisp text should use [`describe_single_key_text`] so the
/// unibyte/multibyte flag is preserved; this byte-only entry point remains
/// for Rust-side labels (messages, logs) that decode lossily.
pub fn describe_single_key_value(
    value: &Value,
    no_angles: bool,
    mode: SymbolMode,
) -> Result<Vec<u8>, Flow> {
    describe_single_key_text(value, no_angles, mode).map(KeyDescription::into_bytes)
}

/// Describe one key event, preserving GNU's unibyte/multibyte choice.
pub fn describe_single_key_text(
    value: &Value,
    no_angles: bool,
    mode: SymbolMode,
) -> Result<KeyDescription, Flow> {
    let value = mode.unwrap(*value);
    let describe_symbol =
        |name: &crate::heap_types::LispString| describe_symbol_key(name, no_angles);
    match value.kind() {
        // GNU `make_specified_string (tem, -1, ..., 1)`: always multibyte.
        ValueKind::Fixnum(n) => Ok(KeyDescription::Multibyte(describe_int_key(n))),
        ValueKind::Symbol(id) => Ok(describe_symbol(crate::intern::resolve_sym_lisp_string(id))),
        ValueKind::T => Ok(describe_symbol(crate::intern::resolve_sym_lisp_string(
            crate::intern::T_SYM_ID,
        ))),
        ValueKind::Nil => Ok(describe_symbol(crate::intern::resolve_sym_lisp_string(
            crate::intern::NIL_SYM_ID,
        ))),
        // GNU `Fcopy_sequence (key)`: preserve both the bytes and the input
        // string's multibyte flag, rather than decoding.
        ValueKind::String => Ok(KeyDescription::from_lisp_string(
            value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload"),
        )),
        ValueKind::Cons => {
            // A cons of two fixnums is AN INTERVAL FROM A MAP-CHAR-TABLE, and
            // GNU renders it FROM..TO (keymap.c:2322-2329). It has no
            // "(MOD . CHAR) modifier event" case: measured on GNU 31.0.90,
            // (single-key-description (cons 1 ?x)) is "C-a..x", not "S-x".
            //
            // describe-bindings depends on this. The widest key in the global
            // section is a raw-byte range from the self-insert-command
            // char-table, so rendering it as one modified character narrows
            // the section and shifts describe-map--align-section's column for
            // every row beneath it.
            if let (Some(_), Some(_)) = (value.cons_car().as_fixnum(), value.cons_cdr().as_fixnum())
            {
                // GNU `concat3` of two multibyte fixnum descriptions and the
                // unibyte ".." separator: the result is multibyte.
                let left = describe_single_key_text(&value.cons_car(), no_angles, mode)?;
                let right = describe_single_key_text(&value.cons_cdr(), no_angles, mode)?;
                let mut bytes = left.into_bytes();
                bytes.extend_from_slice(b"..");
                bytes.extend_from_slice(&right.into_bytes());
                return Ok(KeyDescription::Multibyte(bytes));
            }
            if let Some(items) = lucid_event_type_list(&value, mode) {
                let converted = convert_lucid_event_list(&items, mode)
                    .map_err(EventDescriptionError::into_flow)?;
                return describe_single_key_text(&converted, no_angles, mode);
            }
            // GNU EVENT_HEAD strips exactly one event wrapper, ignoring its
            // position payload (which need not even be a proper list).
            let head = value.cons_car();
            if head.is_cons() {
                Err(invalid_single_key_error())
            } else {
                describe_single_key_text(&head, no_angles, mode)
            }
        }
        _ => Err(invalid_single_key_error()),
    }
}

/// GNU `Fkey_description`'s `add_meta` state: a lone `meta_prefix_char` is
/// held so the following event can absorb the meta bit, or rendered literally
/// when that event cannot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MetaPrefixState {
    Idle,
    Pending,
}

/// GNU `Fkey_description` (`src/keymap.c:2104-2185`) over an event sequence.
///
/// A lone ESC (27) folds the meta bit onto the next event when that event is a
/// non-meta fixnum other than ESC itself; otherwise the pending ESC is
/// rendered literally and the current event processed normally. Components are
/// joined with unibyte `" "` under `Fconcat` semantics, and an empty sequence
/// returns `empty_unibyte_string`.
pub fn describe_key_sequence(
    events: &[Value],
    symbol_mode: SymbolMode,
) -> Result<KeyDescription, Flow> {
    const META_PREFIX_CHAR: i64 = 27;
    let mut rendered: Vec<KeyDescription> = Vec::with_capacity(events.len());
    let mut meta_prefix = MetaPrefixState::Idle;
    for event in events {
        let event_fixnum = event.as_fixnum();
        if meta_prefix == MetaPrefixState::Pending {
            let absorbs_meta = match event_fixnum {
                Some(code) if code != META_PREFIX_CHAR && (code & KEY_CHAR_META) == 0 => Some(code),
                _ => None,
            };
            match absorbs_meta {
                Some(code) => {
                    rendered.push(describe_single_key_text(
                        &Value::fixnum(code | KEY_CHAR_META),
                        false,
                        symbol_mode,
                    )?);
                    meta_prefix = MetaPrefixState::Idle;
                    continue;
                }
                None => {
                    rendered.push(describe_single_key_text(
                        &Value::fixnum(META_PREFIX_CHAR),
                        false,
                        symbol_mode,
                    )?);
                    if event_fixnum == Some(META_PREFIX_CHAR) {
                        // Still pending: the following event may absorb it.
                        continue;
                    }
                    meta_prefix = MetaPrefixState::Idle;
                }
            }
        } else if event_fixnum == Some(META_PREFIX_CHAR) {
            meta_prefix = MetaPrefixState::Pending;
            continue;
        }
        rendered.push(describe_single_key_text(event, false, symbol_mode)?);
    }
    if meta_prefix == MetaPrefixState::Pending {
        rendered.push(describe_single_key_text(
            &Value::fixnum(META_PREFIX_CHAR),
            false,
            symbol_mode,
        )?);
    }
    Ok(KeyDescription::join_with_unibyte_separator(rendered, b" "))
}

/// GNU `Ftext_char_description`'s validation and rendering (`keymap.c:2395`).
///
/// The printable/control ASCII arms use `make_string` and are unibyte; a
/// non-ASCII character uses `make_multibyte_string` and is always multibyte.
pub fn describe_text_char(value: Value) -> Result<KeyDescription, Flow> {
    let code = match value.kind() {
        ValueKind::Fixnum(n) if (0..=KEY_CHAR_CODE_MASK).contains(&n) => n,
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), value],
            ));
        }
    };
    let rendered: Vec<u8> = match code {
        0 => b"^@".to_vec(),
        1..=26 => {
            let mut bytes = vec![b'^'];
            bytes.push(
                char::from_u32((code as u32) + 64).expect("control-letter rendering must be ASCII")
                    as u8,
            );
            bytes
        }
        27 => b"^[".to_vec(),
        28 => b"^\\".to_vec(),
        29 => b"^]".to_vec(),
        30 => b"^^".to_vec(),
        31 => b"^_".to_vec(),
        127 => b"^?".to_vec(),
        // GNU splits on `ASCII_CHAR_P (c)` (`keymap.c:2406`): a printable ASCII
        // character takes the `make_string` arm and is UNIBYTE.
        32..=126 => vec![code as u8],
        // GNU's non-ASCII arm: `CHAR_STRING (c, str)` then
        // `make_multibyte_string (str, 1, len)` (`keymap.c:2406-2411`) -- one
        // character, encoded, whether or not it is a Unicode scalar value.
        _ => {
            let Some(ch) = EmacsChar::from_code(code as u32) else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("characterp"), value],
                ));
            };
            return Ok(KeyDescription::Multibyte(ch.to_emacs_bytes()));
        }
    };
    Ok(KeyDescription::Unibyte(rendered))
}

pub fn key_sequence_values(value: &Value) -> Result<Vec<Value>, Flow> {
    match value.kind() {
        ValueKind::Nil => Ok(vec![]),
        ValueKind::String => {
            let string = value.as_lisp_string().expect("string");
            if !string.is_multibyte() {
                return Ok(string
                    .as_bytes()
                    .iter()
                    .map(|&byte| {
                        let code = if byte & 0x80 != 0 {
                            KEY_CHAR_META | i64::from(byte & 0x7f)
                        } else {
                            i64::from(byte)
                        };
                        Value::fixnum(code)
                    })
                    .collect());
            }
            Ok(crate::strings_core::lisp_string_char_codes(string)
                .into_iter()
                .map(|code| Value::fixnum(code as i64))
                .collect())
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            // `Fsingle_key_description` converts a Lucid event type list.
            Ok(value
                .as_vector_data()
                .map(|data| data.iter().collect())
                .unwrap_or_default())
        }
        ValueKind::Cons => list_to_vec(value).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("sequencep"), *value],
            )
        }),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), *value],
        )),
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn event_modifier_bit(symbol: &str) -> Option<i64> {
    match symbol {
        "C" | "ctrl" | "control" => Some(KEY_CHAR_CTRL),
        "M" | "meta" => Some(KEY_CHAR_META),
        "S" | "shift" => Some(KEY_CHAR_SHIFT),
        "s" | "super" => Some(KEY_CHAR_SUPER),
        "H" | "hyper" => Some(KEY_CHAR_HYPER),
        "A" | "alt" => Some(KEY_CHAR_ALT),
        "up" => Some(EVENT_MOD_UP),
        "down" => Some(EVENT_MOD_DOWN),
        "drag" => Some(EVENT_MOD_DRAG),
        "click" => Some(EVENT_MOD_CLICK),
        "double" => Some(EVENT_MOD_DOUBLE),
        "triple" => Some(EVENT_MOD_TRIPLE),
        _ => None,
    }
}

fn parse_written_event_modifier(name: &str) -> Option<(i64, &str)> {
    [
        ("A-", KEY_CHAR_ALT),
        ("C-", KEY_CHAR_CTRL),
        ("H-", KEY_CHAR_HYPER),
        ("M-", KEY_CHAR_META),
        ("S-", KEY_CHAR_SHIFT),
        ("s-", KEY_CHAR_SUPER),
        ("double-", EVENT_MOD_DOUBLE),
        ("triple-", EVENT_MOD_TRIPLE),
        ("up-", EVENT_MOD_UP),
        ("down-", EVENT_MOD_DOWN),
        ("drag-", EVENT_MOD_DRAG),
    ]
    .into_iter()
    .find_map(|(prefix, bit)| name.strip_prefix(prefix).map(|rest| (bit, rest)))
}

pub fn reorder_event_symbol_modifiers(value: Value, mode: SymbolMode) -> Value {
    let Some(name) = value.as_symbol_name(mode) else {
        return value;
    };

    let mut rest = name;
    let mut modifiers = 0;
    let mut found_modifier = false;
    while let Some((modifier, next)) = parse_written_event_modifier(rest) {
        modifiers |= modifier;
        rest = next;
        found_modifier = true;
    }

    if !found_modifier {
        return value;
    }

    let canonical = format!("{}{}", event_modifier_prefix(modifiers), rest);
    if canonical == name {
        value
    } else {
        // GNU's `reorder_modifiers` keeps the symbol it was given and
        // `apply_modifiers` interns a derived name (src/keyboard.c). This
        // value helper has no obarray, so it resolves the canonical id;
        // the publication site that hands the event to Lisp (define-key,
        // the loader) publishes membership through the member funnels.
        Value::from_sym_id(intern(&canonical))
    }
}

/// Why GNU `Fevent_convert_list` refuses an event description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDescriptionError {
    /// More than one element is not a modifier name.
    TwoBases,
    /// The base is neither a character nor a symbol.
    InvalidBase,
}

impl EventDescriptionError {
    /// The error that GNU signals.
    pub fn into_flow(self) -> Flow {
        let message = match self {
            Self::TwoBases => "Two bases given in one event",
            Self::InvalidBase => "Invalid base event",
        };
        signal("error", vec![Value::string(message)])
    }
}

/// The elements of LIST as GNU `FOR_EACH_TAIL_SAFE` visits them, and the tail
/// that ended the walk: nil after a proper list. A circular list stops where
/// GNU notices the cycle.
fn safe_list_elements(list: Value) -> (Vec<Value>, Value) {
    let mut cycle = crate::list_scan::GnuTailCycle::new(list);
    let mut items = Vec::new();
    let mut tail = list;
    while tail.is_cons() {
        items.push(tail.cons_car());
        tail = tail.cons_cdr();
        if tail.is_cons() && cycle.check(tail).is_err() {
            break;
        }
    }
    (items, tail)
}

/// GNU `lucid_event_type_list_p` (`src/keyboard.c:8006-8029`), returning the
/// elements of a list that is one: a proper list of integers and symbols that
/// does not start like the position-bearing events.
pub fn lucid_event_type_list(value: &Value, mode: SymbolMode) -> Option<Vec<Value>> {
    if !value.is_cons()
        || matches!(
            value.cons_car().as_symbol_name(mode),
            Some("help-echo" | "vertical-line" | "mode-line" | "tab-line" | "header-line")
        )
    {
        return None;
    }
    let (items, tail) = safe_list_elements(*value);
    (tail.is_nil()
        && items
            .iter()
            .all(|item| item.is_symbol(mode) || item.as_fixnum().is_some()))
    .then_some(items)
}

/// Result of GNU `Fevent_convert_list` (`src/keyboard.c:7829-7887`), carrying
/// the `(base, modifiers)` pair needed to update `base`'s `modifier-cache`
/// property without reparsing the converted symbol.
#[derive(Clone, Copy, Debug)]
pub struct ConvertedEventDescription {
    pub event: Value,
    /// Present iff the event was produced by applying modifiers to a symbol
    /// base (GNU `apply_modifiers(modifiers, base)` at `src/keyboard.c:7883`).
    pub symbol_modifier_cache: Option<(crate::intern::SymId, u32)>,
}

/// GNU `Fevent_convert_list` (`src/keyboard.c:7829-7887`) on any object.
pub fn convert_event_description(
    description: Value,
    mode: SymbolMode,
) -> Result<Value, EventDescriptionError> {
    convert_event_description_with_cache(description, mode).map(|res| res.event)
}

/// GNU `Fevent_convert_list` (`src/keyboard.c:7829-7887`), also returning the
/// original `(base, modifiers)` pair for `modifier-cache` maintenance.
pub fn convert_event_description_with_cache(
    description: Value,
    mode: SymbolMode,
) -> Result<ConvertedEventDescription, EventDescriptionError> {
    convert_lucid_event_list_with_cache(&safe_list_elements(description).0, mode)
}

/// GNU `make_ctrl_char` (`src/keyboard.c:2178-2213`) for a character without
/// modifier bits.
fn make_ctrl_char(code: i64) -> i64 {
    match code {
        // The columns with the upper-case letters denote control characters. A
        // letter keeps that it was shifted.
        0x41..=0x5A => (code & !0x60) | KEY_CHAR_SHIFT,
        0x40..=0x5F | 0x61..=0x7A => code & !0x60,
        0..=0x1F => code,
        _ => code | KEY_CHAR_CTRL,
    }
}

/// Convert the elements of an event description such as `(meta shift up)` to
/// one event, as GNU `Fevent_convert_list` does. The last element is never a
/// modifier.
pub fn convert_lucid_event_list(
    items: &[Value],
    mode: SymbolMode,
) -> Result<Value, EventDescriptionError> {
    convert_lucid_event_list_with_cache(items, mode).map(|res| res.event)
}

fn convert_lucid_event_list_with_cache(
    items: &[Value],
    mode: SymbolMode,
) -> Result<ConvertedEventDescription, EventDescriptionError> {
    let mut modifiers = 0i64;
    let mut base = Value::NIL;
    for (index, item) in items.iter().enumerate() {
        let modifier = item
            .as_symbol_name(mode)
            .filter(|_| index + 1 < items.len())
            .and_then(event_modifier_bit);
        match modifier {
            Some(modifier) => modifiers |= modifier,
            None if !base.is_nil() => return Err(EventDescriptionError::TwoBases),
            None => base = *item,
        }
    }

    let Some(symbol) = base.as_symbol_id(mode) else {
        let Some(code) = base.as_fixnum() else {
            return Err(EventDescriptionError::InvalidBase);
        };
        return Ok(ConvertedEventDescription {
            event: apply_character_modifiers(modifiers, code),
            symbol_modifier_cache: None,
        });
    };
    let name = crate::intern::resolve_sym_lisp_string(symbol);
    // The symbol A refers to the character A. GNU reads one byte of the name,
    // also when its one character has more.
    if name.schars() == 1 {
        return Ok(ConvertedEventDescription {
            event: apply_character_modifiers(modifiers, i64::from(name.as_bytes()[0])),
            symbol_modifier_cache: None,
        });
    }
    let event = if modifiers == 0 {
        mode.unwrap(base)
    } else {
        // See `reorder_event_symbol_modifiers`: the derived modifier spelling
        // resolves a canonical id here; the publication site makes it a member.
        Value::from_sym_id(intern(&format!(
            "{}{}",
            event_modifier_prefix(modifiers),
            resolve_sym(symbol)
        )))
    };
    Ok(ConvertedEventDescription {
        event,
        symbol_modifier_cache: Some((symbol, modifiers as u32)),
    })
}

fn apply_character_modifiers(mut modifiers: i64, mut code: i64) -> Value {
    // `(shift a)` is A.
    if modifiers & KEY_CHAR_SHIFT != 0 && (0x61..=0x7A).contains(&code) {
        code -= 0x20;
        modifiers &= !KEY_CHAR_SHIFT;
    }
    if modifiers & KEY_CHAR_CTRL != 0 {
        code = make_ctrl_char(code);
        modifiers &= !KEY_CHAR_CTRL;
    }
    Value::fixnum(modifiers | code)
}

/// Canonical GNU Emacs keyboard modifier prefixes matching
/// `apply_modifiers_uncached` (`src/keyboard.c:7495-7500`) and
/// `Fsingle_key_description` (`src/keymap.c:2240-2260`): `A-C-H-M-S-s-`.
const KEY_MODIFIER_PREFIXES: [(i64, &str); 6] = [
    (KEY_CHAR_ALT, "A-"),
    (KEY_CHAR_CTRL, "C-"),
    (KEY_CHAR_HYPER, "H-"),
    (KEY_CHAR_META, "M-"),
    (KEY_CHAR_SHIFT, "S-"),
    (KEY_CHAR_SUPER, "s-"),
];

/// Canonical GNU Emacs mouse/pointer modifier prefixes matching
/// `apply_modifiers_uncached` (`src/keyboard.c:7501-7505`):
/// `double-triple-up-down-drag-`.
/// The `click` modifier is denoted by the absence of down/drag/etc.
const MOUSE_MODIFIER_PREFIXES: [(i64, &str); 5] = [
    (EVENT_MOD_DOUBLE, "double-"),
    (EVENT_MOD_TRIPLE, "triple-"),
    (EVENT_MOD_UP, "up-"),
    (EVENT_MOD_DOWN, "down-"),
    (EVENT_MOD_DRAG, "drag-"),
];

/// Append GNU Emacs's canonical event modifier prefixes for `bits` onto `out`
/// (`apply_modifiers_uncached`, `src/keyboard.c:7495-7505`).
pub fn push_event_modifier_prefix(bits: i64, out: &mut String) {
    for &(bit, prefix) in &KEY_MODIFIER_PREFIXES {
        if (bits & bit) != 0 {
            out.push_str(prefix);
        }
    }
    for &(bit, prefix) in &MOUSE_MODIFIER_PREFIXES {
        if (bits & bit) != 0 {
            out.push_str(prefix);
        }
    }
}

pub fn event_modifier_prefix(bits: i64) -> String {
    let mut out = String::new();
    push_event_modifier_prefix(bits, &mut out);
    out
}

pub fn register_bootstrap_vars(obarray: &mut crate::symbol::Obarray) {
    use crate::value::Value;

    // keyboard.c:13991 DEFVAR_LISP at `13988',
    // `XSETINT (menu_prompt_more_char, ' ')' -- the character code 32, not the
    // string " ": `read_char_minibuf_menu_prompt' tests the event with `EQ'
    // and then, via `FIXNUMP' + `Ctl (XFIXNUM (...))', accepts its control
    // variant too (`keyboard.c:10370-10372'), so only a fixnum works.
    obarray.define_special_variable("menu-prompt-more-char", Value::fixnum(32));
    // keyboard.c:14147 DEFVAR_KBOARD, `kset_system_key_alist (kb, Qnil)' at
    // `keyboard.c:13127' for every new kboard.  `defvar_object` adoption
    // forwards it to per-keyboard slots (`forward::KeyboardVariable`).
    obarray.define_special_variable("system-key-alist", Value::NIL);
    // GNU `src/keyboard.c` defines these with DEFVAR_LISP.
    obarray.seed_value("help-char", Value::fixnum(8));
    obarray.make_special("help-char");
    obarray.seed_value("help-form", Value::NIL);
    obarray.make_special("help-form");
    obarray.seed_value("help-event-list", Value::NIL);
    obarray.make_special("help-event-list");
    obarray.seed_value("suggest-key-bindings", Value::T);
    // keyboard.c:14228 / 14224 -- DEFVAR_LISP, init nil.
    obarray.define_special_variable("timer-idle-list", Value::NIL);
    obarray.define_special_variable("timer-list", Value::NIL);
    obarray.seed_value("input-method-previous-message", Value::NIL);
    obarray.make_special("input-method-previous-message");
    // keyboard.c:13841 DEFVAR_INT, init 300.
    obarray.define_int_variable("auto-save-interval", 300);
    // keyboard.c:13850 DEFVAR_LISP, XSETFASTINT 30.
    obarray.define_special_variable("auto-save-timeout", Value::fixnum(30));
    obarray.seed_value("echo-keystrokes", Value::fixnum(1));
    obarray.make_special("echo-keystrokes");
    // keyboard.c:13869 DEFVAR_LISP, make_float (2.0) -- a float, not a fixnum.
    obarray.define_special_variable("polling-period", Value::make_float(2.0));
    // keyboard.c:13876 DEFVAR_LISP, make_fixnum 500.
    obarray.define_special_variable("double-click-time", Value::fixnum(500));
    // keyboard.c:13886 DEFVAR_INT, init 3.
    obarray.define_int_variable("double-click-fuzz", 3);
    // keyboard.c:13897 / 13903 DEFVAR_INT, init 0.
    obarray.define_int_variable("num-input-keys", 0);
    obarray.define_int_variable("num-nonmacro-input-events", 0);
    // keyboard.c:13908 DEFVAR_LISP, init nil.
    obarray.define_special_variable("last-event-frame", Value::NIL);
    // keyboard.c:13913 DEFVAR_LISP, init nil.
    obarray.define_special_variable("last-event-device", Value::NIL);
    // keyboard.c:13925 DEFVAR_LISP, with the comment "This variable is set up
    // in sysdep.c": `init_sys_modes' (src/sysdep.c:1112) starts it at Qnil and
    // assigns c_cc[VERASE] only for a live tty (src/sysdep.c:1130). Off a
    // terminal GNU reads nil, so a seeded 0 is a value it never has, and
    // `normal-erase-is-backspace-setup-frame' (lisp/simple.el) compares it
    // against ?\^H. The live value is supplied by the tty init path.
    obarray.seed_value("tty-erase-char", Value::NIL);
    obarray.make_special("tty-erase-char");
    // keyboard.c:13993 DEFVAR_INT, init 0.
    obarray.define_int_variable("extra-keyboard-modifiers", 0);
    // `inhibit-local-menu-bar-menus` is deliberately NOT seeded: GNU 31 has no
    // such variable -- neither `src/` nor `lisp/` mentions it (only
    // ChangeLog.16 does), and it is unbound in a GNU session, batch or GUI --
    // so seeding it invents a binding GNU does not have.
    // keyboard.c:13777 DEFVAR_LISP, XSETINT 033.
    obarray.define_special_variable("meta-prefix-char", Value::fixnum(27));
    // keyboard.c:14319 DEFVAR_LISP, init nil.
    obarray.define_special_variable("enable-disabled-menus-and-buttons", Value::NIL);
    // GNU `src/keyboard.c` defines this with DEFVAR_LISP and initializes it to Qt.
    obarray.seed_value("select-active-regions", Value::T);
    obarray.make_special("select-active-regions");
    // keyboard.c:14340 DEFVAR_LISP, init nil.
    obarray.define_special_variable("saved-region-selection", Value::NIL);
    // keyboard.c:14446 DEFVAR_LISP, init nil.
    obarray.define_c_hook_variable("post-select-region-hook");
    // keyboard.c:14459 DEFVAR_LISP, init nil.
    obarray.define_special_variable("current-key-remap-sequence", Value::NIL);
    // keyboard.c:14358 DEFVAR_LISP, init Qsigusr2.
    obarray.define_special_variable("debug-on-event", Value::symbol("sigusr2"));
    // keyboard.c:14422 DEFVAR_LISP, init nil.
    obarray.define_c_hook_variable("display-monitors-changed-functions");
    // keyboard.c:14287 DEFVAR_LISP, make_fixnum 2.
    obarray.define_special_variable("minibuffer-message-timeout", Value::fixnum(2));
    // keyboard.c:13834 DEFVAR_LISP, init nil.
    obarray.define_special_variable("this-original-command", Value::NIL);
    // keyboard.c:13744 DEFVAR_LISP, zero-initialized to nil.
    obarray.define_special_variable("last-nonmenu-event", Value::NIL);
    // keyboard.c:13803 DEFVAR_KBOARD; kboard slots start nil, and
    // `defvar_object` adoption forwards it to per-keyboard slots.
    obarray.define_special_variable("last-repeatable-command", Value::NIL);
    // macros.c:427 / macros.c:442 DEFVAR_KBOARD; kboard slots start nil.
    obarray.define_special_variable("defining-kbd-macro", Value::NIL);
    obarray.define_special_variable("last-kbd-macro", Value::NIL);
    // GNU `src/keyboard.c` initializes this to nil and makes it buffer-local-on-set.
    obarray.seed_value("deactivate-mark", Value::NIL);
    obarray.make_special("deactivate-mark");
    obarray.make_buffer_local("deactivate-mark", true);
    obarray.seed_value("input-method-function", Value::symbol("list"));
    obarray.make_special("input-method-function");
    obarray.seed_value("tab-bar-separator-image-expression", Value::NIL);
    obarray.make_special("tab-bar-separator-image-expression");
    obarray.seed_value("tool-bar-separator-image-expression", Value::NIL);
    obarray.make_special("tool-bar-separator-image-expression");
    // GNU `syms_of_keyboard` (`src/keyboard.c:14359-14360`):
    // `list2 (Qhandle_switch_frame, Qhandle_select_window)`.
    obarray.seed_value(
        "selection-inhibit-update-commands",
        Value::list(vec![
            Value::symbol("handle-switch-frame"),
            Value::symbol("handle-select-window"),
        ]),
    );
    obarray.seed_value("minor-mode-map-alist", Value::NIL);
    obarray.make_special("minor-mode-map-alist");
    obarray.seed_value("minor-mode-overriding-map-alist", Value::NIL);
    obarray.make_special("minor-mode-overriding-map-alist");
    obarray.seed_value("emulation-mode-map-alists", Value::NIL);
    obarray.make_special("emulation-mode-map-alists");
}

/// One mouse button as GNU event code maps it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Button4,
    Button5,
}
