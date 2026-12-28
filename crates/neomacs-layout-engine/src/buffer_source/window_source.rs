//! Buffer window source read bounds and text extraction.
//!
//! | Knob | Default | Values | Gate |
//! | --- | --- | --- | --- |
//! | `NEOMACS_EDIT_SYNC_SOURCE_BUDGET` | `on` | `off`, `on` | Copy through a known sync stop with real source lookahead, retrying locally if the walk cannot synchronize. |

use crate::neovm_bridge::{ForwardScrollMeasurement, LayoutBufferView, RustBufferAccess};
use crate::scroll_policy::{
    ForwardScroll, LineText, ScrollPolicy, count_lines_bounded, last_usable_row, line_start_above,
    line_start_below, top_margin,
};
use crate::types::{PartialBodyWalkStart, WindowKind, WindowParams};
use neovm_core::buffer::{CharLen, CharPos0, EmacsBytePos, TextPositionAnchor};
use neovm_core::window::ScrollMargin;

#[cfg(test)]
#[path = "tests/window_source_test.rs"]
mod bounded_read_tests;

#[cfg(test)]
#[path = "tests/property_keys_budget_support_test.rs"]
pub(crate) mod property_keys_budget_support;

/// Numeric source-copy policy. This carries no Lisp state and is owned by
/// one immutable layout attempt; its limit is never the semantic accessible end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BufferWindowReadBudget {
    #[default]
    WindowRows,
    /// The row budget with the geometry character allowance as a hard bound
    /// on both the newline-existence search and the copy. Reaching the
    /// allowance first makes the copied end a CHARACTER HORIZON (not EOB)
    /// that the caller extends by re-acquiring; finding the rows first keeps
    /// the plain [`Self::WindowRows`] semantics.
    WindowRowsWithin(CharLen),
    /// Character horizon capped at two preserved physical newlines past
    /// `measurement_stop_after` when present (initial GUI `ViewportCharHorizon`
    /// probes such as `PixelsUntil` / `PixelsGeometryUntil`). Retries promote
    /// to uncapped [`Self::WindowChars`] via `WindowTextReadBudget::grow`.
    WindowCharsWithinStop(CharLen),
    WindowChars(CharLen),
    SyncStop(crate::types::LayoutCharPos0),
    AccessibleEnd,
}

/// Why the copied bytes end; the real accessible end remains independent.
/// No shared runtime state is retained by this attempt-owned numeric witness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BufferWindowReadBoundary {
    AccessibleEnd,
    /// Explicit `TextExtent` measurement stop (`TO < ZV`), distinct from the
    /// buffer's real narrowed `ZV`. Ordinary runs stop here while complete
    /// compositions/display elements still read up to real `ZV`.
    MeasurementEnd(CharPos0),
    #[default]
    WindowRows,
    WindowChars(CharPos0),
    SyncHorizon,
}

impl BufferWindowReadBoundary {
    /// Exclusive copied-source end; this is never the buffer's semantic ZV.
    pub(crate) const fn acquisition_end(self) -> Option<CharPos0> {
        match self {
            Self::WindowChars(end) | Self::MeasurementEnd(end) => Some(end),
            Self::AccessibleEnd | Self::WindowRows | Self::SyncHorizon => None,
        }
    }

    /// Whether the copy can end INSIDE a physical line. The row and sync
    /// bounds always cut after a real newline, and the accessible end is the
    /// buffer's own last line, so only a character horizon can slice one.
    pub(crate) const fn is_character_horizon(self) -> bool {
        matches!(self, Self::WindowChars(_))
    }

    #[inline]
    pub(crate) fn exhausts_window_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
        accessible_end: i64,
    ) -> bool {
        matches!(self, Self::WindowChars(_)) && byte_idx >= bytes_read && charpos < accessible_end
    }

    /// Defense-in-depth horizon check for `WindowRows`: if a walk ever
    /// exhausts its row-bounded slice while more buffer text remains AND the
    /// viewport still has visible rows to fill (e.g. a collapsed newline),
    /// retry instead of fabricating a premature EOB.
    #[inline]
    pub(crate) fn exhausts_row_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
        accessible_end: i64,
    ) -> bool {
        matches!(self, Self::WindowRows) && byte_idx >= bytes_read && charpos < accessible_end
    }

    #[inline]
    pub(crate) fn exhausts_sync_horizon(
        self,
        byte_idx: usize,
        bytes_read: usize,
        charpos: i64,
        accessible_end: i64,
    ) -> bool {
        matches!(self, Self::SyncHorizon) && byte_idx >= bytes_read && charpos < accessible_end
    }
}

#[cfg(test)]
pub(crate) static WINDOW_SOURCE_READ_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
thread_local! {
    static SYNC_SOURCE_BUDGET_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
    static SYNC_SOURCE_BUDGET_RETRIES: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
    static SYNC_SOURCE_BUDGET_HORIZON_READS: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Force the numeric source budget on this thread (tests only).
#[cfg(test)]
pub(crate) fn set_sync_source_budget_for_test(enabled: Option<bool>) {
    SYNC_SOURCE_BUDGET_OVERRIDE.with(|cell| cell.set(enabled));
}

#[cfg(test)]
pub(crate) fn reset_sync_source_budget_retries_for_test() {
    SYNC_SOURCE_BUDGET_RETRIES.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn sync_source_budget_retries_for_test() -> u64 {
    SYNC_SOURCE_BUDGET_RETRIES.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn record_sync_source_budget_retry_for_test() {
    SYNC_SOURCE_BUDGET_RETRIES.with(|cell| cell.set(cell.get() + 1));
}

/// Test-only numeric witness: count actual artificial source copies, not
/// merely request admissions or a process flag. Thread-local only for test
/// isolation; no Lisp references or production state are retained.
#[cfg(test)]
pub(crate) fn reset_sync_source_budget_horizon_reads_for_test() {
    SYNC_SOURCE_BUDGET_HORIZON_READS.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn sync_source_budget_horizon_reads_for_test() -> u64 {
    SYNC_SOURCE_BUDGET_HORIZON_READS.with(std::cell::Cell::get)
}

/// Pure numeric knob parser: absence alone selects the unset default.
/// It retains no Lisp state, environment mutation or mutable cache. Independent
/// mutators may call it concurrently; the existing OnceLock publishes policy.
fn parse_sync_source_budget(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(value) = value else {
        return true;
    };
    value.to_str().is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "on" | "1" | "true" | "yes"
        )
    })
}

/// Process-read flag with no Lisp or layout state. OnceLock publishes it for
/// concurrent readers; every source bound and retry belongs to one attempt.
#[inline]
pub(crate) fn sync_source_budget_enabled() -> bool {
    #[cfg(test)]
    if let Some(enabled) = SYNC_SOURCE_BUDGET_OVERRIDE.with(std::cell::Cell::get) {
        return enabled;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        parse_sync_source_budget(std::env::var_os("NEOMACS_EDIT_SYNC_SOURCE_BUDGET").as_deref())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferWindowSource {
    window_start: i64,
    text_start_byte: usize,
    bytes_read: usize,
    point_charpos: i64,
    accessible_start: i64,
    accessible_end: TextPositionAnchor,
    walk_end: i64,
    read_boundary: BufferWindowReadBoundary,
}

impl BufferWindowSource {
    pub(crate) const fn read_boundary(self) -> BufferWindowReadBoundary {
        self.read_boundary
    }

    pub(crate) const fn window_start(self) -> i64 {
        self.window_start
    }

    pub(crate) const fn text_start_byte(self) -> usize {
        self.text_start_byte
    }

    pub(crate) const fn bytes_read(self) -> usize {
        self.bytes_read
    }

    pub(crate) const fn point_charpos(self) -> i64 {
        self.point_charpos
    }

    pub(crate) const fn accessible_start(self) -> i64 {
        self.accessible_start
    }

    pub(crate) const fn accessible_end(self) -> i64 {
        self.accessible_end.char_pos().get() as i64
    }

    pub(crate) const fn walk_end(self) -> i64 {
        self.walk_end
    }

    pub(crate) const fn accessible_end_position(self) -> TextPositionAnchor {
        self.accessible_end
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BufferWindowSourceRequest {
    requested_window_start: i64,
    previous_viewport: Option<PreviousViewportEvidence>,
    point_charpos: i64,
    accessible_start: i64,
    accessible_end: i64,
    measurement_end: Option<i64>,
    measurement_stop_after: Option<i64>,
    max_rows: usize,
    /// Physical lines the viewport copy may include. Scroll margin stays on
    /// `max_rows` (the frame font). A shorter face needs more lines to reach
    /// the same pixel bottom, so the copy can be wider than `max_rows`.
    body_read_rows: usize,
    read_budget: BufferWindowReadBudget,
    kind: WindowKind,
    scroll_policy: ScrollPolicy,
    scroll_margin: ScrollMargin,
    wrap_mode: crate::types::LineWrapMode,
}

/// A viewport start after GNU's scrolling/recentering policy has selected it.
///
/// Keeping this distinct from `WindowParams::window_start` prevents a row
/// walk from silently choosing a start that was never committed to the live
/// window (and therefore never reached `window-scroll-functions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResolvedWindowStart(i64);

impl ResolvedWindowStart {
    pub(crate) const fn from_layout_charpos(charpos: i64) -> Self {
        Self(charpos)
    }

    pub(crate) const fn get(self) -> i64 {
        self.0
    }
}

/// Display evidence retained from the previous accepted layout.
///
/// This is deliberately evidence, not a viewport decision: an exclusive
/// visible end can prove positions before it visible and positions after it
/// hidden, but equality at accessible EOB is ambiguous.  The EOB cursor lives
/// at the insertion boundary after the last character, so only the current
/// rendered cursor row can decide whether it is still visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreviousViewportEvidence {
    visible_end_exclusive: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviousViewportPointRelation {
    /// No accepted previous layout describes this viewport.
    Unknown,
    /// Point is strictly inside the previous visible buffer span.
    Visible,
    /// Point equals both the previous exclusive end and accessible EOB.
    /// Defer to the current layout's exact cursor-row measurement.
    NeedsMeasuredLayout,
    /// Point is at or below the first position outside the previous span.
    Below { visible_end_exclusive: i64 },
}

/// Pre-layout viewport start resolution plan for a leaf window.
///
/// Mirrors GNU `try_scrolling`'s fast-path vs display-row-iterator boundary:
/// - `Resolved(start)`: source-line arithmetic was exact (`LineWrapMode::Truncate`
///   with no display-row collapse in the backward scroll / top-margin span, or
///   no backward scroll / top-margin check was needed).
/// - `BackwardByDisplayRows(plan)`: point is above `window_start` or may lie
///   inside the top `scroll-margin`, and either `LineWrapMode::Wrap` is active
///   or the relevant buffer span contains display-row collapse (`invisible`,
///   replacing `display`, `selective-display`), so both the `scroll-margin` /
///   `scroll-conservatively` distance measurement and the backward
///   `window-start` placement must use visible display rows
///   (`src/xdisp.c:19579-19661`), not raw buffer newlines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowStartPlan {
    Resolved(ResolvedWindowStart),
    BackwardByDisplayRows(BackwardDisplayScrollPlan),
}

/// Parameters for resolving a backward scroll or top `scroll-margin` check via
/// visible display-row motion when lines can wrap or collapse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackwardDisplayScrollPlan {
    pub(crate) window_start: i64,
    pub(crate) point_charpos: i64,
    pub(crate) accessible_start: i64,
    pub(crate) max_rows: usize,
    pub(crate) scroll_margin: ScrollMargin,
    pub(crate) scroll_policy: ScrollPolicy,
    /// Raw-line fallback if display-row motion is unavailable (e.g.
    /// `ExhaustionSnapshot`).
    pub(crate) fallback: ResolvedWindowStart,
}

impl BufferWindowSourceRequest {
    pub(crate) fn from_window_params(params: &WindowParams, max_rows: usize) -> Self {
        let mut request = Self::new(
            params.window_start_charpos().get(),
            params.previous_visible_end_charpos().map(|pos| pos.get()),
            params.point_charpos().get(),
            params.accessible_start_charpos().get(),
            params.accessible_end_charpos().get(),
            max_rows,
            params.kind,
            ScrollPolicy::from_window_params(params),
            params.scroll_margin,
        );
        request.wrap_mode = params.wrap_mode;
        request.measurement_end = params
            .measurement_end_charpos
            .map(|end| end.get().clamp(params.buffer_begv, params.buffer_size));
        request.measurement_stop_after = params
            .measurement_stop_after_charpos
            .map(|stop| stop.get().clamp(params.buffer_begv, params.buffer_size));
        if params.source_extent == crate::types::WindowSourceExtent::AccessibleEnd {
            request.read_budget = BufferWindowReadBudget::AccessibleEnd;
        }
        request
    }

    /// Build a source request for an incremental partial walk without changing
    /// semantic window state.  [`Self::read_exact_into`] consumes the typed
    /// walk start directly, while point and every other display dependency
    /// remain sourced from the authoritative [`WindowParams`] snapshot.
    pub(crate) fn for_partial_walk(
        params: &WindowParams,
        walk_start: PartialBodyWalkStart,
        max_rows: usize,
    ) -> Self {
        let mut request = Self::from_window_params(params, max_rows);
        request.requested_window_start = walk_start.get();
        request
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        requested_window_start: i64,
        previous_visible_end: Option<i64>,
        point_charpos: i64,
        accessible_start: i64,
        accessible_end: i64,
        max_rows: usize,
        kind: WindowKind,
        scroll_policy: ScrollPolicy,
        scroll_margin: ScrollMargin,
    ) -> Self {
        Self {
            requested_window_start,
            previous_viewport: previous_visible_end.map(|visible_end_exclusive| {
                PreviousViewportEvidence {
                    visible_end_exclusive,
                }
            }),
            point_charpos,
            accessible_start,
            accessible_end,
            measurement_end: None,
            measurement_stop_after: None,
            max_rows,
            body_read_rows: max_rows,
            read_budget: BufferWindowReadBudget::WindowRows,
            kind,
            scroll_policy,
            scroll_margin,
            wrap_mode: crate::types::LineWrapMode::Truncate,
        }
    }

    /// Widen the viewport copy without changing the scroll-margin row count.
    ///
    /// `max_rows` stays the frame-font count. A shorter face needs more
    /// physical lines to reach the same pixel bottom.
    pub(crate) fn with_body_read_rows(mut self, rows: usize) -> Self {
        self.body_read_rows = rows.max(self.max_rows);
        self
    }

    /// Limit only copied bytes for a previously admitted sync walk. Keep the
    /// real point, accessible end, and display-row geometry untouched.
    pub(crate) fn with_sync_stop(mut self, stop: crate::types::LayoutCharPos0) -> Self {
        self.read_budget = BufferWindowReadBudget::SyncStop(stop);
        self
    }

    /// Limit acquisition only. GNU's iterator still observes the real ZV;
    /// exhausting this attempt requires more source, never an EOB glyph.
    pub(crate) fn with_window_chars(mut self, chars: CharLen) -> Self {
        self.read_budget = BufferWindowReadBudget::WindowChars(chars);
        self
    }

    /// Character horizon for initial GUI `ViewportCharHorizon` queries that
    /// also honors `measurement_stop_after` (+2 preserved physical newlines)
    /// when present, falling back to the character allowance if fewer than two
    /// preserved newlines exist past the stop.
    pub(crate) fn with_window_chars_within_stop(mut self, chars: CharLen) -> Self {
        self.read_budget = BufferWindowReadBudget::WindowCharsWithinStop(chars);
        self
    }

    /// Bound a viewport read's ROW search by the geometry character
    /// allowance (`(rows + 2) x columns`, the same allowance the query path
    /// copies outright). The copy still ends after the Nth preserved newline
    /// when that comes first — a newline-free or extremely long tail stops at
    /// the allowance instead of walking and copying to ZV, and the copied end
    /// becomes a `WindowChars` horizon the caller extends if the walk needs
    /// more source.
    pub(crate) fn with_window_rows_within(mut self, chars: CharLen) -> Self {
        self.read_budget = BufferWindowReadBudget::WindowRowsWithin(chars);
        self
    }

    fn previous_viewport_point_relation(self) -> PreviousViewportPointRelation {
        let Some(previous) = self.previous_viewport else {
            return PreviousViewportPointRelation::Unknown;
        };
        let end = previous.visible_end_exclusive;
        if self.point_charpos < end {
            PreviousViewportPointRelation::Visible
        } else if self.point_charpos == end && self.point_charpos == self.accessible_end {
            PreviousViewportPointRelation::NeedsMeasuredLayout
        } else {
            PreviousViewportPointRelation::Below {
                visible_end_exclusive: end,
            }
        }
    }

    /// Select the viewport start without producing rows or copying text.
    ///
    /// Redisplay uses this preflight before entering Lisp so the selected
    /// value can be committed at GNU's leaf-local scroll-hook boundary.
    /// Callers with mutable evaluator access should prefer [`Self::resolve_plan`]
    /// so backward scrolls across `invisible` / replacing `display` regions use
    /// visible display-row motion rather than raw buffer newlines.
    #[cfg(test)]
    pub(crate) fn resolve<B: LayoutBufferView>(
        self,
        access: &RustBufferAccess<'_, B>,
    ) -> ResolvedWindowStart {
        match self.resolve_plan(access) {
            WindowStartPlan::Resolved(start) => start,
            WindowStartPlan::BackwardByDisplayRows(plan) => plan.fallback,
        }
    }

    /// Resolve the pre-layout viewport start, or explicitly hand off backward
    /// scrolling / top-margin measurement to display-row motion when lines can
    /// wrap (`LineWrapMode::Wrap`) or the relevant span contains display-row
    /// collapse (`invisible`, replacing `display`, `selective-display`).
    pub(crate) fn resolve_plan<B: LayoutBufferView>(
        self,
        access: &RustBufferAccess<'_, B>,
    ) -> WindowStartPlan {
        let requested = self
            .requested_window_start
            .clamp(self.accessible_start, self.accessible_end);
        let window_start = self.effective_initial_window_start(requested, access);
        let margin = top_margin(self.max_rows, self.scroll_margin);

        if self.point_charpos >= self.accessible_start
            && self.backward_scroll_needs_display_rows(window_start, margin, access)
        {
            let forward_measurement = self.forward_scroll_measurement(requested, access);
            let fallback = ResolvedWindowStart(
                self.resolve_window_start_with_measurement(access, forward_measurement),
            );
            return WindowStartPlan::BackwardByDisplayRows(BackwardDisplayScrollPlan {
                window_start,
                point_charpos: self.point_charpos,
                accessible_start: self.accessible_start,
                max_rows: self.max_rows,
                scroll_margin: self.scroll_margin,
                scroll_policy: self.scroll_policy,
                fallback,
            });
        }

        let measurement = self.forward_scroll_measurement(requested, access);
        WindowStartPlan::Resolved(ResolvedWindowStart(
            self.resolve_window_start_with_measurement(access, measurement),
        ))
    }

    /// Resolve only the forward-scroll branch after a display-row top-margin
    /// check proved `point >= scroll_margin_pos`.
    pub(crate) fn resolve_forward_only<B: LayoutBufferView>(
        self,
        window_start: i64,
        access: &RustBufferAccess<'_, B>,
    ) -> ResolvedWindowStart {
        let requested = self
            .requested_window_start
            .clamp(self.accessible_start, self.accessible_end);
        let measurement = self.forward_scroll_measurement(requested, access);
        ResolvedWindowStart(
            self.forward_scroll_window_start(window_start, measurement, access)
                .unwrap_or(window_start),
        )
    }

    fn backward_scroll_needs_display_rows<B: LayoutBufferView>(
        self,
        window_start: i64,
        margin: i64,
        access: &RustBufferAccess<'_, B>,
    ) -> bool {
        // Compute the backward placement probe lazily so normal redraws with
        // `point >= window_start` and `margin == 0` perform zero backward line
        // scans.
        let probe_start = || {
            let placement_probe_lines = margin
                .max((self.max_rows as i64 / 2).max(0))
                .max(self.scroll_policy.search_limit_lines())
                .saturating_add(1);
            self.line_start_above_point(placement_probe_lines, access)
        };

        if self.point_charpos < window_start {
            // Wrapped lines can split a single logical line across multiple
            // display rows, so both distance measurement and backward placement
            // must walk display rows rather than raw buffer newlines.
            match self.wrap_mode {
                crate::types::LineWrapMode::Wrap => return true,
                crate::types::LineWrapMode::Truncate => {}
            }
            let span_end = if margin > 0 {
                line_start_below(window_start, margin, self.accessible_end, access)
            } else {
                window_start
            };
            return access.forward_scroll_measurement(probe_start(), span_end)
                == ForwardScrollMeasurement::DisplayRowsRequired;
        }

        if margin <= 0 || window_start <= self.accessible_start {
            return false;
        }

        // Point is at or past `window_start` with a non-zero top scroll-margin.
        // If the previous viewport already proved point sits below the screen,
        // it cannot be inside the top margin.
        if matches!(
            self.previous_viewport_point_relation(),
            PreviousViewportPointRelation::Below { .. }
        ) {
            return false;
        }

        let raw_within_margin =
            count_lines_bounded(window_start, self.point_charpos, margin, access).0 < margin;
        if raw_within_margin {
            // Under `LineWrapMode::Wrap`, fewer than `margin` raw newlines can
            // still span >= `margin` wrapped display rows (avoiding a false
            // scroll), or require display-row backward placement if point is
            // genuinely inside the top margin.
            match self.wrap_mode {
                crate::types::LineWrapMode::Wrap => return true,
                crate::types::LineWrapMode::Truncate => {}
            }
            let span_end = line_start_below(window_start, margin, self.accessible_end, access)
                .max(self.point_charpos);
            return access.forward_scroll_measurement(probe_start(), span_end)
                == ForwardScrollMeasurement::DisplayRowsRequired;
        }

        // Raw newline count >= margin. Line wrapping only increases display
        // rows relative to raw newlines, so only display-row collapse
        // (`invisible`, replacing `display`, `selective-display`) can place
        // point inside the top margin here.
        access.forward_scroll_measurement(window_start, self.point_charpos)
            == ForwardScrollMeasurement::DisplayRowsRequired
    }

    fn effective_initial_window_start(
        self,
        requested: i64,
        text: &(impl LineText + ?Sized),
    ) -> i64 {
        let mut window_start = requested.max(self.accessible_start);
        if window_start > self.accessible_start {
            let remaining_chars = self.accessible_end - window_start;
            if remaining_chars < self.max_rows as i64 && self.accessible_end > self.max_rows as i64
            {
                window_start = self.line_start_above_point((self.max_rows as i64 / 2).max(1), text);
            }
        }
        window_start
    }

    fn forward_scroll_measurement<B: LayoutBufferView>(
        self,
        window_start: i64,
        access: &RustBufferAccess<'_, B>,
    ) -> ForwardScrollMeasurement {
        let scan_start = match self.previous_viewport_point_relation() {
            PreviousViewportPointRelation::Visible
            | PreviousViewportPointRelation::NeedsMeasuredLayout => {
                return ForwardScrollMeasurement::SourceLineEstimate;
            }
            PreviousViewportPointRelation::Below {
                visible_end_exclusive,
            } => visible_end_exclusive,
            PreviousViewportPointRelation::Unknown => window_start,
        };
        if self.point_charpos <= scan_start {
            return ForwardScrollMeasurement::SourceLineEstimate;
        }

        access.forward_scroll_measurement(scan_start, self.point_charpos)
    }

    /// Exclusive walk end: `measurement_end` when a `TextExtent` query bounds
    /// the walk before `ZV`, otherwise real `accessible_end` (`ZV`).
    const fn walk_end(self) -> i64 {
        match self.measurement_end {
            Some(end) => end,
            None => self.accessible_end,
        }
    }

    /// Treat the requested start as authoritative, clamped only to the live
    /// accessible range (or explicit `TextExtent` measurement stop). Used by
    /// synchronous queries, incremental partial walks, and GNU's explicit
    /// `force_start` branch.
    pub(crate) fn resolve_exact(self) -> ResolvedWindowStart {
        ResolvedWindowStart(
            self.requested_window_start
                .clamp(self.accessible_start, self.walk_end()),
        )
    }

    /// Read from an already-resolved partial-layout boundary.
    ///
    /// Incremental replay computes the exact first character that must be
    /// relaid. Applying normal viewport scrolling/recentering to that boundary
    /// would change the requested source range and duplicate retained rows.
    pub(crate) fn read_exact_into<B: LayoutBufferView>(
        self,
        access: &RustBufferAccess<'_, B>,
        out: &mut Vec<u8>,
    ) -> BufferWindowSource {
        self.read_resolved_into(self.resolve_exact(), access, out)
    }

    /// Read from a viewport decision already committed by the coordinator.
    pub(crate) fn read_resolved_into<B: LayoutBufferView>(
        self,
        window_start: ResolvedWindowStart,
        access: &RustBufferAccess<'_, B>,
        out: &mut Vec<u8>,
    ) -> BufferWindowSource {
        self.read_from_resolved_start(window_start.get(), access, out)
    }

    /// Build a zero-read [`BufferWindowSource`] for `CursorOnlyReplay`, which
    /// installs retained body rows verbatim and never walks `text_buf`.
    /// Preserves `window_start`, `point_charpos`, `accessible_start`,
    /// `accessible_end`, and `walk_end` without scanning newlines/properties
    /// or copying buffer text.
    pub(crate) fn metadata_without_read<B: LayoutBufferView>(
        self,
        window_start: ResolvedWindowStart,
        access: &RustBufferAccess<'_, B>,
    ) -> BufferWindowSource {
        let walk_end = self.walk_end();
        let read_boundary = match self.measurement_end {
            Some(end) if end < self.accessible_end => {
                BufferWindowReadBoundary::MeasurementEnd(CharPos0::new(end.max(0) as usize))
            }
            _ => BufferWindowReadBoundary::AccessibleEnd,
        };
        BufferWindowSource {
            window_start: window_start.get(),
            text_start_byte: 0,
            bytes_read: 0,
            point_charpos: self.point_charpos,
            accessible_start: self.accessible_start,
            accessible_end: TextPositionAnchor::new(
                CharPos0::new(self.accessible_end.max(0) as usize),
                EmacsBytePos::new(access.zv().max(0) as usize),
            ),
            walk_end,
            read_boundary,
        }
    }

    fn read_from_resolved_start<B: LayoutBufferView>(
        self,
        window_start: i64,
        access: &RustBufferAccess<'_, B>,
        out: &mut Vec<u8>,
    ) -> BufferWindowSource {
        #[cfg(test)]
        WINDOW_SOURCE_READ_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let walk_end = self.walk_end();
        let text_start_byte = access.charpos_to_bytepos(window_start) as usize;
        let read_chars = walk_end - window_start + 1;
        let mut read_boundary = match self.measurement_end {
            Some(end) if end < self.accessible_end => {
                BufferWindowReadBoundary::MeasurementEnd(CharPos0::new(end.max(0) as usize))
            }
            _ => BufferWindowReadBoundary::AccessibleEnd,
        };
        let bytes_read = if read_chars <= 0 {
            out.clear();
            0
        } else {
            let text_end = (window_start + read_chars).min(walk_end);
            let byte_to = access.charpos_to_bytepos(text_end);
            let (bounded_to, boundary) =
                self.bounded_read_end(window_start, text_start_byte, byte_to, access);
            if let Some(boundary) = boundary {
                read_boundary = boundary;
            }
            access.copy_text(text_start_byte as i64, bounded_to, out);
            out.len()
        };

        #[cfg(test)]
        if read_boundary == BufferWindowReadBoundary::SyncHorizon {
            SYNC_SOURCE_BUDGET_HORIZON_READS.with(|cell| cell.set(cell.get() + 1));
        }

        BufferWindowSource {
            window_start,
            text_start_byte,
            bytes_read,
            point_charpos: self.point_charpos,
            accessible_start: self.accessible_start,
            accessible_end: TextPositionAnchor::new(
                CharPos0::new(self.accessible_end.max(0) as usize),
                EmacsBytePos::new(access.zv().max(0) as usize),
            ),
            walk_end,
            read_boundary,
        }
    }

    /// Exclusive byte end this acquisition may copy, and the boundary that
    /// end witnesses (`None` means the real accessible end).
    ///
    /// Count only source newlines that no replacement or invisibility
    /// property can consume. Wrapping and inserted strings add rows;
    /// face-only overlays do not force a full-buffer copy. Selective display
    /// still needs the unrestricted source walk.
    fn bounded_read_end<B: LayoutBufferView>(
        self,
        window_start: i64,
        text_start_byte: usize,
        byte_to: i64,
        access: &RustBufferAccess<'_, B>,
    ) -> (i64, Option<BufferWindowReadBoundary>) {
        let accessible_end = self.accessible_end.max(0) as usize;
        match self.read_budget {
            BufferWindowReadBudget::AccessibleEnd => (byte_to, None),
            BufferWindowReadBudget::WindowCharsWithinStop(chars) => {
                let end = (window_start.max(0) as usize)
                    .saturating_add(chars.get().max(1))
                    .min(accessible_end);
                let char_limit_byte = access.charpos_to_bytepos(end as i64).min(byte_to);
                if crate::neovm_bridge::buffer_selective_display(access.view()) == 0
                    && let Some(stop) = self.measurement_stop_after
                {
                    let stop_byte = access
                        .charpos_to_bytepos(stop.clamp(window_start, self.accessible_end))
                        .max(text_start_byte as i64);
                    if stop_byte < char_limit_byte
                        && let Some(stop_end) = access
                            .find_nth_preserved_newline_within(stop_byte, char_limit_byte, 2)
                            .map(|cap| cap.min(byte_to))
                        && stop_end < char_limit_byte
                    {
                        return (
                            stop_end,
                            (stop_end < byte_to).then_some(BufferWindowReadBoundary::WindowRows),
                        );
                    }
                }
                (
                    char_limit_byte,
                    (end < accessible_end)
                        .then(|| BufferWindowReadBoundary::WindowChars(CharPos0::new(end))),
                )
            }
            BufferWindowReadBudget::WindowChars(chars) => {
                let end = (window_start.max(0) as usize)
                    .saturating_add(chars.get().max(1))
                    .min(accessible_end);
                (
                    access.charpos_to_bytepos(end as i64),
                    (end < accessible_end)
                        .then(|| BufferWindowReadBoundary::WindowChars(CharPos0::new(end))),
                )
            }
            BufferWindowReadBudget::WindowRows
            | BufferWindowReadBudget::WindowRowsWithin(_)
            | BufferWindowReadBudget::SyncStop(_) => {
                if crate::neovm_bridge::buffer_selective_display(access.view()) != 0 {
                    return (byte_to, None);
                }
                let (scan_from, newlines, row_boundary) = match self.read_budget {
                    BufferWindowReadBudget::SyncStop(stop) => (
                        access.charpos_to_bytepos(
                            (stop.get() as i64).clamp(window_start, self.accessible_end),
                        ),
                        2,
                        BufferWindowReadBoundary::SyncHorizon,
                    ),
                    _ => (
                        text_start_byte as i64,
                        self.body_read_rows + 2,
                        BufferWindowReadBoundary::WindowRows,
                    ),
                };
                // The geometry character allowance bounds the line-existence
                // query AND the copy. Without one, the query runs to the
                // accessible end, exactly as before.
                let (scan_limit, allowance_end) = match self.read_budget {
                    BufferWindowReadBudget::WindowRowsWithin(chars) => {
                        let end = (window_start.max(0) as usize)
                            .saturating_add(chars.get().max(1))
                            .min(accessible_end);
                        (
                            access.charpos_to_bytepos(end as i64),
                            (end < accessible_end).then_some(CharPos0::new(end)),
                        )
                    }
                    _ => (byte_to, None),
                };
                // When a measurement query carries `measurement_stop_after_charpos`
                // (e.g. `pixels_backward` stopping after `origin`), keep two
                // preserved physical newlines past that stop so the final visual
                // row completes with real source, without copying hundreds of
                // lines beyond the stop.
                let stop_cap = if !matches!(self.read_budget, BufferWindowReadBudget::SyncStop(_))
                    && let Some(stop) = self.measurement_stop_after
                {
                    let stop_byte = access
                        .charpos_to_bytepos(stop.clamp(window_start, self.accessible_end))
                        .max(text_start_byte as i64);
                    if stop_byte < scan_limit {
                        access
                            .find_nth_preserved_newline_within(stop_byte, scan_limit, 2)
                            .map(|end| end.min(byte_to))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let effective_limit = stop_cap.map_or(scan_limit, |cap| cap.min(scan_limit));
                // Keep two preserved physical newlines AFTER the stop, not
                // just bytes through stop. Prefix/replacement/bidi lookahead
                // still sees real source, and the exact row transition decides
                // synchronization. Hazardous newlines are skipped by access.
                match access.find_nth_preserved_newline_within(scan_from, effective_limit, newlines)
                {
                    // The rows exist inside the bound: cut after the real
                    // newline, the pre-existing row-budget semantics.
                    Some(end) => {
                        let end = end.min(byte_to);
                        (end, (end < byte_to).then_some(row_boundary))
                    }
                    // Fewer preserved newlines than the rows need. If
                    // `measurement_stop_after` capped the scan, stop there
                    // (the walk will terminate right after `stop_after`);
                    // otherwise fall back to the allowance or accessible tail.
                    None => match stop_cap {
                        Some(end) => (end, (end < byte_to).then_some(row_boundary)),
                        None => match allowance_end {
                            Some(end) => (
                                scan_limit.min(byte_to),
                                Some(BufferWindowReadBoundary::WindowChars(end)),
                            ),
                            None => (byte_to, None),
                        },
                    },
                }
            }
        }
    }

    #[cfg(test)]
    fn resolve_window_start(self, text: impl LineText) -> i64 {
        self.resolve_window_start_with_measurement(
            &text,
            ForwardScrollMeasurement::SourceLineEstimate,
        )
    }

    fn resolve_window_start_with_measurement(
        self,
        text: &(impl LineText + ?Sized),
        forward_measurement: ForwardScrollMeasurement,
    ) -> i64 {
        let window_start = self.effective_initial_window_start(self.requested_window_start, text);

        if self.point_charpos >= self.accessible_start
            && self.point_is_above_top_margin(window_start, text)
        {
            let adjusted = self.backward_scroll_window_start(window_start, text);
            tracing::debug!(
                "layout_window_rust: adjusted window_start {} -> {} (point={})",
                self.requested_window_start,
                adjusted,
                self.point_charpos
            );
            return adjusted;
        }

        if let Some(adjusted) =
            self.forward_scroll_window_start(window_start, forward_measurement, text)
        {
            tracing::debug!(
                "layout_window_rust: forward-adjusted window_start {} -> {} (point={})",
                self.requested_window_start,
                adjusted,
                self.point_charpos,
            );
            return adjusted;
        }

        window_start
    }

    /// Whether point sits above the top scroll-margin row, which is where GNU
    /// starts scrolling backward — not at the window start itself (its
    /// `PT < CHARPOS (scroll_margin_pos)` test, src/xdisp.c:19580).
    fn point_is_above_top_margin(self, window_start: i64, text: &(impl LineText + ?Sized)) -> bool {
        if self.point_charpos < window_start {
            return true;
        }
        if window_start <= self.accessible_start {
            return false;
        }
        let margin = top_margin(self.max_rows, self.scroll_margin);
        margin > 0 && count_lines_bounded(window_start, self.point_charpos, margin, text).0 < margin
    }

    /// New window start when point moved UP out of the window, per GNU
    /// `try_scrolling`'s backward branch (src/xdisp.c:19558-19613).
    ///
    /// Minimal scrolling puts point on the top scroll-margin row; a jump too
    /// far for the policy falls back to `recenter:`.
    fn backward_scroll_window_start(
        self,
        window_start: i64,
        text: &(impl LineText + ?Sized),
    ) -> i64 {
        let margin = top_margin(self.max_rows, self.scroll_margin);
        let scroll_margin_pos = if margin > 0 {
            line_start_below(window_start, margin, self.accessible_end, text)
        } else {
            window_start
        };
        let (lines_back, bounded) = count_lines_bounded(
            self.point_charpos,
            scroll_margin_pos,
            self.scroll_policy.search_limit_lines(),
            text,
        );
        let lines_above_point = self.scroll_policy.backward_scroll(
            lines_back,
            bounded,
            self.max_rows,
            self.scroll_margin,
        );
        self.line_start_above_point(lines_above_point, text)
    }

    /// New window start when point sits below the window, per GNU
    /// `try_scrolling` (src/xdisp.c:19359). `None` when point is already on
    /// screen or this pass must not scroll.
    ///
    /// The distance below the window is measured from `previous_visible_end`,
    /// the only display-accurate fact available before laying out. Without it
    /// this falls back to counting BUFFER lines from the window start, which is
    /// exact only when nothing wraps and nothing is hidden.
    ///
    /// Under-scrolling is safe: the visibility retry measures real display rows
    /// and finishes the job. Over-scrolling is not — point ends up visible, so
    /// nothing corrects it — which is why the trigger uses the measured end
    /// rather than a line count that grows with every hidden line.
    fn forward_scroll_window_start(
        self,
        window_start: i64,
        measurement: ForwardScrollMeasurement,
        text: &(impl LineText + ?Sized),
    ) -> Option<i64> {
        if self.kind.is_minibuffer() {
            return None;
        }
        // A non-minibuffer window laid out at a degenerate (<= 1 row) height is a
        // transient/probe state — e.g. an intermediate pass while a child-frame
        // (posframe) or frame resize is in flight. Its viewport is too small to
        // estimate a real scroll from: every point past the first row looks "far
        // below", so this would scroll window_start to point. That scrolled start
        // then PERSISTS and corrupts the real (tall) window (the Doom dashboard
        // banner scrolls off when `SPC SPC` opens find-file). GNU never scrolls
        // an editing window from such a state.
        if self.max_rows <= 1 {
            return None;
        }
        match self.wrap_mode {
            // Truncated lines cannot wrap, so buffer-line arithmetic matches
            // GNU's truncated fast path (`src/xdisp.c:21210-21221`).
            crate::types::LineWrapMode::Truncate => {}
            // Wrapped lines can split one logical line across multiple display
            // rows, so both `ForwardScroll::Advance` (`line_start_below`) and
            // `ForwardScroll::Recenter` (`line_start_above_point`) would jump
            // full logical lines instead of display rows. Defer wrapped forward
            // scrolling to the measured display-row retry in
            // `display_text_window_row_lifecycle`.
            crate::types::LineWrapMode::Wrap => return None,
        }

        let bottom_row = last_usable_row(self.max_rows, self.scroll_margin);
        let (point_row, bounded) = match self.previous_viewport_point_relation() {
            // Point was on screen last time. Any scroll it still needs is one
            // the bottom scroll-margin asks for, and only real display rows can
            // measure that — leave it to the visibility retry.
            PreviousViewportPointRelation::Visible
            | PreviousViewportPointRelation::NeedsMeasuredLayout => return None,
            PreviousViewportPointRelation::Below {
                visible_end_exclusive: end,
            } => {
                if measurement == ForwardScrollMeasurement::DisplayRowsRequired {
                    return None;
                }
                let (extra_lines, bounded) = count_lines_bounded(
                    end,
                    self.point_charpos,
                    self.scroll_policy.search_limit_lines(),
                    text,
                );
                (self.max_rows as i64 + extra_lines, bounded)
            }
            PreviousViewportPointRelation::Unknown => {
                if measurement == ForwardScrollMeasurement::DisplayRowsRequired {
                    return None;
                }
                count_lines_bounded(
                    window_start,
                    self.point_charpos,
                    bottom_row + self.scroll_policy.search_limit_lines(),
                    text,
                )
            }
        };
        // GNU's `dy`: how far point falls past the last row the bottom
        // scroll-margin leaves usable (xdisp.c:19443). `<= 0` means point is
        // already visible, which is GNU's `if (dy > 0) scroll_down_p = true`.
        let dy = point_row - bottom_row;
        if dy <= 0 {
            return None;
        }

        match self
            .scroll_policy
            .forward_scroll(dy, bounded, self.max_rows, self.scroll_margin)
        {
            ForwardScroll::Advance { lines } => Some(line_start_below(
                window_start,
                lines,
                self.accessible_end,
                text,
            )),
            ForwardScroll::Recenter { lines_above_point } => {
                Some(self.line_start_above_point(lines_above_point, text))
            }
        }
    }

    fn line_start_above_point(self, lines_above: i64, text: &(impl LineText + ?Sized)) -> i64 {
        line_start_above(self.point_charpos, lines_above, self.accessible_start, text)
    }
}

#[cfg(test)]
#[path = "window_source/tests/window_source_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/source_budget_policy_aliases_test.rs"]
mod source_budget_policy_aliases_tests;

#[cfg(test)]
#[path = "tests/source_budget_default_policy_test.rs"]
mod source_budget_default_policy_tests;
