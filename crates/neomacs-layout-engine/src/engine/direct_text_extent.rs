//! Direct printable-ASCII row-geometry fast path for
//! [`WindowLayoutQueryScope::TextExtentGeometry`].
//!
//! GNU Emacs `window_text_pixel_size` (`src/xdisp.c:11724-12055`) runs a
//! stack-local display iterator with `it.glyph_row = NULL` against the frame's
//! existing `FRAME_FACE_CACHE(f)` without running a full frame redisplay pass.
//!
//! When a `TextExtentGeometry` query targets a warm GUI frame whose buffer span
//! contains only printable ASCII (`0x20..=0x7E`) and newlines (`'\n'`) with no
//! overlays, display tables, line numbers, fontification hooks, face remapping,
//! line spacing, automatic compositions over ASCII, or non-`face` text
//! properties, this module measures exact per-face row widths and vertical
//! metrics directly through the engine's warm [`ParkedGuiFrameFonts`] and
//! [`resolve_gui_ascii_face_metrics`] (the exact same math shared with
//! `GUI_ROW_GEOMETRY_ONLY` in `row_route/execution.rs`).
//!
//! Any non-trivial prerequisite fails closed to
//! [`DirectTextExtentOutcome::FallbackToCanonical`], letting the full canonical
//! layout walk handle wrapping, tabs, control characters, non-ASCII, overlays,
//! display properties, compositions, box borders, and fontification hooks.

use super::{LayoutEngine, ParkedGuiFrameFonts, scroll_coverage};
use crate::display_row::face_state::{DisplayRowMeasurementMode, resolve_gui_ascii_face_metrics};
use crate::display_row::geometry::CurrentDisplayRowMetrics;
use crate::font::metrics::FrameCellGeometry;
use crate::neovm_bridge::{LayoutVar, ResolvedFace, resolve_single_layout_var};
use neomacs_display_protocol::face::BasicFaceId;
use neomacs_display_protocol::types::FaceId;
use neovm_core::buffer::{Buffer, BufferId, CharPos0, EmacsByteRange, LispCharPos1};
use neovm_core::emacs_core::{Context, Value};
use neovm_core::window::{
    DisplayFrameManagerExt, DisplayRowEndSource, DisplayRowLeadingSkip, DisplayRowSnapshot,
    FrameId, FrameParam, Window, WindowDisplaySnapshot, WindowId, WindowLayoutQuery,
};

/// Result of attempting direct `TextExtentGeometry` measurement.
pub(super) enum DirectTextExtentOutcome {
    /// Exact row-geometry snapshot produced without entering the frame layout
    /// transaction.
    Measured(WindowLayoutQuery),
    /// At least one direct-measurement prerequisite did not hold; fall back to
    /// the canonical layout transaction.
    FallbackToCanonical,
}

#[derive(Clone, Copy)]
pub(super) struct DirectTextExtentRequest {
    pub(super) frame_id: FrameId,
    pub(super) window_id: WindowId,
    pub(super) buffer_id: BufferId,
    pub(super) start: LispCharPos1,
    pub(super) end: LispCharPos1,
    pub(super) width: Option<usize>,
    pub(super) height: Option<std::num::NonZeroUsize>,
}

/// Non-`face` text properties that can affect glyph geometry, visibility,
/// line height, or character shaping.
const HAZARD_TEXT_PROPERTIES: &[&neovm_core::emacs_core::intern::WellKnown] = &[
    &crate::fixed_symbols::DISPLAY,
    &crate::fixed_symbols::INVISIBLE,
    &crate::fixed_symbols::COMPOSITION,
    &crate::fixed_symbols::CATEGORY,
    &crate::fixed_symbols::LINE_PREFIX,
    &crate::fixed_symbols::WRAP_PREFIX,
    &crate::fixed_symbols::LINE_HEIGHT,
    &crate::fixed_symbols::LINE_SPACING,
    &crate::fixed_symbols::CHARSET,
    &crate::fixed_symbols::FONT_LOCK_FACE,
];

fn is_nil_or_zero_spacing(value: Option<Value>) -> bool {
    match value {
        None => true,
        Some(v) if v.is_nil() => true,
        Some(v) if v.as_fixnum() == Some(0) => true,
        Some(v) if v.as_float() == Some(0.0) => true,
        _ => false,
    }
}

/// Prove in O(1) that `table` maps every printable ASCII byte `0x20..=0x7E`
/// to `nil` (walking contiguous char-table ranges).
fn char_table_is_nil_over_printable_ascii(
    table: Value,
    symbol_mode: neovm_core::tagged::SymbolMode,
) -> bool {
    if table.is_nil() {
        return true;
    }
    if !table.is_char_table() {
        return false;
    }
    let mut ch = 0x20i64;
    while ch <= 0x7E {
        match neovm_core::emacs_core::chartable::char_table_ref_and_range_with_symbols(
            &table,
            ch,
            symbol_mode,
        ) {
            Ok((val, _range_start, range_end)) if val.is_nil() && range_end >= ch => {
                ch = range_end.saturating_add(1);
            }
            _ => return false,
        }
    }
    true
}

/// Prove in O(1) that `composition-function-table` contains no automatic
/// composition rules for any printable ASCII byte `0x20..=0x7E`.
fn ascii_has_no_automatic_compositions(
    buffer: &Buffer,
    vars: neovm_core::emacs_core::eval::VariableView<'_>,
    symbol_mode: neovm_core::tagged::SymbolMode,
) -> bool {
    if !buffer.get_multibyte() {
        return true;
    }
    let auto_mode = resolve_single_layout_var(buffer, vars, LayoutVar::AutoCompositionMode);
    if auto_mode.is_none_or(Value::is_nil) {
        return true;
    }
    let auto_fn = resolve_single_layout_var(buffer, vars, LayoutVar::AutoCompositionFunction);
    if !auto_fn.is_some_and(|v| v.is_symbol_named("auto-compose-chars", symbol_mode)) {
        return true;
    }
    let Some(table) = vars.value_in_buffer(
        Some(buffer),
        crate::fixed_symbols::COMPOSITION_FUNCTION_TABLE.id(),
    ) else {
        return true;
    };
    char_table_is_nil_over_printable_ascii(table, symbol_mode)
}

/// Prove in O(1) that `glyphless-char-display` has no active override for any
/// printable ASCII byte `0x20..=0x7E`.
fn ascii_has_no_glyphless_overrides(
    buffer: &Buffer,
    vars: neovm_core::emacs_core::eval::VariableView<'_>,
    symbol_mode: neovm_core::tagged::SymbolMode,
) -> bool {
    let Some(table) = resolve_single_layout_var(buffer, vars, LayoutVar::GlyphlessCharDisplay)
    else {
        return true;
    };
    char_table_is_nil_over_printable_ascii(table, symbol_mode)
}

/// Synchronize live font-selection inputs and confirm that `parked` still
/// matches the frame's live GUI font state.
fn verify_warm_gui_fonts(
    engine: &mut LayoutEngine,
    evaluator: &mut Context,
    frame_id: FrameId,
) -> Option<ParkedGuiFrameFonts> {
    let parked = engine.cached_prepared_gui_fonts.take()?;
    let (window_system_matches, device_scale, frame_font_pixel_size_bits) = {
        let Some(frame) = evaluator.frame_manager().get(frame_id) else {
            engine.cached_prepared_gui_fonts = Some(parked);
            return None;
        };
        let ws = frame
            .effective_window_system()
            .and_then(|v| v.as_bare_symbol_name());
        let matches = ws == Some(parked.key.window_system.as_str());
        let scale =
            neomacs_display_protocol::geometry::DeviceScale::new(frame.device_scale_factor as f32)
                .unwrap_or(neomacs_display_protocol::geometry::DeviceScale::ONE);
        (matches, scale, frame.font_pixel_size.to_bits())
    };
    if !window_system_matches
        || parked.key.frame_id != frame_id
        || parked.key.font_sizing != engine.font_sizing
        || parked.key.font_pixel_size_bits != frame_font_pixel_size_bits
        || parked.key.face_epoch.get() != evaluator.face_change_count()
        || !parked.resolver.same_face_table(evaluator.face_table())
        || !parked
            .resolver
            .matches_font_encoding_charset_alist_vars(evaluator.variables())
    {
        // Stale parked entry: drop without reading any Lisp values inside it.
        return None;
    }

    let rescale_rules = neovm_core::emacs_core::fontset::capture_face_font_rescale_rules_arc(
        evaluator,
        Some(&parked.key.rescale_rules),
    );
    let rescale_matches = std::sync::Arc::ptr_eq(&parked.key.rescale_rules, &rescale_rules)
        || parked.key.rescale_rules.bit_eq(&rescale_rules);
    let use_primary_font = crate::neovm_bridge::visible_value(
        evaluator,
        crate::fixed_symbols::USE_DEFAULT_FONT_FOR_SYMBOLS.id(),
    )
    .is_none_or(|value| !value.is_nil());
    let char_script_table =
        crate::neovm_bridge::visible_value(evaluator, crate::fixed_symbols::CHAR_SCRIPT_TABLE.id());

    let (selection_changed, stamp_matches) = {
        let Some(service) = engine.fonts.frame_fonts().into_service() else {
            engine.cached_prepared_gui_fonts = Some(parked);
            return None;
        };
        service.set_device_scale(device_scale);
        let catalog_changed = service.synchronize_font_catalog().changed();
        service.set_face_font_rescale_rules(rescale_rules);
        let iso639_changed =
            neovm_core::emacs_core::fontset::refresh_current_iso639_language(evaluator);
        let symbol_changed = service
            .synchronize_symbol_font_policy(use_primary_font, char_script_table)
            .changed();
        let changed = catalog_changed || symbol_changed || iso639_changed;
        if changed {
            (true, false)
        } else {
            let stamp_ok = parked.key.font_resolution_stamp == service.font_resolution_stamp();
            if stamp_ok {
                service.set_realized_fontset_context(frame_id.0, parked.key.face_epoch.get());
            }
            (false, stamp_ok)
        }
    };

    if selection_changed {
        engine.invalidate_for_font_selection_change();
        return None;
    }
    if !rescale_matches || !stamp_matches {
        return None;
    }
    Some(parked)
}

enum ChunkWalkStop {
    Overflow,
    NonPrintableAscii,
    YLimitReached,
}

impl LayoutEngine {
    /// Attempt to answer a [`WindowLayoutQueryScope::TextExtentGeometry`] query
    /// directly using the frame's warm [`ParkedGuiFrameFonts`] and
    /// [`FontMetricsService`] without entering the full frame layout pipeline.
    pub(super) fn try_direct_text_extent_geometry(
        &mut self,
        evaluator: &mut Context,
        request: DirectTextExtentRequest,
    ) -> DirectTextExtentOutcome {
        // Keep runtime face sync semantics identical to the canonical query
        // entry point (`engine.rs:8436`).
        let faces_synced = evaluator.sync_runtime_faces_for_frame(request.frame_id);
        if faces_synced
            || evaluator.redisplay_hook_flow_pending()
            || evaluator.has_mode_line_display_flow()
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let Some(parked) = verify_warm_gui_fonts(self, evaluator, request.frame_id) else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };

        let outcome = self.measure_direct_text_extent_with_parked(evaluator, request, &parked);

        // Always re-park the validated GUI resolver (transient diagnostics and
        // window slots are cleared defensively).
        parked.resolver.reset_transient_window_state();
        self.cached_prepared_gui_fonts = Some(parked);
        outcome
    }

    fn measure_direct_text_extent_with_parked(
        &mut self,
        evaluator: &Context,
        request: DirectTextExtentRequest,
        parked: &ParkedGuiFrameFonts,
    ) -> DirectTextExtentOutcome {
        let FrameCellGeometry::Graphic(graphic) = parked.default_geometry else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        let Some(service) = self.fonts.frame_fonts().into_service() else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        if !scroll_coverage::inactive_overlay_arrows(evaluator, Some(request.buffer_id)) {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let Some(frame) = evaluator.frame_manager().get(request.frame_id) else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        let Some(window) = frame.find_window(request.window_id) else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        let Window::Leaf {
            bounds: window_bounds,
            vscroll,
            display: window_display,
            parameters: window_parameters,
            ..
        } = window
        else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        if !window_display.display_table.is_nil() || *vscroll != 0 || window_bounds.height <= 0.0 {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if !is_nil_or_zero_spacing(frame.known_parameter(FrameParam::LineSpacing)) {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let Some(buffer) = evaluator.buffer_manager().get(request.buffer_id) else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        if !buffer.overlays().is_empty() {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let begv = buffer.point_min_lisp_char_pos();
        let zv = buffer.point_max_lisp_char_pos();
        let start = request.start.clamp(begv, zv);
        let end = request.end.clamp(begv, zv);
        if start >= end {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let vars = evaluator.variables();
        let symbol_mode = evaluator.symbol_mode();

        // Reject any buffer/global display feature that changes line geometry,
        // character representation, or invokes Lisp hooks.
        if vars
            .value_in_buffer(
                Some(buffer),
                crate::fixed_symbols::FONTIFICATION_FUNCTIONS.id(),
            )
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::DisplayLineNumbers)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::SelectiveDisplay)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::LinePrefix)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::WrapPrefix)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if !is_nil_or_zero_spacing(
            resolve_single_layout_var(buffer, vars, LayoutVar::LineSpacing)
                .or_else(|| vars.value_in_buffer(Some(buffer), LayoutVar::LineSpacing.sym_id())),
        ) {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::BufferDisplayTable)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::StandardDisplayTable)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::DefaultTextProperties)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        let text_props_empty = buffer.text_props_is_empty();
        if !text_props_empty
            && resolve_single_layout_var(buffer, vars, LayoutVar::CharPropertyAliasAlist)
                .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if resolve_single_layout_var(buffer, vars, LayoutVar::FaceRemappingAlist)
            .is_some_and(|v| !v.is_nil())
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        if !ascii_has_no_automatic_compositions(buffer, vars, symbol_mode)
            || !ascii_has_no_glyphless_overrides(buffer, vars, symbol_mode)
        {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let overline_margin = crate::types::OverlineMargin::from_gnu(
            resolve_single_layout_var(buffer, vars, LayoutVar::OverlineMargin)
                .or_else(|| vars.value_in_buffer(Some(buffer), LayoutVar::OverlineMargin.sym_id()))
                .and_then(|v| v.as_fixnum())
                .unwrap_or(2),
        );

        let default_face = parked.resolver.default_face();
        if default_face.box_type != 0 || default_face.preferred_charset.is_some() {
            tracing::debug!(
                target: "neomacs_layout_engine::direct_text_extent",
                reason = "default_face_box_or_charset"
            );
            return DirectTextExtentOutcome::FallbackToCanonical;
        }

        let mode = DisplayRowMeasurementMode::ConcreteFont;
        let default_char_w = graphic.metrics.char_width.max(1.0);
        let default_height = graphic.metrics.line_height.max(1.0);
        let default_ascent = graphic.metrics.ascent.max(0.0).min(default_height);
        let default_face_id = FaceId::from(BasicFaceId::Default);
        let nonbasic_face_id = FaceId::new(BasicFaceId::SENTINEL);

        let Some(default_ascii) = resolve_gui_ascii_face_metrics(
            service,
            default_face_id,
            default_face,
            mode,
            overline_margin,
        ) else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };
        let Some(default_vertical) = default_ascii.vertical else {
            return DirectTextExtentOutcome::FallbackToCanonical;
        };

        let max_width_px = request
            .width
            .map_or(f32::INFINITY, |w| w.min(i32::MAX as usize) as f32);
        if max_width_px <= 0.0 {
            return DirectTextExtentOutcome::FallbackToCanonical;
        }
        let y_limit_px = request.height.map(|h| h.get() as f32);

        if !text_props_empty {
            for prop in HAZARD_TEXT_PROPERTIES {
                if buffer.text_props_has_property_anywhere(Value::from_sym_id(prop.id())) {
                    return DirectTextExtentOutcome::FallbackToCanonical;
                }
            }
        }

        let start_char = start.to_char_pos();
        let end_char = end.to_char_pos();

        let start_row_y = window_bounds.y;
        let mut rows: Vec<DisplayRowSnapshot> = Vec::with_capacity(1);
        let mut row_idx: i64 = 0;
        let mut row_y: f32 = start_row_y;
        let mut row_x: f32 = 0.0;
        let mut row_col: i64 = 0;
        let mut row_start_char = start_char;
        let mut row_metrics = CurrentDisplayRowMetrics::new(default_height, default_ascent);
        let mut reached_end_char = start_char;
        let mut stopped_by_y_limit = false;

        let measure_run = |run_start_char: CharPos0,
                           run_end_char: CharPos0,
                           ascii_widths: &[f32; 128],
                           vertical: crate::display_row::builder::DisplayRowVerticalMetrics,
                           face_char_w: f32,
                           rows: &mut Vec<DisplayRowSnapshot>,
                           row_idx: &mut i64,
                           row_y: &mut f32,
                           row_x: &mut f32,
                           row_col: &mut i64,
                           row_start_char: &mut CharPos0,
                           row_metrics: &mut CurrentDisplayRowMetrics,
                           reached_end_char: &mut CharPos0,
                           stopped_by_y_limit: &mut bool|
         -> Result<(), ChunkWalkStop> {
            let start_byte = buffer.char_pos_to_emacs_byte_pos_clamped(run_start_char);
            let end_byte = buffer.char_pos_to_emacs_byte_pos_clamped(run_end_char);
            let expected_len = run_end_char.get().saturating_sub(run_start_char.get());
            if end_byte.get().saturating_sub(start_byte.get()) != expected_len {
                // Multibyte characters exist in this run: defer to canonical walk.
                return Err(ChunkWalkStop::NonPrintableAscii);
            }
            let fallback_adv = default_char_w.max(face_char_w);
            let mut cur_char = run_start_char.get();
            buffer.try_for_each_emacs_byte_range_chunk(
                EmacsByteRange::new(start_byte, end_byte),
                |chunk| {
                    let mut included_run_vertical = false;
                    for &b in chunk {
                        if (0x20..0x7f).contains(&b) {
                            let adv = mode.resolve_ascii_byte_advance_px(
                                ascii_widths[b as usize],
                                fallback_adv,
                                face_char_w,
                            );
                            *row_x += adv;
                            if *row_x > max_width_px {
                                return Err(ChunkWalkStop::Overflow);
                            }
                            *row_col += 1;
                            if !included_run_vertical {
                                row_metrics
                                    .include_glyph(vertical.height_px(), vertical.ascent_px());
                                included_run_vertical = true;
                            }
                            cur_char += 1;
                            *reached_end_char = CharPos0::new(cur_char);
                        } else if b == b'\n' {
                            row_metrics.include_glyph(vertical.height_px(), vertical.ascent_px());
                            let row_height = row_metrics.height().max(0.0);
                            let height_i64 = row_height.round() as i64;
                            let end_lisp = CharPos0::new(cur_char).to_lisp();
                            rows.push(DisplayRowSnapshot {
                                row: *row_idx,
                                y: row_y.round() as i64,
                                height: height_i64,
                                extra_line_spacing: 0,
                                start_x: 0,
                                start_col: 0,
                                end_x: row_x.round() as i64,
                                end_col: *row_col,
                                start_buffer_pos: Some(row_start_char.to_lisp()),
                                end_buffer_pos: Some(end_lisp),
                                end_source: DisplayRowEndSource::BufferNewline,
                                leading_skip: DisplayRowLeadingSkip::None,
                                truncated_end_buffer_pos: None,
                                fringe: Default::default(),
                            });
                            cur_char += 1;
                            *reached_end_char = CharPos0::new(cur_char);
                            *row_idx += 1;
                            *row_y += row_height;
                            *row_x = 0.0;
                            *row_col = 0;
                            *row_start_char = CharPos0::new(cur_char);
                            *row_metrics =
                                CurrentDisplayRowMetrics::new(default_height, default_ascent);
                            included_run_vertical = false;
                            if y_limit_px.is_some_and(|limit| (*row_y - start_row_y) >= limit) {
                                *stopped_by_y_limit = true;
                                return Err(ChunkWalkStop::YLimitReached);
                            }
                        } else {
                            return Err(ChunkWalkStop::NonPrintableAscii);
                        }
                    }
                    Ok(())
                },
            )
        };

        if text_props_empty {
            match measure_run(
                start_char,
                end_char,
                &default_ascii.ascii_widths,
                default_vertical,
                default_char_w,
                &mut rows,
                &mut row_idx,
                &mut row_y,
                &mut row_x,
                &mut row_col,
                &mut row_start_char,
                &mut row_metrics,
                &mut reached_end_char,
                &mut stopped_by_y_limit,
            ) {
                Ok(()) | Err(ChunkWalkStop::YLimitReached) => {}
                Err(ChunkWalkStop::Overflow | ChunkWalkStop::NonPrintableAscii) => {
                    return DirectTextExtentOutcome::FallbackToCanonical;
                }
            }
        } else {
            // Bind `:window` filter parameters only when this window actually
            // carries parameters, so standard windows allocate nothing while
            // `:filtered (:window ...)` faces still evaluate identically.
            let _window_face_scope = (!window_parameters.is_empty()).then(|| {
                parked.resolver.enter_window_scope(
                    evaluator
                        .frame_manager()
                        .window_parameters_pairs(request.window_id),
                    Some(request.window_id.0),
                )
            });
            let face_sym = Value::from_sym_id(crate::fixed_symbols::FACE.id());
            let mut pos = start_char;
            while pos < end_char && !stopped_by_y_limit {
                let (face_ref, _, run_end) = buffer.get_property_run_at_char_pos(pos, face_sym);
                let run_end = if run_end > pos {
                    run_end.min(end_char)
                } else {
                    CharPos0::new(pos.get().saturating_add(1)).min(end_char)
                };
                match face_ref {
                    None => match measure_run(
                        pos,
                        run_end,
                        &default_ascii.ascii_widths,
                        default_vertical,
                        default_char_w,
                        &mut rows,
                        &mut row_idx,
                        &mut row_y,
                        &mut row_x,
                        &mut row_col,
                        &mut row_start_char,
                        &mut row_metrics,
                        &mut reached_end_char,
                        &mut stopped_by_y_limit,
                    ) {
                        Ok(()) | Err(ChunkWalkStop::YLimitReached) => {}
                        Err(ChunkWalkStop::Overflow | ChunkWalkStop::NonPrintableAscii) => {
                            return DirectTextExtentOutcome::FallbackToCanonical;
                        }
                    },
                    Some(face_val) => {
                        let resolved: ResolvedFace = match parked
                            .resolver
                            .resolve_face_value_over(default_face, &face_val)
                        {
                            Some(face) => face,
                            None => return DirectTextExtentOutcome::FallbackToCanonical,
                        };
                        if !parked.resolver.take_invalid_face_references().is_empty()
                            || resolved.box_type != 0
                            || resolved.preferred_charset.is_some()
                            || resolved.extend
                        {
                            tracing::debug!(
                                target: "neomacs_layout_engine::direct_text_extent",
                                reason = "run_face_special_attr"
                            );
                            return DirectTextExtentOutcome::FallbackToCanonical;
                        }
                        let Some(face_ascii) = resolve_gui_ascii_face_metrics(
                            service,
                            nonbasic_face_id,
                            &resolved,
                            mode,
                            overline_margin,
                        ) else {
                            return DirectTextExtentOutcome::FallbackToCanonical;
                        };
                        let Some(face_vertical) = face_ascii.vertical else {
                            return DirectTextExtentOutcome::FallbackToCanonical;
                        };
                        let face_char_w = if resolved.frame_font {
                            default_char_w
                        } else {
                            face_ascii.ascii_widths[b' ' as usize].max(1.0)
                        };
                        match measure_run(
                            pos,
                            run_end,
                            &face_ascii.ascii_widths,
                            face_vertical,
                            face_char_w,
                            &mut rows,
                            &mut row_idx,
                            &mut row_y,
                            &mut row_x,
                            &mut row_col,
                            &mut row_start_char,
                            &mut row_metrics,
                            &mut reached_end_char,
                            &mut stopped_by_y_limit,
                        ) {
                            Ok(()) | Err(ChunkWalkStop::YLimitReached) => {}
                            Err(ChunkWalkStop::Overflow | ChunkWalkStop::NonPrintableAscii) => {
                                return DirectTextExtentOutcome::FallbackToCanonical;
                            }
                        }
                    }
                }
                pos = run_end;
            }
        }

        // Flush the final row if we did not stop early on `y_limit`:
        // - Unterminated text (`row_start_char < reached_end_char`) records its
        //   trailing insertion slot at `reached_end_char` (matching canonical
        //   `note_display_buffer_pos(TO)`).
        // - A trailing `'\n'` (`row_start_char == reached_end_char`) emits the
        //   empty insertion row at `reached_end_char`, matching canonical
        //   `TextExtent` (which `TextMeasurement::measure` skips when the char
        //   before `end` is `'\n'`).
        if !stopped_by_y_limit {
            let height_i64 = row_metrics.height().max(0.0).round() as i64;
            rows.push(DisplayRowSnapshot {
                row: row_idx,
                y: row_y.round() as i64,
                height: height_i64,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: row_x.round() as i64,
                end_col: row_col,
                start_buffer_pos: Some(row_start_char.to_lisp()),
                end_buffer_pos: Some(reached_end_char.to_lisp()),
                end_source: DisplayRowEndSource::Buffer,
                leading_skip: DisplayRowLeadingSkip::None,
                truncated_end_buffer_pos: None,
                fringe: Default::default(),
            });
        }

        let snapshot = WindowDisplaySnapshot {
            window_id: request.window_id,
            content_kind: neovm_core::window::SnapshotContentKind::GUI_ROW_GEOMETRY_ONLY,
            rows,
            ..Default::default()
        };
        #[cfg(test)]
        {
            self.direct_text_extent_hits += 1;
        }
        DirectTextExtentOutcome::Measured(WindowLayoutQuery::new(
            reached_end_char.to_lisp(),
            Some(snapshot),
        ))
    }
}
