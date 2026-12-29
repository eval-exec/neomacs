//! Pixel-size font metric probe, porting GNU's cairo freetype driver.
//!
//! `font-info` on a font ENTITY opens the font at the entity's size — for a
//! scalable entity, `font_open_entity` (GNU src/font.c) bumps pixel size 0
//! upward until `average_width > 0 && height > 0`, which lands at 1px for
//! ordinary scalable fonts. The metrics GNU reports come from
//! `ftcrfont_open` (src/ftcrfont.c): a cairo scaled font's per-glyph
//! `x_advance` rounded via `lround` (cairo hint-metrics rounds advances to
//! integer pixels over FreeType's hinted loads) and `lround`ed cairo font
//! extents for ascent/descent.
//!
//! This module reproduces that with FreeType directly:
//! - per-glyph width = `FT_Load_Char` advance with the selected hinting policy,
//!   rounded from 26.6 to integer pixels (cairo hint-metrics equivalent);
//! - ascent/descent = rounded FT size metrics (what cairo's font extents
//!   report for an FT backend with hint-metrics on).
//!
//! Byte-exactness is enforced by tests against captured GNU output for
//! concrete font files; if a future font/hinting configuration diverges,
//! the tests say so instead of the probe silently guessing.
//!
//! The FreeType-backed probes live in `probe::device` (`std::cfg_select!`) and
//! compile only with the Fontconfig adapter. macOS gets metrics from CoreText,
//! while targets without this implementation receive `None`/empty results so
//! shared callers compile unchanged.
//! The GSUB/GPOS `otf_capability` reader uses ttf-parser and is fully
//! cross-platform (all three).

mod device;
mod file_identity;

#[cfg(any(target_os = "linux", test))]
pub(crate) use device::crate_api::*;
pub use device::{
    named_instance_variation_coords, named_instance_wght_values, postscript_name,
    probe_device_ascii_advances, probe_font_px_metrics,
};
use file_identity::FileIdentity;

/// Metrics of one font file probed at an exact pixel size, shaped like the
/// `font-info` elements GNU fills in `ftcrfont_open` + `font_open_entity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontPxMetrics {
    /// The pixel size the font actually opened at (`font_open_entity` may
    /// bump the requested size upward until the font is "manageable").
    pub pixel_size: u32,
    pub height: i32,
    pub ascent: i32,
    pub descent: i32,
    pub max_width: i32,
    pub space_width: i32,
    pub average_width: i32,
}

/// Hinted horizontal advances measured in device pixels for ASCII printable
/// glyphs of one exact opened font instance.
///
/// GNU's Cairo display backend stores these integer advances on the opened
/// font and xdisp uses them directly for ordinary characters.  Keeping the
/// coordinate domain in the type prevents a HiDPI device width from being
/// mistaken for logical layout geometry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceAsciiAdvances {
    device_pixel_size: u32,
    widths: [i32; 128],
}

impl DeviceAsciiAdvances {
    #[must_use]
    pub const fn device_pixel_size(&self) -> u32 {
        self.device_pixel_size
    }

    /// Convert one printable ASCII advance to the logical-pixel domain used
    /// by the display matrix.
    #[must_use]
    pub fn logical_advance(
        &self,
        ch: char,
        device_scale: neomacs_display_protocol::geometry::DeviceScale,
    ) -> Option<f32> {
        let index = usize::try_from(u32::from(ch)).ok()?;
        let width = *self.widths.get(index)?;
        (width > 0).then(|| width as f32 / device_scale.get())
    }
}

/// One langsys of an OpenType script: `None` tag = the default langsys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtfLangSys {
    pub tag: Option<String>,
    pub features: Vec<String>,
}

/// One script of a GSUB/GPOS table with its langsyses (default first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtfScript {
    pub tag: String,
    pub lang_syses: Vec<OtfLangSys>,
    /// All named language-system tags declared on this script in the OpenType
    /// table, including any whose feature list is empty (which `lang_syses`
    /// omits to match GNU `hbfont_otf_capability`).
    pub declared_named_langs: Vec<String>,
}

impl OtfScript {
    /// Whether this script declares at least one named language system in the
    /// OpenType table (even if its feature list is empty).
    pub fn has_named_languages(&self) -> bool {
        !self.declared_named_langs.is_empty()
            || self.lang_syses.iter().any(|lang| lang.tag.is_some())
    }

    /// Whether this script declares the named language system `tag`.
    pub fn declares_named_language(&self, tag: &str) -> bool {
        self.declared_named_langs.iter().any(|lang| lang == tag)
            || self
                .lang_syses
                .iter()
                .any(|lang| lang.tag.as_deref() == Some(tag))
    }
}

/// GSUB/GPOS capability of a font file, shaped like GNU's
/// `hbfont_otf_capability` (src/hbfont.c): per table, scripts in table
/// order; per script the default langsys first (tag `None`) then named
/// langsyses in table order, langsyses without features skipped; features
/// are the langsys's feature indices mapped to tags in index order. Tags
/// keep their trailing spaces ("MKD ").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OtfCapability {
    pub gsub: Vec<OtfScript>,
    pub gpos: Vec<OtfScript>,
}

/// Convert a parsed [`OtfCapability`] into the evaluator's
/// [`neovm_core::emacs_core::eval::FontOtfCapability`] representation.
pub fn otf_capability_to_core(
    caps: &OtfCapability,
) -> neovm_core::emacs_core::eval::FontOtfCapability {
    let side = |scripts: &[OtfScript]| {
        scripts
            .iter()
            .map(|script| {
                (
                    script.tag.clone(),
                    script
                        .lang_syses
                        .iter()
                        .map(|lang| (lang.tag.clone(), lang.features.clone()))
                        .collect(),
                )
            })
            .collect()
    };
    neovm_core::emacs_core::eval::FontOtfCapability {
        gsub: side(&caps.gsub),
        gpos: side(&caps.gpos),
    }
}

struct CachedOtfEntry {
    identity: FileIdentity,
    parsed: Option<std::sync::Arc<OtfCapability>>,
    core: Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>>,
}

/// Metadata belongs to the native FontMetricsService and is retired with its
/// caches. Store only parsed capabilities (shared via `Arc` so hot font
/// lookups never deep-clone or reconvert the GSUB/GPOS trees), never whole
/// font allocations.
#[derive(Default)]
pub(crate) struct OtfCapabilityCache {
    entries: rustc_hash::FxHashMap<String, Vec<(u32, CachedOtfEntry)>>,
    entry_count: usize,
}

const OTF_CAPABILITY_CACHE_CAP: usize = 64;

impl OtfCapabilityCache {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.entry_count = 0;
    }

    pub(crate) fn get(
        &mut self,
        file: &str,
        face_index: u32,
    ) -> Option<std::sync::Arc<OtfCapability>> {
        self.get_entry_with(file, face_index, |path| {
            // SAFETY: Installed font files are read-only assets; the mapping
            // lives only for this synchronous table probe.
            unsafe { neomacs_font_materializer::FontBytes::map_file(path) }
        })
        .and_then(|(parsed, _)| parsed)
    }

    pub(crate) fn get_core(
        &mut self,
        file: &str,
        face_index: u32,
    ) -> Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>> {
        self.get_entry_with(file, face_index, |path| {
            // SAFETY: Installed font files are read-only assets; the mapping
            // lives only for this synchronous table probe.
            unsafe { neomacs_font_materializer::FontBytes::map_file(path) }
        })
        .and_then(|(_, core)| core)
    }

    #[cfg(test)]
    fn get_with(
        &mut self,
        file: &str,
        face_index: u32,
        read: impl FnOnce(&str) -> std::io::Result<Vec<u8>>,
    ) -> Option<std::sync::Arc<OtfCapability>> {
        self.get_entry_with(file, face_index, |path| {
            read(path).map(neomacs_font_materializer::FontBytes::from_vec)
        })
        .and_then(|(parsed, _)| parsed)
    }

    fn remove_entry(&mut self, file: &str, face_index: u32) {
        let remove_file = if let Some(faces) = self.entries.get_mut(file) {
            if let Some(pos) = faces.iter().position(|(idx, _)| *idx == face_index) {
                faces.swap_remove(pos);
                self.entry_count = self.entry_count.saturating_sub(1);
            }
            faces.is_empty()
        } else {
            false
        };
        if remove_file {
            self.entries.remove(file);
        }
    }

    fn get_entry_with(
        &mut self,
        file: &str,
        face_index: u32,
        read: impl FnOnce(&str) -> std::io::Result<neomacs_font_materializer::FontBytes>,
    ) -> Option<(
        Option<std::sync::Arc<OtfCapability>>,
        Option<std::sync::Arc<neovm_core::emacs_core::eval::FontOtfCapability>>,
    )> {
        let identity = FileIdentity::for_file(file);
        if let Some(identity) = &identity
            && let Some(faces) = self.entries.get(file)
            && let Some((_, entry)) = faces.iter().find(|(idx, _)| *idx == face_index)
            && identity == &entry.identity
        {
            return Some((entry.parsed.clone(), entry.core.clone()));
        }
        // Never return an earlier successful observation after a missing,
        // unreadable or changed file. Read errors remain immediately retryable.
        self.remove_entry(file, face_index);
        let data = read(file).ok()?;
        let parsed = otf_capability_from_bytes(&data, face_index).map(std::sync::Arc::new);
        let core = parsed
            .as_deref()
            .map(otf_capability_to_core)
            .map(std::sync::Arc::new);
        // A malformed but unchanged readable asset may cache None; a changing
        // asset is not cached. This is a metadata observation, not an atomic
        // defense against adversarial concurrent file replacement.
        if let Some(identity) = identity
            && Some(&identity) == FileIdentity::for_file(file).as_ref()
        {
            if self.entry_count >= OTF_CAPABILITY_CACHE_CAP {
                self.clear();
            }
            let entry = CachedOtfEntry {
                identity,
                parsed: parsed.clone(),
                core: core.clone(),
            };
            self.entries
                .entry(file.to_owned())
                .or_default()
                .push((face_index, entry));
            self.entry_count += 1;
        }
        Some((parsed, core))
    }
}

pub fn otf_capability(file: &str, face_index: u32) -> Option<OtfCapability> {
    // SAFETY: Installed font files are read-only assets; the mapping lives
    // only for this synchronous table probe.
    let data = unsafe { neomacs_font_materializer::FontBytes::map_file(file) }.ok()?;
    otf_capability_from_bytes(&data, face_index)
}

pub fn otf_capability_from_bytes(data: &[u8], face_index: u32) -> Option<OtfCapability> {
    let face = ttf_parser::Face::parse(data, face_index).ok()?;
    let tables = face.tables();
    Some(OtfCapability {
        gsub: tables.gsub.map(otf_table_scripts).unwrap_or_default(),
        gpos: tables.gpos.map(otf_table_scripts).unwrap_or_default(),
    })
}

fn otf_table_scripts(table: ttf_parser::opentype_layout::LayoutTable) -> Vec<OtfScript> {
    // GNU only reports a table with at least one feature tag.
    if table.features.is_empty() {
        return Vec::new();
    }
    let feature_tag = |index: u16| -> Option<String> {
        table
            .features
            .get(index)
            .map(|feature| tag_string(feature.tag))
    };
    let mut scripts = Vec::new();
    for script in table.scripts {
        let mut lang_syses = Vec::new();
        let mut push_langsys =
            |tag: Option<String>, lang: ttf_parser::opentype_layout::LanguageSystem| {
                let features: Vec<String> = lang
                    .feature_indices
                    .into_iter()
                    .filter_map(feature_tag)
                    .collect();
                if !features.is_empty() {
                    lang_syses.push(OtfLangSys { tag, features });
                }
            };
        if let Some(default) = script.default_language {
            push_langsys(None, default);
        }
        let mut declared_named_langs = Vec::new();
        for lang in script.languages {
            let lang_tag = tag_string(lang.tag);
            declared_named_langs.push(lang_tag.clone());
            push_langsys(Some(lang_tag), lang);
        }
        scripts.push(OtfScript {
            tag: tag_string(script.tag),
            lang_syses,
            declared_named_langs,
        });
    }
    scripts
}

fn tag_string(tag: ttf_parser::Tag) -> String {
    String::from_utf8_lossy(&tag.to_bytes()).into_owned()
}

// The probe tests exercise the FreeType functions against real fonts.
#[cfg(all(test, target_os = "linux"))]
#[path = "tests/probe_test.rs"]
mod tests;

#[cfg(all(test, any(unix, windows)))]
#[path = "tests/otf_cache_test.rs"]
mod otf_cache_tests;

#[cfg(test)]
#[path = "tests/device_glyph_probe_test.rs"]
mod device_glyph_probe_tests;
