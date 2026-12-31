//! Display vocabulary shared below the evaluator (stage-4 W1 E2).
//!
//! These are pure ids/constants that both the display layer and the evaluator
//! name. They live in the lowest crate that can name them so that
//! `neovm-eval`'s Context fields and signatures need no display-crate type.

/// Opaque frame identifier.
///
/// Defined in `neovm-display-identity` so the display protocol carries the
/// same type in its snapshots without depending on the value layer.
pub use neovm_display_identity::{DisplayTerminalId, FrameId};

/// Keep frame and window numeric domains disjoint while both are represented
/// as Lisp integers.
pub const FRAME_ID_BASE: u64 = 1 << 32;

/// One evaluator-owned GUI resize request, unique within its frame's lifetime.
/// Native completions carry the frame identity separately; equal dimensions
/// do not make two resize requests interchangeable.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GuiResizeRequestId(std::num::NonZeroU64);

impl GuiResizeRequestId {
    pub const FIRST: Self = Self(std::num::NonZeroU64::MIN);

    pub const fn new(raw: u64) -> Option<Self> {
        match std::num::NonZeroU64::new(raw) {
            Some(raw) => Some(Self(raw)),
            None => None,
        }
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }

    /// Never wrap a frame's serial and reuse the identity of an older request.
    pub fn next(self) -> Self {
        Self(
            self.0
                .checked_add(1)
                .expect("GUI resize request IDs exhausted"),
        )
    }
}

/// Evaluator-owned correlation ID for one asynchronous xwidget script call.
///
/// The display host cannot allocate this ID: only the evaluator knows which
/// GC-rooted Lisp callback must receive the eventual result.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct XwidgetScriptRequestId(u64);

impl XwidgetScriptRequestId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

use crate::intern::{self, SymId, WellKnown, resolve_sym};
use crate::value::{Value, ValueKind, VecLikeType, eq_value};
use num_enum::{IntoPrimitive, TryFromPrimitive};
use strum::{EnumCount, EnumString, IntoStaticStr, VariantArray};

/// GNU's two frame-argument domains, as a closed set.
///
/// The frame decoders differ only in whether a dead frame is admitted, and --
/// like the window ones -- each fixes the predicate its rejection reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoStaticStr)]
pub enum FrameDomain {
    /// `decode_live_frame` / `CHECK_LIVE_FRAME`.
    #[strum(serialize = "frame-live-p")]
    Live,
    /// `decode_any_frame` / `CHECK_FRAME`: any frame object.
    #[strum(serialize = "framep")]
    Any,
}

impl FrameDomain {
    /// The symbol a rejection reports, derived from the variant.
    pub fn predicate(self) -> &'static str {
        self.into()
    }
}

/// GNU-compatible lifecycle state for a live frame.
///
/// GNU stores `visible` and `iconified` as separate bits, but only these three
/// public states are valid.  Keeping the sum type here prevents callers from
/// manufacturing the impossible `visible && iconified` combination and makes
/// every projection choose its intended semantics explicitly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FrameVisibility {
    #[default]
    Visible,
    Iconified,
    Invisible,
}

impl FrameVisibility {
    pub const fn is_visible(self) -> bool {
        matches!(self, Self::Visible)
    }

    pub const fn is_visible_or_iconified(self) -> bool {
        matches!(self, Self::Visible | Self::Iconified)
    }

    pub const fn is_invisible(self) -> bool {
        matches!(self, Self::Invisible)
    }

    pub fn from_lisp_value(value: Value) -> Self {
        if value.is_nil() {
            Self::Invisible
        } else if value == Value::symbol("icon") {
            Self::Iconified
        } else {
            Self::Visible
        }
    }

    pub fn lisp_value(self) -> Value {
        match self {
            Self::Visible => Value::T,
            Self::Iconified => Value::symbol("icon"),
            Self::Invisible => Value::NIL,
        }
    }
}

/// GNU's frame fullscreen/windowed state, as a closed set.
///
/// GNU's symbols are nil/`fullboth`/`fullscreen`/`fullwidth`/`fullheight`/
/// `maximized`; `Windowed` is the explicit nil request, not a missing value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum FrameFullscreen {
    /// Lisp nil explicitly requests restoration; it is not a missing request.
    #[strum(serialize = "nil")]
    Windowed,
    Fullboth,
    Fullscreen,
    Fullwidth,
    Fullheight,
    Maximized,
}

impl FrameFullscreen {
    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        if value.is_nil() {
            return Some(Self::Windowed);
        }
        value.as_bare_symbol_name()?.parse().ok()
    }

    pub fn name(self) -> &'static str {
        self.into()
    }
}

/// Whether a native outer-position observation should also dispatch GNU's
/// `(move-frame (FRAME))` special event (`move-frame-functions`).
///
/// On X11 (`src/xterm.c:21660-21684`), every `ConfigureNotify` that changes
/// `(left_pos, top_pos)` emits `MOVE_FRAME_EVENT`. On macOS NS
/// (`src/nsterm.m:8185-8213`, `8832-8839`), `updateFramePosition` and
/// `adjustEmacsFrameRect` always sync `left_pos`/`top_pos`, but only queue
/// `MOVE_FRAME_EVENT` when `emacs_event != NULL` (inside `[NSApp run]`), so
/// programmatic Lisp moves/maximizes/resizes update position without firing
/// `move-frame-functions`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowMoveNotify {
    /// Update frame position and dispatch `(move-frame (FRAME))` when changed.
    DispatchMoveFrame,
    /// Sync frame position only; do not dispatch `(move-frame (FRAME))`.
    PositionOnly,
}

/// Native OS iconification transition observed on a top-level GUI window.
///
/// Mirrors GNU Emacs 31.1 `ICONIFY_EVENT` (`src/w32term.c:5822-5828`,
/// `src/xterm.c:18797-18810`, `src/nsterm.m:8790-8804`) and `DEICONIFY_EVENT`
/// (`src/w32term.c:5835-5857,5885-5904`, `src/xterm.c:18786-18796`,
/// `src/nsterm.m:8758-8773`, `src/pgtkterm.c:5598-5606,5671-5677`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::IntoStaticStr)]
pub enum WindowIconifyTransition {
    /// The OS minimized / iconified the window (`ICONIFY_EVENT`).
    #[strum(serialize = "iconify-frame")]
    Iconified,
    /// The OS restored / deiconified the window (`DEICONIFY_EVENT`).
    #[strum(serialize = "make-frame-visible")]
    Deiconified,
}

impl WindowIconifyTransition {
    /// Lisp event head symbol per GNU `src/keyboard.c:6238-6244` and
    /// `src/keyboard.c:13358-13363`.
    pub fn lisp_event_symbol(self) -> &'static str {
        self.into()
    }

    /// Target [`FrameVisibility`] after applying this OS transition.
    pub const fn target_visibility(self) -> FrameVisibility {
        match self {
            Self::Iconified => FrameVisibility::Iconified,
            Self::Deiconified => FrameVisibility::Visible,
        }
    }
}

/// A frame's display output method, as GNU's `framep` vocabulary spells it.
///
/// This is the frame's INTERNAL output method: the backend installs it when
/// the frame is created, and GNU's `Fwindow_system` derives its answer from
/// it alone (src/frame.c:415-436). The Lisp `window-system` frame parameter
/// is not an input. `Neo` is this runtime's GUI backend identity.
#[derive(Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum WindowSystemKind {
    X,
    W32,
    Pc,
    Ns,
    Pgtk,
    Haiku,
    Android,
    Neo,
}

impl WindowSystemKind {
    /// Parse a display symbol name (`x`, `w32`, `neo`, ...).
    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    /// Parse a bare Lisp symbol value.
    pub fn from_symbol_value(value: &Value) -> Option<Self> {
        Self::from_symbol_name(value.as_bare_symbol_name()?)
    }

    /// The symbol name of this output method.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// Whether this runtime's GUI path serves the method.
    pub const fn is_neomacs_gui_compatible(self) -> bool {
        matches!(self, Self::Neo | Self::X)
    }

    /// GNU's selection-capable window systems.
    pub const fn supports_selections(self) -> bool {
        matches!(
            self,
            Self::X | Self::W32 | Self::Ns | Self::Pgtk | Self::Haiku | Self::Android | Self::Neo
        )
    }
}

/// Whether hidden frames participate in a frame-tree query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderFrameVisibility {
    VisibleOnly,
    IncludeInvisible,
}

impl RenderFrameVisibility {
    pub const fn includes_invisible(self) -> bool {
        matches!(self, Self::IncludeInvisible)
    }
}

/// A redisplay epoch stamp.
///
/// `NonZeroU32` makes the reserved value unrepresentable, so
/// `Option<ChangeStamp>` IS GNU's "0 or a stamp" in one word and the guard
/// cannot be dropped by accident.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChangeStamp(std::num::NonZeroU32);

impl ChangeStamp {
    /// The first epoch.
    pub const FIRST: Self = Self(std::num::NonZeroU32::new(1).unwrap());

    /// The next epoch, wrapping past zero exactly as GNU's guard does.
    #[must_use]
    pub fn next(self) -> Self {
        Self(std::num::NonZeroU32::new(self.0.get().wrapping_add(1)).unwrap_or(Self::FIRST.0))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitDirection {
    Horizontal, // side by side
    Vertical,   // stacked
}

/// Host-local reference to an exact selected font entity. Handles are never
/// reused during a host's lifetime; the host validates every lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontEntityHandle(std::num::NonZeroU32);

impl FontEntityHandle {
    pub fn new(value: u32) -> Option<Self> {
        std::num::NonZeroU32::new(value).map(Self)
    }

    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

/// One character's encoded font code and GNU `font->driver->text_extents`
/// metrics, as `font_fill_lglyph_metrics` stores them in a gstring glyph
/// (`src/font.c`).  Integer pixels, matching the LGLYPH slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlyphTextMetrics {
    pub code: u32,
    pub width: i64,
    pub lbearing: i64,
    pub rbearing: i64,
    pub ascent: i64,
    pub descent: i64,
}

/// The cached shaped-gstring key, mirroring GNU's `gstring_hash_table` key:
/// the full glyph-string header `[FONT-OBJECT C1 C2 ...]` under `equal`
/// (src/composite.c:640-669).  Keying on family/pixel alone would collide a
/// regular face with bold/italic of the same family and size, so the font
/// part carries the durable backend identity (`stable_key`: file, collection
/// face and variation coordinates), every Lisp-visible property pair in slot
/// order, and the computed metrics.
///
/// The driver's OTF capability payload is deliberately NOT part of the key.
/// It is a fresh Lisp object for every opened font object, so its identity
/// bits would split two realizations of the same font, and its structure is
/// derived entirely from the same file/face/variation that `stable_key`
/// already names.  Two font objects with the same `stable_key` therefore
/// shape identically, which is what GNU's cross-realization `equal` hit
/// provides for the frame's cached font object.
#[derive(Clone, Debug)]
pub struct GstringFontIdentity {
    pub stable_key: String,
    pub fields_fingerprint: Vec<u8>,
    pub metrics: [i64; 7],
    fingerprint_hash: u64,
}

impl PartialEq for GstringFontIdentity {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.fingerprint_hash == other.fingerprint_hash
            && self.metrics == other.metrics
            && self.stable_key == other.stable_key
            && self.fields_fingerprint == other.fields_fingerprint
    }
}

impl Eq for GstringFontIdentity {}

impl std::hash::Hash for GstringFontIdentity {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.fingerprint_hash.hash(state);
    }
}

impl GstringFontIdentity {
    /// Build the canonical gstring-cache font identity from an immutable
    /// [`FontObjectData`] payload, precomputing its 64-bit hash once so every
    /// cache probe hashes 8 bytes instead of the full property fingerprint.
    pub fn from_font_data(data: &crate::tagged::header::FontObjectData) -> Option<Self> {
        let fields = data.fields.as_slice();
        if fields.is_empty() {
            return None;
        }
        let mut fields_fingerprint = Vec::with_capacity(fields.len().saturating_mul(16).max(128));
        let mut index = 1;
        while index + 1 < fields.len() {
            encode_font_value_fingerprint(&mut fields_fingerprint, fields[index], 0)?;
            encode_font_value_fingerprint(&mut fields_fingerprint, fields[index + 1], 0)?;
            index += 2;
        }
        let metrics = [
            data.metrics.pixel_size,
            data.metrics.height,
            data.metrics.max_width,
            data.metrics.ascent,
            data.metrics.descent,
            data.metrics.space_width,
            data.metrics.average_width,
        ];
        let mut hasher = rustc_hash::FxHasher::default();
        std::hash::Hash::hash(&data.identity.stable_key, &mut hasher);
        std::hash::Hash::hash(&fields_fingerprint, &mut hasher);
        std::hash::Hash::hash(&metrics, &mut hasher);
        let fingerprint_hash = std::hash::Hasher::finish(&hasher);
        Some(Self {
            stable_key: data.identity.stable_key.clone(),
            fields_fingerprint,
            metrics,
            fingerprint_hash,
        })
    }
}

/// Shared, reference-counted [`GstringFontIdentity`] cached on each immutable
/// [`FontObjectData`].
///
/// Equality fast-paths on `Arc::ptr_eq` for repeated probes of the same opened
/// font object and falls back to full structural equality for distinct font
/// objects representing the same underlying realization (GNU cross-realization
/// `equal` cache hit).
#[derive(Clone, Debug)]
pub struct SharedGstringFontIdentity(std::sync::Arc<GstringFontIdentity>);

impl SharedGstringFontIdentity {
    #[inline]
    pub fn new(identity: GstringFontIdentity) -> Self {
        Self(std::sync::Arc::new(identity))
    }

    #[inline]
    pub fn as_identity(&self) -> &GstringFontIdentity {
        &self.0
    }
}

impl PartialEq for SharedGstringFontIdentity {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0) || *self.0 == *other.0
    }
}

impl Eq for SharedGstringFontIdentity {}

impl std::hash::Hash for SharedGstringFontIdentity {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// Inline-first character code sequence for a shaped-gstring cache key.
///
/// Almost all automatic compositions (combining clusters, emoji ZWJ sequences,
/// ligatures) are <= 8 characters, so storing up to 8 codes inline avoids a
/// heap allocation on every cache lookup while preserving unbounded length via
/// the `Heap` arm.
const GSTRING_CHARS_INLINE_CAP: usize = 8;

#[derive(Clone, Debug)]
pub enum GstringChars {
    Inline {
        len: u8,
        buf: [i64; GSTRING_CHARS_INLINE_CAP],
    },
    Heap(Box<[i64]>),
}

impl GstringChars {
    #[inline]
    pub fn from_u32_slice(codes: &[u32]) -> Self {
        if codes.len() <= GSTRING_CHARS_INLINE_CAP {
            let mut buf = [0i64; GSTRING_CHARS_INLINE_CAP];
            for (slot, &code) in buf.iter_mut().zip(codes.iter()) {
                *slot = i64::from(code);
            }
            Self::Inline {
                len: codes.len() as u8,
                buf,
            }
        } else {
            Self::Heap(codes.iter().map(|&code| i64::from(code)).collect())
        }
    }

    #[inline]
    pub fn from_header_slots(slots: &crate::tagged::header::LispValueSlice) -> Option<Self> {
        if slots.len() <= GSTRING_CHARS_INLINE_CAP {
            let mut buf = [0i64; GSTRING_CHARS_INLINE_CAP];
            for (slot, value) in buf.iter_mut().zip(slots.iter()) {
                *slot = value.as_int()?;
            }
            Some(Self::Inline {
                len: slots.len() as u8,
                buf,
            })
        } else {
            let chars = slots
                .iter()
                .map(|value| value.as_int())
                .collect::<Option<Box<[_]>>>()?;
            Some(Self::Heap(chars))
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[i64] {
        match self {
            Self::Inline { len, buf } => &buf[..usize::from(*len)],
            Self::Heap(chars) => chars,
        }
    }
}

impl PartialEq for GstringChars {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for GstringChars {}

impl std::hash::Hash for GstringChars {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

/// Header slot 0 identity in GNU `gstring_hash_table` (`src/composite.c:1945-1988`):
/// either an opened font object on graphical frames or a coding-system symbol
/// (such as `utf-8-unix`) on terminal/batch frames.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GstringHeaderKey {
    Font(SharedGstringFontIdentity),
    CodingSymbol(crate::intern::SymId),
}

/// The cache key for shaped gstrings: the header's font or terminal coding
/// identity plus the run's characters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GstringShapeCacheKey {
    pub header: GstringHeaderKey,
    pub chars: GstringChars,
}

#[inline]
fn gstring_header_key_from_value(head: Value) -> Option<GstringHeaderKey> {
    if let Some(data) = head.as_font_data() {
        return Some(GstringHeaderKey::Font(data.gstring_identity()?));
    }
    if let ValueKind::Symbol(sym_id) = head.kind() {
        return Some(GstringHeaderKey::CodingSymbol(sym_id));
    }
    None
}

/// Build the shaped-gstring cache key from a header slot-0 value (opened font
/// object or coding-system symbol) and character codes directly, without
/// allocating a Lisp header vector.
#[inline]
pub fn gstring_cache_key_from_header_and_codes(
    header_head: Value,
    codes: &[u32],
) -> Option<GstringShapeCacheKey> {
    let header = gstring_header_key_from_value(header_head)?;
    Some(GstringShapeCacheKey {
        header,
        chars: GstringChars::from_u32_slice(codes),
    })
}

/// Build the shaped-gstring cache key from an opened font object and character
/// codes directly, without allocating a Lisp header vector.
#[inline]
pub fn gstring_cache_key_from_font_and_codes(
    font: Value,
    codes: &[u32],
) -> Option<GstringShapeCacheKey> {
    gstring_cache_key_from_header_and_codes(font, codes)
}

/// Build the shaped-gstring cache key from a gstring header.  `None` when the
/// header does not name an opened font object or coding-system symbol, or
/// contains a font field this session cannot fingerprint faithfully; the caller
/// then must not use the cache rather than risk sharing a gstring across two
/// different faces.
pub fn gstring_cache_key_from_header(header: &Value) -> Option<GstringShapeCacheKey> {
    gstring_cache_key_from_header_slots(header.as_vector_data()?)
}

/// [`gstring_cache_key_from_header`] over an already-borrowed glyph-string
/// header slot slice, for callers that hold the header vector's elements.
pub fn gstring_cache_key_from_header_slots(
    slots: &crate::tagged::header::LispValueSlice,
) -> Option<GstringShapeCacheKey> {
    let header = gstring_header_key_from_value(slots.first()?)?;
    let chars = GstringChars::from_header_slots(&slots[1..])?;
    Some(GstringShapeCacheKey { header, chars })
}

/// Append an injective, allocation-free binary fingerprint of one font-object
/// slot.  Handles the simple Lisp shapes a font object's property list
/// carries, including nested lists and vectors; returns `None` for shapes it
/// cannot fingerprint faithfully so the cache is skipped rather than mis-keyed.
fn encode_font_value_fingerprint(out: &mut Vec<u8>, value: Value, depth: u8) -> Option<()> {
    const TAG_NIL: u8 = 0;
    const TAG_T: u8 = 1;
    const TAG_FIXNUM: u8 = 2;
    const TAG_FLOAT: u8 = 3;
    const TAG_SYMBOL: u8 = 4;
    const TAG_STRING: u8 = 5;
    const TAG_CONS: u8 = 6;
    const TAG_VECTOR: u8 = 7;
    const TAG_RECORD: u8 = 8;

    if depth > 6 {
        return None;
    }
    match value.kind() {
        ValueKind::Nil => out.push(TAG_NIL),
        ValueKind::T => out.push(TAG_T),
        ValueKind::Fixnum(number) => {
            out.push(TAG_FIXNUM);
            out.extend_from_slice(&number.to_le_bytes());
        }
        ValueKind::Float => {
            out.push(TAG_FLOAT);
            out.extend_from_slice(&value.as_number_f64()?.to_bits().to_le_bytes());
        }
        ValueKind::Symbol(_) => {
            let name = value.as_bare_symbol_name()?.as_bytes();
            let len = u32::try_from(name.len()).ok()?;
            out.push(TAG_SYMBOL);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(name);
        }
        ValueKind::String => {
            let bytes = value.as_lisp_string()?.as_bytes();
            let len = u32::try_from(bytes.len()).ok()?;
            out.push(TAG_STRING);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(bytes);
        }
        ValueKind::Cons => {
            out.push(TAG_CONS);
            encode_font_value_fingerprint(out, value.cons_car(), depth + 1)?;
            encode_font_value_fingerprint(out, value.cons_cdr(), depth + 1)?;
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            let items = value.as_vector_data()?;
            let len = u32::try_from(items.len()).ok()?;
            out.push(TAG_VECTOR);
            out.extend_from_slice(&len.to_le_bytes());
            for item in items {
                encode_font_value_fingerprint(out, item, depth + 1)?;
            }
        }
        ValueKind::Veclike(VecLikeType::Record) => {
            let items = value.as_record_data()?;
            let len = u32::try_from(items.len()).ok()?;
            out.push(TAG_RECORD);
            out.extend_from_slice(&len.to_le_bytes());
            for item in items {
                encode_font_value_fingerprint(out, item, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(())
}

// ---------------------------------------------------------------------------
// Face attribute vocabulary (stage-4 W1 E2)
// ---------------------------------------------------------------------------

#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    Hash,
    PartialEq,
    EnumString,
    IntoPrimitive,
    IntoStaticStr,
    TryFromPrimitive,
)]
#[repr(u8)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum LFaceAttr {
    Family = 1,
    Foundry,
    Width,
    Height,
    Weight,
    Slant,
    Underline,
    InverseVideo,
    Foreground,
    Background,
    Stipple,
    Overline,
    StrikeThrough,
    Box,
    Font,
    Inherit,
    Fontset,
    DistantForeground,
    Extend,
}

impl LFaceAttr {
    pub fn index(self) -> usize {
        usize::from(u8::from(self))
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub fn from_index(index: usize) -> Option<Self> {
        let index = u8::try_from(index).ok()?;
        Self::try_from(index).ok()
    }

    pub fn keyword(self) -> &'static str {
        self.into()
    }

    pub const fn is_discrete_boolean(self) -> bool {
        matches!(
            self,
            LFaceAttr::Underline
                | LFaceAttr::Overline
                | LFaceAttr::StrikeThrough
                | LFaceAttr::InverseVideo
                | LFaceAttr::Extend
        )
    }

    pub fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }
}

/// GNU Emacs Lisp face weight domain.
///
/// GNU keeps face weights as symbols in a fixed ordered table
/// (`src/font.c:weight_table`).  Display backends still need CSS-style
/// numeric weights, so use [`FontWeight::css_weight`] at renderer boundaries.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    EnumString,
    IntoStaticStr,
    serde::Serialize,
    serde::Deserialize,
)]
#[strum(ascii_case_insensitive)]
pub enum FontWeight {
    #[strum(to_string = "thin")]
    Thin,
    #[strum(to_string = "ultra-light")]
    UltraLight,
    #[strum(to_string = "ultralight")]
    Ultralight,
    #[strum(to_string = "extra-light")]
    ExtraLight,
    #[strum(to_string = "extralight")]
    Extralight,
    #[strum(to_string = "light")]
    Light,
    #[strum(to_string = "semi-light")]
    SemiLight,
    #[strum(to_string = "semilight")]
    Semilight,
    #[strum(to_string = "demilight")]
    Demilight,
    #[strum(to_string = "regular")]
    Regular,
    #[strum(to_string = "normal")]
    Normal,
    #[strum(to_string = "unspecified")]
    Unspecified,
    #[strum(to_string = "book")]
    Book,
    #[strum(to_string = "medium")]
    Medium,
    #[strum(to_string = "semi-bold")]
    SemiBold,
    #[strum(to_string = "semibold")]
    Semibold,
    #[strum(to_string = "demibold")]
    Demibold,
    #[strum(to_string = "demi-bold")]
    DemiBold,
    #[strum(to_string = "demi")]
    Demi,
    #[strum(to_string = "bold")]
    Bold,
    #[strum(to_string = "extra-bold")]
    ExtraBold,
    #[strum(to_string = "extrabold")]
    Extrabold,
    #[strum(to_string = "ultra-bold")]
    UltraBold,
    #[strum(to_string = "ultrabold")]
    Ultrabold,
    #[strum(to_string = "black")]
    Black,
    #[strum(to_string = "heavy")]
    Heavy,
    #[strum(to_string = "ultra-heavy")]
    UltraHeavy,
    #[strum(to_string = "ultraheavy")]
    Ultraheavy,
}

impl FontWeight {
    pub const THIN: Self = Self::Thin;
    pub const ULTRA_LIGHT: Self = Self::UltraLight;
    pub const NORMAL: Self = Self::Normal;
    pub const MEDIUM: Self = Self::Medium;
    pub const SEMI_BOLD: Self = Self::SemiBold;
    pub const BOLD: Self = Self::Bold;
    pub const EXTRA_BOLD: Self = Self::ExtraBold;
    pub const BLACK: Self = Self::Black;

    pub fn from_symbol(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_css_weight(weight: u16) -> Self {
        match weight {
            0..=150 => Self::Thin,
            151..=250 => Self::ExtraLight,
            251..=325 => Self::Light,
            326..=375 => Self::SemiLight,
            376..=450 => Self::Normal,
            451..=550 => Self::Medium,
            551..=650 => Self::SemiBold,
            651..=750 => Self::Bold,
            751..=850 => Self::ExtraBold,
            851..=925 => Self::Black,
            _ => Self::UltraHeavy,
        }
    }

    pub fn from_dump_code(code: u16) -> Self {
        // Preserve the legacy CSS-weight fallback for unrecognized alias codes.
        match FontWeightDumpCode::try_from(code) {
            Ok(code) => code.into(),
            Err(_) => Self::from_css_weight(code),
        }
    }

    pub fn dump_code(self) -> u16 {
        u16::from(FontWeightDumpCode::from(self))
    }

    pub fn gnu_numeric(self) -> u16 {
        match self {
            Self::Thin => 0,
            Self::UltraLight | Self::Ultralight | Self::ExtraLight | Self::Extralight => 40,
            Self::Light => 50,
            Self::SemiLight | Self::Semilight | Self::Demilight => 55,
            Self::Regular | Self::Normal | Self::Unspecified | Self::Book => 80,
            Self::Medium => 100,
            Self::SemiBold | Self::Semibold | Self::Demibold | Self::DemiBold | Self::Demi => 180,
            Self::Bold => 200,
            Self::ExtraBold | Self::Extrabold | Self::UltraBold | Self::Ultrabold => 205,
            Self::Black | Self::Heavy => 210,
            Self::UltraHeavy | Self::Ultraheavy => 250,
        }
    }

    pub fn css_weight(self) -> u16 {
        match self {
            Self::Thin => 100,
            Self::UltraLight | Self::Ultralight | Self::ExtraLight | Self::Extralight => 200,
            Self::Light => 300,
            Self::SemiLight | Self::Semilight | Self::Demilight => 350,
            Self::Regular | Self::Normal | Self::Unspecified | Self::Book => 400,
            Self::Medium => 500,
            Self::SemiBold | Self::Semibold | Self::Demibold | Self::DemiBold | Self::Demi => 600,
            Self::Bold => 700,
            Self::ExtraBold | Self::Extrabold | Self::UltraBold | Self::Ultrabold => 800,
            Self::Black | Self::Heavy => 900,
            Self::UltraHeavy | Self::Ultraheavy => 950,
        }
    }

    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    pub fn is_bold(self) -> bool {
        matches!(
            self,
            Self::SemiBold
                | Self::Semibold
                | Self::Demibold
                | Self::DemiBold
                | Self::Demi
                | Self::Bold
                | Self::ExtraBold
                | Self::Extrabold
                | Self::UltraBold
                | Self::Ultrabold
        )
    }
}

/// Font slant.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    EnumString,
    IntoStaticStr,
    IntoPrimitive,
    TryFromPrimitive,
)]
#[repr(u16)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum FontSlant {
    #[strum(to_string = "normal", serialize = "r", serialize = "unspecified")]
    Normal = 100,
    #[strum(to_string = "italic", serialize = "i", serialize = "ot")]
    Italic = 200,
    #[strum(to_string = "oblique", serialize = "o")]
    Oblique = 210,
    #[strum(to_string = "reverse-italic", serialize = "ri")]
    ReverseItalic = 10,
    #[strum(to_string = "reverse-oblique", serialize = "ro")]
    ReverseOblique = 0,
}

impl FontSlant {
    pub fn from_symbol(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    pub fn gnu_numeric(self) -> u16 {
        self.into()
    }

    pub fn from_gnu_numeric(value: u16) -> Option<Self> {
        Self::try_from(value).ok()
    }

    pub fn is_italic(&self) -> bool {
        matches!(self, Self::Italic | Self::Oblique)
    }
}

/// Font width (condensed, normal, expanded).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    EnumString,
    IntoStaticStr,
    IntoPrimitive,
    TryFromPrimitive,
)]
#[repr(u16)]
#[strum(serialize_all = "kebab-case", ascii_case_insensitive)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum FontWidth {
    #[strum(to_string = "ultra-condensed", serialize = "ultracondensed")]
    UltraCondensed = 50,
    #[strum(to_string = "extra-condensed", serialize = "extracondensed")]
    ExtraCondensed = 63,
    #[strum(
        to_string = "condensed",
        serialize = "compressed",
        serialize = "narrow"
    )]
    Condensed = 75,
    #[strum(
        to_string = "semi-condensed",
        serialize = "semicondensed",
        serialize = "demicondensed"
    )]
    SemiCondensed = 87,
    #[strum(
        to_string = "normal",
        serialize = "medium",
        serialize = "regular",
        serialize = "unspecified"
    )]
    Normal = 100,
    #[strum(
        to_string = "semi-expanded",
        serialize = "semiexpanded",
        serialize = "demiexpanded"
    )]
    SemiExpanded = 113,
    Expanded = 125,
    #[strum(to_string = "extra-expanded", serialize = "extraexpanded")]
    ExtraExpanded = 150,
    #[strum(
        to_string = "ultra-expanded",
        serialize = "ultraexpanded",
        serialize = "wide"
    )]
    UltraExpanded = 200,
}

impl FontWidth {
    pub fn from_symbol(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    pub fn gnu_numeric(self) -> u16 {
        self.into()
    }

    pub fn from_gnu_numeric(value: u16) -> Option<Self> {
        Self::try_from(value).ok()
    }
}

// Dump-code vocabulary for in-memory face weights (canonical image codes).

#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoPrimitive, TryFromPrimitive, strum::EnumIter)]
#[repr(u16)]
pub enum FontWeightDumpCode {
    Thin = 100,
    UltraLight = 101,
    Ultralight = 102,
    ExtraLight = 200,
    Extralight = 201,
    Light = 300,
    SemiLight = 350,
    Semilight = 351,
    Demilight = 352,
    Regular = 401,
    Normal = 400,
    Unspecified = 402,
    Book = 403,
    Medium = 500,
    SemiBold = 600,
    Semibold = 601,
    Demibold = 602,
    DemiBold = 603,
    Demi = 604,
    Bold = 700,
    ExtraBold = 800,
    Extrabold = 801,
    UltraBold = 802,
    Ultrabold = 803,
    Black = 900,
    Heavy = 901,
    UltraHeavy = 950,
    Ultraheavy = 951,
}

impl From<FontWeightDumpCode> for FontWeight {
    #[deny(clippy::wildcard_enum_match_arm)]
    fn from(code: FontWeightDumpCode) -> Self {
        match code {
            FontWeightDumpCode::Thin => Self::Thin,
            FontWeightDumpCode::UltraLight => Self::UltraLight,
            FontWeightDumpCode::Ultralight => Self::Ultralight,
            FontWeightDumpCode::ExtraLight => Self::ExtraLight,
            FontWeightDumpCode::Extralight => Self::Extralight,
            FontWeightDumpCode::Light => Self::Light,
            FontWeightDumpCode::SemiLight => Self::SemiLight,
            FontWeightDumpCode::Semilight => Self::Semilight,
            FontWeightDumpCode::Demilight => Self::Demilight,
            FontWeightDumpCode::Regular => Self::Regular,
            FontWeightDumpCode::Normal => Self::Normal,
            FontWeightDumpCode::Unspecified => Self::Unspecified,
            FontWeightDumpCode::Book => Self::Book,
            FontWeightDumpCode::Medium => Self::Medium,
            FontWeightDumpCode::SemiBold => Self::SemiBold,
            FontWeightDumpCode::Semibold => Self::Semibold,
            FontWeightDumpCode::Demibold => Self::Demibold,
            FontWeightDumpCode::DemiBold => Self::DemiBold,
            FontWeightDumpCode::Demi => Self::Demi,
            FontWeightDumpCode::Bold => Self::Bold,
            FontWeightDumpCode::ExtraBold => Self::ExtraBold,
            FontWeightDumpCode::Extrabold => Self::Extrabold,
            FontWeightDumpCode::UltraBold => Self::UltraBold,
            FontWeightDumpCode::Ultrabold => Self::Ultrabold,
            FontWeightDumpCode::Black => Self::Black,
            FontWeightDumpCode::Heavy => Self::Heavy,
            FontWeightDumpCode::UltraHeavy => Self::UltraHeavy,
            FontWeightDumpCode::Ultraheavy => Self::Ultraheavy,
        }
    }
}

impl From<FontWeight> for FontWeightDumpCode {
    #[deny(clippy::wildcard_enum_match_arm)]
    fn from(weight: FontWeight) -> Self {
        match weight {
            FontWeight::Thin => Self::Thin,
            FontWeight::UltraLight => Self::UltraLight,
            FontWeight::Ultralight => Self::Ultralight,
            FontWeight::ExtraLight => Self::ExtraLight,
            FontWeight::Extralight => Self::Extralight,
            FontWeight::Light => Self::Light,
            FontWeight::SemiLight => Self::SemiLight,
            FontWeight::Semilight => Self::Semilight,
            FontWeight::Demilight => Self::Demilight,
            FontWeight::Regular => Self::Regular,
            FontWeight::Normal => Self::Normal,
            FontWeight::Unspecified => Self::Unspecified,
            FontWeight::Book => Self::Book,
            FontWeight::Medium => Self::Medium,
            FontWeight::SemiBold => Self::SemiBold,
            FontWeight::Semibold => Self::Semibold,
            FontWeight::Demibold => Self::Demibold,
            FontWeight::DemiBold => Self::DemiBold,
            FontWeight::Demi => Self::Demi,
            FontWeight::Bold => Self::Bold,
            FontWeight::ExtraBold => Self::ExtraBold,
            FontWeight::Extrabold => Self::Extrabold,
            FontWeight::UltraBold => Self::UltraBold,
            FontWeight::Ultrabold => Self::Ultrabold,
            FontWeight::Black => Self::Black,
            FontWeight::Heavy => Self::Heavy,
            FontWeight::UltraHeavy => Self::UltraHeavy,
            FontWeight::Ultraheavy => Self::Ultraheavy,
        }
    }
}

/// GNU-shaped frame parameter keys that both display and the evaluator name.

/// Fixed Core query keys outside GNU's indexed frame-parameter handler table.
#[repr(u8)]
#[derive(Clone, Copy, Debug, EnumCount, IntoPrimitive, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "kebab-case")]
pub enum FrameQueryParam {
    Width,
    Height,
    WindowSystem,
    FontParameter,
    Fontsize,
    Tooltip,
    Display,
    MinWidth,
    MinHeight,
    #[strum(serialize = "neovm--frame-text-lines")]
    TextLines,
    #[strum(serialize = "neovm--frame-total-cols")]
    TotalCols,
    #[strum(serialize = "neovm--frame-total-lines")]
    TotalLines,
}

const _: [(); FrameQueryParam::COUNT] = [(); FrameQueryParam::VARIANTS.len()];

impl FrameQueryParam {
    /// The fixed DEFSYM identity this query key is spelled as.
    pub const fn well_known(self) -> WellKnown {
        match self {
            FrameQueryParam::Width => WellKnown::Width,
            FrameQueryParam::Height => WellKnown::Height,
            FrameQueryParam::WindowSystem => WellKnown::WindowSystem,
            FrameQueryParam::FontParameter => WellKnown::FontParameter,
            FrameQueryParam::Fontsize => WellKnown::Fontsize,
            FrameQueryParam::Tooltip => WellKnown::Tooltip,
            FrameQueryParam::Display => WellKnown::Display,
            FrameQueryParam::MinWidth => WellKnown::MinWidth,
            FrameQueryParam::MinHeight => WellKnown::MinHeight,
            FrameQueryParam::TextLines => WellKnown::NeovmFrameTextLines,
            FrameQueryParam::TotalCols => WellKnown::NeovmFrameTotalCols,
            FrameQueryParam::TotalLines => WellKnown::NeovmFrameTotalLines,
        }
    }
}

impl FrameQueryParam {
    /// Interned symbol this query key names in the frame parameter map.
    pub fn symbol_id(self) -> SymId {
        self.well_known().id()
    }

    /// Lisp-visible symbol value of this query key.
    pub fn symbol(self) -> Value {
        Value::from_sym_id(self.symbol_id())
    }
}

/// Neomacs-specific frame parameters outside GNU's indexed `frame_parms[]`
/// table. Resolved via fixed `WellKnown` `SymId`s with zero interning so
/// GNU's 54-entry `FrameParam` table stays exact.
#[repr(u8)]
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, EnumString, EnumCount, IntoStaticStr, VariantArray,
)]
#[strum(serialize_all = "kebab-case")]
pub enum NeomacsFrameParam {
    BackdropBlur,
    BackdropBlurRadius,
}

const _: [(); NeomacsFrameParam::COUNT] = [(); NeomacsFrameParam::VARIANTS.len()];

impl NeomacsFrameParam {
    /// The fixed DEFSYM identity this parameter is spelled as.
    pub const fn well_known(self) -> WellKnown {
        match self {
            Self::BackdropBlur => WellKnown::BackdropBlur,
            Self::BackdropBlurRadius => WellKnown::BackdropBlurRadius,
        }
    }

    pub fn symbol_id(self) -> SymId {
        self.well_known().id()
    }

    pub fn symbol(self) -> Value {
        Value::from_sym_id(self.symbol_id())
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn from_symbol_id(id: SymId) -> Option<Self> {
        if id == WellKnown::BackdropBlur.id() {
            Some(Self::BackdropBlur)
        } else if id == WellKnown::BackdropBlurRadius.id() {
            Some(Self::BackdropBlurRadius)
        } else {
            None
        }
    }
}

#[repr(u8)]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    EnumString,
    EnumCount,
    IntoStaticStr,
    IntoPrimitive,
    TryFromPrimitive,
)]
#[strum(serialize_all = "kebab-case")]
pub enum FrameParam {
    AutoRaise = 0,
    AutoLower,
    BackgroundColor,
    BorderColor,
    BorderWidth,
    CursorColor,
    CursorType,
    Font,
    ForegroundColor,
    IconName,
    IconType,
    ChildFrameBorderWidth,
    InternalBorderWidth,
    RightDividerWidth,
    BottomDividerWidth,
    MenuBarLines,
    MouseColor,
    Name,
    ScrollBarWidth,
    ScrollBarHeight,
    Title,
    Unsplittable,
    VerticalScrollBars,
    HorizontalScrollBars,
    Visibility,
    TabBarLines,
    ToolBarLines,
    ScrollBarForeground,
    ScrollBarBackground,
    ScreenGamma,
    LineSpacing,
    LeftFringe,
    RightFringe,
    WaitForWm,
    Fullscreen,
    FontBackend,
    Alpha,
    Sticky,
    ToolBarPosition,
    InhibitDoubleBuffering,
    Undecorated,
    ParentFrame,
    SkipTaskbar,
    NoFocusOnMap,
    NoAcceptFocus,
    ZGroup,
    OverrideRedirect,
    NoSpecialGlyphs,
    AlphaBackground,
    BordersRespectAlphaBackground,
    UseFrameSynchronization,
    Shaded,
    NsAppearance,
    NsTransparentTitlebar,
}

impl FrameParam {
    /// The fixed DEFSYM identity GNU's `frame_parms[]` entry is spelled as.
    pub const fn well_known(self) -> WellKnown {
        match self {
            FrameParam::AutoRaise => WellKnown::AutoRaise,
            FrameParam::AutoLower => WellKnown::AutoLower,
            FrameParam::BackgroundColor => WellKnown::BackgroundColor,
            FrameParam::BorderColor => WellKnown::BorderColor,
            FrameParam::BorderWidth => WellKnown::BorderWidth,
            FrameParam::CursorColor => WellKnown::CursorColor,
            FrameParam::CursorType => WellKnown::CursorType,
            FrameParam::Font => WellKnown::Font,
            FrameParam::ForegroundColor => WellKnown::ForegroundColor,
            FrameParam::IconName => WellKnown::IconName,
            FrameParam::IconType => WellKnown::IconType,
            FrameParam::ChildFrameBorderWidth => WellKnown::ChildFrameBorderWidth,
            FrameParam::InternalBorderWidth => WellKnown::InternalBorderWidth,
            FrameParam::RightDividerWidth => WellKnown::RightDividerWidth,
            FrameParam::BottomDividerWidth => WellKnown::BottomDividerWidth,
            FrameParam::MenuBarLines => WellKnown::MenuBarLines,
            FrameParam::MouseColor => WellKnown::MouseColor,
            FrameParam::Name => WellKnown::Name,
            FrameParam::ScrollBarWidth => WellKnown::ScrollBarWidth,
            FrameParam::ScrollBarHeight => WellKnown::ScrollBarHeight,
            FrameParam::Title => WellKnown::Title,
            FrameParam::Unsplittable => WellKnown::Unsplittable,
            FrameParam::VerticalScrollBars => WellKnown::VerticalScrollBars,
            FrameParam::HorizontalScrollBars => WellKnown::HorizontalScrollBars,
            FrameParam::Visibility => WellKnown::Visibility,
            FrameParam::TabBarLines => WellKnown::TabBarLines,
            FrameParam::ToolBarLines => WellKnown::ToolBarLines,
            FrameParam::ScrollBarForeground => WellKnown::ScrollBarForeground,
            FrameParam::ScrollBarBackground => WellKnown::ScrollBarBackground,
            FrameParam::ScreenGamma => WellKnown::ScreenGamma,
            FrameParam::LineSpacing => WellKnown::LineSpacing,
            FrameParam::LeftFringe => WellKnown::LeftFringe,
            FrameParam::RightFringe => WellKnown::RightFringe,
            FrameParam::WaitForWm => WellKnown::WaitForWm,
            FrameParam::Fullscreen => WellKnown::Fullscreen,
            FrameParam::FontBackend => WellKnown::FontBackend,
            FrameParam::Alpha => WellKnown::Alpha,
            FrameParam::Sticky => WellKnown::Sticky,
            FrameParam::ToolBarPosition => WellKnown::ToolBarPosition,
            FrameParam::InhibitDoubleBuffering => WellKnown::InhibitDoubleBuffering,
            FrameParam::Undecorated => WellKnown::Undecorated,
            FrameParam::ParentFrame => WellKnown::ParentFrame,
            FrameParam::SkipTaskbar => WellKnown::SkipTaskbar,
            FrameParam::NoFocusOnMap => WellKnown::NoFocusOnMap,
            FrameParam::NoAcceptFocus => WellKnown::NoAcceptFocus,
            FrameParam::ZGroup => WellKnown::ZGroup,
            FrameParam::OverrideRedirect => WellKnown::OverrideRedirect,
            FrameParam::NoSpecialGlyphs => WellKnown::NoSpecialGlyphs,
            FrameParam::AlphaBackground => WellKnown::AlphaBackground,
            FrameParam::BordersRespectAlphaBackground => WellKnown::BordersRespectAlphaBackground,
            FrameParam::UseFrameSynchronization => WellKnown::UseFrameSynchronization,
            FrameParam::Shaded => WellKnown::Shaded,
            FrameParam::NsAppearance => WellKnown::NsAppearance,
            FrameParam::NsTransparentTitlebar => WellKnown::NsTransparentTitlebar,
        }
    }

    pub fn gnu_index(self) -> usize {
        usize::from(u8::from(self))
    }

    pub fn from_gnu_index(index: usize) -> Option<Self> {
        let index = u8::try_from(index).ok()?;
        Self::try_from(index).ok()
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn symbol(self) -> Value {
        Value::from_sym_id(self.well_known().id())
    }

    pub fn from_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_symbol_id(symbol: SymId) -> Option<Self> {
        Self::from_name(resolve_sym(symbol))
    }
}

/// Every Lisp variable whose effective value is read by window layout.
///
/// This is deliberately a closed set. In-flight layout validation snapshots
/// the effective values by variant, so adding a new display-variable read to
/// layout requires extending this enum and cannot silently leave the
/// validation boundary incomplete.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::EnumCount,
    strum::VariantArray,
)]
#[repr(usize)]
#[strum(serialize_all = "kebab-case")]
pub enum WindowLayoutVariable {
    AutoCompositionFunction,
    AutoCompositionMode,
    BidiDisplayReordering,
    BidiInhibitBpa,
    BidiParagraphDirection,
    BidiParagraphSeparateRe,
    BidiParagraphStartRe,
    BufferDisplayTable,
    BufferInvisibilitySpec,
    CharPropertyAliasAlist,
    CompactBarMode,
    CompositionFunctionTable,
    CtlArrow,
    CursorInNonSelectedWindows,
    CursorType,
    DefaultTextProperties,
    DisplayFillColumnIndicator,
    DisplayFillColumnIndicatorCharacter,
    DisplayFillColumnIndicatorColumn,
    DisplayLineNumbers,
    DisplayLineNumbersCurrentAbsolute,
    DisplayLineNumbersMajorTick,
    DisplayLineNumbersMinorTick,
    DisplayLineNumbersOffset,
    DisplayLineNumbersWiden,
    DisplayLineNumbersWidth,
    FaceRemappingAlist,
    FillColumn,
    FontEncodingCharsetAlist,
    FringeCursorAlist,
    FringeIndicatorAlist,
    FringesOutsideMargins,
    GlyphlessCharDisplay,
    HeaderLineFormat,
    HeaderLineIndentWidth,
    HorizontalScrollBar,
    ImageScalingFactor,
    IndicateEmptyLines,
    IndicateBufferBoundaries,
    LargeHscrollThreshold,
    LeftFringeWidth,
    LeftMargin,
    LeftMarginWidth,
    LinePrefix,
    LineSpacing,
    MaxMiniWindowHeight,
    MaximumScrollMargin,
    MenuBarFinalItems,
    ModeLineFormat,
    NeomacsCursorEffect,
    NeomacsCursorFollowGlyph,
    NeomacsToolbarIconDirectory,
    NeomacsToolbarIconTheme,
    NeomacsVisualCursors,
    NobreakCharDisplay,
    OverlayArrowPosition,
    OverlayArrowString,
    OverlayArrowVariableList,
    OverlineMargin,
    RedisplayAdhocScrollInResizeMiniWindows,
    ResizeMiniWindows,
    RightFringeWidth,
    RightMarginWidth,
    ScrollBarHeight,
    ScrollBarWidth,
    ScrollConservatively,
    ScrollDownAggressively,
    ScrollMargin,
    ScrollMinibufferConservatively,
    ScrollStep,
    ScrollUpAggressively,
    SelectiveDisplay,
    SelectiveDisplayEllipses,
    ShowTrailingWhitespace,
    StandardDisplayTable,
    TabBarButtonMargin,
    TabBarButtonRelief,
    TabLineFormat,
    TabWidth,
    ToolBarMap,
    TruncateLines,
    TruncatePartialWidthWindows,
    VerticalScrollBar,
    WordWrap,
    WordWrapByCategory,
    WrapPrefix,
    XCursorForePixel,
    XStretchCursor,
}

impl WindowLayoutVariable {
    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn sym_id(self) -> SymId {
        use std::sync::OnceLock;
        use strum::VariantArray;

        static SYMBOLS: OnceLock<[SymId; <WindowLayoutVariable as strum::EnumCount>::COUNT]> =
            OnceLock::new();
        SYMBOLS.get_or_init(|| {
            let mut symbols =
                [intern::NIL_SYM_ID; <WindowLayoutVariable as strum::EnumCount>::COUNT];
            for variable in WindowLayoutVariable::VARIANTS {
                symbols[*variable as usize] = intern::intern(variable.name());
            }
            symbols
        })[self as usize]
    }

    /// Whether a write, dynamic bind/unwind, `kill-local-variable`,
    /// `makunbound`, or thread switch of this variable must invalidate
    /// cached display/layout state (`display_var_change_count`,
    /// `redisplay_generation`, and the symbol's `display_affecting` write-
    /// window bit).
    ///
    /// Single source of truth derived exhaustively from every
    /// [`WindowLayoutVariable`] that layout and display read. Adding a new
    /// layout-read variable forces an explicit classification here rather than
    /// letting cached layout queries silently serve stale rows.
    pub const fn invalidates_display_cache(self) -> bool {
        match self {
            // Attested GNU contract (`xdisp.c:17115-17127`, `:20557-20563`,
            // `:20920-20931`, `:18135`): bare `setq` or marker moves on
            // `overlay-arrow-string` / `overlay-arrow-position` keep retained
            // rows until `force-window-update`.
            Self::OverlayArrowPosition | Self::OverlayArrowString => false,
            // Pure scroll-step / scroll-margin knobs: GNU consults them only
            // when choosing where the *next* scroll lands, never invalidating
            // the layout of text currently on screen.
            Self::MaximumScrollMargin
            | Self::ScrollConservatively
            | Self::ScrollMargin
            | Self::ScrollMinibufferConservatively
            | Self::ScrollStep => false,
            // Every remaining variable read by layout/display/chrome/cursor
            // invalidates cached display rows on any binding transition.
            Self::AutoCompositionFunction
            | Self::AutoCompositionMode
            | Self::BidiDisplayReordering
            | Self::BidiInhibitBpa
            | Self::BidiParagraphDirection
            | Self::BidiParagraphSeparateRe
            | Self::BidiParagraphStartRe
            | Self::BufferDisplayTable
            | Self::BufferInvisibilitySpec
            | Self::CharPropertyAliasAlist
            | Self::CompactBarMode
            | Self::CompositionFunctionTable
            | Self::CtlArrow
            | Self::CursorInNonSelectedWindows
            | Self::CursorType
            | Self::DefaultTextProperties
            | Self::DisplayFillColumnIndicator
            | Self::DisplayFillColumnIndicatorCharacter
            | Self::DisplayFillColumnIndicatorColumn
            | Self::DisplayLineNumbers
            | Self::DisplayLineNumbersCurrentAbsolute
            | Self::DisplayLineNumbersMajorTick
            | Self::DisplayLineNumbersMinorTick
            | Self::DisplayLineNumbersOffset
            | Self::DisplayLineNumbersWiden
            | Self::DisplayLineNumbersWidth
            | Self::FaceRemappingAlist
            | Self::FillColumn
            | Self::FontEncodingCharsetAlist
            | Self::FringeCursorAlist
            | Self::FringeIndicatorAlist
            | Self::FringesOutsideMargins
            | Self::GlyphlessCharDisplay
            | Self::HeaderLineFormat
            | Self::HeaderLineIndentWidth
            | Self::HorizontalScrollBar
            | Self::ImageScalingFactor
            | Self::IndicateBufferBoundaries
            | Self::IndicateEmptyLines
            | Self::LargeHscrollThreshold
            | Self::LeftFringeWidth
            | Self::LeftMargin
            | Self::LeftMarginWidth
            | Self::LinePrefix
            | Self::LineSpacing
            | Self::MaxMiniWindowHeight
            | Self::MenuBarFinalItems
            | Self::ModeLineFormat
            | Self::NeomacsCursorEffect
            | Self::NeomacsCursorFollowGlyph
            | Self::NeomacsToolbarIconDirectory
            | Self::NeomacsToolbarIconTheme
            | Self::NeomacsVisualCursors
            | Self::NobreakCharDisplay
            | Self::OverlayArrowVariableList
            | Self::OverlineMargin
            | Self::RedisplayAdhocScrollInResizeMiniWindows
            | Self::ResizeMiniWindows
            | Self::RightFringeWidth
            | Self::RightMarginWidth
            | Self::ScrollBarHeight
            | Self::ScrollBarWidth
            | Self::ScrollDownAggressively
            | Self::ScrollUpAggressively
            | Self::SelectiveDisplay
            | Self::SelectiveDisplayEllipses
            | Self::ShowTrailingWhitespace
            | Self::StandardDisplayTable
            | Self::TabBarButtonMargin
            | Self::TabBarButtonRelief
            | Self::TabLineFormat
            | Self::TabWidth
            | Self::ToolBarMap
            | Self::TruncateLines
            | Self::TruncatePartialWidthWindows
            | Self::VerticalScrollBar
            | Self::WordWrap
            | Self::WordWrapByCategory
            | Self::WrapPrefix
            | Self::XCursorForePixel
            | Self::XStretchCursor => true,
        }
    }

    /// Iterate over every [`WindowLayoutVariable`] that invalidates display
    /// caches on change.
    pub fn display_invalidating_vars() -> impl Iterator<Item = Self> {
        use strum::VariantArray;

        Self::VARIANTS
            .iter()
            .copied()
            .filter(|var| var.invalidates_display_cache())
    }

    /// How this variable participates in per-buffer display-variable
    /// fingerprinting (`DisplayVarFingerprint`).
    ///
    /// Derived exhaustively over every [`WindowLayoutVariable`] so adding a
    /// new layout-read variable forces an explicit choice here.
    pub const fn body_fingerprint_mode(self) -> DisplayVarBodyFingerprintMode {
        match self {
            // Non-invalidating variables: GNU keeps retained rows across bare
            // `setq` / scroll-step changes (see `invalidates_display_cache`).
            Self::OverlayArrowPosition
            | Self::OverlayArrowString
            | Self::MaximumScrollMargin
            | Self::ScrollConservatively
            | Self::ScrollMargin
            | Self::ScrollMinibufferConservatively
            | Self::ScrollStep => DisplayVarBodyFingerprintMode::Excluded,
            // Frame-level chrome bar variables: never read by window body
            // layout (and `tool-bar-map` alone is ~1,500 cons nodes in `-Q`).
            // They remain covered by `invalidates_redisplay_on_let`.
            Self::CompactBarMode
            | Self::MenuBarFinalItems
            | Self::NeomacsToolbarIconDirectory
            | Self::NeomacsToolbarIconTheme
            | Self::TabBarButtonMargin
            | Self::TabBarButtonRelief
            | Self::ToolBarMap => DisplayVarBodyFingerprintMode::Excluded,
            // Chrome format variables: window body geometry depends only on
            // whether the bar is present (truthy vs nil). Their full format
            // trees often contain closures/lambdas and are tracked by
            // `chrome_dirty` + `invalidates_redisplay_on_let`.
            // Bidi bracket pairing and glyph-following cursor placement
            // also read boolean toggles.
            Self::HeaderLineFormat
            | Self::ModeLineFormat
            | Self::TabLineFormat
            | Self::BidiInhibitBpa
            | Self::NeomacsCursorFollowGlyph => DisplayVarBodyFingerprintMode::TruthyOnly,
            // `composition-function-table` (~414 entries, ~3,500+ nodes) and
            // `glyphless-char-display` (22 ranges / 425 char slots across ~20
            // sub-char-tables in `-Q`) are large char-tables. Hash their object
            // identity paired with the evaluator-thread char-table layout
            // revision (`current_char_table_layout_revision()`), catching
            // `setq`/`let` swaps as well as `set-char-table-range`/`aset`/
            // `set-char-table-parent`/`set-char-table-extra-slot` in O(1)
            // without spurious invalidation from lazy uniprop table reads.
            // Note: an in-place `aset` into an inner rule vector or string
            // stored inside a char-table slot (without mutating the char-table
            // slot itself) does not bump the char-table revision and is picked
            // up when the row is next re-laid out (GNU reads the live table on
            // redraw; `Faset` on a vector or string sets no redisplay flag,
            // `src/data.c:2635-2685`).
            Self::CompositionFunctionTable | Self::GlyphlessCharDisplay => {
                DisplayVarBodyFingerprintMode::CharTableIdentityAndTick
            }
            // All remaining body-affecting variables participate via bounded
            // structural hashing of their effective per-buffer value.
            Self::AutoCompositionFunction
            | Self::AutoCompositionMode
            | Self::BidiDisplayReordering
            | Self::BidiParagraphDirection
            | Self::BidiParagraphSeparateRe
            | Self::BidiParagraphStartRe
            | Self::BufferDisplayTable
            | Self::BufferInvisibilitySpec
            | Self::CharPropertyAliasAlist
            | Self::CtlArrow
            | Self::CursorInNonSelectedWindows
            | Self::CursorType
            | Self::DefaultTextProperties
            | Self::DisplayFillColumnIndicator
            | Self::DisplayFillColumnIndicatorCharacter
            | Self::DisplayFillColumnIndicatorColumn
            | Self::DisplayLineNumbers
            | Self::DisplayLineNumbersCurrentAbsolute
            | Self::DisplayLineNumbersMajorTick
            | Self::DisplayLineNumbersMinorTick
            | Self::DisplayLineNumbersOffset
            | Self::DisplayLineNumbersWiden
            | Self::DisplayLineNumbersWidth
            | Self::FaceRemappingAlist
            | Self::FillColumn
            | Self::FontEncodingCharsetAlist
            | Self::FringeCursorAlist
            | Self::FringeIndicatorAlist
            | Self::FringesOutsideMargins
            | Self::HeaderLineIndentWidth
            | Self::HorizontalScrollBar
            | Self::ImageScalingFactor
            | Self::IndicateBufferBoundaries
            | Self::IndicateEmptyLines
            | Self::LargeHscrollThreshold
            | Self::LeftFringeWidth
            | Self::LeftMargin
            | Self::LeftMarginWidth
            | Self::LinePrefix
            | Self::LineSpacing
            | Self::MaxMiniWindowHeight
            | Self::NeomacsCursorEffect
            | Self::NeomacsVisualCursors
            | Self::NobreakCharDisplay
            | Self::OverlayArrowVariableList
            | Self::OverlineMargin
            | Self::RedisplayAdhocScrollInResizeMiniWindows
            | Self::ResizeMiniWindows
            | Self::RightFringeWidth
            | Self::RightMarginWidth
            | Self::ScrollBarHeight
            | Self::ScrollBarWidth
            | Self::ScrollDownAggressively
            | Self::ScrollUpAggressively
            | Self::SelectiveDisplay
            | Self::SelectiveDisplayEllipses
            | Self::ShowTrailingWhitespace
            | Self::StandardDisplayTable
            | Self::TabWidth
            | Self::TruncateLines
            | Self::TruncatePartialWidthWindows
            | Self::VerticalScrollBar
            | Self::WordWrap
            | Self::WordWrapByCategory
            | Self::WrapPrefix
            | Self::XCursorForePixel
            | Self::XStretchCursor => DisplayVarBodyFingerprintMode::StructuralValue,
        }
    }

    /// Whether a dynamic `let` bind/unwind/thread-switch transition on this
    /// variable must still call `invalidate_redisplay()`.
    ///
    /// True only for display-invalidating variables whose full value is NOT
    /// covered by the per-buffer structural `DisplayVarFingerprint` (the three
    /// chrome format variables and the frame-level bar variables). Non-chrome
    /// body variables rely on `DisplayVarFingerprint` in `RedisplaySignature`
    /// and all layout caches, so transient `(let ((word-wrap t)) ...)` queries
    /// that restore their prior value before `(redisplay)` incur zero extra
    /// redisplay invalidation.
    pub const fn invalidates_redisplay_on_let(self) -> bool {
        if !self.invalidates_display_cache() {
            return false;
        }
        match self.body_fingerprint_mode() {
            DisplayVarBodyFingerprintMode::Excluded => true,
            DisplayVarBodyFingerprintMode::TruthyOnly => matches!(
                self,
                Self::HeaderLineFormat | Self::ModeLineFormat | Self::TabLineFormat
            ),
            DisplayVarBodyFingerprintMode::StructuralValue
            | DisplayVarBodyFingerprintMode::CharTableIdentityAndTick => false,
        }
    }

    /// Cached table of `(SymId, DisplayVarBodyFingerprintMode)` for every
    /// variable that participates in per-buffer `DisplayVarFingerprint`.
    pub fn body_fingerprint_entries() -> &'static [(SymId, DisplayVarBodyFingerprintMode)] {
        use std::sync::OnceLock;
        use strum::VariantArray;

        static ENTRIES: OnceLock<Box<[(SymId, DisplayVarBodyFingerprintMode)]>> = OnceLock::new();
        ENTRIES.get_or_init(|| {
            Self::VARIANTS
                .iter()
                .copied()
                .filter_map(|var| {
                    let mode = var.body_fingerprint_mode();
                    (mode != DisplayVarBodyFingerprintMode::Excluded)
                        .then_some((var.sym_id(), mode))
                })
                .collect::<Vec<_>>()
                .into_boxed_slice()
        })
    }
}

/// How a [`WindowLayoutVariable`] participates in per-buffer display-variable
/// fingerprinting (`DisplayVarFingerprint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayVarBodyFingerprintMode {
    /// Excluded from per-buffer body fingerprinting (non-invalidating knobs or
    /// frame-level chrome bars).
    Excluded,
    /// Only truthiness (`!value.is_nil()`) affects window body geometry.
    TruthyOnly,
    /// Bounded structural hash of the effective value in the buffer.
    StructuralValue,
    /// O(1) object identity plus the evaluator-thread char-table layout
    /// revision (`current_char_table_layout_revision()`), for large
    /// char-tables like `composition-function-table` whose entries contain
    /// closures/regexes.
    CharTableIdentityAndTick,
}

/// Live-window history state that GNU Emacs stores directly on `struct window`.
#[derive(Clone, Debug)]
pub struct WindowHistoryState {
    pub prev_buffers: Value,
    pub next_buffers: Value,
    pub use_time: i64,
}

impl Default for WindowHistoryState {
    fn default() -> Self {
        Self {
            prev_buffers: Value::NIL,
            next_buffers: Value::NIL,
            use_time: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourcePreloadWindowRetirementRefusal {
    LiveFramesRemain,
}

/// Which frames a snapshot request covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotTarget {
    /// The selected frame only.
    Selected,
    /// Every visible frame in bottom-to-top z order — the full composited
    /// screen, including child frames (posframe/corfu popups, tooltips).
    All,
    /// One specific frame (core `FrameId.0`).
    Frame(u64),
}

/// Serialization format of a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotFormat {
    /// Greppable logical text grid (`FrameDisplayState::render_text`).
    Text,
    /// Text plus per-row face runs with names and resolved hex colors.
    TextFaces,
    /// Full-fidelity JSON: serde on the real protocol structs.
    Json,
    /// Frame and window geometry without replay assets or glyph matrices.
    JsonGeometry,
    /// Live Lisp + last-presented render-thread display/cursor debug JSON
    /// (captured WITHOUT forcing a fresh redisplay).
    DisplayDebug,
}

/// One `neomacs--frame-snapshot` request, handed to the frontend hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotRequest {
    pub target: SnapshotTarget,
    pub format: SnapshotFormat,
}

// --- stage-4 W2/E5: display space geometry keys (TYPE-DOWN) ---

#[derive(
    Clone, Copy, Debug, Eq, PartialEq, strum::EnumString, strum::IntoStaticStr, strum::EnumCount,
)]
#[repr(usize)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum DisplaySpaceKey {
    Width,
    RelativeWidth,
    AlignTo,
    Height,
    RelativeHeight,
    Ascent,
}

impl DisplaySpaceKey {
    pub fn from_lisp_value(value: Value) -> Option<Self> {
        Self::from_keyword(value.as_bare_symbol_name()?)
    }

    pub fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    pub fn keyword(self) -> &'static str {
        self.into()
    }

    pub fn value(self) -> Value {
        Value::keyword(self.keyword())
    }
}

/// The internal meaning of GNU's numeric `invisible-p` result.
///
/// Lisp compatibility still exposes nil/t/2, but native consumers match this
/// enum so adding or changing an invisibility class is compiler-checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Invisibility {
    Visible,
    Hidden,
    HiddenWithEllipsis,
}

impl Invisibility {
    pub const fn hides_source(self) -> bool {
        !matches!(self, Self::Visible)
    }

    pub const fn shows_ellipsis(self) -> bool {
        matches!(self, Self::HiddenWithEllipsis)
    }

    pub fn into_lisp(self) -> Value {
        match self {
            Self::Visible => Value::NIL,
            Self::Hidden => Value::T,
            Self::HiddenWithEllipsis => Value::fixnum(2),
        }
    }
}

fn invisible_prop_member(propval: Value, list: Value) -> Invisibility {
    let mut tail = list;
    while tail.is_cons() {
        let element = tail.cons_car();
        if eq_value(&propval, &element) {
            return Invisibility::Hidden;
        }
        if element.is_cons() && eq_value(&propval, &element.cons_car()) {
            return if element.cons_cdr().is_nil() {
                Invisibility::Hidden
            } else {
                Invisibility::HiddenWithEllipsis
            };
        }
        tail = tail.cons_cdr();
    }
    Invisibility::Visible
}

fn invisible_prop(propval: Value, list: Value) -> Invisibility {
    let direct = invisible_prop_member(propval, list);
    if direct.hides_source() {
        return direct;
    }

    let mut proptail = propval;
    while proptail.is_cons() {
        let result = invisible_prop_member(proptail.cons_car(), list);
        if result.hides_source() {
            return result;
        }
        proptail = proptail.cons_cdr();
    }
    Invisibility::Visible
}

/// GNU `TEXT_PROP_MEANS_INVISIBLE`: classify a resolved `invisible` property
/// against the current buffer's `buffer-invisibility-spec`.
pub fn text_prop_means_invisible(prop: Value, invisibility_spec: Value) -> Invisibility {
    if invisibility_spec == Value::T {
        if prop.is_truthy() {
            Invisibility::Hidden
        } else {
            Invisibility::Visible
        }
    } else {
        invisible_prop(prop, invisibility_spec)
    }
}

/// Fixed slot indices of an opaque `font-spec` pseudovector, matching GNU
/// `enum font_property_index` (`src/font.h:114-164`, `FONT_SPEC_MAX = 13`).
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontSpecSlot {
    Type = 0,
    Foundry = 1,
    Family = 2,
    Adstyle = 3,
    Registry = 4,
    Weight = 5,
    Slant = 6,
    Width = 7,
    Size = 8,
    Dpi = 9,
    Spacing = 10,
    Avgwidth = 11,
    Extra = 12,
}

impl FontSpecSlot {
    /// Total number of slots in a `font-spec` pseudovector (`FONT_SPEC_MAX`).
    pub const COUNT: usize = 13;

    /// All 13 slots in GNU `font-spec` order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Type,
        Self::Foundry,
        Self::Family,
        Self::Adstyle,
        Self::Registry,
        Self::Weight,
        Self::Slant,
        Self::Width,
        Self::Size,
        Self::Dpi,
        Self::Spacing,
        Self::Avgwidth,
        Self::Extra,
    ];

    /// The 12 fixed property slots (`0..FONT_EXTRA_INDEX`).
    pub const FIXED_SLOTS: [Self; 12] = [
        Self::Type,
        Self::Foundry,
        Self::Family,
        Self::Adstyle,
        Self::Registry,
        Self::Weight,
        Self::Slant,
        Self::Width,
        Self::Size,
        Self::Dpi,
        Self::Spacing,
        Self::Avgwidth,
    ];

    /// Map a single-colon keyword (`:family`) or bare property name (`family`)
    /// to its fixed `FontSpecSlot` (`0..12`). Multi-colon keys (`::family`) and
    /// extra properties (`:name`, `:lang`, `:otf`, `:script`, custom symbols)
    /// return `None` and live in `Self::Extra`.
    pub fn from_keyword_name(name: &str) -> Option<Self> {
        match name.strip_prefix(':').unwrap_or(name) {
            "type" => Some(Self::Type),
            "foundry" => Some(Self::Foundry),
            "family" => Some(Self::Family),
            "adstyle" => Some(Self::Adstyle),
            "registry" => Some(Self::Registry),
            "weight" => Some(Self::Weight),
            "slant" => Some(Self::Slant),
            "width" => Some(Self::Width),
            "size" => Some(Self::Size),
            "dpi" => Some(Self::Dpi),
            "spacing" => Some(Self::Spacing),
            "avgwidth" => Some(Self::Avgwidth),
            _ => None,
        }
    }

    /// Keyword name without leading `:` for this slot.
    pub const fn keyword_name(self) -> &'static str {
        match self {
            Self::Type => "type",
            Self::Foundry => "foundry",
            Self::Family => "family",
            Self::Adstyle => "adstyle",
            Self::Registry => "registry",
            Self::Weight => "weight",
            Self::Slant => "slant",
            Self::Width => "width",
            Self::Size => "size",
            Self::Dpi => "dpi",
            Self::Spacing => "spacing",
            Self::Avgwidth => "avgwidth",
            Self::Extra => "extra",
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Fixed slot indices of a GNU `font-entity` pseudovector (`src/font.h`,
/// `FONT_ENTITY_MAX = 14`). Slots `0..13` mirror [`FontSpecSlot`]; slot `13`
/// (`FONT_OBJLIST_INDEX`) caches opened `font-object` instances for this entity.
#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontEntitySlot {
    Type = 0,
    Foundry = 1,
    Family = 2,
    Adstyle = 3,
    Registry = 4,
    Weight = 5,
    Slant = 6,
    Width = 7,
    Size = 8,
    Dpi = 9,
    Spacing = 10,
    Avgwidth = 11,
    Extra = 12,
    Objlist = 13,
}

impl FontEntitySlot {
    /// Total number of Lisp slots in a `font-entity` (`FONT_ENTITY_MAX`).
    pub const COUNT: usize = 14;

    /// Number of slots printed by GNU `print_vectorlike_unreadable`
    /// (`src/print.c:1944-1957`), which prints slots `0..12` and omits
    /// `FONT_EXTRA_INDEX` (12) and `FONT_OBJLIST_INDEX` (13).
    pub const PRINT_COUNT: usize = 12;

    /// Convert a [`FontSpecSlot`] (`0..=12`) to the matching `font-entity` slot.
    #[inline]
    pub const fn from_spec_slot(slot: FontSpecSlot) -> Self {
        match slot {
            FontSpecSlot::Type => Self::Type,
            FontSpecSlot::Foundry => Self::Foundry,
            FontSpecSlot::Family => Self::Family,
            FontSpecSlot::Adstyle => Self::Adstyle,
            FontSpecSlot::Registry => Self::Registry,
            FontSpecSlot::Weight => Self::Weight,
            FontSpecSlot::Slant => Self::Slant,
            FontSpecSlot::Width => Self::Width,
            FontSpecSlot::Size => Self::Size,
            FontSpecSlot::Dpi => Self::Dpi,
            FontSpecSlot::Spacing => Self::Spacing,
            FontSpecSlot::Avgwidth => Self::Avgwidth,
            FontSpecSlot::Extra => Self::Extra,
        }
    }

    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Font-type symbol spellings (GNU font-spec/font-entity/font-object).
pub const FONT_SPEC_TAG: &str = "font-spec";
pub const FONT_ENTITY_TAG: &str = "font-entity";
pub const FONT_OBJECT_TAG: &str = "font-object";

/// GNU `cl-type-of`'s font classification.
pub fn font_value_type_symbol(val: &Value) -> Option<&'static str> {
    if val.is_font_spec() {
        Some(FONT_SPEC_TAG)
    } else if val.is_font_entity() {
        Some(FONT_ENTITY_TAG)
    } else if val.is_font_object() {
        Some(FONT_OBJECT_TAG)
    } else {
        None
    }
}

/// Classification of a Lisp font property key under GNU `enum font_property_index`
/// (`src/font.h:114-142`) and `Ffont_get`/`Ffont_put`/`font_make_object` (`src/font.c`).
///
/// Single source of truth shared between `neovm-display` (`list-fonts`, `find-font`)
/// and `neovm-eval` (`open-font`) for which properties belong in `FONT_EXTRA_INDEX`
/// and propagate `font-spec -> font-entity -> font-object`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontPropertySlot {
    /// Fixed `FONT_SPEC_MAX` vector slot (`:type`, `:foundry`, `:family`,
    /// `:adstyle`, `:registry`, `:weight`, `:slant`, `:width`, `:size`,
    /// `:dpi`, `:spacing`, `:avgwidth`).
    SpecSlot,
    /// `FONT_EXTRA_INDEX` property (`:name`, `:otf`, `:lang`, `:script`,
    /// `:user-spec`, `:file`, `:full-name`, `:postscript-name`, `:antialias`,
    /// `:minspace`, `:destination`, and any custom keyword or plain symbol).
    Extra,
}

impl FontPropertySlot {
    pub fn classify(key: &Value) -> Self {
        let Some(id) = key.as_bare_keyword_id() else {
            return Self::Extra;
        };
        match resolve_sym(id) {
            ":type" | ":foundry" | ":family" | ":adstyle" | ":registry" | ":weight" | ":slant"
            | ":width" | ":size" | ":dpi" | ":spacing" | ":avgwidth" => Self::SpecSlot,
            _ => Self::Extra,
        }
    }

    pub const fn is_extra(self) -> bool {
        matches!(self, Self::Extra)
    }
}

// ---------------------------------------------------------------------------
// Image type vocabulary (stage-4 K2 display boot: values shared with the
// evaluator bootstrap, which must not name the display image module).
// ---------------------------------------------------------------------------
/// GNU image types available in this build.
///
/// GNU keeps these in `image_types[]` in `src/image.c`; optional entries are
/// present only when their backing decoder is built.  Neomacs currently ships
/// the portable decoder set below and deliberately leaves optional GNU entries
/// such as `postscript`, `imagemagick`, and `native-image` unavailable until
/// their loaders are implemented.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ImageType {
    /// Decoded by ImageIO, as GNU's NS build does through `NSImage`.
    #[cfg(target_os = "macos")]
    Heic,
    Svg,
    Webp,
    Png,
    Gif,
    Tiff,
    Jpeg,
    Xpm,
    Xbm,
    Pbm,
}

impl ImageType {
    const AVAILABLE_IN_GNU_LIST_ORDER: &[Self] = &[
        #[cfg(target_os = "macos")]
        Self::Heic,
        Self::Svg,
        Self::Webp,
        Self::Png,
        Self::Gif,
        Self::Tiff,
        Self::Jpeg,
        Self::Xpm,
        Self::Xbm,
        Self::Pbm,
    ];

    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_file_extension(extension: &str) -> Option<Self> {
        ImageFilenameType::from_file_extension(extension)?.available_type()
    }

    pub fn from_file_name(path: &str) -> Option<Self> {
        ImageFilenameType::from_file_name(path)?.available_type()
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn value(self) -> Value {
        Value::symbol(self.name())
    }
}

/// Image types recognized by GNU filename inference.
///
/// GNU `lisp/image.el:image-type-file-name-regexps` has a wider domain than
/// `image-type-available-p`: unavailable loaders such as `bmp`, `postscript`,
/// and, except on macOS, `heic` can still be inferred from file names for
/// diagnostics and later availability checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum ImageFilenameType {
    Png,
    Gif,
    Jpeg,
    Webp,
    Bmp,
    Xpm,
    Pbm,
    Xbm,
    Postscript,
    Tiff,
    Svg,
    Heic,
}

impl ImageFilenameType {
    pub fn from_file_extension(extension: &str) -> Option<Self> {
        let extension = extension
            .strip_prefix('.')
            .unwrap_or(extension)
            .to_ascii_lowercase();
        match extension.as_str() {
            "jpg" => Some(Self::Jpeg),
            "tif" => Some(Self::Tiff),
            "svgz" => Some(Self::Svg),
            "ps" => Some(Self::Postscript),
            "heics" | "heif" | "heifs" => Some(Self::Heic),
            name => name.parse().ok(),
        }
    }

    pub fn from_file_name(path: &str) -> Option<Self> {
        Self::from_file_extension(path.rsplit('.').next()?)
    }

    pub fn name(self) -> &'static str {
        self.into()
    }

    pub(crate) fn available_type(self) -> Option<ImageType> {
        ImageType::from_symbol_name(self.name())
    }
}

/// GNU `syms_of_image` initial value of `image-types` for the decoders this
/// build ships, in GNU list order.
pub fn supported_image_types_value() -> Value {
    Value::list(
        ImageType::AVAILABLE_IN_GNU_LIST_ORDER
            .iter()
            .copied()
            .map(|image_type| Value::symbol(image_type.name()))
            .collect(),
    )
}

/// GNU `decode_env_path (NULL, defalt, false)` restricted to the
/// no-environment-variable case `syms_of_image` uses.
/// GNU's `decode_env_path (NULL, defalt, false)` (`src/emacs.c:3262-3300`),
/// restricted to the no-environment-variable case `syms_of_image` uses.
///
/// With `evarname == 0` nothing is read from the environment, so the whole
/// function is "split `defalt` on `SEPCHAR` and turn each element into a
/// string, substituting `.` for an empty one" -- the `empty` argument is false
/// at this call site, which is what selects `.` rather than nil.
pub fn decode_env_path_default(defalt: &str) -> Value {
    Value::list(
        defalt
            .split(':')
            .map(|element| Value::string(if element.is_empty() { "." } else { element }))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Font style tables (GNU `syms_of_font` C defaults; the evaluator seeds
// them without naming the display font module).
// ---------------------------------------------------------------------------
pub const FONT_WEIGHT_STYLE_TABLE: &[(i64, &[&str])] = &[
    (0, &["thin"]),
    (
        40,
        &["ultra-light", "ultralight", "extra-light", "extralight"],
    ),
    (50, &["light"]),
    (55, &["semi-light", "semilight", "demilight"]),
    (80, &["regular", "normal", "unspecified", "book"]),
    (100, &["medium"]),
    (
        180,
        &["semi-bold", "semibold", "demibold", "demi-bold", "demi"],
    ),
    (200, &["bold"]),
    (205, &["extra-bold", "extrabold", "ultra-bold", "ultrabold"]),
    (210, &["black", "heavy"]),
    (250, &["ultra-heavy", "ultraheavy"]),
];

pub const FONT_SLANT_STYLE_TABLE: &[(i64, &[&str])] = &[
    (0, &["reverse-oblique", "ro"]),
    (10, &["reverse-italic", "ri"]),
    (100, &["normal", "r", "unspecified"]),
    (200, &["italic", "i", "ot"]),
    (210, &["oblique", "o"]),
];

pub const FONT_WIDTH_STYLE_TABLE: &[(i64, &[&str])] = &[
    (50, &["ultra-condensed", "ultracondensed"]),
    (63, &["extra-condensed", "extracondensed"]),
    (75, &["condensed", "compressed", "narrow"]),
    (87, &["semi-condensed", "semicondensed", "demicondensed"]),
    (100, &["normal", "medium", "regular", "unspecified"]),
    (113, &["semi-expanded", "semiexpanded", "demiexpanded"]),
    (125, &["expanded"]),
    (150, &["extra-expanded", "extraexpanded"]),
    (200, &["ultra-expanded", "ultraexpanded", "wide"]),
];

pub fn font_style_table(entries: &[(i64, &'static [&'static str])]) -> Value {
    Value::vector(
        entries
            .iter()
            .map(|(numeric, names)| {
                let mut row = Vec::with_capacity(names.len() + 1);
                row.push(Value::fixnum(*numeric));
                row.extend(names.iter().map(|name| Value::symbol(*name)));
                Value::vector(row)
            })
            .collect(),
    )
}

/// Native OS window-manager decoration insets (in logical Emacs pixels)
/// between a top-level frame's outer window rectangle (`left_pos`, `top_pos`)
/// and its content rectangle (`width`, `height`).
///
/// Mirrors GNU's `left_off` / `top_off` / `right_off` / `bottom_off` in
/// `Fx_frame_geometry` (`src/xfns.c:6788-6847`) and `FRAME_NS_TITLEBAR_HEIGHT`
/// in `Fns_frame_geometry` (`src/nsfns.m:3560-3614`). On decorated macOS
/// frames with an overlay title bar, `top` is the native NSWindow title-bar
/// height (e.g. 32 px) and `left == right == bottom == 0`; undecorated,
/// fullscreen, child, and TTY frames use all zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct NativeFrameInsets {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
    /// Height of an external native toolbar inside `top` (e.g., macOS
    /// `NSToolbar` reported by AppKit alongside the overlay title bar, matching
    /// GNU `FRAME_TOOLBAR_HEIGHT (f)` in `src/nsterm.h:1071-1078`). Always `0`
    /// on Linux, Windows, child frames, and frames without a visible native
    /// external toolbar.
    pub tool_bar_height: u32,
}

impl NativeFrameInsets {
    pub const ZERO: Self = Self {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
        tool_bar_height: 0,
    };

    pub const fn new(left: u32, top: u32, right: u32, bottom: u32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
            tool_bar_height: 0,
        }
    }

    pub const fn with_tool_bar_height(mut self, tool_bar_height: u32) -> Self {
        self.tool_bar_height = tool_bar_height;
        self
    }

    pub const fn is_zero(self) -> bool {
        self.left == 0
            && self.top == 0
            && self.right == 0
            && self.bottom == 0
            && self.tool_bar_height == 0
    }

    pub const fn horizontal(self) -> u32 {
        self.left.saturating_add(self.right)
    }

    pub const fn vertical(self) -> u32 {
        self.top.saturating_add(self.bottom)
    }

    /// External native toolbar height embedded inside `top` (`0` when absent).
    pub const fn tool_bar_height(self) -> u32 {
        let max_top = self.top.saturating_sub(self.bottom);
        if self.tool_bar_height <= max_top {
            self.tool_bar_height
        } else {
            max_top
        }
    }

    /// Title-bar height (`top_off - bottom_off - tool_bar_height`), matching
    /// GNU `src/xfns.c:6940-6942` and `src/nsfns.m:3602-3603`.
    pub const fn title_bar_height(self) -> u32 {
        self.top
            .saturating_sub(self.bottom)
            .saturating_sub(self.tool_bar_height())
    }

    /// External border `(horizontal, vertical)` width, matching GNU
    /// `src/xfns.c:6935-6937` and `src/nsfns.m:3598-3601`.
    pub const fn external_border_size(self) -> (u32, u32) {
        (self.right, self.bottom)
    }
}

/// GNU's `truncate-partial-width-windows` decision for a window that is not
/// the full frame width.
///
/// Inputs are the window's and the frame root window's total widths in
/// columns, plus the buffer-local-or-global variable value. GNU spells the
/// full-width test `WINDOW_FULL_WIDTH_P` (`src/window.h:701-704`: pixel width
/// equals the root window's) and applies it in the display iterator
/// (`src/xdisp.c:3413-3426`) and in `scan_for_column`
/// (`src/indent.c:629-643`). Keeping it here lets the display layer and the
/// edit host share one rule instead of two spellings.
///
/// An integer value truncates a window narrower than that many columns; any
/// other non-nil value truncates every partial-width window; nil or an
/// unbound value truncates none.
pub fn partial_width_truncates(
    window_cols: i64,
    root_cols: i64,
    truncate_partial_width: Option<crate::value::Value>,
) -> bool {
    if window_cols >= root_cols {
        return false;
    }
    match truncate_partial_width {
        Some(value) if value.is_fixnum() => window_cols < value.as_fixnum().unwrap_or(0),
        Some(value) => !value.is_nil(),
        None => false,
    }
}
