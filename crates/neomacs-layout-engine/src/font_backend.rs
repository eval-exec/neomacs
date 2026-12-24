//! Platform font backend trait (render-boundary design §7).
//!
//! [`crate::font::resolver::FontResolver`] owns GNU-compatible fontset policy
//! and entity scoring. This module is the deliberately smaller platform half:
//! resolve native generic aliases, enumerate concrete candidates, report
//! coverage/spacing/metrics, and preserve an exact identity.

use neomacs_display_protocol::font::{
    FontBackendKind, FontFileAsset, FontMemoryAsset, FontOutlineAsset, ResolvedFontAdvance,
    ResolvedFontIdentity,
};
use neomacs_display_protocol::geometry::DeviceScale;
use neovm_core::emacs_core::display_host::{DriverPixelSize, NonPositivePixelSize};
use neovm_core::face::{FontSlant, FontWidth};
use std::fmt::{Display, Formatter};
use std::num::NonZeroU32;
#[cfg(any(target_os = "macos", windows))]
use std::path::Path;

#[cfg(any(target_os = "macos", windows))]
mod candidate_cache;
pub mod family_list;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "macos", windows, test))]
mod native_asset_cache;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use linux::FontconfigBackend;
#[cfg(target_os = "linux")]
pub use linux::family_list as linux_family_list;
#[cfg(target_os = "macos")]
pub use macos::CoreTextBackend;
#[cfg(target_os = "macos")]
pub(crate) use macos::CoreTextFaceCache;
#[cfg(all(test, target_os = "macos"))]
pub(crate) use macos::{ProcessFontRegistration, exact_coretext_face_opens};
#[cfg(windows)]
pub use windows::DirectWriteBackend;
#[cfg(windows)]
pub(crate) use windows::DirectWriteFaceCache;
#[cfg(all(test, windows))]
pub(crate) use windows::exact_directwrite_face_opens;
#[cfg(windows)]
pub use windows::w32_frame_family_list;

/// A non-empty platform font-family name.
///
/// Native APIs are allowed to return missing or empty metadata.  Keeping that
/// state out of the shared resolver means every family that crosses the
/// platform boundary is immediately usable by Lisp and by candidate lookup.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FontFamilyName(String);

impl FontFamilyName {
    pub fn new(name: impl Into<String>) -> Option<Self> {
        let name = name.into();
        let name = name.trim();
        (!name.is_empty()).then(|| Self(name.to_owned()))
    }

    /// A family name exactly as a platform enumeration reported it.  GNU's
    /// `list_family` drivers keep surrounding spaces; only an empty name is
    /// not a name.  Lookup inputs use [`Self::new`], which trims.
    pub fn listed(name: String) -> Option<Self> {
        (!name.is_empty()).then_some(Self(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

/// FAMILIES at their first occurrence, in order.  The CoreText listing keeps
/// the one-name-per-family form it has always had.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn distinct_families(
    families: impl IntoIterator<Item = FontFamilyName>,
) -> Vec<FontFamilyName> {
    let mut seen = std::collections::HashSet::new();
    families
        .into_iter()
        .filter(|family| seen.insert(family.clone()))
        .collect()
}

impl AsRef<str> for FontFamilyName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Display for FontFamilyName {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// Native design-unit metrics transported with an exact candidate.
///
/// The platform backend attaches these only after shared policy selects the
/// winner, avoiding per-candidate metric work and avoiding a FreeType reopen of
/// a CoreText/DirectWrite selection. Values are scaled to the layout pixel size
/// at the layout boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlatformFontDesignMetrics {
    pub units_per_em: u32,
    pub ascent: i32,
    pub descent: i32,
    pub line_gap: i32,
    pub max_advance: i32,
    pub space_advance: i32,
    pub average_advance: i32,
}

impl PlatformFontDesignMetrics {
    pub fn at_pixel_size(self, pixel_size: f32) -> Option<crate::font::probe::FontPxMetrics> {
        if self.units_per_em == 0 || !pixel_size.is_finite() || pixel_size <= 0.0 {
            return None;
        }
        let scale = pixel_size / self.units_per_em as f32;
        let scaled = |value: i32| (value as f32 * scale).round() as i32;
        let ascent = scaled(self.ascent).max(0);
        let descent = scaled(self.descent).max(0);
        let line_gap = scaled(self.line_gap).max(0);
        Some(crate::font::probe::FontPxMetrics {
            pixel_size: pixel_size.round().max(1.0) as u32,
            // macOS and the shared design-unit scaler keep the line gap.
            // Windows cell height does not: DirectWriteBackend::cell_metrics
            // reads GDI TEXTMETRIC and ignores tmExternalLeading.
            height: (ascent + descent + line_gap).max(1),
            ascent,
            descent,
            max_width: scaled(self.max_advance).max(0),
            space_width: scaled(self.space_advance).max(0),
            average_width: scaled(self.average_advance).max(0),
        })
    }
}

/// Positive GDI character-em pixel height (`LOGFONTW::lfHeight = -size`) shared
/// across `LOGFONTW` creation and `GdiTextMetric::cell`.
///
/// Bounding at `i32::MAX` makes negation overflow unrepresentable and guarantees
/// `read_gdi_text_metric` and `gdi_cell_metrics` never round `pixel_size` differently.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GdiPixelSize(NonZeroU32);

#[cfg(any(windows, test))]
impl GdiPixelSize {
    pub(crate) const ONE: Self = Self(NonZeroU32::MIN);

    pub(crate) fn from_pixel_size(pixel_size: f32) -> Self {
        if !pixel_size.is_finite() || pixel_size <= 0.0 {
            return Self::ONE;
        }
        // `i32::MAX as f32` rounds up to `2^31`, so any float `>= i32::MAX as f32`
        // would cast to `i32::MIN` and overflow negation; clamp explicitly to `i32::MAX`.
        let rounded = pixel_size.round();
        let clamped = if rounded >= i32::MAX as f32 {
            i32::MAX as u32
        } else {
            (rounded as u32).max(1)
        };
        Self(NonZeroU32::new(clamped).unwrap_or(NonZeroU32::MIN))
    }

    pub(crate) const fn as_u32(self) -> u32 {
        self.0.get()
    }

    /// GNU `w32font_open_internal` sets `logfont.lfHeight = -size` (`src/w32font.c:1075`).
    pub(crate) const fn negated_lf_height(self) -> i32 {
        -(self.0.get() as i32)
    }
}

/// GNU `w32font_open_internal`'s `logfont.lfHeight = -size`
/// (`src/w32font.c:1072-1075`), by the sign of the entity's pixel size.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GdiLfHeight {
    /// A positive size: negative `lfHeight`, the character em.
    CharacterEm(GdiPixelSize),
    /// Size 0: `lfHeight` 0, which lets GDI's font mapper pick its default
    /// height.
    MapperDefault,
    /// A negative size: positive `lfHeight`, the character-cell height.
    CellHeight(NonZeroU32),
}

#[cfg(any(windows, test))]
impl GdiLfHeight {
    /// The LOGFONT height w32font asks for when GNU hands it `requested`.
    pub(crate) fn for_driver_chosen(requested: NonPositivePixelSize) -> Self {
        match NonZeroU32::new(requested.get().unsigned_abs()) {
            Some(cell) => Self::CellHeight(cell),
            None => Self::MapperDefault,
        }
    }

    pub(crate) fn lf_height(self) -> i32 {
        match self {
            Self::CharacterEm(size) => size.negated_lf_height(),
            Self::MapperDefault => 0,
            // `unsigned_abs` of an `i32` fits back into `i32` except for
            // `i32::MIN`, whose magnitude saturates.
            Self::CellHeight(cell) => i32::try_from(cell.get()).unwrap_or(i32::MAX),
        }
    }
}

/// Where the `LOGFONTW` passed to `CreateFontIndirectW` originated.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogfontOrigin {
    DirectWriteInterop,
    MatchMetadataFallback,
}

/// Result of comparing `CreateFontFaceFromHdc(dc)` against the expected DirectWrite face.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HdcFaceProbe {
    SameFile,
    DifferentFile,
    Unavailable,
}

/// Why GDI's selected font was refused instead of trusting its `TEXTMETRIC` or face.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GdiRefusalReason {
    DifferentFile,
    HdcFaceUnavailableOnDirectWriteLogfont,
    UnverifiedFallbackLogfont,
}

/// Authoritative file decision during `DirectWriteBackend::finalize_match`.
///
/// When GDI selects a different installed copy of the exact requested face (or
/// one of its DirectWrite localized Win32 family aliases), finalization rebinds
/// the `PlatformFontMatch` (`identity` + `asset`) to GDI's `IDWriteFontFace` so
/// GDI `TEXTMETRIC`, DirectWrite glyph advances, and swash/renderer outlines all
/// come from one font file.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GdiFinalizationDecision {
    KeepExactFile,
    RebindToGdiFile {
        realized: String,
    },
    KeepWhenHdcUnavailable {
        realized: String,
    },
    Refuse {
        reason: GdiRefusalReason,
        realized: Option<String>,
    },
}

/// Decision when reading GDI `TEXTMETRIC` for an already-finalized `PlatformFontMatch`.
///
/// By construction there is NO variant that accepts `HdcFaceProbe::DifferentFile`:
/// a realized font may never pair GDI metrics from file B with advances/outlines
/// from file A. Different-file GDI authority must be rebound during `finalize_match`.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GdiMetricDecision {
    AcceptExactFile,
    AcceptWhenHdcUnavailable {
        realized: String,
    },
    RefuseDifferentFile {
        realized: Option<String>,
    },
    Refuse {
        reason: GdiRefusalReason,
        realized: Option<String>,
    },
}

#[cfg(any(windows, test))]
fn gdi_face_name_matches(accepted_face_names: &[&str], realized_face: Option<&str>) -> bool {
    let Some(realized) = realized_face.map(str::trim).filter(|name| !name.is_empty()) else {
        return false;
    };
    accepted_face_names.iter().any(|accepted| {
        let accepted = accepted.trim();
        !accepted.is_empty() && accepted.eq_ignore_ascii_case(realized)
    })
}

#[cfg(any(windows, test))]
fn gdi_unavailable_refusal(origin: LogfontOrigin) -> GdiRefusalReason {
    match origin {
        LogfontOrigin::DirectWriteInterop => {
            GdiRefusalReason::HdcFaceUnavailableOnDirectWriteLogfont
        }
        LogfontOrigin::MatchMetadataFallback => GdiRefusalReason::UnverifiedFallbackLogfont,
    }
}

/// Classify GDI face selection during `DirectWriteBackend::finalize_match`.
#[cfg(any(windows, test))]
pub(crate) fn classify_gdi_finalization(
    origin: LogfontOrigin,
    hdc_probe: HdcFaceProbe,
    accepted_face_names: &[&str],
    realized_face: Option<String>,
) -> GdiFinalizationDecision {
    match hdc_probe {
        HdcFaceProbe::SameFile => GdiFinalizationDecision::KeepExactFile,
        HdcFaceProbe::DifferentFile => {
            if let Some(realized) = realized_face
                .as_deref()
                .filter(|name| gdi_face_name_matches(accepted_face_names, Some(name)))
            {
                GdiFinalizationDecision::RebindToGdiFile {
                    realized: realized.to_owned(),
                }
            } else {
                GdiFinalizationDecision::Refuse {
                    reason: GdiRefusalReason::DifferentFile,
                    realized: realized_face,
                }
            }
        }
        HdcFaceProbe::Unavailable => {
            if let Some(realized) = realized_face
                .as_deref()
                .filter(|name| gdi_face_name_matches(accepted_face_names, Some(name)))
            {
                GdiFinalizationDecision::KeepWhenHdcUnavailable {
                    realized: realized.to_owned(),
                }
            } else {
                GdiFinalizationDecision::Refuse {
                    reason: gdi_unavailable_refusal(origin),
                    realized: realized_face,
                }
            }
        }
    }
}

/// Classify GDI face selection during `read_gdi_text_metric`.
///
/// Refuses `HdcFaceProbe::DifferentFile` unconditionally so cell metrics and
/// rendered/measured glyphs cannot disagree on which font file they came from.
#[cfg(any(windows, test))]
pub(crate) fn classify_gdi_metric_read(
    origin: LogfontOrigin,
    hdc_probe: HdcFaceProbe,
    accepted_face_names: &[&str],
    realized_face: Option<String>,
) -> GdiMetricDecision {
    match hdc_probe {
        HdcFaceProbe::SameFile => GdiMetricDecision::AcceptExactFile,
        HdcFaceProbe::DifferentFile => GdiMetricDecision::RefuseDifferentFile {
            realized: realized_face,
        },
        HdcFaceProbe::Unavailable => {
            if let Some(realized) = realized_face
                .as_deref()
                .filter(|name| gdi_face_name_matches(accepted_face_names, Some(name)))
            {
                GdiMetricDecision::AcceptWhenHdcUnavailable {
                    realized: realized.to_owned(),
                }
            } else {
                GdiMetricDecision::Refuse {
                    reason: gdi_unavailable_refusal(origin),
                    realized: realized_face,
                }
            }
        }
    }
}

/// TEXTMETRIC fields GNU `w32font_open_internal` copies into the font object
/// (`src/w32font.c` at emacs-31.1 `a360712c9d`).
///
/// Uniscribe and HarfBuzz do not recompute these. `uniscribe_open` calls
/// `w32font_open_internal` and then only installs the glyph-index cache.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GdiTextMetric {
    pub ascent: i32,
    pub descent: i32,
    /// `tmExternalLeading`. The cell height does not include this.
    #[cfg_attr(not(test), allow(dead_code))]
    pub external_leading: i32,
    /// `tmInternalLeading`: the part of `tmHeight` above the character em.
    pub internal_leading: i32,
    pub ave_char_width: i32,
    pub max_char_width: i32,
}

#[cfg(any(windows, test))]
impl GdiTextMetric {
    /// GNU sets `ascent = tmAscent`, `descent = tmDescent`,
    /// `height = ascent + descent` (the `tmHeight + tmExternalLeading`
    /// assignment is commented out), `max_width = tmMaxCharWidth`, and
    /// `space_width = average_width = tmAveCharWidth`.
    /// The character em GDI realized: `tmHeight - tmInternalLeading`,
    /// where `tmHeight = tmAscent + tmDescent`.
    pub(crate) fn character_em(self) -> Option<NonZeroU32> {
        let em = self.ascent + self.descent - self.internal_leading;
        u32::try_from(em).ok().and_then(NonZeroU32::new)
    }

    pub(crate) fn cell(self, pixel_size: u32) -> crate::font::probe::FontPxMetrics {
        let pixel_size = pixel_size.max(1);
        crate::font::probe::FontPxMetrics {
            pixel_size,
            height: self.ascent.saturating_add(self.descent).max(1),
            ascent: self.ascent.max(0),
            descent: self.descent.max(0),
            max_width: self.max_char_width.max(0),
            space_width: self.ave_char_width.max(0),
            average_width: self.ave_char_width.max(0),
        }
    }
}

/// GNU `w32_encode_weight` (`src/w32font.c`). `gnu_numeric` is
/// [`neovm_core::face::FontWeight::gnu_numeric`], not a CSS weight.
#[cfg(any(windows, test))]
pub(crate) fn gdi_weight_from_gnu_numeric(gnu_numeric: u16) -> i32 {
    if gnu_numeric >= 210 {
        900
    } else if gnu_numeric >= 205 {
        800
    } else if gnu_numeric >= 200 {
        700
    } else if gnu_numeric >= 180 {
        600
    } else if gnu_numeric >= 100 {
        500
    } else if gnu_numeric >= 80 {
        400
    } else if gnu_numeric >= 50 {
        300
    } else if gnu_numeric >= 40 {
        200
    } else if gnu_numeric >= 20 {
        100
    } else {
        0
    }
}

/// GNU `fill_in_logfont` sets `lfItalic` when `FONT_SLANT_NUMERIC > 150`
/// (`src/w32font.c` at emacs-31.1 `a360712c9d`). Oblique is above that
/// threshold; reverse-italic is not.
#[cfg(any(windows, test))]
pub(crate) fn gdi_italic_from_slant(slant: FontSlant) -> bool {
    slant.gnu_numeric() > 150
}

/// Pitch bits for a hand-built LOGFONT. GNU sets `DEFAULT_PITCH` when the
/// font spec has no spacing property, and replaces only the pitch nibble
/// when spacing is present (`fill_in_logfont`).
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GdiPitch {
    Default,
    Variable,
    Fixed,
}

#[cfg(any(windows, test))]
pub(crate) fn gdi_pitch_from_spacing(spacing: Option<i32>) -> GdiPitch {
    match spacing {
        None => GdiPitch::Default,
        Some(spacing) if spacing < 100 => GdiPitch::Variable,
        Some(_) => GdiPitch::Fixed,
    }
}

/// GNU `text_extents_internal` (`src/w32dwrite.c`): sum unrounded
/// `advanceWidth * font_size / designUnitsPerEm`, then `round` once.
///
/// The display iterator asks for one glyph, so that round is the per-glyph
/// advance `window-text-pixel-size` sums. A run of several glyphs still
/// rounds the sum, not each glyph.
#[cfg(any(windows, test))]
pub(crate) fn w32_dwrite_text_width(
    advance_widths: &[u32],
    font_size: f32,
    units_per_em: u32,
) -> f32 {
    if units_per_em == 0 || !font_size.is_finite() || font_size <= 0.0 {
        return 0.0;
    }
    let upem = units_per_em as f32;
    let width = advance_widths.iter().fold(0.0f32, |sum, advance| {
        sum + (*advance as f32) * font_size / upem
    });
    if width == 0.0 { 0.0 } else { width.round() }
}

/// Layout advance for one glyph.
///
/// GNU `w32font_text_extents` uses the DirectWrite extent when it succeeds
/// and does not run the macOS monospace cell snap. Fontconfig and CoreText
/// keep [`ResolvedFontAdvance::resolve`]. A missing DirectWrite measurement
/// falls through to that policy so a GDI miss still approximates
/// `GetTextExtentPoint32W`.
pub(crate) fn outline_layout_advance(
    backend: FontBackendKind,
    directwrite_advance: Option<f32>,
    policy: ResolvedFontAdvance,
    outline_advance: f32,
) -> f32 {
    if backend == FontBackendKind::DirectWrite
        && let Some(advance) = directwrite_advance
        && advance.is_finite()
        && advance >= 0.0
    {
        return advance;
    }
    policy.resolve(outline_advance)
}

/// Selector metadata for one exact native font.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformFontMetadata {
    pub foundry: Option<String>,
    pub family: String,
    pub weight: Option<u16>,
    pub slant: FontSlant,
    pub width: Option<FontWidth>,
    /// GNU/Fontconfig spacing code: proportional=0, dual=90, mono=100,
    /// charcell=110.
    pub spacing: Option<i32>,
    pub design_metrics: Option<PlatformFontDesignMetrics>,
    pub size: PlatformFontSize,
}

/// Size capability of one platform-discovered font entity.
///
/// `Unknown` is intentionally not treated as scalable. A backend uses it only
/// when its native catalog cannot classify the face and the target's legacy
/// materializer must inspect the exact file before GNU size scoring.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PlatformFontSize {
    Scalable,
    Fixed {
        device_ppem_26_6: u32,
    },
    #[default]
    Unknown,
}

impl PlatformFontSize {
    pub const fn selected_device_ppem_26_6(self) -> Option<u32> {
        match self {
            Self::Fixed { device_ppem_26_6 } => Some(device_ppem_26_6),
            Self::Scalable | Self::Unknown => None,
        }
    }

    pub const fn is_fixed(self) -> bool {
        matches!(self, Self::Fixed { .. })
    }
}

impl PlatformFontMetadata {
    pub fn fixed_spacing_policy(&self) -> neomacs_display_protocol::font::FixedFontSpacing {
        match self.spacing {
            Some(100..) => {
                neomacs_display_protocol::font::FixedFontSpacing::MonospaceOrCharacterCell
            }
            _ => neomacs_display_protocol::font::FixedFontSpacing::ProportionalOrDual,
        }
    }

    pub fn width_class(&self) -> u16 {
        match self.width.unwrap_or(FontWidth::Normal) {
            FontWidth::UltraCondensed => 1,
            FontWidth::ExtraCondensed => 2,
            FontWidth::Condensed => 3,
            FontWidth::SemiCondensed => 4,
            FontWidth::Normal => 5,
            FontWidth::SemiExpanded => 6,
            FontWidth::Expanded => 7,
            FontWidth::ExtraExpanded => 8,
            FontWidth::UltraExpanded => 9,
        }
    }
}

/// How a catalog candidate can be materialized after shared policy chooses it.
///
/// `Native` is deliberately not a renderer asset. The owning backend must
/// turn it into immutable bytes during `finalize_match`; only
/// [`PlatformFontMatch`] can leave the resolver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformFontCandidateLocator {
    File(FontFileAsset),
    Native,
}

impl PlatformFontCandidateLocator {
    pub fn file(&self) -> Option<&FontFileAsset> {
        match self {
            Self::File(asset) => Some(asset),
            Self::Native => None,
        }
    }
}

/// One exact candidate discovered by a platform backend, before expensive
/// native asset materialization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformFontCandidate {
    pub identity: ResolvedFontIdentity,
    pub locator: PlatformFontCandidateLocator,
    pub metadata: PlatformFontMetadata,
}

impl PlatformFontCandidate {
    pub fn file_path(&self) -> Option<&str> {
        match &self.locator {
            PlatformFontCandidateLocator::File(asset) => Some(asset.path()),
            PlatformFontCandidateLocator::Native => None,
        }
    }

    pub fn family(&self) -> &str {
        &self.metadata.family
    }

    pub fn weight(&self) -> Option<u16> {
        self.metadata.weight
    }

    pub fn slant(&self) -> FontSlant {
        self.metadata.slant
    }

    pub fn into_file_match(self) -> Option<PlatformFontMatch> {
        let PlatformFontCandidateLocator::File(asset) = self.locator else {
            return None;
        };
        if FontFileAsset::from_identity(&self.identity).as_ref() != Some(&asset) {
            return None;
        }
        Some(PlatformFontMatch {
            identity: self.identity,
            asset: FontOutlineAsset::File(asset),
            metadata: self.metadata,
        })
    }

    /// Finalize a native-only catalog candidate with immutable outline bytes.
    /// The stable key is checked here so a backend cannot accidentally attach
    /// bytes from one native face to another candidate's identity.
    pub fn into_memory_match(self, asset: FontMemoryAsset) -> Option<PlatformFontMatch> {
        if !matches!(self.locator, PlatformFontCandidateLocator::Native)
            || self.identity.file_path.is_some()
            || asset.key() != self.identity.stable_key
            || asset.face_index() != self.identity.file_face_index()
        {
            return None;
        }
        Some(PlatformFontMatch {
            identity: self.identity,
            asset: FontOutlineAsset::Memory(asset),
            metadata: self.metadata,
        })
    }

    #[cfg(any(target_os = "macos", windows))]
    fn from_platform_file(
        backend: FontBackendKind,
        file: &Path,
        face_index: u32,
        postscript_name: Option<String>,
        variation_coords: Vec<neomacs_display_protocol::font::FontVariationCoord>,
        metadata: PlatformFontMetadata,
    ) -> Option<Self> {
        let file = file.to_str()?;
        Some(Self {
            identity: ResolvedFontIdentity::from_platform_file_with_variations(
                backend,
                file,
                face_index,
                postscript_name,
                variation_coords,
            ),
            locator: PlatformFontCandidateLocator::File(FontFileAsset::new(file, face_index)?),
            metadata,
        })
    }
}

/// One exact, replayable match produced after platform finalization.
///
/// This is deliberately deeper than a file path: collection and variable-font
/// named instances can share a file while representing different drawable
/// fonts. Layout consumes this complete answer and transports its identity to
/// the renderer; neither layer reconstructs selection from family attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlatformFontMatch {
    pub identity: ResolvedFontIdentity,
    pub asset: FontOutlineAsset,
    pub metadata: PlatformFontMetadata,
}

impl PlatformFontMatch {
    pub fn file_path(&self) -> Option<&str> {
        self.asset.file().map(FontFileAsset::path)
    }

    pub fn family(&self) -> &str {
        &self.metadata.family
    }

    pub fn weight(&self) -> Option<u16> {
        self.metadata.weight
    }

    pub fn slant(&self) -> FontSlant {
        self.metadata.slant
    }

    pub(in crate::font_backend) fn pixel_metrics(
        &self,
        pixel_size: f32,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        self.metadata
            .design_metrics
            .and_then(|metrics| metrics.at_pixel_size(pixel_size))
    }
}

/// Text direction needed by native fallback APIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDirection {
    LeftToRight,
    RightToLeft,
}

/// Requested realization size carried through native candidate selection.
/// The bit-preserving fields make it safe in resolver cache keys; the derived
/// device ppem is the domain GNU scores fixed-size entities in.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct FontSelectionSize {
    layout_px_bits: u32,
    device_scale_bits: u32,
    device_px_26_6: u32,
}

impl FontSelectionSize {
    pub fn new(layout_px: f32, device_scale: DeviceScale) -> Self {
        let layout_px = if layout_px.is_finite() && layout_px > 0.0 {
            layout_px
        } else {
            1.0
        };
        let device_px = layout_px * device_scale.get();
        Self {
            layout_px_bits: layout_px.to_bits(),
            device_scale_bits: device_scale.get().to_bits(),
            device_px_26_6: (device_px * 64.0).round().clamp(1.0, u32::MAX as f32) as u32,
        }
    }

    pub const fn device_px_26_6(self) -> u32 {
        self.device_px_26_6
    }

    /// Logical pixel size requested for this realization. Device scale is
    /// applied later, when the backend opens the face.
    pub fn layout_px(self) -> f32 {
        f32::from_bits(self.layout_px_bits)
    }

    pub fn device_scale(self) -> neomacs_display_protocol::geometry::DeviceScale {
        neomacs_display_protocol::geometry::DeviceScale::new(f32::from_bits(self.device_scale_bits))
            .unwrap_or(neomacs_display_protocol::geometry::DeviceScale::ONE)
    }

    /// Nearest whole device-pixel size used by GNU's Cairo/FreeType font
    /// realization.  Keep this conversion on the typed selection size so a
    /// logical font size can never accidentally enter a device-metric probe.
    pub const fn rounded_device_px(self) -> u32 {
        let rounded = self.device_px_26_6.saturating_add(32) / 64;
        if rounded == 0 { 1 } else { rounded }
    }
}

impl TextDirection {
    pub fn for_char(ch: char) -> Self {
        use crate::bidi::BidiClass;
        match crate::bidi::bidi_class(ch) {
            BidiClass::R | BidiClass::AL | BidiClass::RLE | BidiClass::RLO | BidiClass::RLI => {
                Self::RightToLeft
            }
            _ => Self::LeftToRight,
        }
    }
}

/// Discovery request passed from shared policy to one native backend.
#[derive(Clone, Debug)]
pub struct FontCandidateQuery {
    pub scope: FontCandidateScope,
    pub required: RequiredFontCoverage,
    pub charset_ranges: Vec<(u32, u32)>,
    /// GNU vector `script-representative-chars` constraint (`src/ftfont.c:889-899`,
    /// `:1043-1056`): `None` is unconstrained; `Some(chars)` requires a candidate
    /// to cover at least one codepoint in `chars` (an empty vec matches nothing).
    pub any_of_chars: Option<Vec<u32>>,
    pub languages: Vec<String>,
    pub requested_weight: u16,
    pub requested_slant: FontSlant,
    pub requested_width: FontWidth,
    pub direction: TextDirection,
}

impl FontCandidateQuery {
    /// Whether one native candidate satisfies every GNU coverage constraint.
    ///
    /// Keeping this traversal in shared code prevents platform adapters from
    /// silently interpreting a registry/repertory range as "any character".
    /// Invalid Unicode scalar values are rejected instead of being passed to
    /// a native API with platform-dependent behavior.
    pub fn coverage_is_satisfied_by(&self, mut supports: impl FnMut(u32) -> bool) -> bool {
        if !self.required.chars().all(|ch| supports(u32::from(ch))) {
            return false;
        }
        if !self.charset_ranges.iter().all(|&(first, second)| {
            let from = first.min(second);
            let to = first.max(second);
            (from..=to).all(|codepoint| char::from_u32(codepoint).is_some() && supports(codepoint))
        }) {
            return false;
        }
        if let Some(any_of) = self.any_of_chars.as_deref()
            && !any_of
                .iter()
                .any(|&codepoint| char::from_u32(codepoint).is_some() && supports(codepoint))
        {
            return false;
        }
        true
    }

    /// Whether a catalog's supported-language list satisfies this query.
    /// Multiple GNU language hints are alternatives, matching the union used
    /// by the Fontconfig adapter.
    pub fn languages_are_satisfied_by(&self, mut supports: impl FnMut(&str) -> bool) -> bool {
        self.languages.is_empty() || self.languages.iter().any(|language| supports(language))
    }
}

/// Required text coverage for native catalog enumeration.
///
/// `Text` is non-empty by construction. Keeping it distinct from `Character`
/// lets native fallback APIs receive a whole grapheme/composition range while
/// Linux can retain its optimized one-character Fontconfig query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum RequiredFontCoverage {
    #[default]
    Any,
    Character(char),
    Text(RequiredFontText),
}

impl RequiredFontCoverage {
    pub fn for_text(text: impl Into<String>) -> Option<Self> {
        RequiredFontText::new(text).map(Self::Text)
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Any => None,
            Self::Character(_) => None,
            Self::Text(text) => Some(text.as_str()),
        }
    }

    pub fn single_char(&self) -> Option<char> {
        match self {
            Self::Character(ch) => Some(*ch),
            Self::Any | Self::Text(_) => None,
        }
    }

    pub fn chars(&self) -> impl Iterator<Item = char> + '_ {
        let text = match self {
            Self::Any => None,
            Self::Character(ch) => Some(RequiredChars::Character(Some(*ch))),
            Self::Text(text) => Some(RequiredChars::Text(text.as_str().chars())),
        };
        text.into_iter().flatten()
    }
}

enum RequiredChars<'a> {
    Character(Option<char>),
    Text(std::str::Chars<'a>),
}

impl Iterator for RequiredChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Character(ch) => ch.take(),
            Self::Text(chars) => chars.next(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequiredFontText(String);

impl RequiredFontText {
    pub fn new(text: impl Into<String>) -> Option<Self> {
        let text = text.into();
        (!text.is_empty()).then_some(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Which native candidate population one query addresses.
///
/// `All` and `NativeFallback` were previously both encoded as `family: None`.
/// Keeping them distinct makes every backend implement GNU `list-fonts`
/// enumeration separately from per-character platform fallback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FontCandidateScope {
    Family(FontFamilyName),
    All,
    NativeFallback { base_family: FontFamilyName },
}

impl FontCandidateScope {
    pub fn queried_family(&self) -> Option<&str> {
        match self {
            Self::Family(family) => Some(family.as_str()),
            Self::All | Self::NativeFallback { .. } => None,
        }
    }
}

/// One raw candidate plus attributes used exclusively by shared scoring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontCandidate {
    pub matched: PlatformFontCandidate,
}

/// How far a [`FontBackend`] supports GNU `fontset_find_font`'s Phase 1
/// charless (`RequiredFontCoverage::Any`) discovery (`src/fontset.c:660`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CharlessDiscovery {
    /// Backend `list_candidates` requires a concrete target character (used by
    /// synthetic test mocks that match only `RequiredFontCoverage::Character`).
    #[default]
    CharacterRequired,
    /// Named-family discovery works charlessly, while `NativeFallback` requires
    /// a target character (macOS CoreText, Windows DirectWrite).
    NamedFamilies,
    /// Both named-family and unconstrained (`NativeFallback`) discovery work
    /// charlessly (Linux Fontconfig, matching GNU `ftfont.c`).
    Full,
}

/// GNU `font_open_entity` retries a font with zero metrics at the next
/// pixel size, giving up once it passes the request plus 15
/// (`src/font.c:2968-2979`).
const GNU_FONT_OPEN_RETRY_SPAN: i32 = 15;

/// What a native driver opens when GNU hands it a pixel size of zero or less.
///
/// GNU passes such a size to `driver->open_font` unchanged and keeps the
/// driver's own `font->pixel_size` (`src/font.c:2935-2985`), so the drivers
/// disagree: CoreText opens its default size, the Cairo driver yields an
/// unusable font that `font_open_entity` grows to the first usable size, and
/// w32font renders at GDI's height for `lfHeight = -size` while reporting the
/// request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::IntoStaticStr)]
pub enum DriverChosenOpen {
    /// The driver opened a size of its own and reports it (`macfont_open`).
    NativeSize(NonZeroU32),
    /// `font_open_entity`'s retry loop reached this first usable size.
    FirstUsable(NonZeroU32),
    /// The driver rendered `render` but reports the request
    /// (`w32font_open_internal`).
    ReportsRequest {
        render: NonZeroU32,
        requested: NonPositivePixelSize,
    },
    /// No size inside GNU's retry window opens; the open returns nil.
    Unopenable,
}

impl DriverChosenOpen {
    /// GNU's generic path for a driver whose fonts at sizes of zero or less
    /// have no metrics (`ftcrfont_open`, `src/ftcrfont.c:150-152`): the retry
    /// loop tries the request through the request plus 16 and opens 1px, the
    /// first usable outline size, if the window reaches it.
    pub fn retry_to_first_usable(requested: NonPositivePixelSize) -> Self {
        if requested.get() >= -GNU_FONT_OPEN_RETRY_SPAN {
            Self::FirstUsable(NonZeroU32::MIN)
        } else {
            Self::Unopenable
        }
    }

    /// The size to rasterize and measure, or `None` when nothing opens.
    pub fn render_px(self) -> Option<NonZeroU32> {
        match self {
            Self::NativeSize(size) | Self::FirstUsable(size) => Some(size),
            Self::ReportsRequest { render, .. } => Some(render),
            Self::Unopenable => None,
        }
    }

    /// GNU `font->pixel_size` for the opened font.
    pub fn reported(self) -> Option<DriverPixelSize> {
        match self {
            Self::NativeSize(size) | Self::FirstUsable(size) => Some(DriverPixelSize::Opened(size)),
            Self::ReportsRequest { requested, .. } => Some(DriverPixelSize::AsRequested(requested)),
            Self::Unopenable => None,
        }
    }
}

/// The strike a Lisp font query opens, and the pixel size its driver
/// reports for it (GNU `font->pixel_size`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryOpening {
    pub render: NonZeroU32,
    pub reported: DriverPixelSize,
}

impl QueryOpening {
    /// An exact size opens and reports itself.
    pub const fn exact(pixels: NonZeroU32) -> Self {
        Self {
            render: pixels,
            reported: DriverPixelSize::Opened(pixels),
        }
    }

    /// GNU `font->pixel_size` once the strike is measured. A driver that
    /// reports what it opened reports the strike that was actually usable,
    /// which `font_open_entity`'s retry may have grown past the request
    /// (`src/ftcrfont.c:207`); a driver that repeats the request keeps it.
    pub fn reported_for_strike(self, strike: u32) -> DriverPixelSize {
        match self.reported {
            DriverPixelSize::Opened(_) => DriverPixelSize::opened_strike(strike),
            DriverPixelSize::AsRequested(requested) => DriverPixelSize::AsRequested(requested),
        }
    }

    /// What a driver opened for a size of zero or less; `None` when nothing
    /// opens.
    pub fn driver_chosen(opened: DriverChosenOpen) -> Option<Self> {
        Some(Self {
            render: opened.render_px()?,
            reported: opened.reported()?,
        })
    }
}

/// A face a font listing publishes.
///
/// GNU drivers list entities from catalog descriptors and open nothing
/// until `font_open_entity` (`macfont_list`, `ftfont_list`). Finalization
/// that only checks a file locator stays eager, so a listed entity is one the
/// backend can open; work that materializes the font itself waits until the
/// face is first opened, measured, or queried for coverage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListedFace {
    Finalized(PlatformFontMatch),
    /// The native asset is materialized on first use.
    Deferred(PlatformFontCandidate),
}

impl ListedFace {
    pub fn identity(&self) -> &ResolvedFontIdentity {
        match self {
            Self::Finalized(matched) => &matched.identity,
            Self::Deferred(candidate) => &candidate.identity,
        }
    }

    pub fn metadata(&self) -> &PlatformFontMetadata {
        match self {
            Self::Finalized(matched) => &matched.metadata,
            Self::Deferred(candidate) => &candidate.metadata,
        }
    }

    pub fn family(&self) -> &str {
        &self.metadata().family
    }

    pub(crate) fn set_metadata(&mut self, metadata: PlatformFontMetadata) {
        match self {
            Self::Finalized(matched) => matched.metadata = metadata,
            Self::Deferred(candidate) => candidate.metadata = metadata,
        }
    }
}

/// A driver-selected entity must not pass through the list operation's
/// style filters again. Backends using shared selection provide candidates
/// instead, preserving their platform-specific enumeration policy.
// Built and consumed once per layout attempt on the frame hot path; boxing
// the large variant would add a heap allocation per attempt.
#[allow(clippy::large_enum_variant)]
pub enum FontDriverMatch {
    Native(Option<FontCandidate>),
    Enumerated(Vec<FontCandidate>),
}

pub trait FontBackend: Send {
    #[cfg(test)]
    fn test_catalog(&self) -> crate::font::metrics::test_catalog::TestFontCatalogSource {
        crate::font::metrics::test_catalog::TestFontCatalogSource::System
    }

    #[cfg(test)]
    fn test_foundry_for_file(&self, file: &str) -> Option<String> {
        match self.test_catalog() {
            crate::font::metrics::test_catalog::TestFontCatalogSource::System => {
                #[cfg(target_os = "linux")]
                return crate::font::fontconfig::foundry_for_file(file);
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = file;
                    None
                }
            }
            crate::font::metrics::test_catalog::TestFontCatalogSource::Fixture(catalog) => {
                catalog.foundry_for_file(file)
            }
        }
    }

    /// Native render policy uses the same catalog authority as selection.
    /// Only an unavailable provider permits another authority to supply policy.
    #[cfg(target_os = "linux")]
    fn render_policy(
        &self,
        file: &str,
        selector: u32,
        size: f32,
        weight: Option<f32>,
    ) -> neomacs_font_materializer::fontconfig::PolicyLookup {
        use neomacs_font_materializer::fontconfig::{FontconfigContext, PolicyLookup};
        #[cfg(test)]
        if let crate::font::metrics::test_catalog::TestFontCatalogSource::Fixture(catalog) =
            self.test_catalog()
        {
            return catalog.render_policy(file, selector, size, weight);
        }
        match FontconfigContext::system() {
            Some(context) => context.policy_for_file_with_weight(
                std::path::Path::new(file),
                selector,
                size,
                weight,
            ),
            None => PolicyLookup::Unavailable,
        }
    }

    fn match_font_spec(&self, query: &FontCandidateQuery) -> FontDriverMatch {
        FontDriverMatch::Enumerated(self.list_candidates(query))
    }

    /// Open `matched` at a pixel size of zero or less, as GNU's driver
    /// `open_font` does when `font_open_entity` passes one on.
    ///
    /// The default is GNU's generic path for a driver that, like the Cairo
    /// driver, yields an unusable font at such a size. Drivers that open a
    /// usable font of their own choosing (CoreText, w32font) override it.
    fn open_driver_chosen(
        &self,
        _matched: &PlatformFontMatch,
        requested: NonPositivePixelSize,
    ) -> DriverChosenOpen {
        DriverChosenOpen::retry_to_first_usable(requested)
    }

    /// Native platform implementation represented by this adapter.
    fn kind(&self) -> FontBackendKind;

    /// The frame's `font-family-list` on this platform.
    ///
    /// GNU's `Ffont_family_list` concatenates the `list_family` answers of
    /// every font driver on the frame and removes no name that an earlier
    /// driver already listed (`src/font.c:4442-4462`), so the order and any
    /// repetition are this backend's contract; the resolver passes the list
    /// through unchanged.  It is deliberately required rather than
    /// defaulted: a new platform backend must implement the public
    /// `font-family-list` contract before it can compile.
    fn list_families(&self) -> Vec<FontFamilyName>;

    /// Resolve a generic family alias ("monospace", "sans-serif", …) to the
    /// concrete family the platform would pick. Concrete names pass through
    /// unchanged.
    fn resolve_family(&self, family: &str) -> String;

    /// Whether the platform considers this family monospace-preferring
    /// (drives fallback ordering for per-char matches).
    fn family_prefers_monospace(&self, family: &str) -> bool;

    /// Enumerate candidates for one shared-policy pass.
    ///
    /// Ordering must preserve the native discovery/cascade order. The backend
    /// may filter by coverage but must not score weight/slant/spacing; that is
    /// [`crate::font::resolver::FontResolver`]'s responsibility.
    fn list_candidates(&self, query: &FontCandidateQuery) -> Vec<FontCandidate>;

    /// Rank of each candidate in `FcFontSort` order for the default face and
    /// a language.
    ///
    /// The slice is parallel to `candidates`. An empty return, or a `None`
    /// rank, leaves that candidate unranked. Unranked equal scores keep the
    /// driver's list order. Scoring is unchanged; only equal scores use this.
    fn equal_score_sort_ranks(
        &self,
        _default_family: &str,
        _lang: &str,
        _candidates: &[FontCandidate],
    ) -> Vec<Option<u32>> {
        Vec::new()
    }

    /// Enumerate only an already chosen identity, without selecting a family
    /// substitute. Native adapters can discard unrelated catalog entries
    /// before opening files to establish their renderer identities.
    /// Matching follows `ResolvedFontIdentity` equality (the stable key);
    /// diagnostic PostScript names or backend provenance must not narrow it.
    fn list_candidates_for_identity(
        &self,
        query: &FontCandidateQuery,
        identity: &ResolvedFontIdentity,
    ) -> Vec<FontCandidate> {
        self.list_candidates(query)
            .into_iter()
            .filter(|candidate| candidate.matched.identity == *identity)
            .collect()
    }

    /// How far this backend supports GNU `fontset_find_font`'s Phase 1 charless
    /// (`RequiredFontCoverage::Any`) lookup (`src/fontset.c:660`).
    fn charless_discovery(&self) -> CharlessDiscovery {
        CharlessDiscovery::CharacterRequired
    }

    /// Check whether an already-opened font covers `ch`, matching GNU
    /// `font_has_char` (`src/font.c:3043-3072`, `src/ftfont.c:1555-1582`,
    /// `src/macfont.m:2849-2875`).
    ///
    /// Native backends override this with an O(1) single-font coverage check
    /// (cached per backend instance and cleared on catalog generation bumps) so
    /// unseen characters never re-enumerate the entire system font catalog.
    fn opened_font_has_char(&self, matched: &PlatformFontMatch, ch: char) -> bool {
        let mut query = FontCandidateQuery {
            scope: FontCandidateScope::All,
            required: RequiredFontCoverage::Character(ch),
            charset_ranges: Vec::new(),
            any_of_chars: None,
            languages: Vec::new(),
            requested_weight: matched.weight().unwrap_or(400),
            requested_slant: matched.slant(),
            requested_width: FontWidth::Normal,
            direction: TextDirection::for_char(ch),
        };
        if let Some(family) = FontFamilyName::new(matched.family()) {
            query.scope = FontCandidateScope::Family(family);
            if self
                .list_candidates_for_identity(&query, &matched.identity)
                .iter()
                .any(|candidate| candidate.matched.identity == matched.identity)
            {
                return true;
            }
            query.scope = FontCandidateScope::All;
        }
        self.list_candidates_for_identity(&query, &matched.identity)
            .iter()
            .any(|candidate| candidate.matched.identity == matched.identity)
    }

    /// Return `true` only when the backend has already built a catalog-wide
    /// coverage snapshot for the current generation and proven that NO font in
    /// the catalog covers `ch`.
    ///
    /// Used by `FontResolver::resolve_character` to skip walking every fontset
    /// entry for guaranteed-uncovered characters without altering fallback
    /// order or side effects (when no font covers `ch`, no fallback entry can
    /// win or be promoted).
    fn catalog_known_uncovered_char(&self, _ch: char) -> bool {
        false
    }

    /// Finalize a candidate that a font listing publishes.
    ///
    /// The default finalizes now. A backend whose finalization materializes
    /// the font itself defers that work to first use (see [`ListedFace`]).
    fn finalize_listed(&self, matched: PlatformFontCandidate) -> Option<ListedFace> {
        self.finalize_match(matched).map(ListedFace::Finalized)
    }

    /// Enrich the selected candidate into an exact renderer identity.
    ///
    /// Discovery deliberately asks only for policy-relevant metadata because
    /// Fontconfig changes enumeration order when renderer metadata is included
    /// in `FcFontList`.  This hook runs once after shared policy chooses a
    /// candidate, never while candidates are being scored.
    fn finalize_match(&self, matched: PlatformFontCandidate) -> Option<PlatformFontMatch> {
        matched.into_file_match()
    }

    /// Native metrics for the already selected exact candidate.
    ///
    /// Called once on a resolver cache miss, never for every enumerated
    /// candidate. Backends whose ordinary metric probe already consumes the
    /// exact identity (Fontconfig/FreeType) may return `None`.
    fn design_metrics(&self, _matched: &PlatformFontMatch) -> Option<PlatformFontDesignMetrics> {
        None
    }

    /// Cell metrics of one already selected face at `pixel_size`.
    ///
    /// The default scales [`PlatformFontDesignMetrics`] when the backend
    /// published them. macOS does. Fontconfig leaves design metrics empty,
    /// and the caller probes FreeType instead of scaling design units.
    /// Windows overrides this with one GDI TEXTMETRIC read. Callers outside
    /// this module use this method rather than
    /// [`PlatformFontMatch::pixel_metrics`].
    fn cell_metrics(
        &self,
        matched: &PlatformFontMatch,
        pixel_size: f32,
    ) -> Option<crate::font::probe::FontPxMetrics> {
        matched.pixel_metrics(pixel_size)
    }

    /// Observe whether the native catalog changed since the previous safe
    /// point. This runs on the evaluator redisplay path, so implementations
    /// only read a publication; native freshness work belongs to the
    /// process's catalog monitor.
    fn poll_catalog_change(&mut self) -> crate::font::catalog::FontCatalogChange;

    /// Rebuild the native catalog now and invalidate backend caches,
    /// publishing one change that peer services also observe. Used by Lisp
    /// `(clear-font-cache)`.
    fn force_refresh_catalog(&mut self) -> crate::font::catalog::FontCatalogChange {
        self.advance_catalog_generation();
        crate::font::catalog::FontCatalogChange::Changed
    }

    /// Process-wide id of the native catalog publication this backend
    /// observes. `0` means the backend has no shared counter, so each
    /// `Changed` poll is its own event.
    fn published_catalog_generation(&self) -> u64 {
        0
    }

    /// Advance to a fresh view of the platform font catalog.
    ///
    /// Native font objects can disappear or be replaced when the process font
    /// catalog changes. Stateful backends must discard lookup metadata here;
    /// already-published immutable assets remain owned by their frame users.
    /// This is required even for stateless backends so adding backend-local
    /// caching always requires an explicit generation-lifecycle decision.
    fn advance_catalog_generation(&mut self);
}

/// The platform's default backend.
pub fn default_font_backend() -> Box<dyn FontBackend> {
    std::cfg_select! {
        target_os = "macos" => {
            Box::new(CoreTextBackend::default())
        }
        windows => {
            Box::new(DirectWriteBackend::default())
        }
        target_os = "linux" => {
            Box::new(FontconfigBackend::default())
        }
        _ => compile_error!("Neomacs has no native font catalog for this target"),
    }
}

#[cfg(test)]
#[path = "font_backend/tests/font_backend_test.rs"]
mod tests;

/// Pure-Rust snapshot of Fontconfig's 256-codepoint `FcCharSet` bitmap pages
/// (`FcCharSetFirstPage` / `FcCharSetNextPage`), owned per backend instance
/// without retaining native Fontconfig pointers.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FontCoveragePages {
    pages: rustc_hash::FxHashMap<u32, [u32; 8]>,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl FontCoveragePages {
    #[cfg(target_os = "linux")]
    pub(crate) fn merge_page(&mut self, base: u32, map: [u32; 8]) {
        let entry = self.pages.entry(base).or_insert([0; 8]);
        for (dst, src) in entry.iter_mut().zip(map) {
            *dst |= src;
        }
    }

    pub(crate) fn insert_codepoint(&mut self, cp: u32) {
        let base = cp & !0xff;
        let offset = (cp & 0xff) as usize;
        let entry = self.pages.entry(base).or_insert([0; 8]);
        entry[offset >> 5] |= 1u32 << (offset & 31);
    }

    /// Mark an inclusive Unicode codepoint range `[first, last]` as covered.
    /// Used by backends whose native APIs return Unicode ranges (e.g.
    /// DirectWrite `IDWriteFontFace1::GetUnicodeRanges`).
    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    pub(crate) fn insert_range(&mut self, first: u32, last: u32) {
        let end = last.min(0x10_FFFF);
        if first > end {
            return;
        }
        let mut cp = first;
        while cp <= end {
            let base = cp & !0xff;
            let page_end = (base | 0xff).min(end);
            let words = self.pages.entry(base).or_insert([0; 8]);
            let start_bit = (cp & 0xff) as usize;
            let end_bit = (page_end & 0xff) as usize;
            let start_word = start_bit >> 5;
            let end_word = end_bit >> 5;
            if start_word == end_word {
                let width = (end_bit - start_bit + 1) as u32;
                let mask = if width == 32 {
                    u32::MAX
                } else {
                    ((1u32 << width) - 1) << (start_bit & 31)
                };
                words[start_word] |= mask;
            } else {
                words[start_word] |= u32::MAX << (start_bit & 31);
                for word in &mut words[(start_word + 1)..end_word] {
                    *word = u32::MAX;
                }
                let tail_bits = (end_bit & 31) as u32 + 1;
                let tail_mask = if tail_bits == 32 {
                    u32::MAX
                } else {
                    (1u32 << tail_bits) - 1
                };
                words[end_word] |= tail_mask;
            }
            cp = page_end + 1;
        }
    }

    pub(crate) fn has_char(&self, ch: char) -> bool {
        let cp = u32::from(ch);
        let base = cp & !0xff;
        let Some(map) = self.pages.get(&base) else {
            return false;
        };
        let offset = (cp & 0xff) as usize;
        (map[offset >> 5] & (1u32 << (offset & 31))) != 0
    }
}

/// Pure-Rust snapshot of CoreFoundation's `CFCharacterSetCreateBitmapRepresentation`
/// layout (Apple CFCharacterSet reference):
/// - Bytes `0..8192` encode BMP Plane 0 (`U+0000..=U+FFFF`), truncated if
///   trailing bytes are zero (empty slice = empty set).
/// - Any bytes past `8192` are repeated `[plane: u8, bitmap: up to 8192 bytes]`
///   records for supplementary planes `1..=16`.
/// - Within each plane, codepoint offset `c = cp & 0xFFFF` lives at byte
///   `c >> 3`, bit `c & 7`.
///
/// Compiled on all platforms so the decoder's unit tests run everywhere without
/// retaining Objective-C/CoreFoundation objects on `CoreTextBackend`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CoreTextCoverageBitmap {
    planes: rustc_hash::FxHashMap<u8, Box<[u8]>>,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
impl CoreTextCoverageBitmap {
    const PLANE_BYTES: usize = 8192;

    pub(crate) fn from_cf_bitmap(bytes: &[u8]) -> Self {
        let mut planes = rustc_hash::FxHashMap::default();
        if bytes.is_empty() {
            return Self { planes };
        }
        let plane0_len = bytes.len().min(Self::PLANE_BYTES);
        planes.insert(0, bytes[..plane0_len].to_vec().into_boxed_slice());
        let mut rest = &bytes[plane0_len..];
        while let Some((&plane, after_header)) = rest.split_first() {
            let chunk_len = after_header.len().min(Self::PLANE_BYTES);
            if plane <= 16 && chunk_len > 0 {
                planes.insert(plane, after_header[..chunk_len].to_vec().into_boxed_slice());
            }
            rest = &after_header[chunk_len..];
        }
        Self { planes }
    }

    pub(crate) fn has_char(&self, ch: char) -> bool {
        let cp = u32::from(ch);
        let plane = (cp >> 16) as u8;
        let Some(bitmap) = self.planes.get(&plane) else {
            return false;
        };
        let offset = (cp & 0xffff) as usize;
        let byte_index = offset >> 3;
        bitmap
            .get(byte_index)
            .is_some_and(|byte| (byte & (1u8 << (offset & 7))) != 0)
    }
}
