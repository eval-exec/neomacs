//! The live buffer destination of a translated Mule conversion.
//!
//! Text precedes its annotations in every refill. Undo is disabled for that
//! production phase, then restored for one grouped insert before after-change
//! and post-read conversion. Original boundary markers remain rooted until
//! the outer conversion finishes, independently of evaluator root scopes.

use super::*;
use neovm_edit::buffer::{BufferId, CharLen, InsertionType, MarkerRef, TextEditRange};
use neovm_value::error::{Flow, RetainedLispValue, signal};
use neovm_value::heap_types::LispString;
use neovm_value::tagged::SymbolMode;

#[derive(Clone, Copy)]
pub(super) enum Request {
    Insert(BufferId),
    Replace(BufferId, EmacsByteRange),
}

impl Request {
    fn buffer(self) -> BufferId {
        match self {
            Self::Insert(id) | Self::Replace(id, _) => id,
        }
    }
}

/// Conversion-local owning state. Retained values survive the public decode
/// wrapper's temporary root truncation; dropping an unsuccessful conversion
/// releases them but deliberately does not restore GNU's disabled undo list.
pub(super) struct Written {
    pub(super) buffer: BufferId,
    before: TextEditRange,
    end: EmacsBytePos,
    saved_point: TextPositionAnchor,
    undo: Option<RetainedLispValue>,
    boundary_markers: Vec<RetainedLispValue>,
    completed: bool,
}

impl Written {
    pub(super) fn original_point_geometry(&self) -> (i64, i64, i64) {
        (
            self.saved_point.char_pos().get() as i64 + 1,
            self.before.char_start().get() as i64 + 1,
            self.before.char_len().get() as i64,
        )
    }

    pub(super) fn text<H: TextHost>(&self, ctx: &H) -> Result<LispString, Flow> {
        let buffer = ctx.buffers().get(self.buffer).ok_or_else(deleted)?;
        Ok(
            buffer.buffer_substring_lisp_string_range(EmacsByteRange::new(
                self.before.byte_start(),
                self.end,
            )),
        )
    }

    pub(super) fn runs<H: TextHost>(&self, ctx: &H) -> Result<Vec<StringTextPropertyRun>, Flow> {
        let text = self.text(ctx)?;
        Ok(text
            .intervals()
            .object_interval_plist_runs_for_char_len(CharLen::new(text.schars()))
            .into_iter()
            .filter(|run| !run.plist().is_nil())
            .map(|run| StringTextPropertyRun {
                start: run.start().get(),
                end: run.end().get(),
                plist: run.plist(),
            })
            .collect())
    }

    pub(super) fn append<H: TextHost>(&mut self, ctx: &mut H, bytes: &[u8]) -> Result<(), Flow> {
        if bytes.is_empty() {
            return Ok(());
        }
        let text = LispString::from_emacs_bytes(bytes.to_vec());
        let multibyte = ctx
            .buffers()
            .get(self.buffer)
            .ok_or_else(deleted)?
            .get_multibyte();
        let stored = coding_result_for_buffer_multibyte(&text, multibyte);
        // insert_from_gap does not advance PT (insdel.c:1167). Keep our
        // insertion cursor separate from the Lisp-visible point.
        ctx.buffers_view_mut()
            .goto_buffer_emacs_byte_pos(self.buffer, self.end)
            .ok_or_else(deleted)?;
        ctx.buffers_view_mut()
            .insert_lisp_string_into_buffer(self.buffer, &stored)
            .ok_or_else(deleted)?;
        self.end = ctx
            .buffers()
            .get(self.buffer)
            .ok_or_else(deleted)?
            .point_emacs_byte_pos();
        self.restore_origin(ctx)
    }

    fn restore_origin<H: TextHost>(&self, ctx: &mut H) -> Result<(), Flow> {
        ctx.buffers_view_mut()
            .goto_buffer_emacs_byte_pos(self.buffer, self.before.byte_start())
            .ok_or_else(deleted)?;
        Ok(())
    }

    /// Synchronize both bytes and intervals. LispString equality deliberately
    /// ignores properties, so identical bytes cannot skip interval updates.
    fn synchronize<H: TextHost>(&mut self, ctx: &mut H, text: &LispString) -> Result<(), Flow> {
        let stored = coding_result_for_buffer_multibyte(
            text,
            ctx.buffers()
                .get(self.buffer)
                .ok_or_else(deleted)?
                .get_multibyte(),
        );
        let rooted = RetainedLispValue::from(Value::heap_string(stored));
        let stored = rooted
            .as_ref()
            .as_lisp_string()
            .expect("retained conversion string")
            .clone();
        let current = self.text(ctx)?;
        let previous = ctx.buffers().current_buffer_id();
        ctx.buffers_view_mut().set_current(self.buffer);
        let result = inhibit_hooks(ctx, |ctx| {
            ctx.buffers_view_mut().set_current(self.buffer);
            if current != stored {
                ctx.buffers_view_mut()
                    .replace_buffer_emacs_byte_range_lisp_string(
                        self.buffer,
                        EmacsByteRange::new(self.before.byte_start(), self.end),
                        &stored,
                    )
                    .ok_or_else(deleted)?;
            } else {
                let old = current
                    .intervals()
                    .object_interval_plist_runs_for_char_len(CharLen::new(current.schars()));
                let new = stored
                    .intervals()
                    .object_interval_plist_runs_for_char_len(CharLen::new(stored.schars()));
                let same = old.len() == new.len()
                    && old.iter().zip(&new).all(|(a, b)| {
                        a.start() == b.start()
                            && a.end() == b.end()
                            && neovm_value::value::eq_value(&a.plist(), &b.plist())
                    });
                if !same {
                    let chars = neovm_edit::buffer::CharRange::from_start_len(
                        self.before.char_start(),
                        CharLen::new(stored.schars()),
                    );
                    ctx.buffers_view_mut()
                        .clear_inserted_plain_text_properties_in_char_range(self.buffer, chars)
                        .ok_or_else(deleted)?;
                    let origin = self.before.char_start().get() as i64 + 1;
                    for run in new {
                        if !run.plist().is_nil() {
                            neovm_edit::emacs_core::textprop::builtin_set_text_properties(
                                ctx,
                                vec![
                                    Value::fixnum(origin + run.start().get() as i64),
                                    Value::fixnum(origin + run.end().get() as i64),
                                    run.plist(),
                                    Value::NIL,
                                ],
                            )?;
                        }
                    }
                }
            }
            self.end = EmacsBytePos::new(self.before.byte_start().get() + stored.sbytes());
            Ok(())
        });
        if let Some(previous) = previous {
            ctx.buffers_view_mut().set_current(previous);
        }
        result
    }

    /// GNU coding.c:7483-7486 restores undo and records one insertion before
    /// decode_coding_object signals after-change and runs the post-read hook.
    pub(super) fn complete_production<H: TextHost>(
        &mut self,
        ctx: &mut H,
        text: &LispString,
        produced: CharLen,
    ) -> Result<(), Flow> {
        if self.completed {
            return Ok(());
        }
        self.synchronize(ctx, text)?;
        self.restore_origin(ctx)?;
        let saved = self.undo.take().expect("production owns saved undo list");
        let mut undo = *saved.as_ref();
        // GNU uses produced_char here, even when a unibyte destination
        // stores more bytes. Storage endpoints remain independent.
        neovm_edit::buffer::undo_list_record_insert(
            &mut undo,
            self.before.char_start(),
            produced,
        );
        ctx.buffers_view_mut()
            .set_buffer_undo_list(self.buffer, undo)
            .ok_or_else(deleted)?;
        self.completed = true;
        let previous = ctx.buffers().current_buffer_id();
        ctx.buffers_view_mut().set_current(self.buffer);
        let result = neovm_edit::emacs_core::editfns::signal_after_change_chars(
            ctx,
            self.before.char_start(),
            self.before.char_len(),
            produced,
        );
        if let Some(previous) = previous {
            ctx.buffers_view_mut().set_current(previous);
        }
        result
    }

    /// Post-read mutations are undo-inhibited separately; original boundary
    /// markers are repaired only now (coding.c:8221-8268).
    pub(super) fn finish<H: TextHost>(
        mut self,
        ctx: &mut H,
        text: &LispString,
        restore_point: bool,
    ) -> Result<(), Flow> {
        assert!(
            self.completed,
            "production must finish before post-read conversion"
        );
        let undo = RetainedLispValue::from(
            ctx.buffers()
                .get(self.buffer)
                .ok_or_else(deleted)?
                .get_undo_list(),
        );
        ctx.buffers_view_mut()
            .set_buffer_undo_list(self.buffer, Value::T)
            .ok_or_else(deleted)?;
        let result = self.synchronize(ctx, text);
        let restored = ctx
            .buffers_view_mut()
            .set_buffer_undo_list(self.buffer, *undo.as_ref())
            .ok_or_else(deleted);
        result?;
        restored?;
        let buffer = ctx.buffers().get(self.buffer).ok_or_else(deleted)?;
        let start = TextPositionAnchor::new(self.before.char_start(), self.before.byte_start());
        let end = TextPositionAnchor::new(
            buffer
                .emacs_byte_pos_to_lisp_char_pos(self.end)
                .to_char_pos(),
            self.end,
        );
        let root = ctx.buffers().shared_text_root_id(self.buffer);
        for value in &self.boundary_markers {
            // SAFETY: the owning handle roots this marker through this call.
            let marker = unsafe { MarkerRef::from_value(value.as_ref()) }.expect("captured marker");
            let Some(id) = marker.buffer_id() else {
                continue;
            };
            if ctx.buffers().shared_text_root_id(id) != root {
                continue;
            }
            let position = if marker.insertion_type() == InsertionType::After {
                start
            } else {
                end
            };
            ctx.buffers_view_mut()
                .move_marker_ref_to_anchor(id, marker, position)
                .ok_or_else(deleted)?;
        }
        if restore_point {
            ctx.buffers_view_mut()
                .set_buffer_point_anchor(self.buffer, self.saved_point)
                .ok_or_else(deleted)?;
        }
        Ok(())
    }
}

pub(super) struct Sink<'a, H: TextHost> {
    ctx: &'a mut H,
    previous: Option<BufferId>,
    written: Option<Written>,
}

impl<'a, H: TextHost> Sink<'a, H> {
    pub(super) fn begin(ctx: &'a mut H, request: Request) -> Result<Self, Flow> {
        let previous = ctx.buffers().current_buffer_id();
        ctx.buffers_view_mut().set_current(request.buffer());
        let setup = (|| {
            let buffer = ctx.buffers().get(request.buffer()).ok_or_else(deleted)?;
            let mut saved_point = buffer.point_anchor();
            let bytes = match request {
                Request::Insert(_) => EmacsByteRange::new(
                    buffer.point_emacs_byte_pos(),
                    buffer.point_emacs_byte_pos(),
                ),
                Request::Replace(_, bytes) => bytes,
            };
            let range =
                neovm_edit::emacs_core::editfns::buffer_edit_range_for_byte_range_in_manager(
                    ctx.buffers(),
                    request.buffer(),
                    bytes,
                )?;
            let mut boundary_markers = Vec::new();
            if matches!(request, Request::Replace(_, _)) {
                buffer.walk_marker_chain_for_dump(|ptr, data| {
                    let boundary = if data.insertion_type() {
                        range.char_start()
                    } else {
                        range.char_end()
                    };
                    if data.charpos == boundary {
                        // SAFETY: chain traversal lends a live marker; pinning
                        // it performs no Lisp callback or collection.
                        let marker = unsafe { MarkerRef::new(ptr) };
                        boundary_markers.push(RetainedLispValue::from(
                            marker.as_value().expect("live marker"),
                        ));
                    }
                });
                // GNU saves the old point, then moves to FROM before
                // before-change callbacks and deletion (coding.c:8114-8118).
                // In particular deletion undo must not see the old PT==TO.
                ctx.buffers_view_mut()
                    .goto_buffer_emacs_byte_pos(request.buffer(), range.byte_start())
                    .ok_or_else(deleted)?;
            }
            let prepared = neovm_edit::emacs_core::editfns::PendingTextEdit::new(
                range,
                neovm_edit::emacs_core::editfns::RemeasureRule::ReplaceRange,
            )
            .prepare(ctx)?
            .ok_or_else(deleted)?;
            let (id, before) = if matches!(request, Request::Insert(_)) {
                // GNU captures the destination's point after before-change
                // callbacks, and does not follow a callback's buffer switch.
                let id = request.buffer();
                ctx.buffers_view_mut().set_current(id);
                let buffer = ctx.buffers().get(id).ok_or_else(deleted)?;
                saved_point = buffer.point_anchor();
                let at = buffer.point_emacs_byte_pos();
                (
                    id,
                    neovm_edit::emacs_core::editfns::buffer_edit_range_for_byte_range_in_manager(
                        ctx.buffers(),
                        id,
                        EmacsByteRange::new(at, at),
                    )?,
                )
            } else {
                (
                    ctx.buffers().current_buffer_id().ok_or_else(deleted)?,
                    prepared.range(),
                )
            };
            ctx.buffers_view_mut()
                .delete_buffer_measured_region(id, before)
                .ok_or_else(deleted)?;
            ctx.buffers_view_mut()
                .goto_buffer_emacs_byte_pos(id, before.byte_start())
                .ok_or_else(deleted)?;
            ctx.buffers_view_mut()
                .prepare_coding_insert_undo(id, before.char_start())
                .ok_or_else(deleted)?;
            let undo =
                RetainedLispValue::from(ctx.buffers().get(id).ok_or_else(deleted)?.get_undo_list());
            ctx.buffers_view_mut()
                .set_buffer_undo_list(id, Value::T)
                .ok_or_else(deleted)?;
            Ok(Written {
                buffer: id,
                before,
                end: before.byte_start(),
                saved_point,
                undo: Some(undo),
                boundary_markers,
                completed: false,
            })
        })();
        match setup {
            Ok(written) => Ok(Self {
                ctx,
                previous,
                written: Some(written),
            }),
            Err(flow) => {
                if let Some(previous) = previous {
                    ctx.buffers_view_mut().set_current(previous);
                }
                Err(flow)
            }
        }
    }

    pub(super) fn origin(&self) -> i64 {
        self.written
            .as_ref()
            .expect("active sink")
            .before
            .char_start()
            .get() as i64
            + 1
    }

    pub(super) fn written(&mut self) -> Written {
        self.written.take().expect("single sink handoff")
    }

    pub(super) fn translation(
        &self,
        coding: RuntimeCodingSystem,
    ) -> crate::emacs_core::coding::ResolvedTranslationTables {
        crate::emacs_core::coding::ResolvedTranslationTables::resolve_registered(
            &*self.ctx, coding, false,
        )
    }

    pub(super) fn symbol_mode(&self) -> SymbolMode {
        self.ctx.symbol_mode()
    }
}

impl<H: TextHost> emacs_mule::TranslationDestination for Sink<'_, H> {
    fn produce(&mut self, bytes: &[u8]) -> Result<(), Flow> {
        self.written
            .as_mut()
            .expect("active sink")
            .append(self.ctx, bytes)
    }

    fn put_property(
        &mut self,
        from: i64,
        to: i64,
        property: Value,
        value: Value,
    ) -> Result<(), Flow> {
        let retained = RetainedLispValue::from(value);
        let target = self.written.as_ref().expect("active sink").buffer;
        let previous = self.ctx.buffers().current_buffer_id();
        self.ctx.buffers_view_mut().set_current(target);
        let result = inhibit_hooks(self.ctx, |ctx| {
            ctx.buffers_view_mut().set_current(target);
            neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
                ctx,
                Value::fixnum(from),
                Value::fixnum(to),
                property,
                *retained.as_ref(),
                Value::NIL,
            )
            .map(|_| ())
        });
        if let Some(previous) = previous {
            self.ctx.buffers_view_mut().set_current(previous);
        }
        result
    }
}

impl<H: TextHost> Drop for Sink<'_, H> {
    fn drop(&mut self) {
        if let Some(written) = &self.written {
            let _ = written.restore_origin(self.ctx);
        }
        if let Some(previous) = self.previous {
            self.ctx.buffers_view_mut().set_current(previous);
        }
    }
}

fn inhibit_hooks<H: TextHost>(
    ctx: &mut H,
    action: impl FnOnce(&mut H) -> Result<(), Flow>,
) -> Result<(), Flow> {
    let count = ctx.specpdl_index();
    ctx.try_specbind_or_unwind_to(
        count,
        neovm_edit::emacs_core::editfns::inhibit_modification_hooks_symbol(),
        Value::T,
    )?;
    let result = action(ctx).map(|_| Value::NIL);
    ctx.unbind_to_with_result(count, result).map(|_| ())
}

fn deleted() -> Flow {
    signal("error", vec![Value::string("Selecting deleted buffer")])
}
