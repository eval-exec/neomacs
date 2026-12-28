//! Win32/GDI localized font-family matching and indexing.
//!
//! Windows GDI (`EnumFontFamiliesEx`) matches a face against every localized
//! Win32 family name in its OpenType `name` table (name ID 1, exposed by
//! DirectWrite as `DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES`) as well as
//! its current-locale `LOGFONTW.lfFaceName` (`IDWriteGdiInterop::ConvertFontToLOGFONT`).
//!
//! DirectWrite's `IDWriteFontCollection::FindFamilyName` only indexes
//! typographic families (name ID 16), and `ConvertFontToLOGFONT` returns only
//! the active Windows locale's `lfFaceName` (for example `"霞鹜文楷等宽"` on
//! `zh-CN` Windows or `"Microsoft YaHei"` on `en-US` Windows). Keeping the
//! Win32 family-name policy and collection index in this pure module ensures:
//! - Both English (`en-US`) and localized (`zh-CN`, `ja-JP`, ...) Win32 family
//!   names match the same face regardless of the Windows UI/system locale.
//! - Win32 GDI subfamilies (`"Microsoft YaHei Light"`, `"微软雅黑 Light"`,
//!   `"Segoe UI Semibold"`) are indexed separately from their typographic parent
//!   (`"Microsoft YaHei"`), preserving GNU `EnumFontFamiliesEx` subfamily
//!   boundaries.
//! - Names longer than GDI's `LF_FACESIZE - 1` (31 UTF-16 code units) match
//!   both their untruncated Win32 name and their GDI-truncated `lfFaceName`.

use std::collections::HashMap;

/// Maximum UTF-16 code units in Windows `LOGFONTW.lfFaceName` excluding the
/// terminating NUL (`LF_FACESIZE - 1 = 31`).
pub(crate) const WIN32_LF_FACESIZE_MAX_UTF16: usize = 31;

/// Normalized lookup key for a Win32/GDI font family name.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Win32FamilyKey(String);

impl Win32FamilyKey {
    pub(crate) fn new(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('@') {
            return None;
        }
        Some(Self(trimmed.to_lowercase()))
    }

    pub(crate) fn truncated_lf_face_name(&self) -> Option<Self> {
        truncate_utf16_prefix(&self.0, WIN32_LF_FACESIZE_MAX_UTF16).and_then(|s| Self::new(&s))
    }
}

/// Position of one `IDWriteFont` inside DirectWrite's system `IDWriteFontCollection`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct Win32FaceSlot {
    pub(crate) dw_family_index: u32,
    pub(crate) dw_font_index: u32,
}

/// Validated, deduplicated set of Win32/GDI family names for one font face.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Win32FamilyNames {
    aliases: Vec<String>,
    keys: Vec<Win32FamilyKey>,
}

impl Win32FamilyNames {
    /// Build a face's Win32 family name set from:
    /// - `gdi_face_name`: current-locale `LOGFONTW.lfFaceName` from
    ///   `IDWriteGdiInterop::ConvertFontToLOGFONT`;
    /// - `win32_localized_names`: all localized strings from
    ///   `DWRITE_INFORMATIONAL_STRING_WIN32_FAMILY_NAMES` (OpenType name ID 1);
    /// - `typographic_fallback_names`: all localized strings from
    ///   `IDWriteFontFamily::GetFamilyNames`, consulted **only** when
    ///   `win32_localized_names` yields no valid names so Win32 subfamilies
    ///   never inherit their base typographic family name.
    pub(crate) fn collect(
        gdi_face_name: Option<&str>,
        win32_localized_names: &[String],
        typographic_fallback_names: &[String],
    ) -> Self {
        let mut names = Self::default();
        if let Some(gdi) = gdi_face_name {
            names.push_alias(gdi);
        }
        let mut added_win32 = false;
        for name in win32_localized_names {
            if names.push_alias(name) {
                added_win32 = true;
            }
        }
        if !added_win32 {
            for name in typographic_fallback_names {
                names.push_alias(name);
            }
        }
        names
    }

    fn push_alias(&mut self, raw: &str) -> bool {
        let trimmed = raw.trim();
        let Some(key) = Win32FamilyKey::new(trimmed) else {
            return false;
        };
        if !self.keys.contains(&key) {
            self.aliases.push(trimmed.to_owned());
            self.keys.push(key.clone());
        }
        if let Some(truncated_key) = key.truncated_lf_face_name()
            && !self.keys.contains(&truncated_key)
        {
            self.keys.push(truncated_key);
        }
        true
    }

    /// Whether `requested` matches any Win32/GDI family name of this face
    /// (case-insensitive across all locales, honoring GDI's 31-UTF-16-unit
    /// `lfFaceName` truncation).
    pub(crate) fn matches(&self, requested: &str) -> bool {
        let Some(key) = Win32FamilyKey::new(requested) else {
            return false;
        };
        if self.keys.contains(&key) {
            return true;
        }
        key.truncated_lf_face_name()
            .is_some_and(|truncated| self.keys.contains(&truncated))
    }

    /// All distinct display-form localized Win32 aliases (e.g., for GDI
    /// `GetTextFaceW` verification in `cell_metrics`).
    pub(crate) fn into_aliases(self) -> Vec<String> {
        self.aliases
    }

    fn keys(&self) -> &[Win32FamilyKey] {
        &self.keys
    }
}

/// Per-catalog-generation inverted index from normalized Win32 family names
/// (all locales + GDI subfamilies + `LF_FACESIZE` truncations) to DirectWrite
/// collection slots.
#[derive(Clone, Debug, Default)]
pub(crate) struct Win32FamilyIndex {
    by_key: HashMap<Win32FamilyKey, Vec<Win32FaceSlot>>,
}

impl Win32FamilyIndex {
    pub(crate) fn insert(&mut self, slot: Win32FaceSlot, names: &Win32FamilyNames) {
        for key in names.keys() {
            let slots = self.by_key.entry(key.clone()).or_default();
            if !slots.contains(&slot) {
                slots.push(slot);
            }
        }
    }

    pub(crate) fn slots(&self, requested: &str) -> &[Win32FaceSlot] {
        let Some(key) = Win32FamilyKey::new(requested) else {
            return &[];
        };
        if let Some(slots) = self.by_key.get(&key) {
            return slots.as_slice();
        }
        key.truncated_lf_face_name()
            .and_then(|truncated| self.by_key.get(&truncated))
            .map_or(&[], Vec::as_slice)
    }
}

/// Return the longest valid UTF-8 prefix of `name` that fits within `max_units`
/// UTF-16 code units, or `None` when `name` already fits.
fn truncate_utf16_prefix(name: &str, max_units: usize) -> Option<String> {
    let mut units = 0usize;
    for (byte_idx, ch) in name.char_indices() {
        let next = units + ch.len_utf16();
        if next > max_units {
            return Some(name[..byte_idx].to_owned());
        }
        units = next;
    }
    None
}

#[cfg(test)]
#[path = "tests/win32_family_names_test.rs"]
mod tests;
