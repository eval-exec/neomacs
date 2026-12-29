//! The one production `TextHost` implementation (stage-3b R0).
//!
//! The text layer declares `TextHost: EditHost` (`emacs_core::text_host`) and
//! calls its methods generically; the evaluator implements it for `Context`
//! right here, so the trait never needs a second impl and the text side never
//! names `Context`. `variables()` returns this Context's `EditHost::Vars`
//! (`VariableView`), built from DISJOINT field borrows
//! (`&self.obarray`, `&self.owner`), never through a helper that borrows all
//! of `self` (edit V.2 rule), so the text phase holds only the variable state
//! and no stale view can outlive it. Static dispatch, never `dyn`, one
//! production impl. Precedent: `runtime/eval/edit_host.rs`.

use neovm_value::heap_types::{LispString, ProcessId};

use super::{Context, VariableView};
use neovm_edit::buffer::BufferManager;
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_text::code_conversion_workspace::{CodeConversionBufferLease, ConversionBufferEncoding};
use neovm_text::emacs_core::coding::{CodingSystemManager, EolConversion};
use neovm_text::emacs_core::text_host::TextHost;
use neovm_text::encoding::{CodingEncoderState, RuntimeCodingSystem};
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::value::Value;

impl TextHost for Context {
    type CompositionFontPass = super::display_query_hooks::CompositionFontPass;

    #[inline(always)]
    fn variables(&self) -> <Self as EditHost>::Vars<'_> {
        VariableView::new(&self.obarray, &self.owner)
    }

    #[inline(always)]
    fn buffers(&self) -> &BufferManager {
        &self.edit.buffers
    }

    #[inline(always)]
    fn buffers_view_mut(&mut self) -> neovm_edit::buffer::BufferManagerMut<'_> {
        neovm_edit::buffer::BufferManagerMut::new(&mut self.edit.buffers)
    }

    fn select_current_buffer(
        &mut self,
        id: neovm_edit::buffer::BufferId,
        recording: neovm_edit::buffer::BufferRecording,
    ) -> bool {
        Context::select_current_buffer(self, id, recording) == super::BufferSelection::Selected
    }

    fn font_glyph_text_metrics(
        &mut self,
        font: Value,
        ch: u32,
    ) -> Option<neovm_value::display_vocab::GlyphTextMetrics> {
        // The driver lives on this Context; take it out first so its closure
        // can read the World display authority without aliasing the Context.
        self.with_font_driver(|eval, driver| driver.glyph_text_metrics(eval, font, ch))?
    }

    fn composition_gstring_cache_lookup(&mut self, header: Value) -> Option<Value> {
        let key = neovm_value::display_vocab::gstring_cache_key_from_header(&header)?;
        self.gstring_shape_cache.get(&key).copied()
    }

    fn composition_gstring_cache_lookup_header_codes(
        &mut self,
        header_head: Value,
        codes: &[u32],
    ) -> Option<Value> {
        let key = neovm_value::display_vocab::gstring_cache_key_from_header_and_codes(
            header_head,
            codes,
        )?;
        self.gstring_shape_cache.get(&key).copied()
    }

    fn acquire_gstring_scratch(&mut self, header_head: Value, codes: &[u32]) -> Value {
        let scratch = &mut self.global_state_mut().gstring_scratch;
        let header = scratch.acquire_header(header_head, codes);
        scratch.acquire_work(header, codes.len())
    }

    fn call_auto_composition_function(
        &mut self,
        auto_composition: Value,
        func: Value,
        start: i64,
        end: i64,
        font: Value,
        string: Value,
    ) -> Option<Value> {
        let roots = self.save_specpdl_roots();
        self.push_specpdl_root(auto_composition);
        self.push_specpdl_root(func);
        self.push_specpdl_root(font);
        self.push_specpdl_root(string);
        let result = crate::emacs_core::builtins::search::with_preserved_match_data(self, |ctx| {
            let excursion = if string.is_nil() {
                ctx.record_save_excursion()
            } else {
                None
            };
            let call_res = ctx.safe_funcall(
                auto_composition,
                vec![
                    func,
                    Value::fixnum(start),
                    Value::fixnum(end),
                    font,
                    string,
                    Value::NIL,
                ],
            );
            match excursion {
                Some(count) => ctx.unbind_to_with_result(count, call_res),
                None => call_res,
            }
        });
        self.restore_specpdl_roots(roots);
        result.ok().filter(|v| !v.is_nil())
    }

    fn invalidate_composition_font_pass(pass: &mut Self::CompositionFontPass) {
        pass.invalidate();
    }

    fn composition_gstring_cache_clear(&mut self) -> EvalResult {
        self.gstring_shape_cache.clear();
        // GNU `Fclear_composition_cache` returns `(clear-face-cache t)`
        // (src/composite.c:705).
        self.with_redisplay_lisp_reentry(|ctx| {
            ctx.eval_sub(Value::list(vec![
                Value::symbol(neovm_value::intern::intern("clear-face-cache")),
                Value::T,
            ]))
        })
    }

    fn composition_gstring_cache_clear_font(&mut self, font: Value) {
        self.gstring_shape_cache.retain(|_, gstring| {
            let font_of = gstring
                .as_vector_data()
                .and_then(|slots| slots.first())
                .and_then(|header| header.as_vector_data()?.first());
            !font_of.is_some_and(|cached| neovm_value::value::eq_value(&cached, &font))
        });
    }

    fn composition_font_or_frame_at(
        &mut self,
        pass: Option<&mut Self::CompositionFontPass>,
        pos: i64,
        string: Value,
    ) -> Option<Value> {
        // A pass memoizes buffer positions only; a string position always
        // takes the unmemoized path.
        match pass {
            Some(pass) if string.is_nil() => pass.font_or_frame_at(self, pos),
            _ => super::display_query_hooks::composition_font_or_frame_at(self, pos, string),
        }
    }

    fn eval_sub(&mut self, form: Value) -> EvalResult {
        self.with_redisplay_lisp_reentry(|ctx| Context::eval_sub(ctx, form))
    }

    #[inline(always)]
    fn eol_conversion(&self) -> EolConversion {
        Context::eol_conversion(self)
    }

    #[inline(always)]
    fn coding_systems(&self) -> &CodingSystemManager {
        &self.coding_systems
    }

    fn process_encoder_state(
        &mut self,
        process: ProcessId,
    ) -> Result<&mut CodingEncoderState, Flow> {
        self.processes
            .get_any_mut(process)
            .and_then(|proc| proc.encoding_state.encoder_mut())
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Process output coding is not initialized")],
                )
            })
    }

    fn process_encoding_coding(&mut self, process: ProcessId) -> Result<RuntimeCodingSystem, Flow> {
        // The process's encoding coding, re-read after a pre-write hook may
        // have replaced the descriptor (GNU send_process recalibration).
        self.processes
            .get_any(process)
            .and_then(|proc| proc.encoding_state.coding())
            .ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Process output coding is not initialized")],
                )
            })
    }

    fn process_encoding_bypasses(&mut self, process: ProcessId) -> bool {
        self.processes
            .get_any(process)
            .is_some_and(|proc| !proc.encoding_state.requires_encoding())
    }

    fn current_buffer_is_displayed(&self) -> bool {
        let Some(buffer_id) = self.edit.buffers.current_buffer_id() else {
            return false;
        };
        self.frames.selected_frame().is_some_and(|frame| {
            frame.window_list().into_iter().any(|window_id| {
                frame
                    .find_window(window_id)
                    .and_then(|window| window.buffer_id())
                    == Some(buffer_id)
            })
        })
    }

    fn acquire_code_conversion_buffer(
        &mut self,
        encoding: ConversionBufferEncoding,
    ) -> Result<CodeConversionBufferLease, Flow> {
        // GNU `code_conversion_save` through the evaluator so
        // `Fmake_local_variable`'s localized forwarding metadata is updated.
        // Body moved verbatim from code_conversion_workspace's impl Context
        // (same statement order and rooting); text owns the lifecycle row.
        let lease = self
            .code_conversion_workspace
            .acquire(&mut self.edit.buffers, encoding);
        if let Err(flow) = self.set_buffer_local_binding_by_id(
            lease.buffer_id(),
            neovm_value::intern::intern("inhibit-modification-hooks"),
            Value::T,
        ) {
            self.code_conversion_workspace
                .release(&mut self.edit.buffers, lease);
            return Err(flow);
        }
        Ok(lease)
    }

    fn set_code_conversion_buffer_contents(
        &mut self,
        lease: &CodeConversionBufferLease,
        text: &LispString,
    ) {
        self.code_conversion_workspace
            .replace_contents(&mut self.edit.buffers, lease, text);
    }

    fn release_code_conversion_buffer(&mut self, lease: CodeConversionBufferLease) {
        self.code_conversion_workspace
            .release(&mut self.edit.buffers, lease);
    }

    fn validate_composition_terminal(&self, designator: Value) -> Result<(), Flow> {
        crate::emacs_core::eval::lifecycle::validate_live_terminal(self, designator)
    }
}
