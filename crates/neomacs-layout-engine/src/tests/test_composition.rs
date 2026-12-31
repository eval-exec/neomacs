//! Explicit composition fixtures for tests that use an unbootstrapped VM.
//!
//! GNU `composite.c` selects through `composition-function-table`, not Unicode
//! grapheme heuristics. These narrow rules select the samples under test; they
//! are not a substitute for the full table installed by loadup. GNU Emacs 31.1
//! selects these same sample spans, including the complete woman-technologist
//! emoji (4 terminal columns), but not the incomplete man/ZWJ/woman sequence.

use crate::font::metrics::FontMetricsService;
use crate::font::sizing::FontSizing;
use neovm_core::emacs_core::display_host::{DisplayHost, FontResolveRequest};
use neovm_core::emacs_core::eval::{
    CharFontQuery, FontPxProbeResult, GuiFrameHostRequest, ResolvedFontMatch, ResolvedOpenedFont,
};
use neovm_core::emacs_core::font::{FontDriver, GstringShapeOutcome};
use neovm_core::emacs_core::{Context, Value};
use std::sync::{Arc, Mutex};

/// A display host and font driver that open and shape fonts of the pinned
/// catalog, with the frontend's own selection path.
///
/// GNU composes nothing when no font opens for the text, so a test that
/// expects a composition needs a host that opens one.
struct CatalogFonts(Arc<Mutex<FontMetricsService>>);

impl DisplayHost for CatalogFonts {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resolve_font_for_char(
        &mut self,
        request: FontResolveRequest,
    ) -> Result<Option<ResolvedFontMatch>, String> {
        let query = CharFontQuery::from_request(&request);
        let Some(character) = query.character.as_rust_char() else {
            return Ok(None);
        };
        let slant = query.slant.unwrap_or(neovm_core::face::FontSlant::Normal);
        let selection = crate::font::metrics::selection_for_realized_fontset(
            query.family.as_deref().unwrap_or("Monospace"),
            query
                .weight
                .unwrap_or(neovm_core::face::FontWeight::NORMAL)
                .css_weight(),
            slant.is_italic(),
            FontSizing::native_gui().font_size_px_for_face_height(query.height.as_ref()),
            query.frame_id.0,
            query.realized_face_id,
            query.realized_face_epoch,
            query.frame_font,
        )
        .with_slant(slant);
        let selected = self
            .0
            .lock()
            .expect("catalog metrics")
            .select_font_for_realized_face_char(character, selection);
        Ok(selected.map(|font| ResolvedFontMatch {
            glyph_code: font.glyph_code,
            font: ResolvedOpenedFont {
                resolved: font.resolved,
                foundry: None,
                slant: font.slant,
                metrics: FontPxProbeResult {
                    pixel_size: font.metrics.pixel_size,
                    height: font.metrics.height,
                    ascent: font.metrics.ascent,
                    descent: font.metrics.descent,
                    max_width: font.metrics.max_width,
                    space_width: font.metrics.space_width,
                    average_width: font.metrics.average_width,
                },
                capability: None,
            },
        }))
    }
}

impl FontDriver for CatalogFonts {
    fn shape_gstring(
        &mut self,
        _eval: &mut Context,
        mut gstring: Value,
        direction: Value,
    ) -> GstringShapeOutcome {
        self.0
            .lock()
            .expect("catalog metrics")
            .shape_gstring_through_font(&mut gstring, direction)
    }

    fn glyph_text_metrics(
        &mut self,
        _eval: &mut Context,
        font: Value,
        ch: u32,
    ) -> Option<neovm_core::display_vocab::GlyphTextMetrics> {
        let descriptor = neovm_core::emacs_core::font::font_object_descriptor(&font)?;
        let metrics = self
            .0
            .lock()
            .expect("catalog metrics")
            .gstring_glyph_metrics_for_opened_font(&descriptor, char::from_u32(ch)?)?;
        Some(neovm_core::display_vocab::GlyphTextMetrics {
            code: metrics.code,
            width: metrics.extents.advance_px as i64,
            lbearing: metrics.extents.lbearing_px as i64,
            rbearing: metrics.extents.rbearing_px as i64,
            ascent: metrics.extents.ascent_px as i64,
            descent: metrics.extents.descent_px as i64,
        })
    }

    fn realized_fontset(
        &mut self,
        _eval: &mut Context,
        _frame_id: neovm_core::window::FrameId,
        _window_id: neovm_core::window::WindowId,
        _lisp_pos: i64,
    ) -> Option<neovm_core::emacs_core::eval::font_shape::RealizedFaceRef> {
        None
    }

    fn opened_fontset_fonts(
        &mut self,
        _eval: &mut Context,
        _frame_id: neovm_core::window::FrameId,
    ) -> Vec<neovm_core::emacs_core::fontset::OpenedFontsetFonts> {
        Vec::new()
    }
}

/// Let `eval` open, shape and compose with the pinned catalog's fonts.
pub(crate) fn install_catalog_shaping(eval: &mut Context) {
    let metrics = Arc::new(Mutex::new(
        crate::font::metrics::test_catalog::metrics_service(),
    ));
    eval.set_display_host(Box::new(CatalogFonts(Arc::clone(&metrics))));
    eval.font_driver = Some(Box::new(CatalogFonts(metrics)));
    install_auto_compose_chars(eval);
}

/// Define `auto-compose-chars` as `lisp/composite.el` does for a character
/// that has a font. Without the definition every candidate is rejected, as in
/// GNU, where `autocmp_chars` calls the function through `safe_calln`.
fn install_auto_compose_chars(eval: &mut Context) {
    eval.eval_str(
        "(fset 'auto-compose-chars
           (lambda (func from to font-object string direction)
             (let ((gstring (composition-get-gstring from to font-object string)))
               (if (aref gstring 1)
                   gstring
                 (funcall func gstring direction)))))",
    )
    .expect("define auto-compose-chars");
}

pub(crate) fn install_rules(eval: &mut Context) {
    eval.eval_str(
        r##"(progn
      (setq auto-composition-mode t
            auto-composition-function 'auto-compose-chars
            composition-function-table (make-char-table nil))
      (let ((rule (list (vector "[^\n][̀-ͯ️⃣]+" 1 'compose-gstring-for-graphic))))
        (aset composition-function-table #x300 rule)
        (aset composition-function-table #x301 rule)
        (aset composition-function-table #xfe0f rule)
        (aset composition-function-table #x20e3 rule))
      (set-char-table-range composition-function-table '(#x600 . #x74f)
                            (list (vector "[؀-ݏ‌‍]+" 0 'arabic-shape-gstring)))
      (aset composition-function-table #x1f469
            (list (vector "👩‍💻" 0 'font-shape-gstring))))"##,
    )
    .expect("explicit GNU-shaped composition rules");
}
