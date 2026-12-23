//! Unicode utility functions for the Rust layout engine.
//!
//! Pure functions for UTF-8 decoding, character width classification,
//! grapheme cluster collection, and glyphless character detection.

use neovm_core::emacs_core::emacs_char::{EmacsChar, string_char};

/// The two character interpretations used by GNU string and buffer storage.
///
/// Keeping this distinction explicit prevents an unibyte `0x80` from being
/// mistaken for the first byte of an Emacs multibyte character.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EmacsTextStorage {
    Unibyte,
    Multibyte,
}

impl EmacsTextStorage {
    pub(crate) const fn from_multibyte(is_multibyte: bool) -> Self {
        if is_multibyte {
            Self::Multibyte
        } else {
            Self::Unibyte
        }
    }
}

/// Borrowed Emacs text storage tagged with its byte interpretation.
///
/// Carrying the storage tag together with the bytes makes it impossible for a
/// layout consumer to accidentally decode unibyte raw bytes as UTF-8 or lose
/// `BYTE8_TO_CHAR` identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EmacsTextSlice<'a> {
    Unibyte(&'a [u8]),
    Multibyte(&'a [u8]),
}

impl<'a> EmacsTextSlice<'a> {
    pub(crate) const fn new(bytes: &'a [u8], storage: EmacsTextStorage) -> Self {
        match storage {
            EmacsTextStorage::Unibyte => Self::Unibyte(bytes),
            EmacsTextStorage::Multibyte => Self::Multibyte(bytes),
        }
    }

    pub(crate) const fn from_multibyte(bytes: &'a [u8], is_multibyte: bool) -> Self {
        Self::new(bytes, EmacsTextStorage::from_multibyte(is_multibyte))
    }

    #[cfg(test)]
    pub(crate) const fn unibyte(bytes: &'a [u8]) -> Self {
        Self::Unibyte(bytes)
    }

    #[cfg(test)]
    pub(crate) const fn multibyte(bytes: &'a [u8]) -> Self {
        Self::Multibyte(bytes)
    }

    pub(crate) fn from_lisp_string(string: &'a neovm_core::heap_types::LispString) -> Self {
        Self::from_multibyte(string.as_bytes(), string.is_multibyte())
    }

    pub(crate) const fn as_bytes(self) -> &'a [u8] {
        match self {
            Self::Unibyte(bytes) | Self::Multibyte(bytes) => bytes,
        }
    }

    pub(crate) const fn len(self) -> usize {
        self.as_bytes().len()
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.as_bytes().is_empty()
    }

    pub(crate) fn get_byte(self, idx: usize) -> Option<u8> {
        self.as_bytes().get(idx).copied()
    }

    pub(crate) fn slice_from(self, start: usize) -> Self {
        match self {
            Self::Unibyte(bytes) => Self::Unibyte(bytes.get(start..).unwrap_or_default()),
            Self::Multibyte(bytes) => Self::Multibyte(bytes.get(start..).unwrap_or_default()),
        }
    }

    pub(crate) fn slice_range(self, range: std::ops::Range<usize>) -> Option<Self> {
        match self {
            Self::Unibyte(bytes) => bytes.get(range).map(Self::Unibyte),
            Self::Multibyte(bytes) => bytes.get(range).map(Self::Multibyte),
        }
    }

    /// Decode the first character without narrowing Emacs's 22-bit character
    /// domain to Rust's Unicode-only [`char`].
    pub(crate) fn decode_first(self) -> Option<(EmacsChar, usize)> {
        match self {
            Self::Unibyte(bytes) => {
                let first = *bytes.first()?;
                // GNU `get_next_display_element` converts every non-ASCII byte
                // from unibyte text with `BYTE8_TO_CHAR` before display-table,
                // glyphless, and printable classification (xdisp.c:8469-8481).
                Some((EmacsChar::from_unibyte_byte(first), 1))
            }
            Self::Multibyte(bytes) => {
                if bytes.is_empty() {
                    return None;
                }
                Some(string_char(bytes))
            }
        }
    }

    /// Decode one character starting at `byte_idx`.
    pub(crate) fn decode_at(self, byte_idx: usize) -> Option<(EmacsChar, usize)> {
        self.slice_from(byte_idx).decode_first()
    }

    /// Decode one plain Unicode scalar eligible for the `row_route` fast path.
    ///
    /// - In `Unibyte` storage, only ASCII bytes (`< 0x80`) are routable; raw
    ///   eight-bit bytes `0x80..=0xFF` return `None` so the canonical pipeline
    ///   renders them as 4-column octal escapes (`\NNN`).
    /// - In `Multibyte` storage, only canonically-encoded Unicode scalar values
    ///   (`ch.len_utf8() == len`) are routable; raw-byte overlong sequences,
    ///   non-Unicode Emacs extended chars, and malformed bytes return `None`.
    pub(crate) fn decode_routable_char_at(self, byte_idx: usize) -> Option<(char, usize)> {
        match self {
            Self::Unibyte(bytes) => {
                let byte = *bytes.get(byte_idx)?;
                byte.is_ascii().then_some((byte as char, 1))
            }
            Self::Multibyte(bytes) => {
                let rest = bytes.get(byte_idx..)?;
                if rest.is_empty() {
                    return None;
                }
                let (character, len) = string_char(rest);
                let ch = character.as_rust_char()?;
                (len > 0 && ch.len_utf8() == len).then_some((ch, len))
            }
        }
    }

    /// Scan up to `'\n'`, end of slice, or `max_chars` characters starting at
    /// `start_byte_idx`, returning `(byte_len, char_len)`.
    pub(crate) fn scan_line_prefix(
        self,
        start_byte_idx: usize,
        max_chars: usize,
    ) -> (usize, usize) {
        let limit = max_chars.max(1);
        match self {
            Self::Unibyte(bytes) => {
                let rest = bytes.get(start_byte_idx..).unwrap_or_default();
                let window = &rest[..rest.len().min(limit)];
                let len = memchr::memchr(b'\n', window).unwrap_or(window.len());
                (len, len)
            }
            Self::Multibyte(bytes) => {
                let mut byte_len = 0usize;
                let mut char_len = 0usize;
                while char_len < limit {
                    match bytes.get(start_byte_idx + byte_len) {
                        None | Some(&b'\n') => break,
                        Some(&byte) => {
                            byte_len += 1;
                            if (byte & 0xC0) != 0x80 {
                                char_len += 1;
                            }
                        }
                    }
                }
                (byte_len, char_len)
            }
        }
    }

    /// Return the first and last decoded characters in this slice, honoring its
    /// storage representation.
    pub(crate) fn first_and_last_char(self) -> Option<(EmacsChar, EmacsChar)> {
        let mut offset = 0usize;
        let len = self.len();
        let mut first = None;
        let mut last = None;
        while offset < len {
            let Some((character, ch_len)) = self.decode_at(offset) else {
                break;
            };
            if ch_len == 0 {
                break;
            }
            first.get_or_insert(character);
            last = Some(character);
            offset = offset.saturating_add(ch_len);
        }
        Some((first?, last?))
    }
}

/// Decode one character without narrowing Emacs's 22-bit character domain to
/// Rust's Unicode-only [`char`].
pub(crate) fn decode_emacs_char(
    bytes: &[u8],
    storage: EmacsTextStorage,
) -> Option<(EmacsChar, usize)> {
    EmacsTextSlice::new(bytes, storage).decode_first()
}

/// Check if a character is a wide (CJK, emoji, …) character that
/// occupies 2 display columns.
///
/// Delegates to [`neovm_core::encoding::char_width`] so the layout
/// engine and the elisp `char-width` builtin share the same Unicode
/// tables (transcribed from `lisp/international/characters.el`'s
/// default `char-width-table`). Keep them unified here rather than
/// maintaining a second copy of the ranges.
pub(crate) fn is_wide_char(ch: char) -> bool {
    neovm_core::encoding::char_width(ch) == 2
}

/// Check if a codepoint is an emoji that should have wide (2-column) presentation.
#[cfg(test)]
pub(crate) fn is_emoji_presentation(cp: u32) -> bool {
    // Emoticons
    (0x1F600..=0x1F64F).contains(&cp)
    // Miscellaneous Symbols and Pictographs
    || (0x1F300..=0x1F5FF).contains(&cp)
    // Transport and Map Symbols
    || (0x1F680..=0x1F6FF).contains(&cp)
    // Supplemental Symbols and Pictographs
    || (0x1F900..=0x1F9FF).contains(&cp)
    // Symbols and Pictographs Extended-A
    || (0x1FA00..=0x1FA6F).contains(&cp)
    || (0x1FA70..=0x1FAFF).contains(&cp)
    // Dingbats (selected emoji)
    || (0x2702..=0x27B0).contains(&cp)
    // Regional Indicator Symbols
    || (0x1F1E0..=0x1F1FF).contains(&cp)
    // Playing cards, mahjong, dominos
    || cp == 0x1F004  // mahjong red dragon
    || cp == 0x1F0CF // playing card black joker
    // Skin tone modifiers (display-width 0 when following emoji, but 2 when standalone)
    // We'll treat them as part of clusters, so this is just for standalone
}

/// Check if a character is a grapheme cluster extender: it should be
/// bundled with the preceding base character for proper rendering.
///
/// Delegates to [`neovm_core::encoding::char_width`] for the 0-width
/// check (matching GNU Emacs's default `char-width-table`), plus a
/// few explicit codepoints that GNU does not mark zero-width in the
/// char-width-table but which still cluster with the preceding base
/// character on the terminal: the ZWJ `U+200D`, the Combining
/// Enclosing Keycap `U+20E3`, and the skin-tone Emoji Modifier range
/// `U+1F3FB..U+1F3FF`.
pub(crate) fn is_cluster_extender(ch: char) -> bool {
    // Control characters are zero-width in GNU's char-width-table but are
    // never grapheme extenders: UAX#29 puts Cc chars on cluster boundaries,
    // and GNU composes across them only never — find_newline's composition
    // walk assumes "a newline can never be composed" (composite.c).  Without
    // this guard a measurement span swallows the newline and merges the
    // lines around it into one shaping run.
    if ch.is_control() {
        return false;
    }
    if neovm_core::encoding::char_width(ch) == 0 {
        return true;
    }
    let cp = ch as u32;
    cp == 0x200D || cp == 0x20E3 || (0x1F3FB..=0x1F3FF).contains(&cp)
}

/// Check if a codepoint is a Regional Indicator Symbol. A pair of these
/// forms a flag emoji; the layout walk composes the second one into the
/// first's grapheme cluster (see `engine.rs` cluster-continuation logic).
pub(crate) fn is_regional_indicator(cp: u32) -> bool {
    (0x1F1E6..=0x1F1FF).contains(&cp)
}

/// Collect a grapheme cluster starting with the base character `base_ch`.
/// Peeks at subsequent bytes in `remaining` to find cluster extenders.
///
/// Returns (cluster_string, extra_bytes_consumed, extra_chars_consumed).
/// If there are no extenders, returns (None, 0, 0) — use single-char path.
#[cfg(test)]
pub(crate) fn collect_grapheme_cluster(
    base_ch: char,
    remaining: &[u8],
) -> (Option<String>, usize, usize) {
    let mut extra_bytes = 0usize;
    let mut extra_chars = 0usize;
    let mut cluster = String::new();
    cluster.push(base_ch);

    let mut peek = 0usize;
    let base_is_ri = is_regional_indicator(base_ch as u32);

    loop {
        if peek >= remaining.len() {
            break;
        }
        let Some((next_ec, next_len)) = EmacsTextSlice::multibyte(remaining).decode_at(peek) else {
            break;
        };
        let next_ch = next_ec.as_rust_char().unwrap_or('\u{FFFD}');

        if next_ch == '\u{200D}' {
            // ZWJ: consume it AND the next character (emoji ZWJ sequence)
            cluster.push(next_ch);
            peek += next_len;
            extra_bytes += next_len;
            extra_chars += 1;

            // Consume the character after ZWJ
            if peek < remaining.len()
                && let Some((zjoin_ec, zjoin_len)) =
                    EmacsTextSlice::multibyte(remaining).decode_at(peek)
            {
                cluster.push(zjoin_ec.as_rust_char().unwrap_or('\u{FFFD}'));
                peek += zjoin_len;
                extra_bytes += zjoin_len;
                extra_chars += 1;
            }
        } else if is_cluster_extender(next_ch) && next_ch != '\u{200D}' {
            // Combining mark, variation selector, skin tone modifier, etc.
            cluster.push(next_ch);
            peek += next_len;
            extra_bytes += next_len;
            extra_chars += 1;
        } else if base_is_ri
            && is_regional_indicator(next_ch as u32)
            && cluster.chars().count() == 1
        {
            // Second regional indicator forms a flag pair
            cluster.push(next_ch);
            extra_bytes += next_len;
            extra_chars += 1;
            break; // Flags are exactly 2 regional indicators
        } else {
            break;
        }
    }

    if extra_chars > 0 {
        (Some(cluster), extra_bytes, extra_chars)
    } else {
        (None, 0, 0)
    }
}

/// Check if a character is potentially glyphless and should be looked up
/// in the glyphless-char-display char-table.
/// This is a fast pre-filter — only chars in these ranges trigger the FFI call.
#[cfg(test)]
pub(crate) fn is_potentially_glyphless(ch: char) -> bool {
    let cp = ch as u32;
    // C1 control characters (0x80-0x9F)
    (0x80..=0x9F).contains(&cp)
    // Soft hyphen (sometimes glyphless)
    || cp == 0xAD
    // Unicode format/control characters
    || (0x200B..=0x200F).contains(&cp)  // ZWSP, ZWNJ, ZWJ, LRM, RLM
    || (0x202A..=0x202E).contains(&cp)  // bidi embedding
    || (0x2060..=0x2069).contains(&cp)  // word joiner, invisible separators
    || (0x2028..=0x2029).contains(&cp)  // line/paragraph separator
    || cp == 0xFEFF                      // BOM / ZWNBSP
    || (0xFFF0..=0xFFFD).contains(&cp)  // specials (interlinear annotation, replacement)
    // Emacs raw bytes (BYTE8 encoding: 0x3FFF80..0x3FFFFF)
    || (0x3FFF80..=0x3FFFFF).contains(&cp)
    // Unassigned/private use — only very high ranges
    || (0xE0000..=0xE007F).contains(&cp) // tags block
}

#[cfg(test)]
#[path = "unicode/tests/unicode_test.rs"]
mod tests;
