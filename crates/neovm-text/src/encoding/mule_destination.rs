//! The live buffer destination of a translated Mule conversion.
//!
//! Text precedes its annotations in every refill. Undo is disabled for that
//! production phase, then restored for one grouped insert before after-change
//! and post-read conversion. Original boundary markers remain rooted until
//! the outer conversion finishes, independently of evaluator root scopes.

use super::*;
use neovm_edit::buffer::{BufferId, CharLen, InsertionType, MarkerRef, TextEditRange};
use neovm_edit::emacs_core::editfns::{
    CodingGapRole, CodingObjectEdit, CodingSeat, ConversionRoot,
};
use neovm_value::error::{Flow, RetainedLispValue, signal};
use neovm_value::heap_types::LispString;
use neovm_value::tagged::SymbolMode;

#[derive(Clone, Copy)]
pub(super) enum Request {
    Insert(BufferId),
    Replace(BufferId, EmacsByteRange),
    FileGap { buffer: BufferId },
}

impl Request {
    fn buffer(self) -> BufferId {
        match self {
            Self::Insert(id) | Self::Replace(id, _) | Self::FileGap { buffer: id, .. } => id,
        }
    }

    fn destination(self) -> Destination {
        match self {
            Self::Insert(_) | Self::Replace(_, _) => Destination::Object,
            Self::FileGap { .. } => Destination::FileGap,
        }
    }
}

/// Undo policy is chosen only after preparation and live table resolution.
enum ProductionUndo {
    Prepared,
    OrdinaryFileGap,
    Decoder(RetainedLispValue),
    Completed,
}

/// Object conversion and FileGap have distinct observable callback phases.
#[derive(Clone, Copy)]
enum Destination {
    Object,
    FileGap,
}

/// Conversion-local owning state. Retained values survive the public decode
/// wrapper's temporary root truncation; dropping an unsuccessful conversion
/// releases them but deliberately does not restore GNU's disabled undo list.
pub(super) struct Written {
    pub(super) buffer: BufferId,
    before: TextEditRange,
    end: EmacsBytePos,
    saved_point: TextPositionAnchor,
    production: ProductionUndo,
    boundary_markers: Vec<RetainedLispValue>,
    produced: i64,
    produced_bytes: i64,
    destination: Destination,
    /// Before-change capability for every chunk of this production.
    /// `None` when the edit is a file-gap continuation or the prepared
    /// buffer is not the one this owner writes. Those arms seal inside
    /// the buffer module and do not remint here.
    permit: Option<neovm_edit::buffer::ModificationPermit>,
    /// `deactivate-mark` in the caller's buffer, read before any `set_buffer`
    /// and pinned before `prepare` runs before-change.
    ///
    /// The hook may set that binding to nil and collect. This collector does
    /// not scan the Rust stack. [`ConversionRoot`] pins the value; publish
    /// re-reads [`ConversionRoot::current`]. The field is not a raw `Value`.
    caller_deactivate_mark: ConversionRoot,
    caller_mark_published: bool,
    /// Post-read follows this notification. The saved mark stays `t` through
    /// that hook and is written afterwards (coding.c:8178, then 8260).
    defer_caller_mark: bool,
    /// Caller to put back after the deferred mark write. Notify leaves the
    /// after-change buffer current so post-read runs there.
    caller_restore_after_post_read: Option<BufferId>,
    /// Shared with the generic doors. In-place re-selects the source before
    /// the mark write (coding.c:8216). Other-buffer decode and the file gap
    /// write into the buffer after-change and post-read left current.
    edit: CodingObjectEdit,
}

impl Written {
    /// Adopt complete generic output before a FileGap post-read callback.
    /// File I/O already ran preparation; only production and grouped undo
    /// remain. The same owner handles Mule's incremental and this complete text.
    pub(super) fn from_completed_file_text<H: TextHost>(
        ctx: &mut H,
        buffer: BufferId,
        coding: RuntimeCodingSystem,
        text: &LispString,
        produced: i64,
    ) -> Result<Self, Flow> {
        let produced = CharLen::new(usize::try_from(produced).map_err(|_| invalid_endpoint())?);
        let mut sink = Sink::begin(ctx, Request::FileGap { buffer }, false)?;
        // A post-read callback disqualifies the ASCII gap shortcut in GNU.
        sink.select_production(coding, false)?;
        let mut written = sink.written();
        drop(sink);
        written.complete_production(ctx, text, produced)?;
        Ok(written)
    }

    pub(super) fn is_file_gap(&self) -> bool {
        match self.destination {
            Destination::Object => false,
            Destination::FileGap => true,
        }
    }

    pub(super) fn logical_produced(&self) -> i64 {
        self.produced
    }

    /// GNU restores point using produced_char in multibyte buffers and
    /// produced bytes in unibyte buffers, without counting after-change edits.
    pub(super) fn storage_units<H: TextHost>(&self, ctx: &H) -> Result<i64, Flow> {
        let buffer = ctx.buffers().get(self.buffer).ok_or_else(deleted)?;
        Ok(if buffer.get_multibyte() {
            self.produced
        } else {
            self.produced_bytes
        })
    }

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
                plist: run.plist().expose_to_lisp(),
            })
            .collect())
    }

    pub(super) fn append<H: TextHost>(&mut self, ctx: &mut H, bytes: &[u8]) -> Result<(), Flow> {
        if bytes.is_empty() || matches!(self.production, ProductionUndo::OrdinaryFileGap) {
            // The ASCII gap shortcut publishes only its final EOL-adjusted
            // text. Even LAST tail bytes must not create a separate undo edit.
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
        let id = self.buffer;
        let cursor = self.end;
        ctx.buffers_view_mut()
            .goto_buffer_emacs_byte_pos(id, cursor)
            .ok_or_else(deleted)?;
        if let Some(permit) = &self.permit {
            neovm_edit::emacs_core::editfns::ModificationLease::insert_storage_in_view(
                &mut ctx.buffers_view_mut(),
                permit,
                &stored,
            )
            .ok_or_else(deleted)?;
        } else {
            ctx.buffers_view_mut()
                .insert_prepared_file_storage(id, &stored)
                .ok_or_else(deleted)?;
        }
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
        let _ =
            ctx.select_current_buffer(self.buffer, neovm_edit::buffer::BufferRecording::Recorded);
        let result = inhibit_hooks(ctx, |ctx| {
            let _ = ctx
                .select_current_buffer(self.buffer, neovm_edit::buffer::BufferRecording::Recorded);
            if matches!(self.production, ProductionUndo::OrdinaryFileGap) {
                // No output has been committed in this mode, including LAST
                // tails. Use a true insertion: replacing an empty range would
                // also record an empty deletion and a second first-change entry.
                debug_assert_eq!(self.end, self.before.byte_start());
                let id = self.buffer;
                let at = self.before.byte_start();
                ctx.buffers_view_mut()
                    .goto_buffer_emacs_byte_pos(id, at)
                    .ok_or_else(deleted)?;
                if let Some(permit) = &self.permit {
                    neovm_edit::emacs_core::editfns::ModificationLease::insert_storage_in_view(
                        &mut ctx.buffers_view_mut(),
                        permit,
                        &stored,
                    )
                    .ok_or_else(deleted)?;
                } else {
                    ctx.buffers_view_mut()
                        .insert_prepared_file_storage(id, &stored)
                        .ok_or_else(deleted)?;
                }
            } else if current != stored {
                let id = self.buffer;
                let range = EmacsByteRange::new(self.before.byte_start(), self.end);
                if let Some(permit) = &self.permit {
                    ctx.buffers_view_mut()
                        .replace_emacs_bytes(permit, range, &stored)
                        .ok_or_else(deleted)?;
                } else {
                    ctx.buffers_view_mut()
                        .replace_coding_continuation(id, range, &stored)
                        .ok_or_else(deleted)?;
                }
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
                            && a.plist().eq_spine(b.plist())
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
                                    run.plist().expose_to_lisp(),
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
            let _ =
                ctx.select_current_buffer(previous, neovm_edit::buffer::BufferRecording::Recorded);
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
        if matches!(self.production, ProductionUndo::Completed) {
            return Ok(());
        }
        self.synchronize(ctx, text)?;
        self.restore_origin(ctx)?;
        match std::mem::replace(&mut self.production, ProductionUndo::Completed) {
            ProductionUndo::OrdinaryFileGap => {
                // synchronize performed the one ordinary insertion with undo
                // enabled, preserving record_point's pre-first-change boundary.
            }
            ProductionUndo::Decoder(saved) => {
                ctx.buffers_view_mut()
                    .set_buffer_undo_list(self.buffer, *saved.as_ref())
                    .ok_or_else(deleted)?;
                // Full decode pre-recorded first-change, then suppressed all
                // incremental writes. Record the grouped insert against that list.
                ctx.buffers_view_mut()
                    .record_coding_insert_undo(self.buffer, self.before.char_start(), produced)
                    .ok_or_else(deleted)?;
            }
            ProductionUndo::Prepared | ProductionUndo::Completed => {
                unreachable!("production policy is selected once before decoding")
            }
        }
        self.produced = produced.get() as i64;
        self.produced_bytes = (self.end.get() - self.before.byte_start().get()) as i64;
        match self.destination {
            Destination::Object => {}
            Destination::FileGap => {
                // GNU insert_from_gap_1 records physical production before
                // post-read may move point, edit text, or parse the buffer.
                ctx.treesit_note_buffer_change(self.buffer, self.before.byte_start());
                ctx.treesit_finish_buffer_edit(self.buffer, self.end);
            }
        }
        Ok(())
    }

    pub(super) fn notify_after_change<H: TextHost>(
        &mut self,
        ctx: &mut H,
        defer_caller_mark: bool,
    ) -> Result<(), Flow> {
        // Object notification precedes post-read and is nonnegative. The
        // file caller notifies only for a positive post-read produced count.
        let produced =
            CharLen::new(usize::try_from(self.produced).map_err(|_| invalid_endpoint())?);
        let previous = ctx.buffers().current_buffer_id();
        let _ =
            ctx.select_current_buffer(self.buffer, neovm_edit::buffer::BufferRecording::Recorded);
        // fileio.c:5133 notifies from PT after the live post-read hook;
        // decode_coding_object instead uses its original destination origin.
        let start = match self.destination {
            Destination::Object => self.before.char_start(),
            Destination::FileGap => ctx
                .buffers()
                .get(self.buffer)
                .ok_or_else(deleted)?
                .point_anchor()
                .char_pos(),
        };
        let result = match self.destination {
            Destination::Object => neovm_edit::emacs_core::editfns::signal_after_change_chars(
                ctx,
                start,
                self.before.char_len(),
                produced,
            ),
            Destination::FileGap => {
                neovm_edit::emacs_core::editfns::signal_file_gap_after_change_chars(
                    ctx, start, produced,
                )
            }
        };
        // GNU `decode_coding_object` writes the caller's saved value into
        // whatever buffer after-change left current (coding.c:8260), before
        // the unwind restores the caller. A hook that switches buffers
        // therefore receives the value; the destination keeps `t` from prepare.
        // Post-read runs in that same buffer while the value is still `t`
        // (coding.c:8178-8195), so a following post-read defers the write and
        // the restore.
        // `decode_coding_gap` (insert-file-contents) does not restore
        // `Vdeactivate_mark`. A post-read assignment has to survive.
        // `decode_coding_object` does restore, and that path passes
        // `defer_caller_mark` or publishes here.
        if result.is_ok() && !defer_caller_mark && !matches!(self.destination, Destination::FileGap)
        {
            self.publish_caller_deactivate_mark(ctx, false)?;
        }
        if result.is_ok() && defer_caller_mark {
            self.defer_caller_mark = true;
            self.caller_restore_after_post_read = previous;
        } else if matches!(self.destination, Destination::Object) {
            if let Some(previous) = previous {
                let _ = ctx
                    .select_current_buffer(previous, neovm_edit::buffer::BufferRecording::Recorded);
            }
        }
        result
    }

    /// Run post-read in the authoritative destination, after object after-change
    /// (the FileGap caller notifies later). Only this phase contributes deltas.
    /// Both destinations protect undo/current restoration on Flow and panic.
    pub(super) fn post_read_conversion<H: TextHost>(
        &mut self,
        ctx: &mut H,
        hook: SymId,
        produced: i64,
    ) -> Result<i64, Flow> {
        debug_assert!(
            matches!(self.production, ProductionUndo::Completed),
            "production precedes post-read conversion"
        );
        let previous = ctx.buffers().current_buffer_id();
        // Notify already left the after-change buffer current when post-read
        // was deferred. Selecting the destination here would undo a hook's
        // `set-buffer` before the post-read function runs.
        if !self.defer_caller_mark {
            let _ = ctx
                .select_current_buffer(self.buffer, neovm_edit::buffer::BufferRecording::Recorded);
        }
        // GNU measures and disables undo in the buffer that is current after
        // after-change, then moves that buffer's point to `dst_pos`
        // (coding.c:8180-8191). That buffer is not always the destination.
        let undo_buffer = ctx.buffers().current_buffer_id().ok_or_else(deleted)?;
        let buffer = ctx.buffers().get(undo_buffer).ok_or_else(deleted)?;
        let old_chars = buffer.total_char_len().get() as i64;
        let old_bytes = buffer.total_emacs_byte_len().get() as i64;
        let undo = RetainedLispValue::from(buffer.get_undo_list());
        ctx.buffers_view_mut()
            .set_buffer_undo_list(undo_buffer, Value::T)
            .ok_or_else(deleted)?;
        let origin = self.before.byte_start();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let current = ctx.buffers().current_buffer_id().ok_or_else(deleted)?;
            ctx.buffers_view_mut()
                .goto_buffer_emacs_byte_pos(current, origin)
                .ok_or_else(deleted)?;
            let form = Value::list(vec![
                Value::symbol("funcall"),
                quote_value(Value::from_sym_id(hook)),
                Value::fixnum(produced),
            ]);
            // Production's inhibit binding has ended. Hook edits run their
            // ordinary modification callbacks; only undo is disabled here.
            let value = ctx.eval_sub(form)?;
            if !matches!(value.as_fixnum(), Some(n) if n >= 0) {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("wholenump"), value],
                ));
            }
            let measured = ctx.buffers().current_buffer().ok_or_else(deleted)?;
            let char_delta = measured.total_char_len().get() as i64 - old_chars;
            let byte_delta = measured.total_emacs_byte_len().get() as i64 - old_bytes;
            self.produced_bytes = self
                .produced_bytes
                .checked_add(byte_delta)
                .ok_or_else(invalid_endpoint)?;
            produced
                .checked_add(char_delta)
                .ok_or_else(invalid_endpoint)
        }));
        // One protected cleanup: undo first, then the destination's existing
        // current-buffer policy, before propagating Flow or the original panic.
        // FileGap measures CURRENT before this unwind; object conversion keeps
        // its destination measurement and restores its previous caller buffer.
        let restored = ctx
            .buffers_view_mut()
            .set_buffer_undo_list(undo_buffer, undo.current())
            .ok_or_else(deleted);
        // The hook has returned. In-place re-selects the source first
        // (coding.c:8216); other-buffer decode writes into the buffer the
        // hook left current. Then the caller's saved value replaces `t`.
        // A signaled post-read never reaches coding.c:8260, so `t` from
        // prepare stays. Publishing the caller's value here is the mule
        // regression against that.
        let hook_returned = matches!(result, Ok(Ok(_)));
        if self.defer_caller_mark && !hook_returned {
            self.caller_mark_published = true;
        }
        let publish_error = if self.defer_caller_mark && hook_returned {
            if self.edit.reselect_destination_before_mark() {
                let _ = ctx.select_current_buffer(
                    self.buffer,
                    neovm_edit::buffer::BufferRecording::Recorded,
                );
            }
            self.publish_caller_deactivate_mark(ctx, false).err()
        } else {
            None
        };
        if let Some(caller) = self.caller_restore_after_post_read.take() {
            let _ =
                ctx.select_current_buffer(caller, neovm_edit::buffer::BufferRecording::Recorded);
        } else {
            match self.destination {
                Destination::Object => {
                    if let Some(previous) = previous {
                        let _ = ctx.select_current_buffer(
                            previous,
                            neovm_edit::buffer::BufferRecording::Recorded,
                        );
                    }
                }
                Destination::FileGap => {
                    let _ = ctx.select_current_buffer(
                        self.buffer,
                        neovm_edit::buffer::BufferRecording::Recorded,
                    );
                }
            }
        }
        let produced = match result {
            Ok(result) => result?,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        restored?;
        if let Some(error) = publish_error {
            return Err(error);
        }
        self.produced = produced;
        Ok(produced)
    }

    /// Repair successful-conversion geometry without replaying text captured
    /// before arbitrary after-change or post-read callbacks.
    pub(super) fn finish<H: TextHost>(
        mut self,
        ctx: &mut H,
        restore_point: bool,
    ) -> Result<(), Flow> {
        debug_assert!(
            matches!(self.production, ProductionUndo::Completed),
            "production must finish before completion"
        );
        let start = TextPositionAnchor::new(self.before.char_start(), self.before.byte_start());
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
                // GNU repairs marker coordinates from coding's counters,
                // not callback-mutated text (coding.c:8260-8265). A signed
                // produced count needs a coordinate only for this marker;
                // named and file insertion may legitimately return negatives.
                TextPositionAnchor::new(
                    neovm_edit::buffer::CharPos0::new(shifted_position(
                        self.before.char_start().get(),
                        self.storage_units(ctx)?,
                    )?),
                    EmacsBytePos::new(shifted_position(
                        self.before.byte_start().get(),
                        self.produced_bytes,
                    )?),
                )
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
        // Paths that never ran after-change still owe the caller's value on
        // the destination (coding.c:8260). `decode_coding_gap` does not.
        // Selecting the destination here does not change the buffer a
        // successful after-change already published into.
        if !matches!(self.destination, Destination::FileGap) {
            self.publish_caller_deactivate_mark(ctx, true)?;
        }
        Ok(())
    }

    /// Write the caller's `deactivate-mark` once.
    ///
    /// `select_destination` is the fallback for a production that skipped
    /// after-change. The after-change tail passes false so a hook's
    /// `set-buffer` stays the buffer that receives the value.
    fn publish_caller_deactivate_mark<H: TextHost>(
        &mut self,
        ctx: &mut H,
        select_destination: bool,
    ) -> Result<(), Flow> {
        if self.caller_mark_published {
            return Ok(());
        }
        let previous = if select_destination {
            let previous = ctx.buffers().current_buffer_id();
            let _ = ctx
                .select_current_buffer(self.buffer, neovm_edit::buffer::BufferRecording::Recorded);
            previous
        } else {
            None
        };
        ctx.set_variable(
            Value::from_sym_id(intern("deactivate-mark")),
            self.caller_deactivate_mark.current(),
        )?;
        if let Some(previous) = previous {
            let _ =
                ctx.select_current_buffer(previous, neovm_edit::buffer::BufferRecording::Recorded);
        }
        self.caller_mark_published = true;
        Ok(())
    }
}

pub(super) struct Sink<'a, H: TextHost> {
    ctx: &'a mut H,
    previous: Option<BufferId>,
    written: Option<Written>,
    source: Option<RetainedLispValue>,
}

impl<'a, H: TextHost> Sink<'a, H> {
    pub(super) fn begin(
        ctx: &'a mut H,
        request: Request,
        leave_destination_current_on_error: bool,
    ) -> Result<Self, Flow> {
        // GNU reads `Vdeactivate_mark` in the caller's buffer before any
        // `set_buffer` (coding.c:8081 decode, 8314 encode). Pin before
        // `prepare`: before-change can drop the binding and collect, and a
        // `Value` copied onto this stack is not a root.
        let caller_deactivate_mark =
            ConversionRoot::pin(ctx.visible_variable_value_or_nil(intern("deactivate-mark")));
        let edit = match request {
            Request::Insert(_) => {
                CodingObjectEdit::new(CodingSeat::OtherBuffer, CodingGapRole::Decode)
            }
            Request::Replace(_, _) => {
                CodingObjectEdit::new(CodingSeat::InPlace, CodingGapRole::Decode)
            }
            Request::FileGap { .. } => {
                CodingObjectEdit::new(CodingSeat::FileGap, CodingGapRole::Decode)
            }
        };
        let previous = ctx.buffers().current_buffer_id();
        let _ = ctx.select_current_buffer(
            request.buffer(),
            neovm_edit::buffer::BufferRecording::Recorded,
        );
        let setup = (|| {
            let buffer = ctx.buffers().get(request.buffer()).ok_or_else(deleted)?;
            let mut saved_point = buffer.point_anchor();
            let bytes = match request {
                Request::Insert(_) | Request::FileGap { .. } => EmacsByteRange::new(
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
            let (prepared_range, prepared_permit) = match request {
                Request::FileGap { .. } => (range, None),
                Request::Replace(_, _) => {
                    // The same named destination `replace_coding_region` uses.
                    // A before-change hook may switch buffers; the replacement
                    // still belongs to this buffer, so the mule door and the
                    // generic door edit the same one.
                    let named = request.buffer();
                    let session = neovm_edit::emacs_core::editfns::PendingTextEdit::new(
                        range,
                        neovm_edit::emacs_core::editfns::RemeasureRule::ReplaceRange,
                    )
                    .prepare_named(ctx, named)?
                    .ok_or_else(deleted)?;
                    (session.range(), Some(session.into_permit()))
                }
                Request::Insert(_) => {
                    let session = neovm_edit::emacs_core::editfns::PendingTextEdit::new(
                        range,
                        neovm_edit::emacs_core::editfns::RemeasureRule::ReplaceRange,
                    )
                    .prepare(ctx)?
                    .ok_or_else(deleted)?;
                    (session.range(), Some(session.into_permit()))
                }
            };
            let (id, before) = if matches!(request, Request::Insert(_) | Request::FileGap { .. }) {
                // GNU captures the destination's point after before-change
                // callbacks, and does not follow a callback's buffer switch.
                let id = request.buffer();
                let _ =
                    ctx.select_current_buffer(id, neovm_edit::buffer::BufferRecording::Recorded);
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
                // In-place. `prepare_named` already re-selected the destination.
                // Following the hook's buffer here made this door edit a
                // different buffer than `replace_coding_region`.
                (request.buffer(), prepared_range)
            };
            // Before-change callbacks may edit the source. Retain the
            // actual prepared span before deleting it, not its earlier copy.
            let source = if matches!(request, Request::Replace(_, _)) {
                let text = ctx
                    .buffers()
                    .get(id)
                    .ok_or_else(deleted)?
                    .buffer_substring_lisp_string_range(EmacsByteRange::new(
                        before.byte_start(),
                        before.byte_end(),
                    ));
                Some(RetainedLispValue::from(Value::heap_string(text)))
            } else {
                None
            };
            if matches!(request, Request::FileGap { .. }) {
                // Capture the actual insertion point after preparation ran
                // Lisp, and the pre-production revision/line-column geometry.
                // Both streamed Mule and completed generic output use this
                // owner, so they share the same physical parser transaction.
                ctx.treesit_begin_buffer_edit(id, before.byte_range());
            }
            // Insert re-selects the requested destination after a hook switches
            // away. Keep the prepared permit only when it names that buffer.
            // A mismatch or a file gap edits `id` through a named owner. Do
            // not retarget `id` to the permit after the range was remeasured.
            let permit = match prepared_permit {
                Some(permit) if permit.buffer_id() == id => Some(permit),
                _ => None,
            };
            if !before.is_empty() {
                if let Some(permit) = &permit {
                    ctx.buffers_view_mut()
                        .delete_measured(permit, before)
                        .ok_or_else(deleted)?;
                } else {
                    ctx.buffers_view_mut()
                        .delete_coding_continuation(id, before)
                        .ok_or_else(deleted)?;
                }
            }
            ctx.buffers_view_mut()
                .goto_buffer_emacs_byte_pos(id, before.byte_start())
                .ok_or_else(deleted)?;
            Ok((
                Written {
                    buffer: id,
                    before,
                    end: before.byte_start(),
                    saved_point,
                    production: ProductionUndo::Prepared,
                    boundary_markers,
                    produced: 0,
                    produced_bytes: 0,
                    destination: request.destination(),
                    permit,
                    caller_deactivate_mark,
                    caller_mark_published: false,
                    defer_caller_mark: false,
                    caller_restore_after_post_read: None,
                    edit,
                },
                source,
            ))
        })();
        match setup {
            Ok((written, source)) => Ok(Self {
                ctx,
                previous,
                written: Some(written),
                source,
            }),
            Err(flow) => {
                // Decode into a buffer barfs inside `prepare_to_modify_buffer`
                // before GNU records `record_unwind_current_buffer`
                // (coding.c:8145-8150), so the destination stays current.
                // FileGap and encode still restore the caller.
                if !leave_destination_current_on_error && let Some(previous) = previous {
                    let _ = ctx.select_current_buffer(
                        previous,
                        neovm_edit::buffer::BufferRecording::Recorded,
                    );
                }
                Err(flow)
            }
        }
    }

    /// GNU's ASCII gap shortcut bypasses decode_coding's early first-change
    /// record. All other paths retain its suppressed/grouped-insert protocol.
    pub(super) fn select_production(
        &mut self,
        coding: RuntimeCodingSystem,
        ascii_file_gap: bool,
    ) -> Result<(), Flow> {
        let plain_gap = ascii_file_gap
            && self
                .ctx
                .coding_systems()
                .registered_coding(coding)
                .is_some_and(|view| view.post_read_conversion().is_none())
            && !self
                .ctx
                .forwarded_variable_value(intern("disable-ascii-optimization"))
                .unwrap_or_else(|| {
                    self.ctx
                        .visible_variable_value_or_nil(intern("disable-ascii-optimization"))
                })
                .is_truthy();
        let written = self.written.as_mut().expect("active sink");
        debug_assert!(matches!(written.production, ProductionUndo::Prepared));
        written.production = if plain_gap {
            debug_assert!(written.is_file_gap());
            ProductionUndo::OrdinaryFileGap
        } else {
            self.ctx
                .buffers_view_mut()
                .prepare_coding_insert_undo(written.buffer)
                .ok_or_else(deleted)?;
            let undo = RetainedLispValue::from(
                self.ctx
                    .buffers()
                    .get(written.buffer)
                    .ok_or_else(deleted)?
                    .get_undo_list(),
            );
            self.ctx
                .buffers_view_mut()
                .set_buffer_undo_list(written.buffer, Value::T)
                .ok_or_else(deleted)?;
            ProductionUndo::Decoder(undo)
        };
        Ok(())
    }

    pub(super) fn source(&self) -> Option<&LispString> {
        self.source.as_ref().map(|source| {
            source
                .as_ref()
                .as_lisp_string()
                .expect("retained prepared source")
        })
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
        let _ = self
            .ctx
            .select_current_buffer(target, neovm_edit::buffer::BufferRecording::Recorded);
        let result = inhibit_hooks(self.ctx, |ctx| {
            let _ =
                ctx.select_current_buffer(target, neovm_edit::buffer::BufferRecording::Recorded);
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
            let _ = self
                .ctx
                .select_current_buffer(previous, neovm_edit::buffer::BufferRecording::Recorded);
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
            let _ = self
                .ctx
                .select_current_buffer(previous, neovm_edit::buffer::BufferRecording::Recorded);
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

// Signed post-read deltas may shrink produced counts. Reject an absolute
// endpoint that cannot be represented instead of silently clamping it.
fn shifted_position(start: usize, delta: i64) -> Result<usize, Flow> {
    let delta = isize::try_from(delta).map_err(|_| invalid_endpoint())?;
    start.checked_add_signed(delta).ok_or_else(invalid_endpoint)
}

fn invalid_endpoint() -> Flow {
    signal(
        "error",
        vec![Value::string("Invalid decoded buffer endpoint")],
    )
}
