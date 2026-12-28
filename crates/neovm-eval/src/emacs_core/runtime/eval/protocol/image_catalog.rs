//! Image-catalog vocabulary owned by the evaluator layer (stage-4 W2 E5).
//!
//! Requests, decoded-image metadata and lookup states that cross the
//! evaluator/display-host seam. They name only display-protocol vocabulary,
//! value heap types and the value-owned ImageSpecIdentity; the catalog
//! implementation and the scale-environment behaviour stay in the display
//! module, which re-exports these items.

use neomacs_display_protocol::ImageFontContext;
use neomacs_display_protocol::ImageRealization as ResolvedImageRealization;
use neomacs_display_protocol::image::EncodedBytes;
use neomacs_display_protocol::image_diagnostic::{ImageDiagnostic, ImageLoadIdentity};
use neomacs_display_protocol::{
    FailedImageExtent, ImageAnimationPolicy, ImageColorContext, ImageColorSymbols,
    ImageEmbeddedMetadata, ImageFrameIndex, ImageId, ImageLayoutExtent, ImageLoadToken,
    ImageMaskKind, ImageMaskPolicy, ImageRotation, ImageSizeLimit, ImageSizeSpec, ImageStateEvent,
};
use neovm_value::heap_types::{LispString, LispStringStorageKind};
use neovm_value::image_identity::ImageSpecIdentity;

/// Property-free image source text, preserving the Lisp cache-key spelling.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ImageSourceSpelling {
    bytes: Vec<u8>,
    storage_kind: LispStringStorageKind,
}

static_assertions::assert_impl_all!(ImageSourceSpelling: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl From<&LispString> for ImageSourceSpelling {
    fn from(text: &LispString) -> Self {
        Self {
            bytes: text.as_bytes().to_vec(),
            storage_kind: text.storage_kind(),
        }
    }
}

impl std::hash::Hash for ImageSourceSpelling {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.bytes, state);
        std::hash::Hash::hash(
            &match self.storage_kind {
                LispStringStorageKind::Unibyte => false,
                LispStringStorageKind::Multibyte => true,
            },
            state,
        );
    }
}

/// A GNU image `:base-uri` spelling without Lisp properties or heap pointers.
///
/// Retain its original bytes and string mode for request identity. Decoders
/// interpret those bytes as UTF-8 exactly as they did at the Lisp-string edge.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ImageBaseUri(ImageSourceSpelling);

static_assertions::assert_impl_all!(ImageBaseUri: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl ImageBaseUri {
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0.bytes
    }

    #[must_use]
    pub fn as_utf8_str(&self) -> Option<&str> {
        std::str::from_utf8(self.as_bytes()).ok()
    }

    #[must_use]
    pub fn to_lisp_string(&self) -> LispString {
        match self.0.storage_kind {
            LispStringStorageKind::Unibyte => LispString::from_unibyte(self.0.bytes.clone()),
            LispStringStorageKind::Multibyte => LispString::from_emacs_bytes(self.0.bytes.clone()),
        }
    }

    /// Normalize pure-ASCII spellings to a single storage mode (`Multibyte`)
    /// for catalog lookup and invalidation matching, mirroring GNU `equal`
    /// while leaving non-ASCII unibyte names distinct.
    #[must_use]
    pub fn canonicalize_ascii(mut self) -> Self {
        if self.0.bytes.is_ascii() {
            self.0.storage_kind = LispStringStorageKind::Multibyte;
        }
        self
    }
}

impl From<&LispString> for ImageBaseUri {
    fn from(uri: &LispString) -> Self {
        Self(ImageSourceSpelling::from(uri))
    }
}

/// A Lisp image `:file` spelling, before GNU image-path resolution.
///
/// It may contain non-UTF-8 Emacs bytes; filename classification retains its
/// existing UTF-8 admission rule rather than normalizing the spelling here.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct ImageFileName(ImageSourceSpelling);

static_assertions::assert_impl_all!(ImageFileName: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl ImageFileName {
    #[must_use]
    pub fn from_utf8(path: &str) -> Self {
        Self(ImageSourceSpelling {
            bytes: path.as_bytes().to_vec(),
            storage_kind: LispStringStorageKind::Multibyte,
        })
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0.bytes
    }

    #[must_use]
    pub fn as_utf8_str(&self) -> Option<&str> {
        std::str::from_utf8(self.as_bytes()).ok()
    }

    #[must_use]
    pub fn to_lisp_string(&self) -> LispString {
        match self.0.storage_kind {
            LispStringStorageKind::Unibyte => LispString::from_unibyte(self.0.bytes.clone()),
            LispStringStorageKind::Multibyte => LispString::from_emacs_bytes(self.0.bytes.clone()),
        }
    }

    /// Normalize pure-ASCII spellings to a single storage mode (`Multibyte`)
    /// for catalog lookup and invalidation matching, mirroring GNU `equal`
    /// while leaving non-ASCII unibyte names distinct.
    #[must_use]
    pub fn canonicalize_ascii(mut self) -> Self {
        if self.0.bytes.is_ascii() {
            self.0.storage_kind = LispStringStorageKind::Multibyte;
        }
        self
    }
}

impl From<&LispString> for ImageFileName {
    fn from(path: &LispString) -> Self {
        Self(ImageSourceSpelling::from(path))
    }
}

/// An OS filesystem path whose bytes have already crossed GNU's `ENCODE_FILE`
/// (`file-name-coding-system`) boundary.
///
/// Stored as raw encoded bytes rather than `PathBuf` so it stays cleanly
/// `Serialize`/`Deserialize` across the host-effect wire even for non-UTF-8
/// Unix paths (e.g. `iso-8859-1` or raw unibyte filenames).
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct EncodedImagePath(Vec<u8>);

static_assertions::assert_impl_all!(EncodedImagePath: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl EncodedImagePath {
    #[must_use]
    pub fn from_encoded_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub fn from_encoded_lisp_string(encoded: &LispString) -> Self {
        Self(encoded.as_bytes().to_vec())
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn to_path_buf(&self) -> std::path::PathBuf {
        let raw = LispString::from_unibyte(self.0.clone());
        neovm_edit::emacs_core::file_name::lisp_file_name_to_path_buf(&raw)
    }
}

/// Which off-thread home lookup to perform when `~` / `~user` could not be
/// resolved purely from Lisp's in-memory `process-environment`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum DeferredHomeLookup {
    /// Current account home (`~`), resolved directly from OS account lookup
    /// (`getpwuid` / `current_user_home_bytes`) without consulting the host
    /// process's `HOME` env var (because Lisp's `process-environment`
    /// explicitly omitted or unset `HOME`).
    CurrentAccount,
    /// Named user home (`~user`), resolved via `getpwnam` off-thread.
    NamedUser(Vec<u8>),
}

static_assertions::assert_impl_all!(DeferredHomeLookup: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

/// One pre-encoded filesystem candidate inside [`EncodedImageFilePlan`].
///
/// Any candidate starting with `~user` (or `~/...` when `HOME` is unset) is
/// kept as [`Self::ExpandHome`] so `getpwnam`/`getpwuid` never runs on the
/// evaluator thread.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum EncodedImageCandidate {
    /// Already expanded lexically, stripped of any leading `/:`, and encoded
    /// through GNU `ENCODE_FILE`.
    Direct(EncodedImagePath),
    /// Starts with `~` or `~user` whose home directory must be looked up
    /// off-thread and combined with `encoded_tail` (already `ENCODE_FILE`'d).
    ExpandHome {
        lookup: DeferredHomeLookup,
        encoded_tail: Option<EncodedImagePath>,
    },
}

static_assertions::assert_impl_all!(EncodedImageCandidate: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl EncodedImageCandidate {
    /// Resolve this candidate to an OS [`std::path::PathBuf`].
    #[must_use]
    pub fn resolve_path(&self) -> std::path::PathBuf {
        match self {
            Self::Direct(path) => path.to_path_buf(),
            Self::ExpandHome {
                lookup,
                encoded_tail,
            } => resolve_tilde_candidate(lookup, encoded_tail.as_ref()),
        }
    }
}

fn resolve_tilde_candidate(
    lookup: &DeferredHomeLookup,
    encoded_tail: Option<&EncodedImagePath>,
) -> std::path::PathBuf {
    let (expanded_home, account_home_missing) = match lookup {
        DeferredHomeLookup::CurrentAccount => {
            match crate::emacs_core::eval::data::file_name_expand::current_user_home_bytes() {
                Some(home) => (home, false),
                None => (b"~".to_vec(), true),
            }
        }
        DeferredHomeLookup::NamedUser(tilde_prefix) => (
            crate::emacs_core::eval::data::file_name_expand::expand_file_name_bytes_with_home(
                tilde_prefix,
                None,
                None,
                true,
            ),
            false,
        ),
    };
    let combined = match encoded_tail {
        Some(tail) if !tail.as_bytes().is_empty() => {
            let mut joined = expanded_home;
            if !joined.ends_with(b"/") && !tail.as_bytes().starts_with(b"/") {
                joined.push(b'/');
            }
            joined.extend_from_slice(tail.as_bytes());
            if account_home_missing {
                joined
            } else {
                crate::emacs_core::eval::data::file_name_expand::expand_file_name_bytes_with_home(
                    &joined, None, None, true,
                )
            }
        }
        _ => expanded_home,
    };
    let cleaned = if combined.len() > 2 && combined.starts_with(b"/:") {
        combined[2..].to_vec()
    } else {
        combined
    };
    EncodedImagePath::from_encoded_bytes(cleaned).to_path_buf()
}

/// Pre-encoded filesystem lookup plan for an image `:file`, constructed on the
/// evaluator thread after applying GNU `ENCODE_FILE` (`file-name-coding-system`)
/// with zero filesystem I/O and zero NSS lookups.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum EncodedImageFilePlan {
    /// Already absolute or `~/`-expanded against Lisp's `HOME`, stripped of
    /// any leading `/:` quote prefix, and encoded through `ENCODE_FILE`.
    Direct(EncodedImagePath),
    /// A `~user` (or `~/...` without a cached `HOME`) path that requires
    /// off-thread home-directory expansion combined with `encoded_tail`
    /// (already encoded through `ENCODE_FILE`).
    ExpandHome {
        lookup: DeferredHomeLookup,
        encoded_tail: Option<EncodedImagePath>,
    },
    /// A relative `:file` expanded lexically against each element of
    /// `[expand-file-name("images", data-directory), ...x-bitmap-file-path]`,
    /// stripped of leading `/:`, and encoded through `ENCODE_FILE`. The
    /// off-thread worker probes these candidates in order and returns the first
    /// readable non-directory file.
    SearchCandidates(Vec<EncodedImageCandidate>),
}

static_assertions::assert_impl_all!(EncodedImageFilePlan: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl EncodedImageFilePlan {
    /// Whether resolving this plan may touch the filesystem or NSS and must
    /// therefore run on the off-thread submission worker / header prober.
    #[must_use]
    pub fn needs_off_thread(&self) -> bool {
        !matches!(self, Self::Direct(_))
    }

    /// Resolve this plan to an OS [`std::path::PathBuf`].
    #[must_use]
    pub fn resolve(&self) -> Option<std::path::PathBuf> {
        match self {
            Self::Direct(path) => Some(path.to_path_buf()),
            Self::ExpandHome {
                lookup,
                encoded_tail,
            } => Some(resolve_tilde_candidate(lookup, encoded_tail.as_ref())),
            Self::SearchCandidates(candidates) => candidates
                .iter()
                .map(EncodedImageCandidate::resolve_path)
                .find(|path| path.is_file()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ImageDataSource {
    /// Encoded bytes with no authority to resolve external resources.
    Isolated(EncodedBytes),
    /// Encoded bytes whose relative resources may be resolved against the
    /// explicitly supplied GNU image `:base-uri`.
    WithBaseUri {
        data: EncodedBytes,
        base_uri: ImageBaseUri,
    },
}

static_assertions::assert_impl_all!(ImageDataSource: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

impl ImageDataSource {
    /// The encoded bytes, whichever authority they carry.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Isolated(data) => data,
            Self::WithBaseUri { data, .. } => data,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ImageResolveSource {
    File(ImageFileName),
    Data(ImageDataSource),
}

static_assertions::assert_impl_all!(ImageResolveSource: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ImageResolveRequest {
    /// Full Lisp-spec identity. Parsed fields below are the materialization
    /// recipe; they are intentionally not used as a substitute for the spec.
    pub spec: ImageSpecIdentity,
    pub source: ImageResolveSource,
    /// GNU's `compute_image_size` inputs. Resolved after decoding, once the
    /// native size is known.
    pub size: ImageSizeSpec,
    /// GNU `:rotation`, reduced to a quarter turn. Applied AFTER sizing.
    pub rotation: ImageRotation,
    /// Face-sensitive materialization colors. These are part of the cache key,
    /// as in GNU `search_image_cache`, even for intrinsically colored images.
    pub colors: ImageColorContext,
    /// Opened face font, used by SVG units/text and GNU image-cache identity.
    pub font: ImageFontContext,
    /// XPM `:color-symbols` alist (`((NAME . COLOR) ...)`), carried to the XPM
    /// decoder and included in cache identity so distinct symbol bindings for
    /// identical XPM `:data` (e.g. `gamegrid-colorize-glyph`) never collide.
    pub color_symbols: ImageColorSymbols,
    /// Active backend color-resolution policy and logical colors (e.g. Win32
    /// `Control Panel\Colors`), carried to the XPM decoder so named XPM table
    /// entries and `:color-symbols` resolve identically to GNU
    /// `defined_color_hook` (`src/image.c:6496, 6507`).
    #[serde(default = "neomacs_display_protocol::PlatformColorMap::empty_arc")]
    pub platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    /// Typed GNU `:mask` / `:heuristic-mask` postprocessing intent.
    pub mask: ImageMaskPolicy,
    /// Zero-based GNU `:index` selected from a multi-frame source.
    pub frame: ImageFrameIndex,
    /// Neomacs `:animation` policy: whether computed animation (SVG SMIL)
    /// may materialize. Distinct specs already differ in `spec` identity,
    /// so this field is a materialization recipe, not a second key.
    pub animation: ImageAnimationPolicy,
    pub realization: ResolvedImageRealization,
    /// The type and subject GNU's loaders word their diagnostics with.
    ///
    /// Derived from the same specification the rest of this request is, so it
    /// cannot disagree with it; it travels here rather than being recomputed
    /// at the failure site because only this side can print a `:data` image's
    /// specification the way GNU does. Excluded from cache-key equality and
    /// hashing because `:data` diagnostic text prints `:animate-*` bookkeeping
    /// that GNU `filter_image_spec` excludes from the cache key (#823).
    pub identity: ImageLoadIdentity,
    /// GNU `lookup_image` failed-load geometry (`src/image.c:3573-3583`,
    /// `src/dispextern.h:3295-3296`): explicit fixnum `:width`/`:height` or
    /// 30×30. Computed once when building this request so every consumer
    /// (`image-size`, `image_element_extent`, redisplay, hollow-box renderer)
    /// reads one authoritative failed geometry from [`FailedImage`].
    pub failed_extent: FailedImageExtent,
    /// Pre-encoded filesystem resolution plan for `:file` sources after running
    /// GNU `ENCODE_FILE` (`file-name-coding-system`) and capturing the dynamic
    /// image search path (`[data-directory/images, ...x-bitmap-file-path]`).
    /// Excluded from cache-key equality/hashing: GNU keys the image cache on
    /// the Lisp specification and source spelling.
    #[serde(default)]
    pub file_plan: Option<EncodedImageFilePlan>,
    /// Pre-encoded OS path for `:data` + `:base-uri` after running GNU
    /// `ENCODE_FILE` (`src/image.c:12012, 12031`). Excluded from cache-key
    /// equality/hashing.
    #[serde(default)]
    pub encoded_base_uri: Option<EncodedImagePath>,
}

impl PartialEq for ImageResolveRequest {
    fn eq(&self, other: &Self) -> bool {
        self.spec == other.spec
            && self.source == other.source
            && self.size == other.size
            && self.rotation == other.rotation
            && self.colors == other.colors
            && self.font == other.font
            && self.color_symbols == other.color_symbols
            && (std::sync::Arc::ptr_eq(&self.platform_colors, &other.platform_colors)
                || self.platform_colors == other.platform_colors)
            && self.mask == other.mask
            && self.frame == other.frame
            && self.animation == other.animation
            && self.realization == other.realization
            && self.failed_extent == other.failed_extent
    }
}

impl Eq for ImageResolveRequest {}

impl std::hash::Hash for ImageResolveRequest {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.spec.hash(state);
        self.source.hash(state);
        self.size.hash(state);
        self.rotation.hash(state);
        self.colors.hash(state);
        self.font.hash(state);
        self.color_symbols.hash(state);
        self.platform_colors.hash(state);
        self.mask.hash(state);
        self.frame.hash(state);
        self.animation.hash(state);
        self.realization.hash(state);
        self.failed_extent.hash(state);
    }
}

static_assertions::assert_impl_all!(ImageResolveRequest: Send, Sync, Clone, std::fmt::Debug, Eq, std::hash::Hash);

/// Cache operation requested by the Lisp image compatibility layer.
///
/// GNU gives `image-flush` and `clear-image-cache FILTER` different matching
/// rules: the former removes every face realization of one exact spec, while
/// the latter removes every image depending on a source. Encoding that choice
/// in the type prevents another source-only approximation at call sites.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ImageInvalidation {
    Spec {
        spec: ImageSpecIdentity,
    },
    Dependency(ImageResolveSource),
    All {
        /// Highest presentation ID issued by the evaluator when the clear ran.
        /// Frames at or below this fence belong to pre-clear redisplays and
        /// must not re-realize cleared chrome textures before the next redisplay.
        cleared_after_presentation: u64,
    },
}

/// Independent invalidation domain for decoder/compositor sequence state.
/// GNU keeps this cache separate from per-frame image textures.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ImageAnimationInvalidation {
    Source(ImageResolveSource),
    All,
}

/// Whether a catalog invalidation retired any logical image identities.
///
/// Redisplay invalidation belongs to the evaluator and must happen
/// synchronously when this says `Changed`; physical GPU retirement is a later
/// presentation-lifetime concern owned by the renderer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImageInvalidationResult {
    #[default]
    Unchanged,
    Changed,
}

impl ImageInvalidationResult {
    #[must_use]
    pub const fn changed(self) -> bool {
        matches!(self, Self::Changed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedImageMetadata {
    /// Logical layout size (GNU `img->width` / `img->height`, shared by
    /// redisplay, `window-text-pixel-size`, `image-size`, and
    /// `image-display-size`).
    pub layout: ImageLayoutExtent,
    /// GNU's decoded four-corner background guess (0x00RRGGBB).
    pub background: u32,
    /// GNU's decoded four-corner mask classification.
    pub background_transparent: bool,
    /// Distinguishes a GNU-compatible clipping mask from continuous alpha.
    pub mask: ImageMaskKind,
    /// Format metadata owned by the decoder, never renderer geometry.
    pub embedded: ImageEmbeddedMetadata,
}

impl ResolvedImageMetadata {
    /// Build metadata from resolved layout dimensions.
    #[must_use]
    pub const fn layout_is_image_pixels(
        width: u32,
        height: u32,
        background: u32,
        background_transparent: bool,
        mask: ImageMaskKind,
    ) -> Self {
        Self {
            layout: ImageLayoutExtent::new(width, height),
            background,
            background_transparent,
            mask,
            embedded: ImageEmbeddedMetadata::EMPTY,
        }
    }

    /// Build metadata from a resolved logical layout extent.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn from_layout(
        layout: ImageLayoutExtent,
        background: u32,
        background_transparent: bool,
        mask: ImageMaskKind,
    ) -> Self {
        Self {
            layout,
            background,
            background_transparent,
            mask,
            embedded: ImageEmbeddedMetadata::default(),
        }
    }

    /// Attach decoder-owned metadata without making plain-image constructors
    /// fabricate animation state.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn with_embedded(mut self, embedded: ImageEmbeddedMetadata) -> Self {
        self.embedded = embedded;
        self
    }
}

/// Decoded image whose intrinsic metadata is available for layout.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReadyImage {
    pub load: ImageLoadToken,
    pub metadata: ResolvedImageMetadata,
}

impl ReadyImage {
    #[must_use]
    pub const fn image_id(&self) -> ImageId {
        self.load.image()
    }
}

/// Stable renderer identity and layout slot for an image lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImagePlacement {
    image_id: ImageId,
    layout: ImageLayoutExtent,
}

impl ImagePlacement {
    #[must_use]
    pub const fn new(image_id: ImageId, layout: ImageLayoutExtent) -> Self {
        Self { image_id, layout }
    }

    #[must_use]
    pub const fn image_id(self) -> ImageId {
        self.image_id
    }

    #[must_use]
    pub const fn layout(self) -> ImageLayoutExtent {
        self.layout
    }

    #[must_use]
    pub const fn width(self) -> u32 {
        self.layout.width()
    }

    #[must_use]
    pub const fn height(self) -> u32 {
        self.layout.height()
    }

    /// The slot's logical layout extent as a pair.
    #[must_use]
    pub const fn dimensions(self) -> (u32, u32) {
        (self.width(), self.height())
    }
}

/// Geometry for an image that is still being decoded.
///
/// The layout is the best the implementation can know without pixels: an
/// encoded header when one can be read off-thread, otherwise the request's
/// pinned placeholder. It must agree with the layout the completed decode
/// reports — a pending slot that moves when the pixels land is worse than a
/// slot that stayed at the placeholder — so implementations resolve it through
/// the same sizing inputs the decoder will use, and must not block to get it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingImage {
    load: ImageLoadToken,
    placement: ImagePlacement,
    extent: PendingExtent,
}

/// Failed image state carrying GNU's authoritative failed-load geometry
/// (`src/image.c:3568-3583`), diagnostic, and any partial loader metadata
/// (such as multi-page TIFF `(count N)`, `src/image.c:9570-9580`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailedImage {
    load: ImageLoadToken,
    placement: ImagePlacement,
    failed_extent: FailedImageExtent,
    /// GNU's diagnostic for the failure.  It is a value with its own text
    /// rather than a message string, so a consumer cannot hold the failure
    /// without also holding what to say about it.
    pub error: ImageDiagnostic,
    /// Partial format metadata captured before load failure (e.g., multi-page
    /// TIFF `(count N)`). Empty (`nil` in Lisp) for all other formats.
    pub embedded: ImageEmbeddedMetadata,
}

impl PendingImage {
    /// A pending slot whose extent is the request's pinned placeholder, so a
    /// synchronous resolve is still owed.
    #[must_use]
    pub const fn new(load: ImageLoadToken, layout: ImageLayoutExtent) -> Self {
        Self::at_extent(load, layout, PendingExtent::Placeholder)
    }

    /// A pending slot whose extent is already the decoded or known one; only
    /// the upload remains, and no second walk is owed.
    #[must_use]
    pub const fn resolved(load: ImageLoadToken, layout: ImageLayoutExtent) -> Self {
        Self::at_extent(load, layout, PendingExtent::Resolved)
    }

    #[must_use]
    pub const fn at_extent(
        load: ImageLoadToken,
        layout: ImageLayoutExtent,
        extent: PendingExtent,
    ) -> Self {
        Self {
            load,
            placement: ImagePlacement::new(load.image(), layout),
            extent,
        }
    }

    #[must_use]
    pub const fn extent(&self) -> PendingExtent {
        self.extent
    }

    #[must_use]
    pub const fn load(&self) -> ImageLoadToken {
        self.load
    }

    #[must_use]
    pub const fn placement(&self) -> ImagePlacement {
        self.placement
    }

    #[must_use]
    pub fn failed(self, error: ImageDiagnostic) -> FailedImage {
        self.failed_with(
            error,
            FailedImageExtent::default(),
            ImageEmbeddedMetadata::EMPTY,
        )
    }

    #[must_use]
    pub fn failed_with(
        self,
        error: ImageDiagnostic,
        failed_extent: FailedImageExtent,
        embedded: ImageEmbeddedMetadata,
    ) -> FailedImage {
        FailedImage {
            load: self.load,
            placement: ImagePlacement::new(self.load.image(), failed_extent.placement_extent()),
            failed_extent,
            error,
            embedded,
        }
    }
}

impl FailedImage {
    #[must_use]
    pub const fn load(&self) -> ImageLoadToken {
        self.load
    }

    #[must_use]
    pub const fn placement(&self) -> ImagePlacement {
        self.placement
    }

    #[must_use]
    pub const fn failed_extent(&self) -> FailedImageExtent {
        self.failed_extent
    }
}

/// Result of a nonblocking image catalog lookup.
///
/// Pending images retain provisional placement geometry until decode finishes;
/// failed images carry GNU's failed-load geometry (explicit fixnum
/// `:width`/`:height` or 30×30).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ImageLookup {
    Ready(ReadyImage),
    Pending(PendingImage),
    Failed(FailedImage),
}

/// The two states of an image slot that is still not uploaded.
///
/// A load may be pending because its extent is still the request's pinned
/// placeholder (a synchronous resolve can size it), or because the decoded
/// extent is already known and only the GPU upload remains (a resolve would
/// return the same value and paying a second walk for it is pure cost).
/// Redisplay queues a retry only for [`Self::Placeholder`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PendingExtent {
    /// The slot holds the request's pinned placeholder.
    Placeholder,
    /// The slot already carries the decoded or otherwise known extent.
    Resolved,
}

/// A display lookup: terminal state, or a pending state plus the request a
/// caller may hand to a synchronous resolve.
///
/// The pair is one enum so `(Ready, Some(request))` cannot be constructed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayImageLookup {
    /// Ready, failed, or a pending slot whose extent is already real.
    Terminal(ImageLookup),
    /// The slot is a placeholder: the request is handed back so redisplay can
    /// size it before the row is kept.
    Retry {
        pending: PendingImage,
        request: ImageResolveRequest,
    },
}

/// Result of a synchronous image query (`image-size`, `image-mask-p`,
/// `image-metadata`, `neomacs-image-extent`).
///
/// Matches GNU `lookup_image` (`src/image.c:3568-3583`): a valid specification
/// whose load or decode fails (`LoadFailed`) carries GNU's failed geometry,
/// diagnostic, and any partial metadata; a synchronous wait deadline is its own
/// typed `TimedOut` arm rather than an untyped error string.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ImageSyncResolution {
    /// Decoded metadata is ready.
    Ready(ReadyImage),
    /// The specification is valid, but loading or decoding failed
    /// (`img->load_failed_p`). Callers return GNU's failed-image fallback and
    /// drain pending diagnostics to `*Messages*` without signalling.
    LoadFailed(FailedImage),
    /// Synchronous wait for the background CPU decoder exceeded its deadline.
    TimedOut { image_id: ImageId },
    /// This display host has no synchronous image decoder.
    Unsupported,
}

impl ImageLookup {
    /// Return the stable renderer identity and dimensions represented by this
    /// state. Ready images use decoded dimensions; pending and failed images
    /// retain their placeholder slot.
    #[must_use]
    pub const fn placement(&self) -> ImagePlacement {
        match self {
            Self::Ready(image) => ImagePlacement::new(image.image_id(), image.metadata.layout),
            Self::Pending(image) => image.placement(),
            Self::Failed(image) => image.placement(),
        }
    }

    #[must_use]
    pub const fn ready_metadata(&self) -> Option<&ResolvedImageMetadata> {
        match self {
            Self::Ready(image) => Some(&image.metadata),
            Self::Pending(_) | Self::Failed(_) => None,
        }
    }
}

pub use neovm_text::encoding::FileNameCodecSnapshot;

/// Plain-data snapshot of the evaluator's GNU `image_find_image_fd` / `ENCODE_FILE`
/// environment (`[data-directory/images, ...x-bitmap-file-path]`, `HOME`,
/// `default-directory`, and active `file-name-coding-system`).
///
/// Used by read-only redisplay walks (which do not hold `&mut Context`) so
/// image lookups initiated during layout still observe live `file-name-coding-system`,
/// `data-directory`, `x-bitmap-file-path`, and `process-environment` `HOME`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImagePathEnvironment {
    pub home_directory: Option<ImageFileName>,
    pub default_directory: ImageFileName,
    pub search_path: Vec<ImageFileName>,
    pub file_name_codec: neovm_text::encoding::FileNameCodecSnapshot,
}

static_assertions::assert_impl_all!(ImagePathEnvironment: Send, Sync, Clone, std::fmt::Debug, Eq);

/// Catalog seam used by redisplay to schedule or inspect image work.
pub trait ImageCatalog {
    /// Return the current state immediately. A cache miss schedules decoding
    /// and returns [`ImageLookup::Pending`]. Implementations must not wait for
    /// renderer queue capacity, metadata locks, file I/O, decode, or upload —
    /// including while resolving the pending layout, which is why header
    /// geometry arrives from a producer thread rather than from this call.
    ///
    /// `limit` is the frame's resolved `max-image-size`
    /// ([`ImageScaleEnvironment::size_limit`]). It is a parameter rather than a
    /// property of the request because it is *not* part of an image's identity:
    /// GNU leaves an already-loaded image alone when the frame is resized, so
    /// folding the bound into the key would re-decode every image on every
    /// resize step. It is a parameter rather than a defaulted property of the
    /// implementation so that a lookup cannot be written without stating the
    /// bound it loads under.
    fn lookup(&self, request: ImageResolveRequest, limit: ImageSizeLimit) -> ImageLookup;

    /// Synchronous metadata/geometry resolution for explicit Lisp layout
    /// measurement queries (`window-text-pixel-size`, `string-pixel-width`,
    /// `posn-at-point`, etc.) that embed `(image …)` inside `(space …)` specs.
    ///
    /// A redisplay walk stays on nonblocking [`Self::lookup`]. After that walk
    /// returns, redisplay calls this bounded resolve so the row is kept with
    /// the decoded size, matching GNU `lookup_image`, and polls quit between
    /// `timeout` slices. One method, one bound: there is no unbounded overload
    /// a caller could drift back to.
    fn resolve_sync(
        &self,
        _request: &ImageResolveRequest,
        _limit: ImageSizeLimit,
        _timeout: std::time::Duration,
    ) -> ImageSyncResolution {
        ImageSyncResolution::Unsupported
    }

    /// [`Self::lookup`] that hands the request back only when the result is
    /// still [`ImageLookup::Pending`]. The default may clone `request`. A
    /// catalog with a cache should move a terminal hit and clone only the
    /// pending path, so a ready image's `:data` is not copied on every row.
    fn lookup_for_display(
        &self,
        request: ImageResolveRequest,
        limit: ImageSizeLimit,
    ) -> DisplayImageLookup {
        match self.lookup(request.clone(), limit) {
            // Only a placeholder owes a resolve; a decoded-but-not-uploaded
            // slot already carries its real extent.
            ImageLookup::Pending(pending) if pending.extent() == PendingExtent::Placeholder => {
                DisplayImageLookup::Retry { pending, request }
            }
            other => DisplayImageLookup::Terminal(other),
        }
    }

    /// Apply one explicitly typed cache operation. The next matching lookup
    /// must allocate a fresh renderer identity and decode again. Hosts without
    /// an image cache may keep the default no-op.
    fn invalidate(&self, _target: ImageInvalidation) -> ImageInvalidationResult {
        ImageInvalidationResult::Unchanged
    }

    /// Retire decoder/compositor state without invalidating frame textures.
    fn invalidate_animation(&self, _target: ImageAnimationInvalidation) -> ImageInvalidationResult {
        ImageInvalidationResult::Unchanged
    }

    /// Renderer-published resident texture and decoded-sequence bytes for
    /// `image-cache-size`. Default 0 when the host does not track accounting.
    fn cached_size_bytes(&self) -> i64 {
        0
    }

    /// Take the failures this catalog has observed since the last call, as
    /// GNU's `image_error` would have worded them.
    ///
    /// A failure is recorded by [`Self::lookup`] itself, so no consumer of a
    /// failed lookup can consume its geometry and forget the reason. What
    /// remains is to *say* it: `Context::log_pending_image_diagnostics` is the
    /// one place that does, and it is called from the same pass that performed
    /// the lookups. Hosts without a catalog return nothing.
    ///
    /// The strings are GNU's C-level text; the caller applies
    /// `text-quoting-style` exactly as GNU's `vadd_to_log` does.
    fn take_pending_diagnostics(&self) -> Vec<String> {
        Vec::new()
    }

    /// Reconcile catalog lifecycle with renderer-published state before a
    /// media-generation rebuild: promote completed `Pending` entries and mark
    /// formerly ready images whose renderer residency disappeared as evicted.
    ///
    /// Redisplay `lookup` stays non-blocking (`try_lock`); this path may wait
    /// briefly for the shared renderer-state map.
    fn reconcile_renderer_state(&self, _event: ImageStateEvent) {}

    /// Whether `request` already has an active non-evicted entry (`Resident`,
    /// `Pending`, or `Failed`) in the catalog and therefore does not need a
    /// fresh materialization / GNU `ENCODE_FILE` pass (GNU `search_image_cache`).
    fn has_cached_entry(&self, _request: &ImageResolveRequest) -> bool {
        false
    }

    /// Update the live image search-path and `file-name-coding-system` snapshot
    /// used when a read-only layout lookup builds an [`EncodedImageFilePlan`]
    /// without `&mut Context`.
    fn sync_file_path_environment(&self, _env: ImagePathEnvironment) {}
}
