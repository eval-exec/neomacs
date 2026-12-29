//! The text layer's host interface (stage-3b R0).
//!
//! Text code must not name `eval::Context`: after the crate split the text
//! crate cannot reach the evaluator's types at all. Text functions that need
//! evaluator, system or display services take `H: TextHost`, monomorphized at
//! `H = Context`; dispatch is static, nothing is installed, and there is no
//! "uninstalled" state. The trait is never `dyn`, and there is exactly one
//! production impl, in `runtime/eval` (mirror of `edit_host`).
//!
//! `TextHost: EditHost` (PEER-RULING-STAGE3B T6.0): text sits above edit and
//! its bodies already call edit host-generic code, so every TextHost
//! implementor IS an EditHost, and there is ONE home per service. TextHost
//! declares only text-specific methods; it never redeclares an EditHost
//! service (`symbol_mode`, `lisp_string`, `eval_symbol_by_id`,
//! `visible_variable_value_or_nil`, `funcall_general` / `apply`, the
//! specpdl/root API, the hook methods, `set_variable`, …), because a
//! redeclared name is E0034-ambiguous for `H: TextHost`. Generic eval
//! services that EditHost lacks are added there as thin rows, not here.
//!
//! Functions that need only edit state take `&mut BufferManager` (or
//! `&mut EditRuntime`) and stay monomorphic — prefer that form (jitcall
//! RECEIVER-SHAPE 00:26Z). A body that also reads variables opens the
//! `variables()` phase in the narrowest scope; while the view lives only
//! `&self` host methods run — every `&mut self` method is borrowck-blocked
//! — and only `Copy` values cross a host phase. Buffers arrive through
//! [`TextHost::buffers`] (shared, composable with a view) and
//! [`TextHost::buffers_mut`] (write phase, no view live).
//!
//! Each TextHost method is one TEXT-HOST ledger row, named in the READY that
//! lands it. An installed `&'static` fn table is correct only where no host
//! is in scope (the C2/C7/C8a seams) — never here.

use neovm_edit::buffer::BufferManager;
use neovm_edit::emacs_core::edit_host::{EditHost, EditVariableRead};
use neovm_value::error::{EvalResult, Flow};
use neovm_value::heap_types::{LispString, ProcessId};
use neovm_value::intern::SymId;
use neovm_value::symbol::Obarray;
use neovm_value::value::Value;

use super::coding::{CodingSystemManager, EolConversion};
use crate::code_conversion_workspace::{CodeConversionBufferLease, ConversionBufferEncoding};
use crate::encoding::{CodingEncoderState, RuntimeCodingSystem};

pub use neovm_value::display_vocab::GlyphTextMetrics;

pub trait TextHost: EditHost {
    /// The host's memo for one automatic-composition resolution pass, bound to
    /// the window being laid out. The
    /// caller that runs the pass owns it and threads it down explicitly; text
    /// bodies only carry it to [`Self::composition_font_or_frame_at`] and
    /// [`Self::invalidate_composition_font_pass`]. TEXT-HOST row.
    type CompositionFontPass;

    /// The text phase opener: the owner's variable-read view, from DISJOINT
    /// field borrows. It is [`EditHost::Vars`] — there is no second view type
    /// (T6.0). Open it in the narrowest scope the body allows; while it
    /// lives only `&self` host methods may run, and every `&mut self` method
    /// is borrowck-blocked, so no mutation can race a live view. Read-only
    /// host calls and buffer reads interleave exactly as the pre-inversion
    /// code did. TEXT-HOST row; pure read (T5.3).
    fn variables(&self) -> <Self as EditHost>::Vars<'_>;

    /// The edit layer's buffer manager for read-only access: the
    /// shared-buffer argument of every `_in_buffers`/`_in_manager` callee
    /// and the `current_buffer()`/`get(id)` source in text bodies.
    /// Read-only, so it composes with a live view. TEXT-HOST row; pure read
    /// (T5.3).
    fn buffers(&self) -> &BufferManager;

    /// Non-swappable mutable buffer capability for a write phase. Cannot
    /// coexist with a live variable view (borrowck): close the view first.
    /// TEXT-HOST row.
    fn buffers_view_mut(&mut self) -> neovm_edit::buffer::BufferManagerMut<'_>;

    /// Make ID the current buffer through the host's one switch seam, so
    /// everything that follows the current buffer follows it (GNU
    /// `set_buffer_internal_2`). False, and no switch, when ID is dead.
    fn select_current_buffer(
        &mut self,
        id: neovm_edit::buffer::BufferId,
        recording: neovm_edit::buffer::BufferRecording,
    ) -> bool;

    // -------------------------------------------------------------------------
    // Text-specific services (cired2's 09:52Z GO batch; one TEXT-HOST row
    // each, or EDIT-HOST when it is a generic eval service)
    // -------------------------------------------------------------------------

    /// GNU `eval_sub`: evaluate FORM in this evaluator (T6.1; the encoding
    /// pre-write/post-read hook bodies keep it exactly as today).
    /// TEXT-HOST row.
    fn eval_sub(&mut self, form: Value) -> EvalResult;

    /// Invoke GNU `autocmp_chars`'s `auto-composition-function` callback
    /// (`src/composite.c:941, 976-982`) directly via `apply` with preserved
    /// match data and (for buffer compositions) saved excursion, avoiding
    /// per-call Lisp form allocation and `eval_sub`.  TEXT-HOST row.
    fn call_auto_composition_function(
        &mut self,
        auto_composition: Value,
        func: Value,
        start: i64,
        end: i64,
        font: Value,
        string: Value,
    ) -> Option<Value> {
        let quote = |value: Value| {
            Value::list(vec![
                Value::symbol(neovm_value::intern::intern("quote")),
                value,
            ])
        };
        let call = Value::list(vec![
            Value::symbol(neovm_value::intern::intern("save-match-data")),
            Value::list(vec![
                Value::symbol(neovm_value::intern::intern("save-excursion")),
                Value::list(vec![
                    Value::symbol(neovm_value::intern::intern("funcall")),
                    quote(auto_composition),
                    quote(func),
                    Value::fixnum(start),
                    Value::fixnum(end),
                    quote(font),
                    quote(string),
                    Value::NIL,
                ]),
            ]),
        ]);
        self.eval_sub(call).ok().filter(|v| !v.is_nil())
    }

    /// Acquire the reusable `gstring_work` vector populated with its header
    /// slot (`[header, nil, ...]`), matching GNU `fill_gstring_header` +
    /// `Fcomposition_get_gstring` (`src/composite.c:844-865, 1990-1995`).
    fn acquire_gstring_scratch(&mut self, header_head: Value, codes: &[u32]) -> Value {
        let mut encoded = Vec::with_capacity(1 + codes.len());
        encoded.push(header_head);
        encoded.extend(codes.iter().map(|&code| Value::fixnum(i64::from(code))));
        let header = Value::vector(encoded);
        let needed_len = (codes.len() + 2).max(10);
        let mut work = vec![Value::NIL; needed_len];
        work[0] = header;
        Value::vector(work)
    }

    /// GNU `composition_gstring_lookup_cache` (src/composite.c): the shaped
    /// gstring cached for HEADER, when one exists.  A hit carries a fixnum
    /// LGSTRING_ID, so the automatic-composition search can skip the rule
    /// call and reuse the shaped result.  TEXT-HOST row.
    fn composition_gstring_cache_lookup(&mut self, header: Value) -> Option<Value> {
        let _ = header;
        None
    }

    /// Allocation-free `composition_gstring_lookup_cache` probe keyed by a
    /// header slot-0 value (opened font object or coding-system symbol) and
    /// raw character codes, avoiding a throwaway Lisp header vector on cache
    /// hits.  TEXT-HOST row.
    fn composition_gstring_cache_lookup_header_codes(
        &mut self,
        header_head: Value,
        codes: &[u32],
    ) -> Option<Value> {
        let mut encoded = Vec::with_capacity(1 + codes.len());
        encoded.push(header_head);
        encoded.extend(codes.iter().map(|&code| Value::fixnum(i64::from(code))));
        self.composition_gstring_cache_lookup(Value::vector(encoded))
    }

    /// Invalidate PASS before executing a Lisp automatic-composition rule
    /// that could mutate faces, overlays, variables, or buffer state.
    /// TEXT-HOST row.
    fn invalidate_composition_font_pass(pass: &mut Self::CompositionFontPass);

    /// GNU `clear-composition-cache`: reset the gstring table, then clear the
    /// face cache (GNU returns `(clear-face-cache t)`).  TEXT-HOST row.
    fn composition_gstring_cache_clear(&mut self) -> EvalResult {
        Ok(Value::NIL)
    }

    /// GNU `composition_gstring_cache_clear_font`: drop every cached gstring
    /// whose header references FONT (`close-font`).  TEXT-HOST row.
    fn composition_gstring_cache_clear_font(&mut self, font: Value) {
        let _ = font;
    }

    /// GNU `autocmp_chars`'s font/frame resolution (`src/composite.c:958-971`)
    /// without invoking Lisp `font-at`.  The window is PASS's, or without a
    /// pass the one displaying the current buffer.  Returns that window's frame
    /// on non-window (TTY/batch) frames, the resolved font object on graphical
    /// frames, or `None` when automatic composition is inhibited or no font
    /// object can be resolved.  PASS, when the caller runs one, also memoizes
    /// buffer positions.  TEXT-HOST row.
    fn composition_font_or_frame_at(
        &mut self,
        pass: Option<&mut Self::CompositionFontPass>,
        pos: i64,
        string: Value,
    ) -> Option<Value>;

    /// GNU `font->driver->text_extents` for character CH of FONT-OBJECT,
    /// with the driver's encoded font code.  `composition-get-gstring` fills
    /// every glyph with these before any automatic-composition rule runs
    /// (`fill_gstring_body`, src/composite.c).  `None` when no font driver is
    /// installed (batch mode) or the font cannot encode CH; the caller then
    /// keeps GNU's char-width-table fallback.  TEXT-HOST row.
    fn font_glyph_text_metrics(&mut self, font: Value, ch: u32) -> Option<GlyphTextMetrics> {
        let _ = (font, ch);
        None
    }

    /// GNU's `inhibit-eol-conversion` read at the point of conversion
    /// (`src/coding.c`). TEXT-HOST row; pure read (T5.3).
    fn eol_conversion(&self) -> EolConversion;

    /// The coding-system manager (coding-owned state; read-only through
    /// this row). TEXT-HOST row; pure read (T5.3).
    fn coding_systems(&self) -> &CodingSystemManager;

    /// The live encoder state of PROCESS, borrowed only after callbacks
    /// ended. TEXT-HOST row.
    fn process_encoder_state(
        &mut self,
        process: ProcessId,
    ) -> Result<&mut CodingEncoderState, Flow>;

    /// The process's current encoding coding system, re-read after a
    /// pre-write hook callback may have replaced it (GNU
    /// `send_process`'s recalibration). `None`-coding is an error with
    /// GNU's "Process output coding is not initialized" message.
    /// TEXT-HOST row.
    fn process_encoding_coding(&mut self, process: ProcessId) -> Result<RuntimeCodingSystem, Flow>;

    /// Whether PROCESS's encoding path is bypassed: the descriptor does not
    /// require encoding (GNU's raw/unibyte sink). `true` when no process is
    /// found, mirroring the existing `is_some_and` read. TEXT-HOST row.
    fn process_encoding_bypasses(&mut self, process: ProcessId) -> bool;

    /// Whether the current buffer is shown in the selected frame's window
    /// tree. Scalar only; no FrameManager/WindowId crosses. TEXT-HOST row;
    /// pure read (T5.3).
    fn current_buffer_is_displayed(&self) -> bool;

    /// Acquire the reusable code-conversion buffer (GNU
    /// `code_conversion_save`), through the evaluator so the localized
    /// forwarding metadata is updated. TEXT-HOST row.
    fn acquire_code_conversion_buffer(
        &mut self,
        encoding: ConversionBufferEncoding,
    ) -> Result<CodeConversionBufferLease, Flow>;

    /// Replace the leased conversion buffer's contents. TEXT-HOST row.
    fn set_code_conversion_buffer_contents(
        &mut self,
        lease: &CodeConversionBufferLease,
        text: &LispString,
    );

    /// Release the lease. TEXT-HOST row.
    fn release_code_conversion_buffer(&mut self, lease: CodeConversionBufferLease);

    /// Validate a non-font-object terminal designator for
    /// `composition-get-gstring` (GNU `decode_live_terminal`, `src/composite.c:1945`).
    fn validate_composition_terminal(&self, _designator: Value) -> Result<(), Flow> {
        Ok(())
    }
}

/// The write surface a text phase may use over one owner's variables
/// (PEER-RULING-STAGE3B T6.2/T6.3).
///
/// Text never names `VariableStore` or `OwnerSlot`: core constructs every
/// store (including the bootstrap `VariableStore::new(obarray, None)`),
/// because the owner concept lives in eval. The read view reuses
/// [`EditVariableRead`]; writes stay on [`TextVariableStore::store`], whose
/// core impl keeps today's `set_canonical_value_routed` +
/// `store_projected`-when-Projected semantics unchanged.
pub trait TextVariableStore {
    /// The read view of the same variables.
    type View<'a>: EditVariableRead<'a> + Copy
    where
        Self: 'a;

    /// The obarray, for what a store does not cover (seed/make-special/
    /// property writes).
    fn obarray(&mut self) -> &mut Obarray;

    /// GNU `Vfoo = VALUE` from C (see `Context::store_variable`).
    fn store(&mut self, id: SymId, value: Value);

    /// The read view of the same variables.
    fn view(&self) -> Self::View<'_>;
}

/// The CCL same-thread raw publication (PEER-RULING-STAGE3B T2; own signed
/// unsafe row, never folded into the read surface).
///
/// `into_raw` returns a `Copy`, stack-owned raw form: the caller keeps it
/// alive for the publication's body (a TLS pointer set/restore with a null
/// default) and reconstructs through [`Self::view_from_raw`]. The raw form
/// is opaque to text — only the projection `<V as
/// RawTextVariableView>::Raw` is nameable — and MUST NOT appear in any
/// TextHost receiver or return.
///
/// # Safety
/// Reconstructing may run only while the source view's borrows outlive `'a`,
/// on the same thread, inside the publication body; callers copy `Value`s
/// out and never keep the rebuilt view past that body.
pub trait RawTextVariableView<'a>: EditVariableRead<'a> + Copy {
    /// The opaque, `Copy` raw form (core: the two raw parts).
    type Raw: Copy;

    /// Publish this view's raw parts. The result is valid only while the
    /// source view's borrows outlive `'a`, on this thread.
    fn into_raw(self) -> Self::Raw;

    /// Rebuild the view from its raw parts.
    ///
    /// # Safety
    /// `raw` must come from [`Self::into_raw`] on this thread, and the
    /// source view's borrows must still outlive `'a`.
    unsafe fn view_from_raw(raw: Self::Raw) -> Self;
}
