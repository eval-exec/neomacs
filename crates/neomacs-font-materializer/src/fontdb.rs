//! Fontdb/Swash source materialization shared by layout and rendering.
//!
//! Ensures the Rust renderer uses the exact same font file that Emacs/Fontconfig
//! resolved, by pre-loading it into cosmic-text's fontdb and returning the
//! fontdb-registered family name for use in `Family::Name(...)`.

use allsorts::binary::read::ReadScope;
use allsorts::font_data::FontData;
use allsorts::tables::{FontTableProvider, SfntVersion};
use cosmic_text::FontSystem;
use flate2::read::GzDecoder;
use neomacs_display_protocol::font::{FontFileAsset, FontMemoryAsset, FontOutlineAsset};
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::native_catalog::CatalogSnapshot;
use crate::raster_sources::{SfntFaceRasterSources, classify_sfnt_face, classify_table_directory};

/// Discover one configured system catalog. Linux Fontconfig is authoritative:
/// its empty result or failure never falls through to fontdb directory walks.
#[cfg(target_os = "linux")]
fn discover_system_font_database() -> Result<fontdb::Database, crate::fontconfig::FontCatalogError>
{
    crate::fontconfig::FontconfigContext::system()
        .ok_or(crate::fontconfig::FontCatalogError::Unavailable)
        .and_then(|context| context.font_database())
}

/// fontdb's directory scan, then the files the native font system serves
/// from elsewhere (see [`crate::native_files`]).
#[cfg(not(target_os = "linux"))]
fn discover_system_font_database() -> Result<fontdb::Database, std::convert::Infallible> {
    let mut database = fontdb::Database::new();
    database.load_system_fonts();
    crate::native_files::add_registered_font_files(&mut database);
    Ok(database)
}

/// The current publication's system catalog. It is discovered at most once
/// per native change for the whole process (see [`crate::native_catalog`]),
/// so a consumer that asks again after a change receives the new catalog.
pub(crate) fn shared_system_font_database() -> Arc<fontdb::Database> {
    shared_system_font_snapshot().database
}

/// Point a read-only owner, such as SVG rendering, at the current
/// publication's system catalog, shared rather than copied. The owner holds
/// the catalog in a slot it declares, so no raw backing escapes.
pub fn share_system_font_database(database: &mut Arc<fontdb::Database>) {
    *database = shared_system_font_database();
}

/// The current publication's snapshot: its catalog and its faces' weight
/// axes.
fn shared_system_font_snapshot() -> CatalogSnapshot {
    let shared = crate::native_catalog::native_catalog().snapshot(discover_system_font_database);
    #[cfg(target_os = "linux")]
    {
        shared.unwrap_or_else(|error| CatalogSnapshot {
            database: font_database_from_native_result(Err(error)),
            weight_axes: Arc::default(),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let Ok(snapshot) = shared;
        snapshot
    }
}

/// Discover the current publication's system catalog on a background thread,
/// ahead of its first owner.
///
/// Both native monitor initialization (e.g., Fontconfig config loading or
/// DirectWrite system-collection lookup) and font-file parsing run on the
/// background thread, so the caller returns immediately without blocking on
/// native font configuration I/O. An owner that arrives while this thread is
/// still discovering waits for it rather than discovering again. A discovery
/// that fails stores nothing, and the first owner retries it.
pub fn discover_system_font_catalog_ahead() -> std::io::Result<()> {
    crate::native_catalog::NativeCatalog::discover_ahead(discover_system_font_database).map(drop)
}

/// An owned copy of [`shared_system_font_database`] for owners that add
/// faces of their own. The copy shares the mapped font sources.
fn system_font_database() -> fontdb::Database {
    fontdb::Database::clone(&shared_system_font_database())
}

/// A font system over a copy of the current publication's catalog, with
/// cosmic-text's locale discovery.
///
/// `FontSystem::new` would walk the font directories again on every call;
/// the shared catalog was discovered once for this publication, so every
/// owner (layout, renderer, secondary services) sees the same faces.
fn system_font_system() -> FontSystem {
    let locale = sys_locale::get_locale().unwrap_or_else(|| "en-US".into());
    font_system_over(&shared_system_font_snapshot(), locale)
}

/// A font system over a copy of SNAPSHOT's catalog that answers weight axes
/// from the same snapshot. The copy keeps every face id, and the generic
/// family names change no face, so the axes describe the copy's faces.
pub(crate) fn font_system_over(snapshot: &CatalogSnapshot, locale: String) -> FontSystem {
    let mut database = fontdb::Database::clone(&snapshot.database);
    platform_generic_families().apply(&mut database);
    let mut system = FontSystem::new_with_locale_and_db(locale, database);
    system.set_weight_axis_lookup(Arc::clone(&snapshot.weight_axes) as _);
    system
}

/// Generic family names a font system resolves `Family::Monospace` and its
/// siblings through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontSystemGenerics {
    /// Fontconfig published the generics with the catalog.
    Catalog,
    /// The names `FontSystem::new` sets, which these owners have always
    /// used. The shared catalog keeps fontdb's own names for its read-only
    /// consumers.
    CosmicText,
}

impl FontSystemGenerics {
    fn apply(self, database: &mut fontdb::Database) {
        match self {
            Self::Catalog => {}
            // cosmic-text `FontSystem::new_with_fonts`.
            Self::CosmicText => {
                database.set_monospace_family("Noto Sans Mono");
                database.set_sans_serif_family("Open Sans");
                database.set_serif_family("DejaVu Serif");
            }
        }
    }
}

const fn platform_generic_families() -> FontSystemGenerics {
    if cfg!(target_os = "linux") {
        FontSystemGenerics::Catalog
    } else {
        FontSystemGenerics::CosmicText
    }
}

/// Replace an owner's catalog with the current publication's, including
/// clearing its old faces when the configured native catalog is empty or
/// unavailable. No raw backing escapes.
pub fn reset_system_font_database(database: &mut fontdb::Database) {
    *database = system_font_database();
}

/// Rebuild an owner's font system with native discovery and locale policy.
pub fn reset_system_font_system(system: &mut FontSystem) {
    *system = system_font_system();
}

#[cfg(target_os = "linux")]
pub(crate) fn font_database_from_native_result(
    result: Result<Arc<fontdb::Database>, crate::fontconfig::FontCatalogError>,
) -> Arc<fontdb::Database> {
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, "native font catalog unavailable; retaining an empty database");
        Arc::new(fontdb::Database::new())
    })
}

#[cfg(target_os = "linux")]
pub(crate) struct NativeFontCatalog {
    pub files: std::collections::BTreeMap<PathBuf, std::collections::BTreeSet<u32>>,
    pub generics: Vec<(GenericFamily, (PathBuf, u32))>,
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
pub(crate) enum GenericFamily {
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
}

#[cfg(target_os = "linux")]
impl GenericFamily {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Serif => "serif",
            Self::SansSerif => "sans-serif",
            Self::Monospace => "monospace",
            Self::Cursive => "cursive",
            Self::Fantasy => "fantasy",
        }
    }

    fn set(self, database: &mut fontdb::Database, name: String) {
        match self {
            Self::Serif => database.set_serif_family(name),
            Self::SansSerif => database.set_sans_serif_family(name),
            Self::Monospace => database.set_monospace_family(name),
            Self::Cursive => database.set_cursive_family(name),
            Self::Fantasy => database.set_fantasy_family(name),
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn database_from_native_catalog(
    catalog: NativeFontCatalog,
) -> (fontdb::Database, usize) {
    let mut database = fontdb::Database::new();
    let mut opened = 0;
    let mut unrepresentable = 0;
    for (file, mut allowed) in catalog.files {
        // High FC_INDEX bits select a named variable instance. fontdb cannot
        // represent that selector: stripping it would wrongly authorize the
        // physical default face even when that face was explicitly rejected.
        allowed.retain(|index| {
            let physical = *index <= u32::from(u16::MAX);
            unrepresentable += usize::from(!physical);
            physical
        });
        if allowed.is_empty() {
            continue;
        }
        let mut staging = fontdb::Database::new();
        opened += 1;
        if let Err(error) = staging.load_font_file(&file) {
            tracing::debug!(%error, file = %file.display(), "cannot load approved font source");
            continue;
        }
        // Parse each approved file once, then publish only the native-approved
        // collection members. Rejected sibling faces never enter the live DB.
        for face in staging.faces().filter(|face| allowed.contains(&face.index)) {
            let mut face = face.clone();
            face.id = fontdb::ID::dummy();
            database.push_face_info(face);
        }
    }
    for (generic, (file, index)) in catalog.generics {
        // A generic match may select a named instance. Resolve its family
        // only through a physical face already independently admitted above;
        // this lookup cannot load or authorize that instance's default face.
        let physical_index = index & u32::from(u16::MAX);
        let name = database
            .faces()
            .find(|face| {
                face.index == physical_index
                    && match &face.source {
                        fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                            path == &file
                        }
                        fontdb::Source::Binary(_) => false,
                    }
            })
            .and_then(|face| face.families.first().map(|(name, _)| name.clone()));
        if let Some(name) = name {
            generic.set(&mut database, name);
        }
    }
    tracing::debug!(
        opened,
        faces = database.len(),
        unrepresentable,
        "loaded native-approved font catalog"
    );
    (database, opened)
}

/// The public pin handle carries a static selector. Retain each spelling once,
/// rather than once per native-cache generation or worker lifetime. The pool
/// grows with successful selector indices, not cache rebuild count.
/// Invoke only after a successful pin so failed opens retain no selector.
fn shared_selector(index: u64, spelling: String) -> &'static str {
    static SELECTORS: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, &'static str>>> =
        std::sync::OnceLock::new();
    let mut selectors = SELECTORS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    selectors
        .entry(index)
        .or_insert_with(|| Box::leak(spelling.into_boxed_str()))
}

const HEAD_TAG: u32 = u32::from_be_bytes(*b"head");
const TTCF_TAG: u32 = u32::from_be_bytes(*b"ttcf");
const CFF_TAG: u32 = u32::from_be_bytes(*b"CFF ");
const CFF2_TAG: u32 = u32::from_be_bytes(*b"CFF2");
const OTTO_TAG: u32 = u32::from_be_bytes(*b"OTTO");
const TRUE_TYPE_TAG: u32 = 0x0001_0000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FontContainer {
    Sfnt,
    WebFont,
    LegacyBitmap(LegacyBitmapFormat),
}

struct OpenedFontDbSource {
    ids: Vec<fontdb::ID>,
    selected_id: fontdb::ID,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacyBitmapFormat {
    Bdf,
    Pcf,
    CompressedPcf,
    OpenTypeMonochromeBitmap,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FontDbSourceError {
    #[error("fontdb does not materialize {format:?} containers")]
    Unsupported { format: LegacyBitmapFormat },
    #[error("failed reading font source {path}: {reason}")]
    Read { path: String, reason: String },
    #[error("failed decoding webfont source {path}: {reason}")]
    Decode { path: String, reason: String },
    #[error("decoded font source {path} contains no usable tables")]
    MissingTables { path: String },
    #[error("fontdb rejected font source {path}")]
    Rejected { path: String },
    #[error("font source {path} has no face at index {face_index}")]
    MissingFace { path: String, face_index: u32 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FontDbLoadOutcome {
    Loaded { family: Option<String> },
    Unsupported { format: LegacyBitmapFormat },
    Failed(FontDbSourceError),
}

/// One exact source face registered in a caller's `FontSystem`.
///
/// The synthetic family is the selector cosmic-text consumes; the database
/// id is the generation-local handle used for exact glyph replay. Keeping
/// both in one value prevents layout and rendering from reconstructing the
/// pinning result independently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PinnedFontFace {
    family: &'static str,
    fontdb_id: fontdb::ID,
}

impl PinnedFontFace {
    pub fn family(self) -> &'static str {
        self.family
    }

    pub fn fontdb_id(self) -> fontdb::ID {
        self.fontdb_id
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum ExactFaceKey {
    /// Compared under the host's path rules, so two catalogs' spellings of
    /// one file share one pin.
    File(FontFileAsset),
    Memory(FontMemoryAsset),
}

impl ExactFaceKey {
    fn from_asset(asset: &FontOutlineAsset) -> Self {
        match asset {
            FontOutlineAsset::File(asset) => Self::File(asset.clone()),
            FontOutlineAsset::Memory(asset) => Self::Memory(asset.clone()),
        }
    }
}

/// What a streaming read saw at the head of a font source.
pub(crate) enum StreamedSfntSource {
    /// An SFNT face, classified from its table directory alone.  `None` means
    /// the requested face index does not exist in the collection.
    Sfnt(Option<SfntFaceRasterSources>),
    /// Not an SFNT container: the caller must read the payload to decide.
    NotSfnt,
}

/// Classify the SFNT face at `source`'s current position from `header` bytes.
///
/// Only the header and the selected face's table directory are read, so a
/// multi-megabyte font costs a few hundred bytes here; a caller that needs the
/// payload reads it afterwards.  `header` holds what a `take(12)` read
/// returned, which is shorter than 12 for a truncated file.
pub(crate) fn classify_sfnt_stream(
    source: &mut (impl Read + Seek),
    header: &[u8],
    face_index: u32,
) -> std::io::Result<StreamedSfntSource> {
    if !is_sfnt(header) {
        return Ok(StreamedSfntSource::NotSfnt);
    }
    let raster: std::io::Result<Option<SfntFaceRasterSources>> = (|| {
        let directory = if header.starts_with(b"ttcf") {
            if read_be_u32(header, 8).is_none_or(|count| face_index >= count) {
                return Ok(None);
            }
            source.seek(SeekFrom::Start(12 + u64::from(face_index) * 4))?;
            let mut offset = [0; 4];
            source.read_exact(&mut offset)?;
            u64::from(u32::from_be_bytes(offset))
        } else if face_index == 0 {
            0
        } else {
            return Ok(None);
        };
        source.seek(SeekFrom::Start(directory))?;
        let mut table_directory = vec![0; 12];
        source.read_exact(&mut table_directory)?;
        let count = read_be_u16(&table_directory, 4).unwrap() as usize;
        table_directory.resize(12 + count * 16, 0);
        source.read_exact(&mut table_directory[12..])?;
        Ok(classify_table_directory(&table_directory, 0))
    })();
    match raster {
        Ok(raster) => Ok(StreamedSfntSource::Sfnt(raster)),
        // Preserve the slice classifier's handling of truncated SFNT: fontdb
        // remains responsible for accepting or rejecting it.
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
            Ok(StreamedSfntSource::Sfnt(None))
        }
        Err(error) => Err(error),
    }
}

impl FontContainer {
    fn read_source(
        source: &mut (impl Read + Seek),
        path: &Path,
        face_index: u32,
    ) -> std::io::Result<(Self, Vec<u8>)> {
        // SFNT classification uses only table tags and lengths. In particular,
        // a TTC directory can sit far into a large collection: seek to it
        // instead of copying every preceding font into an evaluator buffer.
        let mut header = Vec::with_capacity(12);
        source.take(12).read_to_end(&mut header)?;
        if let StreamedSfntSource::Sfnt(raster) = classify_sfnt_stream(source, &header, face_index)?
        {
            return Ok((Self::from_raster_source(raster), Vec::new()));
        }
        // Webfont decoding needs the complete payload. Legacy bitmap probing
        // also retains its existing compressed-container handling.
        source.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        source.read_to_end(&mut bytes)?;
        Ok((Self::detect(path, &bytes, face_index), bytes))
    }

    /// Select the adapter that can replay this face exactly.
    ///
    /// A face with no usable scalable source and nothing but monochrome
    /// strikes belongs to FreeType; every other SFNT is fontdb/Swash's,
    /// including the ones whose color source a later stage rasterizes.
    fn from_raster_source(raster: Option<SfntFaceRasterSources>) -> Self {
        match raster {
            Some(sources) if !sources.swash_owned() && sources.monochrome_bitmap_strikes() => {
                Self::LegacyBitmap(LegacyBitmapFormat::OpenTypeMonochromeBitmap)
            }
            _ => Self::Sfnt,
        }
    }

    fn detect(path: &Path, bytes: &[u8], face_index: u32) -> Self {
        if bytes.starts_with(b"wOFF") || bytes.starts_with(b"wOF2") {
            return Self::WebFont;
        }
        if bytes.starts_with(b"STARTFONT") {
            return Self::LegacyBitmap(LegacyBitmapFormat::Bdf);
        }
        if bytes.starts_with(&[0x01, b'f', b'c', b'p']) {
            return Self::LegacyBitmap(LegacyBitmapFormat::Pcf);
        }
        if bytes.starts_with(&[0x1f, 0x8b]) {
            let mut magic = [0; 4];
            if GzDecoder::new(bytes).read_exact(&mut magic).is_ok()
                && magic == [0x01, b'f', b'c', b'p']
            {
                return Self::LegacyBitmap(LegacyBitmapFormat::CompressedPcf);
            }
        }

        if is_sfnt(bytes) {
            return Self::from_raster_source(classify_sfnt_face(bytes, face_index));
        }

        match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension)
                if extension.eq_ignore_ascii_case("woff")
                    || extension.eq_ignore_ascii_case("woff2") =>
            {
                Self::WebFont
            }
            // An unrecognized source is intentionally NOT called an
            // unsupported bitmap solely because of its suffix. Let fontdb
            // reject it so malformed and mislabeled inputs remain visible.
            _ => Self::Sfnt,
        }
    }
}

fn is_sfnt(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x00, 0x01, 0x00, 0x00])
        || bytes.starts_with(b"OTTO")
        || bytes.starts_with(b"ttcf")
        || bytes.starts_with(b"true")
        || bytes.starts_with(b"typ1")
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

/// Cache of font file path -> fontdb family name.
/// Avoids re-loading and re-scanning on every frame.
#[derive(Debug, Default)]
pub struct FontFileCache {
    /// Every state is explicit: an absent family is not a failed load, and an
    /// unsupported bitmap container is not a corrupt outline font.
    path_to_outcome: HashMap<String, FontDbLoadOutcome>,
    /// Exact `(path, source face index)` pins for this cache's `FontSystem`.
    /// Errors are cached too so a bad platform answer cannot trigger file I/O
    /// per glyph; [`Self::retry_failed_exact_faces`] makes transient failures
    /// retryable at an explicit font-generation boundary.
    exact_faces: HashMap<ExactFaceKey, Result<PinnedFontFace, FontDbSourceError>>,
    next_synthetic_family: u64,
}

impl FontFileCache {
    pub fn new() -> Self {
        Self {
            path_to_outcome: HashMap::new(),
            exact_faces: HashMap::new(),
            next_synthetic_family: 0,
        }
    }

    /// Build a standalone SFNT from native platform table bytes.
    ///
    /// CoreText and future native adapters use this one serializer instead of
    /// handing platform handles to layout/rendering or duplicating OpenType
    /// checksum rules. The output contains one face at collection index zero.
    pub fn standalone_sfnt_from_tables(mut tables: Vec<(u32, Vec<u8>)>) -> Option<Vec<u8>> {
        tables.retain(|(_, data)| !data.is_empty());
        tables.sort_unstable_by_key(|(tag, _)| *tag);
        tables.dedup_by_key(|(tag, _)| *tag);
        if tables.is_empty() {
            return None;
        }
        for (tag, data) in &mut tables {
            if *tag == HEAD_TAG && data.len() >= 12 {
                data[8..12].fill(0);
            }
        }
        let sfnt_version = if tables
            .iter()
            .any(|(tag, _)| *tag == CFF_TAG || *tag == CFF2_TAG)
        {
            OTTO_TAG
        } else {
            TRUE_TYPE_TAG
        };
        Some(Self::serialize_sfnt(sfnt_version, tables))
    }

    /// Materialize and cache one exact file face under an opaque synthetic
    /// family. Both layout and rendering call this operation, so decoding,
    /// collection-index normalization, naming, and failure policy cannot
    /// drift across the display boundary.
    pub fn pin_exact_face(
        &mut self,
        font_system: &mut FontSystem,
        file_path: &str,
        face_index: u32,
    ) -> Result<PinnedFontFace, FontDbSourceError> {
        let asset =
            FontFileAsset::new(file_path, face_index).ok_or_else(|| FontDbSourceError::Read {
                path: file_path.to_owned(),
                reason: "empty font path".to_owned(),
            })?;
        self.pin_exact_asset(font_system, &FontOutlineAsset::File(asset))
    }

    /// Materialize one exact outline asset under an opaque synthetic family.
    /// File and native-memory sources share this operation, so layout and the
    /// renderer cannot drift in face-index or naming policy.
    pub fn pin_exact_asset(
        &mut self,
        font_system: &mut FontSystem,
        asset: &FontOutlineAsset,
    ) -> Result<PinnedFontFace, FontDbSourceError> {
        let key = ExactFaceKey::from_asset(asset);
        if let Some(cached) = self.exact_faces.get(&key) {
            return cached.clone();
        }

        let selector_index = self.next_synthetic_family;
        let synthetic_family = format!("neomacs-pin-{selector_index}");
        self.next_synthetic_family = self
            .next_synthetic_family
            .checked_add(1)
            .expect("synthetic font family id overflow");
        // Parse/select in a temporary database: opening a collection may add
        // several faces before retaining just the exact requested one. Only
        // publish that final face, so unrelated cached metadata stays valid
        // and failed opens do not invalidate the live font system at all.
        let mut staging = fontdb::Database::new();
        let result =
            Self::pin_asset_as_family(&mut staging, asset, &synthetic_family).map(|selected_id| {
                let mut info = staging
                    .face(selected_id)
                    .expect("successful exact-face pin remains in its staging database")
                    .clone();
                info.id = fontdb::ID::dummy();
                let fontdb_id = font_system.push_font_face(info);
                PinnedFontFace {
                    // Selectors are local to each FontSystem, so independent
                    // caches can share spelling without sharing a font binding.
                    family: shared_selector(selector_index, synthetic_family),
                    fontdb_id,
                }
            });
        self.exact_faces.insert(key, result.clone());
        result
    }

    /// Return a previously materialized exact face without touching the file
    /// system or mutating fontdb.
    pub fn pinned_exact_face(&self, file_path: &str, face_index: u32) -> Option<PinnedFontFace> {
        let asset = FontFileAsset::new(file_path, face_index)?;
        self.pinned_exact_asset(&FontOutlineAsset::File(asset))
    }

    pub fn pinned_exact_asset(&self, asset: &FontOutlineAsset) -> Option<PinnedFontFace> {
        self.exact_faces
            .get(&ExactFaceKey::from_asset(asset))?
            .as_ref()
            .ok()
            .copied()
    }

    /// Drop only failed exact-face observations. Successful pins remain valid
    /// for the lifetime of their `FontSystem`; missing/replaced files can be
    /// retried after the caller advances its font generation.
    pub fn retry_failed_exact_faces(&mut self) {
        self.exact_faces.retain(|_, result| result.is_ok());
    }

    /// Pre-load a font file into the FontSystem's fontdb and return the
    /// family name that fontdb assigned to it. Returns None if the file
    /// couldn't be loaded or has no family metadata.
    ///
    /// Results are cached so subsequent calls with the same path are free.
    pub fn resolve_family<'a>(
        &'a mut self,
        font_system: &mut FontSystem,
        file_path: &str,
    ) -> Option<&'a str> {
        if !self.path_to_outcome.contains_key(file_path) {
            let outcome = Self::load_and_resolve(font_system, file_path);
            self.path_to_outcome.insert(file_path.to_string(), outcome);
        }
        self.path_to_outcome
            .get(file_path)
            .and_then(|outcome| match outcome {
                FontDbLoadOutcome::Loaded { family } => family.as_deref(),
                FontDbLoadOutcome::Unsupported { .. } | FontDbLoadOutcome::Failed(_) => None,
            })
    }

    pub fn prime_file(&mut self, font_system: &mut FontSystem, file_path: &str) -> bool {
        if !self.path_to_outcome.contains_key(file_path) {
            let outcome = Self::load_and_resolve(font_system, file_path);
            self.path_to_outcome.insert(file_path.to_string(), outcome);
        }
        self.path_to_outcome
            .get(file_path)
            .is_some_and(|outcome| matches!(outcome, FontDbLoadOutcome::Loaded { .. }))
    }

    fn load_and_resolve(font_system: &mut FontSystem, file_path: &str) -> FontDbLoadOutcome {
        // Stage loading so failure leaves the live caches untouched. Appending
        // faces changes matching, but not metadata for existing font IDs.
        let mut db = fontdb::Database::new();
        let ids = match Self::open_file(&mut db, file_path, 0) {
            Ok(ids) => ids,
            Err(FontDbSourceError::Unsupported { format }) => {
                tracing::debug!(?format, %file_path, "fontdb adapter does not own bitmap source");
                return FontDbLoadOutcome::Unsupported { format };
            }
            Err(error) => {
                tracing::warn!(?error, %file_path, "failed materializing exact fontdb source");
                return FontDbLoadOutcome::Failed(error);
            }
        };

        // Extract family name from the first loaded face
        let family = ids.first().and_then(|&id| {
            db.face(id)
                .and_then(|face_info| face_info.families.first().map(|(name, _)| name.clone()))
        });

        for id in ids {
            let face = db.face(id).expect("opened font face must exist").clone();
            font_system.push_font_face(face);
        }

        if family.is_some() {
            tracing::debug!(
                "FontFileCache: loaded {} -> family {:?}",
                file_path,
                family.as_deref().unwrap_or("?")
            );
        }

        FontDbLoadOutcome::Loaded { family }
    }

    /// Open one platform-selected font file through the renderer's supported
    /// container boundary. Every caller that materializes an exact platform
    /// identity must use this function rather than constructing a raw
    /// `fontdb::Source::File`.
    pub fn open_file(
        db: &mut fontdb::Database,
        file_path: &str,
        face_index: u32,
    ) -> Result<Vec<fontdb::ID>, FontDbSourceError> {
        Self::open_exact_face(db, file_path, face_index).map(|opened| opened.ids)
    }

    fn open_exact_face(
        db: &mut fontdb::Database,
        file_path: &str,
        face_index: u32,
    ) -> Result<OpenedFontDbSource, FontDbSourceError> {
        let read_error = |error: std::io::Error| FontDbSourceError::Read {
            path: file_path.to_owned(),
            reason: error.to_string(),
        };
        let mut file = std::fs::File::open(file_path).map_err(read_error)?;
        let (container, bytes) =
            FontContainer::read_source(&mut file, Path::new(file_path), face_index)
                .map_err(read_error)?;
        match container {
            FontContainer::LegacyBitmap(format) => Err(FontDbSourceError::Unsupported { format }),
            // Fontconfig may resolve to WOFF/WOFF2. fontdb/ttf-parser doesn't
            // parse those containers directly, so decode to SFNT first.
            FontContainer::WebFont => {
                let ids = Self::load_web_font_source(db, file_path, face_index, &bytes)?;
                let selected_id =
                    ids.first()
                        .copied()
                        .ok_or_else(|| FontDbSourceError::MissingFace {
                            path: file_path.to_owned(),
                            face_index,
                        })?;
                // Decoding extracts exactly the requested collection member
                // into a standalone SFNT, whose local face index is zero. The
                // durable source selector remains `face_index`; `selected_id`
                // is the explicit mapping between those two domains.
                Ok(OpenedFontDbSource { ids, selected_id })
            }
            FontContainer::Sfnt => {
                let ids: Vec<_> = db
                    .load_font_source(fontdb::Source::File(file_path.into()))
                    .into_iter()
                    .collect();
                if ids.is_empty() {
                    Err(FontDbSourceError::Rejected {
                        path: file_path.to_owned(),
                    })
                } else {
                    let selected_id = ids
                        .iter()
                        .copied()
                        .find(|&id| db.face(id).map(|face| face.index) == Some(face_index));
                    let Some(selected_id) = selected_id else {
                        // `load_font_source` mutates fontdb. A rejected source
                        // selector must not leave unrelated collection faces
                        // registered behind an error result.
                        for id in ids {
                            db.remove_face(id);
                        }
                        return Err(FontDbSourceError::MissingFace {
                            path: file_path.to_owned(),
                            face_index,
                        });
                    };
                    Ok(OpenedFontDbSource { ids, selected_id })
                }
            }
        }
    }

    /// Register one exact source face under a caller-owned synthetic family.
    /// The returned database id remains authoritative even when the source
    /// was decoded from WOFF into an in-memory `fontdb::Source::SharedFile`.
    fn pin_face_as_family(
        db: &mut fontdb::Database,
        file_path: &str,
        face_index: u32,
        synthetic_family: &str,
    ) -> Result<fontdb::ID, FontDbSourceError> {
        let opened = Self::open_exact_face(db, file_path, face_index)?;
        let info = db.face(opened.selected_id).cloned();
        for id in &opened.ids {
            db.remove_face(*id);
        }
        let mut info = info.ok_or_else(|| FontDbSourceError::MissingFace {
            path: file_path.to_owned(),
            face_index,
        })?;
        info.families = vec![(
            synthetic_family.to_owned(),
            fontdb::Language::English_UnitedStates,
        )];
        Ok(db.push_face_info(info))
    }

    fn pin_asset_as_family(
        db: &mut fontdb::Database,
        asset: &FontOutlineAsset,
        synthetic_family: &str,
    ) -> Result<fontdb::ID, FontDbSourceError> {
        match asset {
            FontOutlineAsset::File(asset) => {
                Self::pin_face_as_family(db, asset.path(), asset.face_index(), synthetic_family)
            }
            FontOutlineAsset::Memory(asset) => {
                let ids: Vec<_> = db
                    .load_font_source(fontdb::Source::Binary(asset.shared_bytes()))
                    .into_iter()
                    .collect();
                if ids.is_empty() {
                    return Err(FontDbSourceError::Rejected {
                        path: asset.key().to_owned(),
                    });
                }
                let selected_id = ids
                    .iter()
                    .copied()
                    .find(|&id| db.face(id).map(|face| face.index) == Some(asset.face_index()));
                let info = selected_id.and_then(|id| db.face(id).cloned());
                for id in ids {
                    db.remove_face(id);
                }
                let mut info = info.ok_or_else(|| FontDbSourceError::MissingFace {
                    path: asset.key().to_owned(),
                    face_index: asset.face_index(),
                })?;
                info.families = vec![(
                    synthetic_family.to_owned(),
                    fontdb::Language::English_UnitedStates,
                )];
                Ok(db.push_face_info(info))
            }
        }
    }

    fn load_web_font_source(
        db: &mut fontdb::Database,
        file_path: &str,
        face_index: u32,
        bytes: &[u8],
    ) -> Result<Vec<fontdb::ID>, FontDbSourceError> {
        let sfnt = Self::decode_web_font_to_sfnt(file_path, face_index, bytes)?;
        ttf_parser::Face::parse(&sfnt, 0).map_err(|error| FontDbSourceError::Decode {
            path: file_path.to_owned(),
            reason: format!("decoded face {face_index} is not a valid standalone SFNT: {error}"),
        })?;
        // Keep the platform-selected webfont path as the face's durable
        // identity while fontdb consumes the decoded standalone SFNT bytes.
        // `Binary` would erase that identity and make exact-primary
        // publication report no source file.
        let ids = db.load_font_source(fontdb::Source::SharedFile(
            PathBuf::from(file_path),
            Arc::new(sfnt),
        ));
        if ids.is_empty() {
            return Err(FontDbSourceError::Rejected {
                path: file_path.to_owned(),
            });
        }
        Ok(ids.into_iter().collect())
    }

    fn decode_web_font_to_sfnt(
        file_path: &str,
        face_index: u32,
        bytes: &[u8],
    ) -> Result<Vec<u8>, FontDbSourceError> {
        let ctxt = ReadScope::new(bytes);
        let font_data = ctxt
            .read::<FontData<'_>>()
            .map_err(|error| FontDbSourceError::Decode {
                path: file_path.to_owned(),
                reason: format!("{error:?}"),
            })?;

        let provider = font_data
            .table_provider(face_index as usize)
            .map_err(|error| FontDbSourceError::Decode {
                path: file_path.to_owned(),
                reason: format!("face {face_index}: {error:?}"),
            })?;

        let mut tags = provider.table_tags().unwrap_or_default();
        if tags.is_empty() {
            return Err(FontDbSourceError::MissingTables {
                path: file_path.to_owned(),
            });
        }
        tags.sort_unstable();
        tags.dedup();

        let mut tables = Vec::with_capacity(tags.len());
        for tag in tags {
            let mut data = match provider.table_data(tag) {
                Ok(Some(data)) => data.into_owned(),
                Ok(None) => continue,
                Err(error) => {
                    return Err(FontDbSourceError::Decode {
                        path: file_path.to_owned(),
                        reason: format!("table {tag:#010x}: {error:?}"),
                    });
                }
            };

            // OpenType requires this field zeroed while checksums are computed.
            if tag == HEAD_TAG && data.len() >= 12 {
                data[8..12].fill(0);
            }
            tables.push((tag, data));
        }

        if tables.is_empty() {
            return Err(FontDbSourceError::MissingTables {
                path: file_path.to_owned(),
            });
        }

        let sfnt_version = if provider.sfnt_version() == TTCF_TAG {
            // allsorts currently reports the WOFF2 container's `ttcf` flavor
            // for every selected collection member. We emit one standalone
            // face, so its header must name that face's outline flavor.
            if tables
                .iter()
                .any(|(tag, _)| *tag == CFF_TAG || *tag == CFF2_TAG)
            {
                OTTO_TAG
            } else {
                TRUE_TYPE_TAG
            }
        } else {
            provider.sfnt_version()
        };
        Ok(Self::serialize_sfnt(sfnt_version, tables))
    }

    fn serialize_sfnt(sfnt_version: u32, tables: Vec<(u32, Vec<u8>)>) -> Vec<u8> {
        #[derive(Clone, Copy)]
        struct Record {
            tag: u32,
            checksum: u32,
            offset: u32,
            length: u32,
        }

        let num_tables = tables.len() as u16;
        let table_dir_len = 12usize + tables.len() * 16;
        let table_data_start = Self::align4(table_dir_len);
        let total_len: usize = table_data_start
            + tables
                .iter()
                .map(|(_, table)| Self::align4(table.len()))
                .sum::<usize>();
        let mut out = Vec::with_capacity(total_len);
        out.resize(table_data_start, 0);
        let mut records = Vec::with_capacity(tables.len());

        for (tag, table) in tables {
            let length = table.len() as u32;
            let checksum = Self::checksum(&table);
            let offset = out.len() as u32;
            out.extend_from_slice(&table);

            let pad = (4 - (table.len() % 4)) % 4;
            if pad > 0 {
                out.resize(out.len() + pad, 0);
            }

            records.push(Record {
                tag,
                checksum,
                offset,
                length,
            });
        }

        let (search_range, entry_selector, range_shift) = Self::sfnt_search_params(num_tables);
        Self::write_u32_be(&mut out, 0, sfnt_version);
        Self::write_u16_be(&mut out, 4, num_tables);
        Self::write_u16_be(&mut out, 6, search_range);
        Self::write_u16_be(&mut out, 8, entry_selector);
        Self::write_u16_be(&mut out, 10, range_shift);

        for (i, rec) in records.iter().enumerate() {
            let base = 12 + i * 16;
            Self::write_u32_be(&mut out, base, rec.tag);
            Self::write_u32_be(&mut out, base + 4, rec.checksum);
            Self::write_u32_be(&mut out, base + 8, rec.offset);
            Self::write_u32_be(&mut out, base + 12, rec.length);
        }

        if let Some(head_rec) = records.iter().find(|rec| rec.tag == HEAD_TAG) {
            let head_off = head_rec.offset as usize;
            if head_off + 12 <= out.len() {
                let whole_sum = Self::checksum(&out);
                let check_sum_adjustment = 0xB1B0_AFBAu32.wrapping_sub(whole_sum);
                Self::write_u32_be(&mut out, head_off + 8, check_sum_adjustment);
            }
        }

        out
    }

    fn sfnt_search_params(num_tables: u16) -> (u16, u16, u16) {
        if num_tables == 0 {
            return (0, 0, 0);
        }

        let mut max_pow2 = 1u16;
        let mut entry_selector = 0u16;
        while max_pow2.saturating_mul(2) <= num_tables {
            max_pow2 *= 2;
            entry_selector += 1;
        }
        let search_range = max_pow2 * 16;
        let range_shift = num_tables * 16 - search_range;
        (search_range, entry_selector, range_shift)
    }

    fn checksum(bytes: &[u8]) -> u32 {
        let mut sum = 0u32;
        for chunk in bytes.chunks(4) {
            let mut word = [0u8; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            sum = sum.wrapping_add(u32::from_be_bytes(word));
        }
        sum
    }

    fn write_u16_be(out: &mut [u8], offset: usize, value: u16) {
        out[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
    }

    fn write_u32_be(out: &mut [u8], offset: usize, value: u32) {
        out[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    }

    fn align4(value: usize) -> usize {
        (value + 3) & !3
    }
}

#[cfg(test)]
#[path = "fontdb/tests/fontdb_test.rs"]
mod tests;
