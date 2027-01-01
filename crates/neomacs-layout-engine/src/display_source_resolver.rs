use neomacs_display_protocol::displayed_object::DisplayedObjectRef;
use neovm_core::emacs_core::eval::data::image_map::ImageSpecRoot;

use crate::display_face_layout::{DisplayHeightFaceBasis, height_adjusted_face};
use crate::display_face_policy::BaseFacePolicy;
use crate::display_face_ref::render_face_ref_id;
use crate::display_item::{
    DisplayImageItem, DisplayItem, DisplayItemKind, DisplayMediaReplacement, DisplaySurfaceItem,
    DisplayVideoItem, DisplayXwidgetItem, RenderFaceRef,
};
use crate::display_origin::DisplayOrigin;
use crate::display_property::{
    DisplayMarginContent, DisplayMediaReplacementProperty, DisplayPropertyClassification,
    DisplayReplacementProperty,
};
use crate::display_row::face_state::DisplayRowActiveFaceState;
use crate::display_row::metrics::DisplayRowFallbackMetrics;
use crate::display_row::width::DisplayRowCharWidthPolicy;
use crate::display_source::{DisplayItemFaceResolver, DisplayItemSource, DisplaySourceContext};
use crate::display_source::{
    DisplayMarginEmission, DisplayMarginEmissionContent, DisplayPropertyReplacementSourceInputs,
    DisplayPropertyReplacementSourceItem, DisplayReplacementMediaSourceItem,
    DisplayReplacementMediaSourceResolution, DisplayReplacementSourceMappedTextItem,
};
use crate::display_spec::{DisplayImageDimensionEnvironment, DisplayImageSliceSpec};
use crate::display_spec::{
    DisplaySpecHead, DisplayVideoReference, parse_display_image_layout_with_colors,
    parse_display_surface_source_layout, parse_display_video_layout, parse_display_webkit_layout,
};
use crate::font::frame_fonts::FrameFonts;
use crate::font::metrics::{
    FontMetricsService, image_font_for_face, image_font_for_spec, image_font_or_diagnose,
};
use crate::frame_face_arena::FrameFaceAttempt;
use crate::neovm_bridge::{
    BufferFaceRemapping, FaceResolver, LayoutBufferView, OrderedFaceSources, ResolvedFace,
};
use crate::types::WindowParams;
use crate::unicode::EmacsTextSlice;
use neomacs_display_protocol::ImageFaceFont;
use neomacs_display_protocol::face::BasicFaceId;
use neomacs_display_protocol::types::FaceId;
use neovm_core::buffer::CharPos0;
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::emacs_char::EmacsChar;
use neovm_core::emacs_core::eval::{DisplayHost, SurfaceChannelKind, VariableView};
use neovm_core::emacs_core::image_catalog::ImageScaleEnvironment;
use neovm_core::emacs_core::plist::plist_get;
use neovm_core::emacs_core::symbol::Obarray;
use neovm_core::emacs_core::textprop::{DirectCharProperties, resolve_effective_char_property};
use neovm_core::emacs_core::value::list_to_vec;
use neovm_core::emacs_core::video::parse_video_display_reference;
// Internal per-glyph face-resolution caches keyed by FaceId / cache keys
// (non-adversarial); FxHash, not std SipHash -- resolve_face_ref + remember_face
// were the largest residual SipHash callers in a Doom scroll profile after the
// atlas/font caches were swapped.
use rustc_hash::FxHashMap as HashMap;

/// Object-safe symbol-plist lookup for `category` text-property indirection
/// (`Fget_text_property` / `lookup_char_property`, GNU `src/intervals.c:1712-1728`).
pub(crate) trait CategorySymbolPropertyLookup {
    fn category_symbol_property(&self, category: Value, property: Value) -> Option<Value>;
}

impl CategorySymbolPropertyLookup for Obarray {
    fn category_symbol_property(&self, category: Value, property: Value) -> Option<Value> {
        let id = category.as_bare_symbol_id()?;
        neovm_core::emacs_core::symbol::SymbolPropertyRevision::observe(id);
        plist_get(self.symbol_plist_id(id), &property)
    }
}

impl<B: LayoutBufferView + ?Sized> CategorySymbolPropertyLookup for B {
    fn category_symbol_property(&self, category: Value, property: Value) -> Option<Value> {
        self.layout_category_symbol_property(category, property)
    }
}

/// Borrow-compatible category lookup for TTY chrome renders that hold
/// `&mut Context` inside a `RefCell` for face realization.
pub(crate) struct RefCellCategoryLookup<'a>(
    pub(crate) &'a std::cell::RefCell<Option<&'a mut neovm_core::emacs_core::eval::Context>>,
);

impl CategorySymbolPropertyLookup for RefCellCategoryLookup<'_> {
    fn category_symbol_property(&self, category: Value, property: Value) -> Option<Value> {
        let guard = self.0.borrow();
        let evaluator = guard.as_deref()?;
        evaluator
            .obarray()
            .category_symbol_property(category, property)
    }
}

/// Collect alias property names for `property` from `char-property-alias-alist`,
/// guarding both the outer alist and the inner alias list against circular cons
/// chains via Floyd's tortoise-and-hare algorithm.
pub(crate) fn char_property_aliases_for(alist: Option<Value>, property: Value) -> Vec<Value> {
    let mut aliases = Vec::new();
    let Some(mut cursor) = alist else {
        return aliases;
    };
    let mut slow = cursor;
    let mut advance_slow = false;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if entry.is_cons() && entry.cons_car().bits() == property.bits() {
            let mut tail = entry.cons_cdr();
            let mut inner_slow = tail;
            let mut advance_inner_slow = false;
            while tail.is_cons() {
                let alias = tail.cons_car();
                tail = tail.cons_cdr();
                if alias.bits() != property.bits()
                    && !aliases
                        .iter()
                        .any(|existing: &Value| existing.bits() == alias.bits())
                {
                    aliases.push(alias);
                }
                if advance_inner_slow {
                    inner_slow = inner_slow.cons_cdr();
                    if tail.bits() == inner_slow.bits() {
                        break;
                    }
                }
                advance_inner_slow = !advance_inner_slow;
            }
            break;
        }
        if advance_slow {
            slow = slow.cons_cdr();
            if cursor.bits() == slow.bits() {
                break;
            }
        }
        advance_slow = !advance_slow;
    }
    aliases
}

#[derive(Clone, Copy)]
pub(crate) struct DisplaySourceFaceBasis<'a> {
    face_resolver: &'a FaceResolver,
    base_face_id: FaceId,
    base_face: &'a ResolvedFace,
    canonical_face: &'a ResolvedFace,
    fallback_metrics: DisplayRowFallbackMetrics,
    face_realizer: Option<&'a dyn Fn(&mut ResolvedFace)>,
}

impl<'a> DisplaySourceFaceBasis<'a> {
    pub(crate) fn new(
        face_resolver: &'a FaceResolver,
        base_face_id: FaceId,
        base_face: &'a ResolvedFace,
        fallback_metrics: DisplayRowFallbackMetrics,
    ) -> Self {
        Self {
            face_resolver,
            base_face_id,
            base_face,
            canonical_face: face_resolver.default_face(),
            fallback_metrics,
            face_realizer: None,
        }
    }

    pub(crate) fn with_face_realizer(
        mut self,
        realizer: Option<&'a dyn Fn(&mut ResolvedFace)>,
    ) -> Self {
        self.face_realizer = realizer;
        self
    }

    fn realize(self, face: &mut ResolvedFace) {
        if let Some(realize) = self.face_realizer {
            realize(face);
        }
    }

    pub(crate) fn face_resolver(self) -> &'a FaceResolver {
        self.face_resolver
    }

    pub(crate) fn base_face_id(self) -> FaceId {
        self.base_face_id
    }

    pub(crate) fn base_face(self) -> &'a ResolvedFace {
        self.base_face
    }

    pub(crate) fn canonical_face(self) -> &'a ResolvedFace {
        self.canonical_face
    }

    pub(crate) fn fallback_metrics(self) -> DisplayRowFallbackMetrics {
        self.fallback_metrics
    }

    fn height_basis(self) -> DisplayHeightFaceBasis<'a> {
        DisplayHeightFaceBasis {
            canonical_face: self.canonical_face(),
            base_face: self.base_face(),
            fallback_metrics: self.fallback_metrics(),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DisplaySourceResolveParams<'a> {
    pub(crate) automatic_composition:
        Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    face_basis: DisplaySourceFaceBasis<'a>,
    display_host: Option<&'a dyn DisplayHost>,
    category_lookup: Option<&'a dyn CategorySymbolPropertyLookup>,
    image_scale_environment: ImageScaleEnvironment,
    pending_sync_images: Option<&'a crate::types::PendingSyncImageQueue>,
}

impl<'a> DisplaySourceResolveParams<'a> {
    pub(crate) fn with_automatic_composition(
        mut self,
        rules: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
    ) -> Self {
        self.automatic_composition = rules;
        self
    }

    pub(crate) fn with_category_lookup(
        mut self,
        lookup: Option<&'a dyn CategorySymbolPropertyLookup>,
    ) -> Self {
        self.category_lookup = lookup;
        self
    }

    pub(crate) fn with_pending_sync_images(
        mut self,
        queue: Option<&'a crate::types::PendingSyncImageQueue>,
    ) -> Self {
        self.pending_sync_images = queue;
        self
    }

    pub(crate) fn new(
        face_basis: DisplaySourceFaceBasis<'a>,
        display_host: Option<&'a dyn DisplayHost>,
        image_scale_environment: ImageScaleEnvironment,
    ) -> Self {
        Self {
            automatic_composition: None,
            face_basis,
            display_host,
            category_lookup: None,
            image_scale_environment,
            pending_sync_images: None,
        }
    }

    pub(crate) fn face_basis(self) -> DisplaySourceFaceBasis<'a> {
        self.face_basis
    }

    fn display_host(self) -> Option<&'a dyn DisplayHost> {
        self.display_host
    }

    fn image_scale_environment(self) -> ImageScaleEnvironment {
        self.image_scale_environment
    }

    fn pending_sync_images(self) -> Option<&'a crate::types::PendingSyncImageQueue> {
        self.pending_sync_images
    }
}

const MAX_OBSERVED_FACE_LOOKUPS: usize = 256;

/// Compact `Copy` key for a cached multi-source face stack (2–4 overlay/text
/// face values on top of `base_face_id`), avoiding heap allocation per lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MultiFaceCacheKey {
    base_face_id: FaceId,
    len: u8,
    bits: [usize; 4],
}

impl MultiFaceCacheKey {
    #[inline]
    fn from_sources(
        base_face_id: FaceId,
        sources: &OrderedFaceSources,
    ) -> Option<(Self, [Value; 4])> {
        let mut bits = [0usize; 4];
        let mut values = [Value::NIL; 4];
        let mut len = 0usize;
        for value in sources.values() {
            if len >= 4 {
                return None;
            }
            bits[len] = value.bits();
            values[len] = value;
            len += 1;
        }
        Some((
            Self {
                base_face_id,
                len: len as u8,
                bits,
            },
            values,
        ))
    }
}

#[derive(Default)]
pub(crate) struct DisplaySourceResolveState {
    face_cache: HashMap<DisplayFaceCacheKey, FaceId>,
    charset_face_cache:
        rustc_hash::FxHashMap<(FaceId, Option<neovm_core::emacs_core::SymId>), FaceId>,
    observed_face_lookups: rustc_hash::FxHashMap<(FaceId, usize), ObservedFaceLookup>,
    /// Pointer-keyed cache for multi-source overlay+text-property face stacks
    /// (up to 4 sources), verified by `CollectionReads` so repeated overlay
    /// combinations reuse their resolved `FaceId` without re-walking plists.
    observed_multi_face_lookups: rustc_hash::FxHashMap<MultiFaceCacheKey, ObservedFaceLookup>,
    #[cfg(test)]
    structural_face_lookups: usize,
    #[cfg(test)]
    nested_face_captures: usize,
    height_face_cache: rustc_hash::FxHashMap<DisplayHeightFaceKey, FaceId>,
    resolved_faces: rustc_hash::FxHashMap<FaceId, ResolvedFace>,
}

struct ObservedFaceLookup {
    face_id: FaceId,
    reads: neovm_core::tagged::collection_reads::CollectionReads,
    merged_capture_id: std::cell::Cell<u64>,
}

impl DisplaySourceResolveState {
    pub(crate) fn remember_face(&mut self, face_id: FaceId, face: &ResolvedFace) {
        // Source cursors recreate their resolver for every item, including
        // each character of a run that wrapping declined to batch. Keep the
        // existing payload when its complete attributes are unchanged.
        match self.resolved_faces.entry(face_id) {
            std::collections::hash_map::Entry::Occupied(mut entry) => {
                if entry.get() != face {
                    entry.insert(face.clone());
                }
            }
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(face.clone());
            }
        }
    }

    pub(crate) fn resolved_face(&self, face_id: FaceId) -> Option<&ResolvedFace> {
        self.resolved_faces.get(&face_id)
    }

    fn cached_face(&mut self, base_face_id: FaceId, face_value: &Value) -> Option<RenderFaceRef> {
        // Immediate face designators (symbols such as `font-lock-keyword-face`,
        // `bold`, `org-level-1`, nil, fixnums) cannot be mutated in place and
        // read zero Lisp collections during `Hash`/`PartialEq` (tag mismatch
        // short-circuits before dereferencing any heap key). Skip nested
        // `collection_reads::capture()` so alternating symbol-face spans never
        // wipe the enclosing capture's recent-read cache.
        if !face_value.is_heap_object() {
            return self
                .face_cache
                .get(&DisplayFaceCacheKey {
                    base_face_id,
                    face_value: *face_value,
                })
                .copied()
                .map(RenderFaceRef::FaceId);
        }
        let lookup_key = (base_face_id, face_value.bits());
        if let Some(cached) = self.observed_face_lookups.get(&lookup_key) {
            if cached.reads.unchanged_and_observe() {
                return Some(RenderFaceRef::FaceId(cached.face_id));
            }
            self.observed_face_lookups.remove(&lookup_key);
        }
        #[cfg(test)]
        {
            self.structural_face_lookups += 1;
            self.nested_face_captures += 1;
        }
        let (entry, reads) = neovm_core::tagged::collection_reads::capture_for_memo(
            neovm_core::tagged::collection_reads::ReleasableMemoKind::Layout,
            || {
                self.face_cache
                    .get_key_value(&DisplayFaceCacheKey {
                        base_face_id,
                        face_value: *face_value,
                    })
                    .map(|(key, id)| (key.face_value.bits(), *id))
            },
        );
        // Alternating face spans across a rich viewport commonly revisit a
        // bounded working set of face plists. Retain observed pointer hits
        // (up to `MAX_OBSERVED_FACE_LOOKUPS`) so revisiting another span reuses
        // its certificate via `unchanged_and_observe()` instead of opening a
        // nested `capture()` (and wiping the outer recent-read cache) on every
        // span transition. Keep structural equality for distinct equal values
        // and only retain identities already held by `face_cache`.
        if let Some(((bits, face_id), reads)) = entry.zip(reads)
            && bits == face_value.bits()
        {
            if self.observed_face_lookups.len() >= MAX_OBSERVED_FACE_LOOKUPS {
                self.observed_face_lookups.clear();
            }
            self.observed_face_lookups.insert(
                lookup_key,
                ObservedFaceLookup {
                    face_id,
                    reads,
                    merged_capture_id: std::cell::Cell::new(0),
                },
            );
        }
        entry.map(|(_, id)| RenderFaceRef::FaceId(id))
    }

    fn cache_face(
        &mut self,
        base_face_id: FaceId,
        face_value: Value,
        face_id: FaceId,
        resolved: &ResolvedFace,
    ) {
        let key = DisplayFaceCacheKey {
            base_face_id,
            face_value,
        };
        if face_value.is_heap_object() {
            if let Some((old_key, _)) = self.face_cache.get_key_value(&key) {
                self.observed_face_lookups
                    .remove(&(base_face_id, old_key.face_value.bits()));
            }
            self.observed_face_lookups
                .remove(&(base_face_id, face_value.bits()));
        }
        self.face_cache.insert(key, face_id);
        self.remember_face(face_id, resolved);
    }

    fn try_cached_face_sources(
        &mut self,
        base_face_id: FaceId,
        sources: &OrderedFaceSources,
    ) -> Option<RenderFaceRef> {
        if sources.is_empty() {
            return None;
        }
        if let Some(value) = sources.single_value() {
            if !value.is_heap_object() {
                return self
                    .face_cache
                    .get(&DisplayFaceCacheKey {
                        base_face_id,
                        face_value: value,
                    })
                    .copied()
                    .map(RenderFaceRef::FaceId);
            }
            let lookup_key = (base_face_id, value.bits());
            if let Some(cached) = self.observed_face_lookups.get(&lookup_key) {
                if cached.reads.unchanged_and_observe() {
                    if crate::cursor_source_dependencies::try_record_cached_face_reads(
                        &cached.merged_capture_id,
                        &[value],
                        &cached.reads,
                    ) {
                        return Some(RenderFaceRef::FaceId(cached.face_id));
                    }
                    return None;
                }
                self.observed_face_lookups.remove(&lookup_key);
            }
            return None;
        }
        let (lookup_key, values) = MultiFaceCacheKey::from_sources(base_face_id, sources)?;
        if let Some(cached) = self.observed_multi_face_lookups.get(&lookup_key) {
            if cached.reads.unchanged_and_observe() {
                if crate::cursor_source_dependencies::try_record_cached_face_reads(
                    &cached.merged_capture_id,
                    &values[..lookup_key.len as usize],
                    &cached.reads,
                ) {
                    return Some(RenderFaceRef::FaceId(cached.face_id));
                }
                return None;
            }
            self.observed_multi_face_lookups.remove(&lookup_key);
        }
        None
    }

    fn cache_multi_face_sources(
        &mut self,
        base_face_id: FaceId,
        sources: &OrderedFaceSources,
        face_id: FaceId,
        reads: neovm_core::tagged::collection_reads::CollectionReads,
    ) {
        if !crate::cursor_source_dependencies::has_active_capture() {
            return;
        }
        let Some((lookup_key, _)) = MultiFaceCacheKey::from_sources(base_face_id, sources) else {
            return;
        };
        if self.observed_multi_face_lookups.len() >= MAX_OBSERVED_FACE_LOOKUPS {
            self.observed_multi_face_lookups.clear();
        }
        self.observed_multi_face_lookups.insert(
            lookup_key,
            ObservedFaceLookup {
                face_id,
                reads,
                merged_capture_id: std::cell::Cell::new(0),
            },
        );
    }

    fn resolved_face_for<'a>(
        &'a self,
        face: RenderFaceRef,
        base_face: &'a ResolvedFace,
    ) -> &'a ResolvedFace {
        let RenderFaceRef::FaceId(face_id) = face else {
            return base_face;
        };
        self.resolved_faces.get(&face_id).unwrap_or(base_face)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DisplayHeightFaceKey {
    base_face_id: FaceId,
    factor_bits: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct PendingDisplaySourceFace {
    face_id: FaceId,
    resolved: ResolvedFace,
}

impl PendingDisplaySourceFace {
    pub(crate) fn new(face_id: FaceId, resolved: ResolvedFace) -> Self {
        Self { face_id, resolved }
    }

    pub(crate) fn face_id(&self) -> FaceId {
        self.face_id
    }

    pub(crate) fn resolved(&self) -> &ResolvedFace {
        &self.resolved
    }

    pub(crate) fn into_parts(self) -> (FaceId, ResolvedFace) {
        (self.face_id, self.resolved)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DisplayFaceCacheKey {
    base_face_id: FaceId,
    face_value: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayDefaultFaceInstallPolicy {
    InstallDefaultFace,
    ReuseInstalledDefaultFace,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ActiveDisplayStringBaseFace<'a> {
    face_id: FaceId,
    resolved: &'a ResolvedFace,
}

impl<'a> ActiveDisplayStringBaseFace<'a> {
    pub(crate) fn new(face_id: FaceId, resolved: &'a ResolvedFace) -> Self {
        Self { face_id, resolved }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DisplayStringBaseFace {
    face: ResolvedFace,
    face_id: FaceId,
    pending_face: Option<PendingDisplaySourceFace>,
}

impl DisplayStringBaseFace {
    pub(crate) fn face(&self) -> &ResolvedFace {
        &self.face
    }

    pub(crate) fn face_id(&self) -> FaceId {
        self.face_id
    }

    pub(crate) fn pending_face(&self) -> Option<&PendingDisplaySourceFace> {
        self.pending_face.as_ref()
    }
}

#[cfg(test)]
pub(crate) fn resolve_display_string_base_face<B: LayoutBufferView>(
    buffer: &B,
    face_resolver: &FaceResolver,
    origin: DisplayOrigin,
    policy: BaseFacePolicy,
    active_base_face: Option<ActiveDisplayStringBaseFace<'_>>,
    default_install_policy: DisplayDefaultFaceInstallPolicy,
    face_ids: &mut FrameFaceAttempt,
) -> DisplayStringBaseFace {
    resolve_display_string_base_face_with_realizer(
        buffer,
        face_resolver,
        origin,
        policy,
        active_base_face,
        default_install_policy,
        face_ids,
        None,
    )
}

pub(crate) fn resolve_display_string_base_face_with_realizer<B: LayoutBufferView>(
    buffer: &B,
    face_resolver: &FaceResolver,
    origin: DisplayOrigin,
    policy: BaseFacePolicy,
    active_base_face: Option<ActiveDisplayStringBaseFace<'_>>,
    default_install_policy: DisplayDefaultFaceInstallPolicy,
    face_ids: &mut FrameFaceAttempt,
    realize: Option<&dyn Fn(&mut ResolvedFace)>,
) -> DisplayStringBaseFace {
    let mut next_check = buffer.layout_point_max_char_pos().get();
    let mut face =
        face_resolver.base_face_for_origin(Some(buffer), &origin, policy, &mut next_check);
    if let Some(realize) = realize {
        realize(&mut face);
    }

    let (face_id, pending_face) = if let Some(active_base_face) = active_base_face
        && same_resolved_face(&face, active_base_face.resolved)
    {
        (active_base_face.face_id, None)
    } else if same_resolved_face(&face, face_resolver.default_face()) {
        let face_id = FaceId::from(BasicFaceId::Default);
        let pending_face = match default_install_policy {
            DisplayDefaultFaceInstallPolicy::InstallDefaultFace => {
                Some(PendingDisplaySourceFace::new(face_id, face.clone()))
            }
            DisplayDefaultFaceInstallPolicy::ReuseInstalledDefaultFace => None,
        };
        (face_id, pending_face)
    } else {
        let face_id = crate::display_row::face_state::stable_face_id_for_resolved(face_ids, &face);
        let pending_face = Some(PendingDisplaySourceFace::new(face_id, face.clone()));
        (face_id, pending_face)
    };

    DisplayStringBaseFace {
        face,
        face_id,
        pending_face,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedDisplaySourceItem {
    item: Option<DisplayItem>,
    pending_faces: Vec<PendingDisplaySourceFace>,
    pending_non_text_area: Vec<crate::display_source::DisplayNonTextAreaEmission>,
}

impl ResolvedDisplaySourceItem {
    pub(crate) fn empty() -> Self {
        Self {
            item: None,
            pending_faces: Vec::new(),
            pending_non_text_area: Vec::new(),
        }
    }

    /// Replace all output from the previous source step while retaining the
    /// small face/emission vectors owned by the row loop.
    pub(crate) fn clear(&mut self) {
        self.item = None;
        self.pending_faces.clear();
        self.pending_non_text_area.clear();
    }

    pub(crate) fn set_pending_item(&mut self, item: DisplayItem) {
        self.clear();
        self.item = Some(item);
    }

    pub(crate) fn item(&self) -> Option<&DisplayItem> {
        self.item.as_ref()
    }

    pub(crate) fn take_item(&mut self) -> Option<DisplayItem> {
        self.item.take()
    }

    pub(crate) fn drain_pending_faces(&mut self) -> std::vec::Drain<'_, PendingDisplaySourceFace> {
        self.pending_faces.drain(..)
    }

    pub(crate) fn take_pending_non_text_area(
        &mut self,
    ) -> Vec<crate::display_source::DisplayNonTextAreaEmission> {
        std::mem::take(&mut self.pending_non_text_area)
    }

    #[cfg(test)]
    pub(crate) fn into_parts(self) -> (Option<DisplayItem>, Vec<PendingDisplaySourceFace>) {
        (self.item, self.pending_faces)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ResolvedDisplayReplacement {
    Media(DisplayMediaReplacement),
    Placeholder(&'static str),
}

fn resolved_media_replacement(geometry: DisplayMediaReplacement) -> ResolvedDisplayReplacement {
    ResolvedDisplayReplacement::Media(geometry)
}

// The arguments are the resolution context the media helpers beside it take;
// bundling them into a struct is a wider refactor, so the over-long pair is
// allowed item by item.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_display_replacement(
    display_prop: Value,
    replacement: &DisplayMediaReplacementProperty,
    display_host: Option<&dyn DisplayHost>,
    resolved_face: &ResolvedFace,
    font: Option<ImageFaceFont>,
    fallback_metrics: DisplayRowFallbackMetrics,
    image_scale_environment: ImageScaleEnvironment,
    image_slice: Option<DisplayImageSliceSpec>,
    frame_foreground: u32,
    frame_background: u32,
    platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    pending_sync_images: Option<&crate::types::PendingSyncImageQueue>,
) -> Option<ResolvedDisplayReplacement> {
    if let Some(media) = replacement.direct_replacement() {
        return Some(resolved_media_replacement(media));
    }

    if let Some(media) = resolve_display_property_media(
        &display_prop,
        display_host,
        resolved_face,
        font,
        fallback_metrics,
        image_scale_environment,
        image_slice,
        frame_foreground,
        frame_background,
        platform_colors,
        pending_sync_images,
    )
    .filter(|media| replacement.accepts_media_replacement(media))
    {
        return Some(resolved_media_replacement(media));
    }

    replacement
        .media_fallback_placeholder()
        .map(ResolvedDisplayReplacement::Placeholder)
}

impl DisplayReplacementMediaSourceItem {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_display_property(
        display_prop: Value,
        replacement: &DisplayMediaReplacementProperty,
        display_host: Option<&dyn DisplayHost>,
        active_face_state: &DisplayRowActiveFaceState,
        font: Option<ImageFaceFont>,
        fallback_metrics: DisplayRowFallbackMetrics,
        image_scale_environment: ImageScaleEnvironment,
        image_slice: Option<DisplayImageSliceSpec>,
        frame_foreground: u32,
        frame_background: u32,
        platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
        pending_sync_images: Option<&crate::types::PendingSyncImageQueue>,
    ) -> Option<DisplayReplacementMediaSourceResolution> {
        match resolve_display_replacement(
            display_prop,
            replacement,
            display_host,
            active_face_state.resolved_face(),
            font,
            fallback_metrics,
            image_scale_environment,
            image_slice,
            frame_foreground,
            frame_background,
            platform_colors,
            pending_sync_images,
        )? {
            ResolvedDisplayReplacement::Media(media) => {
                Some(DisplayReplacementMediaSourceResolution::Media(Self::new(
                    media,
                    active_face_state.metrics().row_height(),
                    active_face_state.metrics().ascent(),
                    replacement.uses_xwidget_cursor_extents(),
                )))
            }
            ResolvedDisplayReplacement::Placeholder(placeholder) => {
                Some(DisplayReplacementMediaSourceResolution::Placeholder(
                    DisplayReplacementSourceMappedTextItem::new(placeholder),
                ))
            }
        }
    }
}

pub(crate) struct DisplayPropertyReplacementSourceResolveRequest<'a, 'source> {
    display_property: &'a DisplayPropertyClassification,
    anchor_charpos: CharPos0,
    source_text: EmacsTextSlice<'source>,
    active_face_state: &'a DisplayRowActiveFaceState,
    font_metrics: FrameFonts<'a>,
    current_x: f32,
    content_x: f32,
    params: &'a WindowParams,
    display_host: Option<&'a dyn DisplayHost>,
}

impl<'a, 'source> DisplayPropertyReplacementSourceResolveRequest<'a, 'source> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_typed_replacement(
        display_property: &'a DisplayPropertyClassification,
        anchor_charpos: CharPos0,
        source_text: EmacsTextSlice<'source>,
        active_face_state: &'a DisplayRowActiveFaceState,
        font_metrics: FrameFonts<'a>,
        current_x: f32,
        content_x: f32,
        params: &'a WindowParams,
        display_host: Option<&'a dyn DisplayHost>,
    ) -> Self {
        Self {
            display_property,
            anchor_charpos,
            source_text,
            active_face_state,
            font_metrics,
            current_x,
            content_x,
            params,
            display_host,
        }
    }

    fn face_metrics(&self) -> crate::display_row::metrics::DisplayRowMeasuredFaceMetrics {
        self.active_face_state.metrics()
    }

    pub(crate) fn resolve(mut self) -> Option<DisplayPropertyReplacementSourceItem> {
        let display_property = self.display_property;
        // The payload of the replacement is the SPEC that produced it, not the
        // whole `display` value -- see `DisplayPropertyClassification`.
        let replacement_value = display_property.replacement_spec();
        let anchor_charpos = self.anchor_charpos;
        let source_text = self.source_text;
        let face_metrics = self.face_metrics();
        let fallback_metrics = DisplayRowFallbackMetrics::from_measured_face(face_metrics);
        if let DisplayReplacementProperty::Margin(margin) = display_property.replacement()? {
            let content = match margin.content() {
                DisplayMarginContent::String(value) => DisplayMarginEmissionContent::String(*value),
                DisplayMarginContent::Stretch { layout, .. } => {
                    let source_char = source_text
                        .decode_first()
                        .map_or_else(|| EmacsChar::from_char('\0'), |(character, _)| character);
                    DisplayMarginEmissionContent::Item(DisplayItemKind::stretch(
                        layout.bind_source(source_char),
                    ))
                }
                DisplayMarginContent::Media {
                    spec,
                    replacement,
                    image_slice,
                } => {
                    let resolution = DisplayReplacementMediaSourceItem::resolve_display_property(
                        *spec,
                        replacement,
                        self.display_host,
                        self.active_face_state,
                        image_font_or_diagnose(image_font_for_spec(
                            spec,
                            self.font_metrics.as_mut(),
                            self.active_face_state.resolved_face(),
                        ))?,
                        fallback_metrics,
                        self.params.image_scale_environment,
                        *image_slice,
                        self.params.frame_foreground,
                        self.params.frame_background,
                        &self.params.platform_colors,
                        self.params.pending_sync_images.as_ref(),
                    )?;
                    let kind = match resolution {
                        DisplayReplacementMediaSourceResolution::Media(item) => {
                            DisplayItemKind::media_replacement(item.media())
                        }
                        DisplayReplacementMediaSourceResolution::Placeholder(item) => {
                            DisplayItemKind::SourceMappedText(
                                crate::display_item::DisplaySourceMappedText::new(item.into_text()),
                            )
                        }
                    };
                    DisplayMarginEmissionContent::Item(kind)
                }
            };
            return Some(DisplayPropertyReplacementSourceItem::Margin(
                DisplayMarginEmission::new(margin.side(), content),
            ));
        }
        let source_inputs = match display_property.replacement()? {
            DisplayReplacementProperty::String => {
                let replacement = replacement_value.as_lisp_string()?;
                let cursor_slot_width_px = self
                    .active_face_state
                    .display_replacement_string_cursor_slot_width(self.font_metrics, replacement);
                DisplayPropertyReplacementSourceInputs::empty()
                    .with_string_cursor_slot_width_px(cursor_slot_width_px)
            }
            DisplayReplacementProperty::Stretch(_) => {
                let display_ch = source_text
                    .decode_first()
                    .and_then(|(character, _)| character.as_rust_char())
                    .unwrap_or('\\');
                let display_char_width = self
                    .active_face_state
                    .display_replacement_stretch_source_char_width(
                        self.font_metrics.reborrow(),
                        display_ch,
                    );
                DisplayPropertyReplacementSourceInputs::empty()
                    .with_stretch_display_char_width_px(display_char_width)
                    .with_image_font(if self.params.space_image_catalog.is_some()
                        && crate::display_pixel_calc::PixelCalcImageSizes::contains_image_operand(&replacement_value) {
                        Some(image_font_or_diagnose(image_font_for_face(
                            self.font_metrics.as_mut(), self.active_face_state.resolved_face(),
                        ))?)
                    } else {
                        // Numeric and non-window stretches never require an image font.
                        None
                    })
            }
            DisplayReplacementProperty::Media(media_replacement) => {
                let media = DisplayReplacementMediaSourceItem::resolve_display_property(
                    replacement_value,
                    media_replacement,
                    self.display_host,
                    self.active_face_state,
                    image_font_or_diagnose(image_font_for_spec(
                        &replacement_value,
                        self.font_metrics.as_mut(),
                        self.active_face_state.resolved_face(),
                    ))?,
                    fallback_metrics,
                    self.params.image_scale_environment,
                    display_property.image_slice(),
                    self.params.frame_foreground,
                    self.params.frame_background,
                    &self.params.platform_colors,
                    self.params.pending_sync_images.as_ref(),
                )?;
                DisplayPropertyReplacementSourceInputs::empty().with_media(media)
            }
            // `(left-fringe …)`: no inline output. The covered text is still
            // consumed (the descriptor's skip range), and the empty source item
            // emits no glyph.
            DisplayReplacementProperty::Fringe(_) => {
                DisplayPropertyReplacementSourceInputs::empty()
            }
            // `((margin …) …)`: marginal-area content, no inline output — the
            // covered placeholder is suppressed (#188).
            DisplayReplacementProperty::Margin(_) => unreachable!("returned above"),
        };
        DisplayPropertyReplacementSourceItem::from_display_property_parts(
            display_property,
            anchor_charpos,
            self.current_x,
            self.content_x,
            self.params,
            fallback_metrics,
            source_inputs,
        )
    }
}

/// Selects the namespace used when a display source resolves named faces.
/// There is intentionally no default: each source state must declare whether
/// its strings are frame-owned chrome or belong to a displayed buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) enum DisplaySourceFaceScope {
    FrameLocal,
    FrameLocalWithVars {
        char_property_alias_alist: Option<Value>,
        default_text_properties: Option<Value>,
    },
    BufferLocal {
        remapping: BufferFaceRemapping,
        font_encoding_charset_alist: Option<Value>,
        char_property_alias_alist: Option<Value>,
        default_text_properties: Option<Value>,
    },
}

impl DisplaySourceFaceScope {
    pub(crate) fn frame_local_with_vars(vars: VariableView<'_>) -> Self {
        Self::FrameLocalWithVars {
            char_property_alias_alist: vars.value_without_buffer(
                neovm_core::emacs_core::eval::BufferlessAccess::ProcessOrFrameGlobal,
                crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist.sym_id(),
            ),
            default_text_properties: vars.value_without_buffer(
                neovm_core::emacs_core::eval::BufferlessAccess::ProcessOrFrameGlobal,
                crate::neovm_bridge::LayoutVar::DefaultTextProperties.sym_id(),
            ),
        }
    }

    pub(crate) fn for_buffer(buffer: &impl LayoutBufferView) -> Self {
        Self::BufferLocal {
            remapping: BufferFaceRemapping::capture(buffer),
            font_encoding_charset_alist: buffer.layout_buffer_local_value(
                crate::neovm_bridge::LayoutVar::FontEncodingCharsetAlist,
            ),
            char_property_alias_alist: buffer
                .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist),
            default_text_properties: buffer
                .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::DefaultTextProperties),
        }
    }

    pub(crate) fn for_buffer_with_vars(
        buffer: &impl LayoutBufferView,
        vars: VariableView<'_>,
    ) -> Self {
        Self::BufferLocal {
            remapping: BufferFaceRemapping::capture(buffer),
            font_encoding_charset_alist: buffer
                .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::FontEncodingCharsetAlist)
                .or_else(|| {
                    vars.value_without_buffer(
                        neovm_core::emacs_core::eval::BufferlessAccess::ExplicitDefault,
                        crate::neovm_bridge::LayoutVar::FontEncodingCharsetAlist.sym_id(),
                    )
                }),
            char_property_alias_alist: buffer
                .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist)
                .or_else(|| {
                    vars.value_without_buffer(
                        neovm_core::emacs_core::eval::BufferlessAccess::ExplicitDefault,
                        crate::neovm_bridge::LayoutVar::CharPropertyAliasAlist.sym_id(),
                    )
                }),
            default_text_properties: buffer
                .layout_buffer_local_value(crate::neovm_bridge::LayoutVar::DefaultTextProperties)
                .or_else(|| {
                    vars.value_without_buffer(
                        neovm_core::emacs_core::eval::BufferlessAccess::ExplicitDefault,
                        crate::neovm_bridge::LayoutVar::DefaultTextProperties.sym_id(),
                    )
                }),
        }
    }

    pub(crate) fn font_encoding_charset_alist(self) -> Option<Value> {
        match self {
            Self::FrameLocal | Self::FrameLocalWithVars { .. } => None,
            Self::BufferLocal {
                font_encoding_charset_alist,
                ..
            } => font_encoding_charset_alist,
        }
    }

    pub(crate) fn char_property_alias_alist(self) -> Option<Value> {
        match self {
            Self::FrameLocal => None,
            Self::FrameLocalWithVars {
                char_property_alias_alist,
                ..
            }
            | Self::BufferLocal {
                char_property_alias_alist,
                ..
            } => char_property_alias_alist,
        }
    }

    pub(crate) fn default_text_properties(self) -> Option<Value> {
        match self {
            Self::FrameLocal => None,
            Self::FrameLocalWithVars {
                default_text_properties,
                ..
            }
            | Self::BufferLocal {
                default_text_properties,
                ..
            } => default_text_properties,
        }
    }

    fn resolve_face_value_over(
        self,
        resolver: &FaceResolver,
        base: &ResolvedFace,
        face_value: &Value,
    ) -> Option<ResolvedFace> {
        match self {
            Self::FrameLocal | Self::FrameLocalWithVars { .. } => {
                resolver.resolve_face_value_over(base, face_value)
            }
            Self::BufferLocal { remapping, .. } => {
                resolver.resolve_remapped_face_value_over(remapping, base, face_value)
            }
        }
    }

    fn resolve_named_face_producer(
        self,
        resolver: &FaceResolver,
        value: Value,
    ) -> Option<ResolvedFace> {
        match self {
            Self::FrameLocal | Self::FrameLocalWithVars { .. } => {
                resolver.resolve_named_face_producer(value)
            }
            Self::BufferLocal { remapping, .. } => {
                resolver.resolve_remapped_named_face_producer(remapping, value)
            }
        }
    }

    fn resolve_lisp_face_over(
        self,
        resolver: &FaceResolver,
        base: &ResolvedFace,
        lisp_face_id: neovm_core::face::LispFaceId,
        face_ref: &Value,
    ) -> Option<ResolvedFace> {
        match self {
            Self::FrameLocal | Self::FrameLocalWithVars { .. } => {
                resolver.resolve_lisp_face_over(base, lisp_face_id)
            }
            Self::BufferLocal { remapping, .. } => {
                resolver.resolve_remapped_face_value_over(remapping, base, face_ref)
            }
        }
    }

    fn resolve_face_sources_over(
        self,
        resolver: &FaceResolver,
        base: &ResolvedFace,
        sources: &OrderedFaceSources,
    ) -> Option<ResolvedFace> {
        match self {
            Self::FrameLocal | Self::FrameLocalWithVars { .. } => {
                resolver.resolve_face_sources_over(base, sources)
            }
            Self::BufferLocal { remapping, .. } => {
                resolver.resolve_remapped_face_sources_over(remapping, base, sources)
            }
        }
    }
}

pub(crate) struct DisplaySourcePropertyResolver<'a> {
    font_metrics: Option<&'a mut FontMetricsService>,
    face_scope: DisplaySourceFaceScope,
    category_lookup: Option<&'a dyn CategorySymbolPropertyLookup>,
    params: DisplaySourceResolveParams<'a>,
    state: &'a mut DisplaySourceResolveState,
    face_ids: &'a mut FrameFaceAttempt,
    pending_faces: &'a mut Vec<PendingDisplaySourceFace>,
}

impl<'a> DisplaySourcePropertyResolver<'a> {
    #[cfg(test)]
    pub(crate) fn frame_local(
        params: DisplaySourceResolveParams<'a>,
        state: &'a mut DisplaySourceResolveState,
        face_ids: &'a mut FrameFaceAttempt,
        pending_faces: &'a mut Vec<PendingDisplaySourceFace>,
    ) -> Self {
        Self::with_scope(
            DisplaySourceFaceScope::FrameLocal,
            params,
            state,
            face_ids,
            pending_faces,
        )
    }

    pub(crate) fn buffer_local(
        buffer: &'a impl LayoutBufferView,
        params: DisplaySourceResolveParams<'a>,
        state: &'a mut DisplaySourceResolveState,
        face_ids: &'a mut FrameFaceAttempt,
        pending_faces: &'a mut Vec<PendingDisplaySourceFace>,
    ) -> Self {
        let params = if params.category_lookup.is_some() {
            params
        } else {
            params.with_category_lookup(Some(buffer))
        };
        Self::with_scope(
            DisplaySourceFaceScope::for_buffer(buffer),
            params,
            state,
            face_ids,
            pending_faces,
        )
    }

    fn with_scope(
        face_scope: DisplaySourceFaceScope,
        params: DisplaySourceResolveParams<'a>,
        state: &'a mut DisplaySourceResolveState,
        face_ids: &'a mut FrameFaceAttempt,
        pending_faces: &'a mut Vec<PendingDisplaySourceFace>,
    ) -> Self {
        let face_basis = params.face_basis();
        let category_lookup = params.category_lookup;
        state.remember_face(face_basis.base_face_id(), face_basis.base_face());
        Self {
            font_metrics: None,
            face_scope,
            category_lookup,
            params,
            state,
            face_ids,
            pending_faces,
        }
    }

    pub(crate) fn with_font_metrics(mut self, service: Option<&'a mut FontMetricsService>) -> Self {
        self.font_metrics = service;
        self
    }

    fn resolve_item_layout(&mut self, item: &mut DisplayItem) {
        if let Some(overlay) = item.kind.semantic_face_overlay() {
            item.face = self.resolve_face_ref(item.face, Value::symbol(overlay.face_name()));
        }
        if let Some(factor) = item
            .layout
            .height
            .filter(|factor| factor.is_finite() && *factor > 0.0)
        {
            item.face = self.resolve_height_face_ref(item.face, factor);
        }
        if let DisplayItemKind::RowBreak(row_break) = &mut item.kind {
            row_break.line_spacing =
                self.resolve_line_spacing_policy(item.face, row_break.line_spacing);
        }
    }

    fn resolve_line_spacing_policy(
        &self,
        current_face: RenderFaceRef,
        policy: crate::display_item::DisplayLineSpacingPolicy,
    ) -> crate::display_item::DisplayLineSpacingPolicy {
        use crate::display_item::{DisplayLineSpacingPolicy, DisplayLineSpacingReference};

        let DisplayLineSpacingPolicy::Scale { factor, reference } = policy else {
            return policy;
        };
        let face_basis = self.params.face_basis();
        let current = || {
            self.state
                .resolved_face_for(current_face, face_basis.base_face())
        };
        let height = match reference {
            // GNU's bare float is relative to FRAME_FONT, not the newline's
            // effective face.  Keep the canonical frame face distinct from
            // the source iterator's base face (mode/header lines may differ).
            DisplayLineSpacingReference::Default => face_basis.canonical_face().font_line_height,
            // `(nil . FACTOR)` uses the effective face at the newline.
            DisplayLineSpacingReference::Current => current().font_line_height,
            // GNU treats `(t . FACTOR)` as the current font and otherwise
            // performs an exact named-face lookup for the target window.
            DisplayLineSpacingReference::Named(face) if face.is_t() => current().font_line_height,
            DisplayLineSpacingReference::Named(face) => self
                .face_scope
                .resolve_named_face_producer(face_basis.face_resolver(), face)
                .map(|resolved| resolved.font_line_height)
                .unwrap_or(0.0),
        };
        let pixels = factor * height;
        DisplayLineSpacingPolicy::Pixels(if pixels.is_finite() {
            pixels.max(0.0)
        } else {
            0.0
        })
    }

    fn resolve_height_face_ref(&mut self, face: RenderFaceRef, factor: f32) -> RenderFaceRef {
        let face_basis = self.params.face_basis();
        // A terminal frame's faces have no font, so `:height' cannot change a
        // terminal row (`realize_tty_face').
        if !face_basis.face_resolver().is_window_system() {
            return face;
        }

        let base_face_id = render_face_ref_id(face, face_basis.base_face_id());
        let key = DisplayHeightFaceKey {
            base_face_id,
            factor_bits: factor.to_bits(),
        };
        if let Some(face_id) = self.state.height_face_cache.get(&key).copied() {
            return RenderFaceRef::FaceId(face_id);
        }

        let source = self.state.resolved_face_for(face, face_basis.base_face());
        // This resolver has no font service of its own; the installed active
        // face is measured later, so only the stored `ResolvedFace` keeps the
        // scaled-advance fallback here.
        let measurement = crate::display_face_layout::HeightFaceMeasurement::DeferredFont;
        let Some(resolved) =
            height_adjusted_face(&source, face_basis.height_basis(), factor, measurement)
        else {
            return face;
        };
        if same_resolved_face(&resolved, &source) {
            return face;
        }

        let face_id =
            crate::display_row::face_state::stable_face_id_for_resolved(self.face_ids, &resolved);
        self.state.height_face_cache.insert(key, face_id);
        self.state.remember_face(face_id, &resolved);
        self.pending_faces
            .push(PendingDisplaySourceFace::new(face_id, resolved));
        RenderFaceRef::FaceId(face_id)
    }
}

fn resolve_source_face_ref(
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
    pending_faces: &mut Vec<PendingDisplaySourceFace>,
    face_basis: DisplaySourceFaceBasis<'_>,
    base: RenderFaceRef,
    face_value: Value,
    resolve: impl FnOnce(&ResolvedFace, &Value) -> Option<ResolvedFace>,
) -> RenderFaceRef {
    let base_face_id = render_face_ref_id(base, face_basis.base_face_id());
    if let Some(cached) = state.cached_face(base_face_id, &face_value) {
        return cached;
    }

    let base_resolved = state.resolved_face_for(base, face_basis.base_face());
    let Some(mut resolved) = resolve(&base_resolved, &face_value) else {
        return base;
    };
    face_basis.realize(&mut resolved);

    if same_resolved_face(&resolved, &base_resolved) {
        let base_resolved = base_resolved.clone();
        state.cache_face(base_face_id, face_value, base_face_id, &base_resolved);
        return RenderFaceRef::FaceId(base_face_id);
    }

    let face_id = crate::display_row::face_state::stable_face_id_for_resolved(face_ids, &resolved);
    state.cache_face(base_face_id, face_value, face_id, &resolved);
    pending_faces.push(PendingDisplaySourceFace::new(face_id, resolved));
    RenderFaceRef::FaceId(face_id)
}

fn resolve_source_lisp_face_ref(
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
    pending_faces: &mut Vec<PendingDisplaySourceFace>,
    face_basis: DisplaySourceFaceBasis<'_>,
    face_scope: DisplaySourceFaceScope,
    base: RenderFaceRef,
    lisp_face_id: neovm_core::face::LispFaceId,
) -> RenderFaceRef {
    let Some(face_ref) = face_basis.face_resolver().lisp_face_ref(lisp_face_id) else {
        return base;
    };
    resolve_source_face_ref(
        state,
        face_ids,
        pending_faces,
        face_basis,
        base,
        face_ref,
        |base_resolved, face_ref| {
            face_scope.resolve_lisp_face_over(
                face_basis.face_resolver(),
                base_resolved,
                lisp_face_id,
                face_ref,
            )
        },
    )
}

fn resolve_source_face_sources(
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
    pending_faces: &mut Vec<PendingDisplaySourceFace>,
    face_basis: DisplaySourceFaceBasis<'_>,
    base: RenderFaceRef,
    sources: &OrderedFaceSources,
    resolve: impl FnOnce(&ResolvedFace, &OrderedFaceSources) -> Option<ResolvedFace>,
) -> RenderFaceRef {
    if sources.is_empty() {
        return base;
    }

    let base_face_id = render_face_ref_id(base, face_basis.base_face_id());
    // A single logical source has the same merge policy as resolve_face_ref.
    // Reuse its existing, resolver-local cache; multi-source stacks must still
    // merge every attribute before inverse-video and other terminal effects.
    let single = sources.single_value();
    if let Some(value) = single
        && let Some(cached) = state.cached_face(base_face_id, &value)
    {
        return cached;
    }
    let base_resolved = state.resolved_face_for(base, face_basis.base_face());
    let (resolved_opt, multi_reads) = if single.is_none() {
        let (res, reads) = neovm_core::tagged::collection_reads::capture_for_memo(
            neovm_core::tagged::collection_reads::ReleasableMemoKind::Layout,
            || resolve(base_resolved, sources),
        );
        (res, reads)
    } else {
        (resolve(base_resolved, sources), None)
    };
    let Some(mut resolved) = resolved_opt else {
        return base;
    };
    face_basis.realize(&mut resolved);

    if same_resolved_face(&resolved, base_resolved) {
        let base_resolved = base_resolved.clone();
        if let Some(value) = single {
            state.cache_face(base_face_id, value, base_face_id, &base_resolved);
        } else {
            state.remember_face(base_face_id, &base_resolved);
            if let Some(reads) = multi_reads {
                state.cache_multi_face_sources(base_face_id, sources, base_face_id, reads);
            }
        }
        return RenderFaceRef::FaceId(base_face_id);
    }

    let face_id = crate::display_row::face_state::stable_face_id_for_resolved(face_ids, &resolved);
    if let Some(value) = single {
        state.cache_face(base_face_id, value, face_id, &resolved);
    } else {
        state.remember_face(face_id, &resolved);
        if let Some(reads) = multi_reads {
            state.cache_multi_face_sources(base_face_id, sources, face_id, reads);
        }
    }
    pending_faces.push(PendingDisplaySourceFace::new(face_id, resolved));
    RenderFaceRef::FaceId(face_id)
}

impl DisplayItemFaceResolver for DisplaySourcePropertyResolver<'_> {
    fn face_has_box(&self, face: RenderFaceRef) -> bool {
        let base = self.params.face_basis().base_face();
        self.state.resolved_face_for(face, base).box_type > 0
    }

    fn resolve_face_ref(&mut self, base: RenderFaceRef, face_value: Value) -> RenderFaceRef {
        let face_basis = self.params.face_basis();
        let face_scope = self.face_scope;
        resolve_source_face_ref(
            self.state,
            self.face_ids,
            self.pending_faces,
            face_basis,
            base,
            face_value,
            |base_resolved, face_value| {
                face_scope.resolve_face_value_over(
                    face_basis.face_resolver(),
                    base_resolved,
                    face_value,
                )
            },
        )
    }

    fn resolve_lisp_face_ref(
        &mut self,
        base: RenderFaceRef,
        lisp_face_id: neovm_core::face::LispFaceId,
    ) -> RenderFaceRef {
        let face_basis = self.params.face_basis();
        resolve_source_lisp_face_ref(
            self.state,
            self.face_ids,
            self.pending_faces,
            face_basis,
            self.face_scope,
            base,
            lisp_face_id,
        )
    }

    fn try_cached_face_sources(
        &mut self,
        base: RenderFaceRef,
        sources: &OrderedFaceSources,
    ) -> Option<RenderFaceRef> {
        let face_basis = self.params.face_basis();
        let base_face_id = render_face_ref_id(base, face_basis.base_face_id());
        self.state.try_cached_face_sources(base_face_id, sources)
    }

    fn resolve_face_sources(
        &mut self,
        base: RenderFaceRef,
        sources: &OrderedFaceSources,
    ) -> RenderFaceRef {
        let face_basis = self.params.face_basis();
        let face_scope = self.face_scope;
        resolve_source_face_sources(
            self.state,
            self.face_ids,
            self.pending_faces,
            face_basis,
            base,
            sources,
            |base_resolved, sources| {
                face_scope.resolve_face_sources_over(
                    face_basis.face_resolver(),
                    base_resolved,
                    sources,
                )
            },
        )
    }

    fn resolve_preferred_charset_ref(
        &mut self,
        base: RenderFaceRef,
        preferred_charset: Option<neovm_core::emacs_core::SymId>,
    ) -> RenderFaceRef {
        let face_basis = self.params.face_basis();
        let base_face_id = render_face_ref_id(base, face_basis.base_face_id());
        let base_resolved = self.state.resolved_face_for(base, face_basis.base_face());
        if base_resolved.preferred_charset == preferred_charset {
            return base;
        }
        let cache_key = (base_face_id, preferred_charset);
        if let Some(&face_id) = self.state.charset_face_cache.get(&cache_key) {
            return RenderFaceRef::FaceId(face_id);
        }
        let mut resolved = base_resolved.clone();
        resolved.preferred_charset = preferred_charset;
        let face_id = if same_resolved_face(&resolved, face_basis.base_face()) {
            face_basis.base_face_id()
        } else {
            crate::display_row::face_state::stable_face_id_for_resolved(self.face_ids, &resolved)
        };
        self.state.charset_face_cache.insert(cache_key, face_id);
        self.state.remember_face(face_id, &resolved);
        self.pending_faces
            .push(PendingDisplaySourceFace::new(face_id, resolved));
        RenderFaceRef::FaceId(face_id)
    }

    fn resolve_charset_property_ref(
        &mut self,
        base: RenderFaceRef,
        charset_prop: Option<Value>,
    ) -> RenderFaceRef {
        let preferred_charset = charset_prop.and_then(|prop| {
            self.params
                .face_basis()
                .face_resolver()
                .resolve_preferred_charset_prop(self.face_scope.font_encoding_charset_alist(), prop)
        });
        self.resolve_preferred_charset_ref(base, preferred_charset)
    }

    fn resolve_string_text_property(
        &self,
        props: Option<&neovm_core::buffer::text_props::TextPropertyReadView>,
        char_pos: CharPos0,
        property: Value,
    ) -> Option<Value> {
        let direct = DirectCharProperties::from_getter(
            |name| props.and_then(|table| table.get_property_at_char_pos(char_pos, name)),
            property,
        );
        let aliases =
            char_property_aliases_for(self.face_scope.char_property_alias_alist(), property);
        let default = self
            .face_scope
            .default_text_properties()
            .filter(|value| value.is_cons())
            .and_then(|defaults| plist_get(defaults, &property));
        resolve_effective_char_property(
            direct,
            |category, prop| {
                self.category_lookup
                    .and_then(|lookup| lookup.category_symbol_property(category, prop))
            },
            property,
            aliases,
            |alias| props.and_then(|table| table.get_property_at_char_pos(char_pos, alias)),
            default,
        )
    }

    fn resolve_display_media_replacement(
        &mut self,
        display_prop: Value,
        image_slice: Option<DisplayImageSliceSpec>,
        face: RenderFaceRef,
    ) -> Option<DisplayMediaReplacement> {
        let face_basis = self.params.face_basis();
        let fallback = face_basis.fallback_metrics();
        let resolved_face = self.state.resolved_face_for(face, face_basis.base_face());
        let font = image_font_or_diagnose(image_font_for_spec(
            &display_prop,
            self.font_metrics.as_deref_mut(),
            &resolved_face,
        ))?;
        // The basis's canonical face is the frame's `default` face: its
        // foreground/background are GNU's FRAME_FOREGROUND_PIXEL and
        // FRAME_BACKGROUND_PIXEL, while `resolved_face` is the face this image
        // happens to be displayed under.
        let frame_foreground = face_basis.canonical_face().fg;
        let frame_background = face_basis.canonical_face().bg;
        let platform_colors = face_basis.face_resolver().platform_colors_arc();
        resolve_display_property_media(
            &display_prop,
            self.params.display_host(),
            &resolved_face,
            font,
            fallback,
            self.params.image_scale_environment(),
            image_slice,
            frame_foreground,
            frame_background,
            &platform_colors,
            self.params.pending_sync_images(),
        )
    }
}

/// Resolve into storage owned by the row loop. In particular, the item layout
/// is adjusted in place instead of returning a second large item aggregate.
#[cfg(test)]
pub(crate) fn resolve_next_display_source_item_into(
    source: &mut impl DisplayItemSource,
    face_scope: DisplaySourceFaceScope,
    params: DisplaySourceResolveParams<'_>,
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
    output: &mut ResolvedDisplaySourceItem,
) {
    resolve_next_display_source_item_into_with_font_metrics(
        source, face_scope, params, state, face_ids, output, None,
    );
}

pub(crate) fn resolve_next_display_source_item_into_with_font_metrics(
    source: &mut impl DisplayItemSource,
    face_scope: DisplaySourceFaceScope,
    params: DisplaySourceResolveParams<'_>,
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
    output: &mut ResolvedDisplaySourceItem,
    font_metrics: Option<&mut FontMetricsService>,
) {
    output.clear();
    let mut resolver = DisplaySourcePropertyResolver::with_scope(
        face_scope,
        params,
        state,
        face_ids,
        &mut output.pending_faces,
    )
    .with_font_metrics(font_metrics);
    let mut context = DisplaySourceContext::with_face_resolver_and_non_text_area_sink(
        &mut resolver,
        &mut output.pending_non_text_area,
        crate::display_property::DisplayPropertyTarget::for_window_system(
            params.face_basis().face_resolver().is_window_system(),
        ),
    )
    .with_automatic_composition(params.automatic_composition);
    output.item = source.next_item(&mut context);
    if let Some(item) = output.item.as_mut() {
        resolver.resolve_item_layout(item);
    }
}

#[cfg(test)]
pub(crate) fn resolve_next_display_source_item(
    source: &mut impl DisplayItemSource,
    face_scope: DisplaySourceFaceScope,
    params: DisplaySourceResolveParams<'_>,
    state: &mut DisplaySourceResolveState,
    face_ids: &mut FrameFaceAttempt,
) -> ResolvedDisplaySourceItem {
    let mut output = ResolvedDisplaySourceItem::empty();
    resolve_next_display_source_item_into(source, face_scope, params, state, face_ids, &mut output);
    output
}

#[derive(Clone)]
pub(crate) struct DisplayMediaResolveParams<'a> {
    pub(crate) display_host: &'a dyn DisplayHost,
    /// The face this image is displayed under; a specification's `:foreground`
    /// overrides it.
    pub(crate) default_fg: u32,
    pub(crate) default_bg: u32,
    /// GNU's `FRAME_FOREGROUND_PIXEL`: the frame's `foreground-color`, equal to
    /// the `default` face's foreground (src/image.c:6518, src/xfaces.c:4394-4404).
    pub(crate) frame_foreground: u32,
    /// GNU's `FRAME_BACKGROUND_PIXEL`: the frame's `background-color`, equal to
    /// the `default` face's background (src/image.c:10092-10118).
    pub(crate) frame_background: u32,
    pub(crate) platform_colors: &'a std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    pub(crate) fallback_metrics: DisplayRowFallbackMetrics,
    pub(crate) image_scale_environment: ImageScaleEnvironment,
    pub(crate) image_dimension_environment: DisplayImageDimensionEnvironment,
    pub(crate) font: Option<ImageFaceFont>,
    pub(crate) image_slice: Option<DisplayImageSliceSpec>,
    pub(crate) pending_sync_images: Option<&'a crate::types::PendingSyncImageQueue>,
}

pub(crate) fn resolve_display_media_property(
    display_prop: &Value,
    params: DisplayMediaResolveParams<'_>,
) -> Option<DisplayMediaReplacement> {
    if !display_prop.is_cons() {
        return None;
    }
    enum ParsedMediaProperty {
        Image(crate::display_spec::DisplayImageLayout),
        Video(crate::display_spec::DisplayVideoLayout),
        Webkit(crate::display_spec::DisplayWebKitLayout),
        Surface(crate::display_spec::DisplaySurfaceSourceLayout),
    }

    let fallback_char_w =
        DisplayRowCharWidthPolicy::new(params.fallback_metrics.char_width()).fallback();
    let parsed = crate::cursor_source_dependencies::observe_heap_projection(*display_prop, || {
        if DisplaySpecHead::Image.is_head_of(display_prop) {
            parse_display_image_layout_with_colors(
                display_prop,
                params.default_fg,
                params.default_bg,
                params.frame_foreground,
                params.frame_background,
                params.platform_colors,
            )
            .map(ParsedMediaProperty::Image)
        } else if DisplaySpecHead::Video.is_head_of(display_prop) {
            parse_display_video_layout(
                display_prop,
                fallback_char_w * 40.0,
                params.fallback_metrics.row_height() * 12.0,
            )
            .map(ParsedMediaProperty::Video)
        } else if DisplaySpecHead::Webkit.is_head_of(display_prop) {
            parse_display_webkit_layout(
                display_prop,
                fallback_char_w * 40.0,
                params.fallback_metrics.row_height() * 12.0,
            )
            .map(ParsedMediaProperty::Webkit)
        } else if DisplaySpecHead::Surface.is_head_of(display_prop) {
            parse_display_surface_source_layout(
                display_prop,
                fallback_char_w * 40.0,
                params.fallback_metrics.row_height() * 4.0,
            )
            .map(ParsedMediaProperty::Surface)
        } else {
            None
        }
    })?;

    match parsed {
        ParsedMediaProperty::Image(spec) => {
            resolve_parsed_image_display_property(*display_prop, spec, params)
        }
        ParsedMediaProperty::Video(spec) => resolve_parsed_video_display_property(spec, params),
        ParsedMediaProperty::Webkit(spec) => resolve_parsed_webkit_display_property(spec, params),
        ParsedMediaProperty::Surface(spec) => resolve_parsed_surface_display_property(spec, params),
    }
}

fn resolve_parsed_image_display_property(
    image: Value,
    spec: crate::display_spec::DisplayImageLayout,
    params: DisplayMediaResolveParams<'_>,
) -> Option<DisplayMediaReplacement> {
    // An editor image without a certified face font is unavailable, never standalone.
    let font = image_font_or_diagnose(
        params
            .font
            .ok_or(crate::font::metrics::ImageFontUnavailable::NoOpenedFont),
    )?;
    let ascent = spec.ascent;
    let margin = spec.margin;
    let request = spec.into_resolve_request(
        params.image_scale_environment,
        params.image_dimension_environment,
        font,
    );
    let limit = params.image_scale_environment.size_limit();
    let catalog = params.display_host.image_catalog()?;
    let lookup = if params.pending_sync_images.is_some() {
        match catalog.lookup_for_display(request, limit) {
            neovm_core::emacs_core::image_catalog::DisplayImageLookup::Terminal(lookup) => lookup,
            neovm_core::emacs_core::image_catalog::DisplayImageLookup::Retry {
                pending,
                request,
            } => {
                if let Some(queue) = params.pending_sync_images {
                    queue.record(pending.load(), request, limit);
                }
                neovm_core::emacs_core::image_catalog::ImageLookup::Pending(pending)
            }
        }
    } else {
        catalog.lookup(request, limit)
    };
    let (
        image_id,
        full_width,
        full_height,
        effective_ascent,
        effective_margin,
        opaque_background,
        presentation,
    ) = match lookup {
        neovm_core::emacs_core::image_catalog::ImageLookup::Failed(failed) => {
            // GNU `lookup_image` (`src/image.c:3573-3614`) uses fixnum
            // `:width`/`:height` or 30x30, skips `:margin`/`:relief`/`:ascent`,
            // and draws a hollow rectangle (`src/xterm.c:10283-10286`).
            // `produce_image_glyph` (`src/xdisp.c:32444`) guards `== 0` and
            // clamps negative widths to -1 (`src/xdisp.c:32529`); Neomacs's
            // unsigned `ImageLayoutExtent` intentionally omits a display glyph
            // for `<= 0` (explicit divergence for negative `:width`/`:height`).
            let Some(extent) = failed.failed_extent().drawable_extent() else {
                return Some(DisplayMediaReplacement::empty_image_slice());
            };
            (
                failed.placement().image_id(),
                extent.width() as f32,
                extent.height() as f32,
                crate::display_spec::DisplayImageAscentPolicy::default(),
                crate::display_spec::DisplayImageMargin::default(),
                None,
                neomacs_display_protocol::ImageGlyphPresentation::FailedPlaceholder,
            )
        }
        other => {
            let placement = other.placement();
            let opaque_background = other.ready_metadata().and_then(|metadata| {
                (!metadata.background_transparent).then_some(metadata.background)
            });
            (
                placement.image_id(),
                placement.width().max(1) as f32,
                placement.height().max(1) as f32,
                ascent,
                margin,
                opaque_background,
                neomacs_display_protocol::ImageGlyphPresentation::Texture,
            )
        }
    };
    let (source_rect, width, height) = match params.image_slice {
        Some(slice) => {
            let Some(resolved) = slice.resolve(full_width, full_height) else {
                return Some(DisplayMediaReplacement::empty_image_slice());
            };
            (resolved.source_rect, resolved.width, resolved.height)
        }
        None => (
            neomacs_display_protocol::ImageSourceRect::FULL,
            full_width,
            full_height,
        ),
    };
    // GNU's `image_ascent` (src/image.c) counts the margin above the image,
    // when the slice reaches it, and not the margin below.
    let margin_above = if source_rect.edges_reached().top {
        effective_margin.vertical.max(0.0)
    } else {
        0.0
    };
    let resolved_ascent = effective_ascent.resolve(
        height + margin_above,
        params.fallback_metrics.row_height(),
        params.fallback_metrics.ascent(),
    );
    Some(DisplayMediaReplacement::image(DisplayImageItem {
        image_id: display_media_id(image_id.get()),
        source_rect,
        width,
        height,
        ascent: resolved_ascent,
        horizontal_margin: effective_margin.horizontal,
        vertical_margin: effective_margin.vertical,
        opaque_background,
        presentation,
        shown: ImageSpecRoot::of_displayed_image(image).map(|spec| {
            neomacs_display_protocol::ShownImage {
                spec: DisplayedObjectRef::new(spec),
                width: full_width,
                height: full_height,
            }
        }),
    }))
}

fn resolve_parsed_video_display_property(
    spec: crate::display_spec::DisplayVideoLayout,
    params: DisplayMediaResolveParams<'_>,
) -> Option<DisplayMediaReplacement> {
    let video_id = match &spec.reference {
        DisplayVideoReference::Session(id) => *id,
        DisplayVideoReference::Resolve(request) => {
            params
                .display_host
                .request_video(request.clone())
                .ok()
                .flatten()?
                .video_id
        }
    };
    Some(DisplayMediaReplacement::video(DisplayVideoItem {
        fit_window: spec.fit_window,
        video_id,
        width: spec.width.max(1.0),
        height: spec.height.max(1.0),
        opacity: spec.opacity,
    }))
}

fn resolve_parsed_webkit_display_property(
    spec: crate::display_spec::DisplayWebKitLayout,
    params: DisplayMediaResolveParams<'_>,
) -> Option<DisplayMediaReplacement> {
    let resolved = params
        .display_host
        .request_webkit(spec.request.clone())
        .ok()
        .flatten()?;
    Some(DisplayMediaReplacement::xwidget(DisplayXwidgetItem {
        xwidget_id: neomacs_display_protocol::XwidgetId::new(display_media_id(
            resolved.webview_id.get(),
        ) as u32),
        webview_id: resolved.webview_id,
        width: spec.width.max(1.0),
        height: spec.height.max(1.0),
    }))
}

/// Declarative `(surface :shader …)` spec: resolve through the display host,
/// which memoizes request content into a surface id (the video pattern). The
/// `:id` form never reaches here (classify resolves it directly).
///
/// `:channel0` accepts a surface id, an `(image …)` spec (resolved through
/// the nonblocking image catalog), or a `(video …)` spec (resolved through
/// the video host, `:autoplay` defaulting to t — a never-playing channel
/// samples black forever). The resolved `(kind, id)` becomes part of the
/// memo key.
fn resolve_parsed_surface_display_property(
    mut spec: crate::display_spec::DisplaySurfaceSourceLayout,
    params: DisplayMediaResolveParams<'_>,
) -> Option<DisplayMediaReplacement> {
    if let Some(channel_value) = spec.channel0_value {
        // A named-but-unresolvable channel keeps the surface unresolved
        // (blank) rather than silently rendering with a black channel.
        spec.request.channel0 = Some(resolve_surface_channel(&channel_value, params.clone())?);
    }
    let resolved = params
        .display_host
        .request_surface(spec.request.clone())
        .ok()
        .flatten()?;
    Some(DisplayMediaReplacement::surface(DisplaySurfaceItem {
        surface_id: display_media_id(resolved.surface_id),
        width: spec.width.max(1.0),
        height: spec.height.max(1.0),
    }))
}

fn resolve_surface_channel(
    value: &Value,
    params: DisplayMediaResolveParams<'_>,
) -> Option<(SurfaceChannelKind, u32)> {
    if let Some(id) = value
        .as_surface_handle()
        .or_else(|| value.as_int().filter(|id| *id >= 0).map(|id| id as u32))
    {
        return Some((SurfaceChannelKind::Surface, id));
    }
    if !value.is_cons() {
        return None;
    }
    enum ParsedSurfaceChannel {
        Image(crate::display_spec::DisplayImageLayout),
        Video(DisplayVideoReference),
    }
    let parsed = crate::cursor_source_dependencies::observe_heap_projection(*value, || {
        if DisplaySpecHead::Image.is_head_of(value) {
            parse_display_image_layout_with_colors(
                value,
                params.default_fg,
                params.default_bg,
                params.frame_foreground,
                params.frame_background,
                params.platform_colors,
            )
            .map(ParsedSurfaceChannel::Image)
        } else if DisplaySpecHead::Video.is_head_of(value) {
            let items = list_to_vec(value)?;
            parse_video_display_reference(&items, true).map(ParsedSurfaceChannel::Video)
        } else {
            None
        }
    })?;
    match parsed {
        ParsedSurfaceChannel::Image(spec) => {
            let font = image_font_or_diagnose(
                params
                    .font
                    .clone()
                    .ok_or(crate::font::metrics::ImageFontUnavailable::NoOpenedFont),
            )?;
            let request = spec.into_resolve_request(
                params.image_scale_environment,
                params.image_dimension_environment,
                font,
            );
            let lookup = params
                .display_host
                .image_catalog()?
                .lookup(request, params.image_scale_environment.size_limit());
            Some((
                SurfaceChannelKind::Image,
                lookup.placement().image_id().get(),
            ))
        }
        ParsedSurfaceChannel::Video(reference) => {
            let video_id = match reference {
                DisplayVideoReference::Session(id) => id,
                DisplayVideoReference::Resolve(request) => {
                    params
                        .display_host
                        .request_video(request)
                        .ok()
                        .flatten()?
                        .video_id
                }
            };
            Some((SurfaceChannelKind::Video, video_id.get()))
        }
    }
}

fn display_media_id(id: u32) -> i32 {
    id.min(i32::MAX as u32) as i32
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_display_property_media(
    display_prop: &Value,
    display_host: Option<&dyn DisplayHost>,
    resolved_face: &ResolvedFace,
    font: Option<ImageFaceFont>,
    fallback_metrics: DisplayRowFallbackMetrics,
    image_scale_environment: ImageScaleEnvironment,
    image_slice: Option<DisplayImageSliceSpec>,
    frame_foreground: u32,
    frame_background: u32,
    platform_colors: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    pending_sync_images: Option<&crate::types::PendingSyncImageQueue>,
) -> Option<DisplayMediaReplacement> {
    let face_metrics = display_media_face_metrics(resolved_face, fallback_metrics);
    let font_size = if resolved_face.font_size.is_finite() && resolved_face.font_size > 0.0 {
        resolved_face.font_size
    } else {
        face_metrics.row_height()
    };
    let media = resolve_display_media_property(
        display_prop,
        DisplayMediaResolveParams {
            display_host: display_host?,
            default_fg: resolved_face.fg,
            default_bg: resolved_face.bg,
            frame_foreground,
            frame_background,
            platform_colors,
            fallback_metrics: face_metrics,
            image_scale_environment,
            font,
            image_dimension_environment: DisplayImageDimensionEnvironment::new(
                font_size,
                face_metrics.row_height(),
                face_metrics.char_width(),
            ),
            image_slice,
            pending_sync_images,
        },
    )?;
    if resolved_face.box_type == 0 {
        return Some(media);
    }
    let unit =
        neomacs_display_protocol::GnuPixelUnit::on_host(image_scale_environment.device_scale());
    Some(media.with_box_lines(resolved_face.box_line_width.logical_geometry(unit)))
}

fn display_media_face_metrics(
    resolved_face: &ResolvedFace,
    fallback: DisplayRowFallbackMetrics,
) -> DisplayRowFallbackMetrics {
    let char_width = if resolved_face.measured_char_width_px().is_finite()
        && resolved_face.measured_char_width_px() > 0.0
    {
        resolved_face.measured_char_width_px()
    } else {
        fallback.char_width()
    };
    let row_height =
        if resolved_face.font_line_height.is_finite() && resolved_face.font_line_height > 0.0 {
            resolved_face.font_line_height
        } else {
            fallback.row_height()
        };
    let ascent = if resolved_face.font_ascent.is_finite() && resolved_face.font_ascent > 0.0 {
        resolved_face.font_ascent
    } else {
        fallback.ascent()
    }
    .min(row_height);
    DisplayRowFallbackMetrics::from_default_face_extents(char_width, row_height, ascent)
}

pub(crate) fn same_resolved_face(lhs: &ResolvedFace, rhs: &ResolvedFace) -> bool {
    lhs.tty_space_identity == rhs.tty_space_identity
        && lhs.fg == rhs.fg
        && lhs.bg == rhs.bg
        && lhs.font_family == rhs.font_family
        && lhs.font_foundry == rhs.font_foundry
        && lhs.font_fontset == rhs.font_fontset
        && lhs.preferred_charset == rhs.preferred_charset
        && lhs.font_weight == rhs.font_weight
        && lhs.font_slant == rhs.font_slant
        && lhs.font_width == rhs.font_width
        && (lhs.font_size - rhs.font_size).abs() <= f32::EPSILON
        && lhs.underline_style == rhs.underline_style
        && lhs.underline_color == rhs.underline_color
        && lhs.strike_through == rhs.strike_through
        && lhs.strike_through_color == rhs.strike_through_color
        && lhs.overline == rhs.overline
        && lhs.overline_color == rhs.overline_color
        && lhs.box_type == rhs.box_type
        && lhs.box_color == rhs.box_color
        && lhs.box_line_width == rhs.box_line_width
        && lhs.extend == rhs.extend
        && lhs.terminal_inverse_video == rhs.terminal_inverse_video
        // Identical paint can hide different original attributes. Later face
        // merges must not lose those attributes through face-id reuse.
        && lhs.has_same_color_source(rhs)
        // A face that differs from the base ONLY in its realized `:stipple`
        // bitmap (e.g. `indent-bars` faces, which inherit the default colors and
        // add just a stipple) must NOT be collapsed onto the base id — doing so
        // dropped the stipple, so indentation whitespace resolved to the plain
        // default face and no bars were drawn (issue #174).
        && lhs.stipple == rhs.stipple
}

#[cfg(test)]
#[path = "display_source_resolver/tests/display_source_resolver_test.rs"]
mod tests;
