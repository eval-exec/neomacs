//! Evaluator-owned buffer capture for the canonical layout walk.
//!
//! Keeps captured fields private and exposes them through `LayoutBufferView`.
//! Worker input types must not depend on this module or retain its Lisp values.

use super::{
    LayoutBufferView, LayoutVar, SNAPSHOTS_BUILT, effective_buffer_value, layout_var_info,
};
use neovm_core::buffer::{
    Buffer, BufferTextSnapshot, CharPos0, CharRange, EmacsByteLen, EmacsBytePos, EmacsByteRange,
    overlay::{LiveOverlayView, OverlayRead, OverlaySnapshot},
    text_props::PropertyNamePresence,
};
use neovm_core::emacs_core::eval::VariableView;
use neovm_core::emacs_core::owned_roots::{OwnedRootRetainer, OwnedRoots, OwnedTextPropertyRoots};
use neovm_core::emacs_core::plist::plist_get;
use neovm_core::emacs_core::symbol::Obarray;
use neovm_core::emacs_core::{SymId, Value};
use neovm_core::tagged::SymbolMode;
use rustc_hash::FxHashMap;
use std::sync::OnceLock;

#[cfg(test)]
#[path = "tests/snapshot_overlay_roots_test.rs"]
mod snapshot_overlay_roots_test;

#[cfg(test)]
#[path = "tests/snapshot_vars_category_roots_test.rs"]
mod snapshot_vars_category_roots_test;

#[cfg(test)]
#[path = "tests/live_overlay_view_test.rs"]
mod live_overlay_view_test;

/// `NEOMACS_LAYOUT_OVERLAY_SOURCE`: selects how layout reads overlays.
///
/// | Value | Behavior |
/// | --- | --- |
/// | `live` (default / unset) | Read the buffer's live `OverlayIndex` under a generation stamp (`LiveOverlayView`), with zero overlay copies or root leases; falls back to whole-buffer `Captured` after a second `Stale` in one attempt. |
/// | `captured` | Explicit fallback knob: copy overlays into a captured `OverlaySnapshot` with native root lease. |
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlaySourceMode {
    Captured,
    Live,
}

fn parse_overlay_source_mode(value: Option<&std::ffi::OsStr>) -> OverlaySourceMode {
    match value.and_then(|v| v.to_str()) {
        Some(raw) if raw.eq_ignore_ascii_case("captured") => OverlaySourceMode::Captured,
        _ => OverlaySourceMode::Live,
    }
}

pub(crate) fn overlay_source_mode() -> OverlaySourceMode {
    static MODE: OnceLock<OverlaySourceMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        parse_overlay_source_mode(std::env::var_os("NEOMACS_LAYOUT_OVERLAY_SOURCE").as_deref())
    })
}

#[derive(Clone)]
enum SnapshotOverlays {
    Captured(OverlaySnapshot),
    Live(LiveOverlayView),
}

/// Coverage of [`LayoutBufferSnapshot::category_symbol_plists`].
///
/// Kept distinct from `overlay_view_span`: under [`OverlaySourceMode::Live`],
/// the live overlay index itself covers the entire buffer while category-plist
/// capture stays bounded to the window's expected span (`O(log N + K_visible)`
/// instead of scanning every overlay in the buffer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CategoryCaptureCoverage {
    /// Whole-buffer capture (or buffer text and overlays carry no category or
    /// string-bearing display properties at all).
    Complete,
    /// Category plists were captured only for a bounded window span; looking up
    /// a bare category symbol absent from `category_symbol_plists` sets
    /// `category_capture_missed` so the attempt retries with full coverage.
    Bounded,
}

/// How [`capture_layout_category_symbol_plists_from_overlays`] enumerates
/// overlays for category discovery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OverlayCategoryScanScope {
    /// Enumerate every overlay present in `overlays` (used for whole-buffer
    /// capture and for already-bounded `Captured` overlay snapshots).
    AllInView,
    /// Query only overlays overlapping the bounded Emacs byte range via the
    /// index's B+ tree (`O(log N + K_visible)`).
    BoundedByteRange(EmacsByteRange),
}

/// Immutable view for a walk on the evaluator thread.
///
/// Captured properties and composition rules still contain live Lisp values.
/// This is not an owned worker job; resolving those values belongs here before
/// any future row-layout job crosses to another thread.
#[derive(Clone)]
pub(crate) struct LayoutBufferSnapshot {
    display_target: crate::display_property::DisplayPropertyTarget,
    /// `(when FORM . SPEC)` results for the window walk this snapshot serves.
    display_when: crate::display_when::DisplayWhenConditions,
    text_snapshot: BufferTextSnapshot,
    // Registration is constant time; detached table operands are traced at GC.
    _text_property_roots: Option<OwnedTextPropertyRoots>,
    accessible_start_emacs_byte: EmacsBytePos,
    accessible_end_emacs_byte: EmacsBytePos,
    accessible_end_char: CharPos0,
    /// GNU `long_line_optimizations_p` at capture (`src/xdisp.c:20646`).
    long_line_optimizations: bool,
    overlays: SnapshotOverlays,
    // Clones retain this native lease independently of the buffer cache.
    // Test-only pure captures may omit it; the production constructor requires it.
    _overlay_roots: Option<OwnedRoots>,
    // The exact variable values, category plists, and composition tables held
    // by this view, registered before it can reach a Lisp callback.
    _captured_roots: Option<OwnedRoots>,
    // Answers attach after capture, so they need a separate registration point.
    root_retainer: Option<OwnedRootRetainer>,
    _display_when_roots: Option<OwnedRoots>,
    window_display_table: Option<Value>,
    _window_display_table_root: Option<OwnedRoots>,
    /// Character span of the window-range overlay view. `None` is a
    /// whole-buffer view. A walk that consumes at or past the end must be
    /// retried with the whole buffer, so a range view can never commit a
    /// subset answer. The category text scan is bounded by the same span.
    overlay_view_span: Option<(CharPos0, CharPos0)>,
    /// Symbol plists for the category symbols actually referenced by this
    /// buffer's text and overlays. Capturing this sparse set keeps layout
    /// immutable without cloning the evaluator's complete obarray.
    category_symbol_plists: FxHashMap<SymId, Value>,
    /// Whether `category_symbol_plists` covers the whole buffer or only a
    /// bounded window span.
    category_capture_coverage: CategoryCaptureCoverage,
    /// Set when a walk under [`CategoryCaptureCoverage::Bounded`] looked up a
    /// bare category symbol that was absent from `category_symbol_plists`.
    category_capture_missed: std::cell::Cell<bool>,
    /// Every [`LayoutVar`] resolved once at snapshot construction, indexed by
    /// variant. GNU redisplay reads display variables as one memory load
    /// (BVAR fields, or V-globals the buffer-local machinery keeps swapped
    /// in: xdisp.c:3424, xfaces.c:5188); resolving per QUERY instead walked
    /// the buffer's local-var alist every time and measured 3.15% of GUI
    /// typing even with pre-interned symbols.
    vars: [Option<Value>; <LayoutVar as strum::EnumCount>::COUNT],
    /// Non-overlapping ranges compiled from Lisp's live
    /// `composition-function-table`, in ascending buffer-character order.
    automatic_composition_spans: Vec<CharRange>,
    /// Upper charpos bound of the bounded automatic-composition capture when
    /// `auto-composition-mode` was active (`None` when disabled or whole-buffer).
    automatic_composition_capture_end: Option<CharPos0>,
    /// GNU `composition_gstring_width` for the automatic composition that
    /// starts at each key (character position), resolved on the evaluator
    /// thread before the walk.  Plain pixels, so a prepared row job can
    /// carry them across threads.
    automatic_composition_advances: FxHashMap<usize, f32>,
    /// Per-span resolution outcomes (including rejections) produced by
    /// `resolve_automatic_composition_advances` so the retained window cache
    /// remembers rejected candidates without re-entering Lisp on unchanged
    /// frames.
    automatic_composition_resolutions: FxHashMap<(usize, usize), AutomaticCompositionResolution>,
    string_composition_rules: Option<neovm_core::emacs_core::composite::AutomaticCompositionRules>,
}

/// Controls whether a [`LayoutBufferSnapshot`] captures full body-walk
/// metadata or the minimal subset needed by [`crate::incremental_layout::CursorOnlyReplay`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SnapshotCaptureMode {
    Full,
    CursorOnlyReplay { window_start: CharPos0 },
}

impl LayoutBufferSnapshot {
    #[cfg(test)]
    pub fn from_buffer(buffer: &Buffer) -> Self {
        Self::capture_buffer(buffer, None, None, None, None, overlay_source_mode())
    }

    // Resolve layout variables once, with the caller's global defaults already
    // available. Window snapshots must not build and then replace a complete
    // buffer-local-only variable table on every layout attempt.
    fn capture_buffer(
        buffer: &Buffer,
        variables: Option<VariableView<'_>>,
        _visible: Option<(usize, usize)>,
        overlay_span: Option<(usize, usize)>,
        root_retainer: Option<&OwnedRootRetainer>,
        overlay_source: OverlaySourceMode,
    ) -> Self {
        let use_live = overlay_source == OverlaySourceMode::Live;
        let (overlays, overlay_view_span, overlay_roots) = if use_live {
            // Live view reads the buffer's generation-stamped Arc core directly:
            // whole-buffer coverage, zero copies, zero view entries, zero roots.
            (
                SnapshotOverlays::Live(buffer.overlays().live_view()),
                None,
                None,
            )
        } else {
            // `overlay_span` is the character span the walk consumed last time
            // (plus margin), so the view covers what this walk can consume. A
            // caller with no previous end keeps the whole-buffer view; the walk
            // retries with that view if it consumes past a range view.
            let (captured, span) = match overlay_span {
                Some((first, end)) => {
                    let total = buffer.total_char_end_pos().get();
                    let end = end.min(total);
                    if first == 0 && end >= total {
                        // A requested span covering the entire buffer needs no
                        // range-view rebuild and can reuse the cached
                        // whole-buffer snapshot directly.
                        (buffer.overlays().snapshot(), None)
                    } else {
                        let view = buffer.overlay_snapshot_in_char_span(first, end);
                        // A span that reaches the buffer end has nothing beyond
                        // it: do not arm the exhaustion retry for it.
                        let span = (end < total)
                            .then_some((CharPos0::new(first.min(end)), CharPos0::new(end)));
                        (view, span)
                    }
                }
                None => (buffer.overlays().snapshot(), None),
            };
            // Capture runs on this buffer's evaluator with no callback or GC
            // between copying the overlays and registering their native lease.
            // Tracing an overlay header also traces its copied plist spine.
            let roots = root_retainer.map(|retainer| {
                let dumped = captured.dump_overlays();
                neovm_core::buffer::overlay::note_overlay_roots_retained(dumped.len());
                retainer
                    .retain(dumped)
                    .expect("layout capture requires its live evaluator root registry")
            });
            (SnapshotOverlays::Captured(captured), span, roots)
        };
        let text_snapshot = buffer.text_snapshot();
        let text_property_roots = root_retainer.map(|retainer| {
            retainer
                .retain_text_properties(text_snapshot.text_property_roots())
                .expect("layout capture requires its live evaluator root registry")
        });
        Self {
            display_when: crate::display_when::DisplayWhenConditions::structural(),
            display_target: crate::display_property::DisplayPropertyTarget::Graphical,
            text_snapshot,
            _text_property_roots: text_property_roots,
            accessible_start_emacs_byte: buffer.point_min_emacs_byte_pos(),
            accessible_end_emacs_byte: buffer.point_max_emacs_byte_pos(),
            accessible_end_char: buffer.point_max_char_pos(),
            long_line_optimizations: buffer.long_line_optimizations_p(),
            vars: resolve_layout_vars(buffer, variables),
            overlays,
            _overlay_roots: overlay_roots,
            _captured_roots: None,
            root_retainer: root_retainer.cloned(),
            _display_when_roots: None,
            window_display_table: None,
            _window_display_table_root: None,
            overlay_view_span,
            category_symbol_plists: FxHashMap::default(),
            category_capture_coverage: CategoryCaptureCoverage::Complete,
            category_capture_missed: std::cell::Cell::new(false),
            automatic_composition_spans: Vec::new(),
            automatic_composition_capture_end: None,
            automatic_composition_advances: FxHashMap::default(),
            automatic_composition_resolutions: FxHashMap::default(),
            string_composition_rules: None,
        }
    }

    #[cfg(test)]
    pub fn from_buffer_with_obarray(buffer: &Buffer, vars: VariableView<'_>) -> Self {
        Self::from_buffer_for_window(
            buffer,
            vars,
            None,
            crate::display_property::DisplayPropertyTarget::Graphical,
        )
    }

    /// Snapshot a buffer for one window.
    ///
    /// `visible` bounds the automatic-composition scan to what that window
    /// could possibly display, as `(first_char, char_budget)`. `None` keeps
    /// the whole-buffer scan, which is what a caller with no window in hand
    /// (a test, a display query) must use.
    #[cfg(test)]
    pub fn from_buffer_for_window(
        buffer: &Buffer,
        vars: VariableView<'_>,
        visible: Option<(usize, usize)>,
        target: crate::display_property::DisplayPropertyTarget,
    ) -> Self {
        Self::capture_window_with_symbols(
            buffer,
            vars,
            visible,
            visible,
            target,
            SymbolMode::Bare,
            None,
            overlay_source_mode(),
            SnapshotCaptureMode::Full,
        )
    }

    /// Capture the evaluator's symbol policy before the buffer walk starts.
    ///
    /// `overlay_span` is the character span `(first, end)` the previous walk
    /// of this window consumed, or `None` for a whole-buffer overlay view.
    #[cfg(test)]
    pub fn from_buffer_for_window_with_symbols(
        buffer: &Buffer,
        vars: VariableView<'_>,
        visible: Option<(usize, usize)>,
        overlay_span: Option<(usize, usize)>,
        target: crate::display_property::DisplayPropertyTarget,
        symbol_mode: SymbolMode,
        root_retainer: &OwnedRootRetainer,
    ) -> Self {
        Self::capture_window_with_symbols(
            buffer,
            vars,
            visible,
            overlay_span,
            target,
            symbol_mode,
            Some(root_retainer),
            overlay_source_mode(),
            SnapshotCaptureMode::Full,
        )
    }

    /// Capture for a window using an explicit [`OverlaySourceMode`] (for
    /// bounded captured fallback after repeated live-view staleness, or tests
    /// exercising both modes without process/thread-local state).
    pub fn from_buffer_for_window_with_symbols_and_source(
        buffer: &Buffer,
        vars: VariableView<'_>,
        visible: Option<(usize, usize)>,
        overlay_span: Option<(usize, usize)>,
        target: crate::display_property::DisplayPropertyTarget,
        symbol_mode: SymbolMode,
        root_retainer: &OwnedRootRetainer,
        overlay_source: OverlaySourceMode,
    ) -> Self {
        Self::capture_window_with_symbols(
            buffer,
            vars,
            visible,
            overlay_span,
            target,
            symbol_mode,
            Some(root_retainer),
            overlay_source,
            SnapshotCaptureMode::Full,
        )
    }

    /// Minimal capture for a [`crate::incremental_layout::CursorOnlyReplay`]
    /// attempt. The replay installs retained body rows verbatim without walking
    /// buffer text, so category-plist scanning, automatic-composition span
    /// extraction, and string-composition rule cloning are skipped. If the
    /// replay later mispredicts, the engine retries with
    /// [`Self::from_buffer_for_window_with_symbols_and_source`].
    pub fn for_cursor_only_replay(
        buffer: &Buffer,
        vars: VariableView<'_>,
        window_start: CharPos0,
        target: crate::display_property::DisplayPropertyTarget,
        symbol_mode: SymbolMode,
        root_retainer: &OwnedRootRetainer,
        overlay_source: OverlaySourceMode,
    ) -> Self {
        Self::capture_window_with_symbols(
            buffer,
            vars,
            None,
            None,
            target,
            symbol_mode,
            Some(root_retainer),
            overlay_source,
            SnapshotCaptureMode::CursorOnlyReplay { window_start },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_window_with_symbols(
        buffer: &Buffer,
        vars: VariableView<'_>,
        visible: Option<(usize, usize)>,
        overlay_span: Option<(usize, usize)>,
        target: crate::display_property::DisplayPropertyTarget,
        symbol_mode: SymbolMode,
        root_retainer: Option<&OwnedRootRetainer>,
        overlay_source: OverlaySourceMode,
        capture_mode: SnapshotCaptureMode,
    ) -> Self {
        let obarray = vars.obarray();
        let mut snapshot = Self::capture_buffer(
            buffer,
            Some(vars),
            visible,
            overlay_span,
            root_retainer,
            overlay_source,
        );
        snapshot.display_target = target;
        match capture_mode {
            SnapshotCaptureMode::Full => {
                let char_property_alias_alist =
                    snapshot.layout_buffer_local_value(LayoutVar::CharPropertyAliasAlist);
                let default_text_properties =
                    snapshot.layout_buffer_local_value(LayoutVar::DefaultTextProperties);
                let (plists, coverage) = match &snapshot.overlays {
                    SnapshotOverlays::Captured(overlays) => {
                        capture_layout_category_symbol_plists_from_overlays(
                            buffer,
                            &**overlays,
                            obarray,
                            snapshot.overlay_view_span,
                            OverlayCategoryScanScope::AllInView,
                            char_property_alias_alist,
                            default_text_properties,
                        )
                    }
                    SnapshotOverlays::Live(live) => {
                        // Even though `LiveOverlayView` itself covers the whole
                        // buffer (`snapshot.overlay_view_span == None`), bound
                        // category capture to the caller's window `overlay_span`
                        // so we scan `O(log N + K_visible)` overlays instead of
                        // every overlay in the buffer.
                        let category_span = match overlay_span {
                            Some((first, end)) => {
                                let total = buffer.total_char_end_pos().get();
                                let end = end.min(total);
                                if first == 0 && end >= total {
                                    None
                                } else {
                                    Some((CharPos0::new(first.min(end)), CharPos0::new(end)))
                                }
                            }
                            None => None,
                        };
                        let scan_scope = match category_span {
                            Some((start_char, end_char)) => {
                                let start_byte =
                                    buffer.layout_char_pos_to_emacs_byte_pos(start_char);
                                let end_byte = buffer.layout_char_pos_to_emacs_byte_pos(end_char);
                                OverlayCategoryScanScope::BoundedByteRange(EmacsByteRange::new(
                                    start_byte, end_byte,
                                ))
                            }
                            None => OverlayCategoryScanScope::AllInView,
                        };
                        capture_layout_category_symbol_plists_from_overlays(
                            buffer,
                            live,
                            obarray,
                            category_span,
                            scan_scope,
                            char_property_alias_alist,
                            default_text_properties,
                        )
                    }
                };
                snapshot.category_symbol_plists = plists;
                snapshot.category_capture_coverage = coverage;
                let composition_table = active_composition_table(
                    snapshot.vars[LayoutVar::AutoCompositionMode as usize],
                    snapshot.vars[LayoutVar::AutoCompositionFunction as usize],
                    buffer,
                    vars,
                    symbol_mode,
                );
                let (spans, capture_end) = match composition_table {
                    Some(table) if buffer.get_multibyte() => {
                        capture_automatic_composition_spans_with_table(
                            buffer,
                            table,
                            visible,
                            symbol_mode,
                        )
                    }
                    _ => (Vec::new(), None),
                };
                snapshot.automatic_composition_spans = spans;
                snapshot.automatic_composition_capture_end = capture_end;
                snapshot.string_composition_rules = composition_table.and_then(|table| {
                    neovm_core::emacs_core::composite::AutomaticCompositionRules::new_with_symbols(
                        buffer,
                        table,
                        symbol_mode,
                    )
                });
            }
            SnapshotCaptureMode::CursorOnlyReplay { window_start } => {
                // `shorter_face_line_at_window_start` probes the face (including
                // category-inherited faces) at `window_start` to size the body
                // matrix before installing retained or prepared rows. Capture
                // only the O(1) category plists at that single position rather
                // than scanning text-property runs or the full overlay list.
                let start_byte = snapshot.layout_char_pos_to_emacs_byte_pos(window_start);
                snapshot.category_symbol_plists = match &snapshot.overlays {
                    SnapshotOverlays::Captured(overlays) => {
                        capture_layout_category_symbol_plists_at_position(
                            buffer,
                            &**overlays,
                            obarray,
                            window_start,
                            start_byte,
                        )
                    }
                    SnapshotOverlays::Live(live) => {
                        capture_layout_category_symbol_plists_at_position(
                            buffer,
                            live,
                            obarray,
                            window_start,
                            start_byte,
                        )
                    }
                };
                snapshot.category_capture_coverage = CategoryCaptureCoverage::Bounded;
            }
        }
        // Capture helpers above do not call Lisp or collect. Register the
        // captured versions now, before fontification can replace the live
        // sources. A cloned snapshot shares these roots until its final drop.
        snapshot._captured_roots = root_retainer.map(|retainer| {
            retainer
                .retain(
                    snapshot
                        .vars
                        .iter()
                        .flatten()
                        .copied()
                        .chain(snapshot.category_symbol_plists.values().copied())
                        .chain(
                            snapshot
                                .string_composition_rules
                                .iter()
                                .flat_map(|rules| rules.gc_roots()),
                        ),
                )
                .expect("layout capture requires its live evaluator root registry")
        });
        SNAPSHOTS_BUILT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        snapshot
    }

    /// Look up a captured category symbol's plist, marking
    /// `category_capture_missed` if a bare category symbol is absent under
    /// [`CategoryCaptureCoverage::Bounded`].
    #[inline]
    fn lookup_category_symbol_plist(&self, category: Value) -> Option<Value> {
        let category_id = category.as_bare_symbol_id()?;
        if let Some(&plist) = self.category_symbol_plists.get(&category_id) {
            Some(plist)
        } else {
            if self.category_capture_coverage == CategoryCaptureCoverage::Bounded {
                self.category_capture_missed.set(true);
            }
            None
        }
    }

    /// Consume this snapshot, releasing its `BufferTextSnapshot`,
    /// text-property root lease, overlays, and captured layout metadata while
    /// preserving only the `(when FORM . SPEC)` state and its GC roots for
    /// post-walk settlement.
    pub(crate) fn into_post_walk_display_when(self) -> PostWalkDisplayWhen {
        let visit_roots = if self.display_when.has_recorded_visits() {
            self.root_retainer.as_ref().map(|retainer| {
                retainer
                    .retain(self.display_when.recorded_visit_gc_roots())
                    .expect("post-walk display-when visits require live evaluator root registry")
            })
        } else {
            None
        };
        PostWalkDisplayWhen {
            conditions: self.display_when,
            _roots: self._display_when_roots,
            _visit_roots: visit_roots,
        }
    }

    /// Attach the `(when FORM . SPEC)` results evaluated for this walk.
    /// The walk's `when` conditions, borrowed (the trait accessor clones).
    #[cfg(test)]
    pub(crate) fn display_when_conditions(&self) -> &crate::display_when::DisplayWhenConditions {
        &self.display_when
    }

    pub fn with_display_when(
        mut self,
        display_when: crate::display_when::DisplayWhenConditions,
    ) -> Self {
        // Initial false answers retain FORM/object identity just like true
        // answers. Register before a later fontifier can detach their sources.
        self._display_when_roots = self.root_retainer.as_ref().map(|retainer| {
            retainer
                .retain(display_when.gc_roots())
                .expect("layout answers require their live evaluator root registry")
        });
        self.display_when = display_when;
        self
    }

    pub fn with_window_display_table(mut self, table: Value) -> Self {
        if table.is_nil() {
            self.window_display_table = None;
            self._window_display_table_root = None;
        } else {
            self._window_display_table_root = self.root_retainer.as_ref().map(|retainer| {
                retainer
                    .retain(std::iter::once(table))
                    .expect("layout window-display-table requires its live evaluator root registry")
            });
            self.window_display_table = Some(table);
        }
        self
    }
}

/// Post-walk `(when FORM . SPEC)` settlement state extracted by consuming a
/// [`LayoutBufferSnapshot`].
///
/// Consuming the snapshot releases its [`BufferTextSnapshot`] (`Rc<TextBackend>`
/// and `Rc<TextPropertyTable>`) and [`OwnedTextPropertyRoots`] lease before
/// post-walk fontification (`RowsFontificationDemand::ensure`) mutates the
/// buffer, so `Rc::make_mut` mutates in place with zero copy-on-write clones
/// while retaining the GC root leases needed for post-walk `display (when ...)`
/// settlement.
pub(crate) struct PostWalkDisplayWhen {
    conditions: crate::display_when::DisplayWhenConditions,
    _roots: Option<OwnedRoots>,
    _visit_roots: Option<OwnedRoots>,
}

impl PostWalkDisplayWhen {
    #[inline]
    pub(crate) fn conditions(&self) -> &crate::display_when::DisplayWhenConditions {
        &self.conditions
    }
}

fn capture_automatic_composition_spans_with_table(
    buffer: &Buffer,
    table: Value,
    visible: Option<(usize, usize)>,
    symbol_mode: SymbolMode,
) -> (Vec<CharRange>, Option<CharPos0>) {
    // Both paths report ABSOLUTE char positions, so nothing is added here.
    // The bounded one is memoized only in its whole-buffer form: a memo keyed
    // on the buffer alone cannot answer a question that moves with the window.
    let (spans, capture_end) = match visible {
        Some((first_char, budget)) => (
            buffer.automatic_composition_spans_visible_with_symbols(
                table,
                first_char,
                budget,
                symbol_mode,
            ),
            Some(CharPos0::new(first_char.saturating_add(budget))),
        ),
        None => (
            buffer.automatic_composition_spans_with_symbols(table, symbol_mode),
            None,
        ),
    };
    let ranges = spans
        .iter()
        .map(|span| CharRange::new(CharPos0::new(span.start()), CharPos0::new(span.end())))
        .collect();
    (ranges, capture_end)
}

pub(super) fn capture_automatic_composition_spans(
    buffer: &Buffer,
    variables: VariableView<'_>,
    vars: &[Option<Value>; <LayoutVar as strum::EnumCount>::COUNT],
    visible: Option<(usize, usize)>,
    symbol_mode: SymbolMode,
) -> (Vec<CharRange>, Option<CharPos0>) {
    if !buffer.get_multibyte() {
        return (Vec::new(), None);
    }
    let Some(table) = active_composition_table(
        vars[LayoutVar::AutoCompositionMode as usize],
        vars[LayoutVar::AutoCompositionFunction as usize],
        buffer,
        variables,
        symbol_mode,
    ) else {
        return (Vec::new(), None);
    };
    capture_automatic_composition_spans_with_table(buffer, table, visible, symbol_mode)
}

/// Resolve the same automatic composer as buffer redisplay, but leave the
/// multibyte gate to the string object, as GNU composition_compute_stop_pos
/// does. The caller keeps the live Lisp tables rooted during redisplay.
pub(super) fn capture_string_composition_rules(
    buffer: &Buffer,
    vars: VariableView<'_>,
    symbol_mode: SymbolMode,
) -> Option<neovm_core::emacs_core::composite::AutomaticCompositionRules> {
    let value = |var| effective_buffer_value(buffer, vars, var);
    let table = active_composition_table(
        value(LayoutVar::AutoCompositionMode),
        value(LayoutVar::AutoCompositionFunction),
        buffer,
        vars,
        symbol_mode,
    )?;
    neovm_core::emacs_core::composite::AutomaticCompositionRules::new_with_symbols(
        buffer,
        table,
        symbol_mode,
    )
}

/// Whether automatic composition is eligible to run in a buffer given its
/// effective `auto-composition-mode` and `auto-composition-function` values.
///
/// Mirrors GNU `inhibit_auto_composition` + `autocmp_chars`
/// (`src/composite.c:979, 1008-1022, 1089-1107`): any non-nil
/// `auto-composition-function` (default `auto-compose-chars`, wrapper symbol,
/// advised function, or closure) participates when `auto-composition-mode` is
/// non-nil.
/// Outcome of evaluating one candidate automatic-composition span via
/// `auto-composition-function` on the evaluator thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum AutomaticCompositionResolution {
    /// Composer accepted the span and yielded a pixel advance.
    Accepted(f32),
    /// Composer accepted the span, but the resulting gstring had no
    /// pre-measurable pixel advance.
    AcceptedWithoutAdvance,
    /// Composer rejected the candidate (returned `nil`). The span is pruned
    /// from `automatic_composition_spans` before the row walk so characters
    /// inside the candidate range keep their individual faces.
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoCompositionPolicy {
    Disabled,
    Active,
}

impl AutoCompositionPolicy {
    pub(crate) fn from_vars(mode: Option<Value>, function: Option<Value>) -> Self {
        if mode.is_some_and(|value| !value.is_nil())
            && function.is_some_and(|value| !value.is_nil())
        {
            Self::Active
        } else {
            Self::Disabled
        }
    }
}

pub(super) fn active_composition_table(
    mode: Option<Value>,
    function: Option<Value>,
    buffer: &Buffer,
    vars: VariableView<'_>,
    _symbol_mode: SymbolMode,
) -> Option<Value> {
    if AutoCompositionPolicy::from_vars(mode, function) != AutoCompositionPolicy::Active {
        return None;
    }
    // GNU composite.c reads Vcomposition_function_table (1105-1189) while
    // computing compositions for the buffer being redisplayed, so the
    // buffer-local binding (set by ligature/auto-composition setups) applies
    // to that buffer only; the old `vars.value` read answered the default
    // cell for every buffer.
    vars.value_in_buffer(
        Some(buffer),
        crate::fixed_symbols::COMPOSITION_FUNCTION_TABLE.id(),
    )
}

#[cfg(test)]
fn capture_layout_category_symbol_plists(
    buffer: &Buffer,
    obarray: &Obarray,
) -> FxHashMap<SymId, Value> {
    capture_layout_category_symbol_plists_from_overlays(
        buffer,
        buffer.overlays(),
        obarray,
        None,
        OverlayCategoryScanScope::AllInView,
        None,
        None,
    )
    .0
}

#[cfg(test)]
pub(crate) static CATEGORY_PLIST_SCANS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

const MAX_STRING_CATEGORY_CAPTURE_DEPTH: usize = 8;
const MAX_STRING_CATEGORY_CONTAINER_ITEMS: usize = 64;
const MAX_STRING_CATEGORY_CAPTURE_NODES: usize = 2048;

struct CategoryCaptureWalkState<'a> {
    obarray: &'a Obarray,
    plists: FxHashMap<SymId, Value>,
    /// Shallowest `depth` at which a category's nested string-bearing plist
    /// entries were expanded during a root walk that finished with budget
    /// remaining. Persisted across root walks so repeated overlays sharing a
    /// category do not re-walk its plist, while incomplete expansions from a
    /// budget-exhausted root walk are never retained.
    completed_category_depth: FxHashMap<SymId, usize>,
    /// Shallowest `depth` at which a category has been entered during the
    /// current root walk. Provides cycle protection and intra-walk dedup, and
    /// is promoted to `completed_category_depth` only if the root walk finishes
    /// without exhausting `budget`.
    walk_category_depth: FxHashMap<SymId, usize>,
    display_props: Vec<Value>,
    budget: usize,
    /// Maps each visited string/cons/vector `Value::bits()` to the shallowest
    /// `depth` at which it was already expanded during a root walk that
    /// finished with budget remaining. Persisted across root walks so shared
    /// overlay/display strings are not re-walked for every overlay.
    completed_containers: FxHashMap<usize, usize>,
    /// Maps each visited string/cons/vector `Value::bits()` to the shallowest
    /// `depth` at which it was already expanded during the current root walk,
    /// preventing exponential DAG blowups while still allowing a shallower path
    /// to explore deeper children. Promoted to `completed_containers` only when
    /// the root walk finishes with `budget > 0`.
    visited_containers: FxHashMap<usize, usize>,
}

impl<'a> CategoryCaptureWalkState<'a> {
    fn new(obarray: &'a Obarray, display_props: Vec<Value>) -> Self {
        Self {
            obarray,
            plists: FxHashMap::default(),
            completed_category_depth: FxHashMap::default(),
            walk_category_depth: FxHashMap::default(),
            display_props,
            budget: MAX_STRING_CATEGORY_CAPTURE_NODES,
            completed_containers: FxHashMap::default(),
            visited_containers: FxHashMap::default(),
        }
    }

    fn reset_value_walk(&mut self) {
        self.budget = MAX_STRING_CATEGORY_CAPTURE_NODES;
        self.visited_containers.clear();
        self.walk_category_depth.clear();
    }

    fn commit_completed_categories(&mut self) {
        if self.budget == 0 {
            self.walk_category_depth.clear();
            self.visited_containers.clear();
            return;
        }
        for (category_id, depth) in self.walk_category_depth.drain() {
            self.completed_category_depth
                .entry(category_id)
                .and_modify(|prev| *prev = (*prev).min(depth))
                .or_insert(depth);
        }
        for (bits, depth) in self.visited_containers.drain() {
            self.completed_containers
                .entry(bits)
                .and_modify(|prev| *prev = (*prev).min(depth))
                .or_insert(depth);
        }
    }

    #[inline]
    fn container_already_expanded(&self, bits: usize, depth: usize) -> bool {
        self.completed_containers
            .get(&bits)
            .is_some_and(|&prev_depth| prev_depth <= depth)
            || self
                .visited_containers
                .get(&bits)
                .is_some_and(|&prev_depth| prev_depth <= depth)
    }

    fn remember_root_category_symbol(&mut self, category: Value) {
        if let Some(category_id) = category.as_bare_symbol_id()
            && self
                .completed_category_depth
                .get(&category_id)
                .is_some_and(|&depth| depth == 0)
        {
            return;
        }
        self.reset_value_walk();
        self.remember_category_symbol(category, 0);
        self.commit_completed_categories();
    }

    fn remember_category_symbol(&mut self, category: Value, depth: usize) {
        let Some(category_id) = category.as_bare_symbol_id() else {
            return;
        };
        neovm_core::emacs_core::symbol::SymbolPropertyRevision::observe(category_id);
        let plist = *self
            .plists
            .entry(category_id)
            .or_insert_with(|| self.obarray.symbol_plist_id(category_id));
        if depth >= MAX_STRING_CATEGORY_CAPTURE_DEPTH || self.budget == 0 || !plist.is_cons() {
            return;
        }
        if self
            .completed_category_depth
            .get(&category_id)
            .is_some_and(|&prev_depth| prev_depth <= depth)
            || self
                .walk_category_depth
                .get(&category_id)
                .is_some_and(|&prev_depth| prev_depth <= depth)
        {
            return;
        }
        self.walk_category_depth.insert(category_id, depth);
        for prop in [
            Value::symbol(&crate::fixed_symbols::BEFORE_STRING),
            Value::symbol(&crate::fixed_symbols::AFTER_STRING),
            Value::symbol(&crate::fixed_symbols::DISPLAY),
            Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
            Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
        ] {
            if self.budget == 0 {
                break;
            }
            if let Some(value) = plist_get(plist, &prop) {
                self.remember_categories_in_value(value, depth + 1);
            }
        }
    }

    fn remember_categories_in_root_value(&mut self, value: Value) {
        self.reset_value_walk();
        self.remember_categories_in_value(value, 0);
        self.commit_completed_categories();
    }

    fn remember_categories_in_value(&mut self, value: Value, depth: usize) {
        if self.budget == 0 || depth >= MAX_STRING_CATEGORY_CAPTURE_DEPTH || value.is_nil() {
            return;
        }
        self.budget -= 1;
        if value.is_string() {
            let bits = value.bits();
            if self.container_already_expanded(bits, depth) {
                return;
            }
            self.visited_containers.insert(bits, depth);
            let Some(table) =
                neovm_core::emacs_core::value::borrow_string_text_properties_table_for_value(value)
            else {
                return;
            };
            let Some(char_len) = value.as_lisp_string().map(|s| s.schars()) else {
                return;
            };
            let end = CharPos0::new(char_len);
            let category_property = Value::symbol(&crate::fixed_symbols::CATEGORY);
            if table.property_name_presence(category_property)
                != PropertyNamePresence::DefinitelyAbsent
            {
                // Always record every `category` symbol's own plist (O(1) read)
                // even if an earlier category's nested expansion exhausted the
                // per-root traversal budget; nested expansion inside
                // `remember_category_symbol` remains budget-gated.
                let mut pos = CharPos0::ZERO;
                while pos < end {
                    if let Some(category) = table.get_property_at_char_pos(pos, category_property) {
                        self.remember_category_symbol(category, depth + 1);
                    }
                    let Some(next) =
                        table.next_single_property_change_after_char_pos(pos, category_property)
                    else {
                        break;
                    };
                    if next <= pos {
                        break;
                    }
                    pos = next.min(end);
                }
            }
            for idx in 0..self.display_props.len() {
                if self.budget == 0 {
                    break;
                }
                let display_property = self.display_props[idx];
                if table.property_name_presence(display_property)
                    == PropertyNamePresence::DefinitelyAbsent
                {
                    continue;
                }
                let mut pos = CharPos0::ZERO;
                while pos < end && self.budget > 0 {
                    if let Some(display) = table.get_property_at_char_pos(pos, display_property) {
                        self.remember_categories_in_value(display, depth + 1);
                    }
                    let Some(next) =
                        table.next_single_property_change_after_char_pos(pos, display_property)
                    else {
                        break;
                    };
                    if next <= pos {
                        break;
                    }
                    pos = next.min(end);
                }
            }
            return;
        }
        if value.is_cons() {
            let bits = value.bits();
            if self.container_already_expanded(bits, depth) {
                return;
            }
            self.visited_containers.insert(bits, depth);
            let mut cursor = value;
            let mut slow = value;
            let mut advance_slow = false;
            let mut seen = 0usize;
            while cursor.is_cons() && seen < MAX_STRING_CATEGORY_CONTAINER_ITEMS && self.budget > 0
            {
                self.remember_categories_in_value(cursor.cons_car(), depth + 1);
                cursor = cursor.cons_cdr();
                seen += 1;
                if advance_slow {
                    slow = slow.cons_cdr();
                    if cursor.bits() == slow.bits() {
                        return;
                    }
                }
                advance_slow = !advance_slow;
            }
            if !cursor.is_nil() && !cursor.is_cons() && self.budget > 0 {
                self.remember_categories_in_value(cursor, depth + 1);
            }
            return;
        }
        if value.is_vector() {
            let bits = value.bits();
            if self.container_already_expanded(bits, depth) {
                return;
            }
            self.visited_containers.insert(bits, depth);
            for elem in value
                .as_vector_data()
                .into_iter()
                .flatten()
                .take(MAX_STRING_CATEGORY_CONTAINER_ITEMS)
            {
                if self.budget == 0 {
                    break;
                }
                self.remember_categories_in_value(elem, depth + 1);
            }
        }
    }
}

fn expand_with_property_aliases(
    base_props: &[Value],
    char_property_alias_alist: Option<Value>,
) -> Vec<Value> {
    let mut props = Vec::with_capacity(base_props.len());
    for &prop in base_props {
        if !props
            .iter()
            .any(|existing: &Value| existing.bits() == prop.bits())
        {
            props.push(prop);
        }
        for alias in crate::display_source_resolver::char_property_aliases_for(
            char_property_alias_alist,
            prop,
        ) {
            if !props
                .iter()
                .any(|existing: &Value| existing.bits() == alias.bits())
            {
                props.push(alias);
            }
        }
    }
    props
}

/// Return `false` if `value` is definitely an atom or a short proper list of
/// non-string atoms (e.g. `(space :align-to 30)` from `tabulated-list-mode`)
/// that cannot contain a string or nested container carrying a `category`.
#[inline]
fn value_may_contain_string_category(value: Value) -> bool {
    if value.is_string() || value.is_vector() {
        return true;
    }
    if !value.is_cons() {
        return false;
    }
    let mut cursor = value;
    let mut steps = 0usize;
    while cursor.is_cons() && steps < 8 {
        let car = cursor.cons_car();
        if car.is_string() || car.is_cons() || car.is_vector() {
            return true;
        }
        cursor = cursor.cons_cdr();
        steps += 1;
    }
    !cursor.is_nil()
}

/// Capture the category plists a layout walk can read. `span` bounds the
/// buffer text scan and `overlay_scan_scope` bounds overlay enumeration so
/// `LiveOverlayView` visits only `O(log N + K_visible)` overlays in the window
/// span rather than every overlay in the buffer.
fn capture_layout_category_symbol_plists_from_overlays<O: OverlayRead + ?Sized>(
    buffer: &Buffer,
    overlays: &O,
    obarray: &Obarray,
    span: Option<(CharPos0, CharPos0)>,
    overlay_scan_scope: OverlayCategoryScanScope,
    char_property_alias_alist: Option<Value>,
    default_text_properties: Option<Value>,
) -> (FxHashMap<SymId, Value>, CategoryCaptureCoverage) {
    #[cfg(test)]
    CATEGORY_PLIST_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    let category_property = Value::symbol(&crate::fixed_symbols::CATEGORY);
    let display_props = expand_with_property_aliases(
        &[Value::symbol(&crate::fixed_symbols::DISPLAY)],
        char_property_alias_alist,
    );
    let mut walk = CategoryCaptureWalkState::new(obarray, display_props);
    let end_char = span
        .map(|(_, end)| end.min(buffer.total_char_end_pos()))
        .unwrap_or_else(|| buffer.total_char_end_pos());
    let start_char = span
        .map(|(start, _)| start.min(end_char))
        .unwrap_or(CharPos0::ZERO);
    let mut buffer_may_have_uncaptured_categories = false;
    // The syntax index also stops at syntax-table runs. Skip that work
    // when the text property index proves that no category can contribute.
    if buffer.text_props_property_name_presence(category_property)
        != PropertyNamePresence::DefinitelyAbsent
    {
        buffer_may_have_uncaptured_categories = true;
        // Only the span the walk can consume can contribute a category to the
        // layout. Bounding the text scan turns a whole-buffer walk into a
        // window-sized one; an unbounded view keeps the old behavior.
        let mut pos = start_char;
        while pos < end_char {
            if let Some(category) =
                buffer.text_props_get_property_at_char_pos(pos, category_property)
            {
                walk.remember_root_category_symbol(category);
            }
            // This indexed run guarantees constant syntax-table AND category
            // values. A generic single-property walk also reads every unrelated
            // plist in the gap, exhausting the layout dependency budget in long
            // histories with only a few category-bearing buttons.
            let next = buffer.syntax_prop_free_run_end_at_char_pos(pos, end_char);
            if next <= pos {
                break;
            }
            pos = next.min(end_char);
        }
    }

    // Also capture `category` symbols referenced inside strings attached to
    // visible buffer text (`display`, `line-prefix`, `wrap-prefix`, plus any
    // configured `char-property-alias-alist` aliases). Each presence check is
    // O(1) when the property is absent from the buffer.
    let buffer_string_props = expand_with_property_aliases(
        &[
            Value::symbol(&crate::fixed_symbols::DISPLAY),
            Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
            Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
        ],
        char_property_alias_alist,
    );
    let active_string_props: Vec<Value> = buffer_string_props
        .into_iter()
        .filter(|&prop| {
            buffer.text_props_property_name_presence(prop) != PropertyNamePresence::DefinitelyAbsent
        })
        .collect();
    if !active_string_props.is_empty() {
        buffer_may_have_uncaptured_categories = true;
        // On bounded window snapshots (`span.is_some()`), defer scanning
        // buffer text `display` / `line-prefix` / `wrap-prefix` properties
        // for nested `category` symbols. Like GNU Emacs, buffers with dense
        // non-string display specs (e.g. `tabulated-list-mode` / `*Packages*`
        // putting `(space :align-to N)` on every column) would otherwise walk
        // tens of thousands of interval plists per layout query and exhaust
        // `collection_reads::MAX_READS`. Because `buffer_may_have_uncaptured_categories`
        // keeps `coverage = Bounded`, any visible display string carrying an
        // uncaptured `category` triggers `CategoryCaptureMissed` and retries
        // once with `span = None` below.
        if span.is_none() && start_char < end_char {
            buffer.text_props_for_each_interval_from_char_pos(start_char, |start, _end, plist| {
                if start >= end_char {
                    return false;
                }
                for &prop in &active_string_props {
                    if let Some(value) = plist.get_eq(prop)
                        && value_may_contain_string_category(value)
                    {
                        walk.remember_categories_in_root_value(value);
                    }
                }
                true
            });
        }
    }

    if let Some(defaults) = default_text_properties.filter(|value| value.is_cons()) {
        for prop in [
            Value::symbol(&crate::fixed_symbols::DISPLAY),
            Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
            Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
        ] {
            if let Some(value) = plist_get(defaults, &prop) {
                walk.remember_categories_in_root_value(value);
            }
        }
    }

    let overlay_string_props = expand_with_property_aliases(
        &[
            Value::symbol(&crate::fixed_symbols::BEFORE_STRING),
            Value::symbol(&crate::fixed_symbols::AFTER_STRING),
            Value::symbol(&crate::fixed_symbols::DISPLAY),
            Value::symbol(&crate::fixed_symbols::LINE_PREFIX),
            Value::symbol(&crate::fixed_symbols::WRAP_PREFIX),
        ],
        char_property_alias_alist,
    );
    let overlays_have_category = overlays.may_contain_property(category_property);
    let active_overlay_string_props: Vec<Value> = overlay_string_props
        .into_iter()
        .filter(|&prop| overlays.may_contain_property(prop))
        .collect();
    let overlays_have_strings = !active_overlay_string_props.is_empty();
    let coverage = if span.is_none()
        || (!buffer_may_have_uncaptured_categories
            && !overlays_have_category
            && !overlays_have_strings)
    {
        CategoryCaptureCoverage::Complete
    } else {
        CategoryCaptureCoverage::Bounded
    };
    if !overlays_have_category && !overlays_have_strings {
        return (walk.plists, coverage);
    }
    let candidate_overlays = match overlay_scan_scope {
        OverlayCategoryScanScope::AllInView => overlays.overlays_in_gnu_lists_order(),
        OverlayCategoryScanScope::BoundedByteRange(byte_range) => {
            overlays.overlays_in_emacs_byte_range(byte_range)
        }
    };
    for overlay in candidate_overlays {
        if overlays_have_category
            && let Some(category) = overlays.overlay_get_named(overlay, category_property)
        {
            walk.remember_root_category_symbol(category);
        }
        if overlays_have_strings {
            for &prop in &active_overlay_string_props {
                if let Some(value) = overlays.overlay_get_named(overlay, prop) {
                    walk.remember_categories_in_root_value(value);
                }
            }
        }
    }

    (walk.plists, coverage)
}

/// O(1) category-plist capture at a single buffer position (`window_start`),
/// sufficient for `shorter_face_line_at_window_start` during `CursorOnlyReplay`
/// without scanning text-property runs or walking the buffer's full overlay list.
fn capture_layout_category_symbol_plists_at_position<O: OverlayRead + ?Sized>(
    buffer: &Buffer,
    overlays: &O,
    obarray: &Obarray,
    pos: CharPos0,
    byte_pos: EmacsBytePos,
) -> FxHashMap<SymId, Value> {
    fn remember(category: Value, obarray: &Obarray, plists: &mut FxHashMap<SymId, Value>) {
        if let Some(category_id) = category.as_bare_symbol_id() {
            neovm_core::emacs_core::symbol::SymbolPropertyRevision::observe(category_id);
            plists
                .entry(category_id)
                .or_insert_with(|| obarray.symbol_plist_id(category_id));
        }
    }

    let category_property = Value::symbol(&crate::fixed_symbols::CATEGORY);
    let mut plists = FxHashMap::default();
    if pos < buffer.total_char_end_pos()
        && buffer.text_props_property_name_presence(category_property)
            != PropertyNamePresence::DefinitelyAbsent
        && let Some(category) = buffer.text_props_get_property_at_char_pos(pos, category_property)
    {
        remember(category, obarray, &mut plists);
    }
    if overlays.may_contain_property(category_property) {
        for overlay in overlays.iter_overlays_at_emacs_byte_pos(byte_pos).take(32) {
            if let Some(category) = overlays.overlay_get_named(overlay, category_property) {
                remember(category, obarray, &mut plists);
            }
        }
    }
    plists
}

#[cfg(test)]
mod category_capture_tests {
    use super::*;
    use neovm_core::tagged::collection_reads::capture;

    #[test]
    fn absent_categories_do_not_observe_unrelated_property_plists() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        buffer.insert("history\n");
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(EmacsBytePos::ZERO, buffer.point_max_emacs_byte_pos()),
            Value::symbol("face"),
            Value::symbol("default"),
        );
        let (categories, reads) = capture(|| {
            capture_layout_category_symbol_plists(
                eval.buffer_manager().get(id).unwrap(),
                eval.obarray(),
            )
        });
        assert!(categories.is_empty());
        let reads = reads.expect("coherent category capture");
        assert!(reads.unchanged());
        let plist = eval
            .buffer_manager()
            .get(id)
            .unwrap()
            .with_interval_plist_at_char_pos(CharPos0::ZERO, |plist| {
                plist.unwrap().expose_to_lisp()
            });
        plist.cons_cdr().set_car(Value::symbol("highlight"));
        assert!(
            reads.unchanged(),
            "proven-absent categories must not scan or depend on unrelated face plists"
        );
    }

    #[test]
    fn absent_categories_ignore_dense_syntax_properties() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        const RUNS: usize = 256;
        buffer.insert(&"x".repeat(RUNS));
        for index in 0..RUNS {
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(index), EmacsBytePos::new(index + 1)),
                Value::symbol("syntax-table"),
                Value::fixnum(index as i64 + 1),
            );
        }
        let (categories, reads) = capture(|| {
            capture_layout_category_symbol_plists(
                eval.buffer_manager().get(id).unwrap(),
                eval.obarray(),
            )
        });
        assert!(categories.is_empty());
        let reads = reads.expect("category capture remains coherent");
        let buffer = eval.buffer_manager().get(id).unwrap();
        let syntax_plists: Vec<_> = (0..RUNS)
            .map(|index| {
                buffer.with_interval_plist_at_char_pos(CharPos0::new(index), |plist| {
                    plist.unwrap().expose_to_lisp()
                })
            })
            .collect();
        let observed = syntax_plists
            .iter()
            .filter(|plist| reads.contains_owner_for_test(plist.bits()))
            .count();
        assert_eq!(observed, 0, "syntax-only property lists observed");
        syntax_plists[0].cons_cdr().set_car(Value::fixnum(999));
        assert!(
            reads.unchanged(),
            "capturing absent categories must not read unrelated syntax-table plists"
        );
    }

    #[test]
    fn sparse_categories_in_long_history_preserve_capture_budget() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        let count = 9_000;
        buffer.insert(&"x".repeat(count));
        for index in 0..count {
            buffer.text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(index), EmacsBytePos::new(index + 1)),
                Value::symbol("history-event"),
                Value::fixnum(index as i64),
            );
        }
        buffer.text_props_put_property_in_emacs_byte_range(
            EmacsByteRange::new(
                EmacsBytePos::new(count / 2),
                EmacsBytePos::new(count / 2 + 1),
            ),
            Value::symbol("category"),
            Value::symbol("history-button"),
        );
        let (categories, reads) = capture(|| {
            capture_layout_category_symbol_plists(
                eval.buffer_manager().get(id).unwrap(),
                eval.obarray(),
            )
        });
        assert_eq!(categories.len(), 1);
        assert!(
            reads.is_some(),
            "unrelated history must not exhaust a visible layout's dependency budget"
        );
    }

    #[test]
    fn unbounded_display_category_scan_over_dense_private_buffer_preserves_capture_budget() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager_mut().get_mut(id).unwrap();
        // 9,000 intervals x 4 properties (+ display on every 5th) exceeds
        // collection_reads' 16,384-read limit if walked with per-cell cons reads.
        let count = 9_000;
        buffer.insert(&"x".repeat(count));
        let display_str = Value::string("» ");
        for index in 0..count {
            let range = EmacsByteRange::new(EmacsBytePos::new(index), EmacsBytePos::new(index + 1));
            buffer.text_props_put_property_in_emacs_byte_range(
                range,
                Value::symbol("face"),
                Value::symbol("bold"),
            );
            buffer.text_props_put_property_in_emacs_byte_range(
                range,
                Value::symbol("help-echo"),
                Value::fixnum(index as i64),
            );
            if index % 5 == 0 {
                buffer.text_props_put_property_in_emacs_byte_range(
                    range,
                    Value::symbol("display"),
                    display_str,
                );
            }
        }
        let (categories, reads) = capture(|| {
            capture_layout_category_symbol_plists(
                eval.buffer_manager().get(id).unwrap(),
                eval.obarray(),
            )
        });
        assert!(categories.is_empty());
        let reads = reads.expect(
            "whole-buffer display category retry over dense private buffer must not overflow collection_reads",
        );
        assert!(reads.unchanged());

        // Mutating a watched buffer property must still invalidate the capture.
        eval.buffer_manager_mut()
            .get_mut(id)
            .unwrap()
            .text_props_put_property_in_emacs_byte_range(
                EmacsByteRange::new(EmacsBytePos::new(0), EmacsBytePos::new(1)),
                Value::symbol("display"),
                Value::string("changed"),
            );
        assert!(
            !reads.unchanged(),
            "mutating display property must invalidate whole-buffer category capture"
        );
    }

    #[test]
    fn window_snapshot_copies_only_the_visible_overlay_range() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn (insert (make-string 2048 ?x))
                    (overlay-put (make-overlay 6 7) 'face 'bold)
                    (overlay-put (make-overlay 2000 2001) 'face 'italic))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
            buffer,
            eval.variables(),
            Some((0, 64)),
            Some((0, 64)),
            crate::display_property::DisplayPropertyTarget::Graphical,
            SymbolMode::Bare,
            &eval.owned_root_retainer(),
            OverlaySourceMode::Captured,
        );
        let view = snapshot.layout_overlays();
        assert_eq!(
            view.overlays_at_emacs_byte_pos(EmacsBytePos::new(5)).len(),
            1,
            "the in-window overlay is missing from the view"
        );
        assert!(
            view.overlays_at_emacs_byte_pos(EmacsBytePos::new(1999))
                .is_empty(),
            "an overlay outside the window was copied"
        );
    }

    #[test]
    fn window_snapshot_reports_an_overlay_query_below_the_span_start() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn (insert (make-string 2048 ?x))
                    (overlay-put (make-overlay 6 7) 'face 'bold)
                    (overlay-put (make-overlay 200 201) 'face 'italic))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
            buffer,
            eval.variables(),
            Some((0, 64)),
            Some((100, 200)),
            crate::display_property::DisplayPropertyTarget::Graphical,
            SymbolMode::Bare,
            &eval.owned_root_retainer(),
            OverlaySourceMode::Captured,
        );
        let _ = snapshot
            .layout_overlays()
            .overlays_at_emacs_byte_pos(EmacsBytePos::new(150));
        assert!(
            !snapshot.layout_overlay_view_start_underflow(),
            "an in-span query is complete"
        );
        let _ = snapshot
            .layout_overlays()
            .overlays_at_emacs_byte_pos(EmacsBytePos::new(50));
        assert!(
            snapshot.layout_overlay_view_start_underflow(),
            "a layout query below the span start must request the whole-buffer retry"
        );
    }

    #[test]
    fn absent_overlay_fast_paths_latch_range_view_underflow_914() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn
               (insert (make-string 240 ?a))
               (goto-char 20)
               (insert \"\\n\")
               (goto-char 40)
               (insert \"\\n\")
               (let ((below (make-overlay 10 30)))
                 (overlay-put below 'display \"X\")
                 (overlay-put below 'mouse-face 'highlight)
                 (overlay-put below 'before-string \"[\")))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let make_captured_range_view = || {
            let buffer = eval.buffer_manager().get(id).unwrap();
            LayoutBufferSnapshot::from_buffer_for_window_with_symbols_and_source(
                buffer,
                eval.variables(),
                Some((0, 64)),
                Some((100, 200)),
                crate::display_property::DisplayPropertyTarget::Graphical,
                SymbolMode::Bare,
                &eval.owned_root_retainer(),
                OverlaySourceMode::Captured,
            )
        };

        // 1. overlay_or_text_source_at (absent display property in range view)
        let snap = make_captured_range_view();
        let lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
            &snap,
            Value::symbol(crate::fixed_symbols::DISPLAY),
        );
        let _ = lookup.overlay_or_text_source_at(&snap, EmacsBytePos::new(150), None);
        assert!(!snap.layout_overlay_view_start_underflow());
        let _ = lookup.overlay_or_text_source_at(&snap, EmacsBytePos::new(50), None);
        assert!(
            snap.layout_overlay_view_start_underflow(),
            "overlay_or_text_source_at fast path below capture floor must latch underflow"
        );

        // 2. find_nth_preserved_newline_within (absent display/invisible/composition in range view)
        let snap = make_captured_range_view();
        let access = crate::neovm_bridge::RustBufferAccess::new(&snap);
        let _ = access.find_nth_preserved_newline_within(150, 180, 1);
        assert!(!snap.layout_overlay_view_start_underflow());
        let _ = access.find_nth_preserved_newline_within(10, 60, 1);
        assert!(
            snap.layout_overlay_view_start_underflow(),
            "find_nth_preserved_newline_within fast path below capture floor must latch underflow"
        );

        // 3. LayoutCharPropertyLookup::overlay_faces_at on an empty range view
        let snap = make_captured_range_view();
        let face_lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
            &snap,
            Value::symbol(crate::fixed_symbols::FACE),
        );
        let _ = face_lookup.overlay_faces_at(&snap, EmacsBytePos::new(150), None);
        assert!(!snap.layout_overlay_view_start_underflow());
        let _ = face_lookup.overlay_faces_at(&snap, EmacsBytePos::new(50), None);
        assert!(
            snap.layout_overlay_view_start_underflow(),
            "overlay_faces_at empty-view fast path below capture floor must latch underflow"
        );

        // 4. RustTextPropAccess::overlay_strings_at (absent before/after-string in range view)
        let snap = make_captured_range_view();
        let props = crate::neovm_bridge::RustTextPropAccess::new(&snap);
        let _ = props.overlay_strings_at(150);
        assert!(!snap.layout_overlay_view_start_underflow());
        let _ = props.overlay_strings_at(50);
        assert!(
            snap.layout_overlay_view_start_underflow(),
            "overlay_strings_at fast path below capture floor must latch underflow"
        );
    }

    #[test]
    fn category_only_overlays_preserve_display_and_newline_preservation_914() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn
               (insert \"abc\\ndef\\nghi\\n\")
               (put 'cat-disp-914 'display \"REPL\")
               (put 'cat-inv-914 'invisible t)
               (let ((o1 (make-overlay 1 3))
                     (o2 (make-overlay 3 6)))
                 (overlay-put o1 'category 'cat-disp-914)
                 (overlay-put o2 'category 'cat-inv-914)))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snap = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());

        // Category-only overlay supplying `display` is not skipped by overlay_or_text_source_at.
        let disp_lookup = crate::neovm_bridge::LayoutCharPropertyLookup::new(
            &snap,
            Value::symbol(crate::fixed_symbols::DISPLAY),
        );
        let src = disp_lookup
            .overlay_or_text_source_at(&snap, EmacsBytePos::new(0), None)
            .expect("category-only display overlay must resolve");
        assert!(src.overlay.is_some());
        assert_eq!(src.value.as_utf8_str(), Some("REPL"));

        // Category-only overlay supplying `invisible` over byte 3's `\n` skips that
        // newline and lands after byte 7's `\n` (byte 8) in find_nth_preserved_newline_within.
        let access = crate::neovm_bridge::RustBufferAccess::new(&snap);
        assert_eq!(
            access.find_nth_preserved_newline_within(0, 12, 1),
            Some(8),
            "category-only invisible overlay covering byte 3 newline must skip to byte 8"
        );
    }

    #[test]
    fn category_capture_keeps_text_and_overlay_symbol_properties() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn (insert \"abc\")
               (put 'text-category 'face 'bold)
               (put 'overlay-category 'face 'italic)
               (overlay-put (make-overlay 2 3) 'category 'overlay-category))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let overlay_only = capture_layout_category_symbol_plists(
            eval.buffer_manager().get(id).unwrap(),
            eval.obarray(),
        );
        assert_eq!(overlay_only.len(), 1);
        assert!(
            overlay_only.contains_key(
                &Value::symbol("overlay-category")
                    .as_bare_symbol_id()
                    .unwrap()
            )
        );
        eval.eval_str("(put-text-property 1 2 'category 'text-category)")
            .unwrap();
        let categories = capture_layout_category_symbol_plists(
            eval.buffer_manager().get(id).unwrap(),
            eval.obarray(),
        );
        assert_eq!(categories.len(), 2);
        for (name, face) in [("text-category", "bold"), ("overlay-category", "italic")] {
            let id = Value::symbol(name).as_bare_symbol_id().unwrap();
            assert_eq!(
                plist_get(categories[&id], &Value::symbol("face")),
                Some(Value::symbol(face))
            );
        }

        // Clearing text categories keeps a conservative presence summary;
        // overlay categories still participate independently.
        eval.eval_str("(remove-text-properties 1 4 '(category nil))")
            .unwrap();
        let categories = capture_layout_category_symbol_plists(
            eval.buffer_manager().get(id).unwrap(),
            eval.obarray(),
        );
        assert_eq!(categories.len(), 1);
        assert!(
            categories.contains_key(
                &Value::symbol("overlay-category")
                    .as_bare_symbol_id()
                    .unwrap()
            )
        );
    }

    #[test]
    fn category_runs_follow_multibyte_edits_and_syntax_boundaries() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn (insert \"历史输出abc\")
               (put-text-property 2 4 'category 'first-category)
               (put-text-property 3 6 'syntax-table '(2))
               (put-text-property 6 8 'category 'last-category))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        for edit in [
            "nil",
            "(progn (goto-char 1) (insert \"新\"))",
            "(progn (remove-text-properties 1 (point-max) '(category nil))
                    (put-text-property 4 5 'category 'replacement-category))",
        ] {
            eval.eval_str(edit).unwrap();
            let buffer = eval.buffer_manager().get(id).unwrap();
            let captured = capture_layout_category_symbol_plists(buffer, eval.obarray());
            let mut expected = FxHashMap::default();
            // An exhaustive character walk is independent of the sparse index
            // and its memo; it also catches accidental byte/character mixing.
            for pos in 0..buffer.total_char_end_pos().get() {
                if let Some(category) = buffer
                    .text_props_get_property_at_char_pos(
                        CharPos0::new(pos),
                        Value::symbol("category"),
                    )
                    .and_then(|value| value.as_bare_symbol_id())
                {
                    expected.insert(category, eval.obarray().symbol_plist_id(category));
                }
            }
            assert_eq!(captured, expected);
        }
    }

    #[test]
    fn window_span_skips_text_categories_outside_the_consumed_span() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            "(progn (insert (make-string 4000 ?x))
                    (put-text-property 10 11 'category 'near-category)
                    (put-text-property 3500 3501 'category 'far-category))",
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let full = capture_layout_category_symbol_plists(buffer, eval.obarray());
        assert_eq!(
            full.len(),
            2,
            "the whole-buffer capture sees both categories"
        );
        let view = buffer.overlay_snapshot_in_char_span(0, 100);
        let (bounded, coverage) = capture_layout_category_symbol_plists_from_overlays(
            buffer,
            &*view,
            eval.obarray(),
            Some((CharPos0::ZERO, CharPos0::new(100))),
            OverlayCategoryScanScope::AllInView,
            None,
            None,
        );
        assert_eq!(coverage, CategoryCaptureCoverage::Bounded);
        assert_eq!(bounded.len(), 1, "only the in-span category is captured");
        assert!(bounded.contains_key(&Value::symbol("near-category").as_bare_symbol_id().unwrap()));
    }

    #[test]
    fn category_capture_bounds_shared_nested_vector_dag() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
              (put 'dag-leaf-cat 'face 'bold)
              (let ((inner (propertize "X" 'category 'dag-leaf-cat))
                    (depth 0))
                (while (< depth 6)
                  (let ((outer (make-vector 64 0))
                        (i 0))
                    (while (< i 64)
                      (aset outer i inner)
                      (setq i (1+ i)))
                    (setq inner outer)
                    (setq depth (1+ depth))))
                (insert "ab")
                (put-text-property 1 2 'display inner)))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let captured = capture_layout_category_symbol_plists(buffer, eval.obarray());
        assert!(
            captured.contains_key(&Value::symbol("dag-leaf-cat").as_bare_symbol_id().unwrap()),
            "shared nested DAG must terminate immediately and still capture the reachable leaf category"
        );
    }

    #[test]
    fn category_capture_follows_aliased_display_property_strings() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
              (put 'aliased-disp-cat 'face 'bold)
              (setq char-property-alias-alist '((display my-display)))
              (insert "ab")
              (put-text-property 1 2 'my-display
                                 (propertize "A" 'category 'aliased-disp-cat)))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let snapshot = LayoutBufferSnapshot::from_buffer_with_obarray(buffer, eval.variables());
        let prop = snapshot.layout_category_symbol_property(
            Value::symbol("aliased-disp-cat"),
            Value::symbol("face"),
        );
        assert_eq!(
            prop.and_then(|v| v.as_bare_symbol_name()),
            Some("bold"),
            "category plist inside an aliased display string must be captured by LayoutBufferSnapshot"
        );
    }

    #[test]
    fn category_capture_reexpands_category_at_shallower_depth_and_keeps_sibling_categories_after_budget_exhaustion()
     {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
              ;; 1. Reach `outer-cat` at depth 8 first (stored, not expanded),
              ;; then reach it at depth 0 on an overlay so `inner-cat` MUST be captured.
              (put 'inner-cat 'face 'bold)
              (put 'outer-cat 'before-string (propertize "X" 'category 'inner-cat))
              (let ((deep (propertize "u" 'category 'outer-cat))
                    (d 0))
                (while (< d 7)
                  (setq deep (vector deep))
                  (setq d (1+ d)))
                (insert "ab")
                (put-text-property 1 2 'display deep))
              (overlay-put (make-overlay 2 3) 'category 'outer-cat)

              ;; 2. Spend the per-root budget inside `heavy-cat`'s nested vector,
              ;; then verify sibling `tail-cat` in the same string is still recorded.
              (let ((heavy (make-vector 36 0))
                    (i 0))
                (while (< i 36)
                  (aset heavy i (make-vector 64 0))
                  (setq i (1+ i)))
                (put 'heavy-cat 'before-string heavy))
              (put 'tail-cat 'face 'italic)
              (overlay-put (make-overlay 1 2) 'before-string
                           (concat (propertize "a" 'category 'heavy-cat)
                                   (propertize "b" 'category 'tail-cat))))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let captured = capture_layout_category_symbol_plists(buffer, eval.obarray());
        assert!(
            captured.contains_key(&Value::symbol("inner-cat").as_bare_symbol_id().unwrap()),
            "category first seen at depth 8 must still be expanded when reached again at depth 0"
        );
        assert!(
            captured.contains_key(&Value::symbol("tail-cat").as_bare_symbol_id().unwrap()),
            "sibling category run in the same string must still be recorded after an earlier category exhausts the expansion budget"
        );
    }

    #[test]
    fn category_capture_reexpands_incomplete_category_at_same_depth_with_fresh_budget() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
              ;; 1. In a buffer `display` string, `heavy-cat` consumes almost the
              ;; entire 2048-node budget (~1952 nodes), leaving ~96 nodes.
              (let ((heavy (make-vector 30 0))
                    (i 0))
                (while (< i 30)
                  (aset heavy i (make-vector 64 0))
                  (setq i (1+ i)))
                (put 'heavy-cat 'before-string heavy))

              ;; 2. `outer-cat` is reached at depth 1 in the same string: its own
              ;; `before-string` (2x64 = 131 nodes) exhausts the remaining budget
              ;; before its `display` string (`inner-cat`) is scanned.
              (put 'inner-cat 'face 'bold)
              (let ((medium (make-vector 2 0)))
                (aset medium 0 (make-vector 64 0))
                (aset medium 1 (make-vector 64 0))
                (put 'outer-cat 'before-string medium))
              (put 'outer-cat 'display (propertize "X" 'category 'inner-cat))

              (insert "ab")
              (put-text-property 1 2 'display
                                 (concat (propertize "a" 'category 'heavy-cat)
                                         (propertize "b" 'category 'outer-cat)))

              ;; 3. A later overlay `before-string` reaches `outer-cat` at the
              ;; SAME depth (1) with a fresh root budget. Because the earlier
              ;; expansion was cut short by budget exhaustion, this fresh root
              ;; must revisit `outer-cat` and capture `inner-cat`.
              (overlay-put (make-overlay 2 3) 'before-string
                           (propertize "c" 'category 'outer-cat)))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let captured = capture_layout_category_symbol_plists(buffer, eval.obarray());
        assert!(
            captured.contains_key(&Value::symbol("inner-cat").as_bare_symbol_id().unwrap()),
            "category whose earlier expansion exhausted the per-root budget must be revisited at the same depth on a later root with a fresh budget"
        );
    }

    #[test]
    fn bounded_capture_defers_buffer_display_space_scan_and_preserves_capture_budget() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
                 (setplist 'pkg-btn '(face link follow-link t))
                 (setplist 'disp-str-cat '(face bold))
                 (let ((i 0))
                   (while (< i 500)
                     (let ((p0 (point)))
                       (insert (format "  pkg-%04d" i))
                       (add-text-properties p0 (point)
                         (list 'category 'pkg-btn 'button t 'face 'link
                               'tabulated-list-id i 'tabulated-list-entry (vector "a" "b" "c" "d")))
                       (let ((p1 (point)))
                         (insert " ")
                         (add-text-properties p1 (point)
                           (list 'display '(space :align-to 30)
                                 'tabulated-list-id i 'tabulated-list-entry (vector "a" "b" "c" "d"))))
                       (let ((p2 (point)))
                         (insert "20260101.100")
                         (add-text-properties p2 (point)
                           (list 'font-lock-face 'default 'help-echo "ver"
                                 'tabulated-list-id i 'tabulated-list-entry (vector "a" "b" "c" "d"))))
                       (let ((p3 (point)))
                         (insert " ")
                         (add-text-properties p3 (point)
                           (list 'display '(space :align-to 46)
                                 'tabulated-list-id i 'tabulated-list-entry (vector "a" "b" "c" "d"))))
                       (let ((p4 (point)))
                         (insert "available\n")
                         (add-text-properties p4 (point)
                           (list 'font-lock-face 'default
                                 'tabulated-list-id i 'tabulated-list-entry (vector "a" "b" "c" "d")))))
                     (setq i (+ i 1))))
                 (put-text-property 1 2 'display (propertize "X" 'category 'disp-str-cat)))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let total = eval.buffer_manager().get(id).unwrap().total_char_end_pos();

        let ((bounded, bounded_cov), obs_bounded) =
            neovm_core::tagged::collection_reads::capture_normalized_for_memo(
                neovm_core::tagged::collection_reads::ReleasableMemoKind::Query,
                &mut eval,
                |_| {},
                |eval| {
                    let buffer = eval.buffer_manager().get(id).unwrap();
                    let span_end = CharPos0::new(16_000.min(total.get()));
                    let start_byte = buffer.layout_char_pos_to_emacs_byte_pos(CharPos0::ZERO);
                    let end_byte = buffer.layout_char_pos_to_emacs_byte_pos(span_end);
                    capture_layout_category_symbol_plists_from_overlays(
                        buffer,
                        buffer.overlays(),
                        eval.obarray(),
                        Some((CharPos0::ZERO, span_end)),
                        OverlayCategoryScanScope::BoundedByteRange(EmacsByteRange::new(
                            start_byte, end_byte,
                        )),
                        None,
                        None,
                    )
                },
            );
        assert_eq!(bounded_cov, CategoryCaptureCoverage::Bounded);
        assert!(
            obs_bounded.is_some(),
            "bounded capture must stay within collection_reads budget on tabulated-list display specs"
        );
        assert!(bounded.contains_key(&Value::symbol("pkg-btn").as_bare_symbol_id().unwrap()));

        let buffer = eval.buffer_manager().get(id).unwrap();
        let (full, full_cov) = capture_layout_category_symbol_plists_from_overlays(
            buffer,
            buffer.overlays(),
            eval.obarray(),
            None,
            OverlayCategoryScanScope::AllInView,
            None,
            None,
        );
        assert_eq!(full_cov, CategoryCaptureCoverage::Complete);
        assert!(full.contains_key(&Value::symbol("pkg-btn").as_bare_symbol_id().unwrap()));
        assert!(full.contains_key(&Value::symbol("disp-str-cat").as_bare_symbol_id().unwrap()));
    }

    #[test]
    fn full_capture_terminates_on_cyclic_interval_plist() {
        let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
        eval.eval_str(
            r#"(progn
                 (setplist 'cyc-disp-cat '(face bold))
                 (insert "hello")
                 (put-text-property 1 3 'display (propertize "X" 'category 'cyc-disp-cat))
                 (let ((p (text-properties-at 1)))
                   (setcdr (cdr p) p)))"#,
        )
        .unwrap();
        let id = eval.buffer_manager().current_buffer().unwrap().id();
        let buffer = eval.buffer_manager().get(id).unwrap();
        let captured = capture_layout_category_symbol_plists(buffer, eval.obarray());
        assert!(
            captured.contains_key(&Value::symbol("cyc-disp-cat").as_bare_symbol_id().unwrap()),
            "full category capture must terminate on cyclic interval plists and still capture display string category"
        );
    }
}

/// Resolve every [`LayoutVar`] with the same precedence the per-query path
/// used: buffer slot, else the FIRST local-var-alist entry when bound, else
/// (for the curated captures_default subset, and only when an obarray is
/// available) the variable's default value. An alist entry that exists but
/// is unbound shadows nothing — it falls through to the default, exactly
/// like the old `assq`-then-default sequence.
/// Resolve one [`LayoutVar`] for `buffer` with the exact same slot, owner-slab,
/// buffer-local, and `captures_default` precedence as [`resolve_layout_vars`],
/// without materializing the full `[Option<Value>; LayoutVar::COUNT]` array.
pub(crate) fn resolve_single_layout_var(
    buffer: &Buffer,
    variables: VariableView<'_>,
    var: LayoutVar,
) -> Option<Value> {
    let info = layout_var_info(var);
    let sym_id = var.sym_id();
    if info.slot.is_some() {
        return buffer.buffer_local_value_id(sym_id);
    }
    if let Some(owner_bound) = variables.owner_display_binding_in_buffer(Some(buffer), sym_id)
        && (info.captures_default || buffer.local_variable_binding_cell(sym_id).is_some())
    {
        return owner_bound;
    }
    buffer.buffer_local_value_id(sym_id).or_else(|| {
        if !info.captures_default {
            return None;
        }
        variables.value_in_buffer(Some(buffer), sym_id)
    })
}

pub(super) fn resolve_layout_vars(
    buffer: &Buffer,
    variables: Option<VariableView<'_>>,
) -> [Option<Value>; <LayoutVar as strum::EnumCount>::COUNT] {
    use strum::EnumCount;
    use strum::VariantArray;
    const N: usize = <LayoutVar as EnumCount>::COUNT;
    let mut vars: [Option<Value>; N] = [None; N];
    let slots = buffer.slot_values_snapshot();
    for var in LayoutVar::VARIANTS {
        let info = layout_var_info(*var);
        let sym_id = var.sym_id();
        // The buffer's derived index preserves first-binding and unbound
        // semantics. Scanning every alist entry here also observes unrelated
        // binding conses: command-local writes such as deactivate-mark then
        // invalidate otherwise reusable query geometry.
        //
        // When a non-slot display-affecting variable is bound on an active
        // Green owner (e.g. `face-remapping-alist` let-bound on a worker
        // thread), the binding lives in that owner's `OwnerSlab`, not in
        // `buffer.local_var_alist`. Check the slab only when the owner holds a
        // live binding for that display variable so admitted Worlds with no
        // active binding keep the exact same fast path and void-local
        // precedence as non-admitted Worlds.
        if let Some(slot) = info.slot {
            vars[*var as usize] = Some(slots[slot.offset.index()]);
            continue;
        }
        if let Some(vars_view) = variables
            && let Some(owner_bound) =
                vars_view.owner_display_binding_in_buffer(Some(buffer), sym_id)
            && (info.captures_default || buffer.local_variable_binding_cell(sym_id).is_some())
        {
            vars[*var as usize] = owner_bound;
            continue;
        }
        let local = buffer.buffer_local_value_id(sym_id);
        vars[*var as usize] = local.or_else(|| {
            if !info.captures_default {
                return None;
            }
            // The fallback is GNU's visible read with this buffer current,
            // not the default-only cell: a dynamic binding of a display
            // variable must reach the captured value (LD-1).
            variables?.value_in_buffer(Some(buffer), sym_id)
        });
    }
    vars
}

impl LayoutBufferView for LayoutBufferSnapshot {
    fn layout_display_target(&self) -> crate::display_property::DisplayPropertyTarget {
        self.display_target
    }
    fn layout_string_composition_rules(
        &self,
    ) -> Option<neovm_core::emacs_core::composite::AutomaticCompositionRules> {
        self.string_composition_rules
    }
    fn layout_display_when_conditions(&self) -> crate::display_when::DisplayWhenConditions {
        self.display_when.clone()
    }
    fn layout_is_multibyte(&self) -> bool {
        self.text_snapshot.is_multibyte()
    }

    fn layout_buffer_local_value(&self, var: LayoutVar) -> Option<Value> {
        self.vars[var as usize]
    }

    fn layout_window_display_table(&self) -> Option<Value> {
        self.window_display_table
    }

    fn layout_point_min_emacs_byte_pos(&self) -> EmacsBytePos {
        self.accessible_start_emacs_byte
    }

    fn layout_point_max_emacs_byte_pos(&self) -> EmacsBytePos {
        self.accessible_end_emacs_byte
    }

    fn layout_point_max_char_pos(&self) -> CharPos0 {
        self.accessible_end_char
    }

    fn layout_long_line_optimizations_p(&self) -> bool {
        self.long_line_optimizations
    }

    fn layout_total_emacs_byte_len(&self) -> EmacsByteLen {
        self.text_snapshot.emacs_byte_len()
    }

    fn layout_char_pos_to_emacs_byte_pos(&self, charpos: CharPos0) -> EmacsBytePos {
        self.text_snapshot
            .char_pos_to_emacs_byte_pos(charpos.min(self.accessible_end_char))
    }

    fn layout_emacs_byte_pos_to_char_pos(&self, bytepos: EmacsBytePos) -> CharPos0 {
        self.text_snapshot
            .emacs_byte_pos_to_char_pos(bytepos.min(self.accessible_end_emacs_byte))
    }

    fn layout_copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>) {
        self.text_snapshot.copy_emacs_byte_range_to(range, out);
    }

    fn layout_try_for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.text_snapshot
            .try_for_each_emacs_byte_range_chunk(range, f)
    }

    fn layout_emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        self.text_snapshot.emacs_byte_at_pos(pos)
    }

    fn layout_indexed_newline_count(&self, range: EmacsByteRange) -> Option<usize> {
        self.text_snapshot
            .indexed_newline_count(range, neovm_core::buffer::LineIndexBuild::IfLarge)
    }

    fn layout_nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        self.text_snapshot.nth_newline_emacs_byte(from, limit, n)
    }

    fn layout_prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text_snapshot.prev_newline_emacs_byte(from, floor)
    }

    fn layout_text_props_is_empty(&self) -> bool {
        self.text_snapshot.text_props_is_empty()
    }

    fn layout_text_prop_at_emacs_byte_pos(&self, pos: EmacsBytePos, name: Value) -> Option<Value> {
        self.text_snapshot.text_prop_at_emacs_byte_pos(pos, name)
    }

    fn layout_text_prop_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.text_snapshot.text_prop_at_char_pos(pos, name)
    }

    fn layout_text_prop_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.text_snapshot
            .text_prop_at_char_pos_known_possible(pos, name)
    }

    fn layout_category_symbol_property(&self, category: Value, property: Value) -> Option<Value> {
        let plist = self.lookup_category_symbol_plist(category)?;
        plist_get(plist, &property)
    }

    fn layout_category_symbol_plist(&self, category: Value) -> Option<Value> {
        self.lookup_category_symbol_plist(category)
    }

    #[cfg(test)]
    fn layout_next_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        super::record_next_text_prop_change_call_for_test();
        self.text_snapshot
            .next_text_prop_change_after_emacs_byte_pos(pos)
    }

    fn layout_next_text_prop_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .next_text_prop_boundary_after_emacs_byte_pos(pos)
    }

    fn layout_next_text_prop_boundary_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.text_snapshot
            .next_text_prop_boundary_after_char_pos(pos)
    }

    fn layout_next_single_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .next_single_text_prop_change_after_emacs_byte_pos(pos, name)
    }

    fn layout_next_single_text_prop_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .next_single_text_prop_change_after_emacs_byte_pos_bounded(pos, name, limit)
    }

    fn layout_previous_single_text_prop_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .previous_single_text_prop_change_before_emacs_byte_pos(pos, name)
    }

    fn layout_single_text_prop_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)> {
        self.text_snapshot
            .single_text_prop_unclipped_char_range(pos, name, max_len)
    }

    fn layout_next_watched_text_prop_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .next_watched_property_state_change_after_emacs_byte_pos(pos, keys)
    }

    fn layout_previous_watched_text_prop_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text_snapshot
            .previous_watched_property_state_change_before_emacs_byte_pos(pos, keys)
    }

    fn layout_text_prop_present_anywhere(&self, name: Value) -> bool {
        self.text_snapshot.text_props_has_property_anywhere(name)
    }

    fn layout_syntax_prop_free_run_end_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.text_snapshot
            .syntax_prop_free_run_end_at_char_pos(pos, cap)
    }

    fn layout_previous_syntax_prop_state_run_start_char_pos(&self, pos: CharPos0) -> CharPos0 {
        self.text_snapshot
            .previous_syntax_prop_state_run_start_at_char_pos(pos)
    }

    fn layout_overlays(&self) -> super::LayoutOverlays<'_> {
        match &self.overlays {
            SnapshotOverlays::Captured(overlays) => super::LayoutOverlays::Snapshot(overlays),
            SnapshotOverlays::Live(live) => super::LayoutOverlays::Live(live),
        }
    }

    fn layout_overlay_view_end_char(&self) -> Option<CharPos0> {
        self.overlay_view_span.map(|(_, end)| end)
    }

    fn layout_overlay_view_start_underflow(&self) -> bool {
        match &self.overlays {
            SnapshotOverlays::Captured(overlays) => overlays.overlay_view_query_underflowed(),
            SnapshotOverlays::Live(_) => false,
        }
    }

    fn layout_category_capture_missed(&self) -> bool {
        self.category_capture_missed.get()
    }

    fn layout_overlay_view_stale(&self) -> bool {
        match &self.overlays {
            SnapshotOverlays::Captured(_) => false,
            SnapshotOverlays::Live(live) => live.is_stale(),
        }
    }

    fn layout_automatic_composition_starting_at(&self, pos: CharPos0) -> Option<CharRange> {
        let index = self
            .automatic_composition_spans
            .partition_point(|range| range.start() < pos);
        self.automatic_composition_spans
            .get(index)
            .copied()
            .filter(|range| range.start() == pos)
    }

    fn layout_automatic_composition_spans(&self) -> &[CharRange] {
        &self.automatic_composition_spans
    }

    fn layout_automatic_composition_capture_end(&self) -> Option<CharPos0> {
        self.automatic_composition_capture_end
    }

    fn layout_next_automatic_composition_start(
        &self,
        pos: CharPos0,
        limit: CharPos0,
    ) -> Option<CharPos0> {
        let index = self
            .automatic_composition_spans
            .partition_point(|range| range.start() < pos);
        self.automatic_composition_spans
            .get(index)
            .map(|range| range.start())
            .filter(|start| *start < limit)
    }

    fn layout_automatic_composition_advance_px(&self, pos: CharPos0) -> Option<f32> {
        self.automatic_composition_advances.get(&pos.get()).copied()
    }
}

/// GNU `composition_gstring_width` over a whole gstring: the sum of the
/// glyph WIDTH slots, using WADJUST when the glyph carries an adjustment
/// vector (`compose-gstring-for-graphic`'s lone-mark branch stores one).
///
/// `None` for a terminal gstring (no font object): its slots are character
/// cells, and the terminal walk keeps its own `terminal.width_cols`.
fn gstring_pixel_advance(gstring: Value) -> Option<f32> {
    let slots = gstring.as_vector_data()?;
    let header_value = slots.first()?;
    let header = header_value.as_vector_data()?;
    if !header.first().is_some_and(|font| font.is_font_object()) {
        return None;
    }
    let mut total: i64 = 0;
    let mut glyphs = 0usize;
    for slot in slots.iter().skip(2) {
        let Some(glyph) = slot.as_vector_data() else {
            break;
        };
        let adjustment = glyph
            .get(9)
            .and_then(|value| value.as_vector_data()?.get(2))
            .and_then(|value| value.as_int());
        total += adjustment
            .or_else(|| glyph.get(4).and_then(|value| value.as_int()))
            .unwrap_or(0);
        glyphs += 1;
    }
    (glyphs > 0).then(|| total.max(0) as f32)
}

impl LayoutBufferSnapshot {
    /// Start positions of every automatic-composition span this snapshot
    /// captured, ascending. The leaf's post-walk coverage check uses them to
    /// prove each painted composition had a resolved gstring width (and to
    /// widen the resolution range otherwise), instead of letting the row
    /// measure the raw text as a silent fallback.
    pub(crate) fn automatic_composition_span_starts(&self) -> impl Iterator<Item = usize> + '_ {
        self.automatic_composition_spans
            .iter()
            .map(|range| range.start().get())
    }

    /// The captured automatic-composition spans as `(start, end)` char ranges,
    /// ascending.  The leaf retains the resolved widths for exactly these
    /// spans, so a later layout with unchanged composition inputs can seed
    /// them without re-entering `font-at`/`find-composition-internal`.
    pub(crate) fn automatic_composition_span_ranges(
        &self,
    ) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.automatic_composition_spans
            .iter()
            .map(|range| (range.start().get(), range.end().get()))
    }

    /// Full per-span resolution outcomes (accepted advances and rejections)
    /// produced for this snapshot's candidate spans, keyed by `(start, end)`.
    pub(crate) fn resolved_automatic_composition_resolutions(
        &self,
    ) -> &FxHashMap<(usize, usize), AutomaticCompositionResolution> {
        &self.automatic_composition_resolutions
    }

    /// Resolve every automatic composition in `resolve` to its gstring width
    /// on the evaluator thread (GNU `autocmp_chars` +
    /// `composition_gstring_width`).
    ///
    /// The snapshot owns the rule table and spans but cannot evaluate Lisp,
    /// and a prepared row job must not cross threads with live evaluator
    /// state, so the widths are resolved once, before any row walk.  A rule
    /// may shape the gstring or (for `compose-gstring-for-graphic`'s
    /// `nchars = 1` branch) only store a spacing adjustment; both contribute
    /// `LGLYPH_WADJUST` when present, exactly as `composition_gstring_width`.
    /// The search runs in the window's buffer so `font-at`, the buffer-local
    /// `auto-composition-function`, and the rule's spacing facts see the
    /// same context as a redisplay walk.
    ///
    /// `resolve` starts as the visible rows plus a line of margin; `usize::MAX`
    /// (the widened retry) resolves everything the snapshot captured.  Each
    /// resolved rule gstring is put in the evaluator's GNU-shaped-gstring
    /// cache (`composition_gstring_put_cache`), so later layouts reuse it
    /// without running the rule.
    /// `window` is the window being laid out. It supplies the fonts even when
    /// it does not display `buffer_id`, as GNU's `it->w` does.
    ///
    /// `seeded` supplies outcomes retained by the previous layout for spans
    /// whose composition inputs are unchanged; those spans skip the Lisp
    /// search entirely.
    ///
    /// Candidate spans that `auto-composition-function` rejects (`nil`) are
    /// recorded as [`AutomaticCompositionResolution::Rejected`] and pruned from
    /// `automatic_composition_spans` before the row walk so characters inside
    /// rejected candidates keep their own faces and face-boundary splits.
    pub(crate) fn resolve_automatic_composition_advances(
        &mut self,
        evaluator: &mut neovm_core::emacs_core::eval::Context,
        window: neovm_core::window::WindowId,
        buffer_id: neovm_core::buffer::BufferId,
        resolve: std::ops::Range<usize>,
        seeded: &FxHashMap<(usize, usize), AutomaticCompositionResolution>,
    ) -> usize {
        if self.automatic_composition_spans.is_empty() {
            return 0;
        }
        tracing::debug!(
            target: "neomacs_layout_engine::composition_resolver",
            spans = self.automatic_composition_spans.len(),
            resolve_start = resolve.start,
            resolve_end = resolve.end,
            "resolve automatic composition advances"
        );
        use neovm_core::emacs_core::edit_host::EditHost;
        let spans = self.automatic_composition_spans.clone();
        let mut advances = FxHashMap::default();
        let mut resolutions = FxHashMap::default();
        let mut unseeded_spans: Vec<(usize, usize)> = Vec::new();
        for span in &spans {
            let start = span.start().get();
            let end = span.end().get();
            // Resolve only what this window's rows can reach.  The
            // snapshot capture bound is several screenfuls; eagerly
            // shaping every composition there costs Lisp per span per
            // layout attempt and starved input on rich buffers.
            if !resolve.contains(&start) {
                continue;
            }
            if let Some(&resolution) = seeded.get(&(start, end)) {
                resolutions.insert((start, end), resolution);
                if let AutomaticCompositionResolution::Accepted(width) = resolution {
                    advances.insert(start, width);
                }
            } else {
                unseeded_spans.push((start, end));
            }
        }
        let misses = unseeded_spans.len();
        if !unseeded_spans.is_empty() {
            let unseeded_starts: Vec<usize> =
                unseeded_spans.iter().map(|&(start, _)| start).collect();
            let mut accepted_by_start: FxHashMap<usize, AutomaticCompositionResolution> =
                FxHashMap::default();
            let _ = evaluator.with_current_buffer_scope(buffer_id, |eval| {
                let mut font_pass = neovm_core::emacs_core::font::composition_font_pass(window);
                neovm_core::emacs_core::composite::resolve_automatic_composition_gstrings_in_buffer(
                    eval,
                    &mut font_pass,
                    &unseeded_starts,
                    |eval, start, gstring| {
                        tracing::debug!(
                            target: "neomacs_layout_engine::composition_resolver",
                            start,
                            "automatic composition span found"
                        );
                        // GNU's display path caches the rule's gstring after
                        // `autocmp_chars` (`composition_reseat_it`,
                        // src/composite.c:1410-1412), even when the rule only stored
                        // an adjustment (`compose-gstring-for-graphic`'s lone-mark
                        // branch). The next layout's search then hits
                        // `composition_get_gstring`'s cache and skips the rule.
                        let gstring = eval.composition_gstring_put_cache(gstring);
                        let outcome = match gstring_pixel_advance(gstring) {
                            Some(width) => {
                                advances.insert(start, width);
                                AutomaticCompositionResolution::Accepted(width)
                            }
                            None => AutomaticCompositionResolution::AcceptedWithoutAdvance,
                        };
                        accepted_by_start.insert(start, outcome);
                    },
                );
                Ok(Value::NIL)
            });
            for (start, end) in unseeded_spans {
                let outcome = accepted_by_start
                    .get(&start)
                    .copied()
                    .unwrap_or(AutomaticCompositionResolution::Rejected);
                resolutions.insert((start, end), outcome);
            }
        }
        // Prune candidates that `auto-composition-function` rejected so the
        // text source and row builder do not merge distinct faces across a
        // rejected candidate span. Unresolved spans outside `resolve` stay
        // intact so the post-walk coverage check can widen and retry if
        // reached.
        self.automatic_composition_spans.retain(|span| {
            !matches!(
                resolutions.get(&(span.start().get(), span.end().get())),
                Some(AutomaticCompositionResolution::Rejected)
            )
        });
        self.automatic_composition_advances = advances;
        self.automatic_composition_resolutions = resolutions;
        misses
    }
}
