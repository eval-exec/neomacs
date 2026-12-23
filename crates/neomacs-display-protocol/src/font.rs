//! Resolved font identity types.
//!
//! Semantic font selection (family alias resolution, fontset fallback,
//! weight/slant substitution, per-char coverage) happens on the
//! evaluator/layout side. The render thread receives an exact, already
//! resolved font identity and only rasterizes. See
//! `docs/plans/2026-07-05-font-realization-render-boundary-design.md`.

use crate::face::FrameFaceMap;
use crate::types::FaceId;
use rustc_hash::FxHashMap as HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::num::NonZeroU64;
use std::sync::Arc;

pub use neovm_display_identity::font::{
    BackendFontSelector, FontBackendKind, FontFileKey, FontOtfCapability, FontSynthesis,
    FontVariationCoord, FontVariationSet, OtfSideCapability, PathComparison, ResolvedFontIdentity,
};

/// Version of the native system-font catalog used to realize one frame.
///
/// Zero is deliberately unrepresentable and missing legacy wire fields default
/// to the first live generation. Renderer caches compare generations for
/// equality rather than ordering, so wrapping a process-lifetime counter
/// remains safe.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct FontCatalogGeneration(NonZeroU64);

impl FontCatalogGeneration {
    pub const INITIAL: Self = Self(NonZeroU64::MIN);

    /// Construct from a native/wire counter, mapping the reserved zero value
    /// to the initial live generation.
    pub const fn from_raw(raw: u64) -> Self {
        match NonZeroU64::new(raw) {
            Some(value) => Self(value),
            None => Self::INITIAL,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }

    pub const fn next(self) -> Self {
        match self.get().checked_add(1) {
            Some(next) => Self::from_raw(next),
            None => Self::INITIAL,
        }
    }
}

impl Default for FontCatalogGeneration {
    fn default() -> Self {
        Self::INITIAL
    }
}

/// Snapshot-local id referencing an entry in a frame state's resolved
/// font table (`FrameDisplayState::fonts`).
///
/// Ids are allocated from the complete realized instance (durable identity,
/// replay method/strike, and size) and are stable for the lifetime of that
/// resolver, so consecutive frame snapshots reuse ids.
/// Renderer caches must still key on [`ResolvedFontIdentity`] (or a hash
/// of it), never on the raw id, so id renumbering after a font-database
/// change can never alias a cached glyph to the wrong font.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ResolvedFontId(pub u32);

/// Font slant as carried across the display protocol.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum FontSlantKind {
    #[default]
    Normal,
    Italic,
    Oblique,
}

/// Stable identity of the fixed bitmap strike selected during realization.
/// The ppem values use FreeType's 26.6 representation and let the renderer
/// reject a stale or mismatched face instead of silently selecting another
/// strike at replay time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct BitmapStrikeKey {
    pub index: u32,
    pub x_ppem_26_6: i64,
    pub y_ppem_26_6: i64,
}

/// Sampling policy attached to a realized glyph source.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum GlyphSampling {
    #[default]
    Linear,
    Nearest,
}

/// GNU `ftfont_open`'s horizontal-metric policy for a fixed font.
///
/// This is part of replay identity: the render thread must reopen the exact
/// instance with the same spacing semantics selected by layout.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
)]
pub enum FixedFontSpacing {
    /// GNU proportional and dual-width entities measure printable ASCII and
    /// retain the actual space-glyph advance.
    #[default]
    ProportionalOrDual,
    /// GNU mono and charcell entities use the face maximum advance for both
    /// average and space width.
    MonospaceOrCharacterCell,
}

/// Durable instructions for reopening one exact resolved font on the render
/// thread. Process-local font handles never cross the display protocol.
///
/// Two assets are equal when they name the same collection face of the same
/// file under the host's [`PathComparison`], whatever spelling each catalog
/// reported.
#[derive(Clone, Debug, serde::Serialize)]
pub struct FontFileAsset {
    path: String,
    face_index: u32,
}

impl PartialEq for FontFileAsset {
    fn eq(&self, other: &Self) -> bool {
        self.face_index == other.face_index
            && PathComparison::HOST.same_path(&self.path, &other.path)
    }
}

impl Eq for FontFileAsset {}

impl std::hash::Hash for FontFileAsset {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        PathComparison::HOST.hash_path(&self.path, state);
        self.face_index.hash(state);
    }
}

impl<'de> serde::Deserialize<'de> for FontFileAsset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct WireAsset {
            path: String,
            face_index: u32,
        }

        let wire = WireAsset::deserialize(deserializer)?;
        Self::new(wire.path, wire.face_index)
            .ok_or_else(|| serde::de::Error::custom("font file asset path must not be empty"))
    }
}

impl FontFileAsset {
    /// Describe one exact collection face in a non-empty local font file.
    pub fn new(path: impl Into<String>, face_index: u32) -> Option<Self> {
        let path = path.into();
        (!path.is_empty()).then_some(Self { path, face_index })
    }

    /// Build the parser-facing asset for a file-backed platform identity.
    ///
    /// This deliberately applies [`ResolvedFontIdentity::file_face_index`]:
    /// Fontconfig's selector may also contain FreeType named-instance bits,
    /// which are not part of a font-file collection index.
    pub fn from_identity(identity: &ResolvedFontIdentity) -> Option<Self> {
        Self::new(identity.file_path.clone()?, identity.file_face_index())
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub const fn face_index(&self) -> u32 {
        self.face_index
    }
}

/// Serialize a diagnostic JSON snapshot while summarizing `FontMemoryAsset`
/// payloads as `{ key, byte_len, face_index }` instead of writing megabytes of
/// raw SFNT bytes (for example macOS `Apple Color Emoji`, ~192 MB) as JSON
/// integer arrays.
///
/// Uses a pure stateless `serde::Serializer` wrapper (no thread-local state) so
/// normal wire `serde_json::to_string` stays untouched while any nested
/// `FontMemoryAsset` anywhere in `value` is summarized in O(1) without walking
/// its byte buffer.
pub fn serialize_diagnostic_json<T: serde::Serialize>(
    value: &T,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(&DiagnosticValue(value))
}

struct DiagnosticValue<'a, T: ?Sized>(&'a T);

impl<T: serde::Serialize + ?Sized> serde::Serialize for DiagnosticValue<'_, T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.0.serialize(DiagnosticSerializer(serializer))
    }
}

struct DiagnosticSerializer<S>(S);

impl<S: serde::Serializer> serde::Serializer for DiagnosticSerializer<S> {
    type Ok = S::Ok;
    type Error = S::Error;
    type SerializeSeq = DiagnosticCompound<S::SerializeSeq>;
    type SerializeTuple = DiagnosticCompound<S::SerializeTuple>;
    type SerializeTupleStruct = DiagnosticCompound<S::SerializeTupleStruct>;
    type SerializeTupleVariant = DiagnosticCompound<S::SerializeTupleVariant>;
    type SerializeMap = DiagnosticCompound<S::SerializeMap>;
    type SerializeStruct = DiagnosticStruct<S::SerializeStruct>;
    type SerializeStructVariant = DiagnosticCompound<S::SerializeStructVariant>;

    fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_bool(v)
    }

    fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_i8(v)
    }

    fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_i16(v)
    }

    fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_i32(v)
    }

    fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_i64(v)
    }

    fn serialize_i128(self, v: i128) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_i128(v)
    }

    fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_u8(v)
    }

    fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_u16(v)
    }

    fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_u32(v)
    }

    fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_u64(v)
    }

    fn serialize_u128(self, v: u128) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_u128(v)
    }

    fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_f32(v)
    }

    fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_f64(v)
    }

    fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_char(v)
    }

    fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_str(v)
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_bytes(v)
    }

    fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_none()
    }

    fn serialize_some<T: serde::Serialize + ?Sized>(
        self,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_some(&DiagnosticValue(value))
    }

    fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_unit()
    }

    fn serialize_unit_struct(self, name: &'static str) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_unit_struct(name)
    }

    fn serialize_unit_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
    ) -> Result<Self::Ok, Self::Error> {
        self.0.serialize_unit_variant(name, variant_index, variant)
    }

    fn serialize_newtype_struct<T: serde::Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.0
            .serialize_newtype_struct(name, &DiagnosticValue(value))
    }

    fn serialize_newtype_variant<T: serde::Serialize + ?Sized>(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Self::Ok, Self::Error> {
        self.0
            .serialize_newtype_variant(name, variant_index, variant, &DiagnosticValue(value))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
        self.0.serialize_seq(len).map(DiagnosticCompound)
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
        self.0.serialize_tuple(len).map(DiagnosticCompound)
    }

    fn serialize_tuple_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, Self::Error> {
        self.0
            .serialize_tuple_struct(name, len)
            .map(DiagnosticCompound)
    }

    fn serialize_tuple_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Self::Error> {
        self.0
            .serialize_tuple_variant(name, variant_index, variant, len)
            .map(DiagnosticCompound)
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
        self.0.serialize_map(len).map(DiagnosticCompound)
    }

    fn serialize_struct(
        self,
        name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, Self::Error> {
        let summarize_font_memory_bytes = name == "FontMemoryAsset";
        self.0
            .serialize_struct(name, len)
            .map(|inner| DiagnosticStruct {
                inner,
                summarize_font_memory_bytes,
            })
    }

    fn serialize_struct_variant(
        self,
        name: &'static str,
        variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, Self::Error> {
        self.0
            .serialize_struct_variant(name, variant_index, variant, len)
            .map(DiagnosticCompound)
    }
}

struct DiagnosticCompound<S>(S);

impl<S: serde::ser::SerializeSeq> serde::ser::SerializeSeq for DiagnosticCompound<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_element<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_element(&DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

impl<S: serde::ser::SerializeTuple> serde::ser::SerializeTuple for DiagnosticCompound<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_element<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_element(&DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

impl<S: serde::ser::SerializeTupleStruct> serde::ser::SerializeTupleStruct
    for DiagnosticCompound<S>
{
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_field(&DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

impl<S: serde::ser::SerializeTupleVariant> serde::ser::SerializeTupleVariant
    for DiagnosticCompound<S>
{
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_field(&DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

impl<S: serde::ser::SerializeMap> serde::ser::SerializeMap for DiagnosticCompound<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_key<T: serde::Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Self::Error> {
        self.0.serialize_key(&DiagnosticValue(key))
    }

    fn serialize_value<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_value(&DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

impl<S: serde::ser::SerializeStructVariant> serde::ser::SerializeStructVariant
    for DiagnosticCompound<S>
{
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.0.serialize_field(key, &DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.0.end()
    }
}

struct DiagnosticStruct<S> {
    inner: S,
    summarize_font_memory_bytes: bool,
}

impl<S: serde::ser::SerializeStruct> serde::ser::SerializeStruct for DiagnosticStruct<S> {
    type Ok = S::Ok;
    type Error = S::Error;

    fn serialize_field<T: serde::Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        if self.summarize_font_memory_bytes
            && key == "bytes"
            && let Some(byte_len) = probe_byte_seq_len(value)
        {
            return self.inner.serialize_field("byte_len", &byte_len);
        }
        self.inner.serialize_field(key, &DiagnosticValue(value))
    }

    fn end(self) -> Result<Self::Ok, Self::Error> {
        self.inner.end()
    }
}

/// Extract the exact byte length of a `Vec<u8>` / `&[u8]` field in O(1)
/// without iterating its elements: `Vec::serialize` reports `Some(self.len())`
/// to `serialize_seq` before touching any element, and aborting there skips
/// the loop entirely.
fn probe_byte_seq_len<T: serde::Serialize + ?Sized>(value: &T) -> Option<usize> {
    #[derive(Debug)]
    enum ProbeError {
        Found(usize),
        Other,
    }

    impl fmt::Display for ProbeError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("byte sequence length probe")
        }
    }

    impl std::error::Error for ProbeError {}

    impl serde::ser::Error for ProbeError {
        fn custom<M: fmt::Display>(_msg: M) -> Self {
            Self::Other
        }
    }

    struct ByteSeqLenProbe;

    impl serde::Serializer for ByteSeqLenProbe {
        type Ok = ();
        type Error = ProbeError;
        type SerializeSeq = serde::ser::Impossible<(), ProbeError>;
        type SerializeTuple = serde::ser::Impossible<(), ProbeError>;
        type SerializeTupleStruct = serde::ser::Impossible<(), ProbeError>;
        type SerializeTupleVariant = serde::ser::Impossible<(), ProbeError>;
        type SerializeMap = serde::ser::Impossible<(), ProbeError>;
        type SerializeStruct = serde::ser::Impossible<(), ProbeError>;
        type SerializeStructVariant = serde::ser::Impossible<(), ProbeError>;

        fn serialize_bool(self, _: bool) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_i8(self, _: i8) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_i16(self, _: i16) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_i32(self, _: i32) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_i64(self, _: i64) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_u8(self, _: u8) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_u16(self, _: u16) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_u32(self, _: u32) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_u64(self, _: u64) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_f32(self, _: f32) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_f64(self, _: f64) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_char(self, _: char) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_str(self, _: &str) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_bytes(self, v: &[u8]) -> Result<(), ProbeError> {
            Err(ProbeError::Found(v.len()))
        }
        fn serialize_none(self) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_some<U: serde::Serialize + ?Sized>(self, _: &U) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_unit(self) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_newtype_struct<U: serde::Serialize + ?Sized>(
            self,
            _: &'static str,
            _: &U,
        ) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_newtype_variant<U: serde::Serialize + ?Sized>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: &U,
        ) -> Result<(), ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, ProbeError> {
            match len {
                Some(len) => Err(ProbeError::Found(len)),
                None => Err(ProbeError::Other),
            }
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, ProbeError> {
            Err(ProbeError::Other)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, ProbeError> {
            Err(ProbeError::Other)
        }
    }

    match value.serialize(ByteSeqLenProbe) {
        Err(ProbeError::Found(len)) => Some(len),
        _ => None,
    }
}

/// Immutable font bytes shared by layout, frame snapshots, and rendering.
///
/// The key names the native catalog entity and participates in renderer-cache
/// identity. Bytes are reference-counted so publishing a frame never copies a
/// system font. Native platform handles remain confined to their adapter.
#[derive(Clone, serde::Serialize)]
pub struct FontMemoryAsset {
    key: String,
    bytes: Arc<Vec<u8>>,
    face_index: u32,
}

impl<'de> serde::Deserialize<'de> for FontMemoryAsset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct WireAsset {
            key: String,
            bytes: Arc<Vec<u8>>,
            face_index: u32,
        }

        let wire = WireAsset::deserialize(deserializer)?;
        Self::new(wire.key, wire.bytes, wire.face_index).ok_or_else(|| {
            serde::de::Error::custom("font memory asset key and bytes must not be empty")
        })
    }
}

impl FontMemoryAsset {
    pub fn new(key: impl Into<String>, bytes: Arc<Vec<u8>>, face_index: u32) -> Option<Self> {
        let key = key.into();
        (!key.is_empty() && !bytes.is_empty()).then_some(Self {
            key,
            bytes,
            face_index,
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    pub fn shared_bytes(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.bytes)
    }

    pub const fn face_index(&self) -> u32 {
        self.face_index
    }
}

impl fmt::Debug for FontMemoryAsset {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FontMemoryAsset")
            .field("key", &self.key)
            .field("byte_len", &self.bytes.len())
            .field("face_index", &self.face_index)
            .finish()
    }
}

impl PartialEq for FontMemoryAsset {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
            && self.face_index == other.face_index
            && (Arc::ptr_eq(&self.bytes, &other.bytes) || self.bytes == other.bytes)
    }
}

impl Eq for FontMemoryAsset {}

impl Hash for FontMemoryAsset {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Native keys are unique within one font-catalog generation. Avoid
        // hashing megabytes of immutable data for every glyph/cache lookup;
        // equality still compares bytes if two keys ever collide.
        self.key.hash(state);
        self.face_index.hash(state);
    }
}

/// Exact byte source accepted by the shared fontdb/Swash adapter.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum FontOutlineAsset {
    File(FontFileAsset),
    Memory(FontMemoryAsset),
}

impl FontOutlineAsset {
    pub const fn face_index(&self) -> u32 {
        match self {
            Self::File(asset) => asset.face_index(),
            Self::Memory(asset) => asset.face_index(),
        }
    }

    pub fn file(&self) -> Option<&FontFileAsset> {
        match self {
            Self::File(asset) => Some(asset),
            Self::Memory(_) => None,
        }
    }

    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::File(_) => None,
            Self::Memory(asset) => Some(asset.bytes()),
        }
    }
}

/// Durable, valid-by-construction instructions for reopening one exact
/// resolved font on the render thread.
///
/// Each variant owns the only kind of source its adapter accepts. This makes
/// an outline replay without bytes, or a FreeType bitmap replay without a
/// file, unrepresentable.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum FontReplay {
    Swash {
        asset: FontOutlineAsset,
    },
    FreeTypeBitmap {
        asset: FontFileAsset,
        strike: BitmapStrikeKey,
        sampling: GlyphSampling,
        #[serde(default)]
        spacing: FixedFontSpacing,
    },
}

impl FontReplay {
    pub const fn sampling(&self) -> GlyphSampling {
        match self {
            Self::Swash { .. } => GlyphSampling::Linear,
            Self::FreeTypeBitmap { sampling, .. } => *sampling,
        }
    }

    pub const fn outline_asset(&self) -> Option<&FontOutlineAsset> {
        match self {
            Self::Swash { asset } => Some(asset),
            Self::FreeTypeBitmap { .. } => None,
        }
    }

    pub const fn file_asset(&self) -> Option<&FontFileAsset> {
        match self {
            Self::Swash {
                asset: FontOutlineAsset::File(asset),
            }
            | Self::FreeTypeBitmap { asset, .. } => Some(asset),
            Self::Swash {
                asset: FontOutlineAsset::Memory(_),
            } => None,
        }
    }
}

/// Positive finite logical-pixel advance for one realized fixed font cell.
///
/// Store the IEEE bits so this protocol value remains `Eq + Hash` while its
/// only constructor and deserializer reject NaN, infinity, zero, and negative
/// geometry.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontAdvancePx(u32);

impl FontAdvancePx {
    pub fn new(value: f32) -> Option<Self> {
        (value.is_finite() && value > 0.0).then(|| Self(value.to_bits()))
    }

    #[must_use]
    pub fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

impl serde::Serialize for FontAdvancePx {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_f32(self.get())
    }
}

impl<'de> serde::Deserialize<'de> for FontAdvancePx {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = <f32 as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(value).ok_or_else(|| {
            serde::de::Error::custom("font advance must be finite and greater than zero")
        })
    }
}

/// Horizontal-advance contract for one exact realized font.
///
/// Proportional fonts retain each glyph's own advance. Fixed-cell bitmap
/// fonts reserve exactly one cell; monospace outline fonts may contain wide
/// GNU `lround`-style integer pixel rounding (`src/macfont.m:1290, 1300, 3229`),
/// normalizing `-0.0` to `+0.0`.
#[inline]
#[must_use]
pub fn round_integer_advance_px(advance: f32) -> f32 {
    if advance.is_finite() {
        let rounded = advance.round();
        if rounded == 0.0 { 0.0 } else { rounded }
    } else {
        advance
    }
}

/// Horizontal advance contract for a resolved font.
///
/// Monospace fonts align glyphs onto cell multiples while preserving wide
/// CJK characters, ligatures, and zero-width marks. Their glyph advances must
/// retain those distinctions. Layout publishes the policy once for rendering.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum ResolvedFontAdvance {
    #[default]
    PerGlyph,
    /// GNU macfont (`src/macfont.m:1290, 1300, 3229`): round every glyph
    /// advance to an integer pixel via `lround`, used on macOS/CoreText for
    /// non-fixed-pitch fonts (proportional fonts, variable monospace fonts, and
    /// Nerd Fonts with `post.isFixedPitch = 0`) so layout and renderer advances
    /// agree with integer `frame-char-width`.
    IntegerPerGlyph,
    FixedCell(FontAdvancePx),
    /// GNU macfont: preserve glyph widths and align integral multi-cell glyphs.
    MonospaceCells(FontAdvancePx),
}

impl ResolvedFontAdvance {
    #[must_use]
    pub fn fixed_cell(advance_px: f32) -> Self {
        FontAdvancePx::new(advance_px)
            .map(Self::FixedCell)
            .unwrap_or(Self::PerGlyph)
    }

    #[must_use]
    pub fn monospace_cells(advance_px: f32) -> Self {
        FontAdvancePx::new(advance_px)
            .map(Self::MonospaceCells)
            .unwrap_or(Self::PerGlyph)
    }

    #[must_use]
    pub fn resolve(self, measured_advance_px: f32) -> f32 {
        match self {
            Self::PerGlyph => measured_advance_px,
            Self::IntegerPerGlyph => round_integer_advance_px(measured_advance_px),
            Self::FixedCell(advance_px) => advance_px.get(),
            Self::MonospaceCells(cell) => {
                let multiplier = (measured_advance_px / cell.get()).round();
                // GNU macfont_monospace_width_multiplier checks the rounded
                // per-cell advance, rather than assuming every glyph is one
                // cell or inferring a width from its Unicode character.
                if multiplier > 1.0 && (measured_advance_px / multiplier).round() == cell.get() {
                    multiplier * cell.get()
                } else if multiplier == 1.0 && (measured_advance_px - cell.get()).abs() <= 1.0 {
                    // A one-cell glyph whose hinted advance missed the cell by
                    // up to a pixel (FreeType hints a Nerd Font icon to 6 px
                    // at a 7 px cell) still occupies one cell.  GNU gives such
                    // a glyph the face's cell width (xdisp.c:33684 uses
                    // `font->space_width` whenever the per-char metric cannot
                    // be used), and a monospace font's grid must not drift by
                    // the hinting delta.
                    cell.get()
                } else {
                    measured_advance_px.round()
                }
            }
        }
    }

    #[must_use]
    pub fn cell_advance_px(self) -> Option<f32> {
        match self {
            Self::PerGlyph | Self::IntegerPerGlyph => None,
            Self::FixedCell(advance_px) | Self::MonospaceCells(advance_px) => {
                Some(advance_px.get())
            }
        }
    }
}

/// The resolver's canonical answer for one concrete font instance.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedFont {
    pub id: ResolvedFontId,
    pub identity: ResolvedFontIdentity,
    pub replay: FontReplay,
    /// Family name as realized (selector semantics, not file metadata).
    pub family: String,
    pub full_name: Option<String>,
    pub postscript_name: Option<String>,
    /// CSS weight (400 = normal, 700 = bold).
    pub weight: u16,
    pub slant: FontSlantKind,
    /// OS/2 usWidthClass-style stretch number (5 = normal).
    pub width: u16,
    pub pixel_size: f32,
    pub ascent_px: f32,
    pub descent_px: f32,
    /// GNU `font->space_width`: also the advance used when an ASCII glyph is
    /// unavailable in this primary font.
    #[serde(default)]
    pub space_advance_px: f32,
    /// The per-glyph, bitmap cell, or multi-cell outline advance contract.
    #[serde(default)]
    pub glyph_advance: ResolvedFontAdvance,
    /// GNU/Fontconfig spacing code of the matched entity: proportional=0
    /// (fontconfig normally omits the property), dual=90, mono=100,
    /// charcell=110.  `font-get :spacing` and `font-xlfd-name` expose it:
    /// GNU's opened DejaVu Sans Mono object carries 100 and its XLFD says
    /// `m`, while a proportional face such as Noto Sans CJK carries nil and
    /// the XLFD keeps `*` (oracle, pinned fonts).
    #[serde(default)]
    pub spacing: Option<i32>,
}

/// Resolved font table carried by frame state, keyed by [`ResolvedFontId`].
pub type ResolvedFontTable = HashMap<ResolvedFontId, ResolvedFont>;

/// Backend-neutral glyph index in one exact [`ResolvedFont`].
///
/// FreeType exposes the full unsigned 32-bit glyph-index domain. Keeping that
/// domain in the display protocol prevents fixed bitmap fonts from being
/// truncated merely because Swash currently uses 16-bit indices.
#[repr(transparent)]
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct ResolvedGlyphId(u32);

impl ResolvedGlyphId {
    pub const fn new(value: u32) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u32 {
        self.0
    }

    pub const fn as_u16(self) -> Option<u16> {
        if self.0 <= u16::MAX as u32 {
            Some(self.0 as u16)
        } else {
            None
        }
    }
}

impl From<u16> for ResolvedGlyphId {
    fn from(value: u16) -> Self {
        Self(u32::from(value))
    }
}

/// One shaped glyph past semantic selection and shaping: the renderable
/// unit. Positions/advances are logical (scale 1.0) pixels; the renderer
/// applies its own scale factor.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedGlyph {
    /// Font this glyph id belongs to, in the frame's font table.
    pub resolved_font_id: ResolvedFontId,
    /// Glyph index within that font.
    pub glyph_id: ResolvedGlyphId,
    /// Pen x offset within the cluster/run.
    pub x: f32,
    /// Pen y offset (baseline-relative).
    pub y: f32,
    /// Horizontal advance.
    pub x_advance: f32,
    /// Source-text byte range (cluster) this glyph covers.
    pub cluster_start: u32,
    pub cluster_end: u32,
}

/// Per-frame shaped composed-cluster table: `face_id → cluster text →
/// shaped glyphs`.
///
/// For grapheme clusters the layout side shapes (emoji ZWJ sequences,
/// combining marks, contextual scripts emitted as `GlyphType::Composite`),
/// this publishes the exact shaped output — glyph ids in exact fonts — so
/// the render thread rasterizes those glyphs instead of re-shaping the
/// cluster text and risking a different font or cluster segmentation.
pub type ShapedClusterTable = HashMap<FaceId, HashMap<Box<str>, Vec<ResolvedGlyph>>>;

/// Exact layout answer for one visible scalar under one face.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedCharGlyph {
    pub resolved_font_id: ResolvedFontId,
    pub glyph_id: ResolvedGlyphId,
    /// Logical horizontal advance measured from the same opened font.
    pub advance_px: f32,
}

/// Per-frame character glyph table: `face_id → scalar → exact font/glyph`.
///
/// This is the layout side's projection of GNU's realized face/fontset lookup
/// for characters actually on screen. Both primary and fallback characters
/// carry the exact glyph index, so rendering performs neither font selection
/// nor a second charmap lookup.
pub type CharFontTable = HashMap<FaceId, HashMap<char, ResolvedCharGlyph>>;

/// One coherent, borrowed projection of every font binding needed to draw a
/// frame.
///
/// Keeping the catalog generation, PGTK opening options and all four lookup
/// tables behind one type makes the render boundary compile-time visible:
/// callers cannot accidentally
/// install a new face table while retaining an old generation or fallback
/// table. The wire representation remains the individual fields on
/// `FrameGlyphBuffer`; this is the typed view used once that snapshot is in
/// memory.
#[derive(Clone, Copy, Debug)]
pub struct FrameFontBindings<'a> {
    pub catalog_generation: FontCatalogGeneration,
    /// PGTK options used to open the fonts and measure this exact frame.
    /// None retains the renderer's independently captured Xlib policy.
    pub desktop_font_render_options: Option<crate::DesktopFontRenderOptions>,
    pub faces: &'a FrameFaceMap,
    pub fonts: &'a ResolvedFontTable,
    pub char_fonts: &'a CharFontTable,
    pub shaped_clusters: &'a ShapedClusterTable,
}

#[cfg(test)]
#[path = "font/tests/font_test.rs"]
mod tests;
