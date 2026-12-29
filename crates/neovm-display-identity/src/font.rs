//! Font identity vocabulary embedded in moved object headers.
//!
//! These are the exact definitions display-protocol re-exports at
//! `neomacs_display_protocol::font::*`; bodies are unchanged from the
//! pre-move protocol module.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

/// Which platform font catalog discovered an identity.
///
/// This is diagnostic provenance. It deliberately does not participate in
/// [`ResolvedFontIdentity`] equality or hashing: two catalogs can discover
/// the same exact file, collection face, and variable-font instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum FontBackendKind {
    /// Linux fontconfig / fontdb file identities.
    Fontconfig,
    /// macOS CoreText descriptors.
    CoreText,
    /// Windows DirectWrite face identities.
    DirectWrite,
}

/// How a GNU Emacs 31.1 font driver evaluates OpenType `:otf` capabilities and
/// listing constraints (`a360712c9d272d950d8d8255ef74570f7e90b7d9`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontOtfDriverPolicy {
    /// Linux `ftcrhb` (`src/ftcrfont.c:819`, `src/ftfont.c:1018-1041, 3025-3086`):
    /// exposes `hbfont_otf_capability`, and listing requires the script (and
    /// any named langsys / features) in both GSUB and GPOS.
    HarfBuzzStrictTables,
    /// Windows `harfbuzz` + `w32uniscribe` (`src/w32uniscribe.c:873-967, 973-1141, 1618`):
    /// exposes `hbfont_otf_capability`, while listing applies Uniscribe's
    /// script/feature semantics (script in GSUB∪GPOS, Indic/Myanmar v2->v1
    /// script compatibility such as `dev2` satisfying `deva`, and checking
    /// requested feature lists across the GSUB∪GPOS union).
    UniscribeListingWithHarfBuzzCapability,
    /// macOS `mac-ct` (`src/macfont.m:1773-1790, 2051-2096, 2177-2183`,
    /// `src/font.c:2528, 4260, 5330, 5688`): `.otf_capability = NULL`.
    /// Listing uses `:otf`'s script only for `script-representative-chars`
    /// coverage and never filters out Apple AAT (`morx`) fonts for lacking
    /// OpenType GSUB/GPOS tables.
    ScriptRepresentativeCharsOnly,
}

impl FontOtfDriverPolicy {
    /// Whether opened fonts expose GNU's `font->driver->otf_capability` hook
    /// (`font-get :otf`, `font-info` slot 13, `query-font` slot 8, and
    /// `font-match-p` `:otf` arm).
    pub const fn exposes_otf_capability(self) -> bool {
        match self {
            Self::HarfBuzzStrictTables | Self::UniscribeListingWithHarfBuzzCapability => true,
            Self::ScriptRepresentativeCharsOnly => false,
        }
    }

    /// Whether candidate listing and fontset selection filter candidates by
    /// inspecting OpenType GSUB/GPOS tables.
    pub const fn filters_listing_by_otf_tables(self) -> bool {
        match self {
            Self::HarfBuzzStrictTables | Self::UniscribeListingWithHarfBuzzCapability => true,
            Self::ScriptRepresentativeCharsOnly => false,
        }
    }
}

impl FontBackendKind {
    /// GNU Emacs 31.1 `FONT_TYPE_INDEX` driver symbol name for this backend.
    ///
    /// Matches GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`):
    /// - `ftcrhb` on Linux (`src/ftcrfont.c:203,209`)
    /// - `mac-ct` on macOS Cocoa (`src/macfont.m:953,1775,2698,4228`)
    /// - `harfbuzz` on Windows (`src/w32uniscribe.c:173-176,1251,1264,1614`)
    pub const fn gnu_font_driver_name(self) -> &'static str {
        match self {
            Self::Fontconfig => "ftcrhb",
            Self::CoreText => "mac-ct",
            Self::DirectWrite => "harfbuzz",
        }
    }

    /// OpenType `:otf` driver policy for this backend in GNU Emacs 31.1.
    pub const fn otf_driver_policy(self) -> FontOtfDriverPolicy {
        match self {
            Self::Fontconfig => FontOtfDriverPolicy::HarfBuzzStrictTables,
            Self::DirectWrite => FontOtfDriverPolicy::UniscribeListingWithHarfBuzzCapability,
            Self::CoreText => FontOtfDriverPolicy::ScriptRepresentativeCharsOnly,
        }
    }

    /// Whether this font driver exposes GNU's `font->driver->otf_capability`.
    pub const fn has_otf_capability(self) -> bool {
        self.otf_driver_policy().exposes_otf_capability()
    }

    /// Whether this font driver advertises GNU's `:combining-capability`
    /// (`font->driver->combining_capability`, `src/font.c:4265-4269`).
    ///
    /// Matches GNU Emacs 31.1 (`a360712c9d272d950d8d8255ef74570f7e90b7d9`):
    /// - Linux (`ftcrhb`, `src/hbfont.c:609-612`): `true` (`Qt`)
    /// - Windows (`harfbuzz`, `src/w32uniscribe.c:1621`): `true` (`Qt`)
    /// - macOS (`mac-ct`, `src/macfont.m`): `false` (`combining_capability == NULL` -> `Qnil`)
    pub const fn has_combining_capability(self) -> bool {
        match self {
            Self::Fontconfig | Self::DirectWrite => true,
            Self::CoreText => false,
        }
    }
}

/// One variation-axis coordinate of a variable font instance.
///
/// The value is stored as raw `f32` bits so the identity stays `Eq + Hash`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
pub struct FontVariationCoord {
    /// OpenType axis tag (e.g. `wght` as big-endian bytes).
    tag: u32,
    /// Axis value as `f32::to_bits`.
    value_bits: u32,
}

impl FontVariationCoord {
    /// Construct one finite axis coordinate.
    ///
    /// NaN and infinities cannot be replayed consistently by native APIs,
    /// shapers, or raster caches, so they are rejected at the protocol edge.
    pub fn try_new(tag: u32, value: f32) -> Option<Self> {
        value.is_finite().then(|| Self {
            tag,
            value_bits: value.to_bits(),
        })
    }

    pub fn value(self) -> f32 {
        f32::from_bits(self.value_bits)
    }

    pub const fn tag(self) -> u32 {
        self.tag
    }

    pub const fn value_bits(self) -> u32 {
        self.value_bits
    }
}

impl<'de> serde::Deserialize<'de> for FontVariationCoord {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct WireCoord {
            tag: u32,
            value_bits: u32,
        }

        let wire = WireCoord::deserialize(deserializer)?;
        Self::try_new(wire.tag, f32::from_bits(wire.value_bits)).ok_or_else(|| {
            serde::de::Error::custom("font variation coordinate must contain a finite value")
        })
    }
}

/// Canonical variable-font coordinates for one exact instance.
///
/// Coordinates are always sorted by OpenType tag and contain at most one
/// value per axis. Construction uses the final value for a duplicate tag,
/// matching ordinary attribute-map semantics while keeping identity and cache
/// keys deterministic.
#[repr(transparent)]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(transparent)]
pub struct FontVariationSet(Vec<FontVariationCoord>);

impl FontVariationSet {
    pub fn new(coords: Vec<FontVariationCoord>) -> Self {
        let mut by_tag = std::collections::BTreeMap::new();
        for coord in coords {
            by_tag.insert(coord.tag(), coord);
        }
        Self(by_tag.into_values().collect())
    }

    pub fn as_slice(&self) -> &[FontVariationCoord] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<FontVariationCoord> {
        self.0
    }

    /// Reserved coordinate capacity, used only by heap-accounting code.
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl From<Vec<FontVariationCoord>> for FontVariationSet {
    fn from(coords: Vec<FontVariationCoord>) -> Self {
        Self::new(coords)
    }
}

impl std::ops::Deref for FontVariationSet {
    type Target = [FontVariationCoord];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl<'de> serde::Deserialize<'de> for FontVariationSet {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        Vec::<FontVariationCoord>::deserialize(deserializer).map(Self::new)
    }
}

/// Styles a native driver synthesizes for a face that lacks them.
///
/// GNU's CoreText driver lists synthetic italic, bold, and bold-italic
/// entities for a family without those faces and opens them by shearing or
/// stroking the real face (`src/macfont.m:107-112`, `:944-982`,
/// `:2723-2739`). The synthesis is part of the identity: a synthetic face is
/// a different face from its base for every cache and for the renderer.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FontSynthesis {
    #[default]
    None,
    Italic,
    Bold,
    BoldItalic,
}

impl FontSynthesis {
    pub const fn from_parts(italic: bool, bold: bool) -> Self {
        match (italic, bold) {
            (false, false) => Self::None,
            (true, false) => Self::Italic,
            (false, true) => Self::Bold,
            (true, true) => Self::BoldItalic,
        }
    }

    pub const fn italic(self) -> bool {
        matches!(self, Self::Italic | Self::BoldItalic)
    }

    pub const fn bold(self) -> bool {
        matches!(self, Self::Bold | Self::BoldItalic)
    }

    /// The `stable_key` suffix that keeps a synthetic face distinct.
    const fn key_suffix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Italic => "+synth=italic",
            Self::Bold => "+synth=bold",
            Self::BoldItalic => "+synth=bold,italic",
        }
    }
}

/// How the host file system compares two spellings of one path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PathComparison {
    /// Byte for byte. Linux file systems are case-sensitive, and an APFS
    /// volume may be; macOS catalogs report the spelling the directory
    /// walk reads.
    Exact,
    /// NTFS: ordinal comparison ignoring case, with `/` and `\` naming the
    /// same separator and a verbatim `\\?\` prefix naming the path without
    /// it (`\\?\UNC\server` is `\\server`). Each character folds to its
    /// single-character uppercase mapping, as Windows' uppercase table does;
    /// a character whose uppercase form is longer (`ß`) is kept.
    OrdinalIgnoreCase,
}

impl PathComparison {
    /// The comparison of the file system this process runs on.
    pub const HOST: Self = if cfg!(windows) {
        Self::OrdinalIgnoreCase
    } else {
        Self::Exact
    };

    fn fold(self, path: &str) -> impl Iterator<Item = char> + '_ {
        let (prefix, rest) = match self {
            Self::Exact => ("", path),
            Self::OrdinalIgnoreCase => without_verbatim_prefix(path),
        };
        prefix
            .chars()
            .chain(rest.chars())
            .map(move |ch| match self {
                Self::Exact => ch,
                Self::OrdinalIgnoreCase => fold_ordinal(ch),
            })
    }

    /// PATH as the host's file APIs spell it without a namespace prefix:
    /// under [`Self::OrdinalIgnoreCase`] the verbatim `\\?\` prefix is
    /// dropped (`\\?\UNC\server` becomes `\\server`) and every separator
    /// is `\`. The result names the same file ([`Self::same_path`]); case
    /// is kept. Use it when handing a path to a catalog that compares
    /// spellings more strictly than the file system does.
    pub fn native_spelling(self, path: &str) -> Cow<'_, str> {
        match self {
            Self::Exact => Cow::Borrowed(path),
            Self::OrdinalIgnoreCase => {
                let (prefix, rest) = without_verbatim_prefix(path);
                if prefix.is_empty() && rest.len() == path.len() && !rest.contains('/') {
                    return Cow::Borrowed(path);
                }
                let mut spelled = String::with_capacity(prefix.len() + rest.len());
                spelled.push_str(prefix);
                spelled.extend(rest.chars().map(|ch| if ch == '/' { '\\' } else { ch }));
                Cow::Owned(spelled)
            }
        }
    }

    /// Whether A and B name the same file under this comparison.
    pub fn same_path(self, a: &str, b: &str) -> bool {
        match self {
            Self::Exact => a == b,
            Self::OrdinalIgnoreCase => self.fold(a).eq(self.fold(b)),
        }
    }

    /// Compare A and B under this comparison, consistent with [`Self::same_path`].
    pub fn cmp_path(self, a: &str, b: &str) -> std::cmp::Ordering {
        match self {
            Self::Exact => a.cmp(b),
            Self::OrdinalIgnoreCase => self.fold(a).cmp(self.fold(b)),
        }
    }

    /// Hash PATH so that paths [`Self::same_path`] accepts hash alike.
    pub fn hash_path<H: Hasher>(self, path: &str, state: &mut H) {
        match self {
            Self::Exact => path.hash(state),
            Self::OrdinalIgnoreCase => {
                for ch in self.fold(path) {
                    ch.hash(state);
                }
                // Terminate like `str::hash`, so a path never hashes as a
                // prefix of the value that follows it.
                state.write_u8(0xff);
            }
        }
    }
}

/// Split a Windows verbatim path into the plain prefix it stands for and
/// the rest: `\\?\C:\x` is `C:\x`, `\\?\UNC\server\share` is
/// `\\server\share`.
fn without_verbatim_prefix(path: &str) -> (&'static str, &str) {
    let is_separator = |byte: u8| byte == b'\\' || byte == b'/';
    let bytes = path.as_bytes();
    let verbatim = bytes.len() >= 4
        && is_separator(bytes[0])
        && is_separator(bytes[1])
        && bytes[2] == b'?'
        && is_separator(bytes[3]);
    if !verbatim {
        return ("", path);
    }
    let rest = &path[4..];
    let unc = rest.len() >= 4
        && rest.as_bytes()[..3].eq_ignore_ascii_case(b"UNC")
        && is_separator(rest.as_bytes()[3]);
    if unc {
        ("\\\\", &rest[4..])
    } else {
        ("", rest)
    }
}

fn fold_ordinal(ch: char) -> char {
    if ch == '/' {
        return '\\';
    }
    let mut upper = ch.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) => upper,
        _ => ch,
    }
}

/// A font file path in the form the host file system compares.
///
/// Two catalogs can spell one file differently. On Windows, DirectWrite
/// reports the registry's `C:\WINDOWS\FONTS\COUR.TTF` and fontdb's
/// directory walk reads `C:\WINDOWS\Fonts\cour.ttf`. Both have one key, so
/// identities, assets, and catalog lookups that compare keys agree on the
/// file. A key is for comparison only; open files by the spelling a catalog
/// reported.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontFileKey(String);

impl FontFileKey {
    /// The key of PATH on this host's file system.
    pub fn of(path: &str) -> Self {
        Self::under(path, PathComparison::HOST)
    }

    /// The key of PATH under COMPARISON.
    pub fn under(path: &str, comparison: PathComparison) -> Self {
        Self(comparison.fold(path).collect())
    }

    /// The key of a file system path on this host. A path that is not
    /// Unicode is keyed by its lossy spelling, as identities store paths.
    pub fn of_path(path: &std::path::Path) -> Self {
        Self::of(&path.to_string_lossy())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for FontFileKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Non-empty local font file path whose equality, hashing, and ordering follow
/// [`PathComparison::HOST`] while retaining the catalog-reported spelling for
/// opening files and diagnostics.
///
/// `#[repr(transparent)]` over `String` keeps the exact 24-byte representation
/// (preserving [`ResolvedFontIdentity`]'s 104-byte ABI) while making raw-string
/// equality bugs across catalogs unrepresentable at the type level.
///
/// `Borrow<str>` is intentionally not implemented because `str`'s bytewise
/// `Eq`/`Hash`/`Ord` disagree with [`PathComparison::OrdinalIgnoreCase`] on
/// Windows.
#[derive(Clone, Debug)]
#[repr(transparent)]
pub struct FontFilePath(String);

impl FontFilePath {
    /// Construct a typed path from a non-empty catalog spelling.
    pub fn new(spelling: impl Into<String>) -> Option<Self> {
        let spelling = spelling.into();
        (!spelling.is_empty()).then_some(Self(spelling))
    }

    /// Construct a typed path from a file-system [`std::path::Path`].
    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        Self::new(path.to_string_lossy().into_owned())
    }

    /// Catalog-reported spelling for opening the font file or logging.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Host-normalized comparison key for this font file path.
    pub fn key(&self) -> FontFileKey {
        FontFileKey::of(&self.0)
    }

    /// Consume the wrapper and return the catalog-reported spelling.
    pub fn into_string(self) -> String {
        self.0
    }

    /// Reserved string byte capacity, used only by heap-accounting code.
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

impl std::ops::Deref for FontFilePath {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for FontFilePath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl AsRef<std::path::Path> for FontFilePath {
    fn as_ref(&self) -> &std::path::Path {
        std::path::Path::new(&self.0)
    }
}

impl AsRef<std::ffi::OsStr> for FontFilePath {
    fn as_ref(&self) -> &std::ffi::OsStr {
        std::ffi::OsStr::new(&self.0)
    }
}

impl std::fmt::Display for FontFilePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl PartialEq for FontFilePath {
    fn eq(&self, other: &Self) -> bool {
        PathComparison::HOST.same_path(&self.0, &other.0)
    }
}

impl Eq for FontFilePath {}

impl std::hash::Hash for FontFilePath {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        PathComparison::HOST.hash_path(&self.0, state);
    }
}

impl PartialOrd for FontFilePath {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for FontFilePath {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        PathComparison::HOST.cmp_path(&self.0, &other.0)
    }
}

impl serde::Serialize for FontFilePath {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for FontFilePath {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let spelling = String::deserialize(deserializer)?;
        Self::new(spelling)
            .ok_or_else(|| serde::de::Error::custom("font file path must not be empty"))
    }
}

/// Exact, platform-openable font identity.
///
/// Not "file path only": macOS/Windows may need native descriptors, so
/// `stable_key` is the durable cross-snapshot cache key and `file_path`
/// is populated whenever a backend exposes a durable local file.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ResolvedFontIdentity {
    pub backend: FontBackendKind,
    /// Durable backend-independent key:
    /// `"{file_key}#{collection_face}@{axis}={value_bits},..."`, where
    /// `file_key` is the [`FontFileKey`] of `file_path`, so two catalogs'
    /// spellings of one file give one identity.
    ///
    /// Platform selector encodings and diagnostic names never enter this key.
    pub stable_key: String,
    /// Absolute font file path when the backend exposes one.
    pub file_path: Option<FontFilePath>,
    /// Backend-native face selector.
    ///
    /// For Fontconfig/FreeType, bits 0-15 are the face index within the font
    /// file and bits 16-30 select a named variable-font instance. Consumers
    /// which use `fontdb`/`ttf-parser` must call [`Self::file_face_index`]
    /// instead of passing this value through directly.
    face_selector: BackendFontSelector,
    pub postscript_name: Option<String>,
    /// Variable font instance coordinates, if any.
    pub variation_coords: FontVariationSet,
    /// Styles the driver synthesizes over the real face.
    #[serde(default)]
    synthesis: FontSynthesis,
}

/// Opaque selector understood by the platform font backend.
///
/// This is intentionally not interchangeable with a collection face index:
/// Fontconfig/FreeType also encode a named variable-font instance in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BackendFontSelector(u32);

impl BackendFontSelector {
    const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    const fn raw(self) -> u32 {
        self.0
    }
}

impl ResolvedFontIdentity {
    /// Linux fontconfig/fontdb identity from a file path + face index.
    pub fn from_file(file_path: &str, face_index: u32, postscript_name: Option<String>) -> Self {
        Self::from_file_with_variations(file_path, face_index, postscript_name, Vec::new())
    }

    /// Linux fontconfig/fontdb identity for an exact variable-font instance.
    ///
    /// Variation coordinates are sorted by OpenType tag so backend ordering
    /// cannot create distinct identities for the same instance. Their raw
    /// floating-point bits are part of the stable key; renderer caches must
    /// never alias two instances from the same file and collection index.
    pub fn from_file_with_variations(
        file_path: &str,
        face_index: u32,
        postscript_name: Option<String>,
        variation_coords: Vec<FontVariationCoord>,
    ) -> Self {
        let variation_coords = FontVariationSet::new(variation_coords);

        let collection_face = face_index & 0x0000_ffff;
        let file_key = FontFileKey::of(file_path);
        let mut stable_key = format!("{file_key}#{collection_face}");
        append_variation_key(&mut stable_key, variation_coords.as_slice());

        Self {
            backend: FontBackendKind::Fontconfig,
            stable_key,
            file_path: FontFilePath::new(file_path),
            face_selector: BackendFontSelector::from_raw(face_index),
            postscript_name,
            variation_coords,
            synthesis: FontSynthesis::None,
        }
    }

    /// Exact file-backed identity selected by a native platform backend.
    ///
    /// The native adapter remains available as diagnostic provenance while
    /// the stable key records only the collection face and exact variations.
    /// This makes an instance discovered through CoreText or DirectWrite
    /// identical to the same instance discovered through another catalog.
    pub fn from_platform_file_with_variations(
        backend: FontBackendKind,
        file_path: &str,
        face_selector: u32,
        postscript_name: Option<String>,
        variation_coords: Vec<FontVariationCoord>,
    ) -> Self {
        if backend == FontBackendKind::Fontconfig {
            return Self::from_file_with_variations(
                file_path,
                face_selector,
                postscript_name,
                variation_coords,
            );
        }
        let variation_coords = FontVariationSet::new(variation_coords);
        let file_key = FontFileKey::of(file_path);
        let mut stable_key = format!("{file_key}#{face_selector}");
        append_variation_key(&mut stable_key, variation_coords.as_slice());

        Self {
            backend,
            stable_key,
            file_path: FontFilePath::new(file_path),
            face_selector: BackendFontSelector::from_raw(face_selector),
            postscript_name,
            variation_coords,
            synthesis: FontSynthesis::None,
        }
    }

    /// Identity for a font already resident in the layout font database.
    pub fn from_memory(
        backend: FontBackendKind,
        stable_key: String,
        backend_selector: u32,
        postscript_name: Option<String>,
    ) -> Self {
        Self::from_native_with_variations(
            backend,
            stable_key,
            backend_selector,
            postscript_name,
            Vec::new(),
        )
    }

    /// Identity for a native catalog entity which may not expose a URL.
    /// The owning platform adapter later materializes immutable table bytes;
    /// the identity itself remains durable and carries the selected instance.
    pub fn from_native_with_variations(
        backend: FontBackendKind,
        mut stable_key: String,
        backend_selector: u32,
        postscript_name: Option<String>,
        variation_coords: Vec<FontVariationCoord>,
    ) -> Self {
        let variation_coords = FontVariationSet::new(variation_coords);
        append_variation_key(&mut stable_key, variation_coords.as_slice());
        Self {
            backend,
            stable_key,
            file_path: None,
            face_selector: BackendFontSelector::from_raw(backend_selector),
            postscript_name,
            variation_coords,
            synthesis: FontSynthesis::None,
        }
    }

    /// Styles the driver synthesizes over the real face.
    pub const fn synthesis(&self) -> FontSynthesis {
        self.synthesis
    }

    /// The same real face with `synthesis` applied by the driver. The
    /// stable key gains a suffix, so the synthetic face never shares a cache
    /// entry with its base face.
    pub fn with_synthesis(mut self, synthesis: FontSynthesis) -> Self {
        let base_len = self.stable_key.len() - self.synthesis.key_suffix().len();
        self.stable_key.truncate(base_len);
        self.stable_key.push_str(synthesis.key_suffix());
        self.synthesis = synthesis;
        self
    }

    /// The real face a synthetic identity is drawn from.
    pub fn without_synthesis(self) -> Self {
        self.with_synthesis(FontSynthesis::None)
    }

    /// The opaque selector value for diagnostics and platform-native APIs.
    pub fn backend_selector(&self) -> u32 {
        self.face_selector.raw()
    }

    /// Selector accepted by FreeType, including named-instance bits.
    pub fn freetype_selector(&self) -> Option<u32> {
        (self.backend == FontBackendKind::Fontconfig).then(|| self.face_selector.raw())
    }

    /// Face index understood by font-file parsers such as fontdb and
    /// ttf-parser.
    ///
    /// Those parsers enumerate collection faces but do not enumerate
    /// FreeType's named variable-font instances. Keeping this conversion at
    /// the identity boundary prevents layout and rendering from confusing a
    /// Fontconfig selector such as `0x0007_0000` with collection face 458752.
    pub fn file_face_index(&self) -> u32 {
        match self.backend {
            FontBackendKind::Fontconfig => self.face_selector.raw() & 0x0000_ffff,
            FontBackendKind::CoreText | FontBackendKind::DirectWrite => self.face_selector.raw(),
        }
    }

    /// FreeType named-instance index carried by a Fontconfig selector.
    pub fn named_instance_index(&self) -> Option<u32> {
        match self.backend {
            FontBackendKind::Fontconfig => {
                let index = (self.face_selector.raw() >> 16) & 0x7fff;
                (index != 0).then_some(index)
            }
            FontBackendKind::CoreText | FontBackendKind::DirectWrite => None,
        }
    }
}

impl PartialEq for ResolvedFontIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.stable_key == other.stable_key
    }
}

impl Eq for ResolvedFontIdentity {}

impl Hash for ResolvedFontIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.stable_key.hash(state);
    }
}

fn append_variation_key(stable_key: &mut String, variation_coords: &[FontVariationCoord]) {
    if variation_coords.is_empty() {
        return;
    }
    stable_key.push('@');
    for (index, coord) in variation_coords.iter().enumerate() {
        if index != 0 {
            stable_key.push(',');
        }
        let tag = coord.tag().to_be_bytes();
        stable_key.extend(tag.into_iter().map(char::from));
        stable_key.push('=');
        stable_key.push_str(&format!("{:08x}", coord.value_bits()));
    }
}

/// One GSUB/GPOS side of an OpenType capability report: per script
/// (table order), langsyses (`None` = default langsys, first) with their
/// feature tags. Tags keep trailing spaces ("MKD ").
pub type OtfSideCapability = Vec<(String, Vec<(Option<String>, Vec<String>)>)>;

/// Immutable GSUB/GPOS capability snapshot of a font file (GNU `hbfont_otf_capability`).
///
/// Stored as pure Rust data inside both `FontObjectData` and
/// `FrameFontQueryCache` so Lisp capability cons trees are materialized fresh
/// on demand (`font-info`, `query-font`, `font-get :otf`) and caller
/// mutations (`setcar`/`setcdr`) cannot corrupt cached or opened font state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontOtfCapability {
    pub gsub: OtfSideCapability,
    pub gpos: OtfSideCapability,
}

#[cfg(test)]
mod tests {
    use super::{FontFileKey, FontSynthesis, PathComparison, ResolvedFontIdentity};

    fn hash_under(comparison: PathComparison, path: &str) -> u64 {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        BuildHasherDefault::<DefaultHasher>::default().hash_one(PathHash(comparison, path))
    }

    struct PathHash<'a>(PathComparison, &'a str);

    impl std::hash::Hash for PathHash<'_> {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.hash_path(self.1, state);
        }
    }

    #[test]
    fn ntfs_spellings_of_one_file_compare_and_hash_alike() {
        let ntfs = PathComparison::OrdinalIgnoreCase;
        let same = [
            (r"C:\WINDOWS\FONTS\COUR.TTF", r"C:\WINDOWS\Fonts\cour.ttf"),
            (r"C:\Windows\Fonts\cour.ttf", "C:/Windows/Fonts/COUR.ttf"),
            (
                r"\\?\C:\Windows\Fonts\cour.ttf",
                r"c:\windows\fonts\cour.ttf",
            ),
            (r"\\?\UNC\server\share\a.ttf", r"\\SERVER\share\A.TTF"),
            (r"C:\Users\Jörg\Fonts\a.ttf", r"C:\USERS\JÖRG\FONTS\A.TTF"),
        ];
        for (left, right) in same {
            assert!(ntfs.same_path(left, right), "{left} and {right}");
            assert_eq!(
                FontFileKey::under(left, ntfs),
                FontFileKey::under(right, ntfs)
            );
            assert_eq!(hash_under(ntfs, left), hash_under(ntfs, right));
        }
        let different = [
            (r"C:\Windows\Fonts\cour.ttf", r"C:\Windows\Fonts\courbd.ttf"),
            (r"C:\Fonts\a.ttf", r"D:\Fonts\a.ttf"),
            // `ß` uppercases to two characters; NTFS keeps it.
            (r"C:\Fonts\straße.ttf", r"C:\Fonts\STRASSE.TTF"),
            (r"\\?\UNC\server\a.ttf", r"\\?\server\a.ttf"),
        ];
        for (left, right) in different {
            assert!(!ntfs.same_path(left, right), "{left} and {right}");
            assert_ne!(
                FontFileKey::under(left, ntfs),
                FontFileKey::under(right, ntfs)
            );
        }
    }

    #[test]
    fn native_spelling_drops_the_namespace_prefix_and_names_the_same_file() {
        let ntfs = PathComparison::OrdinalIgnoreCase;
        let spelled = [
            (
                r"\\?\C:\Windows\Fonts\cour.ttf",
                r"C:\Windows\Fonts\cour.ttf",
            ),
            (r"\\?\UNC\server\share\a.ttf", r"\\server\share\a.ttf"),
            ("C:/Windows/Fonts/COUR.TTF", r"C:\Windows\Fonts\COUR.TTF"),
            (r"C:\WINDOWS\FONTS\COUR.TTF", r"C:\WINDOWS\FONTS\COUR.TTF"),
        ];
        for (path, native) in spelled {
            assert_eq!(ntfs.native_spelling(path), native, "{path}");
            assert!(ntfs.same_path(path, &ntfs.native_spelling(path)), "{path}");
        }
        assert!(matches!(
            ntfs.native_spelling(r"C:\Fonts\a.ttf"),
            std::borrow::Cow::Borrowed(_)
        ));
        let exact = PathComparison::Exact;
        assert_eq!(exact.native_spelling(r"\\?\C:/a.ttf"), r"\\?\C:/a.ttf");
    }

    #[test]
    fn exact_comparison_keeps_every_spelling_distinct() {
        let exact = PathComparison::Exact;
        assert!(exact.same_path("/fonts/a.ttf", "/fonts/a.ttf"));
        assert!(!exact.same_path("/fonts/a.ttf", "/fonts/A.ttf"));
        assert!(!exact.same_path("/fonts/a.ttf", "\\fonts\\a.ttf"));
        assert_eq!(
            FontFileKey::under("/Fonts/A.ttf", exact).as_str(),
            "/Fonts/A.ttf"
        );
        assert_eq!(
            hash_under(exact, "/fonts/a.ttf"),
            hash_under(exact, "/fonts/a.ttf")
        );
    }

    /// DirectWrite and fontdb's directory walk spell Courier New
    /// differently on Windows 11; both name one face.
    #[cfg(windows)]
    #[test]
    fn catalog_spellings_of_one_windows_file_are_one_identity() {
        let directwrite = ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            r"C:\WINDOWS\FONTS\COUR.TTF",
            0,
            Some("CourierNewPSMT".to_owned()),
            Vec::new(),
        );
        let fontdb = ResolvedFontIdentity::from_platform_file_with_variations(
            FontBackendKind::DirectWrite,
            r"C:\WINDOWS\Fonts\cour.ttf",
            0,
            Some("CourierNewPSMT".to_owned()),
            Vec::new(),
        );
        assert_eq!(directwrite, fontdb);
        // Each identity still opens the spelling its catalog reported.
        assert_eq!(
            directwrite.file_path.as_deref(),
            Some(r"C:\WINDOWS\FONTS\COUR.TTF")
        );
        assert_eq!(
            fontdb.file_path.as_deref(),
            Some(r"C:\WINDOWS\Fonts\cour.ttf")
        );
    }

    #[test]
    fn synthesis_is_part_of_the_identity_and_round_trips() {
        let base = ResolvedFontIdentity::from_native_with_variations(
            FontBackendKind::CoreText,
            "coretext:Monaco#0".to_owned(),
            0,
            Some("Monaco".to_owned()),
            Vec::new(),
        );
        let bold_italic = base.clone().with_synthesis(FontSynthesis::BoldItalic);
        assert_ne!(bold_italic, base);
        assert_eq!(
            bold_italic.stable_key,
            "coretext:Monaco#0+synth=bold,italic"
        );
        assert_eq!(bold_italic.synthesis(), FontSynthesis::BoldItalic);
        let italic = bold_italic.clone().with_synthesis(FontSynthesis::Italic);
        assert_eq!(italic.stable_key, "coretext:Monaco#0+synth=italic");
        assert_eq!(bold_italic.without_synthesis(), base);
        assert!(FontSynthesis::BoldItalic.bold() && FontSynthesis::BoldItalic.italic());
        assert_eq!(FontSynthesis::from_parts(false, true), FontSynthesis::Bold);
    }

    use super::FontBackendKind;

    #[test]
    fn gnu_font_driver_names_match_platform_contracts() {
        assert_eq!(FontBackendKind::Fontconfig.gnu_font_driver_name(), "ftcrhb");
        assert_eq!(FontBackendKind::CoreText.gnu_font_driver_name(), "mac-ct");
        assert_eq!(
            FontBackendKind::DirectWrite.gnu_font_driver_name(),
            "harfbuzz"
        );
    }

    #[test]
    fn font_file_path_rejects_empty_preserves_spelling_and_matches_host_comparison() {
        use super::FontFilePath;
        use std::hash::{Hash, Hasher};

        assert!(FontFilePath::new("").is_none());
        assert!(FontFilePath::from_path(std::path::Path::new("")).is_none());
        assert_eq!(
            FontFilePath::from_path(std::path::Path::new("/usr/share/fonts/DejaVuSansMono.ttf"))
                .as_deref(),
            Some("/usr/share/fonts/DejaVuSansMono.ttf")
        );
        assert_eq!(
            std::mem::size_of::<FontFilePath>(),
            std::mem::size_of::<String>(),
            "FontFilePath must remain #[repr(transparent)] over String"
        );

        let a = FontFilePath::new("/usr/share/fonts/DejaVuSansMono.ttf").expect("non-empty");
        let b = FontFilePath::new("/usr/share/fonts/DejaVuSansMono.ttf").expect("non-empty");
        let c = FontFilePath::new("/usr/share/fonts/Hack-Regular.ttf").expect("non-empty");
        assert_eq!(a, b);
        assert_eq!(a.cmp(&b), std::cmp::Ordering::Equal);
        assert_eq!(a.partial_cmp(&b), Some(std::cmp::Ordering::Equal));
        assert!(a < c);
        assert!(c > a);
        assert_eq!(a.as_str(), "/usr/share/fonts/DejaVuSansMono.ttf");
        assert_eq!(a.key(), FontFileKey::of(a.as_str()));

        let hash_of = |p: &FontFilePath| {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            p.hash(&mut h);
            h.finish()
        };
        assert_eq!(hash_of(&a), hash_of(&b));

        // Cross-host check: OrdinalIgnoreCase ordering agrees with same_path on all hosts.
        assert_eq!(
            PathComparison::OrdinalIgnoreCase.cmp_path(
                r"C:\WINDOWS\FONTS\COUR.TTF",
                r"\\?\C:/Windows/Fonts/cour.ttf"
            ),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            PathComparison::OrdinalIgnoreCase
                .cmp_path(r"C:\WINDOWS\FONTS\ARIAL.TTF", r"C:\WINDOWS\Fonts\cour.ttf"),
            std::cmp::Ordering::Less
        );

        let upper = FontFilePath::new(r"C:\WINDOWS\FONTS\COUR.TTF").expect("non-empty");
        let lower = FontFilePath::new(r"\\?\C:/Windows/Fonts/cour.ttf").expect("non-empty");
        assert_eq!(
            upper == lower,
            PathComparison::HOST == PathComparison::OrdinalIgnoreCase
        );
        assert_eq!(
            upper.cmp(&lower) == std::cmp::Ordering::Equal,
            upper == lower
        );
        if PathComparison::HOST == PathComparison::OrdinalIgnoreCase {
            assert_eq!(hash_of(&upper), hash_of(&lower));
        }
    }
}
