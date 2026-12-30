//! GNU Emacs `font.c` surface: font builtins for the Elisp interpreter.
//!
//! - `fontp`, `font-spec`, `font-get`, `font-put`, `list-fonts`, `find-font`,
//!   `clear-font-cache`, `font-family-list`, `font-xlfd-name`, `font-at`,
//!   `font-info`, `query-font`, `font-shape-gstring`, `font-get-glyphs`,
//!   `font-has-char-p`, `font-match-p`, `font-variation-glyphs`,
//!   `internal-char-font`
//!
//! The xfaces.c builtin surface (internal-*-lisp-face*, colors, face-id,
//! face-font) lives in `super::xfaces`.

mod font_backend;
mod subrs;
mod system_fonts;
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
pub(crate) use font_backend::set_frame_font_backend;
pub use font_backend::{FontBackendPlan, font_driver_port};
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) use subrs::SUBRS;
#[doc(hidden)]
pub use subrs::register_subrs;
#[doc(hidden)]
pub use system_fonts::{builtin_font_get_system_font, builtin_font_get_system_normal_font};

use crate::window::DisplayFrameExt;
use neovm_value::error::LispCondition;
pub(crate) use neovm_value::error::{
    expect_args, expect_args_range, expect_max_args, expect_min_args,
};
use std::sync::{Arc, OnceLock, RwLock};

use num_enum::{IntoPrimitive, TryFromPrimitive};
use strum::EnumString;

use super::xfaces::{
    FrameFaceInitial, FrameFaceView, derived_face_attrs_from_font_value,
    ensure_frame_lisp_face_vector, lookup_frame_lisp_face_vector,
    realize_default_lisp_face_for_frame, runtime_face_from_lisp_face_vector,
    set_lisp_face_vector_attr,
};
use neovm_value::error::{EvalResult, Flow, signal};

use super::display_host::{
    FontOpeningSize, FrameFontRequest, FrameFontSize, NonPositivePixelSize, PositiveFontScalar,
};
use crate::emacs_core::xfaces::realization::XfacesRealizationContextExt;
use crate::face::realization::FrameFaceRealizationCacheExt;
use crate::face::{
    Face as RuntimeFace, FaceHeight, FaceRemapping, FontSlant, FontWeight, FontWidth, LFaceAttr,
};
use crate::window::{FRAME_ID_BASE, FrameId, FrameManager, FrameParam, WindowId};
use neomacs_display_protocol::font::ResolvedFontIdentity;
use neovm_edit::buffer::{Buffer, CharPos0, EmacsBytePos, LispCharPos1};
use neovm_value::display_vocab::{
    FONT_SLANT_STYLE_TABLE, FONT_WEIGHT_STYLE_TABLE, FONT_WIDTH_STYLE_TABLE,
};
use neovm_value::heap_types::{LispString, LispStringStorageKind};
use neovm_value::intern::SymId;
use neovm_value::intern::{intern, resolve_sym};
use neovm_value::tagged::header::{FontObjectData, FontObjectMetrics};
use neovm_value::value::*;

type AlternativeFontFamilyAlist = Vec<(SymId, Vec<SymId>)>;
type AlternativeFontRegistryAlist = Vec<(FontNameSpelling, Vec<FontNameSpelling>)>;

/// A font name's spelling, independent of Lisp text properties and heap roots.
/// Private fields keep cached names from acquiring GC-managed payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FontNameSpelling {
    bytes: Vec<u8>,
    storage_kind: LispStringStorageKind,
}

static_assertions::assert_impl_all!(FontNameSpelling: Send, Sync, Clone, std::fmt::Debug);
static_assertions::assert_impl_all!(AlternativeFontRegistryAlist: Send, Sync);

impl FontNameSpelling {
    pub(super) fn from_utf8(name: &str) -> Self {
        Self {
            bytes: name.as_bytes().to_vec(),
            storage_kind: LispStringStorageKind::Multibyte,
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Reconstruct a property-free string on the requesting mutator.
    pub(crate) fn to_lisp_string(&self) -> LispString {
        match self.storage_kind {
            LispStringStorageKind::Multibyte => LispString::from_emacs_bytes(self.bytes.clone()),
            LispStringStorageKind::Unibyte => LispString::from_unibyte(self.bytes.clone()),
        }
    }
}

impl From<&LispString> for FontNameSpelling {
    fn from(name: &LispString) -> Self {
        Self {
            bytes: name.as_bytes().to_vec(),
            storage_kind: name.storage_kind(),
        }
    }
}

impl std::hash::Hash for FontNameSpelling {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.bytes, state);
        state.write_u8(match self.storage_kind {
            LispStringStorageKind::Unibyte => 0,
            LispStringStorageKind::Multibyte => 1,
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoPrimitive, TryFromPrimitive)]
#[repr(i32)]
enum FontSpacing {
    #[strum(serialize = "p", serialize = "P")]
    Proportional = 0,
    #[strum(serialize = "d", serialize = "D")]
    Dual = 90,
    #[strum(serialize = "m", serialize = "M")]
    Mono = 100,
    #[strum(serialize = "c", serialize = "C")]
    Charcell = 110,
}

impl FontSpacing {
    const MAX_GNU_CODE: i64 = 110;

    fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn from_gnu_code(code: i64) -> Option<Self> {
        let code = i32::try_from(code).ok()?;
        Self::try_from(code).ok()
    }

    fn gnu_code(self) -> i32 {
        self.into()
    }

    fn xlfd_letter(self) -> &'static str {
        match self {
            Self::Proportional => "p",
            Self::Dual => "d",
            Self::Mono => "m",
            Self::Charcell => "c",
        }
    }

    fn xlfd_bucket_for_gnu_code(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Proportional),
            1..=90 => Some(Self::Dual),
            91..=100 => Some(Self::Mono),
            101..=Self::MAX_GNU_CODE => Some(Self::Charcell),
            _ => None,
        }
    }

    fn xlfd_letter_for_gnu_code(code: i64) -> Option<&'static str> {
        Self::xlfd_bucket_for_gnu_code(code).map(Self::xlfd_letter)
    }
}

/// GNU family-name lookup: trim the request and fold ASCII only. Both the
/// shared native view and the legacy budgeted reader use this single rule.
struct FontFamilyLookup<'a>(&'a str);
impl<'a> FontFamilyLookup<'a> {
    fn new(family: &'a str) -> Self {
        Self(family.trim())
    }
    fn as_str(&self) -> &'a str {
        self.0
    }
    fn matches(&self, name: &[u8]) -> bool {
        name.eq_ignore_ascii_case(self.0.as_bytes())
    }
}

#[derive(Default)]
struct AlternativeFontFamilyState {
    native: Vec<(FontNameSpelling, FrozenFontFamilies)>,
}

impl AlternativeFontFamilyState {
    /// The informational and detached views are constructed together, before
    /// publishing the owner's new revision under its write lock.
    fn from_source(source: AlternativeFontFamilyAlist) -> Self {
        let native = source
            .iter()
            .map(|(name, names)| {
                let spelling = neovm_value::intern::resolve_sym_lisp_string(*name);
                let names = FrozenFontFamilies(
                    names
                        .iter()
                        .map(|name| {
                            Arc::from(crate::emacs_core::fontset::native_font_name(*name).as_ref())
                        })
                        .collect(),
                );
                (FontNameSpelling::from(spelling), names)
            })
            .collect();
        Self { native }
    }

    /// GNU family alternatives preserve configured order, including the
    /// requested family at the front when the setter provided it there.
    fn capture(&self, family: &str) -> FrozenFontFamilies {
        let lookup = FontFamilyLookup::new(family);
        if lookup.as_str().is_empty() {
            return std::iter::empty().collect();
        }
        self.native
            .iter()
            .find_map(|(name, names)| lookup.matches(name.as_bytes()).then(|| names.clone()))
            .unwrap_or_else(|| std::iter::once(lookup.as_str().to_owned()).collect())
    }
}

/// Immutable native family order. Names are materialized once by their owner,
/// before publication; detached readers never consult an evaluator interner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrozenFontFamilies(Arc<[Arc<str>]>);

impl FrozenFontFamilies {
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(AsRef::as_ref)
    }
}
impl FromIterator<String> for FrozenFontFamilies {
    fn from_iter<T: IntoIterator<Item = String>>(names: T) -> Self {
        Self(names.into_iter().map(Arc::from).collect())
    }
}
static_assertions::assert_impl_all!(FrozenFontFamilies: Send, Sync, Clone, std::fmt::Debug);

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum FontFamilyCaptureError {
    #[error("the native family-policy owner is unavailable")]
    Unavailable,
}

static ALTERNATIVE_FONT_FAMILY_ALIST: OnceLock<RwLock<AlternativeFontFamilyState>> =
    OnceLock::new();
static ALTERNATIVE_FONT_REGISTRY_ALIST: OnceLock<RwLock<AlternativeFontRegistryAlist>> =
    OnceLock::new();

fn alternative_font_family_alist() -> &'static RwLock<AlternativeFontFamilyState> {
    ALTERNATIVE_FONT_FAMILY_ALIST.get_or_init(|| RwLock::new(AlternativeFontFamilyState::default()))
}

pub(crate) fn replace_alternative_font_family_alist(source: AlternativeFontFamilyAlist) {
    let next = AlternativeFontFamilyState::from_source(source);
    if let Ok(mut state) = alternative_font_family_alist().write() {
        *state = next;
        // Publish the epoch while the family owner remains exclusively held.
        // A detached read sees the old pair or the new pair, never new names
        // under the old font-selection revision.
        crate::emacs_core::fontset::invalidate_font_selection_policy();
    }
}

pub fn capture_alternative_font_families(
    family: &str,
) -> Result<FrozenFontFamilies, FontFamilyCaptureError> {
    let state = alternative_font_family_alist()
        .read()
        .map_err(|_| FontFamilyCaptureError::Unavailable)?;
    Ok(state.capture(family))
}

/// Atomically capture a face family's alternative list together with the
/// font-selection generation that governs it. Because
/// `replace_alternative_font_family_alist` holds the exclusive write lock while
/// updating the table and bumping `fontset_generation`, holding the read lock
/// across both reads prevents TOCTOU cache-key skew.
pub fn capture_alternative_font_families_with_generation(
    family: &str,
) -> Result<(FrozenFontFamilies, u64), FontFamilyCaptureError> {
    let state = alternative_font_family_alist()
        .read()
        .map_err(|_| FontFamilyCaptureError::Unavailable)?;
    Ok((
        state.capture(family),
        crate::emacs_core::fontset::fontset_generation(),
    ))
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
fn alternative_font_registry_alist_snapshot_for_test() -> Vec<(
    neovm_value::heap_types::LispString,
    Vec<neovm_value::heap_types::LispString>,
)> {
    alternative_font_registry_alist()
        .read()
        .unwrap()
        .iter()
        .map(|(name, aliases)| {
            (
                name.to_lisp_string(),
                aliases.iter().map(|alias| alias.to_lisp_string()).collect(),
            )
        })
        .collect()
}

pub(crate) fn alternative_font_registry_alist() -> &'static RwLock<AlternativeFontRegistryAlist> {
    ALTERNATIVE_FONT_REGISTRY_ALIST.get_or_init(|| RwLock::new(Vec::new()))
}

pub(crate) fn replace_alternative_font_registry_alist(names: Vec<(LispString, Vec<LispString>)>) {
    let spellings = names
        .into_iter()
        .map(|(name, aliases)| {
            (
                FontNameSpelling::from(&name),
                aliases.iter().map(FontNameSpelling::from).collect(),
            )
        })
        .collect();
    if let Ok(mut state) = alternative_font_registry_alist().write() {
        *state = spellings;
        // Publish the epoch while the registry owner remains exclusively held,
        // matching `replace_alternative_font_family_alist`.
        crate::emacs_core::fontset::invalidate_font_selection_policy();
    }
}

// ---------------------------------------------------------------------------
// Argument helpers (local to this module)
// ---------------------------------------------------------------------------

pub(crate) fn live_frame_designator_in_state(frames: &FrameManager, value: &Value) -> bool {
    match value.kind() {
        // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
        ValueKind::Veclike(VecLikeType::Frame) => {
            frames.get(FrameId(value.as_frame_id().unwrap())).is_some()
        }
        _ => false,
    }
}

pub(crate) fn frame_id_from_designator(value: &Value) -> Option<FrameId> {
    match value.kind() {
        // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
        ValueKind::Veclike(VecLikeType::Frame) => Some(FrameId(value.as_frame_id().unwrap())),
        _ => None,
    }
}

pub(crate) fn font_string_text(value: &Value) -> Option<String> {
    // Issue #131: read the value's real Emacs bytes (lossy UTF-8 view) rather than
    // the PUA-sentinel storage form. Font/color/property names are ASCII, where
    // this is exact; raw-byte family names are interned faithfully elsewhere.
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

pub(crate) fn font_value_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String => font_string_text(value),
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_owned()),
        _ => None,
    }
}

fn font_value_text_lisp_string(value: &Value) -> Option<LispString> {
    match value.kind() {
        ValueKind::String => value.as_lisp_string().cloned(),
        ValueKind::Symbol(id) => Some(LispString::from_utf8(resolve_sym(id))),
        _ => None,
    }
}

pub(crate) struct LiveFrameFontResolution {
    pub(crate) font_value: Value,
}

/// The last attempted selector, including GNU's whole-name retry, is error data.
pub(crate) struct UnavailableFrameFont {
    pub(crate) spec: Value,
}

pub(crate) fn frame_font_request_from_named_font_string(name: &str) -> Option<FrameFontRequest> {
    // Internal frame selection has an Option boundary, so it cannot deliver
    // Lisp conditions; malformed candidates remain an ordinary selection miss.
    let spec = font_spec_from_name(name.trim()).ok()??;
    frame_font_request_from_value(&spec)
}

fn frame_font_request_from_value(value: &Value) -> Option<FrameFontRequest> {
    if let Some(text) = font_value_text(value) {
        return frame_font_request_from_named_font_string(&text);
    }
    if !is_font(value) {
        return None;
    }

    let pixel_sized_selector = is_font_spec(value) || is_font_entity(value);
    let elems = font_value_fields(value)?;
    let mut face = RuntimeFace::new("default");

    face.family = font_vector_get_flexible(elems, "family")
        .and_then(|value| font_value_text(&value))
        .map(Value::string);
    face.foundry = font_vector_get_flexible(elems, "foundry")
        .and_then(|value| font_value_text(&value))
        .map(Value::string);
    face.weight = font_vector_get_flexible(elems, "weight").and_then(font_weight_from_value);
    face.slant = font_vector_get_flexible(elems, "slant").and_then(font_slant_from_value);
    face.width = font_vector_get_flexible(elems, "width").and_then(|value| match value.kind() {
        ValueKind::Symbol(id) => FontWidth::from_symbol(resolve_sym(id)),
        _ => None,
    });
    let size = if let Some(value) = font_vector_get_flexible(elems, "height") {
        face.height = face_height_from_value(value);
        None
    } else if let Some(value) = font_vector_get_flexible(elems, "size") {
        match value.kind() {
            ValueKind::Fixnum(px) if pixel_sized_selector => FrameFontSize::pixels(px),
            ValueKind::Float => FrameFontSize::points(value.xfloat()),
            _ => None,
        }
    } else {
        None
    };

    Some(
        match size {
            Some(size) => FrameFontRequest::with_size(face, size),
            None => FrameFontRequest::from_face(face),
        }
        .for_font_specification(),
    )
}

fn face_height_from_value(value: Value) -> Option<FaceHeight> {
    match super::xfaces::height::BackendFaceHeight::try_from(value) {
        Ok(height) => Some(FaceHeight::from(height)),
        Err(super::xfaces::height::FaceHeightError::InvalidNumericHeight) => None,
        Err(super::xfaces::height::FaceHeightError::BackendRange) => None,
    }
}

fn build_frame_font_object_from_resolution(
    requested_face: &RuntimeFace,
    resolved: &neovm_eval::emacs_core::eval::ResolvedFrameFont,
    user_spec: Option<Value>,
) -> Value {
    let opened = &resolved.font;
    let canonical = &opened.resolved;
    let mut selected = requested_face.clone();
    selected.family = Some(Value::string(canonical.family.clone()));
    selected.foundry = opened.foundry.clone().map(Value::heap_string);
    selected.weight = Some(FontWeight::from_css_weight(canonical.weight));
    selected.slant = Some(opened.slant);
    selected.width = Some(opened.width());
    selected.height = Some(FaceHeight::Absolute(resolved.height_tenths));

    // GNU's opened font object inherits the matched entity's spacing code
    // (FONT_SPACING_INDEX) and exposes it through `font-get`/`font-xlfd-name`.
    let mut fields =
        font_object_property_fields(&selected, Some(i64::from(opened.metrics.pixel_size)));
    if let Some(spacing) = opened.resolved.spacing {
        fields.push(Value::keyword("spacing"));
        fields.push(Value::fixnum(i64::from(spacing)));
    }
    // GNU `font_load_for_lface` (`src/font.c:3485-3489`) and
    // `font_open_by_name` (`src/font.c:3546-3548`) copy string `:user-spec`
    // onto the opened font object's extra alist so `font-get` and
    // `copy_font_spec` (`fontset_from_font`) see the original selector.
    if let Some(user_spec) = user_spec.filter(|value| value.is_string()) {
        fields.push(Value::keyword("user-spec"));
        fields.push(user_spec);
    }
    finish_opened_font(
        fields,
        canonical
            .identity
            .file_path
            .as_deref()
            .map(LispString::from_utf8)
            .as_ref(),
        canonical
            .full_name
            .as_deref()
            .map(LispString::from_utf8)
            .as_ref(),
        OpenedFontMetrics::from_probe(opened.metrics),
        opened.capability.clone(),
        canonical.identity.clone(),
    )
}

pub(crate) fn resolve_live_frame_font_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    requested: &Value,
) -> Result<LiveFrameFontResolution, Flow> {
    Ok(
        try_resolve_live_frame_font_request(eval, frame_id, requested)?.unwrap_or(
            LiveFrameFontResolution {
                font_value: *requested,
            },
        ),
    )
}

/// Open an explicit face font before mutating its authoritative attributes.
/// A native miss is distinct from a deferred request without a GUI host.
///
/// Main resolves through its display host directly. A hosted Green worker
/// (S3b.1 class 1b-iv) reads the frame facts and the request here and asks
/// main's catalog over the encoded font hop; a quit or other hop terminal is
/// the outer `Err`.
pub(crate) fn try_resolve_live_frame_font_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    requested: &Value,
) -> Result<Result<LiveFrameFontResolution, UnavailableFrameFont>, Flow> {
    try_resolve_live_frame_font_request_with_lface(eval, frame_id, requested, None)
}

/// [`try_resolve_live_frame_font_request`] with the face whose attributes a
/// font spec inherits, as GNU `font_load_for_lface` takes an LFACE.
pub(crate) fn try_resolve_live_frame_font_request_with_lface(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    requested: &Value,
    lface: Option<&RuntimeFace>,
) -> Result<Result<LiveFrameFontResolution, UnavailableFrameFont>, Flow> {
    if !eval.host_route_tier().is_routed() {
        // The state entry point has no evaluator, so capture the caller's
        // live binding here and carry it in the request (GNU reads
        // `face-font-rescale-alist` at this open).
        let rescale_rules = capture_frame_rescale_rules(eval, frame_id);
        return Ok(eval.with_local_display_host_opt(|eval, display_host| {
            try_resolve_live_frame_font_request_in_state(
                eval.frame_manager(),
                display_host,
                frame_id,
                requested,
                &rescale_rules,
                lface,
            )
        }));
    }
    let facts = LiveFrameFontFacts::read(&eval.frame_manager(), frame_id, requested);
    resolve_live_frame_font_with(facts, requested, lface, |request, roots| {
        eval.routed_host_hop(roots, |eval| {
            // The worker releases the World while Main opens the font. Only an
            // unsized spec depends on the live `fontsize` parameter. Bound the
            // recheck retries so continuous concurrent mutations cannot livelock.
            if request.size() != FrameFontSize::Default {
                return Ok(frame_font_for_request(eval, frame_id, request)?
                    .ok()
                    .flatten());
            }
            const MAX_FONTSIZE_RETRIES: usize = 8;
            let current_size = |eval: &neovm_eval::emacs_core::eval::Context| {
                eval.frame_manager().get(frame_id).and_then(frame_fontsize)
            };
            let mut size = current_size(eval);
            for attempt in 0..=MAX_FONTSIZE_RETRIES {
                let open = request.clone().with_frame_fontsize(size);
                let resolved = frame_font_for_request(eval, frame_id, open)?;
                let latest = current_size(eval);
                if latest == size || attempt == MAX_FONTSIZE_RETRIES {
                    return Ok(resolved.ok().flatten());
                }
                size = latest;
            }
            unreachable!("loop always returns on or before MAX_FONTSIZE_RETRIES")
        })
    })
}

fn resolve_live_frame_font_request_in_state(
    frames: &FrameManager,
    display_host: Option<&mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
    frame_id: FrameId,
    requested: &Value,
    rescale_rules: &std::sync::Arc<crate::emacs_core::fontset::FontRescaleRules>,
    lface: Option<&RuntimeFace>,
) -> LiveFrameFontResolution {
    try_resolve_live_frame_font_request_in_state(
        frames,
        display_host,
        frame_id,
        requested,
        rescale_rules,
        lface,
    )
    .unwrap_or(LiveFrameFontResolution {
        font_value: *requested,
    })
}

/// FRAME_ID's backing scale, the one value every frame-font and font-at
/// dispatch path sends to the display host. A frame that is gone (or a
/// non-positive stored factor) resolves at scale 1, the host's own default.
pub(crate) fn frame_device_scale(
    frames: &FrameManager,
    frame_id: FrameId,
) -> neomacs_display_protocol::geometry::DeviceScale {
    frames
        .get(frame_id)
        .and_then(|frame| {
            neomacs_display_protocol::geometry::DeviceScale::new(frame.device_scale_factor as f32)
                .ok()
        })
        .unwrap_or(neomacs_display_protocol::geometry::DeviceScale::ONE)
}

fn try_resolve_live_frame_font_request_in_state(
    frames: &FrameManager,
    display_host: Option<&mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
    frame_id: FrameId,
    requested: &Value,
    rescale_rules: &std::sync::Arc<crate::emacs_core::fontset::FontRescaleRules>,
    lface: Option<&RuntimeFace>,
) -> Result<LiveFrameFontResolution, UnavailableFrameFont> {
    let facts = LiveFrameFontFacts::read(frames, frame_id, requested);
    let Some(host) = display_host else {
        return match facts.settled(requested) {
            Some(resolution) => Ok(resolution),
            None => Ok(LiveFrameFontResolution {
                font_value: *requested,
            }),
        };
    };
    let device_scale = frame_device_scale(frames, frame_id);
    match resolve_live_frame_font_with(facts, requested, lface, |request, _| {
        let request = request.with_frame_fontsize(frames.get(frame_id).and_then(frame_fontsize));
        Ok(host
            .resolve_frame_font(
                frame_id,
                device_scale,
                request.with_rescale_rules(std::sync::Arc::clone(rescale_rules)),
            )
            .ok()
            .flatten())
    }) {
        Ok(result) => result,
        Err(_) => unreachable!("the direct resolver never fails"),
    }
}

/// The frame facts the live frame-font resolution reads, read once (the
/// retry loop does not change them).
struct LiveFrameFontFacts {
    /// No GUI frame, or REQUESTED is already a font object.
    retained: bool,
    /// The frame's realized font object when REQUESTED names its parameter.
    current: Option<Value>,
    /// The frame's opened size, for GNU's whole-name retry.
    retry_size: Option<FrameFontSize>,
}

impl LiveFrameFontFacts {
    fn read(frames: &FrameManager, frame_id: FrameId, requested: &Value) -> Self {
        let frame = frames.get(frame_id);
        Self {
            retained: frame.is_none_or(|frame| frame.effective_window_system().is_none())
                || is_font_object(requested),
            current: frame.and_then(|frame| {
                font_value_matches_frame_font_parameter(frame, requested)
                    .then_some(frame.frame_font)
                    .flatten()
                    .filter(is_font)
            }),
            retry_size: frame
                .and_then(|frame| FrameFontSize::pixels(frame.font_pixel_size.round() as i64)),
        }
    }

    /// The answer that needs no native resolution, if any.
    fn settled(&self, requested: &Value) -> Option<LiveFrameFontResolution> {
        if self.retained {
            return Some(LiveFrameFontResolution {
                font_value: *requested,
            });
        }
        self.current
            .map(|font_value| LiveFrameFontResolution { font_value })
    }
}

/// GNU font_load_for_lface's opening loop over RESOLVE (direct host call or
/// routed hop), with the whole-name retry.
fn resolve_live_frame_font_with(
    facts: LiveFrameFontFacts,
    requested: &Value,
    lface: Option<&RuntimeFace>,
    mut resolve: impl FnMut(
        FrameFontRequest,
        &[Value],
    )
        -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, Flow>,
) -> Result<Result<LiveFrameFontResolution, UnavailableFrameFont>, Flow> {
    let retained = || LiveFrameFontResolution {
        font_value: *requested,
    };
    if let Some(resolution) = facts.settled(requested) {
        return Ok(Ok(resolution));
    }
    let mut spec = font_string_text(requested)
        .and_then(|name| font_spec_from_name(&name).ok().flatten())
        .unwrap_or(*requested);
    if requested.is_string() {
        // font_spec_from_name retains the original user selector in GNU;
        // unlike public (font-spec :name ...), this is an opening request.
        if spec.is_font_spec() {
            let _ = font_spec_put_slot(spec, Value::keyword("user-spec"), *requested);
        } else if let Some(slice) = spec.as_vector_data() {
            let mut fields = slice.to_vec();
            font_parse_set(&mut fields, "user-spec", *requested);
            let _ = spec.replace_vector_data(fields);
        }
    }
    let mut retry_size = None;
    loop {
        let Some(mut request) = frame_font_request_from_value(&spec) else {
            return Ok(Ok(retained()));
        };
        if let Some(lface) = lface {
            request = request.with_lface(lface);
        }
        if let Some(size) = retry_size.take() {
            request =
                FrameFontRequest::with_size(request.face().clone(), size).for_font_specification();
        }
        let requested_face = request.face().clone();
        // REQUESTED and SPEC (possibly freshly parsed) are read after the
        // resolution, which hops on a worker (S3b.1 hop-roots).
        if let Some(resolved) = resolve(request, &[*requested, spec])? {
            let user_spec = font_value_fields(&spec)
                .and_then(|fields| font_vector_get_flexible(fields, "user-spec"))
                .filter(|value| value.is_string());
            return Ok(Ok(LiveFrameFontResolution {
                font_value: build_frame_font_object_from_resolution(
                    &requested_face,
                    &resolved,
                    user_spec,
                ),
            }));
        }
        let Some(retry) = named_font_family_retry(requested, spec) else {
            return Ok(Err(UnavailableFrameFont { spec }));
        };
        spec = retry;
        // GNU's whole-name retry clears the selector size and uses the lface's
        // existing size. A frame request has its current opened size available.
        retry_size = facts.retry_size;
    }
}

/// The frame font REQUEST opens on FRAME_ID, wherever the display host is:
/// main asks its host directly; a hosted Green worker (S3b.1 class 1b-iv)
/// reads the face's font attributes here, where the Lisp values live, and
/// sends the plain query over the encoded font hop. The inner `Err` is the
/// host's refusal, exactly as the direct call returns it; a quit or other
/// hop terminal is the outer `Err`. No host and no route: no font.
pub(crate) fn frame_font_for_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    request: FrameFontRequest,
) -> Result<Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, String>, Flow> {
    use neovm_eval::emacs_core::eval::font_host::{
        FontHostReply, FontHostRequest, FrameFontRequestWire,
    };
    // `set-frame-font` opens the frame font through `font_open_for_lface`,
    // which reads `face-font-rescale-alist`. Capture the live value here, the
    // evaluator-side boundary of that open.
    let request = request.with_rescale_rules(std::sync::Arc::new(
        super::fontset::capture_face_font_rescale_rules(eval),
    ));
    let device_scale = frame_device_scale(eval.frame_manager(), frame_id);
    match eval.host_route_tier() {
        neovm_eval::emacs_core::eval::HostRouteTier::LocalMain => {
            return Ok(eval
                .with_local_display_host(|_eval, host| {
                    host.resolve_frame_font(frame_id, device_scale, request)
                })
                .expect("LocalMain has host"));
        }
        neovm_eval::emacs_core::eval::HostRouteTier::NoHost => return Ok(Ok(None)),
        neovm_eval::emacs_core::eval::HostRouteTier::RoutedGreen(_)
        | neovm_eval::emacs_core::eval::HostRouteTier::RoutedParallel(_) => {}
    }
    let query = neovm_eval::emacs_core::eval::FrameFontQuery::from_request(
        frame_id,
        device_scale,
        &request,
    );
    let encoded = neovm_eval::host_effect::encoded::encode(&FrameFontRequestWire::new(&query))
        .map_err(|err| signal("error", vec![Value::string(err)]))?;
    match eval.font_host_reply(FontHostRequest::ResolveFrameFont(encoded))? {
        Some(FontHostReply::FrameFont(Some(resolved))) => {
            neovm_eval::host_effect::encoded::decode(&resolved)
                .ok()
                .and_then(|wire| wire.into_resolved())
                .map(|resolved| Ok(Some(resolved)))
                .ok_or_else(|| signal("error", vec![Value::string("host reply decoding failed")]))
        }
        Some(FontHostReply::FrameFont(None)) | None => Ok(Ok(None)),
        Some(FontHostReply::HostError(message)) => Ok(Err(message)),
        Some(_) => Err(signal(
            "error",
            vec![Value::string("unexpected font host reply")],
        )),
    }
}

/// GNU font_load_for_lface (font.c:3444-3481) retries a missing "Family-17"
/// as the literal family "Family-17", and exposes that failed spec on error.
fn named_font_family_retry(requested: &Value, spec: Value) -> Option<Value> {
    let name = font_string_text(requested)?;
    let dash = name.rfind('-')?;
    let tail = &name[dash + 1..];
    let bytes = tail.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut end = bytes
        .iter()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        end += bytes[end..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let mut exponent = end + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        let digits = bytes[exponent..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits > 0 {
            end = exponent + digits;
        }
    }
    let size = tail[..end].parse::<f64>().ok().filter(|size| *size > 0.0)?;
    let fields = font_value_fields(&spec)?;
    let parsed_size = font_vector_get_flexible(fields, "size")?;
    let parsed_size = match parsed_size.kind() {
        ValueKind::Fixnum(size) => size as f64,
        ValueKind::Float => parsed_size.xfloat(),
        _ => return None,
    };
    if parsed_size != size {
        return None;
    }
    let updated = font_spec_from_pairs(fields.pairs());
    updated.set_font_spec_slot(
        neovm_value::display_vocab::FontSpecSlot::Family,
        Value::from_sym_id(intern(&name[..dash + 1 + end])),
    );
    updated.set_font_spec_slot(neovm_value::display_vocab::FontSpecSlot::Size, Value::NIL);
    Some(updated)
}

use super::frame::implied_resize::{self, ImpliedResizeReason, ResizeAxis, ResizePolicy};

/// GNU frame_windows_min_size first honors a frame parameter, then asks the
/// loaded window.el implementation. Keep window-tree recursion owned by Lisp.
pub(crate) fn frame_minimum_inner_pixels(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    axis: ResizeAxis,
) -> Result<u32, Flow> {
    let Some(frame) = eval.frame_manager().get(frame_id) else {
        return Ok(1);
    };
    let (parameter, unit) = match axis {
        ResizeAxis::Horizontal => (crate::window::FrameQueryParam::MinWidth, frame.char_width),
        ResizeAxis::Vertical => (crate::window::FrameQueryParam::MinHeight, frame.char_height),
    };
    if let Some(cells) = frame
        .fixed_parameter(parameter)
        .and_then(|value| value.as_int())
    {
        return Ok((cells.max(1).min(i64::from(u32::MAX)) as u32)
            .saturating_mul(unit.max(1.0).round() as u32));
    }
    let value = eval.funcall_general(
        Value::symbol("frame-windows-min-size"),
        vec![
            Value::make_frame(frame_id.0),
            Value::bool_val(matches!(axis, ResizeAxis::Horizontal)),
            Value::NIL,
            Value::T,
        ],
    )?;
    let minimum = value.as_int().ok_or_else(|| {
        signal(
            "wrong-type-argument",
            vec![Value::symbol("integerp"), value],
        )
    })?;
    Ok(minimum.max(1).min(i64::from(u32::MAX)) as u32)
}

pub(crate) fn sync_live_frame_font_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
) -> Result<(), Flow> {
    // The old public name stops being reachable from the frame when the
    // opened font is installed. Minimum callbacks can collect before a
    // failed hook restores it, so Rust stack storage alone is insufficient.
    let saved = neovm_eval::emacs_core::eval::save_scratch_gc_roots();
    if let Some(value) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.known_parameter(FrameParam::Font))
    {
        neovm_eval::emacs_core::eval::push_scratch_gc_root(value);
    }
    let result = sync_live_frame_font_state_rooted(eval, frame_id, resolution, None);
    neovm_eval::emacs_core::eval::restore_scratch_gc_roots(saved);
    result
}

/// GNU `gui_set_font`'s `(FONTSET . FONT-OBJECT)` arm: the existing fontset
/// keeps its identity while the frame's font becomes FONT-OBJECT
/// (`src/frame.c:5626-5636`; `x_new_font` skips `fontset_from_font` when the
/// terminal hook receives a fontset id, `src/xterm.c:27138-27145`).
pub(crate) fn sync_live_frame_font_state_keeping_fontset(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
    fontset_name: &str,
) -> Result<(), Flow> {
    let saved = neovm_eval::emacs_core::eval::save_scratch_gc_roots();
    if let Some(value) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.known_parameter(FrameParam::Font))
    {
        neovm_eval::emacs_core::eval::push_scratch_gc_root(value);
    }
    let result = sync_live_frame_font_state_rooted(eval, frame_id, resolution, Some(fontset_name));
    neovm_eval::emacs_core::eval::restore_scratch_gc_roots(saved);
    result
}

fn sync_live_frame_font_state_rooted(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
    keep_fontset: Option<&str>,
) -> Result<(), Flow> {
    let Some(frame) = eval.frame_manager().get(frame_id) else {
        return Ok(());
    };
    let old_public_font = frame.known_parameter(FrameParam::Font);
    let old_metrics = (frame.char_width, frame.char_height, frame.font_pixel_size);
    // A second font change can arrive before the first native resize completes.
    // Carry the requested grid forward instead of dividing the old allocation
    // by metrics which already belong to the newer font.
    let (cols, lines) = frame.active_pending_gui_resize().as_ref().map_or_else(
        || {
            (
                (super::window_cmds::frame_text_width_pixels_in_state(
                    &eval.frame_manager(),
                    frame_id,
                ) as f32
                    / frame.char_width.max(1.0))
                .floor()
                .max(1.0) as u32,
                (super::window_cmds::frame_text_height_pixels(frame) as f32
                    / frame.char_height.max(1.0))
                .floor()
                .max(1.0) as u32,
            )
        },
        |pending| {
            (
                pending.width_cols.max(1) as u32,
                pending.total_lines.max(1) as u32,
            )
        },
    );
    // Install the opened metrics first, as GNU's native font hook does. Keep
    // a grown minibuffer until the final vertical policy is known.
    let grid = eval.resize_grid();
    if let Some(geometry_hints) = install_live_frame_font_in_state(
        eval.frame_manager_mut(),
        frame_id,
        resolution,
        ResizePolicy::PreserveAllocation,
        grid,
    ) {
        if let Err(flow) = eval.frame_host(
            neovm_eval::emacs_core::eval::frame_host::geometry_hints_request(
                frame_id,
                geometry_hints,
            ),
        ) {
            if flow_is_quit(&flow) {
                return Err(flow);
            }
            tracing::warn!(
                "failed to update live frame geometry hints after font change for frame 0x{:x}: {:?}",
                frame_id.0,
                flow
            );
        }
    }

    // GNU's `set_new_font_hook` is `x_new_font`: it gives the frame its
    // fontset from the font object at once (`fontset_from_font`,
    // src/xterm.c), and `gui_set_font` ends in `recompute_basic_faces`, which
    // writes that fontset's name on the default face (src/frame.c).
    if is_font_object(&resolution.font_value) {
        match keep_fontset {
            Some(name) => {
                // x_new_font received a fontset id, so FRAME_FONTSET stays;
                // recompute_basic_faces still writes its name on the face.
                if let Some(font_key) =
                    super::fontset::fontset_identity_for_font(&resolution.font_value)
                    && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
                {
                    frame.frame_fontset = Some(
                        neovm_eval::emacs_core::eval::data::window_state::FrameFontset {
                            name: name.to_string(),
                            font: font_key,
                        },
                    );
                }
                super::fontset::set_default_face_fontset_name(eval, frame_id, name);
            }
            None => super::fontset::sync_frame_fontset_after_font_change(
                eval,
                frame_id,
                &resolution.font_value,
            ),
        }
    }

    let Some(frame) = eval.frame_manager().get(frame_id) else {
        return Ok(());
    };
    if old_metrics == (frame.char_width, frame.char_height, frame.font_pixel_size)
        || frame.effective_window_system().is_none()
        || !eval.has_frame_host_route()
    {
        return Ok(());
    }
    let policies = (|| -> Result<(ResizePolicy, ResizePolicy, u32, u32), Flow> {
        // GNU frame.c:860-863,895-900 computes minima before evaluating
        // the variable and short-circuits the predicate per undersized axis.
        let min_width = frame_minimum_inner_pixels(eval, frame_id, ResizeAxis::Horizontal)?;
        let min_height = frame_minimum_inner_pixels(eval, frame_id, ResizeAxis::Vertical)?;
        let symbols = eval.symbol_mode();
        let inhibit = eval.eval_symbol_by_id(intern("frame-inhibit-implied-resize"))?;
        let frame = eval
            .frame_manager()
            .get(frame_id)
            .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
        let phase = super::frame::implied_resize_creation_phase(frame);
        let border = (frame.internal_border_width().max(0) as u32).saturating_mul(2);
        let horizontal = if frame.width.saturating_sub(border) < min_width {
            ResizePolicy::PreserveTextGrid
        } else {
            implied_resize::policy(
                frame,
                inhibit,
                phase,
                ImpliedResizeReason::Font,
                ResizeAxis::Horizontal,
                symbols,
            )?
        };
        let vertical = if super::window_cmds::frame_text_height_pixels(frame) < min_height {
            ResizePolicy::PreserveTextGrid
        } else {
            implied_resize::policy(
                frame,
                inhibit,
                phase,
                ImpliedResizeReason::Font,
                ResizeAxis::Vertical,
                symbols,
            )?
        };
        Ok((horizontal, vertical, min_width, min_height))
    })();
    let (horizontal, vertical, min_inner_width, min_inner_height) = match policies {
        Ok(policies) => policies,
        Err(error) => {
            // GNU gui_set_font publishes the public name only after its
            // native hook succeeds. The hook's opened metrics remain installed.
            if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                frame.set_known_parameter(FrameParam::Font, old_public_font.unwrap_or(Value::NIL));
            }
            return Err(error);
        }
    };
    if vertical == ResizePolicy::PreserveTextGrid
        && old_metrics.1
            != eval
                .frame_manager()
                .get(frame_id)
                .map_or(old_metrics.1, |frame| frame.char_height)
    {
        if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
            frame.shrink_mini_window();
        }
    }
    let Some(frame) = eval.frame_manager().get(frame_id) else {
        return Ok(());
    };
    tracing::debug!(
        frame_id = frame_id.0,
        phase = ?frame.creation_phase,
        ?horizontal,
        ?vertical,
        ?old_metrics,
        new_metrics = ?(frame.char_width, frame.char_height, frame.font_pixel_size),
        allocation = ?(frame.width, frame.height),
        "implied frame font geometry"
    );
    if horizontal == ResizePolicy::PreserveAllocation
        && vertical == ResizePolicy::PreserveAllocation
    {
        // GNU adjust_frame_size still derives new character dimensions and
        // resizes the window tree when an implied native resize is inhibited
        // (frame.c:909-930,1076-1082). No native acknowledgement will arrive to
        // do that work for us when the allocated pixels have not changed.
        let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
        if let Some(frame) = frames.get_mut(frame_id) {
            frame.refresh_geometry_for_changed_font(&buffers);
        }
        return Ok(());
    }
    // GNU new_font -> adjust_frame_size(..., 3, ..., Qfont). Preferences supply
    // no metrics: both dimensions come from the opened font just installed.
    // Inhibited axes retain their allocation, including partial character rows.
    let width = match horizontal {
        ResizePolicy::PreserveTextGrid => cols
            .saturating_mul(frame.char_width.max(1.0).round() as u32)
            .max(min_inner_width.saturating_sub(frame.horizontal_non_text_width().max(0) as u32)),
        ResizePolicy::PreserveAllocation => {
            super::window_cmds::frame_text_width_pixels_in_state(&eval.frame_manager(), frame_id)
        }
    };
    let height = match vertical {
        ResizePolicy::PreserveTextGrid => lines
            .saturating_mul(frame.char_height.max(1.0).round() as u32)
            .max(min_inner_height),
        ResizePolicy::PreserveAllocation => super::window_cmds::frame_text_height_pixels(frame),
    };
    let sent_deadline = super::frame::sent_resize_deadline(eval)?;
    eval.sync_pending_resize_events();
    if let Err(err) = super::window_cmds::with_frame_resize_host(eval, |frames, buffers, host| {
        super::frame::request_live_gui_frame_resize_and_keep_pending(
            frames,
            buffers,
            host,
            frame_id,
            super::window_cmds::FrameResizeRequest::TextPixels { width, height },
            true,
            sent_deadline,
        )
    }) {
        tracing::warn!(
            "failed to request implied font resize for frame 0x{:x}: {:?}",
            frame_id.0,
            err
        );
        // The host rejected the resize, so no acknowledgement will arrive.
        // The frame keeps its pixel allocation, but the window tree still
        // has to adopt the new character metrics locally.
        let (frames, buffers) = eval.frame_manager_and_buffer_view_mut();
        if let Some(frame) = frames.get_mut(frame_id) {
            frame.refresh_geometry_for_changed_font(&buffers);
        }
    } else {
        super::frame::wait_for_live_gui_resize_after_request(eval, frame_id)?;
    }
    Ok(())
}

fn sync_live_frame_font_state_in_state(
    frames: &mut FrameManager,
    display_host: Option<&mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
    geometry_policy: ResizePolicy,
    grid: crate::window::ResizeGrid,
) {
    if let Some(geometry_hints) =
        install_live_frame_font_in_state(frames, frame_id, resolution, geometry_policy, grid)
        && let Some(host) = display_host
        && let Err(err) = host.set_gui_frame_geometry_hints(frame_id, geometry_hints)
    {
        tracing::warn!(
            "failed to update live frame geometry hints after font change for frame 0x{:x}: {}",
            frame_id.0,
            err
        );
    }
}

/// Install RESOLUTION as FRAME_ID's font in the frame model and return the
/// size hints the native window then needs, if any. A worker creating a
/// frame (S3b.1 class 3b) sends them over the frame hop.
pub(crate) fn install_live_frame_font_in_state(
    frames: &mut FrameManager,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
    geometry_policy: ResizePolicy,
    grid: crate::window::ResizeGrid,
) -> Option<crate::window::GuiFrameGeometryHints> {
    // A selector is public face/frame state, but it is not an opened font.
    // If the host could not realize the request, retain the last coherent
    // internal object and its geometry.  This is the same transaction boundary
    // as GNU `gui_set_font`, which restores the old frame parameter before an
    // open attempt that may fail.
    if !is_font_object(&resolution.font_value) {
        return None;
    }

    let opened = OpenedFont::decode(&resolution.font_value)
        .expect("an opened font object must carry native font data");
    let metrics = opened.data.metrics;

    let Some(frame) = frames.get_mut(frame_id) else {
        return None;
    };

    // GNU gui_set_font publishes FONT_NAME_INDEX after opening succeeds.
    // Face and frame APIs must describe the same realized font; retaining a
    // selector here also forces default-font-height through font-info.
    let public_font_name = public_frame_font_parameter_value(resolution.font_value);

    let font_changed = frame.frame_font != Some(resolution.font_value);
    let new_font_pixel_size = metrics.pixel_size.max(1) as f32;
    let new_char_width = metrics.average_width.max(1) as f32;
    let new_char_height = metrics.height.max(1) as f32;
    // GNU's `FONT_BASE`: the new font's baseline within the cell.  A row's
    // height is `max (ascent) + max (descent)` over the elements on it, so a
    // font change that moves only the baseline is still a layout input.
    let new_font_ascent = metrics.ascent.clamp(0, metrics.height) as f32;
    let line_height_changed = frame.char_height != new_char_height;
    let geometry_changed = line_height_changed
        || frame.font_pixel_size != new_font_pixel_size
        || frame.char_width != new_char_width
        || frame.font_ascent != new_font_ascent;

    frame.frame_font = Some(resolution.font_value);
    frame.set_known_parameter(FrameParam::Font, public_font_name);
    // GNU's `font-parameter` is not written by `gui_set_font` itself
    // (`src/frame.c:5690`): only a user `(font . VALUE)` request saves it, and
    // a face-provided font clears it (`src/xfaces.c:3976-3979`).
    frame.font_pixel_size = new_font_pixel_size;
    frame.char_width = new_char_width;
    frame.char_height = new_char_height;
    frame.font_ascent = new_font_ascent;

    // GNU's `set_new_font_hook` ends in `adjust_frame_size (f, FRAME_COLS (f)
    // * FRAME_COLUMN_WIDTH (f), FRAME_LINES (f) * FRAME_LINE_HEIGHT (f), 3,
    // false, Qfont)` (`ns_new_font`, src/nsterm.m:11425-11428; `x_new_font`,
    // src/xterm.c:27178-27181, emacs-31.0.90).  With `font` outside
    // `frame-inhibit-implied-resize` (the NS/X default, src/frame.c:7684-7687)
    // that call asks the window system for a frame that keeps FRAME_LINES at
    // the new line height and returns (src/frame.c:993-998); the toolkit's
    // `change_frame_size` then re-enters `adjust_frame_size` with inhibit 5
    // (src/nsterm.m:1906, src/dispnew.c:6726-6728), which reaches
    // `resize_frame_windows` (src/frame.c:1076-1082) and gives the
    // mini-window `unit + decorations` pixels with `unit` the NEW
    // `FRAME_LINE_HEIGHT` (src/window.c:5051-5053,5125-5128) while
    // re-deriving every window's character edges. When implied resizing is
    // inhibited, GNU preserves the existing pixel allocation instead. The
    // next redisplay independently applies `resize-mini-windows`, including
    // retaining a grown, nonempty mini-window in grow-only mode.
    //
    // Here the mini-window's pixel height is carried forward verbatim by
    // `window_text_area_bounds_with_chrome`, so apply `resize_frame_windows`'
    // one-line rule at the font boundary (the mini-window's box height is
    // `unit`: it has no mode line, so "decorations" are zero) and re-derive
    // the character edges for any metric change, own or shared minibuffer.
    // The next redisplay re-grows the mini-window for multi-line content.
    //
    // The live evaluator entry point requests the implied native resize and
    // retains the pending grid until acknowledgement. New-frame construction
    // only installs metrics here; it has no prior native allocation to resize.
    if line_height_changed && geometry_policy == ResizePolicy::PreserveTextGrid {
        frame.shrink_mini_window();
    }
    if geometry_changed {
        frame.sync_tab_bar_height_from_parameters();
        frame.sync_bar_heights_from_parameters();
        // A font metric change at an unchanged pixel allocation on a
        // single-window frame with no minibuffer keeps root bounds and char
        // edges identical, so `sync_window_area_bounds` legitimately treats
        // window geometry as unchanged; invalidate cached glyph snapshots and
        // cursor/window-end geometry explicitly for the new font metrics.
        frame.invalidate_display_state();
    }

    let mut geometry_hints = None;
    if font_changed || geometry_changed {
        let is_top_level_gui_frame =
            frame.effective_window_system().is_some() && frame.parent_frame.as_frame_id().is_none();
        if is_top_level_gui_frame {
            geometry_hints = Some(frame.gui_geometry_hints(grid));
        }
    }
    geometry_hints
}

/// The explicit font of a frame a hosted Green worker is creating, resolved
/// before the frame exists (S3b.1 class 3b): the opening hops, and a hop
/// cannot run inside creation's split borrow. The facts are those the live
/// loop reads from such a frame: it has a window system and no opened font
/// yet (a worker never adopts host defaults), and GNU's whole-name retry uses
/// RETRY_PIXELS, the creation metrics' font size. QUERY_FRAME only labels the
/// host query.
pub(crate) fn resolve_new_frame_font_where_hosted(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    query_frame: FrameId,
    requested: &Value,
    retry_pixels: f32,
    fontsize: Option<Value>,
) -> Result<LiveFrameFontResolution, Flow> {
    let size = fontsize.and_then(frame_fontsize_from_value);
    let facts = LiveFrameFontFacts {
        retained: is_font_object(requested),
        current: None,
        retry_size: FrameFontSize::pixels(retry_pixels.round() as i64),
    };
    Ok(
        resolve_live_frame_font_with(facts, requested, None, |request, roots| {
            eval.routed_host_hop(roots, |eval| {
                let request = request.with_frame_fontsize(size);
                Ok(frame_font_for_request(eval, query_frame, request)?
                    .ok()
                    .flatten())
            })
        })?
        .unwrap_or(LiveFrameFontResolution {
            font_value: *requested,
        }),
    )
}

pub(crate) fn sync_live_frame_font_parameter_in_state(
    frames: &mut FrameManager,
    mut display_host: Option<&mut (dyn neovm_eval::emacs_core::eval::DisplayHost + 'static)>,
    frame_id: FrameId,
    requested: Value,
    rescale_rules: &std::sync::Arc<crate::emacs_core::fontset::FontRescaleRules>,
    grid: crate::window::ResizeGrid,
) {
    let resolution = resolve_live_frame_font_request_in_state(
        frames,
        display_host.as_deref_mut(),
        frame_id,
        &requested,
        rescale_rules,
        None,
    );
    // This entry point is used while constructing a new GUI frame, before
    // it has a live allocation to preserve (GNU's after_make_frame gate).
    sync_live_frame_font_state_in_state(
        frames,
        display_host,
        frame_id,
        &resolution,
        ResizePolicy::PreserveTextGrid,
        grid,
    );
}

/// What decided a frame's font, which is all GNU's `font-parameter` records.
///
/// GNU keeps the opened font in `FRAME_FONT` and the `font` parameter.
/// `font-parameter` is only the user's own request, kept for the
/// dynamic-setting code that re-applies it when the desktop font changes
/// (`reconsider_frame_fonts`, `src/frame.c:7076-7107`).
#[derive(Clone, Copy, Debug)]
pub(crate) enum FrameFontOrigin {
    /// A user `(font . VALUE)` frame parameter, saved verbatim
    /// (`gui_set_frame_parameters_1`, `src/frame.c:5241-5245`).
    FrameParameter(Value),
    /// The `default` face: `set_font_frame_param` clears the request
    /// "as the font is now being specified by a face"
    /// (`src/xfaces.c:3975-3980`).
    DefaultFace,
}

impl FrameFontOrigin {
    pub(crate) fn record(self, frame: &mut crate::window::Frame) {
        let request = match self {
            Self::FrameParameter(request) => request,
            Self::DefaultFace => Value::NIL,
        };
        frame.set_parameter(Value::symbol("font-parameter"), request);
    }
}

/// Whether the default face named a font (`LFACE_FONT`) when its font
/// attributes changed.  GNU `set_font_frame_param` acts only on a specified
/// one ("This can happen during frame creation", `src/xfaces.c:3961-3965`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DefaultFaceFont {
    Specified,
    Unspecified,
}

impl DefaultFaceFont {
    fn of_lisp_face_vector(vector: Value) -> Self {
        match super::xfaces::lisp_face_vector_attr(vector, LFaceAttr::Font) {
            Some(font) if font != super::xfaces::unspecified_face_symbol() => Self::Specified,
            Some(_) | None => Self::Unspecified,
        }
    }
}

/// GNU `set_font_frame_param`'s tail once the default face's font opened:
/// install it on the frame and, when the face named a font, forget any
/// frame-parameter request.  `gui_set_frame_parameters_1` processes `font`
/// before `font-parameter` (`src/frame.c:5144-5160`), so the font handler
/// runs while the old request is still recorded.
pub(crate) fn install_default_face_frame_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    resolution: &LiveFrameFontResolution,
    face_font: DefaultFaceFont,
) -> Result<(), Flow> {
    sync_live_frame_font_state(eval, frame_id, resolution)?;
    match face_font {
        DefaultFaceFont::Specified => {
            if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
                FrameFontOrigin::DefaultFace.record(frame);
            }
        }
        DefaultFaceFont::Unspecified => {}
    }
    Ok(())
}

pub(crate) fn default_face_font_attr_affects_frame_font(attr: LFaceAttr) -> bool {
    matches!(
        attr,
        LFaceAttr::Font
            | LFaceAttr::Family
            | LFaceAttr::Foundry
            | LFaceAttr::Height
            | LFaceAttr::Weight
            | LFaceAttr::Slant
            | LFaceAttr::Width
    )
}

/// How a global `default` face merge requests a new live frame font.
#[derive(Clone, Copy, Debug)]
pub(crate) enum GlobalMergeFontSource {
    /// The global face explicitly named `:font` without separate derived
    /// font-attribute overrides; resolve that `:font` value directly.
    ExplicitFont(Value),
    /// The global face changed one or more derived font attributes (`:family`,
    /// `:foundry`, `:height`, `:weight`, `:slant`, `:width`); open from the
    /// merged face attributes.
    DerivedAttributes,
}

pub(crate) fn sync_live_default_face_font_state(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> Result<(), Flow> {
    reopen_default_face_frame_font(
        eval,
        frame_id,
        GlobalMergeFontSource::DerivedAttributes,
        DefaultFaceFont::of_lisp_face_vector,
    )
}

/// GNU `Finternal_merge_in_global_face`'s tail for the `default` face
/// (`src/xfaces.c:4347-4395`): realize the merged face, which loads its font,
/// and make that font the frame's.  The `font` parameter is set through
/// `gui_set_frame_parameters_1 (f, arg, true)`, which leaves the
/// `font-parameter` request alone "as the frame parameter is not being
/// changed by the user".
pub(crate) fn sync_live_default_face_font_after_global_merge(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    source: GlobalMergeFontSource,
) -> Result<(), Flow> {
    reopen_default_face_frame_font(eval, frame_id, source, |_| DefaultFaceFont::Unspecified)
}

/// Open the font FRAME's `default` Lisp face asks for and install it as the
/// frame font.  FACE-FONT decides from the face vector whether the open also
/// forgets a frame-parameter font request.
fn reopen_default_face_frame_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    source: GlobalMergeFontSource,
    face_font: impl FnOnce(Value) -> DefaultFaceFont,
) -> Result<(), Flow> {
    if eval
        .frame_manager()
        .get(frame_id)
        .is_none_or(|frame| frame.effective_window_system().is_none())
    {
        return Ok(());
    }

    let Some(vector) = lookup_frame_lisp_face_vector(eval, frame_id, "default") else {
        return Ok(());
    };
    let requested_face = runtime_face_from_lisp_face_vector("default", vector);
    let face_font = face_font(vector);
    let resolution = match source {
        GlobalMergeFontSource::ExplicitFont(explicit_font)
            if is_font_object(&explicit_font)
                || is_font_spec(&explicit_font)
                || explicit_font.is_string() =>
        {
            resolve_live_frame_font_request(eval, frame_id, &explicit_font)?
        }
        GlobalMergeFontSource::ExplicitFont(_) | GlobalMergeFontSource::DerivedAttributes => {
            let realized = frame_font_for_request(
                eval,
                frame_id,
                FrameFontRequest::from_face(requested_face.clone()),
            )?
            .ok()
            .flatten();
            let Some(realized) = realized else {
                tracing::warn!(
                    frame_id = frame_id.0,
                    "default-face font change did not produce an opened font; preserving live frame state"
                );
                return Ok(());
            };
            let font_value =
                build_frame_font_object_from_resolution(&requested_face, &realized, None);
            LiveFrameFontResolution { font_value }
        }
    };

    install_default_face_frame_font(eval, frame_id, &resolution, face_font)?;
    // GNU `set_font_frame_param` -> `gui_set_font` -> `recompute_basic_faces`
    // -> `realize_default_face` calls `set_lface_from_font (f, lface,
    // FRAME_FONT, false)`, which always writes `LFACE_FONT_INDEX` ("The
    // exception is `font' attribute", `src/xfaces.c:2853`) while leaving
    // explicit attributes like `:height` intact until the next forcing
    // realization.
    if let Some(vector) = lookup_frame_lisp_face_vector(eval, frame_id, "default") {
        super::xfaces::set_lisp_face_vector_attr(vector, LFaceAttr::Font, resolution.font_value);
    }
    Ok(())
}

pub(crate) fn frame_device_designator_p(value: &Value) -> bool {
    match value.kind() {
        // No `Fixnum` arm -- an integer is not a frame; see `frame::builtin_framep`.
        ValueKind::Veclike(VecLikeType::Frame) => value.as_frame_id().unwrap() >= FRAME_ID_BASE,
        _ => false,
    }
}

pub(crate) fn update_face_from_frame_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    param: FrameParam,
    new_value: Value,
) -> Result<(), neovm_value::error::Flow> {
    let (face_name, attr, realize_basics) = match param {
        FrameParam::ForegroundColor => ("default", LFaceAttr::Foreground, true),
        FrameParam::BackgroundColor => {
            if let Some(function) = eval.obarray().symbol_function("frame-set-background-mode") {
                let _ = eval.apply(function, vec![Value::make_frame(frame_id.0)])?;
            }
            ("default", LFaceAttr::Background, true)
        }
        // GNU `update_face_from_frame_parameter` (`src/xfaces.c:3912-3934`):
        // under `#ifdef HAVE_WINDOW_SYSTEM`, `border-color`, `cursor-color`,
        // and `mouse-color` update their corresponding face's `:background`
        // slot and mark `f->face_change = true; fset_redisplay (f)`.
        FrameParam::BorderColor => ("border", LFaceAttr::Background, false),
        FrameParam::CursorColor => ("cursor", LFaceAttr::Background, false),
        FrameParam::MouseColor => ("mouse", LFaceAttr::Background, false),
        _ => return Ok(()),
    };

    if !realize_basics {
        // GNU `src/xfaces.c:3885-3886`: skip if the frame has no faces yet
        // (e.g. bare unit frames before `face-set-after-frame-defaults`), and
        // only apply window-system color faces on graphical frames.
        let has_gui_faces = eval.frame_manager().get(frame_id).is_some_and(|frame| {
            frame.effective_window_system().is_some()
                && frame
                    .face_hash_table()
                    .as_hash_table()
                    .is_some_and(|table| !table.data.is_empty())
        });
        if !has_gui_faces {
            return Ok(());
        }
    }

    // GNU `update_face_from_frame_parameter' writes the frame-local Lisp face
    // slot directly and then calls `realize_basic_faces' (for `default').  Do
    // not route this derived frame-parameter update back through the public
    // face setter: that gives the frame parameter a second, competing source
    // of authority and skips TTY default-face realization.
    if let Some(vector) =
        ensure_frame_lisp_face_vector(eval, frame_id, face_name, FrameFaceInitial::SelectedBase)
    {
        let value = if new_value.is_string() {
            new_value
        } else {
            // GNU `update_face_from_frame_parameter` stores `Qunspecified`
            // (`src/xfaces.c:3893`), the boot-time object, not a fresh intern.
            super::xfaces::unspecified_face_symbol()
        };
        set_lisp_face_vector_attr(vector, attr, value);
        if realize_basics {
            realize_default_lisp_face_for_frame(eval, frame_id);
        }
        super::xfaces::realization::record_face_change_for(
            eval,
            super::xfaces::realization::FaceChangeScope::Frames(&[frame_id]),
            Some(face_name),
        );
        if realize_basics
            && crate::face::realization::enabled()
            && eval.frame_is_tty_face_target(frame_id)
        {
            // GNU update_face_from_frame_parameter realizes basics immediately,
            // then sets f->face_change: xfaces.c:3894,3910,3936-3945. The next
            // display iterator therefore rebuilds them once more.
            super::xfaces::realization::prepare_runtime_faces_result(eval, frame_id)?;
            let affected = [frame_id];
            let scope = super::xfaces::realization::named_face_change_scope(
                eval,
                "default",
                super::xfaces::realization::FaceChangeScope::Frames(&affected),
            );
            if scope.invalidates(frame_id)
                && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
            {
                frame.face_realization.invalidate();
            }
        }
    }
    Ok(())
}

/// GNU `internal-set-lisp-face-attribute` reflects a small, fixed set of
/// frame-local face attributes back into frame parameters (xfaces.c).  Keep
/// that relationship in one table-shaped function: face state remains the
/// source of the change, while the frame-parameter primitive remains the
/// single publication seam used by frame backends.
pub(crate) fn frame_parameter_for_face_attribute(
    face_name: &str,
    attr: LFaceAttr,
) -> Option<FrameParam> {
    match (face_name, attr) {
        ("default", LFaceAttr::Foreground) => Some(FrameParam::ForegroundColor),
        ("default", LFaceAttr::Background) => Some(FrameParam::BackgroundColor),
        ("border", LFaceAttr::Background) => Some(FrameParam::BorderColor),
        ("cursor", LFaceAttr::Background) => Some(FrameParam::CursorColor),
        ("mouse", LFaceAttr::Background) => Some(FrameParam::MouseColor),
        ("scroll-bar", LFaceAttr::Foreground) if !cfg!(windows) => {
            Some(FrameParam::ScrollBarForeground)
        }
        ("scroll-bar", LFaceAttr::Background) if !cfg!(windows) => {
            Some(FrameParam::ScrollBarBackground)
        }
        _ => None,
    }
}

pub(crate) fn publish_face_attribute_to_frame_parameter(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    parameter: FrameParam,
    value: Value,
) -> Result<(), Flow> {
    // GNU calls Fmodify_frame_parameters directly from xfaces.c.  Preserve
    // that primitive-to-primitive seam: the parameter change is observable,
    // but Lisp advice around `modify-frame-parameters` is not invoked.
    super::frame::builtin_modify_frame_parameters(
        eval,
        &[
            Value::make_frame(frame_id.0),
            Value::list(vec![Value::cons(parameter.symbol(), value)]),
        ],
    )?;
    Ok(())
}

/// Seed the frame's authoritative `default` Lisp face specification
/// from its opened `font-parameter` without mutating Lisp override state.
///
/// GNU keeps the defface for `default` empty and realizes the actual frame
/// font through the face subsystem in C.  Redisplay later derives the runtime
/// face table from this frame-local specification.
pub fn seed_live_frame_default_face_from_frame_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) {
    let Some(font_value) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.frame_font)
        .filter(is_font_object)
    else {
        return;
    };
    seed_live_frame_default_face_from_font(eval, frame_id, font_value);
}

/// The same `set_lface_from_font` + `realize_default_face` write for an
/// already-opened FONT-VALUE, for callers that are not the `font-parameter`
/// frame property (GNU's `set-fontset-font` ASCII-font change).
pub fn seed_live_frame_default_face_from_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    font_value: Value,
) {
    if !is_font_object(&font_value) {
        return;
    }

    let Some(vector) =
        ensure_frame_lisp_face_vector(eval, frame_id, "default", FrameFaceInitial::SelectedBase)
    else {
        return;
    };
    // GNU `set_lface_from_font` receives `f->default_face_done_p` as FORCE_P
    // (src/xfaces.c:6029).  On the first realization an explicitly set face
    // slot survives a font change; once the frame's default face has been
    // realized, the opened font's derived values replace it.
    let force_p = eval
        .frame_manager()
        .get(frame_id)
        .is_some_and(|frame| frame.default_face_done);
    // GNU set_lface_from_font retains the opened object in LFACE_FONT.
    // faces.el clears font-parameter when there was no explicit user request;
    // that request marker cannot own the realized face font.
    set_lisp_face_vector_attr(vector, LFaceAttr::Font, font_value);
    for (attr_name, attr_value) in derived_face_attrs_from_font_value(&font_value) {
        if !force_p
            && super::xfaces::frame_has_explicit_default_font_attr(eval, frame_id, attr_name)
        {
            continue;
        }
        set_lisp_face_vector_attr(vector, attr_name, attr_value);
    }
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        // `realize_default_face` completes the first realization here.
        frame.default_face_done = true;
    }
    super::xfaces::realization::record_face_change_for(
        eval,
        super::xfaces::realization::FaceChangeScope::Frames(&[frame_id]),
        Some("default"),
    );
}

// ---------------------------------------------------------------------------
// Font-spec helpers
// ---------------------------------------------------------------------------

use neovm_value::display_vocab::is_tagged_font_vector;
/// The tag keyword used to identify font-spec vectors: `:font-spec`.
pub use neovm_value::display_vocab::{FONT_ENTITY_TAG, FONT_OBJECT_TAG, FONT_SPEC_TAG};

type OpenedFontMetrics = FontObjectMetrics;

/// GNU font_build_object publishes two different names for one opened font.
struct OpenedFontNames {
    opened: Value,
    full: Value,
}

/// Font-info schema shared by stored font objects and newly opened entities.
/// `OpenedFontMetrics` is this upper alias of the value layer's
/// `FontObjectMetrics`; the schema needs this module's `Value` construction,
/// so it stays upper as an extension trait on the moved type.
trait OpenedFontMetricsExt {
    /// One public font-info schema for stored objects and newly opened entities.
    fn info_vector(self, names: OpenedFontNames, file: Value, capability: Value) -> Value;
    fn from_probe(probe: neovm_eval::emacs_core::eval::FontPxProbeResult) -> Self;
    #[cfg(any(test, feature = "test-support"))]
    fn fallback(pixel_size: i64) -> Self;
}

impl OpenedFontMetricsExt for OpenedFontMetrics {
    fn info_vector(self, names: OpenedFontNames, file: Value, capability: Value) -> Value {
        let fields: [Value; 14] = [
            names.opened,
            names.full,
            Value::fixnum(self.pixel_size),
            Value::fixnum(self.height),
            // These are composition controls, not glyph metrics. GNU's
            // ftfont_open initializes all three to zero independently of ascent.
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(0),
            Value::fixnum(self.max_width),
            Value::fixnum(self.ascent),
            Value::fixnum(self.descent),
            Value::fixnum(self.space_width),
            Value::fixnum(self.average_width),
            file,
            capability,
        ];
        Value::vector(fields.into())
    }

    fn from_probe(probe: neovm_eval::emacs_core::eval::FontPxProbeResult) -> Self {
        Self {
            pixel_size: i64::from(probe.pixel_size),
            height: i64::from(probe.height.max(1)),
            max_width: i64::from(probe.max_width.max(0)),
            ascent: i64::from(probe.ascent.max(0)),
            descent: i64::from(probe.descent.max(0)),
            space_width: i64::from(probe.space_width.max(0)),
            average_width: i64::from(probe.average_width.max(0)),
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    fn fallback(pixel_size: i64) -> Self {
        let pixel_size = pixel_size.max(1);
        let height = pixel_size;
        let average_width = ((pixel_size + 1) / 2).max(1);
        let ascent = ((height * 3 + 2) / 4).max(1);
        Self {
            pixel_size,
            height,
            max_width: average_width,
            ascent,
            descent: (height - ascent).max(0),
            space_width: average_width,
            average_width,
        }
    }
}

#[derive(Clone, Copy)]
struct OpenedFont<'a> {
    data: &'a FontObjectData,
}

impl<'a> OpenedFont<'a> {
    fn decode(value: &'a Value) -> Option<Self> {
        Some(Self {
            data: value.as_font_data()?,
        })
    }

    fn fields(self) -> &'a [Value] {
        self.data.fields.as_slice()
    }

    fn property(self, name: &str) -> Value {
        font_vector_get_flexible(self.fields(), name).unwrap_or(Value::NIL)
    }

    fn otf_capability(self) -> Option<&'a neovm_eval::emacs_core::eval::FontOtfCapability> {
        self.data
            .identity
            .backend
            .has_otf_capability()
            .then(|| self.data.capability.as_deref())
            .flatten()
    }

    fn query_vector(self) -> Value {
        let m = self.data.metrics;
        let capability = self
            .otf_capability()
            .map(otf_capability_to_lisp)
            .unwrap_or(Value::NIL);
        Value::vector(vec![
            self.property("name"),
            self.property("file"),
            Value::fixnum(m.pixel_size),
            Value::fixnum(m.max_width),
            Value::fixnum(m.ascent),
            Value::fixnum(m.descent),
            Value::fixnum(m.space_width),
            Value::fixnum(m.average_width),
            capability,
        ])
    }

    fn info_vector(self) -> Value {
        let capability = self
            .otf_capability()
            .map(otf_capability_to_lisp)
            .unwrap_or(Value::NIL);
        self.data.metrics.info_vector(
            OpenedFontNames {
                opened: self.property("name"),
                full: self.property("full-name"),
            },
            self.property("file"),
            capability,
        )
    }
}

/// Check whether a Value is a `font-spec` opaque pseudovector (`VecLikeType::FontSpec`).
pub(crate) fn is_font_spec(val: &Value) -> bool {
    val.is_font_spec()
}

/// Check whether a value is a complete opened-font pseudovector.
pub(crate) fn is_font_object(val: &Value) -> bool {
    val.is_font_object()
}

/// Check whether a value is represented as a font-entity vector.
pub(crate) fn is_font_entity(val: &Value) -> bool {
    is_tagged_font_vector(val, FONT_ENTITY_TAG)
}

pub(crate) fn is_font(val: &Value) -> bool {
    is_font_spec(val) || is_font_entity(val) || is_font_object(val)
}

#[derive(Clone, Copy)]
pub(crate) enum FontValueFields<'a> {
    Spec(&'a neovm_value::tagged::header::LispValueSlice),
    Vector(&'a neovm_value::tagged::header::LispValueSlice),
    Opened(&'a [Value]),
}

impl<'a> FontValueFields<'a> {
    #[inline]
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Spec(slots) | Self::Vector(slots) => slots.len(),
            Self::Opened(slots) => slots.len(),
        }
    }

    #[inline]
    pub(crate) fn at(self, index: usize) -> Value {
        match self {
            Self::Spec(slots) | Self::Vector(slots) => slots.at(index),
            Self::Opened(slots) => slots[index],
        }
    }

    /// Return all `(key, value)` property pairs stored in this font value.
    ///
    /// For `Spec`, emits each non-nil fixed slot followed by the `FONT_EXTRA_INDEX`
    /// alist entries in oldest-first order (so re-inserting through
    /// `font_spec_from_pairs` preserves the exact alist order).
    pub(crate) fn pairs(self) -> Vec<(Value, Value)> {
        match self {
            Self::Spec(slots) => {
                let mut out = Vec::new();
                for slot in neovm_value::display_vocab::FontSpecSlot::FIXED_SLOTS {
                    let val = slots.at(slot.index());
                    if !val.is_nil() {
                        out.push((Value::keyword(slot.keyword_name()), val));
                    }
                }
                let mut cursor = slots.at(neovm_value::display_vocab::FontSpecSlot::Extra.index());
                while cursor.is_cons() {
                    let pair = cursor.cons_car();
                    if pair.is_cons() {
                        out.push((pair.cons_car(), pair.cons_cdr()));
                    }
                    cursor = cursor.cons_cdr();
                }
                out
            }
            Self::Vector(_) | Self::Opened(_) => {
                let mut out = Vec::new();
                let mut i = 1;
                while i + 1 < self.len() {
                    out.push((self.at(i), self.at(i + 1)));
                    i += 2;
                }
                out
            }
        }
    }
}

impl<'a> From<&'a [Value]> for FontValueFields<'a> {
    #[inline]
    fn from(slots: &'a [Value]) -> Self {
        Self::Opened(slots)
    }
}

impl<'a> From<&'a Vec<Value>> for FontValueFields<'a> {
    #[inline]
    fn from(slots: &'a Vec<Value>) -> Self {
        Self::Opened(slots.as_slice())
    }
}

impl<'a> From<&'a neovm_value::tagged::header::LispValueVec> for FontValueFields<'a> {
    #[inline]
    fn from(slots: &'a neovm_value::tagged::header::LispValueVec) -> Self {
        Self::Opened(slots.as_slice())
    }
}

impl<'a> From<&'a neovm_value::tagged::header::LispValueSlice> for FontValueFields<'a> {
    #[inline]
    fn from(slots: &'a neovm_value::tagged::header::LispValueSlice) -> Self {
        Self::Vector(slots)
    }
}

pub(crate) fn font_value_fields(value: &Value) -> Option<FontValueFields<'_>> {
    match value.kind() {
        ValueKind::Veclike(VecLikeType::FontSpec) => {
            value.as_font_spec_data().map(FontValueFields::Spec)
        }
        ValueKind::Veclike(VecLikeType::Vector) => {
            value.as_vector_data().map(FontValueFields::Vector)
        }
        ValueKind::Veclike(VecLikeType::Font) => {
            OpenedFont::decode(value).map(|font| FontValueFields::Opened(font.fields()))
        }
        _ => None,
    }
}

fn font_extra_key_bytes_and_multibyte(value: Value) -> Result<(&'static [u8], bool), Flow> {
    match value.kind() {
        ValueKind::Nil => Ok((b"nil", false)),
        ValueKind::T => Ok((b"t", false)),
        ValueKind::Symbol(id) => {
            let s = neovm_value::intern::resolve_sym_lisp_string(id);
            Ok((s.as_bytes(), s.is_multibyte()))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), value],
        )),
    }
}

/// Compare two `FONT_EXTRA_INDEX` keys using GNU `Fstring_lessp` semantics
/// (`src/font.c:787`), accepting symbols (`nil`, `t`, keywords, symbols) and
/// strings, and signaling `(wrong-type-argument stringp ...)` otherwise.
fn font_extra_key_lessp(lhs: Value, rhs: Value) -> Result<bool, Flow> {
    fn next_code(bytes: &[u8], multibyte: bool, pos: &mut usize) -> Option<u32> {
        if *pos >= bytes.len() {
            return None;
        }
        if multibyte {
            let (ch, len) = neovm_value::heap_types::decode_declared_multibyte_char(&bytes[*pos..]);
            *pos += len;
            Some(ch.code())
        } else {
            let b = bytes[*pos];
            *pos += 1;
            Some(u32::from(b))
        }
    }

    let lhs_str = lhs.as_lisp_string();
    let rhs_str = rhs.as_lisp_string();
    let (lhs_bytes, lhs_mb) = match lhs_str {
        Some(s) => (s.as_bytes(), s.is_multibyte()),
        None => font_extra_key_bytes_and_multibyte(lhs)?,
    };
    let (rhs_bytes, rhs_mb) = match rhs_str {
        Some(s) => (s.as_bytes(), s.is_multibyte()),
        None => font_extra_key_bytes_and_multibyte(rhs)?,
    };

    let (mut li, mut ri) = (0usize, 0usize);
    loop {
        match (
            next_code(lhs_bytes, lhs_mb, &mut li),
            next_code(rhs_bytes, rhs_mb, &mut ri),
        ) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => return Ok(a < b),
            (None, Some(_)) => return Ok(true),
            (_, None) => return Ok(false),
        }
    }
}

/// Insert or update `(prop . val)` in a `FONT_EXTRA_INDEX` alist while keeping
/// GNU `font_put_extra`'s ascending `Fstring_lessp` key order (`src/font.c:775-801`).
/// Returns `Ok(Some(new_head))` when the alist head changed, or `Ok(None)` when
/// mutated in place.
fn alist_put_extra_sorted(extra: Value, prop: Value, val: Value) -> Result<Option<Value>, Flow> {
    let mut cursor = extra;
    while cursor.is_cons() {
        let pair = cursor.cons_car();
        if pair.is_cons() && eq_value(&pair.cons_car(), &prop) {
            pair.set_cdr(val);
            return Ok(None);
        }
        cursor = cursor.cons_cdr();
    }

    let mut prev = Value::NIL;
    let mut tail = extra;
    while tail.is_cons() {
        let entry = tail.cons_car();
        let entry_key = if entry.is_cons() {
            entry.cons_car()
        } else {
            Value::NIL
        };
        if font_extra_key_lessp(prop, entry_key)? {
            break;
        }
        prev = tail;
        tail = tail.cons_cdr();
    }

    let cell = Value::cons(Value::cons(prop, val), tail);
    if prev.is_nil() {
        Ok(Some(cell))
    } else {
        prev.set_cdr(cell);
        Ok(None)
    }
}

/// Store `(prop . val)` in a `font-spec`'s `FONT_EXTRA_INDEX` alist (GNU
/// `font_put_extra`, `src/font.c:775-801`), keeping GNU's lexical key order.
pub(crate) fn font_spec_put_extra(spec: Value, prop: Value, val: Value) -> EvalResult {
    let extra = spec
        .font_spec_slot(neovm_value::display_vocab::FontSpecSlot::Extra)
        .unwrap_or(Value::NIL);
    if let Some(new_head) = alist_put_extra_sorted(extra, prop, val)? {
        spec.set_font_spec_slot(neovm_value::display_vocab::FontSpecSlot::Extra, new_head);
    }
    Ok(val)
}

/// Store one already-normalized `(prop, val)` pair in a `font-spec` pseudovector,
/// routing built-in fixed properties to their `FontSpecSlot` and everything else
/// to `FontSpecSlot::Extra`.
pub(crate) fn font_spec_put_slot(spec: Value, prop: Value, val: Value) -> EvalResult {
    if let Some(id) = prop.as_bare_keyword_id()
        && let Some(slot) =
            neovm_value::display_vocab::FontSpecSlot::from_keyword_name(resolve_sym(id))
    {
        spec.set_font_spec_slot(slot, val);
        return Ok(val);
    }
    font_spec_put_extra(spec, prop, val)
}

/// Construct a `font-spec` pseudovector from `(key, value)` pairs.
pub(crate) fn font_spec_from_pairs(pairs: impl IntoIterator<Item = (Value, Value)>) -> Value {
    let spec = Value::make_empty_font_spec();
    for (key, val) in pairs {
        let _ = font_spec_put_slot(spec, key, val);
    }
    spec
}

/// Copy parsed `(key, value)` pairs from an internal tagged parser buffer into a
/// `font-spec` pseudovector.
fn font_spec_apply_tagged_elems(spec: Value, elems: &[Value]) {
    let mut i = 1;
    while i + 1 < elems.len() {
        let _ = font_spec_put_slot(spec, elems[i], elems[i + 1]);
        i += 2;
    }
}

/// Extract a property from a font value (`font-spec`, `font-entity`, or `font-object`).
///
/// Property lookup is strict: keys only match if they are exactly equal to
/// `prop` (keyword vs symbol distinction is preserved).
fn font_vector_get<'a>(vec_elems: impl Into<FontValueFields<'a>>, prop: &Value) -> Value {
    let vec_elems = vec_elems.into();
    if let FontValueFields::Spec(slots) = vec_elems {
        if let Some(id) = prop.as_bare_keyword_id()
            && let Some(slot) =
                neovm_value::display_vocab::FontSpecSlot::from_keyword_name(resolve_sym(id))
        {
            return slots.at(slot.index());
        }
        let extra = slots.at(neovm_value::display_vocab::FontSpecSlot::Extra.index());
        return font_object_get_extra(extra, *prop).unwrap_or(Value::NIL);
    }
    // Skip the tag at index 0; scan remaining pairs.
    let mut i = 1;
    while i + 1 < vec_elems.len() {
        if vec_elems.at(i) == *prop {
            return vec_elems.at(i + 1);
        }
        i += 2;
    }
    Value::NIL
}

/// Get a property from a font value while accepting both `family` and `:family`
/// style names for built-in/keyword properties.
pub(crate) fn font_vector_get_flexible<'a>(
    vec_elems: impl Into<FontValueFields<'a>>,
    prop: &str,
) -> Option<Value> {
    let vec_elems = vec_elems.into();
    let prop_norm = prop.strip_prefix(':').unwrap_or(prop);
    if let FontValueFields::Spec(slots) = vec_elems {
        if let Some(slot) = neovm_value::display_vocab::FontSpecSlot::from_keyword_name(prop_norm) {
            let val = slots.at(slot.index());
            return (!val.is_nil()).then_some(val);
        }
        let mut cursor = slots.at(neovm_value::display_vocab::FontSpecSlot::Extra.index());
        while cursor.is_cons() {
            let pair = cursor.cons_car();
            if pair.is_cons()
                && let Some(k) = pair.cons_car().as_bare_keyword_id()
                && resolve_sym(k).strip_prefix(':') == Some(prop_norm)
            {
                return Some(pair.cons_cdr());
            }
            cursor = cursor.cons_cdr();
        }
        return None;
    }
    let mut i = 1;
    while i + 1 < vec_elems.len() {
        let key = vec_elems.at(i);
        // Only single-colon keyword keys (`:family`) match a built-in keyword
        // lookup; plain symbols (`'family`) and multi-colon keys (`::family`)
        // are separate extra properties and must never alias `:family`.
        let Some(k) = key.as_bare_keyword_id() else {
            i += 2;
            continue;
        };
        if resolve_sym(k).strip_prefix(':') == Some(prop_norm) {
            return Some(vec_elems.at(i + 1));
        }
        i += 2;
    }
    None
}

fn font_spec_field_to_string(value: &Value) -> String {
    match value.kind() {
        ValueKind::String => font_string_text(value).expect("checked string"),
        ValueKind::Symbol(id) => resolve_sym(id).to_owned(),
        _ => "*".to_string(),
    }
}

fn xlfd_size_field(size_val: &Value) -> Option<String> {
    match size_val.kind() {
        ValueKind::Fixnum(size) => {
            if size > 0 {
                Some(format!("{}-*", size))
            } else {
                Some("*-*".to_string())
            }
        }
        ValueKind::Float => {
            let f = size_val.xfloat();
            let scaled = f * 10.0;
            if scaled.is_finite() {
                Some(format!("*-{}", scaled.round() as i64))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn fold_xlfd_wildcards(mut name: String) -> String {
    while let Some(pos) = name.find("-*-*") {
        name.replace_range(pos + 1..pos + 3, "");
    }
    name
}

fn normalize_registry_field(value: &Option<Value>) -> String {
    match value {
        None => "*-*".to_string(),
        Some(v) => match v.kind() {
            ValueKind::String => {
                let s = font_string_text(v).expect("checked string");
                if !s.contains('-') {
                    format!("{}-*", s)
                } else {
                    s
                }
            }
            ValueKind::Symbol(id) => {
                let s = resolve_sym(id);
                if !s.contains('-') {
                    format!("{}-*", s)
                } else {
                    s.to_owned()
                }
            }
            _ => "*-*".to_string(),
        },
    }
}

fn sanitize_style_field(value: &Value) -> String {
    match value.kind() {
        ValueKind::Symbol(id) => resolve_sym(id)
            .chars()
            .filter(|ch| *ch != '-' && *ch != '?' && *ch != ',' && *ch != '"')
            .collect(),
        ValueKind::String => {
            let s = font_string_text(value).expect("checked string");
            s.chars()
                .filter(|ch| *ch != '-' && *ch != '?' && *ch != ',' && *ch != '"')
                .collect()
        }
        _ => "*".to_string(),
    }
}

fn spacing_field(value: Option<&Value>) -> String {
    match value {
        None => "*".to_string(),
        Some(v) if v.is_fixnum() => {
            let spacing = v.as_fixnum().unwrap();
            FontSpacing::xlfd_letter_for_gnu_code(spacing)
                .unwrap_or("*")
                .to_string()
        }
        Some(v) => sanitize_style_field(v),
    }
}

fn avg_width_field(value: Option<&Value>) -> String {
    match value {
        Some(v) => match v.kind() {
            ValueKind::Fixnum(n) => n.to_string(),
            ValueKind::String => font_string_text(v).expect("checked string"),
            ValueKind::Symbol(id) => resolve_sym(id).to_owned(),
            _ => "*".to_string(),
        },
        None => "*".to_string(),
    }
}

fn xlfd_pixel_field(size: Option<&Value>) -> String {
    match size {
        Some(value) => xlfd_size_field(value).unwrap_or("*-*".to_string()),
        None => "*-*".to_string(),
    }
}

fn xlfd_resolution_field(dpi: Option<&Value>) -> String {
    match dpi {
        Some(v) if v.is_fixnum() => {
            let size = v.as_fixnum().unwrap();
            format!("{}-{}", size, size)
        }
        _ => "*-*".to_string(),
    }
}

fn xlfd_fields_from_font_vector<'a>(
    v: impl Into<FontValueFields<'a>>,
) -> (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    String,
) {
    let v = v.into();
    let foundry = font_vector_get_flexible(v, "foundry")
        .map(|value| font_spec_field_to_string(&value))
        .unwrap_or_else(|| "*".to_string());
    let family = font_vector_get_flexible(v, "family")
        .map(|value| font_spec_field_to_string(&value))
        .unwrap_or_else(|| "*".to_string());
    let weight = font_vector_get_flexible(v, "weight")
        .map(|value| sanitize_style_field(&value))
        .unwrap_or_else(|| "*".to_string());
    let slant = font_vector_get_flexible(v, "slant")
        .map(|value| sanitize_style_field(&value))
        .unwrap_or_else(|| "*".to_string());
    let set_width = font_vector_get_flexible(v, "set-width")
        .or_else(|| font_vector_get_flexible(v, "setwidth"))
        .or_else(|| font_vector_get_flexible(v, "width"))
        .map(|value| font_spec_field_to_string(&value))
        .unwrap_or_else(|| "*".to_string());
    let adstyle = font_vector_get_flexible(v, "adstyle")
        .map(|value| font_spec_field_to_string(&value))
        .unwrap_or_else(|| "*".to_string());

    let size = font_vector_get_flexible(v, "size");
    let dpi = font_vector_get_flexible(v, "dpi");
    let spacing = font_vector_get_flexible(v, "spacing");
    let avg_width = font_vector_get_flexible(v, "avgwidth")
        .or_else(|| font_vector_get_flexible(v, "average_width"))
        .or_else(|| font_vector_get_flexible(v, "avg_width"))
        .or_else(|| font_vector_get_flexible(v, "avg-width"));
    let registry = font_vector_get_flexible(v, "registry");

    let pixel = xlfd_pixel_field(size.as_ref());
    let resx = xlfd_resolution_field(dpi.as_ref());
    let spacing = spacing_field(spacing.as_ref());
    let avg_width = avg_width_field(avg_width.as_ref());
    let registry = normalize_registry_field(&registry);

    (
        foundry, family, weight, slant, set_width, adstyle, pixel, resx, spacing, avg_width,
        registry,
    )
}

fn invalid_font_property(prop: &Value, val: &Value) -> Flow {
    signal(
        "error",
        vec![
            Value::string("invalid font property"),
            Value::cons(*prop, *val),
        ],
    )
}

fn font_style_table_for_key(key: &str) -> Option<&'static [(i64, &'static [&'static str])]> {
    match key {
        "weight" => Some(FONT_WEIGHT_STYLE_TABLE),
        "slant" => Some(FONT_SLANT_STYLE_TABLE),
        "width" => Some(FONT_WIDTH_STYLE_TABLE),
        _ => None,
    }
}

/// GNU `font_style_symbolic (font, prop, for_face=true)` (font.c:471-490):
/// canonicalize a stored weight/slant/width symbol to the first ("preferred")
/// name of its style-table row -- the value behind `AREF (elt, 1)`, i.e.
/// `names[0]`. This is what `Ffont_face_attributes` uses (heavy -> black,
/// ultra-bold -> extra-bold, normal -> regular). `font-get`/`font-spec`
/// storage keep the matched alias verbatim (`for_face=false`), so this is
/// applied only at the face-read boundary. Returns `None` for a symbol that is
/// not a known style word.
fn font_style_canonical_for_face(key: &str, name: &str) -> Option<&'static str> {
    let table = font_style_table_for_key(key)?;
    table
        .iter()
        .find(|(_, names)| names.iter().any(|alias| alias.eq_ignore_ascii_case(name)))
        .and_then(|(_, names)| names.first().copied())
}

fn font_style_symbol_from_gnu_code(
    table: &'static [(i64, &'static [&'static str])],
    code: i64,
) -> Option<&'static str> {
    let code = u16::try_from(code).ok()?;
    let numeric = i64::from(code >> 8);
    let row = usize::from((code >> 4) & 0x0f);
    let alias = usize::from(code & 0x0f);
    let (row_numeric, names) = table.get(row)?;
    if *row_numeric == numeric {
        names.get(alias).copied()
    } else {
        None
    }
}

fn font_style_symbol_from_name(
    table: &'static [(i64, &'static [&'static str])],
    name: &str,
) -> Option<&'static str> {
    table
        .iter()
        .flat_map(|(_, names)| names.iter().copied())
        .find(|candidate| *candidate == name)
        .or_else(|| {
            table
                .iter()
                .flat_map(|(_, names)| names.iter().copied())
                .find(|candidate| candidate.eq_ignore_ascii_case(name))
        })
}

fn validate_font_style_prop(key: &str, prop: &Value, val: &Value) -> EvalResult {
    if val.is_nil() {
        return Ok(*val);
    }
    match val.kind() {
        ValueKind::Symbol(id) => {
            let name = resolve_sym(id);
            font_style_table_for_key(key)
                .and_then(|table| font_style_symbol_from_name(table, name))
                .map(Value::symbol)
                .ok_or_else(|| invalid_font_property(prop, val))
        }
        ValueKind::Fixnum(n) => font_style_table_for_key(key)
            .and_then(|table| font_style_symbol_from_gnu_code(table, n))
            .map(Value::symbol)
            .ok_or_else(|| invalid_font_property(prop, val)),
        _ => Err(invalid_font_property(prop, val)),
    }
}

fn validate_non_negative_font_prop(prop: &Value, val: &Value) -> EvalResult {
    if val.is_nil()
        || matches!(val.kind(), ValueKind::Fixnum(n) if n >= 0)
        || matches!(val.kind(), ValueKind::Float if val.xfloat() >= 0.0)
    {
        Ok(*val)
    } else {
        Err(invalid_font_property(prop, val))
    }
}

fn validate_spacing_font_prop(prop: &Value, val: &Value) -> EvalResult {
    if val.is_nil() {
        return Ok(*val);
    }
    match val.kind() {
        ValueKind::Fixnum(n) if (0..=FontSpacing::MAX_GNU_CODE).contains(&n) => Ok(*val),
        ValueKind::Symbol(id) => FontSpacing::from_symbol_name(resolve_sym(id))
            .map(|spacing| Value::fixnum(i64::from(spacing.gnu_code())))
            .ok_or_else(|| invalid_font_property(prop, val)),
        _ => Err(invalid_font_property(prop, val)),
    }
}

fn normalize_font_prop_value(prop: &Value, val: &Value) -> EvalResult {
    // GNU `font_prop_validate` returns VAL unchanged when it is nil, before
    // dispatching to any property validator.
    if val.is_nil() {
        return Ok(*val);
    }
    // Only single-colon keyword keys (`:family`, `:weight`, `:lang`, etc.) have
    // built-in validators in GNU `font_prop_validate`; plain symbols (`'family`),
    // multi-colon keys (`::family`), and `t` are arbitrary extra properties
    // stored verbatim.
    let Some(id) = prop.as_bare_keyword_id() else {
        return Ok(*val);
    };
    let key = resolve_sym(id).strip_prefix(':').unwrap_or("");

    match key {
        "family" | "foundry" | "lang" | "adstyle" | "type" | "script" => match val.kind() {
            ValueKind::String => font_string_text(val)
                .map(|text| Value::from_sym_id(intern(&text)))
                .map(Ok)
                .unwrap_or(Ok(*val)),
            ValueKind::Symbol(_) | ValueKind::Nil => Ok(*val),
            _ => Err(invalid_font_property(prop, val)),
        },
        "registry" => match val.kind() {
            ValueKind::String => font_string_text(val)
                .map(|text| Value::from_sym_id(intern(&text.to_ascii_lowercase())))
                .map(Ok)
                .unwrap_or(Ok(*val)),
            ValueKind::Symbol(id) => Ok(Value::from_sym_id(intern(
                &resolve_sym(id).to_ascii_lowercase(),
            ))),
            ValueKind::Nil => Ok(*val),
            _ => Err(invalid_font_property(prop, val)),
        },
        "weight" | "slant" | "width" => validate_font_style_prop(key, prop, val),
        "size" | "dpi" | "avgwidth" | "average-width" | "avg-width" => {
            validate_non_negative_font_prop(prop, val)
        }
        "spacing" => validate_spacing_font_prop(prop, val),
        "otf" => validate_otf_font_prop(prop, val),
        _ => Ok(*val),
    }
}

/// GNU `font_prop_validate_otf` (`src/font.c`):
/// `VAL = (SCRIPT [LANGSYS [GSUB-FEATURES [GPOS-FEATURES]]])` where every
/// feature list is `(FEATURE ... [nil FEATURE ...])` and every element is a
/// symbol (GNU's `SYMBOLP` also accepts nil). The value is stored verbatim;
/// only a malformed shape is an invalid font property.
///
/// GNU's second slot check re-tests `XCAR (val)` rather than the langsys
/// element, so any cons in the LANGSYS position is accepted. That quirk is
/// reproduced deliberately: a font spec GNU accepts must be accepted here.
fn validate_otf_font_prop(prop: &Value, val: &Value) -> EvalResult {
    let is_symbol_or_nil =
        |value: &Value| matches!(value.kind(), ValueKind::Symbol(_) | ValueKind::Nil);
    if !val.is_cons() || !is_symbol_or_nil(&val.cons_car()) {
        return Err(invalid_font_property(prop, val));
    }
    let mut tail = val.cons_cdr();
    if tail.is_nil() {
        return Ok(*val);
    }
    if !tail.is_cons() {
        return Err(invalid_font_property(prop, val));
    }
    for _ in 0..2 {
        tail = tail.cons_cdr();
        if tail.is_nil() {
            return Ok(*val);
        }
        if !tail.is_cons() {
            return Err(invalid_font_property(prop, val));
        }
        let mut item = tail.cons_car();
        while item.is_cons() {
            if !is_symbol_or_nil(&item.cons_car()) {
                return Err(invalid_font_property(prop, val));
            }
            item = item.cons_cdr();
        }
        if !item.is_nil() {
            return Err(invalid_font_property(prop, val));
        }
    }
    Ok(*val)
}

// ===========================================================================
// Font name parsing (fontconfig / XLFD)
//
// Ports GNU Emacs `font_parse_name` (src/font.c) which dispatches between
// `font_parse_xlfd` (names starting with '-' or containing '*'/'?') and
// `font_parse_fcname` (fontconfig "Family-Size:key=val" names).  The parsed
// properties are stored into a font-spec property vector using keyword keys,
// matching the layout produced by `font-spec`/`font-put`.
// ===========================================================================

/// Set a basic font-spec property (`:family`, `:size`, etc.) on a property
/// vector, replacing any existing entry.  Mirrors GNU's `ASET (font, IDX, val)`.
/// Intern a dynamically named keyword. GNU interns the property names it
/// parses from font specs (font.c), so these keywords are obarray members.
fn keyword_name_value(name: &str) -> Value {
    let canonical = if name.starts_with(':') {
        name.to_string()
    } else {
        format!(":{name}")
    };
    Value::from_kw_id(intern(&canonical))
}

fn font_parse_set(elems: &mut Vec<Value>, key: &str, val: Value) {
    let prop = keyword_name_value(key);
    let mut i = 1;
    while i + 1 < elems.len() {
        if elems[i]
            .as_bare_symbol_name()
            .map(|name| name.trim_start_matches(':'))
            == Some(key)
        {
            elems[i + 1] = val;
            return;
        }
        i += 2;
    }
    elems.push(prop);
    elems.push(val);
}

/// Canonicalize and store a weight/slant/width style word the way GNU's
/// `FONT_SET_STYLE` does: look the word up in the style table and store the
/// canonical symbol (neomacs stores the symbol; `font-face-attributes` reads it
/// back directly, matching GNU's `font_style_symbolic`).
fn font_parse_set_style(elems: &mut Vec<Value>, key: &str, word: &str) {
    if let Some(name) =
        font_style_table_for_key(key).and_then(|table| font_style_symbol_from_name(table, word))
    {
        font_parse_set(elems, key, Value::from_sym_id(intern(name)));
    }
}

/// Try to interpret a fontconfig property word as a weight, slant or spacing
/// keyword (the bare-word case from GNU `font_parse_fcname`).
fn font_parse_fcname_enum_word(elems: &mut Vec<Value>, word: &str) {
    match word {
        "thin" | "ultra-light" | "light" | "semi-light" | "book" | "medium" | "normal"
        | "semibold" | "demibold" | "bold" | "ultra-bold" | "black" | "heavy" | "ultra-heavy" => {
            font_parse_set_style(elems, "weight", word);
        }
        "roman" | "italic" | "oblique" => {
            font_parse_set_style(elems, "slant", word);
        }
        "charcell" => font_parse_set(elems, "spacing", Value::fixnum(110)),
        "mono" => font_parse_set(elems, "spacing", Value::fixnum(100)),
        "proportional" => font_parse_set(elems, "spacing", Value::fixnum(0)),
        _ => {}
    }
}

/// Store a `key=val` fontconfig property.  Recognized keys map to basic
/// font-spec slots; unknown keys are dropped (GNU would route them to the
/// font driver's `filter_properties`, which has no effect on a bare spec).
fn font_parse_fcname_keyval(
    elems: &mut Vec<Value>,
    key: &str,
    val: &str,
    intern_name: FontNameInterner<'_>,
) {
    match key {
        "pixelsize" => {
            if let Ok(n) = val.parse::<i64>()
                && n >= 0
            {
                font_parse_set(elems, "size", Value::fixnum(n));
            }
        }
        "size" => {
            // GNU `font_parse_fcname` (`src/font.c:1753-1767`) validates
            // `:size=N` through `font_intern_prop(..., 0)` +
            // `font_prop_validate_non_neg`, so an integer literal like
            // `:size=13` is a pixel size (fixnum 13), not float points.
            if let Ok(n) = val.parse::<i64>()
                && n >= 0
            {
                font_parse_set(elems, "size", Value::fixnum(n));
            } else if let Ok(f) = val.parse::<f64>()
                && f.is_finite()
                && f >= 0.0
            {
                font_parse_set(elems, "size", Value::make_float(f));
            }
        }
        "weight" | "slant" | "width" => font_parse_set_style(elems, key, val),
        "spacing" => {
            if let Some(spacing) = FontSpacing::from_symbol_name(val) {
                font_parse_set(
                    elems,
                    "spacing",
                    Value::fixnum(i64::from(spacing.gnu_code())),
                );
            } else if let Ok(n) = val.parse::<i64>() {
                font_parse_set(elems, "spacing", Value::fixnum(n));
            }
        }
        "foundry" | "family" | "adstyle" | "lang" | "script" => {
            font_parse_set(elems, key, Value::from_sym_id(intern_name(val)));
        }
        "registry" => font_parse_set(
            elems,
            "registry",
            Value::from_sym_id(intern((val.to_ascii_lowercase()).as_ref())),
        ),
        "dpi" => {
            if let Ok(n) = val.parse::<i64>() {
                font_parse_set(elems, "dpi", Value::fixnum(n));
            }
        }
        _ => {}
    }
}

/// Port of GNU `font_parse_fcname` (src/font.c): parse a fontconfig-style name
/// such as `"Monospace-10"`, `"Family:weight=bold"`, or `"Family-12:bold"` into
/// font-spec properties.  Returns `false` on an empty name (GNU `-1`).
fn font_parse_fcname(
    elems: &mut Vec<Value>,
    name: &str,
    intern_name: FontNameInterner<'_>,
) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = name.as_bytes();
    let mut family_end: Option<usize> = None;
    let mut size_beg: Option<usize> = None;
    let mut props_beg: Option<usize> = None;

    // Scan forward for the first ':' (property data) or a '-NN[.NN]' size run.
    let mut p = 0;
    while p < bytes.len() {
        let c = bytes[p];
        if c == b'\\' && p + 1 < bytes.len() {
            p += 2;
            continue;
        } else if c == b':' {
            props_beg = Some(p);
            family_end = Some(p);
            break;
        } else if c == b'-' {
            // Everything up to the next ':' must be digits (and at most one '.').
            let mut decimal = false;
            let mut size_found = true;
            let mut q = p + 1;
            while q < bytes.len() && bytes[q] != b':' {
                let cq = bytes[q];
                if !cq.is_ascii_digit() {
                    if cq != b'.' || decimal {
                        size_found = false;
                        break;
                    }
                    decimal = true;
                }
                q += 1;
            }
            // GNU requires at least one char after '-' to count as a size.
            if size_found && q > p + 1 {
                family_end = Some(p);
                size_beg = Some(p + 1);
                break;
            }
        }
        p += 1;
    }

    let Some(family_end) = family_end else {
        // No size and no property data: a plain family name (possibly GTK-style
        // with trailing style words / size separated by spaces).
        return font_parse_fcname_plain(elems, name, intern_name);
    };

    // Family.
    if family_end > 0 {
        let family = unescape_fcname(&name[..family_end]);
        font_parse_set(elems, "family", Value::from_sym_id(intern_name(&family)));
    }

    // Point size (stored as a float, matching GNU `make_float`).
    if let Some(size_beg) = size_beg {
        // Read the numeric run starting at size_beg.
        let rest = &name[size_beg..];
        let end = rest.find(':').unwrap_or(rest.len());
        let size_str = &rest[..end];
        if let Ok(f) = size_str.parse::<f64>() {
            font_parse_set(elems, "size", Value::make_float(f));
        }
        // If a ':' follows the size, properties start there.
        if size_beg + end < bytes.len() && bytes[size_beg + end] == b':' {
            props_beg = Some(size_beg + end);
        }
    }

    // Parse ":KEY=VAL" / ":enumword" properties.
    if let Some(props_beg) = props_beg {
        for segment in name[props_beg..].split(':') {
            if segment.is_empty() {
                continue;
            }
            if let Some(eq) = segment.find('=') {
                let key = &segment[..eq];
                let val = &segment[eq + 1..];
                font_parse_fcname_keyval(elems, key, val, intern_name);
            } else {
                font_parse_fcname_enum_word(elems, segment);
            }
        }
    }

    true
}

/// Strip fontconfig quoting backslashes from a family name.
fn unescape_fcname(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// GTK / plain fontconfig name with no size or property delimiters, e.g.
/// `"Monospace"`, `"DejaVu Sans Bold 12"`.  Ported from the `else` branch of
/// GNU `font_parse_fcname`: scan backwards for a numeric size, then for known
/// style words, the remainder being the family.
fn font_parse_fcname_plain(
    elems: &mut Vec<Value>,
    name: &str,
    intern_name: FontNameInterner<'_>,
) -> bool {
    let bytes = name.as_bytes();
    let len = bytes.len();

    // Scan backwards for a trailing numeric size (preceded by a space or BOS).
    let mut p = len;
    let mut size: Option<f64> = None;
    {
        let mut i = len;
        while i > 0 && bytes[i - 1].is_ascii_digit() {
            i -= 1;
        }
        if i < len
            && (i == 0 || bytes[i - 1] == b' ')
            && let Ok(f) = name[i..].parse::<f64>()
        {
            size = Some(f);
            // Drop the size (and a preceding space) from the family scan.
            p = if i > 0 { i - 1 } else { i };
        }
    }

    // Scan backwards over space-separated words, recognizing style keywords.
    let mut weight: Option<&str> = None;
    let mut slant: Option<&str> = None;
    let mut width: Option<&str> = None;
    let mut family_end = p;
    while p > 0 {
        // Find the start of the current word.
        let mut q = p;
        while q > 0 {
            if q > 1 && bytes[q - 2] == b'\\' {
                q -= 1;
            } else if bytes[q - 1] == b' ' {
                break;
            }
            q -= 1;
        }
        let word = &name[q..p];
        let matched = match word {
            "Ultra-Light" => {
                weight.get_or_insert("ultra-light");
                true
            }
            "Light" => {
                weight.get_or_insert("light");
                true
            }
            "Book" => {
                weight.get_or_insert("book");
                true
            }
            "Medium" => {
                weight.get_or_insert("medium");
                true
            }
            "Semi-Bold" => {
                weight.get_or_insert("semi-bold");
                true
            }
            "Bold" => {
                weight.get_or_insert("bold");
                true
            }
            "Italic" => {
                slant.get_or_insert("italic");
                true
            }
            "Oblique" => {
                slant.get_or_insert("oblique");
                true
            }
            "Semi-Condensed" => {
                width.get_or_insert("semi-condensed");
                true
            }
            "Condensed" => {
                width.get_or_insert("condensed");
                true
            }
            _ => false,
        };
        if !matched {
            family_end = p;
            break;
        }
        // Move past the space before this word.
        p = if q > 0 { q - 1 } else { 0 };
        family_end = q;
        if q == 0 {
            break;
        }
    }

    if family_end > 0 {
        font_parse_set(
            elems,
            "family",
            Value::from_sym_id(intern_name(&unescape_fcname(&name[..family_end]))),
        );
    }
    if let Some(f) = size {
        font_parse_set(elems, "size", Value::make_float(f));
    }
    if let Some(w) = weight {
        font_parse_set_style(elems, "weight", w);
    }
    if let Some(s) = slant {
        font_parse_set_style(elems, "slant", s);
    }
    if let Some(w) = width {
        font_parse_set_style(elems, "width", w);
    }
    true
}

/// XLFD field indices (GNU `enum xlfd_field_index`).
const XLFD_FOUNDRY: usize = 0;
const XLFD_FAMILY: usize = 1;
const XLFD_WEIGHT: usize = 2;
const XLFD_SLANT: usize = 3;
const XLFD_SWIDTH: usize = 4;
const XLFD_ADSTYLE: usize = 5;
const XLFD_PIXEL: usize = 6;
const XLFD_POINT: usize = 7;
const XLFD_RESX: usize = 8;
const XLFD_RESY: usize = 9;
const XLFD_SPACING: usize = 10;
const XLFD_AVGWIDTH: usize = 11;
const XLFD_REGISTRY: usize = 12;
const XLFD_ENCODING: usize = 13;
const XLFD_LAST: usize = 14;

mod xlfd_fields;

/// GNU first parses ordinary XLFD fields, expands abbreviated wildcard
/// fields by their contents, and retries surplus dashes as a family name.
fn font_parse_xlfd(
    elems: &mut Vec<Value>,
    name: &str,
    intern_name: FontNameInterner<'_>,
) -> Result<bool, Flow> {
    for retry_family in [false, true] {
        if retry_family && name.bytes().filter(|byte| *byte == b'-').count() <= XLFD_LAST {
            break;
        }
        let Some(fields) = xlfd_fields::fields(name, retry_family)? else {
            continue;
        };
        let mut parsed = elems.clone();
        if font_parse_xlfd_fields(&mut parsed, &fields, intern_name)? {
            *elems = parsed;
            return Ok(true);
        }
    }
    Ok(false)
}

fn font_parse_xlfd_fields(
    elems: &mut Vec<Value>,
    fields: &xlfd_fields::ParsedXlfdFields,
    intern_name: FontNameInterner<'_>,
) -> Result<bool, Flow> {
    let (f, abbreviated) = match fields {
        xlfd_fields::ParsedXlfdFields::Complete(fields) => (fields, false),
        xlfd_fields::ParsedXlfdFields::Abbreviated(fields) => (fields, true),
    };
    let intern_field = |idx: usize| -> &str { &f[idx] };
    let numeric = xlfd_fields::number;

    // GNU overwrites these slots even when a replacement name has wildcards.
    for (index, key) in [(XLFD_FOUNDRY, "foundry"), (XLFD_FAMILY, "family")] {
        let value = if f[index] == "*" {
            Value::NIL
        } else {
            Value::from_sym_id(intern_name(&f[index]))
        };
        font_parse_set(elems, key, value);
    }

    // Weight / slant / width style fields.
    for (xlfd_idx, key) in [
        (XLFD_WEIGHT, "weight"),
        (XLFD_SLANT, "slant"),
        (XLFD_SWIDTH, "width"),
    ] {
        let word = intern_field(xlfd_idx);
        if word != "*" {
            let Some(style) = font_style_table_for_key(key)
                .and_then(|table| font_style_symbol_from_name(table, word))
            else {
                return Ok(false);
            };
            font_parse_set(elems, key, Value::from_sym_id(intern(style)));
        }
    }

    // Adstyle: GNU stores the interned field unconditionally for a fully
    // specified XLFD (an empty field becomes the empty symbol `##`).
    let adstyle = intern_field(XLFD_ADSTYLE);
    font_parse_set(
        elems,
        "adstyle",
        if adstyle == "*" {
            Value::NIL
        } else {
            Value::from_sym_id(intern_name(adstyle))
        },
    );

    // Registry-encoding: "registry-encoding" combined.
    let registry = intern_field(XLFD_REGISTRY);
    let encoding = intern_field(XLFD_ENCODING);
    if !(registry == "*" && encoding == "*") {
        let combined = format!("{registry}-{encoding}");
        font_parse_set(
            elems,
            "registry",
            Value::from_sym_id(intern_name(&combined)),
        );
    } else if !abbreviated {
        // The abbreviated path retains an earlier registry when both fields
        // are unspecified; the complete path writes nil unconditionally.
        font_parse_set(elems, "registry", Value::NIL);
    }

    // Size: prefer pixel size (fixnum), else point size / 10 (float).
    let pixel = intern_field(XLFD_PIXEL);
    if !abbreviated && let Some(px) = xlfd_fields::matrix_size(pixel).filter(|size| *size >= 0) {
        font_parse_set(elems, "size", Value::fixnum(px));
    } else if let Some(px) = numeric(pixel)? {
        font_parse_set(elems, "size", Value::fixnum(px));
    } else {
        let point = intern_field(XLFD_POINT);
        if !abbreviated && let Some(pt) = xlfd_fields::matrix_size(point).filter(|size| *size >= 0)
        {
            font_parse_set(elems, "size", Value::make_float(pt as f64));
        } else if !abbreviated && let Some(size) = xlfd_fields::complete_point_size(point) {
            font_parse_set(elems, "size", Value::make_float(size));
        } else if abbreviated && let Some(pt) = numeric(point)? {
            font_parse_set(elems, "size", Value::make_float(pt as f64 / 10.0));
        }
    }

    // DPI (resolution-y).
    let resy = intern_field(XLFD_RESY);
    if !abbreviated || numeric(intern_field(XLFD_RESX))?.is_some() {
        if let Some(dpi) = numeric(resy)? {
            font_parse_set(elems, "dpi", Value::fixnum(dpi));
        } else if resy == "*" {
            font_parse_set(elems, "dpi", Value::NIL);
        } else if !abbreviated {
            return Ok(false);
        }
    }
    // Spacing letter (p/d/m/c).
    let spacing = intern_field(XLFD_SPACING);
    if spacing != "*" {
        let value = numeric(spacing)?
            .filter(|value| *value <= FontSpacing::MAX_GNU_CODE)
            .or_else(|| {
                (spacing.len() == 1)
                    .then(|| {
                        FontSpacing::from_symbol_name(&spacing.to_ascii_lowercase())
                            .map(|value| i64::from(value.gnu_code()))
                    })
                    .flatten()
            });
        let Some(value) = value else {
            return Ok(false);
        };
        font_parse_set(elems, "spacing", Value::fixnum(value));
    }

    // Average width.
    let avg = intern_field(XLFD_AVGWIDTH).trim_start_matches('~');
    if let Some(n) = numeric(avg)? {
        font_parse_set(elems, "avgwidth", Value::fixnum(n));
    } else if !abbreviated {
        if avg != "*" {
            return Ok(false);
        }
        font_parse_set(elems, "avgwidth", Value::NIL);
    }

    Ok(true)
}

/// Interns a name property read from a font NAME's text (family, foundry,
/// adstyle, registry, language, script): GNU `font_intern_prop`.
pub(crate) type FontNameInterner<'a> = &'a dyn Fn(&str) -> SymId;

fn intern_font_name_text(text: &str) -> SymId {
    intern(text)
}

/// Port of GNU `font_parse_name` (src/font.c): dispatch a font NAME string to
/// the XLFD or fontconfig parser and store the parsed properties into ELEMS
/// (a font-spec property vector).  Returns `false` if the name cannot be parsed.
fn font_parse_name(elems: &mut Vec<Value>, name: &str) -> Result<bool, Flow> {
    font_parse_name_with(elems, name, &intern_font_name_text)
}

/// [`font_parse_name`] with the interner that names the properties read from
/// NAME. A NAME that is a view of Lisp string bytes interns them over those
/// bytes ([`font_parse_name_value`]).
fn font_parse_name_with(
    elems: &mut Vec<Value>,
    name: &str,
    intern_name: FontNameInterner<'_>,
) -> Result<bool, Flow> {
    if name.starts_with('-') || name.contains('*') || name.contains('?') {
        font_parse_xlfd(elems, name, intern_name)
    } else {
        Ok(font_parse_fcname(elems, name, intern_name))
    }
}

/// GNU `Ffont_spec (:name NAME)`, the one reader of a font NAME in Lisp: the
/// name is parsed into ELEMS' basic slots by [`font_parse_name`] and recorded
/// under `:name`. Returns `false` when the name cannot be parsed.
///
/// GNU reads a Lisp string's bytes. NAME is viewed as one character per byte
/// for the parser, which only tells ASCII delimiters, digits and keywords
/// apart, and every property it names is interned over the real bytes, so a
/// raw-byte family keeps its bytes instead of a lossy replacement character.
#[doc(hidden)]
pub(crate) fn font_parse_name_value(elems: &mut Vec<Value>, name: &Value) -> Result<bool, Flow> {
    let Some(lisp_string) = name.as_lisp_string() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), *name],
        ));
    };
    let multibyte = lisp_string.is_multibyte();
    let intern_name = |text: &str| {
        let bytes = latin1_bytes(text);
        let lisp_string = if multibyte {
            LispString::from_emacs_bytes(bytes)
        } else {
            LispString::from_unibyte(bytes)
        };
        neovm_value::intern::intern_lisp_string(&lisp_string)
    };
    font_parse_name_with(elems, &latin1_view(lisp_string.as_bytes()), &intern_name)
}

/// One character per byte of a font name: a lossless view for the ASCII-only
/// structure of [`font_parse_name_with`].
fn latin1_view(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

/// The bytes behind a slice of a [`latin1_view`] string.
fn latin1_bytes(text: &str) -> Vec<u8> {
    text.chars()
        .map(|character| character as u32 as u8)
        .collect()
}

/// Build a literal font-spec constraining only `:family`, never parsed as a
/// font-name selector (so families containing digits like `"Mono 12"` keep
/// their full name and leave `:size` unspecified).
pub(crate) fn font_spec_for_family(family: &str) -> Value {
    let spec = Value::make_empty_font_spec();
    spec.set_font_spec_slot(
        neovm_value::display_vocab::FontSpecSlot::Family,
        Value::from_sym_id(intern(family)),
    );
    spec
}

/// Build a font-spec from a font NAME string (GNU `font_spec_from_name`):
/// parse NAME, then record it under `:name`.  Returns `None` on parse failure.
pub(crate) fn font_spec_from_name(name: &str) -> Result<Option<Value>, Flow> {
    let mut elems = vec![Value::keyword(FONT_SPEC_TAG)];
    if !font_parse_name(&mut elems, name)? {
        return Ok(None);
    }
    let spec = Value::make_empty_font_spec();
    font_spec_apply_tagged_elems(spec, &elems);
    let _ = font_spec_put_extra(
        spec,
        Value::keyword("name"),
        Value::string(name.to_string()),
    );
    Ok(Some(spec))
}

/// `(font-face-attributes FONT &optional FRAME)` -- return a plist of face
/// attributes generated by FONT.  Port of GNU `Ffont_face_attributes`
/// (src/font.c): FONT may be a font name string (parsed via
/// `font_spec_from_name`), a font-spec, font-entity, or font-object.  The result
/// is `(:family F :height H :weight W :slant S :width WD)` with absent keys
/// omitted.
pub(crate) fn font_face_attributes(args: &[Value]) -> EvalResult {
    expect_min_args("font-face-attributes", &args, 1)?;
    expect_max_args("font-face-attributes", &args, 2)?;

    let font = if args[0].is_string() {
        let name = font_string_text(&args[0]).unwrap_or_default();
        match font_spec_from_name(&name)? {
            Some(spec) => spec,
            None => {
                return Err(neovm_value::error::signal_error_with_arg(
                    "Invalid font name",
                    args[0],
                ));
            }
        }
    } else if is_font(&args[0]) {
        args[0]
    } else {
        return Err(neovm_value::error::signal_error_with_arg(
            "Invalid font object",
            args[0],
        ));
    };

    let elems = font_value_fields(&font).expect("validated font values expose property slots");
    let mut plist: Vec<Value> = Vec::with_capacity(10);

    // :family (symbol name -> string).
    if let Some(family) = font_vector_get_flexible(elems, "family")
        && !family.is_nil()
    {
        let family_str = match family.kind() {
            ValueKind::Symbol(id) => Value::string(resolve_sym(id).to_owned()),
            ValueKind::String => family,
            _ => Value::NIL,
        };
        if !family_str.is_nil() {
            plist.push(Value::keyword("family"));
            plist.push(family_str);
        }
    }

    // :height -- GNU maps the font size to a face height (10 * point size).
    // A fixnum size is a pixel size converted via PIXEL_TO_POINT; with no
    // display DPI here we follow GNU's float path (point size) for parsed
    // names, where size is stored as a float.
    if let Some(size) = font_vector_get_flexible(elems, "size") {
        match size.kind() {
            ValueKind::Float => {
                let pts = size.xfloat();
                if pts > 0.0 {
                    plist.push(Value::keyword("height"));
                    plist.push(Value::fixnum(10 * (pts as i64)));
                }
            }
            ValueKind::Fixnum(px) if px > 0 => {
                // Pixel size: GNU converts via the frame resolution.  Without a
                // live display we approximate point size == pixel size (the
                // common 72-dpi identity used in batch contexts).
                plist.push(Value::keyword("height"));
                plist.push(Value::fixnum(px * 10));
            }
            _ => {}
        }
    }

    // :weight / :slant / :width -- GNU `Ffont_face_attributes` reads these via
    // the FONT_*_FOR_FACE macros (font_style_symbolic with for_face=true), which
    // canonicalize the stored alias to its row's preferred name
    // (heavy -> black, ultra-bold -> extra-bold, normal -> regular). The
    // storage path keeps the alias verbatim (matching `font-get`), so the
    // canonicalization happens here, at the face-read boundary.
    for key in ["weight", "slant", "width"] {
        if let Some(val) = font_vector_get_flexible(elems, key)
            && !val.is_nil()
        {
            let canonical = val
                .as_bare_symbol_name()
                .and_then(|name| font_style_canonical_for_face(key, name))
                .map(Value::symbol)
                .unwrap_or(val);
            plist.push(Value::keyword(key));
            plist.push(canonical);
        }
    }

    Ok(Value::list(plist))
}

// ===========================================================================
// Font builtins (pure)
// ===========================================================================

/// `(fontp OBJECT &optional EXTRA-TYPE)` -- return t if OBJECT is a font-spec,
/// font-entity, or font-object.  We represent all of these as tagged vectors
/// with `:font-spec` keyword at position 0.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn fontp(args: &[Value]) -> EvalResult {
    expect_max_args("fontp", &args, 2)?;
    expect_min_args("fontp", &args, 1)?;
    let object = &args[0];
    let extra_type = args.get(1).copied().unwrap_or(Value::NIL);
    let value = if extra_type.is_nil() {
        is_font(object)
    } else if extra_type.is_bare_symbol_named("font-spec") {
        is_font_spec(object)
    } else if extra_type.is_bare_symbol_named("font-object") {
        is_font_object(object)
    } else if extra_type.is_bare_symbol_named("font-entity") {
        is_font_entity(object)
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-extra-type"), extra_type],
        ));
    };
    Ok(Value::bool_val(value))
}

/// `(font-spec &rest ARGS)` -- create a `font-spec` pseudovector from keyword args.
///
/// Usage: `(font-spec :family "Monospace" :weight 'normal :size 12)`
///
/// Returns an opaque 13-slot `VecLikeType::FontSpec` pseudovector matching
/// GNU Emacs `Ffont_spec` (`src/font.c`).
pub(crate) fn font_spec(args: &[Value]) -> EvalResult {
    let spec = Value::make_empty_font_spec();

    for pair_index in (0..args.len()).step_by(2) {
        let key = &args[pair_index];
        let value = args.get(pair_index + 1);

        let Some(value) = value else {
            if key.is_bare_symbol() {
                let key_name = match key.kind() {
                    ValueKind::Symbol(id) => resolve_sym(id).to_owned(),
                    ValueKind::T => "t".to_string(),
                    ValueKind::Nil => "nil".to_string(),
                    _ => unreachable!("is_bare_symbol guarantees symbol/t/nil"),
                };
                return Err(signal(
                    "error",
                    vec![Value::string(format!("No value for key ‘{}’", key_name))],
                ));
            }
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *key],
            ));
        };

        if key.is_nil() {
            // GNU `Ffont_put` (`src/font.c:4389`) routes `nil` into the extra
            // branch where `font_prop_validate (0, Qnil, val)` validates `val`
            // against `:type`, then `font_put_extra` stores the validated value
            // under the original `nil` key in `FONT_EXTRA_INDEX` without
            // overwriting `FONT_TYPE_INDEX`.
            let type_key = Value::keyword("type");
            let normalized = normalize_font_prop_value(&type_key, value)?;
            font_spec_put_extra(spec, Value::NIL, normalized)?;
            continue;
        }

        if !key.is_bare_symbol() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), *key],
            ));
        }

        // GNU `Ffont_spec`: a `:name` argument is a font name string that is
        // parsed via `font_parse_name` into the spec's basic slots; the name
        // itself is also recorded under `:name` in `FONT_EXTRA_INDEX`.
        if key
            .as_bare_keyword_id()
            .is_some_and(|id| resolve_sym(id) == ":name")
        {
            let mut elems = vec![Value::keyword(FONT_SPEC_TAG)];
            if !font_parse_name_value(&mut elems, value)? {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid font name: {}",
                        font_string_text(value).unwrap_or_default()
                    ))],
                ));
            }
            font_spec_apply_tagged_elems(spec, &elems);
            font_spec_put_extra(spec, *key, *value)?;
            continue;
        }

        let normalized = normalize_font_prop_value(key, value)?;
        // GNU `Ffont_spec` (`src/font.c`) applies arguments left-to-right via
        // `Ffont_put`, so a repeated key overwrites the earlier entry in place.
        font_spec_put_slot(spec, *key, normalized)?;
    }

    Ok(spec)
}

/// `(font-get FONT PROP)` -- get a property value from a font-spec.
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) fn font_get(args: &[Value]) -> EvalResult {
    expect_args("font-get", &args, 2)?;
    if !is_font(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font"), args[0]],
        ));
    }
    if !args[1].is_bare_symbol() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[1]],
        ));
    }

    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::FontSpec | VecLikeType::Vector | VecLikeType::Font) => {
            // GNU `Ffont_get` (`src/font.c:4253-4269`) consults
            // `FONT_EXTRA_INDEX` before falling back to object-only slots or
            // dynamic driver capability hooks. An explicit entry in the extra
            // alist (even with value `nil`) therefore wins over both.
            if let Some(data) = args[0].as_font_data()
                && let Some(extra_value) = font_object_get_extra(data.extra(), args[1])
            {
                return Ok(extra_value);
            }
            // GNU Ffont_get only reads the font-spec property indices and the
            // FONT_EXTRA_INDEX alist.  The object-only slots FONT_NAME_INDEX,
            // FONT_FULLNAME_INDEX, and FONT_FILE_INDEX (src/font.h) are not
            // properties, so `(font-get FONT-OBJECT :name/:full-name/:file)'
            // is nil unless the extra alist carries them.
            // Neo materializes those slots as fields for `font-info' and
            // `font-xlfd-name'; hide them here to keep font-get contract-faithful.
            if args[0].is_font_object() && font_object_only_slot(&args[1]) {
                return Ok(Value::NIL);
            }
            let elems =
                font_value_fields(&args[0]).expect("validated font value exposes properties");
            let exact = font_vector_get(elems, &args[1]);
            if args[0].is_font_spec() || !exact.is_nil() {
                return Ok(exact);
            }

            if let Some(id) = args[1].as_bare_keyword_id() {
                let name = resolve_sym(id);
                // GNU `Ffont_get` (`src/font.c:4254-4270`) consults the owning
                // driver's dynamic capability hooks on an opened font-object
                // when the key is absent from `FONT_EXTRA_INDEX`.
                if let Some(data) = args[0].as_font_data()
                    && let Some(prop) = FontObjectDynamicProperty::from_keyword_name(name)
                {
                    return Ok(match prop {
                        // GNU `Ffont_get` (`src/font.c:4258-4264`): when the
                        // owning driver has no `otf_capability` hook (macOS
                        // `mac-ct`), return `(nil . nil)` (`(nil)`).
                        FontObjectDynamicProperty::Otf => {
                            if data.identity.backend.has_otf_capability() {
                                data.capability
                                    .as_deref()
                                    .map(otf_capability_pair_to_lisp)
                                    .unwrap_or(Value::NIL)
                            } else {
                                Value::cons(Value::NIL, Value::NIL)
                            }
                        }
                        FontObjectDynamicProperty::CombiningCapability => {
                            Value::bool_val(data.identity.backend.has_combining_capability())
                        }
                    });
                }
                return Ok(font_vector_get_flexible(elems, name).unwrap_or(Value::NIL));
            }

            Ok(Value::NIL)
        }
        _ => unreachable!("font check above guarantees property storage"),
    }
}

/// Driver-backed properties that GNU `Ffont_get` (`src/font.c:4258-4269`)
/// computes dynamically for an opened `FONT_OBJECT_P` when absent from
/// `FONT_EXTRA_INDEX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontObjectDynamicProperty {
    /// `:otf` -> `fontp->driver->otf_capability` (raw `(GSUB . GPOS)` cons).
    Otf,
    /// `:combining-capability` -> `fontp->driver->combining_capability`.
    CombiningCapability,
}

impl FontObjectDynamicProperty {
    fn from_keyword_name(name: &str) -> Option<Self> {
        match name.trim_start_matches(':') {
            "otf" => Some(Self::Otf),
            "combining-capability" => Some(Self::CombiningCapability),
            _ => None,
        }
    }
}

/// Keys that name a font-object-only vector slot (`FONT_NAME_INDEX`,
/// `FONT_FULLNAME_INDEX`, `FONT_FILE_INDEX` in GNU src/font.h) rather than
/// a font property.  GNU's `Ffont_get` never consults those slots.
fn font_object_only_slot(key: &Value) -> bool {
    let ValueKind::Symbol(id) = key.kind() else {
        return false;
    };
    matches!(
        resolve_sym(id).trim_start_matches(':'),
        "name" | "full-name" | "file"
    )
}

/// Classification of a `font-put` property key under GNU `Ffont_put`
/// (`src/font.c:4374-4390`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontPutPropertyKind {
    /// Built-in `font-spec` property (`font_property_table` + `:name`):
    /// allowed only on a `font-spec` (`CHECK_FONT_SPEC`).
    SpecOnly,
    /// Arbitrary extra property (`FONT_EXTRA_INDEX`): allowed on any font
    /// (`font-spec`, `font-entity`, or `font-object`, `CHECK_FONT`) and stored
    /// verbatim without spec-property validation (`font_prop_validate`,
    /// `src/font.c:758-760`).
    Extra,
}

impl FontPutPropertyKind {
    fn classify(prop: &Value) -> Self {
        let Some(id) = prop.as_bare_keyword_id() else {
            return Self::Extra;
        };
        match resolve_sym(id) {
            ":type" | ":foundry" | ":family" | ":adstyle" | ":registry" | ":weight" | ":slant"
            | ":width" | ":size" | ":dpi" | ":spacing" | ":avgwidth" | ":name" | ":script"
            | ":lang" | ":otf" => Self::SpecOnly,
            _ => Self::Extra,
        }
    }
}

/// Look up `prop` by `eq` in an opened font-object's `FONT_EXTRA_INDEX` alist.
fn font_object_get_extra(mut alist: Value, prop: Value) -> Option<Value> {
    while alist.is_cons() {
        let pair = alist.cons_car();
        if pair.is_cons() && eq_value(&pair.cons_car(), &prop) {
            return Some(pair.cons_cdr());
        }
        alist = alist.cons_cdr();
    }
    None
}

/// Store `(prop . val)` in an opened font-object's `FONT_EXTRA_INDEX` alist
/// (GNU `font_put_extra`, `src/font.c:775-801`), keeping GNU's lexical key order.
fn font_object_put_extra(font: Value, prop: Value, val: Value) -> EvalResult {
    let extra = font
        .as_font_data()
        .expect("validated font-object exposes FontObjectData")
        .extra();
    if let Some(new_head) = alist_put_extra_sorted(extra, prop, val)? {
        font.set_font_extra(new_head);
    }
    Ok(val)
}

fn font_vector_put_raw(vec_elems: &mut Vec<Value>, prop: Value, val: Value) -> Value {
    let mut i = 1;
    while i + 1 < vec_elems.len() {
        if eq_value(&vec_elems[i], &prop) {
            vec_elems[i + 1] = val;
            return val;
        }
        i += 2;
    }
    vec_elems.push(prop);
    vec_elems.push(val);
    val
}

/// `(font-put FONT PROP VAL)` -- set one property of FONT and return VAL.
///
/// Mirrors GNU `Ffont_put` (`src/font.c:4358-4392`): built-in `font-spec`
/// properties require a `font-spec`; any other property may be stored on a
/// `font-spec`, `font-entity`, or `font-object`.
pub(crate) fn font_put(args: &[Value]) -> EvalResult {
    expect_args("font-put", &args, 3)?;
    match FontPutPropertyKind::classify(&args[1]) {
        FontPutPropertyKind::SpecOnly => {
            if !is_font_spec(&args[0]) {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("font-spec"), args[0]],
                ));
            }
            let normalized = normalize_font_prop_value(&args[1], &args[2])?;
            font_spec_put_slot(args[0], args[1], normalized)?;
            // GNU `Ffont_put` (`src/font.c:4391`) always returns the original `val`.
            Ok(args[2])
        }
        FontPutPropertyKind::Extra => {
            if !is_font(&args[0]) {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("font"), args[0]],
                ));
            }
            // GNU `Ffont_put` (`src/font.c:4389`) calls `font_prop_validate (0, prop, val)`
            // where `prop == nil` validates against `font_property_table[0]` (`:type`)
            // while storing under the original `nil` key in `FONT_EXTRA_INDEX`.
            let stored_val = if args[1].is_nil() {
                normalize_font_prop_value(&Value::keyword("type"), &args[2])?
            } else {
                args[2]
            };
            match args[0].kind() {
                ValueKind::Veclike(VecLikeType::FontSpec) => {
                    font_spec_put_extra(args[0], args[1], stored_val)?;
                    Ok(args[2])
                }
                ValueKind::Veclike(VecLikeType::Vector) => {
                    let mut elems = args[0]
                        .as_vector_data()
                        .map(|items| items.to_vec())
                        .unwrap_or_default();
                    let _ = font_vector_put_raw(&mut elems, args[1], stored_val);
                    let _ = args[0].replace_vector_data(elems);
                    Ok(args[2])
                }
                ValueKind::Veclike(VecLikeType::Font) => {
                    font_object_put_extra(args[0], args[1], stored_val)?;
                    Ok(args[2])
                }
                _ => unreachable!("font check above guarantees font-spec, entity, or font-object"),
            }
        }
    }
}

/// Context-aware variant of `list-fonts`.
///
/// Accepts live frame designators in the optional FRAME slot. GNU's
/// `Flist_fonts` (src/font.c) is the entity enumeration below `x-list-fonts`,
/// so both share one implementation; the font-spec's `:otf` requirement is
/// carried by `font_list_query` into the native entity filter.
pub(crate) fn list_fonts(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    list_fonts_for_pattern(eval, args)
}

/// Enumerate the native entities used to resolve an XLFD pattern.
/// Kept private to `x-list-fonts`; the public `list-fonts` surface retains
/// its preexisting behavior until its broader property contracts are added.
fn list_fonts_for_pattern(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("list-fonts", args, 1)?;
    expect_max_args("list-fonts", args, 4)?;
    let font_frame = FontFrame::decode(eval, args.get(1))?;
    if !is_font_spec(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-spec"), args[0]],
        ));
    }
    let maximum = match args.get(2).filter(|value| !value.is_nil()) {
        Some(value) => {
            let count = value.as_fixnum().ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), *value],
                )
            })?;
            // GNU returns here before checking PREFER.
            if count <= 0 {
                return Ok(Value::NIL);
            }
            Some(usize::try_from(count).unwrap_or(usize::MAX))
        }
        None => None,
    };
    let prefer = match args.get(3).filter(|value| !value.is_nil()) {
        Some(value) if is_font_spec(value) => Some(*value),
        Some(value) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("font-spec"), *value],
            ));
        }
        None => None,
    };
    // GNU `font_list_entities` walks the frame's font drivers, after every
    // argument check.
    let FontFrame::WindowSystem(frame) = font_frame else {
        return Ok(Value::NIL);
    };
    let frame_id = frame.id();
    let prefer = prefer
        .map(|value| font_list_query(eval, &value, frame_id))
        .transpose()?;
    let query = font_list_query(eval, &args[0], frame_id)?;
    let ignored = eval
        .variables()
        .value_in_buffer(
            eval.edit.buffers.current_buffer(),
            intern("face-ignored-fonts"),
        )
        .unwrap_or(Value::NIL);
    let patterns: Vec<_> = list_iter(ignored)
        .filter_map(|pattern| pattern.as_lisp_string().cloned())
        .collect();
    let tier = eval.host_route_tier();
    if !tier.has_host() {
        return Ok(Value::NIL);
    }
    let routed = tier.is_routed();
    let listed = if routed {
        Some(routed_font_listing(eval, &query, prefer.as_ref())?)
    } else {
        None
    };
    let mut accept = |listed: &neovm_eval::emacs_core::eval::ListedFontEntity| {
        let entity = listed_font_entity(listed);
        let name = font_xlfd_name(&[entity, Value::NIL, Value::T])?;
        if let Some(name) = name.as_utf8_str() {
            for pattern in &patterns {
                if neovm_text::emacs_core::regex::predicate_match_ignore_case(pattern, name)
                    .map_err(|error| {
                        signal("invalid-regexp", vec![Value::string(error.to_string())])
                    })?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    };
    if let Some(listed) = listed {
        // A hosted Green worker or parallel owner (S3b.1 class 1c) received
        // every match in the host's sorted order: filter ignored fonts here,
        // where the Lisp patterns live, then truncate to NUM, GNU's Flist_fonts
        // order.
        let spec_extras = font_extra_pairs_from_spec(&args[0]);
        let mut fonts = Vec::new();
        for entity in &listed {
            if maximum.is_some_and(|maximum| fonts.len() >= maximum) {
                break;
            }
            if patterns.is_empty() || accept(entity)? {
                fonts.push(listed_font_entity_with_extras(entity, &spec_extras));
            }
        }
        return Ok(Value::list(fonts));
    }
    let filter: Option<&mut neovm_eval::emacs_core::eval::FontListFilter<'_>> =
        if patterns.is_empty() {
            None
        } else {
            Some(&mut accept)
        };
    // GNU filters ignored names before truncation. The host applies this
    // metadata-only predicate before retaining an accepted candidate handle.
    let Some(fonts) = eval.with_local_display_host(|_eval, host| {
        host.list_fonts_for_spec(query, prefer, maximum, filter)
            .map_err(|error| match error {
                neovm_eval::emacs_core::eval::FontListError::Backend(message) => {
                    signal("error", vec![Value::string(message)])
                }
                neovm_eval::emacs_core::eval::FontListError::Filter(flow) => flow,
            })
    }) else {
        return Ok(Value::NIL);
    };
    let fonts = fonts?;
    let spec_extras = font_extra_pairs_from_spec(&args[0]);
    Ok(Value::list(
        fonts
            .iter()
            .take(maximum.unwrap_or(usize::MAX))
            .map(|entity| listed_font_entity_with_extras(entity, &spec_extras))
            .collect(),
    ))
}

/// The full font listing for QUERY sorted by PREFER, from main's catalog
/// over the font hop (S3b.1 class 1c). A backend refusal is the direct
/// body's `(error MESSAGE)`; a quit propagates.
fn routed_font_listing(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    query: &neovm_eval::emacs_core::eval::FontSpecListQuery,
    prefer: Option<&neovm_eval::emacs_core::eval::FontSpecListQuery>,
) -> Result<Vec<neovm_eval::emacs_core::eval::ListedFontEntity>, Flow> {
    use neovm_eval::emacs_core::eval::font_host::{
        FontHostReply, FontHostRequest, FontListRequestWire,
    };
    let encoded =
        neovm_eval::host_effect::encoded::encode(&FontListRequestWire::new(query, prefer))
            .map_err(|err| signal("error", vec![Value::string(err)]))?;
    match eval.font_host_reply(FontHostRequest::ListFonts(encoded))? {
        Some(FontHostReply::Listed(listed)) => neovm_eval::host_effect::encoded::decode(&listed)
            .ok()
            .and_then(|wire| wire.into_listed())
            .ok_or_else(|| signal("error", vec![Value::string("host reply decoding failed")])),
        Some(FontHostReply::HostError(message)) => {
            Err(signal("error", vec![Value::string(message)]))
        }
        Some(_) => Err(signal(
            "error",
            vec![Value::string("unexpected font host reply")],
        )),
        None => Ok(Vec::new()),
    }
}

fn font_extra_pairs_from_spec(spec: &Value) -> Vec<(Value, Value)> {
    let Some(fields) = font_value_fields(spec) else {
        return Vec::new();
    };
    fields
        .pairs()
        .into_iter()
        .filter(|(key, _)| neovm_value::display_vocab::FontPropertySlot::classify(key).is_extra())
        .collect()
}

fn append_font_entity_extras(entity: Value, extras: &[(Value, Value)]) {
    if extras.is_empty() {
        return;
    }
    let mut fields = entity
        .as_vector_data()
        .expect("font entity fields")
        .to_vec();
    for &(key, val) in extras {
        font_vector_put_raw(&mut fields, key, val);
    }
    let _ = entity.replace_vector_data(fields);
}

fn listed_font_entity(listed: &neovm_eval::emacs_core::eval::ListedFontEntity) -> Value {
    listed_font_entity_with_extras(listed, &[])
}

fn listed_font_entity_with_extras(
    listed: &neovm_eval::emacs_core::eval::ListedFontEntity,
    spec_extras: &[(Value, Value)],
) -> Value {
    let entity = build_font_entity_for_spec_match(&listed.font);
    font_put_entity_field(
        entity,
        "avgwidth",
        listed
            .average_width
            .map(|width| Value::fixnum(i64::from(width)))
            .unwrap_or(Value::NIL),
    );
    append_font_entity_extras(entity, spec_extras);
    entity
}

// Entities are immutable through Lisp font-put, but listing builds their
// canonical fields before publishing the result to Lisp.
fn font_put_entity_field(entity: Value, key: &str, value: Value) {
    let mut fields = entity
        .as_vector_data()
        .expect("font entity fields")
        .to_vec();
    font_parse_set(&mut fields, key, value);
    let _ = entity.replace_vector_data(fields);
}

fn font_list_query(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec: &Value,
    frame_id: FrameId,
) -> Result<neovm_eval::emacs_core::eval::FontSpecListQuery, Flow> {
    let fields = font_value_fields(spec).expect("validated font specification");
    let field = |key| font_vector_get_flexible(fields, key);
    let size = match field("size") {
        // Unlike an absent size, a numeric zero affects GNU's preference
        // ordering of scalable entities and fixed strikes (font_score).
        Some(value) if value.as_fixnum() == Some(0) => {
            Some(FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO))
        }
        Some(value) if value.is_fixnum() => value
            .as_fixnum()
            .and_then(|size| u32::try_from(size).ok())
            .and_then(std::num::NonZeroU32::new)
            .map(FontOpeningSize::Pixels),
        // GNU font_pixel_size multiplies a float point size by an explicit
        // integer DPI, including zero. Pixel sizes ignore DPI.
        Some(value)
            if value.is_float()
                && (value.xfloat() == 0.0
                    || field("dpi").and_then(|dpi| dpi.as_fixnum()) == Some(0)) =>
        {
            Some(FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO))
        }
        Some(value) if value.is_float() => {
            PositiveFontScalar::new(value.xfloat()).map(|size| FontOpeningSize::Points {
                size,
                dpi: field("dpi")
                    .and_then(|value| value.as_fixnum())
                    .and_then(|dpi| u32::try_from(dpi).ok())
                    .and_then(std::num::NonZeroU32::new),
            })
        }
        _ => None,
    };
    let mut specification = font_spec_resolve_request(eval, spec, None)?;
    specification.frame_id = frame_id;
    Ok(neovm_eval::emacs_core::eval::FontSpecListQuery {
        specification,
        foundry: field("foundry").and_then(|value| font_value_text_lisp_string(&value)),
        adstyle: field("adstyle").and_then(|value| font_value_text_lisp_string(&value)),
        spacing: field("spacing")
            .and_then(|value| value.as_fixnum())
            .and_then(|value| i32::try_from(value).ok()),
        size,
        dpi: field("dpi")
            .and_then(|value| value.as_fixnum())
            .and_then(|value| u32::try_from(value).ok()),
        average_width: field("avgwidth")
            .and_then(|value| value.as_fixnum())
            .and_then(|value| i32::try_from(value).ok()),
    })
}

pub(crate) fn x_list_fonts(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let pattern = font_string_text(&args[0]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;
    if let Some(maximum) = args.get(3).filter(|value| !value.is_nil())
        && maximum.as_fixnum().is_none_or(|count| count < 0)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *maximum],
        ));
    }
    if let Some(width) = args.get(4).filter(|value| !value.is_nil())
        && !width.is_fixnum()
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), *width],
        ));
    }
    let requested = FontFrame::decode(eval, args.get(2))?;
    let terminal_target = requested.window_system().is_none();
    // GNU clears FACE and passes a nil FRAME on to `list-fonts`, which lists
    // for the selected frame, when the requested frame is a TTY
    // (xfaces.c:Fx_list_fonts).
    let listing = match requested {
        FontFrame::WindowSystem(_) => requested,
        FontFrame::Terminal => FontFrame::decode(eval, None)?,
    };
    let spec = font_spec_from_name(&pattern)?
        .ok_or_else(|| signal("error", vec![Value::string("Invalid font name"), args[0]]))?;
    // A process-wide Fontconfig service does not give a TTY font drivers.
    // Keep argument and font-name validation before observing that miss.
    let FontFrame::WindowSystem(listing) = listing else {
        return Ok(Value::NIL);
    };
    let frame_id = listing.id();
    // SPEC is freshly parsed and read after the FACE's font opening and
    // the listing, which hop on a worker (S3b.1 hop-roots).
    let entities = eval.routed_host_hop(&spec, |eval| {
        if !terminal_target && args.get(1).is_some_and(|face| !face.is_nil()) {
            let face_arg = args[1];
            let face_view = FrameFaceView::new(eval, frame_id, false);
            let face = if font_value_text_lisp_string(&face_arg).is_some() {
                // lookup_named_face reads the current buffer's remapping even
                // when x-list-fonts names another live frame.
                let remapping = face_remapping_for_current_buffer(eval);
                face_view.resolve_named_with_remapping(face_arg, &remapping)
            } else {
                // An invalid non-name FACE falls back to the unremapped frame.
                face_view.resolve_default(&FaceRemapping::new())
            };
            let opened = frame_font_for_request(eval, frame_id, FrameFontRequest::from_face(face))?
                .map_err(|error| signal("error", vec![Value::string(error)]))?;
            let (size, average_width) = if let Some(opened) = opened {
                (
                    i64::from(opened.font.metrics.pixel_size),
                    i64::from(opened.font.metrics.average_width),
                )
            } else {
                let frame = eval
                    .frame_manager()
                    .get(frame_id)
                    .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
                (frame.font_pixel_size as i64, frame.char_width as i64)
            };
            let width = args
                .get(4)
                .filter(|value| !value.is_nil())
                .and_then(|value| value.as_fixnum())
                .unwrap_or(1);
            font_put(&[spec, Value::keyword("size"), Value::fixnum(size)])?;
            font_put(&[
                spec,
                Value::keyword("avgwidth"),
                Value::fixnum(average_width.saturating_mul(width)),
            ])?;
        }
        list_fonts_for_pattern(
            eval,
            &[
                spec,
                Value::make_frame(frame_id.0),
                args.get(3).copied().unwrap_or(Value::NIL),
                spec,
            ],
        )
    })?;
    let size = font_get(&[spec, Value::keyword("size")])?;
    let mut names = Vec::new();
    for entity in list_iter(entities) {
        if font_get(&[entity, Value::keyword("size")])?
            .as_fixnum()
            .is_none_or(|size| size == 0)
            && !size.is_nil()
        {
            font_put_entity_field(entity, "size", size);
        }
        names.push(font_xlfd_name(&[entity, Value::NIL, Value::T])?);
    }
    Ok(Value::list(names))
}

fn font_weight_from_value(value: Value) -> Option<FontWeight> {
    match value.kind() {
        ValueKind::Symbol(id) => FontWeight::from_symbol(resolve_sym(id)),
        _ => None,
    }
}

fn font_slant_from_value(value: Value) -> Option<FontSlant> {
    match value.kind() {
        ValueKind::Symbol(id) => FontSlant::from_symbol(resolve_sym(id)),
        _ => None,
    }
}

fn find_font_frame_id(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame: Option<&Value>,
) -> Result<FrameId, Flow> {
    match frame {
        None => Ok(super::window_cmds::ensure_selected_frame_id(eval)),
        Some(v) if v.is_nil() => Ok(super::window_cmds::ensure_selected_frame_id(eval)),
        Some(value) if live_frame_designator_in_state(&eval.frame_manager(), value) => {
            frame_id_from_designator(value).ok_or_else(|| {
                signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), *value],
                )
            })
        }
        Some(other) => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("frame-live-p"), *other],
        )),
    }
}

/// A live frame as GNU's font primitives see it: `decode_live_frame`, then
/// the frame's `font_driver_list`.
///
/// GNU registers font drivers only on window-system frames
/// (`font_update_drivers` from each `x_create_frame`); a frame made by
/// `make_terminal_frame` has none.  Every primitive that walks
/// `f->font_driver_list` (`list-fonts`, `find-font`, `font-family-list`,
/// `src/font.c`) therefore finds nothing on a terminal frame, even in a
/// daemon whose graphical connection serves another frame's fonts.  The
/// process-wide font host must not answer for such a frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FontFrame {
    WindowSystem(WindowSystemFrame),
    /// No font drivers: the answer is nil before the host is consulted.
    Terminal,
}

/// Proof that a frame has font drivers: GNU `decode_window_system_frame`
/// (`src/frame.c:124`).  Only [`FontFrame::decode`] constructs it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WindowSystemFrame(FrameId);

impl FontFrame {
    /// FRAME nil or absent is the selected frame; a non-live FRAME signals
    /// `frame-live-p`.
    pub(crate) fn decode(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        frame: Option<&Value>,
    ) -> Result<Self, Flow> {
        let id = find_font_frame_id(eval, frame)?;
        Ok(
            match eval
                .frame_manager()
                .get(id)
                .map(FrameFontRealization::for_frame)
            {
                Some(FrameFontRealization::WindowSystem) => {
                    Self::WindowSystem(WindowSystemFrame(id))
                }
                Some(FrameFontRealization::Terminal) | None => Self::Terminal,
            },
        )
    }

    pub(crate) fn window_system(self) -> Option<WindowSystemFrame> {
        match self {
            Self::WindowSystem(frame) => Some(frame),
            Self::Terminal => None,
        }
    }
}

impl WindowSystemFrame {
    /// GNU `decode_window_system_frame`: a live frame without font drivers
    /// signals `check_window_system`'s "Window system frame should be used".
    pub(crate) fn decode(
        eval: &mut neovm_eval::emacs_core::eval::Context,
        frame: Option<&Value>,
    ) -> Result<Self, Flow> {
        FontFrame::decode(eval, frame)?
            .window_system()
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Window system frame should be used")],
                )
            })
    }

    pub(crate) fn id(self) -> FrameId {
        self.0
    }
}

fn font_spec_resolve_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    font_spec: &Value,
    frame: Option<&Value>,
) -> Result<neovm_eval::emacs_core::eval::FontSpecResolveRequest, Flow> {
    if !is_font_spec(font_spec) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-spec"), *font_spec],
        ));
    };

    let elems = font_value_fields(font_spec).expect("validated font-spec exposes fields");
    let driver = font_vector_get_flexible(elems, "type")
        .filter(|value| !value.is_nil())
        .and_then(|value| value.as_bare_symbol_id());
    let family = font_vector_get_flexible(elems, "family")
        .and_then(|value| font_value_text_lisp_string(&value));
    let registry = font_vector_get_flexible(elems, "registry")
        .and_then(|value| font_value_text_lisp_string(&value));
    let lang = font_vector_get_flexible(elems, "lang")
        .and_then(|value| font_value_text_lisp_string(&value));
    let weight = font_vector_get_flexible(elems, "weight").and_then(font_weight_from_value);
    let slant = font_vector_get_flexible(elems, "slant").and_then(font_slant_from_value);
    let width = font_vector_get_flexible(elems, "width").and_then(|value| match value.kind() {
        ValueKind::Symbol(id) => FontWidth::from_symbol(resolve_sym(id)),
        _ => None,
    });
    let otf = font_vector_get_flexible(elems, "otf")
        .and_then(|value| super::fontset::parse_stored_otf_spec(&value));
    let script = font_vector_get_flexible(elems, "script").and_then(|value| {
        let table = eval.variables().value_in_buffer(
            eval.edit.buffers.current_buffer(),
            intern("script-representative-chars"),
        );
        super::fontset::parse_stored_font_script(&value, table.as_ref())
    });

    Ok(neovm_eval::emacs_core::eval::FontSpecResolveRequest {
        selection: neovm_eval::emacs_core::eval::FontSpecSelection::Enumerate,
        frame_id: find_font_frame_id(eval, frame)?,
        driver,
        family,
        registry,
        lang,
        weight,
        slant,
        width,
        otf,
        script,
    })
}

/// Context-aware variant of `find-font`.
///
/// Accepts live frame designators in the optional FRAME slot.
pub(crate) fn find_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("find-font", &args, 1)?;
    expect_max_args("find-font", &args, 2)?;
    // GNU `Ffind_font` is `Flist_fonts (FONT-SPEC, FRAME, 1, nil)`, which
    // decodes FRAME before checking FONT-SPEC.
    let font_frame = FontFrame::decode(eval, args.get(1))?;
    if !is_font_spec(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-spec"), args[0]],
        ));
    }
    let FontFrame::WindowSystem(frame) = font_frame else {
        return Ok(Value::NIL);
    };

    let request =
        font_spec_resolve_request(eval, &args[0], Some(&Value::make_frame(frame.id().0)))?;
    let entity = match_font_spec_request(eval, request)?;
    if is_font_entity(&entity) {
        let spec_extras = font_extra_pairs_from_spec(&args[0]);
        append_font_entity_extras(entity, &spec_extras);
    }
    Ok(entity)
}

fn match_font_spec_request(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: neovm_eval::emacs_core::eval::FontSpecResolveRequest,
) -> EvalResult {
    // Where the display host is: main directly (no wire encode/decode),
    // a hosted worker over the host-service hop (S3b.1 class 1b).
    match eval.host_route_tier() {
        neovm_eval::emacs_core::eval::HostRouteTier::LocalMain => {
            let matched = eval
                .with_local_display_host(|_eval, host| host.resolve_font_for_spec(request))
                .expect("LocalMain has host")
                .map_err(|err| signal("error", vec![Value::string(err)]))?;
            return Ok(matched
                .as_ref()
                .map(build_font_entity_for_spec_match)
                .unwrap_or(Value::NIL));
        }
        neovm_eval::emacs_core::eval::HostRouteTier::NoHost => return Ok(Value::NIL),
        neovm_eval::emacs_core::eval::HostRouteTier::RoutedGreen(_)
        | neovm_eval::emacs_core::eval::HostRouteTier::RoutedParallel(_) => {}
    }
    use neovm_eval::emacs_core::eval::font_host::{
        FontHostOutcome, FontHostReply, FontHostRequest, FontSpecRequestWire,
    };
    let encoded =
        neovm_eval::host_effect::encoded::encode(&FontSpecRequestWire::from_request(&request))
            .map_err(|err| signal("error", vec![Value::string(err)]))?;
    let matched = match eval.font_host(FontHostRequest::ResolveForSpec(encoded))? {
        FontHostOutcome::Ran(FontHostReply::SpecMatch(Some(matched))) => matched,
        FontHostOutcome::Ran(_) | FontHostOutcome::NoHost => return Ok(Value::NIL),
    };
    // A damaged reply is the host's error, never nil.
    let matched = neovm_eval::host_effect::encoded::decode(&matched)
        .ok()
        .and_then(|wire| wire.into_match())
        .ok_or_else(|| signal("error", vec![Value::string("host reply decoding failed")]))?;
    Ok(build_font_entity_for_spec_match(&matched))
}

/// `(clear-font-cache)` -- clear per-frame font caches and return nil.
///
/// Mirrors GNU `Fclear_font_cache` (`src/font.c:4576-4586`): clears only
/// cached opened-font / layout font caches via the font host and never wipes
/// dynamic Lisp face definitions or face attributes (`FACE_ATTR_STATE`).
pub(crate) fn clear_font_cache(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("clear-font-cache", &args, 0)?;
    neovm_eval::emacs_core::eval::data::face::bump_font_cache_generation();
    let frame_ids: Vec<FrameId> = eval.frame_manager().frame_list();
    for fid in frame_ids {
        if let Some(frame) = eval.frame_manager_mut().get_mut(fid) {
            frame.face_realization.clear_font_caches();
        }
    }
    eval.font_host(neovm_eval::emacs_core::eval::font_host::FontHostRequest::ClearFontCache)?;
    Ok(Value::NIL)
}

/// Context-aware variant of `font-family-list`.
///
/// Accepts live frame designators in the optional FRAME slot.
pub(crate) fn font_family_list(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_max_args("font-family-list", &args, 1)?;
    let FontFrame::WindowSystem(frame) = FontFrame::decode(eval, args.first())? else {
        return Ok(Value::NIL);
    };
    let frame_id = frame.id();
    // GNU walks the frame's `font_driver_list` in list order, which follows
    // its `font-backend` parameter.
    let drivers = eval
        .frame_manager()
        .get(frame_id)
        .map(|frame| frame.font_drivers.list_order().map(Into::into).collect())
        .unwrap_or_default();
    // Where the display host is: main directly, a hosted worker over the
    // host-service hop (S3b.1 class 1a).
    let families = match eval.font_host(
        neovm_eval::emacs_core::eval::font_host::FontHostRequest::ListFontFamilies {
            frame: frame_id.0,
            drivers,
        },
    )? {
        neovm_eval::emacs_core::eval::font_host::FontHostOutcome::Ran(
            neovm_eval::emacs_core::eval::font_host::FontHostReply::Families(families),
        ) => families,
        neovm_eval::emacs_core::eval::font_host::FontHostOutcome::Ran(_)
        | neovm_eval::emacs_core::eval::font_host::FontHostOutcome::NoHost => {
            return Ok(Value::NIL);
        }
    };
    // GNU `Ffont_family_list` returns `SYMBOL_NAME` of each family symbol a
    // driver interned (`src/font.c:4460`): `intern`/`font_intern_prop` build
    // the name with `make_string`'s multibyte rule and intern it into the
    // current `obarray` (`Vobarray`); an existing symbol keeps its own name
    // object.
    let mut names = Vec::with_capacity(families.len());
    for (bytes, _multibyte) in families {
        let name = Value::heap_string(neovm_value::heap_types::LispString::from_auto_emacs_bytes(
            bytes,
        ));
        let symbol =
            neovm_eval::emacs_core::builtins::symbols::intern_in_current_obarray(eval, name)?;
        let name = neovm_eval::emacs_core::builtins::builtin_symbol_name_1(eval, symbol)?;
        names.push(name);
    }
    Ok(Value::list(names))
}

/// XLFD GNU `fontset_from_font` registers: the font's spec fields, with
/// `FONT_REGISTRY_INDEX` replaced by the automatic alias (`fontset-startup`,
/// `fontset-autoN`). `Ffont_xlfd_name` then renders that spec, not the opened
/// object's `FONT_NAME_INDEX`.
pub(crate) fn fontset_xlfd_with_registry(font: &Value, registry_alias: &str) -> Option<String> {
    let fields = font_value_fields(font)?;
    let mut elems = vec![Value::keyword(FONT_ENTITY_TAG)];
    for (key, value) in fields.pairs() {
        let key_name = key
            .as_bare_symbol_name()
            .unwrap_or("")
            .trim_start_matches(':');
        // The opened name would short-circuit only on a font object. Drop it,
        // and drop the old registry, so the alias is the sole registry field.
        if !matches!(
            key_name,
            "name"
                | "full-name"
                | "file"
                | "type"
                | "registry"
                | "neomacs-entity-handle"
                | "neomacs-opened-fonts"
                | "neomacs-entity-file"
                | "neomacs-entity-postscript-name"
        ) {
            elems.push(key);
            elems.push(value);
        }
    }
    elems.push(Value::keyword("registry"));
    elems.push(Value::from_sym_id(intern(registry_alias)));
    rendered_xlfd(&elems)
}

fn rendered_xlfd(elems: &[Value]) -> Option<String> {
    let rendered = font_xlfd_name(&[Value::vector(elems.to_vec()), Value::NIL]).ok()?;
    rendered
        .is_string()
        .then(|| font_string_text(&rendered))
        .flatten()
}

/// `(font-xlfd-name FONT &optional FOLD-WILDCARDS)` -- render font-spec fields
/// into an XLFD string; wildcard folding is supported in compatibility mode.
pub(crate) fn font_xlfd_name(args: &[Value]) -> EvalResult {
    expect_min_args("font-xlfd-name", &args, 1)?;
    expect_max_args("font-xlfd-name", &args, 3)?;
    if !is_font(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font"), args[0]],
        ));
    }

    let elems = font_value_fields(&args[0]).expect("validated font value exposes properties");
    if is_font_object(&args[0])
        && font_vector_get_flexible(elems, "name").is_some_and(|v| v.is_string())
    {
        let font_name = font_vector_get_flexible(elems, "name")
            .unwrap()
            .as_utf8_str()
            .unwrap()
            .to_owned();
        if font_name.starts_with('-') {
            return Ok(Value::string(
                if args.get(1).is_some_and(|v| v.is_truthy()) {
                    fold_xlfd_wildcards(font_name)
                } else {
                    font_name
                },
            ));
        }
    }
    let fields = xlfd_fields_from_font_vector(elems);

    let (
        foundry,
        family,
        weight,
        slant,
        set_width,
        adstyle,
        pixel,
        resx,
        spacing,
        avg_width,
        registry,
    ) = fields;
    let rendered = if args.get(1).is_some_and(|v| v.is_truthy()) {
        let name = format!(
            "-{}-{}-{}-{}-{}-{}-{}-{}-{}-{}-{}",
            foundry,
            family,
            weight,
            slant,
            set_width,
            adstyle,
            pixel,
            resx,
            spacing,
            avg_width,
            registry
        );
        fold_xlfd_wildcards(name)
    } else {
        format!(
            "-{}-{}-{}-{}-{}-{}-{}-{}-{}-{}-{}",
            foundry,
            family,
            weight,
            slant,
            set_width,
            adstyle,
            pixel,
            resx,
            spacing,
            avg_width,
            registry
        )
    };
    Ok(Value::string(rendered))
}

/// `(close-font FONT-OBJECT &optional FRAME)` -- close an open font object.
///
/// NeoVM currently has no runtime font-object handles, so this validates the
/// argument shape and returns nil for accepted objects.  GNU
/// `composition_gstring_cache_clear_font` (src/composite.c:670-680) also drops
/// every cached gstring whose header references this font object.
pub(crate) fn close_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("close-font", &args, 1)?;
    expect_max_args("close-font", &args, 2)?;
    if !is_font_object(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-object"), args[0]],
        ));
    }
    use neovm_text::emacs_core::text_host::TextHost;
    eval.composition_gstring_cache_clear_font(args[0]);
    Ok(Value::NIL)
}

/// A verbatim copy of this decoder used to live here, and carried the same
/// `Fixnum(n) => WindowId(n)` arm GNU has no counterpart for.  Two copies of a
/// decoder is two places for the window/frame type contract to drift, so this
/// defers to the one in `window_cmds` -- the mirror of GNU `src/window.c`.
fn window_id_from_designator(value: &Value) -> Option<WindowId> {
    super::window_cmds::window_id_from_designator(value)
}

fn resolve_live_window_for_font_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    value: Option<&Value>,
) -> Result<(FrameId, WindowId), Flow> {
    match value {
        None => {
            let frame_id = super::window_cmds::ensure_selected_frame_id(eval);
            let frame = eval
                .frame_manager()
                .get(frame_id)
                .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
            Ok((frame_id, frame.selected_window))
        }
        Some(v) if v.is_nil() => {
            let frame_id = super::window_cmds::ensure_selected_frame_id(eval);
            let frame = eval
                .frame_manager()
                .get(frame_id)
                .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
            Ok((frame_id, frame.selected_window))
        }
        Some(other) => {
            let Some(window_id) = window_id_from_designator(other) else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), *other],
                ));
            };
            let Some(frame_id) = eval.frame_manager().find_window_frame_id(window_id) else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("window-live-p"), *other],
                ));
            };
            Ok((frame_id, window_id))
        }
    }
}

/// Extract the `face-remapping-alist` for a specific buffer.
///
/// Checks the buffer-local binding first; falls back to the global value.
fn face_remapping_value_for_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
) -> Value {
    let sym_id = neovm_value::intern::intern("face-remapping-alist");
    // When an active Green owner holds a live `OwnerSlab` binding for
    // `face-remapping-alist`, observe it directly; otherwise read canonical
    // buffer-local/global storage so admitted Worlds without an active binding
    // and unit fixtures without `make-local-variable` behave identically.
    if let Some(owner_bound) = eval
        .variables()
        .owner_display_binding_in_buffer(Some(buffer), sym_id)
    {
        return owner_bound.unwrap_or(Value::NIL);
    }
    buffer
        .buffer_local_value_id(sym_id)
        .or_else(|| eval.builtin_var_value(sym_id))
        .unwrap_or(Value::NIL)
}

fn face_remapping_for_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
    buffer: &Buffer,
) -> FaceRemapping {
    let value = face_remapping_value_for_buffer(eval, buffer);

    if value.is_nil() {
        FaceRemapping::new()
    } else {
        FaceRemapping::from_lisp_with_colors(&value, &eval.live_platform_colors_arc())
    }
}

pub(crate) fn face_remapping_value_for_current_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> Value {
    eval.edit
        .buffers
        .current_buffer()
        .map(|buffer| face_remapping_value_for_buffer(eval, buffer))
        .unwrap_or_else(|| {
            // Reached only when there is NO current buffer, a state GNU never
            // occupies -- `Vface_remapping_alist` (`src/xfaces.c:7662`) is only
            // ever read during redisplay, with the window's buffer current. So
            // the localized arm is accepted here on purpose: there is no buffer
            // to ask. Ledger 196.
            eval.variables()
                .classify_without_buffer_by_name("face-remapping-alist")
                .any_arm()
                .unwrap_or(Value::NIL)
        })
}

/// Resolve the default face after applying the current buffer's local face
/// remapping and ask the display host for its actual cell metrics.
///
/// This is the evaluator-side equivalent of GNU `lookup_named_face` in
/// `window_body_width`/`window_body_height`: GNU reads the buffer-local
/// `Vface_remapping_alist` of the current buffer even when the query names a
/// different window.  It returns `None` when no remapping is active or when no
/// live host can realize the face; callers then use canonical frame metrics.
/// A quit during a worker's routed query is the `Err`.
pub(crate) fn resolve_current_buffer_remapped_default_face_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFrameFont>, Flow> {
    let remapping_value = face_remapping_value_for_current_buffer(eval);
    if remapping_value.is_nil() {
        return Ok(None);
    }

    let remapping =
        FaceRemapping::from_lisp_with_colors(&remapping_value, &eval.live_platform_colors_arc());
    let remapped_default = FrameFaceView::new(eval, frame_id, true).resolve_default(&remapping);
    Ok(frame_font_for_request(
        eval,
        frame_id,
        FrameFontRequest::from_face(remapped_default),
    )?
    .ok()
    .flatten())
}

/// Extract the `face-remapping-alist` from the current buffer (if any).
pub(crate) fn face_remapping_for_current_buffer(
    eval: &neovm_eval::emacs_core::eval::Context,
) -> FaceRemapping {
    let value = face_remapping_value_for_current_buffer(eval);
    if value.is_nil() {
        FaceRemapping::new()
    } else {
        FaceRemapping::from_lisp_with_colors(&value, &eval.live_platform_colors_arc())
    }
}

#[inline(always)]
fn cached_face_prop_symbol() -> Value {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| intern("face")))
}

#[inline(always)]
fn cached_font_lock_face_prop_symbol() -> Value {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| intern("font-lock-face")))
}

#[inline(always)]
fn cached_priority_prop_symbol() -> Value {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| intern("priority")))
}

#[inline(always)]
fn cached_charset_prop_symbol() -> Value {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| intern("charset")))
}

#[inline(always)]
fn cached_category_prop_symbol() -> Value {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    Value::from_sym_id(*SYM.get_or_init(|| intern("category")))
}

fn resolved_face_at_buffer_byte_with_remapping(
    face_view: &FrameFaceView<'_>,
    buffer: &Buffer,
    bytepos: EmacsBytePos,
    remapping: &FaceRemapping,
) -> RuntimeFace {
    let face_sym = cached_face_prop_symbol();
    let face_prop = buffer.text_props_get_property_at_emacs_byte_pos(bytepos, face_sym);
    let text_face = match face_prop {
        Some(value) => (!value.is_nil()).then_some(value),
        None => buffer
            .text_props_get_property_at_emacs_byte_pos(bytepos, cached_font_lock_face_prop_symbol())
            .filter(|value| !value.is_nil()),
    };

    if buffer.overlays().is_empty() {
        return match text_face {
            Some(value) => face_view.resolve_face_values_with_remapping(&[value], remapping),
            None => face_view.resolve_default(remapping),
        };
    }

    let priority_sym = cached_priority_prop_symbol();
    let mut overlay_faces = Vec::new();
    for overlay_id in buffer.overlays().iter_overlays_at_emacs_byte_pos(bytepos) {
        if let Some(value) = buffer.overlays().overlay_get_named(overlay_id, face_sym)
            && !value.is_nil()
        {
            let priority = buffer
                .overlays()
                .overlay_get_named(overlay_id, priority_sym)
                .and_then(|value| value.as_int())
                .unwrap_or(0);
            overlay_faces.push((priority, value));
        }
    }
    if overlay_faces.is_empty() {
        return match text_face {
            Some(value) => face_view.resolve_face_values_with_remapping(&[value], remapping),
            None => face_view.resolve_default(remapping),
        };
    }
    overlay_faces.sort_by_key(|(priority, _)| *priority);
    let mut face_values =
        Vec::with_capacity(usize::from(text_face.is_some()) + overlay_faces.len());
    if let Some(value) = text_face {
        face_values.push(value);
    }
    for (_, value) in overlay_faces {
        face_values.push(value);
    }
    face_view.resolve_face_values_with_remapping(&face_values, remapping)
}

pub(crate) fn resolved_face_at_buffer_byte(
    eval: &neovm_eval::emacs_core::eval::Context,
    face_view: &FrameFaceView<'_>,
    buffer: &Buffer,
    bytepos: EmacsBytePos,
) -> RuntimeFace {
    // Consult buffer-local face-remapping-alist
    let remapping = face_remapping_for_buffer(eval, buffer);
    resolved_face_at_buffer_byte_with_remapping(face_view, buffer, bytepos, &remapping)
}

/// GNU face_at_pos uses the buffer's text face as an overlay-string base,
/// ignoring overlay face properties, then merges the string's own face.
pub(crate) fn resolved_overlay_string_face_at_buffer_byte(
    eval: &neovm_eval::emacs_core::eval::Context,
    face_view: &FrameFaceView<'_>,
    buffer: &Buffer,
    bytepos: EmacsBytePos,
    string: Value,
    char_pos: CharPos0,
) -> RuntimeFace {
    let mut values = Vec::new();
    let face = buffer.text_props_get_property_at_emacs_byte_pos(bytepos, Value::symbol("face"));
    // GNU face_for_overlay_string reads Qface, not font-lock-face.
    if let Some(value) = face.filter(|value| !value.is_nil()) {
        values.push(value);
    }
    if let Some(table) = get_string_text_properties_table_for_value(string) {
        let face = table.get_property_at_char_pos(char_pos, Value::symbol("face"));
        // GNU face_at_string_position likewise merges only Qface.
        if let Some(value) = face.filter(|value| !value.is_nil()) {
            values.push(value);
        }
    }
    let remapping = face_remapping_for_buffer(eval, buffer);
    face_view.resolve_face_values_with_remapping(&values, &remapping)
}

fn resolved_face_at_string_char_pos(
    eval: &neovm_eval::emacs_core::eval::Context,
    face_view: &FrameFaceView<'_>,
    str_value: Value,
    char_pos: CharPos0,
) -> RuntimeFace {
    let mut face_values = Vec::new();
    if let Some(table) = get_string_text_properties_table_for_value(str_value) {
        let face_prop = table.get_property_at_char_pos(char_pos, Value::symbol("face"));
        let font_lock_face_prop =
            table.get_property_at_char_pos(char_pos, Value::symbol("font-lock-face"));
        if let Some(value) = face_prop.or(font_lock_face_prop)
            && !value.is_nil()
        {
            face_values.push(value);
        }
    }
    // Use face-remapping-alist from the current buffer (strings inherit
    // the buffer context they're displayed in).
    let remapping = face_remapping_for_current_buffer(eval);
    face_view.resolve_face_values_with_remapping(&face_values, &remapping)
}

fn face_height_to_font_value(height: &FaceHeight) -> Value {
    match height {
        FaceHeight::Absolute(n) => Value::fixnum(*n as i64),
        FaceHeight::Relative(f) => Value::make_float(*f),
    }
}

fn font_weight_symbol(weight: FontWeight) -> &'static str {
    weight.symbol_name()
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn build_font_object(face: &RuntimeFace) -> Value {
    build_font_object_with_pixel_size(face, None)
}

/// GNU font objects carry the OPENED pixel size in FONT_SIZE (the XLFD's
/// pixel field prints it); pass `pixel_size` when the resolver knows it.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn build_font_object_with_pixel_size(
    face: &RuntimeFace,
    pixel_size: Option<i64>,
) -> Value {
    let fields = font_object_property_fields(face, pixel_size);
    let stable_name = font_name_for_face(face)
        .as_runtime_string_owned()
        .unwrap_or_else(|| "test-font".to_string());
    finish_opened_font(
        fields,
        None,
        None,
        OpenedFontMetrics::fallback(pixel_size.unwrap_or(1)),
        None,
        neomacs_display_protocol::font::ResolvedFontIdentity::from_memory(
            neomacs_display_protocol::font::FontBackendKind::Fontconfig,
            format!("test:{stable_name}"),
            0,
            None,
        ),
    )
}

/// Render an unresolved face request to its public XLFD without pretending
/// that the request is an opened font object.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn font_name_for_face(face: &RuntimeFace) -> Value {
    let mut fields = font_object_property_fields(face, None);
    fields[0] = Value::keyword(FONT_ENTITY_TAG);
    font_xlfd_name(&[Value::vector(fields)]).unwrap_or(Value::NIL)
}

fn font_object_property_fields(face: &RuntimeFace, pixel_size: Option<i64>) -> Vec<Value> {
    let mut elems = vec![Value::keyword(FONT_OBJECT_TAG)];

    let mut push_field = |name: &str, value: Value| {
        elems.push(keyword_name_value(name));
        elems.push(value);
    };

    if let Some(foundry) = face
        .foundry
        .as_ref()
        .and_then(font_value_text)
        .map(|text| Value::from_sym_id(intern(&text)))
    {
        push_field("foundry", foundry);
    }
    if let Some(family) = face
        .family
        .as_ref()
        .and_then(font_value_text)
        .map(|text| Value::from_sym_id(intern(&text)))
    {
        push_field("family", family);
    }
    // GNU's canonical style-table first names, as on entities.
    if let Some(weight) = face.weight {
        let name = font_weight_symbol(weight);
        let name = gnu_style_first_name(GNU_WEIGHT_TABLE, name).unwrap_or(name);
        push_field("weight", Value::from_sym_id(intern(name)));
    }
    if let Some(slant) = face.slant {
        let name = slant.symbol_name();
        let name = gnu_style_first_name(GNU_SLANT_TABLE, name).unwrap_or(name);
        push_field("slant", Value::from_sym_id(intern(name)));
    }
    if let Some(width) = face.width {
        let name = width.symbol_name();
        let name = gnu_style_first_name(GNU_WIDTH_TABLE, name).unwrap_or(name);
        push_field("width", Value::from_sym_id(intern(name)));
    }
    if let Some(height) = &face.height {
        push_field("height", face_height_to_font_value(height));
    }
    if let Some(px) = pixel_size {
        push_field("size", Value::fixnum(px));
    } else if let Some(height) = &face.height {
        push_field("size", face_height_to_font_value(height));
    }
    if pixel_size.is_some() {
        // A resolver-opened font: like GNU's opened font objects, carry the
        // entity registry and the scalable avgwidth 0 (GNU `QCavgwidth`) so
        // both XLFD rendering ("-0-iso10646-1") and `font-match-p` agree.
        push_field("registry", Value::from_sym_id(intern("iso10646-1")));
        push_field("avgwidth", Value::fixnum(0));
    }

    elems
}

fn finish_opened_font(
    mut fields: Vec<Value>,
    file: Option<&LispString>,
    full_name: Option<&LispString>,
    metrics: OpenedFontMetrics,
    capability: Option<std::sync::Arc<neovm_eval::emacs_core::eval::FontOtfCapability>>,
    identity: ResolvedFontIdentity,
) -> Value {
    // Render the public XLFD before changing the representation from an
    // ordinary property vector to the opaque `PVEC_FONT` tag.
    let mut xlfd_fields = fields.clone();
    xlfd_fields[0] = Value::keyword(FONT_ENTITY_TAG);
    let xlfd_source = Value::vector(xlfd_fields);
    let name = font_xlfd_name(&[xlfd_source]).unwrap_or(Value::NIL);
    let full_name = full_name
        .cloned()
        .map(Value::heap_string)
        .unwrap_or_else(|| Value::string(font_full_name(&fields, metrics.pixel_size)));
    // GNU `font_build_object` (src/font.c:260) stores the owning driver's
    // FONT_TYPE_INDEX symbol on every opened font object; `describe-char`
    // formats `(font-get font :type)` as the `<driver>:` prefix.
    fields.push(Value::keyword("type"));
    fields.push(Value::from_sym_id(intern(
        identity.backend.gnu_font_driver_name(),
    )));
    fields.push(Value::keyword("name"));
    fields.push(name);
    fields.push(Value::keyword("full-name"));
    fields.push(full_name);
    fields.push(Value::keyword("file"));
    fields.push(file.cloned().map(Value::heap_string).unwrap_or(Value::NIL));
    Value::make_font(FontObjectData::new(
        fields.into(),
        metrics,
        std::num::NonZeroU32::new(u32::try_from(metrics.pixel_size).unwrap_or(0))
            .unwrap_or(std::num::NonZeroU32::MIN),
        capability,
        identity,
    ))
}

fn build_font_entity_for_spec_match(
    matched: &neovm_eval::emacs_core::eval::ResolvedFontSpecMatch,
) -> Value {
    let mut elems = vec![Value::keyword(FONT_ENTITY_TAG)];

    let mut push_field = |name: &str, value: Value| {
        elems.push(keyword_name_value(name));
        elems.push(value);
    };

    if let Some(handle) = matched.coverage_handle {
        push_field(
            "neomacs-entity-handle",
            Value::fixnum(i64::from(handle.get())),
        );
    }
    if let Some(driver) = matched.driver {
        push_field("type", Value::from_sym_id(driver));
    }
    // GNU orders entity fields foundry-first (XLFD order); the foundry is
    // a symbol (e.g. GOOG) read from fontconfig FC_FOUNDRY.
    if let Some(foundry) = &matched.foundry {
        push_field(
            "foundry",
            Value::from_sym_id(intern(foundry.as_utf8_str().unwrap_or_default())),
        );
    }
    push_field(
        "family",
        Value::from_sym_id(intern(matched.family.as_utf8_str().unwrap_or_default())),
    );
    if let Some(registry) = &matched.registry {
        push_field(
            "registry",
            Value::from_sym_id(intern(registry.as_utf8_str().unwrap_or_default())),
        );
    }
    // Style symbols use GNU's canonical (first) style-table name —
    // font-get on a GNU entity reports e.g. `ultra-light`, never the
    // `extralight` alias; the XLFD's dashless spelling falls out of
    // `sanitize_style_field` stripping the dash.
    if let Some(weight) = matched.weight {
        let name = font_weight_symbol(weight);
        let name = gnu_style_first_name(GNU_WEIGHT_TABLE, name).unwrap_or(name);
        push_field("weight", Value::from_sym_id(intern(name)));
    }
    if let Some(slant) = matched.slant {
        let name = slant.symbol_name();
        let name = gnu_style_first_name(GNU_SLANT_TABLE, name).unwrap_or(name);
        push_field("slant", Value::from_sym_id(intern(name)));
    }
    if let Some(width) = matched.width {
        let name = width.symbol_name();
        let name = gnu_style_first_name(GNU_WIDTH_TABLE, name).unwrap_or(name);
        push_field("width", Value::from_sym_id(intern(name)));
    }
    if let Some(spacing) = matched.spacing {
        push_field("spacing", Value::fixnum(spacing as i64));
    }
    if let Some(postscript_name) = &matched.postscript_name {
        push_field(
            "neomacs-entity-postscript-name",
            Value::heap_string(postscript_name.clone()),
        );
    }
    if let Some(file) = &matched.file {
        push_field("neomacs-entity-file", Value::heap_string(file.clone()));
    }
    // Scalable entities carry average width 0 (GNU src/ftfont.c sets
    // FONT_AVGWIDTH_INDEX to 0, exposed as `QCavgwidth`); the XLFD renders it
    // as "0", not "*".
    push_field("avgwidth", Value::fixnum(0));

    let entity = Value::vector(elems);
    if let Some(size) = matched.size {
        font_put_entity_field(entity, "size", Value::fixnum(size.lisp_value()));
    }
    entity
}

/// Materialize the core's opaque opened-font object from one host resolution.
/// This is the sole host-to-Lisp construction boundary: identity, metrics,
/// capability, and public properties enter together and cannot drift later.
pub fn opened_font_from_resolved_match(
    face: &RuntimeFace,
    matched: &neovm_eval::emacs_core::eval::ResolvedFontMatch,
) -> Value {
    // GNU copies the entity's FONT_SPACING_INDEX into the opened font object
    // (`font_make_object`, src/font.c:226); `font-get :spacing` and
    // `font-xlfd-name` read it from there.  Fontconfig omits FC_SPACING for
    // proportional faces, so nil and "*" stay the common case.
    opened_font_from_resolved_match_with_size(face, matched, None, matched.font.resolved.spacing)
}

/// As [`opened_font_from_resolved_match`], but lets `open-font` keep GNU's
/// requested pixel operand in the object's `:size` even when the driver
/// opened a different usable strike (entity size 0 or a negative request).
fn opened_font_from_resolved_match_with_size(
    face: &RuntimeFace,
    matched: &neovm_eval::emacs_core::eval::ResolvedFontMatch,
    pixel_size: Option<i64>,
    spacing: Option<i32>,
) -> Value {
    let opened = &matched.font;
    let canonical = &opened.resolved;
    let mut selected = face.clone();
    selected.family = Some(Value::from_sym_id(intern(&canonical.family)));
    selected.foundry = opened
        .foundry
        .as_ref()
        .map(|foundry| Value::from_sym_id(intern(foundry.as_utf8_str().unwrap_or_default())));
    selected.weight = Some(FontWeight::from_css_weight(canonical.weight));
    selected.slant = Some(opened.slant);
    selected.width = Some(opened.width());
    let mut fields = font_object_property_fields(
        &selected,
        Some(pixel_size.unwrap_or_else(|| i64::from(opened.metrics.pixel_size.max(1)))),
    );
    if let Some(spacing) = spacing {
        fields.push(Value::keyword("spacing"));
        fields.push(Value::fixnum(i64::from(spacing)));
    }
    if let Some(postscript_name) = &canonical.postscript_name {
        fields.push(Value::keyword("postscript-name"));
        fields.push(Value::string(postscript_name.clone()));
    }
    finish_opened_font(
        fields,
        canonical
            .identity
            .file_path
            .as_deref()
            .map(LispString::from_utf8)
            .as_ref(),
        canonical
            .full_name
            .as_deref()
            .map(LispString::from_utf8)
            .as_ref(),
        OpenedFontMetrics::from_probe(opened.metrics),
        opened.capability.clone(),
        canonical.identity.clone(),
    )
}

/// Materialize the opaque opened-font object for `open-font`.
///
/// The host has already realized the exact entity; this is the display-side
/// construction boundary, sharing the property/finish pipeline with
/// [`opened_font_from_resolved_match`] so `font-get`, `query-font`, and
/// `font-info` cannot drift between frame-selected and Lisp-opened fonts.
#[doc(hidden)]
pub fn font_object_from_opened(
    opened: &neovm_eval::emacs_core::eval::ResolvedOpenedFont,
    driver_pixel_size: neovm_eval::emacs_core::eval::DriverPixelSize,
    reported_size: i64,
    spacing: Option<i32>,
) -> Value {
    let face = RuntimeFace::new("default");
    let matched = neovm_eval::emacs_core::eval::ResolvedFontMatch {
        font: opened.clone(),
        glyph_code: None,
    };
    // Build the name/full-name from the strike the driver actually opened
    // (GNU's XLFD uses font->pixel_size), then overwrite only the public
    // `:size` slot with the operand GNU's `font_open_entity` stored there.
    let object = opened_font_from_resolved_match_with_size(&face, &matched, None, spacing);
    let actual_size = i64::from(opened.metrics.pixel_size.max(1));
    let reports_request = match driver_pixel_size {
        neovm_eval::emacs_core::eval::DriverPixelSize::Opened(_) => false,
        neovm_eval::emacs_core::eval::DriverPixelSize::AsRequested(_) => true,
    };
    if reported_size == actual_size && !reports_request {
        return object;
    }
    let Some(data) = object.as_font_data() else {
        return object;
    };
    let mut fields = data.fields.as_slice().to_vec();
    let mut index = 1;
    while index + 1 < fields.len() {
        if fields[index]
            .as_symbol_name(neovm_value::tagged::SymbolMode::Bare)
            .is_some_and(|key| key.trim_start_matches(':') == "size")
        {
            fields[index + 1] = Value::fixnum(reported_size);
            break;
        }
        index += 2;
    }
    let mut metrics = data.metrics;
    if reports_request {
        // A driver that repeats a non-positive request (w32font) names the
        // object from that size, which `font_unparse_xlfd` writes as `*`,
        // and `query-font` returns it; the strike it rendered is unchanged.
        let mut xlfd_fields = fields.clone();
        xlfd_fields[0] = Value::keyword(FONT_ENTITY_TAG);
        let name = font_xlfd_name(&[Value::vector(xlfd_fields)]).unwrap_or(Value::NIL);
        font_parse_set(&mut fields, "name", name);
        metrics.pixel_size = driver_pixel_size.lisp_value();
    }
    Value::make_font(neovm_value::tagged::header::FontObjectData::new(
        neovm_value::tagged::header::LispValueVec::owned(fields),
        metrics,
        data.render_pixel_size,
        data.capability.clone(),
        data.identity.clone(),
    ))
}

/// [`font_object_from_opened`] for the eval hook table (`open-font` builds
/// its object on the calling thread, S3b.1 class 1b-v).
pub(crate) fn font_object_for_opened_entity(
    opened: &neovm_eval::emacs_core::eval::OpenedFontEntity,
) -> Value {
    font_object_from_opened(
        &opened.font,
        opened.driver_pixel_size,
        opened.reported_size,
        opened.spacing,
    )
}

pub(crate) fn font_name_value(font_like: &Value) -> Option<Value> {
    match font_like.kind() {
        ValueKind::String => Some(*font_like),
        ValueKind::Veclike(VecLikeType::FontSpec | VecLikeType::Vector | VecLikeType::Font)
            if is_font(font_like) =>
        {
            let elems = font_value_fields(font_like)?;
            if let Some(value) = font_vector_get_flexible(elems, "name") {
                return match value.kind() {
                    ValueKind::String => Some(value),
                    ValueKind::Symbol(sym) => Some(Value::string(resolve_sym(sym).to_owned())),
                    _ => None,
                };
            }
            match font_xlfd_name(&[*font_like]) {
                Ok(v) if v.is_string() => Some(v),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Project a font object to GNU's public frame parameter, its canonical
/// opened name. Startup and subsequent frame changes share this projection.
pub fn public_frame_font_parameter_value(font_like: Value) -> Value {
    if is_font(&font_like) {
        font_name_value(&font_like).unwrap_or(font_like)
    } else {
        font_like
    }
}

fn font_value_matches_frame_font_parameter(
    frame: &crate::window::Frame,
    requested: &Value,
) -> bool {
    let Some(frame_font) = frame.known_parameter(FrameParam::Font) else {
        return false;
    };
    match (frame_font.kind(), requested.kind()) {
        (ValueKind::String, ValueKind::String) => {
            frame_font.as_lisp_string() == requested.as_lisp_string()
        }
        _ => false,
    }
}

/// The two GNU face-realization domains.
///
/// A terminal may carry host-side font metadata (for example, a cell metric
/// or bootstrap placeholder), but GNU `realize_tty_face` does not attach a
/// font object to the realized face.  Keep that metadata out of Lisp face
/// attributes by making the realization domain an exhaustive choice rather
/// than inferring it from the presence of `font-parameter`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FrameFontRealization {
    Terminal,
    WindowSystem,
}

impl FrameFontRealization {
    pub(crate) fn for_frame(frame: &crate::window::Frame) -> Self {
        match frame.effective_window_system() {
            None => Self::Terminal,
            Some(_) => Self::WindowSystem,
        }
    }

    /// GNU's `internal-set-lisp-face-attribute` compiles `:font` and
    /// `:fontset` support only for window-system faces.  A TTY face stores
    /// neither attribute even when its frame reports the synthetic `"tty"`
    /// font parameter.
    pub(crate) const fn stores_face_font_attributes(self) -> bool {
        match self {
            Self::Terminal => false,
            Self::WindowSystem => true,
        }
    }
}

pub(crate) fn live_frame_font_attribute_fallback(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    attr: LFaceAttr,
) -> Option<Value> {
    let frame = eval.frame_manager().get(frame_id)?;
    match FrameFontRealization::for_frame(frame) {
        FrameFontRealization::Terminal => return None,
        FrameFontRealization::WindowSystem => {}
    }
    let font_value = frame.frame_font?;
    if !is_font(&font_value) {
        return None;
    }

    if attr == LFaceAttr::Font {
        // A live graphical face owns the opened font, not the request that
        // selected it.  GNU's `internal-get-lisp-face-attribute` consequently
        // exposes a font object here; callers such as `startup.el` rely on
        // that type when passing the result to `font-xlfd-name`/`font-match-p`.
        // The frame's typed `FrameParam::Font` slot exposes this opened
        // object's canonical name separately.
        return Some(font_value);
    }

    derived_face_attrs_from_font_value(&font_value)
        .into_iter()
        .find_map(|(derived_attr, derived_value)| (derived_attr == attr).then_some(derived_value))
}

/// GNU font.c style tables (weight/slant/width). Each row is the aliases of
/// one numeric style value; `font_style_symbolic` reports the FIRST name,
/// which is what `font_unparse_fcname` prints in the fontconfig-style full
/// name (e.g. "extra-bold").
const GNU_WEIGHT_TABLE: &[&[&str]] = &[
    &["thin"],
    &["ultra-light", "ultralight", "extra-light", "extralight"],
    &["light"],
    &["semi-light", "semilight", "demilight"],
    &["regular", "normal", "unspecified", "book"],
    &["medium"],
    &["semi-bold", "semibold", "demibold", "demi-bold", "demi"],
    &["bold"],
    &["extra-bold", "extrabold", "ultra-bold", "ultrabold"],
    &["black", "heavy"],
    &["ultra-heavy", "ultraheavy"],
];
const GNU_SLANT_TABLE: &[&[&str]] = &[
    &["reverse-oblique", "ro"],
    &["reverse-italic", "ri"],
    &["normal", "r", "unspecified"],
    &["italic", "i", "ot"],
    &["oblique", "o"],
];
const GNU_WIDTH_TABLE: &[&[&str]] = &[
    &["ultra-condensed", "ultracondensed"],
    &["extra-condensed", "extracondensed"],
    &["condensed", "compressed", "narrow"],
    &["semi-condensed", "semicondensed", "demicondensed"],
    &["normal", "medium", "regular", "unspecified"],
    &["semi-expanded", "semiexpanded", "demiexpanded"],
    &["expanded"],
    &["extra-expanded", "extraexpanded"],
    &["ultra-expanded", "ultraexpanded", "wide"],
];

/// Map a style symbol name to GNU's canonical (first) table name.
fn gnu_style_first_name(
    table: &'static [&'static [&'static str]],
    name: &str,
) -> Option<&'static str> {
    table
        .iter()
        .find(|row| row.contains(&name))
        .map(|row| row[0])
}

/// Open an entity at the requested size and return an immutable pure-Rust
/// snapshot of its `font-info` payload, following GNU font.c `font_open_entity`.
/// A fixed-size entity takes precedence over the request; a driver-chosen size
/// is the native driver's call. The returned names describe that opened font,
/// never the frame font.
fn font_info_snapshot_for_entity(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: crate::window::FrameId,
    entity: &Value,
    requested_size: FontOpeningSize,
) -> Result<Option<neovm_eval::emacs_core::eval::data::face::CachedNamedFontInfo>, Flow> {
    let symbol_mode = eval.symbol_mode();
    let Some(elems) = entity.as_vector_data().map(|elems| elems.clone()) else {
        return Ok(None);
    };
    let size = font_vector_get_flexible(&elems, "size")
        .and_then(|value| match value.kind() {
            ValueKind::Fixnum(n) => u32::try_from(n).ok().and_then(std::num::NonZeroU32::new),
            _ => None,
        })
        .map(FontOpeningSize::Pixels)
        .unwrap_or(requested_size);
    let keyword_field = |name: &str| {
        let mut index = 1;
        while index + 1 < elems.len() {
            if elems[index]
                .as_symbol_name(symbol_mode)
                .is_some_and(|key| key.strip_prefix(':') == Some(name))
            {
                return Some(elems[index + 1]);
            }
            index += 2;
        }
        None
    };
    let text_field = |name| {
        font_vector_get_flexible(&elems, name).and_then(|value| font_value_text_lisp_string(&value))
    };
    let internal_text_field =
        |name| keyword_field(name).and_then(|value| font_value_text_lisp_string(&value));
    let handle = keyword_field("neomacs-entity-handle")
        .and_then(|value| value.as_int())
        .and_then(|value| u32::try_from(value).ok())
        .and_then(neovm_value::display_vocab::FontEntityHandle::new);
    let request = neovm_eval::emacs_core::eval::FontEntityMetricsRequest {
        frame_id,
        handle,
        family: text_field("family"),
        registry: text_field("registry"),
        file: internal_text_field("neomacs-entity-file"),
        postscript_name: internal_text_field("neomacs-entity-postscript-name"),
        weight: font_vector_get_flexible(&elems, "weight").and_then(font_weight_from_value),
        slant: font_vector_get_flexible(&elems, "slant").and_then(font_slant_from_value),
        width: font_vector_get_flexible(&elems, "width").and_then(|value| {
            value
                .as_symbol_name(symbol_mode)
                .and_then(FontWidth::from_symbol)
        }),
        size,
    };
    // Where the display host is (S3b.1 class 1b-ii). A host refusal is "no
    // metrics" as before; a quit or other hop terminal propagates.
    // ENTITY may be freshly built (a font name) and ELEMS is its field
    // copy: both are read after the hops below (S3b.1 hop-roots).
    let roots: Vec<Value> = std::iter::once(*entity)
        .chain(elems.iter().copied())
        .collect();
    let Some(opened) = eval.routed_host_hop(roots.as_slice(), |eval| {
        routed_entity_metrics(eval, request)
    })?
    else {
        return Ok(None);
    };
    let probe = opened.metrics;
    let driver_pixel_size = opened.driver_pixel_size;
    let file = opened.file.or_else(|| {
        keyword_field("neomacs-entity-file").and_then(|value| value.as_lisp_string().cloned())
    });
    // Element 14: (opentype GSUB . GPOS) like GNU's
    // `Fcons (Qopentype, otf_capability (font))` (font.c Ffont_info).
    let capability = match opened.capability {
        Some(capability) => Some(capability),
        None => match file
            .as_ref()
            .and_then(|s| s.as_utf8_str())
            .map(str::to_owned)
        {
            Some(file_path) => eval.routed_host_hop(roots.as_slice(), |eval| {
                otf_capability_data(eval, &file_path)
            })?,
            None => None,
        },
    };

    let (
        foundry,
        family,
        weight,
        slant,
        set_width,
        adstyle,
        _pixel,
        resx,
        spacing_field,
        avg_width,
        registry,
    ) = xlfd_fields_from_font_vector(&elems);
    // GNU `font_unparse_xlfd` writes `*` for a pixel size of zero or less.
    let xlfd_pixels = driver_pixel_size
        .xlfd_pixels()
        .map_or_else(|| "*".to_owned(), |pixels| pixels.to_string());
    let opened_name = format!(
        "-{}-{}-{}-{}-{}-{}-{}-*-{}-{}-{}-{}",
        foundry,
        family,
        weight,
        slant,
        set_width,
        adstyle,
        xlfd_pixels,
        resx,
        spacing_field,
        avg_width,
        registry
    );
    let full_name = font_full_name(&elems, driver_pixel_size.lisp_value());

    let metrics = OpenedFontMetrics {
        pixel_size: driver_pixel_size.lisp_value(),
        ..OpenedFontMetrics::from_probe(probe)
    };
    Ok(Some(
        neovm_eval::emacs_core::eval::data::face::CachedNamedFontInfo {
            opened_name,
            full_name,
            metrics,
            file,
            capability,
        },
    ))
}

/// Materialize a fresh 14-element Lisp vector (with fresh strings and a fresh
/// OpenType capability cons tree) from an immutable [`CachedNamedFontInfo`].
fn materialize_named_font_info(
    info: &neovm_eval::emacs_core::eval::data::face::CachedNamedFontInfo,
) -> Value {
    let file_value = info
        .file
        .clone()
        .map(Value::heap_string)
        .unwrap_or(Value::NIL);
    let capability = info
        .capability
        .as_deref()
        .map(otf_capability_to_lisp)
        .unwrap_or(Value::NIL);
    info.metrics.info_vector(
        OpenedFontNames {
            opened: Value::string(&info.opened_name),
            full: Value::string(&info.full_name),
        },
        file_value,
        capability,
    )
}

/// `font-info`'s metrics probe where the display host is (S3b.1 class
/// 1b-ii): main directly, a hosted worker over the encoded font hop. A host
/// refusal or no catalog is `None`, as the direct body's `.ok()` was; a
/// damaged reply is `(error MESSAGE)`; a quit or other hop terminal
/// propagates.
fn routed_entity_metrics(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: neovm_eval::emacs_core::eval::FontEntityMetricsRequest,
) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontEntityMetrics>, Flow> {
    match eval.host_route_tier() {
        neovm_eval::emacs_core::eval::HostRouteTier::LocalMain => {
            return Ok(eval
                .with_local_display_host(|_eval, host| host.probe_font_entity_metrics(request))
                .expect("LocalMain has host")
                .ok()
                .flatten());
        }
        neovm_eval::emacs_core::eval::HostRouteTier::NoHost => return Ok(None),
        neovm_eval::emacs_core::eval::HostRouteTier::RoutedGreen(_)
        | neovm_eval::emacs_core::eval::HostRouteTier::RoutedParallel(_) => {}
    }
    use neovm_eval::emacs_core::eval::font_host::{
        EntityMetricsRequestWire, FontHostReply, FontHostRequest,
    };
    let encoded =
        neovm_eval::host_effect::encoded::encode(&EntityMetricsRequestWire::from_request(&request))
            .map_err(|err| signal("error", vec![Value::string(err)]))?;
    match eval.font_host_reply(FontHostRequest::EntityMetrics(encoded))? {
        Some(FontHostReply::EntityMetrics(Some(metrics))) => {
            let wire: neovm_eval::emacs_core::eval::font_host::EntityMetricsWire =
                neovm_eval::host_effect::encoded::decode(&metrics)
                    .map_err(|err| signal("error", vec![Value::string(err)]))?;
            wire.into_metrics().map(Some).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("damaged font entity metrics reply")],
                )
            })
        }
        Some(_) | None => Ok(None),
    }
}

/// GNU font_unparse_fcname, shared by stored objects and entity probes.
/// A backend-provided native full name takes precedence at object creation.
fn font_full_name(fields: &[Value], pixel_size: i64) -> String {
    let text_field = |key| {
        font_vector_get_flexible(fields, key)
            .map(|value| font_spec_field_to_string(&value))
            .unwrap_or_else(|| "*".to_string())
    };
    let foundry = text_field("foundry");
    let family = text_field("family");
    // family:pixelsize=N[:foundry=F][:weight=W]
    // [:slant=S][:width=W][:spacing=N]:scalable=true (avgwidth 0).
    let mut full_name = String::new();
    full_name.push_str(&family);
    full_name.push_str(&format!(":pixelsize={pixel_size}"));
    if foundry != "*" {
        full_name.push_str(&format!(":foundry={foundry}"));
    }
    let style = |key: &str, table: &'static [&'static [&'static str]]| -> Option<&'static str> {
        font_vector_get_flexible(fields, key)
            .and_then(|value| value.as_bare_symbol_name())
            .and_then(|name| gnu_style_first_name(table, name.trim_start_matches(':')))
    };
    if let Some(name) = style("weight", GNU_WEIGHT_TABLE) {
        full_name.push_str(&format!(":weight={name}"));
    }
    if let Some(name) = style("slant", GNU_SLANT_TABLE).or(Some("normal")) {
        full_name.push_str(&format!(":slant={name}"));
    }
    full_name.push_str(&format!(
        ":width={}",
        style("width", GNU_WIDTH_TABLE).unwrap_or("normal")
    ));
    if let Some(spacing) =
        font_vector_get_flexible(fields, "spacing").and_then(|value| match value.kind() {
            ValueKind::Fixnum(n) => Some(n),
            _ => None,
        })
    {
        full_name.push_str(&format!(":spacing={spacing}"));
    }
    full_name.push_str(":scalable=true");

    full_name
}

/// OpenType capability snapshot for a font file, or `None` when unavailable.
/// FILE's OpenType capability where the display host is (S3b.1 class
/// 1b-ii). A host refusal or no catalog is `None`, as before; a quit or other
/// hop terminal propagates.
fn otf_capability_data(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    file: &str,
) -> Result<Option<std::sync::Arc<neovm_eval::emacs_core::eval::FontOtfCapability>>, Flow> {
    match eval.host_route_tier() {
        neovm_eval::emacs_core::eval::HostRouteTier::LocalMain => {
            return Ok(eval
                .with_local_display_host(|_eval, host| host.font_otf_capability(file, 0))
                .expect("LocalMain has host")
                .ok()
                .flatten());
        }
        neovm_eval::emacs_core::eval::HostRouteTier::NoHost => return Ok(None),
        neovm_eval::emacs_core::eval::HostRouteTier::RoutedGreen(_)
        | neovm_eval::emacs_core::eval::HostRouteTier::RoutedParallel(_) => {}
    }
    use neovm_eval::emacs_core::eval::font_host::{FontHostReply, FontHostRequest};
    Ok(
        match eval.font_host_reply(FontHostRequest::OtfCapability {
            file: file.to_owned(),
            index: 0,
        })? {
            Some(FontHostReply::Otf(Some((gsub, gpos)))) => Some(std::sync::Arc::new(
                neovm_eval::emacs_core::eval::FontOtfCapability { gsub, gpos },
            )),
            Some(_) | None => None,
        },
    )
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static OPENED_FONT_OTF_BUILDS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
fn note_opened_font_otf_build() {
    OPENED_FONT_OTF_BUILDS.with(|count| {
        count.set(count.get().saturating_add(1));
    });
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn note_opened_font_otf_build() {}

#[cfg(any(test, feature = "test-support"))]
#[cfg(test)]
pub(crate) fn reset_opened_font_otf_builds() {
    OPENED_FONT_OTF_BUILDS.with(|count| count.set(0));
}

#[cfg(any(test, feature = "test-support"))]
#[cfg(test)]
pub(crate) fn opened_font_otf_builds() -> u64 {
    OPENED_FONT_OTF_BUILDS.with(|count| count.get())
}

fn otf_capability_pair_to_lisp(caps: &neovm_eval::emacs_core::eval::FontOtfCapability) -> Value {
    note_opened_font_otf_build();
    Value::cons(otf_side_to_lisp(&caps.gsub), otf_side_to_lisp(&caps.gpos))
}

fn otf_capability_to_lisp(caps: &neovm_eval::emacs_core::eval::FontOtfCapability) -> Value {
    Value::cons(Value::symbol("opentype"), otf_capability_pair_to_lisp(caps))
}

/// Lisp form of one GSUB/GPOS side: list of `(SCRIPT (LANGSYS FEATURES...)
/// ...)`, default langsys printed as `nil`; `nil` for an empty side —
/// mirroring GNU `hbfont_otf_features`.
fn otf_side_to_lisp(side: &neovm_eval::emacs_core::eval::OtfSideCapability) -> Value {
    let scripts: Vec<Value> = side
        .iter()
        .map(|(script, lang_syses)| {
            let langsys_values: Vec<Value> = lang_syses
                .iter()
                .map(|(tag, features)| {
                    let feature_values: Vec<Value> = features
                        .iter()
                        .map(|feature| Value::from_sym_id(intern(feature)))
                        .collect();
                    Value::cons(
                        tag.as_deref()
                            .map(|tag| Value::from_sym_id(intern(tag)))
                            .unwrap_or(Value::NIL),
                        Value::list(feature_values),
                    )
                })
                .collect();
            Value::cons(
                Value::from_sym_id(intern(script)),
                Value::list(langsys_values),
            )
        })
        .collect();
    Value::list(scripts)
}

/// GNU `face_for_char` consults `use-default-font-for-symbols` and
/// `char-script-table` live on every character lookup (src/fontset.c:930-948
/// at a360712c9d272d950d8d8255ef74570f7e90b7d9) before the fontset
/// fallback. The display host owns a separate font-selection state, so the
/// evaluator publishes those inputs at the same point GNU reads them. An
/// unbound `use-default-font-for-symbols` keeps the DEFVAR_BOOL default,
/// like GNU's C global outliving any Lisp `makunbound`.
fn symbol_font_policy_inputs(
    eval: &mut neovm_eval::emacs_core::eval::Context,
) -> (bool, Option<Value>) {
    let use_primary_font = neovm_eval::emacs_core::builtins::symbols::builtin_symbol_value_1(
        eval,
        Value::symbol(neovm_value::intern::WellKnown::UseDefaultFontForSymbols),
    )
    .map(|value| !value.is_nil())
    .unwrap_or(true);
    let char_script_table = neovm_eval::emacs_core::builtins::symbols::builtin_symbol_value_1(
        eval,
        Value::symbol(neovm_value::intern::WellKnown::CharScriptTable),
    )
    .ok();
    (use_primary_font, char_script_table)
}

/// GNU `Fget_char_property (pos, Qcharset, object)` remapped via
/// `font-encoding-charset-alist` (`src/fontset.c:991-1003`, `:1058-1070`).
///
/// Delegates to the canonical edit-layer `get-char-property` implementation so
/// cons-valued overlay priorities `(major . minor)`, `category`-inherited
/// `charset`/`priority` properties, `char-property-alias-alist`, and
/// `default-text-properties` all match GNU Emacs 31.1.
fn preferred_charset_from_char_property(
    eval: &neovm_eval::emacs_core::eval::Context,
    pos: i64,
    object: Value,
) -> Option<SymId> {
    let args = [Value::fixnum(pos), Value::symbol("charset"), object];
    let prop = neovm_edit::emacs_core::textprop::builtin_get_char_property_with_window_lookup(
        eval.variables(),
        &eval.edit.buffers,
        neovm_eval::emacs_core::eval::data::window_state::char_property_window_lookup(Some(
            &eval.frame_manager(),
        )),
        &args,
    )
    .ok()?;
    super::fontset::preferred_charset_from_property(eval, prop)
}

pub(crate) fn resolve_font_match(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    character: neovm_value::emacs_char::EmacsChar,
    face: &RuntimeFace,
    realized_fontset: Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef>,
    preferred_charset: Option<SymId>,
) -> Result<Option<neovm_eval::emacs_core::eval::ResolvedFontMatch>, Flow> {
    // GNU reads `face-font-rescale-alist` inside `font_rescale_ratio` at every
    // font open. Capture the caller's live binding here, at the evaluator
    // boundary, so this open carries it and no other thread or `let` scope
    // can observe it.
    let rescale_rules = capture_frame_rescale_rules(eval, frame_id);
    // GNU `reorder_font_vector` reads `current-iso639-language` live while
    // ranking a spec with `:lang` and no charset definition.
    let _ = super::fontset::refresh_current_iso639_language(eval);
    let (use_primary_font, char_script_table) = symbol_font_policy_inputs(eval);
    let (realized_face_id, realized_face_epoch, frame_font) = match realized_fontset {
        Some(face) => (Some(face.face_id), Some(face.epoch), face.frame_font),
        None => (None, None, false),
    };
    let request = super::display_host::FontResolveRequest {
        frame_id,
        device_scale: frame_device_scale(eval.frame_manager(), frame_id),
        character,
        face: face.clone(),
        realized_face_id,
        realized_face_epoch,
        frame_font,
        preferred_charset,
        rescale_rules: std::sync::Arc::clone(&rescale_rules),
    };
    match eval.host_route_tier() {
        neovm_eval::emacs_core::eval::HostRouteTier::LocalMain => {
            return Ok(eval
                .with_local_display_host(|_eval, host| {
                    host.synchronize_symbol_font_policy(use_primary_font, char_script_table);
                    host.resolve_font_for_char(request).ok().flatten()
                })
                .flatten());
        }
        neovm_eval::emacs_core::eval::HostRouteTier::NoHost => return Ok(None),
        neovm_eval::emacs_core::eval::HostRouteTier::RoutedGreen(_)
        | neovm_eval::emacs_core::eval::HostRouteTier::RoutedParallel(_) => {}
    }
    // A hosted worker (S3b.1 class 1b-iii): read the face's font attributes
    // and the symbol-font policy here, where the Lisp values live, and send
    // the plain query over the encoded font hop. A host refusal is "no
    // match" as the direct body's `.ok()` was; a quit propagates.
    use neovm_eval::emacs_core::eval::font_host::{
        CharFontRequestWire, FontHostReply, FontHostRequest,
    };
    let policy = neovm_eval::emacs_core::eval::SymbolFontPolicyInputs {
        use_primary_font,
        char_script_table_identity: char_script_table.map(|table| table.bits()),
        char_script_table_generation: super::fontset::char_script_table_generation(),
        symbol_ranges: if use_primary_font {
            super::fontset::symbol_script_ranges(char_script_table.as_ref())
        } else {
            Vec::new()
        },
    };
    let query = neovm_eval::emacs_core::eval::CharFontQuery::from_request(&request);
    let encoded =
        neovm_eval::host_effect::encoded::encode(&CharFontRequestWire::new(&policy, &query))
            .map_err(|err| signal("error", vec![Value::string(err)]))?;
    match eval.font_host_reply(FontHostRequest::ResolveForChar(encoded))? {
        Some(FontHostReply::CharMatch(Some(matched))) => {
            neovm_eval::host_effect::encoded::decode(&matched)
                .ok()
                .and_then(|wire| wire.into_match())
                .map(Some)
                .ok_or_else(|| signal("error", vec![Value::string("host reply decoding failed")]))
        }
        Some(_) | None => Ok(None),
    }
}

/// The face id redisplay sealed for this window's buffer position.
///
/// The driver is taken via [`neovm_eval::emacs_core::eval::Context::with_font_driver`]
/// so a nested call does not borrow it twice and unwinds always restore the
/// slot. While `realized_fontset` holds the driver, any nested `FontDriver`
/// call (`shape_gstring`, `glyph_text_metrics`, or `realized_fontset`) observes
/// `None`; production lookups do not invoke Lisp or re-enter the driver.
/// `None` (no driver, nested borrow, or layout engine already borrowed) keeps
/// the implicit fontset.
fn realized_fontset_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    window_id: WindowId,
    lisp_pos: i64,
) -> Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef> {
    eval.with_font_driver(|eval, driver| {
        driver.realized_fontset(eval, frame_id, window_id, lisp_pos)
    })?
}

/// `(font-at POSITION &optional WINDOW STRING)` -- resolve the effective font
/// object for the target buffer or string position.
pub(crate) fn font_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("font-at", &args, 1)?;
    expect_max_args("font-at", &args, 3)?;

    let (frame_id, window_id) = resolve_live_window_for_font_at(eval, args.get(1))?;
    let (window_buffer_id, has_window_system) = {
        let frame = eval
            .frame_manager()
            .get(frame_id)
            .ok_or_else(|| signal("error", vec![Value::string("No selected frame")]))?;
        let window = frame
            .find_window(window_id)
            .ok_or_else(|| signal("error", vec![Value::string("Window not found")]))?;
        (
            window.buffer_id(),
            frame.effective_window_system().is_some(),
        )
    };

    if let Some(string_value) = args.get(2)
        && !string_value.is_nil()
    {
        if !string_value.is_string() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), *string_value],
            ));
        };
        let pos = match args[0].kind() {
            ValueKind::Fixnum(n) => n,
            _other => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("fixnump"), args[0]],
                ));
            }
        };
        let string = string_value
            .as_lisp_string()
            .expect("string object must carry LispString payload");
        let char_len = string.schars() as i64;
        if !(0 <= pos && pos < char_len) {
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![*string_value, Value::fixnum(pos)],
            ));
        }
        if !has_window_system {
            return Ok(Value::NIL);
        }
        let face_view = FrameFaceView::new(eval, frame_id, true);
        let char_pos = usize::try_from(pos).expect("validated non-negative string position");
        let bytepos = if string.is_multibyte() {
            neovm_value::emacs_char::char_to_byte_pos(string.as_bytes(), char_pos)
        } else {
            char_pos
        };
        let face = resolved_face_at_string_char_pos(
            eval,
            &face_view,
            *string_value,
            CharPos0::new(char_pos),
        );
        let code = if string.is_multibyte() {
            neovm_value::emacs_char::string_char(&string.as_bytes()[bytepos..])
                .0
                .code()
        } else {
            string.as_bytes()[bytepos] as u32
        };
        let Some(character) = neovm_value::emacs_char::EmacsChar::from_code(code) else {
            return Ok(Value::NIL);
        };
        let preferred_charset =
            preferred_charset_from_char_property(eval, char_pos as i64, *string_value);
        // A string position has no buffer face cache. GNU resolves it through
        // `face_at_string_position`; this caller keeps the implicit fontset.
        if let Some(matched) =
            resolve_font_match(eval, frame_id, character, &face, None, preferred_charset)?
        {
            return Ok(realized_face_font_object(eval, frame_id, &face, &matched));
        }
        return Ok(Value::NIL);
    }

    let current_buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    if window_buffer_id != Some(current_buffer_id) {
        return Err(signal(
            "error",
            vec![Value::string(
                "Specified window is not displaying the current buffer",
            )],
        ));
    }

    let pos = neovm_eval::emacs_core::builtins::expect_integer_or_marker_in_buffers(
        &eval.edit.buffers,
        &args[0],
    )?;
    let buffer = eval
        .edit
        .buffers
        .get(current_buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let beg = buffer.point_min_lisp_char_pos().as_i64();
    let end = buffer.point_max_lisp_char_pos().as_i64();
    if !(beg <= pos && pos < end) {
        return Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![args[0], Value::fixnum(beg), Value::fixnum(end)],
        ));
    }

    if !has_window_system {
        return Ok(Value::NIL);
    }

    let face_view = FrameFaceView::new(eval, frame_id, true);
    let bytepos = buffer.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(pos));
    let face = resolved_face_at_buffer_byte(eval, &face_view, buffer, bytepos);
    let character = buffer
        .char_code_at_emacs_byte_pos(bytepos)
        .and_then(neovm_value::emacs_char::EmacsChar::from_code)
        .ok_or_else(|| {
            signal(
                LispCondition::ArgsOutOfRange,
                vec![args[0], Value::fixnum(beg), Value::fixnum(end)],
            )
        })?;
    let preferred_charset = preferred_charset_from_char_property(eval, pos, Value::NIL);
    let realized_fontset = realized_fontset_at(eval, frame_id, window_id, pos);
    if let Some(matched) = resolve_font_match(
        eval,
        frame_id,
        character,
        &face,
        realized_fontset,
        preferred_charset,
    )? {
        return Ok(realized_face_font_object(eval, frame_id, &face, &matched));
    }
    Ok(Value::NIL)
}

/// Memoizable face classification for a buffer position during a single
/// non-Lisp automatic-composition resolution pass.
///
/// Only positions with no covering overlays and either no face property
/// (`Default`) or a single named face symbol (`NamedTextProp`) enter the
/// pass-local memo table. Positions with overlays, face plists, or face lists
/// bypass the memo and resolve their `RuntimeFace` directly while still
/// sharing the pass's validated frame/window/remapping state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CompositionFaceKey {
    Default,
    NamedTextProp(SymId),
}

type CompositionFontCacheKey = (
    neovm_value::emacs_char::EmacsChar,
    CompositionFaceKey,
    Option<neovm_eval::emacs_core::eval::font_shape::RealizedFaceRef>,
    Option<SymId>,
);

/// Pure-Rust, GC-safe cache held by one [`DisplayCompositionFontMemo`] (one
/// window's `resolve_automatic_composition_advances` pass).
///
/// Stores ZERO raw Lisp `Value`s: resolved fonts are indexed indirectly by
/// their key into `frame.face_realization.opened_font_objects` (which is a
/// GC root), so a GC cycle during a font open can never leave a dangling
/// handle in the pass.
struct CompositionFontPassCache {
    buffer_id: neovm_edit::buffer::BufferId,
    buffer_modiff: i64,
    overlay_modified_tick: i64,
    face_change_count: u64,
    window_id: WindowId,
    frame_id: FrameId,
    has_window_system: bool,
    remapping: FaceRemapping,
    default_face: RuntimeFace,
    overlays_empty: bool,
    no_text_face_props: bool,
    no_charset_props: bool,
    resolved_fonts: rustc_hash::FxHashMap<
        CompositionFontCacheKey,
        Option<neovm_eval::emacs_core::eval::data::face::RealizedFontObjectKey>,
    >,
}

impl CompositionFontPassCache {
    fn is_valid_for(
        &self,
        buffer_id: neovm_edit::buffer::BufferId,
        buffer_modiff: i64,
        overlay_modified_tick: i64,
        face_change_count: u64,
    ) -> bool {
        self.buffer_id == buffer_id
            && self.buffer_modiff == buffer_modiff
            && self.overlay_modified_tick == overlay_modified_tick
            && self.face_change_count == face_change_count
    }
}

enum CompositionFontPassState {
    /// Pass is active, awaiting first lookup (or invalidated after Lisp ran).
    Armed,
    /// Pass has validated buffer/window/frame state and memoizes font keys.
    Warm(Box<CompositionFontPassCache>),
}

/// The display layer's
/// [`CompositionFontMemo`](neovm_eval::emacs_core::eval::display_query_hooks::CompositionFontMemo):
/// the pass cache, built on the first lookup and rebuilt when Lisp ran or the
/// buffer, overlays or faces changed since.
struct DisplayCompositionFontMemo {
    /// GNU `it->w`: the window whose frame and faces supply the fonts. It need
    /// not display the current buffer.
    window: WindowId,
    state: CompositionFontPassState,
}

impl neovm_eval::emacs_core::eval::display_query_hooks::CompositionFontMemo
    for DisplayCompositionFontMemo
{
    fn font_or_frame_at(
        &mut self,
        eval: &mut neovm_eval::emacs_core::eval::Context,
        pos: i64,
    ) -> Option<Value> {
        let state = std::mem::replace(&mut self.state, CompositionFontPassState::Armed);
        let mut active_cache = match state {
            CompositionFontPassState::Warm(cache) => {
                let still_valid = eval.edit.buffers.current_buffer().is_some_and(|buf| {
                    cache.is_valid_for(
                        buf.id(),
                        buf.modified_tick(),
                        buf.overlay_modified_tick(),
                        eval.face_change_count(),
                    )
                });
                if still_valid {
                    Some(cache)
                } else {
                    build_composition_font_pass_cache(eval, self.window)
                }
            }
            CompositionFontPassState::Armed => build_composition_font_pass_cache(eval, self.window),
        };
        let result = match active_cache.as_deref_mut() {
            Some(cache) => composition_font_or_frame_at_with_pass(eval, pos, cache),
            None => None,
        };
        self.state = match active_cache {
            Some(cache) => CompositionFontPassState::Warm(cache),
            None => CompositionFontPassState::Armed,
        };
        result
    }

    fn invalidate(&mut self) {
        if matches!(self.state, CompositionFontPassState::Warm(_)) {
            self.state = CompositionFontPassState::Armed;
        }
    }
}

/// A fresh composition font pass for the automatic compositions laid out in
/// WINDOW, to thread through
/// `resolve_automatic_composition_gstrings_in_buffer`.
pub fn composition_font_pass(
    window: WindowId,
) -> neovm_eval::emacs_core::eval::display_query_hooks::CompositionFontPass {
    neovm_eval::emacs_core::eval::display_query_hooks::CompositionFontPass::new(Box::new(
        DisplayCompositionFontMemo {
            window,
            state: CompositionFontPassState::Armed,
        },
    ))
}

fn composition_mode_allowed(eval: &mut neovm_eval::emacs_core::eval::Context) -> bool {
    let mode = eval.visible_variable_value_or_nil("auto-composition-mode");
    if mode.is_nil() {
        return false;
    }
    if let Some(inhibited_tty) = mode.as_utf8_str()
        && let Ok(tty) = super::terminal::pure::builtin_tty_type(eval, &[])
        && tty.as_utf8_str() == Some(inhibited_tty)
    {
        return false;
    }
    true
}

fn build_composition_font_pass_cache(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    window_id: WindowId,
) -> Option<Box<CompositionFontPassCache>> {
    if !composition_mode_allowed(eval) {
        return None;
    }
    let current_buffer_id = eval.edit.buffers.current_buffer_id()?;
    let frame_id = eval.frame_manager().find_window_frame_id(window_id)?;
    let has_window_system = eval
        .frame_manager()
        .get(frame_id)
        .is_some_and(|frame| frame.effective_window_system().is_some());

    if has_window_system {
        eval.sync_runtime_faces_for_frame(frame_id);
    }

    let face_change_count = eval.face_change_count();
    let default_text_props_nil = eval
        .visible_variable_value_or_nil("default-text-properties")
        .is_nil();
    let char_prop_alias_nil = eval
        .visible_variable_value_or_nil("char-property-alias-alist")
        .is_nil();

    let buffer = eval.edit.buffers.get(current_buffer_id)?;
    let buffer_modiff = buffer.modified_tick();
    let overlay_modified_tick = buffer.overlay_modified_tick();
    let overlays_empty = buffer.overlays().is_empty();
    let no_text_face_props = buffer
        .text_props_can_prove_name_absent_without_plist_read(cached_face_prop_symbol())
        && buffer.text_props_can_prove_name_absent_without_plist_read(
            cached_font_lock_face_prop_symbol(),
        );
    let no_charset_props = overlays_empty
        && default_text_props_nil
        && char_prop_alias_nil
        && buffer.text_props_can_prove_name_absent_without_plist_read(cached_charset_prop_symbol())
        && buffer
            .text_props_can_prove_name_absent_without_plist_read(cached_category_prop_symbol());

    let remapping = if has_window_system {
        face_remapping_for_buffer(eval, buffer)
    } else {
        FaceRemapping::new()
    };
    let default_face = if has_window_system {
        FrameFaceView::from_cached(eval, eval.face_table()).resolve_default(&remapping)
    } else {
        RuntimeFace::default()
    };

    Some(Box::new(CompositionFontPassCache {
        buffer_id: current_buffer_id,
        buffer_modiff,
        overlay_modified_tick,
        face_change_count,
        window_id,
        frame_id,
        has_window_system,
        remapping,
        default_face,
        overlays_empty,
        no_text_face_props,
        no_charset_props,
        resolved_fonts: rustc_hash::FxHashMap::default(),
    }))
}

fn composition_font_or_frame_at_with_pass(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pos: i64,
    cache: &mut CompositionFontPassCache,
) -> Option<Value> {
    if !cache.has_window_system {
        return Some(Value::make_frame(cache.frame_id.0));
    }
    let frame_id = cache.frame_id;
    let window_id = cache.window_id;
    let (character, bytepos, face_key, preferred_charset) = {
        let buffer = eval.edit.buffers.get(cache.buffer_id)?;
        let beg = buffer.point_min_lisp_char_pos().as_i64();
        let end = buffer.point_max_lisp_char_pos().as_i64();
        if !(beg <= pos && pos < end) {
            return None;
        }
        let bytepos = buffer.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(pos));
        let character = buffer
            .char_code_at_emacs_byte_pos(bytepos)
            .and_then(neovm_value::emacs_char::EmacsChar::from_code)?;
        let face_key = if !cache.overlays_empty {
            None
        } else if cache.no_text_face_props {
            Some(CompositionFaceKey::Default)
        } else {
            let face_prop = buffer
                .text_props_get_property_at_emacs_byte_pos(bytepos, cached_face_prop_symbol());
            let effective = match face_prop {
                Some(value) => (!value.is_nil()).then_some(value),
                None => buffer
                    .text_props_get_property_at_emacs_byte_pos(
                        bytepos,
                        cached_font_lock_face_prop_symbol(),
                    )
                    .filter(|value| !value.is_nil()),
            };
            match effective {
                None => Some(CompositionFaceKey::Default),
                Some(value) => value
                    .as_bare_symbol_id()
                    .map(CompositionFaceKey::NamedTextProp),
            }
        };
        let preferred_charset = if cache.no_charset_props {
            None
        } else {
            preferred_charset_from_char_property(eval, pos, Value::NIL)
        };
        (character, bytepos, face_key, preferred_charset)
    };

    let realized_fontset = realized_fontset_at(eval, frame_id, window_id, pos);

    if let Some(face_key) = face_key {
        let lookup_key = (character, face_key, realized_fontset, preferred_charset);
        if let Some(cached_entry) = cache.resolved_fonts.get(&lookup_key) {
            match cached_entry {
                None => return None,
                Some(obj_key) => {
                    if let Some(existing) = eval.frame_manager().get(frame_id).and_then(|frame| {
                        frame
                            .face_realization
                            .opened_font_objects
                            .get_owned(obj_key)
                    }) {
                        return Some(existing);
                    }
                }
            }
        }

        let face_owned;
        let face_ref: &RuntimeFace = match face_key {
            CompositionFaceKey::Default => &cache.default_face,
            CompositionFaceKey::NamedTextProp(sym_id) => {
                let face_view = FrameFaceView::from_cached(eval, eval.face_table());
                face_owned = face_view.resolve_face_values_with_remapping(
                    &[Value::from_sym_id(sym_id)],
                    &cache.remapping,
                );
                &face_owned
            }
        };
        let result = resolve_font_match(
            eval,
            frame_id,
            character,
            face_ref,
            realized_fontset,
            preferred_charset,
        );
        let Some(matched) = resolved_or_deferred_quit(eval, result) else {
            if eval.quit_flag_value().is_nil() {
                cache.resolved_fonts.insert(lookup_key, None);
            }
            return None;
        };
        let device_scale_bits = frame_device_scale(eval.frame_manager(), frame_id)
            .get()
            .to_bits();
        let key_ref = realized_font_object_key_ref(face_ref, &matched, device_scale_bits);
        let font_object =
            realized_face_font_object_with_key_ref(eval, frame_id, face_ref, &matched, key_ref);
        cache
            .resolved_fonts
            .insert(lookup_key, Some(key_ref.to_owned_key()));
        return Some(font_object);
    }

    // Complex face (overlays, face list, or anonymous plist): resolve directly
    // using the pass's already-synced face table and parsed remapping.
    let face = {
        let buffer = eval.edit.buffers.get(cache.buffer_id)?;
        let face_view = FrameFaceView::from_cached(eval, eval.face_table());
        resolved_face_at_buffer_byte_with_remapping(&face_view, buffer, bytepos, &cache.remapping)
    };
    let result = resolve_font_match(
        eval,
        frame_id,
        character,
        &face,
        realized_fontset,
        preferred_charset,
    );
    let matched = resolved_or_deferred_quit(eval, result)?;
    Some(realized_face_font_object(eval, frame_id, &face, &matched))
}

/// Resolve GNU `autocmp_chars`'s `font_object` (`src/composite.c:958-971`)
/// natively without invoking Lisp `font-at`.
///
/// Mirrors GNU `find_automatic_composition` (`src/composite.c:1655-1658`) and
/// `inhibit_auto_composition` (`src/composite.c:1008-1022`):
/// - Returns `None` when `auto-composition-mode` is nil or a string equal to
///   `(tty-type)`, or when the current buffer is not displayed in any window.
/// - On a non-window (TTY/batch) frame, returns `Some(frame)` (`win->frame`),
///   so `auto-compose-chars` runs `compose-gstring-for-terminal`.
/// - On a graphical frame, resolves the font object via the frame's synced
///   face table and [`realized_face_font_object`] (the same cache
///   `internal-char-font` uses), returning `None` if no font opens.
/// `composition_font_or_frame_at` answers through a hook whose signature has
/// no error channel (`Option<Value>`). A hop Flow there must not vanish: a
/// quit is re-armed so the next quit check delivers it, as GNU would at
/// that point; any other Flow is logged and the probe answers none.
fn resolved_or_deferred_quit(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    result: Result<Option<neovm_eval::emacs_core::eval::ResolvedFontMatch>, Flow>,
) -> Option<neovm_eval::emacs_core::eval::ResolvedFontMatch> {
    match result {
        Ok(matched) => matched,
        Err(flow) => {
            if flow_is_quit(&flow) {
                eval.overwrite_owned_quit_flag(Value::T);
            } else {
                tracing::warn!(?flow, "composition font probe: host request failed");
            }
            None
        }
    }
}

pub(crate) fn flow_is_quit(flow: &Flow) -> bool {
    matches!(
        flow.kind(),
        neovm_value::error::FlowRef::Signal(signal)
            if signal.symbol == neovm_value::intern::intern("quit")
    )
}

pub(crate) fn composition_font_or_frame_at(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    pos: i64,
    string: Value,
) -> Option<Value> {
    if !composition_mode_allowed(eval) {
        return None;
    }

    let current_buffer_id = eval.edit.buffers.current_buffer_id()?;
    let window = super::window_cmds::builtin_get_buffer_window(
        eval,
        &[Value::make_buffer(current_buffer_id)],
    )
    .ok()?;
    let window_id = window.as_window_id().map(crate::window::WindowId)?;
    let frame_id = eval.frame_manager().find_window_frame_id(window_id)?;
    let has_window_system = eval
        .frame_manager()
        .get(frame_id)
        .is_some_and(|frame| frame.effective_window_system().is_some());

    if !has_window_system {
        return Some(Value::make_frame(frame_id.0));
    }

    if !string.is_nil() {
        let (char_pos, character) = {
            let lisp_str = string.as_lisp_string()?;
            let char_len = lisp_str.schars() as i64;
            if !(0 <= pos && pos < char_len) {
                return None;
            }
            let char_pos = usize::try_from(pos).ok()?;
            let bytepos = if lisp_str.is_multibyte() {
                neovm_value::emacs_char::char_to_byte_pos(lisp_str.as_bytes(), char_pos)
            } else {
                char_pos
            };
            let code = if lisp_str.is_multibyte() {
                neovm_value::emacs_char::string_char(&lisp_str.as_bytes()[bytepos..])
                    .0
                    .code()
            } else {
                lisp_str.as_bytes()[bytepos] as u32
            };
            (
                char_pos,
                neovm_value::emacs_char::EmacsChar::from_code(code)?,
            )
        };
        eval.sync_runtime_faces_for_frame(frame_id);
        let (face, preferred_charset) = {
            let face_view = FrameFaceView::from_cached(eval, eval.face_table());
            let face =
                resolved_face_at_string_char_pos(eval, &face_view, string, CharPos0::new(char_pos));
            let preferred_charset =
                preferred_charset_from_char_property(eval, char_pos as i64, string);
            (face, preferred_charset)
        };
        let result = resolve_font_match(eval, frame_id, character, &face, None, preferred_charset);
        let matched = resolved_or_deferred_quit(eval, result)?;
        return Some(realized_face_font_object(eval, frame_id, &face, &matched));
    }

    eval.sync_runtime_faces_for_frame(frame_id);
    let (character, face, preferred_charset) = {
        let face_view = FrameFaceView::from_cached(eval, eval.face_table());
        let buffer = eval.edit.buffers.get(current_buffer_id)?;
        let beg = buffer.point_min_lisp_char_pos().as_i64();
        let end = buffer.point_max_lisp_char_pos().as_i64();
        if !(beg <= pos && pos < end) {
            return None;
        }
        let bytepos = buffer.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(pos));
        let character = buffer
            .char_code_at_emacs_byte_pos(bytepos)
            .and_then(neovm_value::emacs_char::EmacsChar::from_code)?;
        let face = resolved_face_at_buffer_byte(eval, &face_view, buffer, bytepos);
        let preferred_charset = preferred_charset_from_char_property(eval, pos, Value::NIL);
        (character, face, preferred_charset)
    };
    let realized_fontset = realized_fontset_at(eval, frame_id, window_id, pos);
    let result = resolve_font_match(
        eval,
        frame_id,
        character,
        &face,
        realized_fontset,
        preferred_charset,
    );
    let matched = resolved_or_deferred_quit(eval, result)?;
    Some(realized_face_font_object(eval, frame_id, &face, &matched))
}

/// `(internal-char-font POSITION &optional CH)` -- the `(FONT-OBJECT . GLYPH-CODE)`
/// that `describe-char` uses for its "display:" line and character-code-property
/// section. A non-nil POSITION resolves the face in a window displaying the
/// current buffer and uses CH when supplied, otherwise the buffer character at
/// POSITION. A nil POSITION resolves CH in the selected frame's default face.
/// Returns nil when the current buffer is not displayed, on a non-window frame,
/// or when no font can be found.
pub(crate) fn internal_char_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("internal-char-font", &args, 1)?;
    expect_max_args("internal-char-font", &args, 2)?;
    let position = args[0];
    let ch_arg = args.get(1).copied().unwrap_or(Value::NIL);

    let (frame_id, character, face, realized_fontset, preferred_charset) = if position.is_nil() {
        let code = neovm_eval::emacs_core::builtins::expect_character_code(&ch_arg)?;
        let Some(character) = u32::try_from(code)
            .ok()
            .and_then(neovm_value::emacs_char::EmacsChar::from_code)
        else {
            return Ok(Value::NIL);
        };
        let frame_id = super::window_cmds::ensure_selected_frame_id(eval);
        let has_window_system = eval
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.effective_window_system().is_some());
        if !has_window_system {
            return Ok(Value::NIL);
        }
        eval.sync_runtime_faces_for_frame(frame_id);
        let default_face = eval.face_table().resolve("default");
        // A nil POSITION is the selected frame's default face, not a buffer
        // position, so there is no realized face id to carry.
        (frame_id, character, default_face, None, None)
    } else {
        let current_buffer_id = eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        let pos = neovm_eval::emacs_core::builtins::expect_integer_or_marker_in_buffers(
            &eval.edit.buffers,
            &args[0],
        )?;
        let (beg, end, bytepos) = {
            let buffer = eval
                .edit
                .buffers
                .get(current_buffer_id)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            let beg = buffer.point_min_lisp_char_pos().as_i64();
            let end = buffer.point_max_lisp_char_pos().as_i64();
            if !(beg <= pos && pos < end) {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![args[0], Value::fixnum(beg), Value::fixnum(end)],
                ));
            }
            (
                beg,
                end,
                buffer.lisp_pos_to_accessible_emacs_byte_pos(LispCharPos1::new(pos)),
            )
        };
        // GNU performs CHECK_FIXNAT before looking for the display window, so
        // an invalid CH still signals when the current buffer is hidden.
        let explicit_character_code = if ch_arg.is_nil() {
            None
        } else {
            Some(neovm_eval::emacs_core::builtins::expect_wholenump(&ch_arg)?)
        };

        // GNU asks `get-buffer-window` before choosing the frame and face.
        // In particular, a selected frame does not make a hidden current
        // buffer displayable by implication.
        let window = super::window_cmds::builtin_get_buffer_window(
            eval,
            &[Value::make_buffer(current_buffer_id)],
        )?;
        let Some(window_id) = window.as_window_id().map(crate::window::WindowId) else {
            return Ok(Value::NIL);
        };
        let Some(frame_id) = eval.frame_manager().find_window_frame_id(window_id) else {
            return Ok(Value::NIL);
        };
        let has_window_system = eval
            .frame_manager()
            .get(frame_id)
            .is_some_and(|frame| frame.effective_window_system().is_some());
        if !has_window_system {
            return Ok(Value::NIL);
        }

        eval.sync_runtime_faces_for_frame(frame_id);
        let (character, face, preferred_charset) = {
            let buffer = eval
                .edit
                .buffers
                .get(current_buffer_id)
                .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
            let character = if let Some(code) = explicit_character_code {
                let Some(character) = u32::try_from(code)
                    .ok()
                    .and_then(neovm_value::emacs_char::EmacsChar::from_code)
                else {
                    return Ok(Value::NIL);
                };
                character
            } else {
                buffer
                    .char_code_at_emacs_byte_pos(bytepos)
                    .and_then(neovm_value::emacs_char::EmacsChar::from_code)
                    .ok_or_else(|| {
                        signal(
                            LispCondition::ArgsOutOfRange,
                            vec![args[0], Value::fixnum(beg), Value::fixnum(end)],
                        )
                    })?
            };
            let face_view = FrameFaceView::from_cached(eval, eval.face_table());
            let face = resolved_face_at_buffer_byte(eval, &face_view, buffer, bytepos);
            let preferred_charset = preferred_charset_from_char_property(eval, pos, Value::NIL);
            (character, face, preferred_charset)
        };
        let realized_fontset = realized_fontset_at(eval, frame_id, window_id, pos);
        (
            frame_id,
            character,
            face,
            realized_fontset,
            preferred_charset,
        )
    };

    let Some(matched) = resolve_font_match(
        eval,
        frame_id,
        character,
        &face,
        realized_fontset,
        preferred_charset,
    )?
    else {
        return Ok(Value::NIL);
    };
    let Some(glyph_code) = matched.glyph_code else {
        return Ok(Value::NIL);
    };
    let font_object = realized_face_font_object(eval, frame_id, &face, &matched);
    Ok(Value::cons(
        font_object,
        Value::fixnum(i64::from(glyph_code)),
    ))
}

/// The Lisp font object for this opened strike, built once per frame per
/// font-cache generation.
///
/// Matches GNU `font_open_entity` (`src/font.c:2935-2986`) and
/// `Finternal_char_font`: repeated calls resolving the same opened strike stay
/// `eq` across face-attribute edits and across `font-at` / `internal-char-font`
/// / composition interleavings, and retire cleanly on `(clear-font-cache)` or
/// display-host rotation.
pub(crate) fn realized_face_font_object(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face: &RuntimeFace,
    matched: &neovm_eval::emacs_core::eval::ResolvedFontMatch,
) -> Value {
    let device_scale_bits = frame_device_scale(eval.frame_manager(), frame_id)
        .get()
        .to_bits();
    let key_ref = realized_font_object_key_ref(face, matched, device_scale_bits);
    realized_face_font_object_with_key_ref(eval, frame_id, face, matched, key_ref)
}

fn realized_face_font_object_with_key_ref(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
    face: &RuntimeFace,
    matched: &neovm_eval::emacs_core::eval::ResolvedFontMatch,
    key_ref: neovm_eval::emacs_core::eval::data::face::RealizedFontObjectKeyRef<'_>,
) -> Value {
    if let Some(existing) = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.face_realization.opened_font_objects.get(key_ref))
    {
        return existing;
    }
    let font_object = opened_font_from_resolved_match(face, matched);
    if let Some(frame) = eval.frame_manager_mut().get_mut(frame_id) {
        frame
            .face_realization
            .opened_font_objects
            .insert(key_ref.to_owned_key(), font_object);
    }
    font_object
}

fn realized_font_object_key_ref<'a>(
    face: &RuntimeFace,
    matched: &'a neovm_eval::emacs_core::eval::ResolvedFontMatch,
    device_scale_bits: u32,
) -> neovm_eval::emacs_core::eval::data::face::RealizedFontObjectKeyRef<'a> {
    let font = &matched.font;
    neovm_eval::emacs_core::eval::data::face::RealizedFontObjectKeyRef {
        stable_key: font.resolved.identity.stable_key.as_str(),
        pixel_size: font.metrics.pixel_size,
        device_scale_bits,
        family: font.resolved.family.as_str(),
        height: neovm_eval::emacs_core::eval::data::face::RealizedFontHeightKey::from_face_height(
            face.height.as_ref(),
        ),
    }
}

/// GNU Ffont_info has distinct opening semantics for these four inputs.
/// In particular, a named font honors its requested size, but a scalable
/// entity (including one matched from a spec) is opened at its smallest size.
enum FontInfoTarget<'a> {
    Named(Value),
    Spec(Value),
    Entity(Value),
    Opened(OpenedFont<'a>),
}

impl<'a> FontInfoTarget<'a> {
    fn decode(value: &'a Value) -> Option<Self> {
        if value.is_string() {
            Some(Self::Named(*value))
        } else if is_font_spec(value) {
            Some(Self::Spec(*value))
        } else if is_font_entity(value) {
            Some(Self::Entity(*value))
        } else {
            OpenedFont::decode(value).map(Self::Opened)
        }
    }
}

/// Extract a positive numeric `fontsize` parameter value without assuming a
/// platform DPI. Platform-specific rounding and Cocoa/NS fallback rules belong
/// to `FontSizing`.
fn frame_fontsize_from_value(value: Value) -> Option<PositiveFontScalar> {
    PositiveFontScalar::new(match value.kind() {
        ValueKind::Fixnum(points) => points as f64,
        ValueKind::Float => value.xfloat(),
        _ => return None,
    })
}

fn frame_fontsize(frame: &crate::window::Frame) -> Option<PositiveFontScalar> {
    frame
        .fixed_parameter(crate::window::FrameQueryParam::Fontsize)
        .and_then(frame_fontsize_from_value)
}

fn named_font_opening_size(spec: Value, frame: &crate::window::Frame) -> FontOpeningSize {
    let fields = font_value_fields(&spec).expect("parsed font spec");
    // `font_prop_validate_non_neg` admits only sizes and DPIs >= 0, so the
    // one non-positive size a name can carry is 0, which GNU
    // `font_pixel_size` passes on; so does a point size at an explicit DPI 0.
    let driver_chosen = FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO);
    let explicit_dpi = font_vector_get_flexible(fields, "dpi").and_then(|value| value.as_int());
    match font_vector_get_flexible(fields, "size") {
        Some(value) if value.is_fixnum() => value
            .as_int()
            .and_then(|value| u32::try_from(value).ok())
            .and_then(std::num::NonZeroU32::new)
            .map(FontOpeningSize::Pixels)
            .unwrap_or(driver_chosen),
        Some(value) if value.is_float() && explicit_dpi == Some(0) => driver_chosen,
        Some(value) if value.is_float() => PositiveFontScalar::new(value.xfloat())
            .map(|size| FontOpeningSize::Points {
                size,
                dpi: explicit_dpi
                    .and_then(|dpi| u32::try_from(dpi).ok())
                    .and_then(std::num::NonZeroU32::new),
            })
            .unwrap_or(driver_chosen),
        // Keep the default distinct from an explicit point size: GNU uses
        // different DPI conversion and NS frame policy for unsized names.
        _ => FontOpeningSize::NamedDefault {
            frame_fontsize: frame_fontsize(frame),
        },
    }
}

#[inline]
fn current_iso639_language_sym() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| intern("current-iso639-language"))
}

/// Capture `face-font-rescale-alist` for an open on FRAME_ID, offering the
/// capture FRAME_ID's font-query stamp already holds for reuse (see
/// [`super::fontset::capture_face_font_rescale_rules_arc`]).
fn capture_frame_rescale_rules(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> std::sync::Arc<crate::emacs_core::fontset::FontRescaleRules> {
    let previous = eval
        .frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.face_realization.font_query_cache.rescale_rules());
    super::fontset::capture_face_font_rescale_rules_arc(eval, previous)
}

/// Compute the complete, side-effect-free invalidation stamp gating per-frame
/// `face-font` and `font-info(NAME)` O(1) caches on `frame_id`.
pub(crate) fn frame_font_query_stamp(
    eval: &neovm_eval::emacs_core::eval::Context,
    frame_id: FrameId,
) -> Option<neovm_eval::emacs_core::eval::data::face::FrameFontQueryStamp> {
    let lang_value = eval
        .builtin_var_value(current_iso639_language_sym())
        .unwrap_or(Value::NIL);
    let current_iso639_languages =
        neovm_eval::emacs_core::eval::data::face::CurrentIso639Languages::from_lisp_value(
            lang_value,
        );
    let use_default_font_for_symbols = eval
        .builtin_var_value(neovm_value::intern::WellKnown::UseDefaultFontForSymbols.id())
        .is_none_or(|value| !value.is_nil());
    let char_script_table =
        eval.builtin_var_value(neovm_value::intern::WellKnown::CharScriptTable.id());
    let rescale_rules = capture_frame_rescale_rules(eval, frame_id);
    let frame = eval.frame_manager().get(frame_id)?;
    let frame_fontsize_bits = frame
        .fixed_parameter(crate::window::FrameQueryParam::Fontsize)
        .and_then(|value| match value.kind() {
            ValueKind::Fixnum(points) => Some((points as f64).to_bits()),
            ValueKind::Float => Some(value.xfloat().to_bits()),
            _ => None,
        });
    let font_drivers = frame.font_drivers.clone();
    let device_scale_bits = frame_device_scale(eval.frame_manager(), frame_id)
        .get()
        .to_bits();
    Some(
        neovm_eval::emacs_core::eval::data::face::FrameFontQueryStamp {
            face_change_count: eval.face_change_count(),
            fontset_generation: super::fontset::fontset_generation(),
            char_script_table_generation: super::fontset::char_script_table_generation(),
            char_script_table,
            font_cache_generation: neovm_eval::emacs_core::eval::data::face::font_cache_generation(
            ),
            device_scale_bits,
            frame_fontsize_bits,
            font_drivers,
            use_default_font_for_symbols,
            current_iso639_languages,
            rescale_rules,
        },
    )
}

pub(crate) fn font_info(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("font-info", &args, 1)?;
    expect_max_args("font-info", &args, 2)?;

    let target = FontInfoTarget::decode(&args[0]).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;

    let frame_id = WindowSystemFrame::decode(eval, args.get(1))?.id();

    let (entity, size, named_cache_key) = match target {
        FontInfoTarget::Opened(opened) => return Ok(opened.info_vector()),
        FontInfoTarget::Entity(entity) => (
            entity,
            FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO),
            None,
        ),
        FontInfoTarget::Spec(spec) => {
            // GNU font_matching_entity replaces all three style slots with
            // this frame's default-face attributes, even explicit spec
            // styles. It does not inherit the frame's font family.
            let defaults =
                FrameFaceView::new(eval, frame_id, false).resolve_default(&FaceRemapping::new());
            let mut request =
                font_spec_resolve_request(eval, &spec, Some(&Value::make_frame(frame_id.0)))?;
            request.weight = Some(defaults.weight.unwrap_or(FontWeight::NORMAL));
            request.selection = neovm_eval::emacs_core::eval::FontSpecSelection::DriverMatch;
            request.slant = Some(defaults.slant.unwrap_or(FontSlant::Normal));
            request.width = Some(defaults.width.unwrap_or(FontWidth::Normal));
            (
                match_font_spec_request(eval, request)?,
                FontOpeningSize::DriverChosen(NonPositivePixelSize::ZERO),
                None,
            )
        }
        FontInfoTarget::Named(name) => {
            let stamp = frame_font_query_stamp(eval, frame_id);
            let name_cow: std::borrow::Cow<'_, str> = match name.as_utf8_str() {
                Some(utf8) => std::borrow::Cow::Borrowed(utf8),
                None => {
                    std::borrow::Cow::Owned(font_string_text(&name).expect("validated font name"))
                }
            };
            if let Some(stamp) = stamp.as_ref()
                && let Some(cached) = eval.frame_manager().get(frame_id).and_then(|frame| {
                    frame
                        .face_realization
                        .font_query_cache
                        .get_named_font_info(stamp, name_cow.as_ref())
                })
            {
                return Ok(materialize_named_font_info(cached));
            }
            // Share the GNU font-name parser with font-spec, including
            // fontconfig/Pango names and XLFD pixel/point units.
            let text = name_cow.into_owned();
            let spec = font_spec_from_name(&text)?
                .ok_or_else(|| signal("error", vec![Value::string("Invalid font name"), name]))?;
            let size = named_font_opening_size(
                spec,
                eval.frame_manager().get(frame_id).expect("validated frame"),
            );
            // GNU font_open_by_spec keeps explicit styles as constraints,
            // ranks listed entities using normal-style preferences, and
            // falls back to driver matching only when listing finds none.
            let mut request =
                font_spec_resolve_request(eval, &spec, Some(&Value::make_frame(frame_id.0)))?;
            request.selection = neovm_eval::emacs_core::eval::FontSpecSelection::OpenBySpec;
            let entity = match_font_spec_request(eval, request)?;
            (entity, size, stamp.map(|stamp| (stamp, text)))
        }
    };
    let snapshot = font_info_snapshot_for_entity(eval, frame_id, &entity, size)?;
    let Some(snapshot) = snapshot else {
        return Ok(Value::NIL);
    };
    let result = materialize_named_font_info(&snapshot);
    if let Some((stamp, text)) = named_cache_key
        && let Some(frame) = eval.frame_manager_mut().get_mut(frame_id)
    {
        frame
            .face_realization
            .font_query_cache
            .insert_named_font_info(&stamp, text, snapshot);
    }
    Ok(result)
}

pub(crate) fn query_font(
    _eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("query-font", &args, 1)?;
    let Some(opened) = OpenedFont::decode(&args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-object"), args[0]],
        ));
    };
    Ok(opened.query_vector())
}

fn expect_font_character(value: Value) -> Result<char, Flow> {
    match value.kind() {
        ValueKind::Fixnum(code) if code >= 0 => char::from_u32(code as u32).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), value],
            )
        }),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), value],
        )),
    }
}

pub(crate) fn font_get_glyphs(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    use neovm_eval::emacs_core::eval::font_host::{
        FontHostReply, FontHostRequest, GlyphMetricsRequestWire,
    };
    use neovm_eval::emacs_core::eval::protocol::FontGlyphMetricsRequest;
    use neovm_value::emacs_char::EmacsChar;

    expect_args_range("font-get-glyphs", &args, 3, 4)?;
    let Some(opened) = OpenedFont::decode(&args[0]) else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-object"), args[0]],
        ));
    };
    let identity = opened.data.identity.clone();
    let opened_size = i64::from(opened.data.render_pixel_size.get());
    let object = args.get(3).copied().unwrap_or(Value::NIL);
    // GNU validate_region for the current buffer; validate_subarray for the
    // explicit string/vector. These existing primitives retain the original
    // operands in errors and preserve unibyte/multibyte representation.
    let selected = if object.is_nil() {
        neovm_edit::emacs_core::editfns::builtin_buffer_substring_no_properties(
            eval, args[1], args[2],
        )?
    } else if object.is_string() || object.is_vector() {
        // GNU validate_subarray checks both endpoint types before bounds.
        // substring_impl checks bounds while normalizing each endpoint, so
        // validate types first to retain GNU's error order for mixed errors.
        for endpoint in [args[1], args[2]] {
            if !endpoint.is_nil() && endpoint.as_fixnum().is_none() {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("integerp"), endpoint],
                ));
            }
        }
        // The substring core's array-capable operation accepts both strings
        // and vectors; preserve_props=false avoids copying text properties.
        neovm_value::strings_core::substring_impl("substring", &[object, args[1], args[2]], false)?
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("arrayp"), object],
        ));
    };
    let characters: Vec<EmacsChar> = if let Some(string) = selected.as_lisp_string() {
        if string.is_multibyte() {
            let mut bytes = string.as_bytes();
            (0..string.schars())
                .map(|_| {
                    let (character, length) =
                        neovm_value::heap_types::decode_declared_multibyte_char(bytes);
                    bytes = &bytes[length..];
                    character
                })
                .collect()
        } else {
            // GNU uses the unsigned byte value, not a multibyte raw-byte code.
            string
                .as_bytes()
                .iter()
                .map(|&byte| EmacsChar::from_char(char::from(byte)))
                .collect()
        }
    } else if let Some(vector) = selected.as_vector_data() {
        vector
            .iter()
            .map(|value| {
                value
                    .as_fixnum()
                    .and_then(|code| u32::try_from(code).ok())
                    .and_then(EmacsChar::from_code)
                    .ok_or_else(|| {
                        signal(
                            LispCondition::WrongTypeArgument,
                            vec![Value::symbol("characterp"), value],
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("arrayp"), selected],
        ));
    };
    if characters.is_empty() {
        return Ok(Value::NIL);
    }
    let pixel_size = u32::try_from(opened_size)
        .ok()
        .and_then(std::num::NonZeroU32::new)
        .ok_or_else(|| {
            signal(
                "error",
                vec![Value::string("Invalid opened font pixel size")],
            )
        })?;
    let request = FontGlyphMetricsRequest {
        identity,
        pixel_size,
        characters,
    };
    let mut roots = Vec::with_capacity(args.len() + 1);
    roots.extend_from_slice(args);
    roots.push(selected);
    let metrics = eval.routed_host_hop(roots.as_slice(), |eval| {
        let encoded = neovm_eval::host_effect::encoded::encode(
            &GlyphMetricsRequestWire::from_request(&request),
        )
        .map_err(|message| signal("error", vec![Value::string(message)]))?;
        match eval.font_host_reply(FontHostRequest::GlyphMetrics(encoded))? {
            Some(FontHostReply::GlyphMetrics(metrics)) => Ok(metrics),
            Some(FontHostReply::HostError(message)) => {
                Err(signal("error", vec![Value::string(message)]))
            }
            _ => Err(signal(
                "error",
                vec![Value::string("Opened-font glyph metrics are unavailable")],
            )),
        }
    })?;
    if metrics.len() != request.characters.len() {
        return Err(signal(
            "error",
            vec![Value::string("Invalid glyph metrics response length")],
        ));
    }
    Ok(Value::vector(
        metrics
            .into_iter()
            .zip(request.characters)
            .enumerate()
            .map(|(index, (metrics, character))| match metrics {
                None => Value::NIL,
                Some(metrics) => Value::vector(vec![
                    Value::fixnum(index as i64),
                    Value::fixnum(index as i64),
                    Value::fixnum(i64::from(character.code())),
                    Value::fixnum(i64::from(metrics.code)),
                    Value::fixnum(metrics.width),
                    Value::fixnum(metrics.lbearing),
                    Value::fixnum(metrics.rbearing),
                    Value::fixnum(metrics.ascent),
                    Value::fixnum(metrics.descent),
                    Value::NIL,
                ]),
            })
            .collect(),
    ))
}

pub(crate) fn font_has_char_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    use super::display_host::{FontCoverageRequest, FontCoverageTarget, FontEntityHandle};
    use neovm_value::emacs_char::EmacsChar;

    expect_args_range("font-has-char-p", &args, 2, 3)?;
    if !is_font(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font"), args[0]],
        ));
    }
    let character = args[1]
        .as_int()
        .and_then(|code| u32::try_from(code).ok())
        .and_then(EmacsChar::from_code)
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("characterp"), args[1]],
            )
        })?;
    // GNU CHECK_FRAME accepts a frame object, without requiring it to be live.
    let frame_id = match args.get(2) {
        None => super::window_cmds::ensure_selected_frame_id(eval),
        Some(frame) if frame.is_nil() => super::window_cmds::ensure_selected_frame_id(eval),
        Some(frame) => frame_id_from_designator(frame).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("framep"), *frame],
            )
        })?,
    };
    let target = if let Some(opened) = args[0].as_font_data() {
        FontCoverageTarget::Opened(opened.identity.clone())
    } else {
        let handle = font_value_fields(&args[0])
            .and_then(|fields| font_vector_get_flexible(fields, "neomacs-entity-handle"))
            .and_then(|value| value.as_int())
            .and_then(|value| u32::try_from(value).ok())
            .and_then(FontEntityHandle::new);
        let Some(handle) = handle else {
            return Ok(Value::NIL);
        };
        FontCoverageTarget::Entity(handle)
    };
    // Where the display host is (S3b.1 class 1b-ii).
    match routed_font_coverage(
        eval,
        FontCoverageRequest {
            frame_id,
            target,
            character,
        },
    )?
    .map_err(|error| signal("error", vec![Value::string(error)]))?
    {
        Some(neovm_eval::emacs_core::eval::font_host::FontCoverageRepr::Present) => Ok(Value::t()),
        Some(
            neovm_eval::emacs_core::eval::font_host::FontCoverageRepr::Absent
            | neovm_eval::emacs_core::eval::font_host::FontCoverageRepr::NeedsOpening,
        )
        | None => Ok(Value::NIL),
    }
}

/// GNU `assq`: `(KEY . VALUE)` entries compared by `eq` on the key.
fn font_alist_assq(list: Value, key: Value) -> Option<Value> {
    let mut tail = list;
    while tail.is_cons() {
        let entry = tail.cons_car();
        if entry.is_cons() && entry.cons_car() == key {
            return Some(entry);
        }
        tail = tail.cons_cdr();
    }
    None
}

/// GNU `memq`: proper-list membership by `eq`.
fn font_list_memq(list: Value, member: Value) -> bool {
    let mut tail = list;
    while tail.is_cons() {
        if tail.cons_car() == member {
            return true;
        }
        tail = tail.cons_cdr();
    }
    false
}

fn canonical_symbol_name(value: Value) -> Option<&'static str> {
    match value.kind() {
        ValueKind::Symbol(id) if neovm_value::intern::is_canonical_id(id) => Some(resolve_sym(id)),
        _ => None,
    }
}

/// GNU `font_check_otf_features` (`src/font.c:2358-2395`) directly over the
/// immutable OpenType capability stored on an opened font object.
fn font_check_otf_features(
    script: Value,
    langsys: Value,
    features: Value,
    side: &neovm_eval::emacs_core::eval::OtfSideCapability,
) -> bool {
    let Some(script_name) = canonical_symbol_name(script) else {
        return false;
    };
    let Some((_, lang_entries)) = side.iter().find(|(tag, _)| tag == script_name) else {
        return false;
    };
    let lang_entry = if langsys.is_nil() {
        // GNU prefers the nil (default) language system, then the first
        // entry of the script's alist.
        lang_entries
            .iter()
            .find(|(tag, _)| tag.is_none())
            .or_else(|| lang_entries.first())
    } else {
        let Some(lang_name) = canonical_symbol_name(langsys) else {
            return false;
        };
        let Some(entry) = lang_entries
            .iter()
            .find(|(tag, _)| tag.as_deref() == Some(lang_name))
        else {
            return false;
        };
        Some(entry)
    };
    let feature_tags: &[String] = lang_entry
        .map(|(_, features)| features.as_slice())
        .unwrap_or(&[]);
    let mut negative = false;
    let mut tail = features;
    while tail.is_cons() {
        let feature = tail.cons_car();
        if feature.is_nil() {
            negative = true;
        } else {
            let present = canonical_symbol_name(feature)
                .is_some_and(|name| feature_tags.iter().any(|tag| tag == name));
            if present == negative {
                return false;
            }
        }
        tail = tail.cons_cdr();
    }
    true
}

/// GNU `font_check_otf` (`src/font.c:2399-2425`): GSUB and GPOS feature
/// lists are checked independently. A side whose feature list is nil is not
/// checked at all.
fn font_check_otf(
    spec: Value,
    capability: Option<&neovm_eval::emacs_core::eval::FontOtfCapability>,
) -> bool {
    if !spec.is_cons() {
        return false;
    }
    let Some(caps) = capability else {
        return false;
    };
    let script = spec.cons_car();
    let mut rest = spec.cons_cdr();
    let langsys = if rest.is_cons() {
        let langsys = rest.cons_car();
        rest = rest.cons_cdr();
        langsys
    } else {
        Value::NIL
    };
    let gsub_features = if rest.is_cons() {
        let features = rest.cons_car();
        rest = rest.cons_cdr();
        features
    } else {
        Value::NIL
    };
    let gpos_features = if rest.is_cons() {
        rest.cons_car()
    } else {
        Value::NIL
    };
    (gsub_features.is_nil() || font_check_otf_features(script, langsys, gsub_features, &caps.gsub))
        && (gpos_features.is_nil()
            || font_check_otf_features(script, langsys, gpos_features, &caps.gpos))
}

/// GNU `font_score`'s numeric code for a stored weight/slant/width value.
/// GNU stores style slots as numbers; Neomacs stores the canonical style
/// symbol (or a validated number), so both map through the same GNU table.
fn font_style_gnu_code(value: Value, table: &[(i64, &[&str])]) -> Option<i64> {
    match value.kind() {
        ValueKind::Fixnum(code) => Some(code),
        ValueKind::Symbol(id) => {
            let name = resolve_sym(id);
            table
                .iter()
                .find(|(_, names)| names.contains(&name))
                .map(|(code, _)| *code)
        }
        _ => None,
    }
}

/// `font_pixel_size` (`src/font.c:3487-3510`): an integer size is already a
/// pixel size; a float point size converts with the spec's DPI or the selected
/// frame's resolution. GNU returns 1 for a non-window frame, so a host with no
/// window sizing does the same.
fn font_spec_pixel_size(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec_fields: FontValueFields<'_>,
) -> Result<Option<i64>, Flow> {
    let Some(size) = font_vector_get_flexible(spec_fields, "size").filter(|value| !value.is_nil())
    else {
        return Ok(None);
    };
    if let Some(pixels) = size.as_fixnum() {
        return Ok(Some(pixels));
    }
    if !size.is_float() {
        return Ok(None);
    }
    let Some(size) = PositiveFontScalar::new(size.xfloat()) else {
        return Ok(None);
    };
    let dpi = font_vector_get_flexible(spec_fields, "dpi")
        .and_then(|value| value.as_fixnum())
        .and_then(|dpi| u32::try_from(dpi).ok())
        .and_then(std::num::NonZeroU32::new);
    // Where the display host is (S3b.1 class 1a). A host error or no host
    // is pixel size 1, as main's direct body always answered; anything else
    // the hop delivers (a quit, a thread signal, a closing session) is the
    // caller's condition, as GNU delivers it (lead note on 1a).
    opening_pixels_or_host_fallback(eval.font_host_reply(
        neovm_eval::emacs_core::eval::font_host::FontHostRequest::OpeningPixelSize(
            neovm_eval::emacs_core::eval::font_host::opening_size_repr(FontOpeningSize::Points {
                size,
                dpi,
            }),
        ),
    ))
    .map(Some)
}

/// `font_spec_pixel_size`'s answer from the routed or direct catalog query:
/// the opened pixel size; 1 for a host refusal, an empty answer or no host
/// (the direct body's long-standing fallback); any Flow propagates.
fn opening_pixels_or_host_fallback(
    reply: Result<Option<neovm_eval::emacs_core::eval::font_host::FontHostReply>, Flow>,
) -> Result<i64, Flow> {
    use neovm_eval::emacs_core::eval::font_host::FontHostReply;
    Ok(match reply? {
        Some(FontHostReply::PixelSize(Some(pixels))) => i64::from(pixels),
        Some(_) | None => 1,
    })
}

/// GNU `font_score (font, spec_props) > 0` (`src/font.c:2128-2165`).
///
/// Returns false when the score is positive. GNU stores style slots as
/// `(table_code << 8) | alias_bits` and shifts right by 8, so two values in
/// the same style-table row compare equal while different rows reject. GNU
/// also rejects a different positive entity size.
fn font_score_is_zero(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec_fields: FontValueFields<'_>,
    font: &Value,
    font_fields: FontValueFields<'_>,
    apply_rescale: bool,
) -> Result<bool, Flow> {
    for (key, table) in [
        ("weight", FONT_WEIGHT_STYLE_TABLE),
        ("slant", FONT_SLANT_STYLE_TABLE),
        ("width", FONT_WIDTH_STYLE_TABLE),
    ] {
        let Some(spec_value) = font_vector_get_flexible(spec_fields, key) else {
            continue;
        };
        if spec_value.is_nil() {
            continue;
        }
        let Some(font_value) = font_vector_get_flexible(font_fields, key) else {
            continue;
        };
        if font_value.is_nil() || font_value == spec_value {
            continue;
        }
        // GNU only scores a numeric entity slot.
        let Some(font_code) = font_style_gnu_code(font_value, table) else {
            continue;
        };
        let Some(spec_code) = font_style_gnu_code(spec_value, table) else {
            continue;
        };
        if font_code != spec_code {
            return Ok(false);
        }
    }
    let Some(mut pixel_size) = font_spec_pixel_size(eval, spec_fields)? else {
        return Ok(true);
    };
    let Some(entity_size) = font_vector_get_flexible(font_fields, "size")
        .and_then(|value| value.as_fixnum())
        .filter(|size| *size > 0)
    else {
        // GNU only scores a positive numeric entity size.
        return Ok(true);
    };
    // GNU `font_score` (`src/font.c:2154-2155`): when `face-font-rescale-alist`
    // is non-nil, scale the spec's pixel size by `font_rescale_ratio (entity)`
    // before comparing against `entity_size`.
    if apply_rescale {
        let ratio = font_rescale_ratio_lisp(eval, font)?;
        if ratio != 1.0 {
            pixel_size = ((pixel_size as f64) * ratio) as i64;
        }
    }
    if pixel_size * 2 < entity_size || entity_size * 2 < pixel_size {
        // More than a factor of two off: GNU rejects the font outright.
        return Ok(false);
    }
    let mut diff = (pixel_size - entity_size).abs() << 1;
    if let Some(spec_dpi) =
        font_vector_get_flexible(spec_fields, "dpi").filter(|value| !value.is_nil())
        && font_vector_get_flexible(font_fields, "dpi").unwrap_or(Value::NIL) != spec_dpi
    {
        diff |= 1;
    }
    if let Some(spec_avgwidth) =
        font_vector_get_flexible(spec_fields, "avgwidth").filter(|value| !value.is_nil())
        && font_vector_get_flexible(font_fields, "avgwidth").unwrap_or(Value::NIL) != spec_avgwidth
    {
        diff |= 1;
    }
    Ok(diff == 0)
}

/// GNU's `:lang` arm in `font_spec_match`: the font's `:lang` extra must
/// contain the spec's entry (or the spec's list members).
fn font_lang_matches(spec_value: Value, font_value: Option<Value>) -> bool {
    let Some(font_value) = font_value.filter(|value| !value.is_nil()) else {
        return false;
    };
    if spec_value.is_cons() {
        if !font_value.is_cons() {
            return false;
        }
        let mut tail = spec_value;
        while tail.is_cons() {
            if !font_list_memq(font_value, tail.cons_car()) {
                return false;
            }
            tail = tail.cons_cdr();
        }
        return true;
    }
    if font_value.is_cons() {
        font_list_memq(font_value.cons_cdr(), spec_value)
    } else {
        spec_value == font_value
    }
}

/// GNU's `:script` arm in `font_spec_match`: every character of a list-valued
/// `script-representative-chars` entry must be supported (a vector entry needs
/// at least one), and only an opened font can be asked (`font_encode_char`).
/// One font's coverage of a character where the display host is (S3b.1
/// class 1b-ii): main directly, a hosted worker over the encoded font hop.
/// `Ok(Err(message))` is a host refusal, which each caller maps as its
/// direct body did; a quit or other hop terminal is the outer `Err`.
fn routed_font_coverage(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    request: super::display_host::FontCoverageRequest,
) -> Result<Result<Option<neovm_eval::emacs_core::eval::font_host::FontCoverageRepr>, String>, Flow>
{
    use neovm_eval::emacs_core::eval::font_host::{
        CoverageRequestWire, FontHostReply, FontHostRequest,
    };
    let encoded =
        neovm_eval::host_effect::encoded::encode(&CoverageRequestWire::from_request(&request))
            .map_err(|err| signal("error", vec![Value::string(err)]))?;
    Ok(
        match eval.font_host_reply(FontHostRequest::Coverage(encoded))? {
            Some(FontHostReply::Coverage(coverage)) => Ok(Some(coverage)),
            Some(FontHostReply::HostError(message)) => Err(message),
            Some(_) | None => Ok(None),
        },
    )
}

fn font_script_matches(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec_value: Value,
    font: &Value,
) -> Result<bool, Flow> {
    let table = eval
        .variables()
        .value_in_buffer(
            eval.edit.buffers.current_buffer(),
            intern("script-representative-chars"),
        )
        .unwrap_or(Value::NIL);
    let Some(entry) = font_alist_assq(table, spec_value) else {
        return Ok(true);
    };
    let chars = entry.cons_cdr();
    if !(chars.is_cons() || chars.is_vector()) {
        return Ok(true);
    }
    // ENTRY is read from `script-representative-chars` and walked across
    // one coverage hop per character: root it (S3b.1 hop-roots).
    eval.routed_host_hop(&entry, |eval| {
        font_script_chars_supported(eval, chars, font)
    })
}

/// The `:script` test over CHARS (see [`font_script_matches`]).
fn font_script_chars_supported(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    chars: Value,
    font: &Value,
) -> Result<bool, Flow> {
    use super::display_host::{FontCoverageRequest, FontCoverageTarget};
    let Some(opened) = font.as_font_data() else {
        return Ok(false);
    };
    let frame_id = super::window_cmds::ensure_selected_frame_id(eval);
    let identity = opened.identity.clone();
    let supported = |eval: &mut neovm_eval::emacs_core::eval::Context, ch| {
        // A host refusal is "not supported", as the direct body treated it;
        // a quit or other hop terminal is the caller's condition.
        Ok(routed_font_coverage(
            eval,
            FontCoverageRequest {
                frame_id,
                target: FontCoverageTarget::Opened(identity.clone()),
                character: ch,
            },
        )?
        .is_ok_and(|coverage| {
            coverage == Some(neovm_eval::emacs_core::eval::font_host::FontCoverageRepr::Present)
        }))
    };
    if chars.is_vector() {
        let Some(values) = chars.as_vector_data() else {
            return Ok(true);
        };
        for value in values.iter() {
            if let Some(ch) = value
                .as_int()
                .and_then(|code| u32::try_from(code).ok())
                .and_then(neovm_value::emacs_char::EmacsChar::from_code)
                && supported(eval, ch)?
            {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let mut tail = chars;
    while tail.is_cons() {
        let value = tail.cons_car();
        if let Some(ch) = value
            .as_int()
            .and_then(|code| u32::try_from(code).ok())
            .and_then(neovm_value::emacs_char::EmacsChar::from_code)
            && !supported(eval, ch)?
        {
            return Ok(false);
        }
        tail = tail.cons_cdr();
    }
    Ok(true)
}

/// GNU `font_match_p` (`src/font.c:2433-2540`).
///
/// Name slots must be `eq` when both sides carry a value; `font_score` must
/// be zero; then the spec's extra properties are checked. `:otf` and
/// `:script` need an opened font object, exactly as GNU's `FONT_OBJECT_P`
/// tests require; `:lang` compares the font's `:lang` extra.
/// GNU `font_rescale_ratio` (`src/font.c:2077-2106`) for Lisp font scoring
/// (`font_score`, `src/font.c:2154-2155`).
fn font_rescale_ratio_lisp(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    font: &Value,
) -> Result<f64, Flow> {
    let Some(mut tail) = eval.builtin_var_value_by_name("face-font-rescale-alist") else {
        return Ok(1.0);
    };
    let mut xlfd: Option<Option<String>> = None;
    while tail.is_cons() {
        let elt = tail.cons_car();
        tail = tail.cons_cdr();
        if !elt.is_cons() {
            continue;
        }
        let key = elt.cons_car();
        let ratio = elt.cons_cdr();
        if !ratio.is_float() {
            continue;
        }
        let matched = if let Some(pattern) = key.as_lisp_string() {
            let name = xlfd.get_or_insert_with(|| {
                font_xlfd_name(&[*font, Value::NIL, Value::T])
                    .ok()
                    .and_then(|v| v.as_utf8_str().map(str::to_owned))
            });
            name.as_deref().is_some_and(|text| {
                neovm_text::emacs_core::regex::predicate_match_ignore_case(pattern, text)
                    .unwrap_or(false)
            })
        } else if is_font_spec(&key) {
            font_spec_matches_font_inner(eval, &key, font, false)?
        } else {
            false
        };
        if matched {
            return Ok(ratio.xfloat());
        }
    }
    Ok(1.0)
}

pub(crate) fn font_spec_matches_font(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec: &Value,
    font: &Value,
) -> Result<bool, Flow> {
    font_spec_matches_font_inner(eval, spec, font, true)
}

fn font_spec_matches_font_inner(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    spec: &Value,
    font: &Value,
    apply_rescale: bool,
) -> Result<bool, Flow> {
    let Some(spec_fields) = font_value_fields(spec) else {
        return Ok(false);
    };
    let Some(font_fields) = font_value_fields(font) else {
        return Ok(false);
    };
    for key in ["foundry", "family", "adstyle", "registry"] {
        let Some(spec_value) = font_vector_get_flexible(spec_fields, key) else {
            continue;
        };
        if spec_value.is_nil() {
            continue;
        }
        let Some(font_value) = font_vector_get_flexible(font_fields, key) else {
            continue;
        };
        if !font_value.is_nil() && spec_value != font_value {
            return Ok(false);
        }
    }
    if !font_score_is_zero(eval, spec_fields, font, font_fields, apply_rescale)? {
        return Ok(false);
    }
    if let Some(spec_value) = font_vector_get_flexible(spec_fields, "lang")
        && !spec_value.is_nil()
        && !font_lang_matches(spec_value, font_vector_get_flexible(font_fields, "lang"))
    {
        return Ok(false);
    }
    if let Some(spec_value) = font_vector_get_flexible(spec_fields, "script")
        && !spec_value.is_nil()
        && !font_script_matches(eval, spec_value, font)?
    {
        return Ok(false);
    }
    let otf = font_vector_get_flexible(spec_fields, "otf").filter(|value| !value.is_nil());
    let Some(otf) = otf else {
        return Ok(true);
    };
    let Some(data) = font.as_font_data() else {
        return Ok(false);
    };
    if !data.identity.backend.has_otf_capability() {
        return Ok(false);
    }
    Ok(font_check_otf(otf, data.capability.as_deref()))
}

pub(crate) fn font_match_p(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("font-match-p", &args, 2)?;
    if !is_font_spec(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-spec"), args[0]],
        ));
    }
    if !is_font(&args[1]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font"), args[1]],
        ));
    }
    Ok(if font_spec_matches_font(eval, &args[0], &args[1])? {
        Value::T
    } else {
        Value::NIL
    })
}

/// GNU `Ffont_shape_gstring`: validate through `composition_gstring_p`, honor
/// an already-cached ID, then dispatch to the opened font driver.  Neomacs's
/// shaping driver is not yet exposed at this Lisp seam, so an uncached valid
/// gstring currently reports no shaped result.
/// Typed realization metadata of an opened Lisp font object for host-side
/// shaping and glyph metrics (`font->driver->shape`, `font->driver->text_extents`).
#[derive(Clone, Debug)]
pub struct FontObjectDescriptor {
    pub family: String,
    pub weight: u16,
    pub slant: FontSlant,
    pub width: FontWidth,
    pub pixel_size: std::num::NonZeroU32,
    pub identity: ResolvedFontIdentity,
}

/// Extract typed realization metadata from an opened Lisp font object so
/// host-side shaping and glyph-metric drivers replay the exact opened face
/// (identity, weight, slant, width, and render strike) instead of dropping
/// style and identity down to a plain family name.
pub fn font_object_descriptor(value: &Value) -> Option<FontObjectDescriptor> {
    let data = value.as_font_data()?;
    let family = font_vector_get_flexible(&data.fields, "family")
        .map(|family| font_spec_field_to_string(&family))
        .filter(|family| family != "*")?;
    let weight = font_vector_get_flexible(&data.fields, "weight")
        .and_then(font_weight_from_value)
        .unwrap_or(FontWeight::NORMAL)
        .css_weight();
    let slant = font_vector_get_flexible(&data.fields, "slant")
        .and_then(font_slant_from_value)
        .unwrap_or(FontSlant::Normal);
    let width = font_vector_get_flexible(&data.fields, "width")
        .and_then(|value| match value.kind() {
            ValueKind::Symbol(id) => FontWidth::from_symbol(resolve_sym(id)),
            ValueKind::Fixnum(n) => u16::try_from(n).ok().and_then(FontWidth::from_gnu_numeric),
            _ => None,
        })
        .unwrap_or(FontWidth::Normal);
    Some(FontObjectDescriptor {
        family,
        weight,
        slant,
        width,
        pixel_size: data.render_pixel_size,
        identity: data.identity.clone(),
    })
}

/// Family and pixel size of an opened font object, for shapers outside
/// neovm-core (the gstring shaping driver lives in the display layer).
pub fn font_object_family_and_pixel_size(value: &Value) -> Option<(String, f64)> {
    let desc = font_object_descriptor(value)?;
    Some((desc.family, f64::from(desc.pixel_size.get())))
}

/// The installed font-shaping driver seam. neovm-core owns the gstring
/// contract (GNU src/font.c) but not the shaping engine — the display layer
/// (layout engine, which owns the font system) installs the driver exactly
/// the way it installs `redisplay_fn`.
/// The cache key for shaped gstrings: the header's font family, pixel size
/// (bit-exact), and the run's characters. Two gstrings with the same key
/// shape identically, so one cache entry serves both.
pub use neovm_value::display_vocab::GstringShapeCacheKey;

pub use neovm_eval::emacs_core::eval::font_shape::{FontDriver, GstringShapeOutcome};

pub(crate) fn font_shape_gstring(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_args("font-shape-gstring", &args, 2)?;
    if !neovm_text::emacs_core::composite::composition_gstring_p(eval, args[0]) {
        return Err(neovm_value::error::signal_error_with_arg(
            "Invalid glyph-string: ",
            args[0],
        ));
    }
    if !args[0]
        .as_vector_data()
        .expect("validated glyph-string must be a vector")
        .at(1)
        .is_nil()
    {
        // GNU: LGSTRING_ID non-nil — already shaped (or cached).
        return Ok(args[0]);
    }
    let header_value = args[0]
        .as_vector_data()
        .expect("validated glyph-string must be a vector")
        .at(0);
    let header = header_value
        .as_vector_data()
        .expect("validated gstring header must be a vector");
    // GNU `Ffont_shape_gstring` looks the header up in the shaped-gstring
    // cache before checking that the header names a font object
    // (src/font.c:4628-4634).
    if let Some(key) = neovm_value::display_vocab::gstring_cache_key_from_header_slots(header)
        && let Some(cached) = eval.gstring_shape_cache_mut().get(&key).cloned()
    {
        return Ok(cached);
    }
    let header_font = header.at(0);
    if !is_font_object(&header_font) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-object"), header_font],
        ));
    }

    // GNU: `font->driver->shape == NULL` -> the value is nil.
    eval.with_font_driver(|eval, driver| shape_gstring_with_driver(eval, driver, args[0], args[1]))
        .unwrap_or(Ok(Value::NIL))
}

// Keep shaping's validation/cache walk outside the driver's restoration scope.
// The non-generic call gives the RAII owner one normal return and one unwind
// edge without changing the GNU retry, validation or caching rules.
#[inline(never)]
fn shape_gstring_with_driver(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    shape_driver: &mut dyn FontDriver,
    mut gstring: Value,
    direction: Value,
) -> EvalResult {
    // Try at most three times with a larger gstring each time
    // (src/font.c Ffont_shape_gstring).
    let mut shaped_count = None;
    for _ in 0..3 {
        match shape_driver.shape_gstring(eval, gstring.clone(), direction) {
            GstringShapeOutcome::Shaped(n) => {
                shaped_count = Some(n);
                break;
            }
            GstringShapeOutcome::NeedLargerGlyphs => {
                gstring = grow_gstring_glyphs(gstring);
            }
            GstringShapeOutcome::NotShapable => return Ok(Value::NIL),
        }
    }
    let Some(n) = shaped_count else {
        return Ok(Value::NIL);
    };
    if n == 0 {
        return Ok(Value::NIL);
    }

    let glyph_slots = n.clamp(0, (gstring.as_vector_data().expect("g").len() - 2) as i64) as usize;
    {
        // GNU: LGSTRING_SET_GLYPH (gstring, n, nil) — truncate at the count.
        if 2 + glyph_slots < gstring.as_vector_data().expect("g").len() {
            gstring.set_vector_slot(2 + glyph_slots, Value::NIL);
        }
        // Cluster coverage validation: glyph[0].from == 0; every glyph's
        // from <= to; same from shares the same to; otherwise from ==
        // previous to + 1 (src/font.c Ffont_shape_gstring).  The comparison
        // is against the PREVIOUS GLYPH's from, not its to: several glyphs
        // of one grapheme cluster (e.g. a base and its vowel sign) all share
        // a single from/to pair whose to spans the cluster, so `from` only
        // equals the previous `to` by accident when every cluster is one
        // character long.
        let mut covered: Option<(i64, i64)> = None;
        for index in 0..glyph_slots {
            let glyph_slot = gstring.as_vector_data().expect("g").at(2 + index);
            let Some(glyph) = glyph_slot.as_vector_data() else {
                break;
            };
            let (from, to) = match (glyph.at(0).as_int(), glyph.at(1).as_int()) {
                (Some(f), Some(t)) => (f, t),
                _ => return Ok(Value::NIL),
            };
            let valid = match covered {
                None => from == 0 && to >= from,
                Some((prev_from, prev_to)) => {
                    (from == prev_from && to == prev_to) || (from == prev_to + 1 && to >= from)
                }
            };
            if !valid {
                return Ok(Value::NIL);
            }
            covered = Some((from, to));
        }
    }
    composition_gstring_adjust_zero_width(&gstring);

    // GNU: composition_gstring_put_cache — store a COPY of the header and
    // the shaped glyphs keyed by the header and stamp the copy's ID slot
    // (src/composite.c:663-669); a later call with the same header returns
    // that cached object instead of re-shaping.  The input is not the cached
    // object, so `eq` distinguishes it from the returned gstring.  A header
    // whose font fields cannot be fingerprinted is returned without an ID
    // rather than mis-keyed.
    Ok(eval.composition_gstring_put_cache(gstring))
}

/// GNU `composition_gstring_adjust_zero_width` (src/composite.c:798):
/// within each cluster (glyphs sharing a `from`), if the accumulated width
/// is zero, the cluster's LAST glyph gets its ADJUSTMENT set to
/// `[0 0 width+1]` so a cursor can be placed on the zero-width run.
fn composition_gstring_adjust_zero_width(gstring: &Value) {
    let slots = gstring.as_vector_data().expect("g").to_vec();
    let mut from: i64 = 0;
    let mut width: i64 = 0;
    let mut group_start: usize = 2;
    let mut index: usize = 2;
    loop {
        let glyph = slots
            .get(index)
            .map(|slot| slot.as_vector_data().map(|g| g.to_vec()));
        let end_of_run = matches!(glyph, None | Some(None));
        let this_from = glyph
            .as_ref()
            .and_then(|g| g.as_ref().and_then(|g| g[0].as_int()));
        let group_ends = end_of_run || this_from.is_none_or(|this_from| this_from != from);
        if group_ends {
            if width == 0 && index > group_start {
                // GNU: LGLYPH_SET_ADJUSTMENT(last, …) — the glyph's
                // ADJUSTMENT slot is LGLYPH index 9 (`lglyph-adjustment`,
                // composite.el); slots 5..8 are lbearing/rbearing/ascent/
                // descent.  A 10-element vector must never be written into
                // slot 5: compose-gstring-for-graphic reads it as an
                // integer bearing.
                let last = index - 1;
                let glyph_value = slots[last];
                let glyph_vec = glyph_value.as_vector_data().expect("glyph");
                let own_width = glyph_vec.at(4).as_int().unwrap_or(0);
                let adj_slot = glyph_vec.at(9);
                if adj_slot.is_nil() {
                    glyph_value.set_vector_slot(
                        9,
                        Value::vector(vec![
                            Value::fixnum(0),
                            Value::fixnum(0),
                            Value::fixnum(own_width + 1),
                        ]),
                    );
                } else {
                    let mut adjustment = adj_slot.as_vector_data().expect("adj").to_vec();
                    adjustment[2] = Value::fixnum(adjustment[2].as_int().unwrap_or(0) + 1);
                    glyph_value.set_vector_slot(9, Value::vector(adjustment));
                }
            }
            if end_of_run {
                break;
            }
            from = this_from.expect("checked above");
            width = 0;
            group_start = index;
        }
        let glyph_vec = glyph.as_ref().and_then(|g| g.as_ref()).expect("checked");
        width += if glyph_vec[9].is_nil() {
            glyph_vec[4].as_int().unwrap_or(0)
        } else {
            glyph_vec[9]
                .as_vector_data()
                .and_then(|adj| adj.at(2).as_int())
                .unwrap_or(0)
        };
        index += 1;
    }
}

/// GNU's `larger_vector (gstring, LGSTRING_GLYPH_LEN (gstring), -1)`:
/// double the glyph-slot capacity, filling with nil.
fn grow_gstring_glyphs(gstring: Value) -> Value {
    let Some(slots) = gstring.as_vector_data() else {
        return gstring;
    };
    let glyph_len = slots.len().saturating_sub(2);
    let mut grown = slots.to_vec();
    grown.extend(std::iter::repeat_n(Value::NIL, glyph_len));
    Value::vector(grown)
}

pub(crate) fn font_variation_glyphs(args: &[Value]) -> EvalResult {
    expect_args("font-variation-glyphs", &args, 2)?;
    if !is_font_object(&args[0]) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("font-object"), args[0]],
        ));
    }
    let _ = expect_font_character(args[1])?;
    Ok(Value::NIL)
}

// ===========================================================================
// Tests
// ===========================================================================
#[cfg(test)]
#[path = "tests/font_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/family_snapshot_test.rs"]
mod family_snapshot_tests;
