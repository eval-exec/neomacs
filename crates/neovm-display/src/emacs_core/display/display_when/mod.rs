//! The FORM of a `(when FORM . SPEC)` display spec.
//!
//! GNU `handle_single_display_spec` (src/xdisp.c:6130-6164, emacs-31.0.90)
//! evaluates FORM before it looks at SPEC: `nil` and `t` are taken as they
//! are, anything else runs through `dsafe_eval` with `object` bound to the
//! buffer or string carrying the property, `position` to the position in
//! that object, and `buffer-position` to the buffer position being
//! displayed (src/xdisp.c:6152-6154); an error makes the spec inapplicable,
//! like a nil result.  The layout engine collects the forms of a window's
//! span before it walks the window (it cannot run Lisp while it holds the
//! buffer) and evaluates them here, so this is the one place that
//! evaluation lives.

use crate::window::{Window, WindowId};
use neovm_edit::buffer::BufferId;
use neovm_edit::emacs_core::edit_host::EditHost;
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::display_spec::{
    DisplayEval, DisplayPropertySpecs, display_spec_when_parts,
};
use neovm_value::error::{Flow, FlowKind, FlowResultExt as _};
use neovm_value::intern::WellKnown;
use neovm_value::value::Value;
use rustc_hash::FxHashMap;
use std::ops::ControlFlow;

/// A display property containing `when` clauses, with GNU's occurrence
/// bindings. Keep the entire property so a string's first replacement can
/// stop evaluation of the remaining clauses (xdisp.c:6034-6040).
#[derive(Clone, Copy, Debug)]
pub struct DisplayWhenSite {
    pub property: Value,
    /// The buffer or string carrying the property.
    pub object: Value,
    /// The position in `object` (GNU `position`).
    pub position: i64,
    /// The buffer position being displayed (GNU `buffer-position`).
    pub buffer_position: i64,
}

/// One evaluated occurrence of a FORM: the FORM and the bindings GNU gives
/// it there (src/xdisp.c:6152-6154).  Two occurrences of one FORM -- the
/// same `display` value on two spans, or one list value with the same form
/// in two clauses at different positions -- are different keys, as they are
/// different evaluations in GNU; the same FORM twice at one site is one
/// key (the bindings are identical, so GNU's two evaluations can differ
/// only through side effects, declared).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayWhenSiteKey {
    pub form: Value,
    /// The buffer or string carrying the property (GNU `object`).
    pub object: Value,
    /// GNU `position`.
    pub position: i64,
    /// GNU `buffer-position`.
    pub buffer_position: i64,
}

impl DisplayWhenSiteKey {
    pub fn at(form: Value, site: &DisplayWhenSite) -> Self {
        Self {
            form,
            object: site.object,
            position: site.position,
            buffer_position: site.buffer_position,
        }
    }
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait DisplayWhenContextExt {
    fn with_display_buffer_current<T>(
        &mut self,
        buf_id: BufferId,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, Flow>;

    fn evaluate_display_when_sites(
        &mut self,
        buf_id: BufferId,
        window_id: Option<WindowId>,
        sites: &[DisplayWhenSite],
        replaces_text: impl FnMut(Value, DisplayEval) -> bool,
    ) -> Result<FxHashMap<DisplayWhenSiteKey, bool>, Flow>;

    fn display_when_form_holds(
        &mut self,
        form: Value,
        object: Value,
        position: i64,
        buffer_position: i64,
    ) -> Result<bool, Flow>;
}

impl DisplayWhenContextExt for Context {
    /// Run `f` with `buf_id` current, the way GNU's display iterator runs
    /// with the window's buffer selected ("Really select the buffer, for the
    /// sake of buffer-local variables", src/xdisp.c:20533-20535), and put the
    /// caller's buffer back afterwards.  `Err` when `buf_id` is not live.
    /// If `f` killed the caller's buffer, the window's buffer stays current
    /// (there is nothing to restore), which is what `Fkill_buffer` leaves
    /// behind in GNU too.
    fn with_display_buffer_current<T>(
        &mut self,
        buf_id: BufferId,
        f: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, Flow> {
        let saved = self.edit.buffers.current_buffer_id();
        if saved != Some(buf_id) {
            self.set_current_buffer_unrecorded(buf_id)?;
        }
        let result = f(self);
        if let Some(saved) = saved {
            self.restore_current_buffer_if_live(saved);
        }
        Ok(result)
    }

    /// Evaluate every reachable, enabled FORM occurrence with its own
    /// bindings, as GNU does at each site it meets. The caller supplies its
    /// single-spec replacement classifier, called with the spec's property
    /// policy, so string evaluation and rendering stop on the same winning
    /// clause.
    ///
    /// Snapshot and root every property's elements before running Lisp. A
    /// FORM can mutate the list/vector or remove a later site's property and
    /// collect; neither may invalidate our iteration or its saved elements.
    /// `Err` carries non-signal flows, which GNU lets unwind through redisplay.
    fn evaluate_display_when_sites(
        &mut self,
        buf_id: BufferId,
        window_id: Option<WindowId>,
        sites: &[DisplayWhenSite],
        mut replaces_text: impl FnMut(Value, DisplayEval) -> bool,
    ) -> Result<FxHashMap<DisplayWhenSiteKey, bool>, Flow> {
        let symbol_mode = self.symbol_mode();
        let root_scope = self.save_specpdl_roots();
        let mut properties = Vec::with_capacity(sites.len());
        for site in sites {
            let property = DisplayPropertySpecs::of(site.property);
            let mut specs = Vec::new();
            property.for_each(|spec| {
                specs.push(spec);
                ControlFlow::Continue(())
            });
            for value in [site.property, site.object]
                .into_iter()
                .chain(specs.iter().copied())
            {
                if value.is_heap_object() {
                    self.push_specpdl_root(value);
                }
            }
            properties.push((property.eval, specs));
        }
        let evaluated = self.with_display_buffer_current(buf_id, |ctx| {
            let mut results: FxHashMap<DisplayWhenSiteKey, bool> = FxHashMap::default();
            // GNU saves a numeric character position, not an edit-tracking
            // marker (xdisp.c:21585-21611). Recompute its byte position after
            // Lisp has run, including when Lisp exits through a nonlocal flow.
            let window_point = window_id.and_then(|id| {
                if ctx
                    .frame_manager()
                    .selected_frame()
                    .map(|frame| frame.selected_window)
                    == Some(id)
                {
                    return None;
                }
                let frame = ctx
                    .frame_manager()
                    .get(ctx.frame_manager().find_window_frame_id(id)?)?;
                match frame.find_window(id)? {
                    Window::Leaf {
                        buffer_id, point, ..
                    } if *buffer_id == buf_id => Some(*point),
                    _ => None,
                }
            });
            let saved_point = window_point.and_then(|point| {
                let buffer = ctx.edit.buffers.get_mut(buf_id)?;
                let saved = buffer.point_char_pos();
                let target = buffer.char_pos_to_emacs_byte_pos_clamped(point.to_char_pos());
                buffer.goto_emacs_byte_pos(target);
                Some(saved)
            });
            let outcome = ctx.with_unwind_scope(|ctx| {
                for (site, (eval, specs)) in sites.iter().zip(properties) {
                    for spec in specs {
                        let resolved = if let Some((form, inner)) = display_spec_when_parts(spec) {
                            // Earlier clauses may have installed this pair
                            // after the snapshot. Root the values we actually
                            // decoded: FORM can detach its own cdr and collect,
                            // and the cached key must survive later clauses.
                            for value in [form, inner] {
                                if value.is_heap_object() {
                                    ctx.push_specpdl_root(value);
                                }
                            }
                            if form.is_nil() {
                                continue;
                            }
                            if !symbol_mode.unwrap(form).is_t() {
                                // Disabled sites have no cached answer: the policy
                                // belongs to this property, not every equal FORM.
                                if eval == DisplayEval::Disabled {
                                    continue;
                                }
                                let key = DisplayWhenSiteKey::at(form, site);
                                let holds = if let Some(holds) = results.get(&key) {
                                    *holds
                                } else {
                                    let holds = ctx.display_when_form_holds(
                                        form,
                                        site.object,
                                        site.position,
                                        site.buffer_position,
                                    )?;
                                    results.insert(key, holds);
                                    holds
                                };
                                if !holds {
                                    continue;
                                }
                            }
                            inner
                        } else {
                            spec
                        };
                        if site.object.is_string() && replaces_text(resolved, eval) {
                            break;
                        }
                    }
                }
                Ok(Value::NIL)
            });
            if let Some(point) = saved_point {
                ctx.restore_current_buffer_if_live(buf_id);
                if let Some(buffer) = ctx.edit.buffers.get_mut(buf_id) {
                    let target = buffer.char_pos_to_emacs_byte_pos_clamped(point);
                    buffer.goto_emacs_byte_pos(target);
                }
            }
            outcome?;
            Ok(results)
        });
        self.restore_specpdl_roots(root_scope);
        evaluated?
    }

    /// Whether the `(when FORM . SPEC)` display spec whose FORM this is
    /// applies at `position` of `object` while displaying `buffer_position`.
    ///
    /// GNU `dsafe_eval` is `dsafe_calln (true, Qeval, sexpr, Qt)`
    /// (src/xdisp.c:3170-3173): `inhibit-redisplay` and `inhibit-quit` are
    /// bound around a lexical `eval` and any error signal yields nil
    /// (src/xdisp.c:3118-3131).  The port's `safe_funcall` shape: the same
    /// bindings plus `inhibit-debugger` in place of GNU's catch-all
    /// condition handler, an error signal muted to `Ok(false)`, every other
    /// flow (a `throw`, a thread block, an exit) returned to the caller as
    /// GNU lets it unwind.  Declared, not ported: GNU's
    /// `inhibit-eval-during-redisplay` short-circuit (no such variable
    /// here), `dsafe_eval_handler`'s "Error during redisplay" line in
    /// `*Messages*` (src/xdisp.c:3098-3104; the error is logged instead),
    /// and `backtrace-on-redisplay-error` (src/xdisp.c:3159-3160). Like GNU
    /// `dsafe__call` (src/xdisp.c:3127-3136), a nested redisplay advancing
    /// `redisplay_counter` during evaluation aborts to `top-level`.
    fn display_when_form_holds(
        &mut self,
        form: Value,
        object: Value,
        position: i64,
        buffer_position: i64,
    ) -> Result<bool, Flow> {
        let symbol_mode = self.symbol_mode();
        if form.is_nil() {
            return Ok(false);
        }
        if symbol_mode.unwrap(form).is_t() {
            return Ok(true);
        }
        let count = self.specpdl().len();
        let redisplay_counter_before = self.gnu_redisplay_counter();
        let result = (|| {
            // GNU evaluates a display `when` form under these fixed
            // bindings (`Qinhibit_redisplay`, `Qinhibit_quit`,
            // `Qinhibit_debugger`, and the form's OBJECT/POSITION/
            // BUFFER_POSITION arguments); every evaluated site previously
            // re-interned all seven spellings.
            static INHIBIT_REDISPLAY: WellKnown = WellKnown::InhibitRedisplay;
            static INHIBIT_QUIT: WellKnown = WellKnown::InhibitQuit;
            static INHIBIT_DEBUGGER: WellKnown = WellKnown::InhibitDebugger;
            static OBJECT: WellKnown = WellKnown::Object;
            static POSITION: WellKnown = WellKnown::Position;
            static BUFFER_POSITION: WellKnown = WellKnown::BufferPosition;
            static EVAL_SYMBOL: WellKnown = WellKnown::Eval;
            for (symbol, value) in [
                (INHIBIT_REDISPLAY.id(), Value::T),
                (INHIBIT_QUIT.id(), Value::T),
                (INHIBIT_DEBUGGER.id(), Value::T),
                (OBJECT.id(), object),
                (POSITION.id(), Value::fixnum(position)),
                (BUFFER_POSITION.id(), Value::fixnum(buffer_position)),
            ] {
                self.try_specbind_or_unwind_to(count, symbol, value)?;
            }
            self.funcall_general(Value::symbol(&EVAL_SYMBOL), vec![form, Value::T])
        })();
        let result = if result.is_ok() && self.gnu_redisplay_counter() != redisplay_counter_before {
            Err(Flow::throw_with_symbols(
                Value::symbol("top-level"),
                Value::NIL,
                self.symbol_mode(),
            ))
        } else {
            result
        };
        match self.unbind_to_with_result(count, result).kinded() {
            Ok(value) => Ok(!value.is_nil()),
            Err(FlowKind::Signal(signal)) => {
                tracing::debug!(?signal, "display `when' form signaled; treated as nil");
                Ok(false)
            }
            Err(flow) => Err(Flow::from_kind(flow)),
        }
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

#[cfg(test)]
#[path = "tests/display_when_test.rs"]
mod tests;
