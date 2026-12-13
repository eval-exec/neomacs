use super::*;
use crate::emacs_core::eval::Context;
use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::intern::WellKnown;

/// Canonical production/unit descriptor; retain the original Core closure and metadata.
#[doc(hidden)]
pub static REVERSE_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::new(
    "reverse",
    NativeFn::ContextVec(|_ctx, args| builtin_reverse(args)),
    SubrArity::new(1, Some(1)),
));

/// Canonical production/unit descriptor; retain the original Core closure and metadata.
#[doc(hidden)]
pub static SUBRP_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::new(
    "subrp",
    NativeFn::ContextSlice(|_ctx, args| crate::emacs_core::builtins_extra::builtin_subrp(args)),
    SubrArity::new(1, Some(1)),
));

// ===========================================================================
// Misc
// ===========================================================================

/// Canonical production/unit descriptor. GNU fns.c Fidentity is 1..1 and
/// noninteractive; retain the existing ContextVec entry shape.
#[doc(hidden)]
pub static IDENTITY_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::new(
    "identity",
    NativeFn::ContextVec(identity_entry),
    SubrArity::new(1, Some(1)),
));

fn identity_entry(_ctx: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_identity(args)
}

/// The shared zero-argument, noninteractive standard syntax table descriptor.
/// Keep the original ContextVec closure and cached lower constructor unchanged.
#[doc(hidden)]
pub static STANDARD_SYNTAX_TABLE_SUBR: SubrSpec =
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "standard-syntax-table",
        NativeFn::ContextVec(|_ctx, args| {
            neovm_text::emacs_core::syntax::builtin_standard_syntax_table(args)
        }),
        SubrArity::new(0, Some(0)),
    ));

/// The original purpose getter, shared by production and unit registration.
/// GNU chartab.c Fchar_table_subtype validates the table and returns its purpose.
#[doc(hidden)]
pub static CHAR_TABLE_SUBTYPE_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::new(
    "char-table-subtype",
    NativeFn::ContextVec(|_ctx, args| { neovm_value::chartab::builtin_char_table_subtype(args) }),
    SubrArity::new(1, Some(1)),
));

#[doc(hidden)]
pub fn builtin_identity(args: Vec<Value>) -> EvalResult {
    expect_args("identity", &args, 1)?;
    Ok(args[0])
}

#[doc(hidden)]
pub fn builtin_prefix_numeric_value(args: Vec<Value>) -> EvalResult {
    expect_args("prefix-numeric-value", &args, 1)?;
    let numeric = neovm_value::prefix::prefix_numeric_value(&args[0]);
    Ok(Value::fixnum(numeric))
}

/// Parse a logged message line into its base text and repeat count: a bare
/// `"MSG"` -> (MSG, 1); a coalesced `"MSG [K times]"` -> (MSG, K). Mirrors GNU
/// `message_log_check_duplicate` (xdisp.c).
fn parse_logged_message_line(line: &[u8]) -> (&[u8], i64) {
    const SUFFIX: &[u8] = b" times]";
    if let Some(rest) = line.strip_suffix(SUFFIX)
        && let Some(open) = rest.iter().rposition(|&b| b == b'[')
    {
        let digits = &rest[open + 1..];
        if open >= 2
            && rest[open - 1] == b' '
            && !digits.is_empty()
            && digits.iter().all(u8::is_ascii_digit)
            && let Ok(k) = std::str::from_utf8(digits).unwrap_or("").parse::<i64>()
        {
            return (&rest[..open - 1], k);
        }
    }
    (line, 1)
}

/// GNU `message_log_check_duplicate` treats a later message as a progress
/// update when its first mismatch with the previous line occurs after `...`
/// in their shared prefix.  The rule is intentionally asymmetric: a longer
/// completion such as `"Indexing...done"` replaces `"Indexing..."`, while a
/// shorter or unrelated message is appended.
fn message_log_is_progress_update(previous: &[u8], next: &[u8]) -> bool {
    let mut seen_dots = false;
    for (index, &next_byte) in next.iter().enumerate() {
        if index >= 3 && previous.get(index - 3..index) == Some(b"...") {
            seen_dots = true;
        }
        if previous.get(index).copied() != Some(next_byte) {
            return seen_dots;
        }
    }
    false
}

/// GNU `message_dolog` coalescing: when MSG duplicates the last logged line of
/// the messages buffer (a bare `MSG` or `MSG [K times]`), return the coalesced
/// `MSG [N times]`.  When MSG completes a shared `...` progress prefix, return
/// MSG itself.  Either replacement includes the byte position of the previous
/// line's start so the caller can delete it before re-logging.  Otherwise
/// return `(MSG, old_full_end)` for a plain append.
fn message_log_coalesce(
    ctx: &super::eval::Context,
    buf_id: neovm_edit::buffer::BufferId,
    msg: &neovm_value::heap_types::LispString,
    old_full_end: neovm_edit::buffer::EmacsBytePos,
) -> (
    neovm_value::heap_types::LispString,
    neovm_edit::buffer::EmacsBytePos,
) {
    use neovm_edit::buffer::{EmacsByteLen, EmacsByteRange};
    let no_coalesce = (msg.clone(), old_full_end);
    let Some(buf) = ctx.edit.buffers.get(buf_id) else {
        return no_coalesce;
    };
    let bob = buf.full_emacs_byte_range().start();
    if old_full_end <= bob {
        return no_coalesce;
    }
    let msg_bytes = msg.as_bytes();
    let final_newline = old_full_end.saturating_sub_len(EmacsByteLen::new(1));
    if buf.buffer_substring_bytes_range(EmacsByteRange::new(final_newline, old_full_end)) != b"\n" {
        return no_coalesce;
    };
    let line_start = buf
        .prev_newline_emacs_byte(final_newline, bob)
        .map(|newline| newline.add_len(EmacsByteLen::new(1)))
        .unwrap_or(bob);
    let line = buf.buffer_substring_bytes_range(EmacsByteRange::new(line_start, final_newline));
    let (base, count) = parse_logged_message_line(&line);
    if base == msg_bytes {
        let mut new_bytes = msg_bytes.to_vec();
        new_bytes.extend_from_slice(format!(" [{} times]", count + 1).as_bytes());
        let new_text = if msg.is_multibyte() {
            neovm_value::heap_types::LispString::from_emacs_bytes(new_bytes)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(new_bytes)
        };
        return (new_text, line_start);
    }
    if message_log_is_progress_update(&line, msg_bytes) {
        return (msg.clone(), line_start);
    }
    no_coalesce
}

/// GNU `message_dolog`'s tail trim when `message-log-max` is an integer
/// (xdisp.c:12454-12459):
///
/// ```c
/// if (FIXNATP (Vmessage_log_max))
///   {
///     scan_newline (Z, Z_BYTE, BEG, BEG_BYTE,
///                   -XFIXNAT (Vmessage_log_max) - 1, false);
///     del_range_both (BEG, BEG_BYTE, PT, PT_BYTE, false);
///   }
/// ```
///
/// `find_newline` scanning backwards returns the position *after* the
/// COUNTth match (search.c:649-672), so the scan lands just past the
/// newline that ends the oldest line worth keeping, and the deletion drops
/// every older line.  When the log holds fewer than MAX+1 newlines the
/// scan hits BEG and nothing is deleted.  `FIXNATP` admits only
/// non-negative integers; `t` and other values never trim.  GNU relies on
/// `*Messages*` having no undo.  The `nlflag` body, including this trim,
/// binds `inhibit-modification-hooks` (xdisp.c:12407-12413) and calls
/// `del_range_both` with PREPARE false (xdisp.c:12458).  Both
/// `prepare_to_modify_buffer` and `signal_after_change` return immediately
/// under that binding (insdel.c:2167, insdel.c:2387).  The delete goes
/// through `delete_message_log_measured`, the `SkipBeforeChange::MessageLog`
/// owner the duplicate coalescing uses.
///
/// Returns the deleted range so the caller can shift a saved point the way
/// GNU's `oldpoint` marker does: a position inside the deleted prefix
/// clamps to BEG, a later one moves back by the deleted length.
fn trim_message_log(
    ctx: &mut super::eval::Context,
    buf_id: neovm_edit::buffer::BufferId,
    max_lines: usize,
) -> Option<(
    neovm_edit::buffer::EmacsBytePos,
    neovm_edit::buffer::EmacsByteLen,
)> {
    use neovm_edit::buffer::{EmacsByteLen, EmacsByteRange};
    let bob = ctx
        .edit
        .buffers
        .get(buf_id)?
        .full_emacs_byte_range()
        .start();
    let cut = {
        let buf = ctx.edit.buffers.get(buf_id)?;
        let mut cut = bob;
        let mut scan_from = buf.full_emacs_byte_range().end();
        let mut found: usize = 0;
        loop {
            let Some(newline) = buf.prev_newline_emacs_byte(scan_from, bob) else {
                cut = bob;
                break;
            };
            found += 1;
            cut = newline.add_len(EmacsByteLen::new(1));
            if found > max_lines {
                break;
            }
            // `prev_newline_emacs_byte` treats `from` as exclusive, so the
            // next search must resume at the newline just matched.
            scan_from = newline;
        }
        cut
    };
    if cut <= bob {
        return None;
    }
    if let Ok(edit) = neovm_edit::emacs_core::editfns::buffer_edit_range_for_byte_range_in_manager(
        &ctx.edit.buffers,
        buf_id,
        EmacsByteRange::new(bob, cut),
    ) {
        ctx.edit
            .buffers
            .delete_message_log_measured(buf_id, edit)?;
    }
    Some((bob, cut.saturating_offset_from(bob)))
}

/// Log a message to the *Messages* buffer, matching GNU Emacs message_dolog
/// in xdisp.c.  Creates the buffer if it doesn't exist.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MessageLogTermination {
    Fragment,
    Line,
    FlushPendingFragment,
}

fn message_dolog(
    ctx: &mut super::eval::Context,
    msg: &neovm_value::heap_types::LispString,
    termination: MessageLogTermination,
) {
    // GNU reads the DEFVAR_LISP `message-log-max` and `messages-buffer-name`;
    // `message` runs on ordinary command output, so the by-name spellings
    // re-interned both at every message.
    static MESSAGE_LOG_MAX: WellKnown = WellKnown::MessageLogMax;
    static MESSAGES_BUFFER_NAME: WellKnown = WellKnown::MessagesBufferName;
    // GNU: check message-log-max; if nil, don't log
    let log_max = ctx.visible_variable_value_or_nil_by_id(MESSAGE_LOG_MAX.id());
    if log_max.is_nil() {
        return;
    }

    // GNU's `message3` passes the message to `message_dolog` as raw bytes
    // (`SSDATA`), so the *Messages* log never carries the echo-area text
    // properties (e.g. the `help-key-binding` face substitute-command-keys
    // adds). Strip them by rebuilding the string from its bytes.
    let plain = if msg.is_multibyte() {
        neovm_value::heap_types::LispString::from_emacs_bytes(msg.as_bytes().to_vec())
    } else {
        neovm_value::heap_types::LispString::from_unibyte(msg.as_bytes().to_vec())
    };
    let msg = &plain;

    // GNU xdisp.c defaults `messages-buffer-name` to "*Messages*" and lets
    // Lisp rebind it to redirect message logging.
    let messages_name = ctx
        .visible_variable_value_or_nil_by_id(MESSAGES_BUFFER_NAME.id())
        .as_str_owned()
        .unwrap_or_else(|| "*Messages*".to_string());
    let buf_id = if let Some(id) = ctx.edit.buffers.find_buffer_by_name(&messages_name) {
        id
    } else {
        ctx.edit.buffers.create_buffer(&messages_name)
    };

    // Insert the message text at the end, followed by newline.
    // Save and restore current buffer like GNU does.
    let old_buf = ctx.edit.buffers.current_buffer().map(|b| b.id());
    let _ = ctx.set_current_buffer_unrecorded(buf_id);
    let Some((old_pt_byte, old_accessible, mut old_full_end, point_at_end, zv_at_end)) =
        ctx.edit.buffers.get(buf_id).map(|buf| {
            let old_pt_byte = buf.point_emacs_byte_pos();
            let old_accessible = buf.accessible_region_snapshot();
            let old_full_end = buf.full_emacs_byte_range().end();
            let point_at_end = old_pt_byte == old_full_end;
            let zv_at_end = old_accessible.end_emacs_byte() == old_full_end;
            (
                old_pt_byte,
                old_accessible,
                old_full_end,
                point_at_end,
                zv_at_end,
            )
        })
    else {
        if let Some(old) = old_buf {
            ctx.restore_current_buffer_if_live(old);
        }
        return;
    };
    // Logging is a continuation of `message`, which already decided the
    // *Messages* buffer. Each storage edit seals that skip inside the buffer
    // module. The permit is not handed back.
    if let Some(full_range) = ctx.edit.buffers.full_buffer_emacs_byte_range(buf_id) {
        let _ = ctx
            .edit
            .buffers
            .restore_buffer_emacs_byte_restriction(buf_id, full_range);
    }

    // GNU `log_message` calls `message_log_maybe_newline` before logging a
    // complete message.  Echo-area printer output deliberately leaves a
    // fragment open, so the next ordinary message first terminates it.
    let mut completed_pending_fragment = false;
    if termination != MessageLogTermination::Fragment {
        // GNU `message_log_maybe_newline`: only a preceding *fragment* (echo-area
        // printer output logged without a newline) owes a terminator. GNU keeps
        // that as the `message_log_need_newline` flag rather than inspecting the
        // buffer, so text placed in `*Messages*' by other means never gets one
        // (verified on GNU 31.0.90: "keep" + `(message "hello")' logs
        // "keephello\n").
        let needs_newline = ctx.message_log_need_newline();
        if needs_newline {
            let _ = ctx
                .edit
                .buffers
                .goto_buffer_emacs_byte_pos(buf_id, old_full_end);
            let _ = ctx.edit.buffers.insert_message_log_text(buf_id, "\n");
            old_full_end = ctx
                .edit
                .buffers
                .get(buf_id)
                .map(|buffer| buffer.full_emacs_byte_range().end())
                .unwrap_or(old_full_end);
            completed_pending_fragment = true;
        }
    }

    // GNU `message_dolog` collapses consecutive identical messages into
    // "MSG [N times]" instead of logging a new line each time.
    let (log_text, delete_from) = match termination {
        MessageLogTermination::Fragment => (msg.clone(), old_full_end),
        MessageLogTermination::Line => message_log_coalesce(ctx, buf_id, msg, old_full_end),
        MessageLogTermination::FlushPendingFragment => (
            neovm_value::heap_types::LispString::from_unibyte(Vec::new()),
            old_full_end,
        ),
    };
    if termination != MessageLogTermination::FlushPendingFragment
        && ctx
            .edit
            .buffers
            .goto_buffer_emacs_byte_pos(buf_id, delete_from)
            .is_some()
    {
        if delete_from.get() < old_full_end.get() {
            let del_range = neovm_edit::buffer::EmacsByteRange::new(delete_from, old_full_end);
            if let Ok(edit) =
                neovm_edit::emacs_core::editfns::buffer_edit_range_for_byte_range_in_manager(
                    &ctx.edit.buffers,
                    buf_id,
                    del_range,
                )
            {
                let _ = ctx.edit.buffers.delete_message_log_measured(buf_id, edit);
            }
        }
        // Issue #131: `*Messages*` content must stay byte-faithful. Always go
        // through the LispString insert path, which performs GNU's
        // `insert_from_string` byte-level multibyte conversion (raw eight-bit
        // bytes preserved as raw-byte chars) instead of a lossy Rust-String
        // round-trip that would corrupt them.
        let _ = ctx.edit.buffers.insert_message_log_lisp(buf_id, &log_text);
        if termination == MessageLogTermination::Line {
            let _ = ctx.edit.buffers.insert_message_log_text(buf_id, "\n");
        }
    }

    // GNU trims only when it just completed a line (`nlflag`).  A fragment
    // leaves its line open, and a pending-fragment flush that found nothing
    // to terminate does not enter `message_dolog` in GNU at all.
    let trim = if termination == MessageLogTermination::Line || completed_pending_fragment {
        log_max
            .as_fixnum()
            .filter(|max| *max >= 0)
            .and_then(|max| trim_message_log(ctx, buf_id, max as usize))
    } else {
        None
    };

    if let Some(new_full_end) = ctx
        .edit
        .buffers
        .get(buf_id)
        .map(|buf| buf.full_emacs_byte_range().end())
    {
        if zv_at_end {
            let _ = ctx
                .edit
                .buffers
                .restore_buffer_accessible_region_with_current_full_end(buf_id, old_accessible);
        } else {
            let _ = ctx
                .edit
                .buffers
                .restore_buffer_accessible_region(buf_id, old_accessible);
        }
        let restored_point = if point_at_end {
            new_full_end
        } else if let Some((deleted_from, deleted_len)) = trim {
            // GNU restores point from the `oldpoint` marker (xdisp.c:12344),
            // whose position clamps into a deletion: a point inside the
            // trimmed prefix lands at BEG, a later one moves back by the
            // deleted length.
            if old_pt_byte < deleted_from.add_len(deleted_len) {
                deleted_from
            } else {
                old_pt_byte.saturating_sub_len(deleted_len)
            }
        } else {
            old_pt_byte
        };
        let _ = ctx
            .edit
            .buffers
            .goto_buffer_emacs_byte_pos(buf_id, restored_point);
    }
    if let Some(old) = old_buf {
        ctx.restore_current_buffer_if_live(old);
    }
    ctx.set_message_log_need_newline(termination == MessageLogTermination::Fragment);
}

impl super::eval::Context {
    /// Append printer output as one Lisp-visible diagnostic line.
    ///
    /// This is the Rust-side equivalent of GNU Emacs `add_to_log`. The value
    /// is a `LispPrinted`, so a Lisp-visible log line can only come from the
    /// printer's own sink; there is no `&str` overload that a hoisted
    /// `String` could reach.
    pub fn add_to_log_printed(&mut self, printed: crate::emacs_core::print::LispPrinted) {
        self.add_to_log_lisp_string(&neovm_value::heap_types::LispString::from_utf8(
            &printed.into_lisp_text(),
        ));
    }

    /// Append an already-formatted Lisp string as one diagnostic line to the
    /// configured messages buffer without changing the echo area.
    ///
    /// GNU `add_to_log` hands its `Fformat_message` result straight to
    /// `message_dolog`, which takes multibyte text; this entry preserves that
    /// for callers that already hold the Lisp string (a printed error datum
    /// can carry raw bytes a `&str` conversion would drop).
    pub fn add_to_log_lisp_string(&mut self, message: &neovm_value::heap_types::LispString) {
        message_dolog(self, message, MessageLogTermination::Line);
    }

    /// Append printer output to `*Messages*` without terminating its line.
    /// GNU's `printchar`/`strout` use exactly this form when `standard-output`
    /// is the interactive echo area.
    #[doc(hidden)]
    pub fn append_to_log_fragment(&mut self, message: &neovm_value::heap_types::LispString) {
        message_dolog(self, message, MessageLogTermination::Fragment);
    }

    /// GNU `message_log_maybe_newline` (xdisp.c:12288-12293): terminate a
    /// line left open by echo-area printer output.  A no-op when the
    /// `message_log_need_newline` flag is clear, exactly like GNU's guard.
    #[doc(hidden)]
    pub fn message_log_maybe_newline(&mut self) {
        message_dolog(
            self,
            &neovm_value::heap_types::LispString::from_unibyte(Vec::new()),
            MessageLogTermination::FlushPendingFragment,
        );
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EchoMessageSetResult {
    /// `message3' logged the text, but `inhibit-message' prevented every
    /// echo-area side effect.  The current message must remain untouched.
    Inhibited,
    EchoArea(neovm_value::heap_types::LispString),
    /// `set-message-function' accepted responsibility for presenting the
    /// message outside GNU's echo-area buffer.
    LispHandled,
}

fn message_echo_result(
    ctx: &mut super::eval::Context,
    msg: &neovm_value::heap_types::LispString,
) -> Result<EchoMessageSetResult, neovm_value::error::Flow> {
    if ctx
        .visible_variable_value_or_nil("inhibit-message")
        .is_truthy()
    {
        return Ok(EchoMessageSetResult::Inhibited);
    }

    let set_message_function = ctx.visible_variable_value_or_nil("set-message-function");
    if set_message_function.is_nil()
        || ctx.gc_inhibit_depth > 0
        || builtin_functionp_1(ctx, set_message_function)?.is_nil()
    {
        return Ok(EchoMessageSetResult::EchoArea(msg.clone()));
    }

    // GNU xdisp.c:13567-13569 `set_message` binds `inhibit-quit` and calls
    // `set-message-function` through `dsafe_call1`: redisplay and quit are
    // inhibited, signals are muted to `nil`, and non-local exits (including
    // `top-level` after a nested redisplay) propagate.
    let result = ctx.dsafe_call(
        true,
        set_message_function,
        vec![Value::heap_string(msg.clone())],
    )?;
    if result.is_nil() {
        return Ok(EchoMessageSetResult::EchoArea(msg.clone()));
    }
    if let Some(string) = ctx.lisp_string(result) {
        return Ok(EchoMessageSetResult::EchoArea(string.clone()));
    }
    Ok(EchoMessageSetResult::LispHandled)
}

/// Whether `message_to_stderr` ends with a newline (GNU src/xdisp.c:12579-12602).
///
/// GNU writes the message text only when it is a string, and then emits the
/// trailing newline `if (STRINGP (m) || !cursor_in_echo_area)`.  The comment
/// above the function states the consequence plainly: "Log the message M to
/// stderr.  Log an empty line if M is not a string."  So `(message nil)` in
/// batch is not silent -- it prints a bare newline unless the cursor is in the
/// echo area, and that is what makes each keystroke of a keyboard macro visible
/// on stderr, since the command loop clears the echo area per iteration.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn stderr_message_ends_with_newline(
    message_is_string: bool,
    cursor_in_echo_area: bool,
) -> bool {
    message_is_string || !cursor_in_echo_area
}

/// GNU `message_to_stderr` (`src/xdisp.c:12591-12614`): emit a batch message
/// (or empty line when `msg` is `None` and `cursor-in-echo-area` is nil) to
/// stderr, prepending `\n` and clearing `noninteractive_need_newline` when
/// earlier noninteractive stdout printing set it (`src/print.c:335,408`).
fn write_message_to_stderr(
    ctx: &mut super::eval::Context,
    msg: Option<&neovm_value::heap_types::LispString>,
) {
    use std::io::Write;
    let cursor_in_echo_area = ctx
        .visible_variable_value_or_nil("cursor-in-echo-area")
        .is_truthy();
    let mut err = std::io::stderr();
    let mut wrote = false;
    if ctx.noninteractive_need_newline() {
        ctx.set_noninteractive_need_newline(false);
        let _ = err.write_all(b"\n");
        wrote = true;
    }
    if let Some(lisp_msg) = msg {
        let text = neovm_value::emacs_char::to_utf8_lossy(lisp_msg.as_bytes());
        let _ = err.write_all(text.as_bytes());
        wrote = true;
    }
    if stderr_message_ends_with_newline(msg.is_some(), cursor_in_echo_area) {
        let _ = err.write_all(b"\n");
        wrote = true;
    }
    if wrote {
        let _ = err.flush();
    }
}

/// GNU `message3_nolog` (`src/xdisp.c:12622`): display a literal message in
/// the echo area (or stderr in noninteractive mode) without formatting `%`
/// directives and without logging to `*Messages*`.
///
/// Used both by `builtin_message` after logging and by `restore_message`
/// paths such as `do-auto-save` (`src/fileio.c:6503` -> `src/xdisp.c:13482`).
#[doc(hidden)]
pub fn display_message_nolog(
    ctx: &mut super::eval::Context,
    msg: Value,
) -> Result<(), neovm_value::error::Flow> {
    let root_scope = ctx.save_vm_roots();
    ctx.push_vm_frame_root(msg);
    let result = (|| {
        let lisp_msg = match ctx.lisp_string(msg) {
            Some(string) => string.clone(),
            None => neovm_value::heap_types::LispString::from_emacs_bytes(Vec::new()),
        };

        // GNU xdisp.c `message3_frame_nolog`: when the selected frame is the
        // initial frame (FRAME_INITIAL_P, i.e. batch / noninteractive), the
        // message is *only* sent to stderr via `message_to_stderr`.
        // `set_message` is NOT called (so `set-message-function` never runs), the
        // echo-area buffer stays empty, and `current-message` (which reads that
        // buffer) returns nil.  Only the interactive branch
        // (INTERACTIVE && glyphs_initialized_p) populates the echo area.
        if ctx.noninteractive() {
            // GNU `message3`: `if (! inhibit_message) message3_nolog (m);` — an
            // inhibited message is logged to *Messages* only, never printed.
            let inhibit_message = ctx
                .visible_variable_value_or_nil("inhibit-message")
                .is_truthy();
            if !inhibit_message {
                write_message_to_stderr(ctx, Some(&lisp_msg));
            }
            return Ok(());
        }

        // Interactive display path (GNU `set_message`): consult
        // `set-message-function`, then materialize the echo-area buffers and
        // store the message so `current-message` can read it back.
        let displayed_message = message_echo_result(ctx, &lisp_msg)?;
        match &displayed_message {
            EchoMessageSetResult::EchoArea(displayed) => {
                ctx.ensure_echo_area_buffers();
                ctx.set_current_message(Some(displayed.clone()));
                // GNU `message3_nolog` (`src/xdisp.c:12681, 12683`) calls
                // `do_pending_window_change (false)` around echo-area display.
                ctx.do_pending_window_change(false);
                ctx.gnu_display_message_geometry_flow()?;
            }
            EchoMessageSetResult::LispHandled => ctx.discard_current_message_without_clear_hook(),
            EchoMessageSetResult::Inhibited => {}
        }
        Ok(())
    })();
    ctx.restore_vm_roots(root_scope);
    result
}

#[doc(hidden)]
pub fn builtin_message(ctx: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_min_args("message", &args, 1)?;
    ctx.note_output_effect();
    // GNU Emacs: nil or empty string clears the echo area and returns as-is.
    // GNU routes both through `message1 (0)' -> `message3 (Qnil)', which logs
    // and then, unless `inhibit-message', reaches `message_to_stderr (Qnil)' in
    // batch -- so the clear is not silent there.
    if args[0].is_nil() {
        clear_echo_area_and_report_to_stderr(ctx)?;
        return Ok(Value::NIL);
    }
    if args[0].is_string()
        && args[0]
            .as_lisp_string()
            .expect("string")
            .as_bytes()
            .is_empty()
    {
        clear_echo_area_and_report_to_stderr(ctx)?;
        return Ok(args[0]);
    }
    // GNU Emacs's `message` ALWAYS calls `format-message` on the args,
    // even for a single string argument.  This converts %% -> % and
    // applies text-quoting (curly quotes).
    let formatted = super::strings::builtin_format_message(ctx, args)?;
    // GNU Fmessage returns the formatted Lisp object after display/logging
    // side effects. Keep that object rooted while those side effects allocate.
    let root_scope = ctx.save_vm_roots();
    ctx.push_vm_frame_root(formatted);
    let msg = match ctx.lisp_string(formatted) {
        Some(string) => string.clone(),
        None => neovm_value::heap_types::LispString::from_emacs_bytes(Vec::new()),
    };
    let side_effects = (|| {
        // GNU xdisp.c `message3` logs to *Messages* (`log_message`) FIRST and
        // unconditionally (independent of `inhibit-message`).
        message_dolog(ctx, &msg, MessageLogTermination::Line);
        // The tracing line is Neomacs-only; a %S message can be arbitrarily
        // large, so log the bounded diagnostic, not the full text.
        tracing::info!(msg = %crate::emacs_core::print::diagnostic_repr(&formatted));
        display_message_nolog(ctx, formatted)
    })();
    ctx.restore_vm_roots(root_scope);
    side_effects?;
    Ok(formatted)
}

/// GNU `message3 (Qnil)` for the echo-area-clearing case: log, then unless
/// `inhibit-message' reach `message3_nolog' -- which in batch is
/// `message_to_stderr', printing the empty line described above.
fn clear_echo_area_and_report_to_stderr(ctx: &mut super::eval::Context) -> EvalResult {
    // GNU `message1 (0)` reaches `log_message (Qnil)`, which does not log a
    // new message but does terminate printer output left as a partial line.
    message_dolog(
        ctx,
        &neovm_value::heap_types::LispString::from_unibyte(Vec::new()),
        MessageLogTermination::FlushPendingFragment,
    );
    let cleared = ctx.clear_echo_area_message()?;
    if !ctx.noninteractive() {
        if cleared == super::eval::EchoMessageClearResult::ClearEchoArea {
            ctx.do_pending_window_change(false);
            ctx.gnu_display_message_geometry_flow()?;
        }
        return Ok(Value::NIL);
    }
    if ctx
        .visible_variable_value_or_nil("inhibit-message")
        .is_truthy()
    {
        return Ok(Value::NIL);
    }
    write_message_to_stderr(ctx, None);
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_message_box(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("message-box", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    // GNU Emacs: always calls format-message, even for single-arg.
    let formatted = super::strings::builtin_format_message(ctx, &args)?;
    if let Some(ls) = ctx.lisp_string(formatted) {
        tracing::info!(msg = %crate::emacs_core::print::diagnostic_repr(&formatted));
    }
    Ok(formatted)
}

#[doc(hidden)]
pub fn builtin_message_or_box(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_min_args("message-or-box", &args, 1)?;
    if args[0].is_nil() {
        return Ok(Value::NIL);
    }
    // GNU Emacs: always calls format-message, even for single-arg.
    let formatted = super::strings::builtin_format_message(ctx, &args)?;
    if let Some(ls) = ctx.lisp_string(formatted) {
        tracing::info!(msg = %crate::emacs_core::print::diagnostic_repr(&formatted));
    }
    Ok(formatted)
}

#[doc(hidden)]
pub fn builtin_current_message(ctx: &mut super::eval::Context, args: &[Value]) -> EvalResult {
    expect_args("current-message", &args, 0)?;
    Ok(ctx.current_message_value().unwrap_or(Value::NIL))
}

#[doc(hidden)]
pub fn builtin_daemonp(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("daemonp", &args, 0)?;
    Ok(ctx.daemon.as_ref().map_or(Value::NIL, |daemon| {
        daemon
            .name
            .as_ref()
            .map_or(Value::T, |name| Value::string(name.clone()))
    }))
}

#[doc(hidden)]
pub fn builtin_daemon_initialized(ctx: &mut super::eval::Context, args: Vec<Value>) -> EvalResult {
    expect_args("daemon-initialized", &args, 0)?;
    let error = |message: &str| signal("error", vec![Value::string(message)]);
    let after_init = ctx
        .builtin_var_value_by_name("after-init-time")
        .is_some_and(|value| value.is_truthy());
    let daemon = ctx
        .daemon
        .as_mut()
        .ok_or_else(|| error("This function can only be called if emacs is run as a daemon"))?;
    if daemon.initialized {
        return Err(error("The daemon has already been initialized"));
    }
    if !after_init {
        return Err(error(
            "This function can only be called after loading the init files",
        ));
    }
    daemon.initialized = true;
    if let Some(mut notify) = daemon.notify.take() {
        notify().map_err(|message| error(&message))?;
    }
    Ok(Value::T)
}

#[doc(hidden)]
pub fn builtin_documentation_stringp(args: Vec<Value>) -> EvalResult {
    expect_args("documentation-stringp", &args, 1)?;
    let is_compiled_ref = match args[0].kind() {
        ValueKind::Cons => {
            let pair_car = args[0].cons_car();
            let pair_cdr = args[0].cons_cdr();
            pair_car.is_string() && pair_cdr.as_int().is_some()
        }
        _ => false,
    };
    Ok(Value::bool_val(
        (args[0].is_string() || args[0].is_fixnum()) || is_compiled_ref,
    ))
}

#[doc(hidden)]
pub fn builtin_flush_standard_output(args: Vec<Value>) -> EvalResult {
    expect_args("flush-standard-output", &args, 0)?;
    Ok(Value::NIL)
}

#[doc(hidden)]
pub fn builtin_force_mode_line_update(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_max_args("force-mode-line-update", &args, 1)?;
    let target = if args.first().is_some_and(|value| value.is_truthy()) {
        // GNU buffer.c:1538-1541 sets `prevent_redisplay_optimizations_p` on
        // current_buffer in this branch too, so the matrix-reuse predicate
        // refuses even though only the mode lines were named.  The body
        // revision stays untouched: this is chrome-only work.
        if let Some(buffer) = ctx.buffer_manager().current_buffer_id() {
            ctx.gnu_mark_buffer_prevent_redisplay_optimizations(buffer);
        }
        super::eval::ModeLineUpdateTarget::AllBuffers
    } else {
        let current_buffer = ctx
            .buffer_manager()
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        // GNU buffer.c:1542-1545 marks the displayed buffer when it has a
        // window; an undisplayed buffer has no retained matrix to refuse, so
        // recording the witness unconditionally is equivalent.
        ctx.gnu_mark_buffer_prevent_redisplay_optimizations(current_buffer);
        // GNU gates this on `buffer_window_count (current_buffer)', and its
        // initial frame always exists: in `--batch' the current `*scratch*'
        // is displayed in `#<window 1 on *scratch*>' (GNU 31.0.90). Neomacs
        // synthesizes that frame lazily, so resolve it before counting. The
        // lifecycle boot closure owns frame synthesis (eval never names the
        // display module); it is the same in-state ensure, with only the
        // startup diagnostic suppressed. The eval unit runtime's seed slot
        // is an exact premise-asserting no-op (that runtime holds no frame
        // record), so the count below stays zero there and GNU's no-window
        // branch follows (buffer.c:1540-1545).
        crate::emacs_core::eval::lifecycle::seed_batch_startup_frame(ctx);
        super::eval::ModeLineUpdateTarget::CurrentBuffer(current_buffer)
    };
    ctx.request_mode_line_update(target);
    Ok(args.first().cloned().unwrap_or(Value::NIL))
}

#[doc(hidden)]
pub fn builtin_get_internal_run_time(
    ctx: &mut super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("get-internal-run-time", &args, 0)?;

    let output = super::misc_eval::lisp_time_output_from_context(ctx)?;
    match process_run_time()? {
        Some((secs, nanos)) => {
            #[cfg(windows)]
            let output = neovm_value::time_core::LispTimeOutput::LegacyList;

            match output {
                neovm_value::time_core::LispTimeOutput::LegacyList => {
                    Ok(neovm_value::time_core::make_lisp_time(secs, nanos, output))
                }
                neovm_value::time_core::LispTimeOutput::TicksHz => {
                    let ticks = secs * 1_000_000 + nanos / 1_000;
                    Ok(Value::cons(Value::fixnum(ticks), Value::fixnum(1_000_000)))
                }
            }
        }
        None => Ok(neovm_value::time_core::current_time_value(output)),
    }
}

#[cfg(unix)]
fn process_run_time() -> Result<Option<(i64, i64)>, neovm_value::error::Flow> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the output struct when it succeeds.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } != 0 {
        return Err(neovm_value::error::signal("error", Vec::new()));
    }
    // SAFETY: the successful getrusage call initialized the struct.
    let usage = unsafe { usage.assume_init() };
    let secs = i64::from(usage.ru_utime.tv_sec) + i64::from(usage.ru_stime.tv_sec);
    let usecs = i64::from(usage.ru_utime.tv_usec) + i64::from(usage.ru_stime.tv_usec);
    let carry = usecs / 1_000_000;
    let usecs = usecs % 1_000_000;
    Ok(Some((secs + carry, usecs * 1_000)))
}

#[cfg(windows)]
fn process_run_time() -> Result<Option<(i64, i64)>, neovm_value::error::Flow> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // SAFETY: all output pointers refer to initialized writable FILETIME values.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Ok(None);
    }

    let filetime_ticks =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // FILETIME counts 100 ns intervals. GNU's w32 ltime preserves that
    // precision in the picosecond field of its four-element timestamp.
    let total_100ns = filetime_ticks(kernel).saturating_add(filetime_ticks(user));
    let Some(secs) = i64::try_from(total_100ns / 10_000_000).ok() else {
        return Ok(None);
    };
    let Some(nanos) = i64::try_from(total_100ns % 10_000_000).ok() else {
        return Ok(None);
    };
    Ok(Some((secs, nanos * 100)))
}

#[cfg(not(any(unix, windows)))]
fn process_run_time() -> Result<Option<(i64, i64)>, neovm_value::error::Flow> {
    Ok(None)
}

#[doc(hidden)]
pub fn builtin_invocation_directory(
    ctx: &mut super::super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("invocation-directory", &args, 0)?;
    let value = ctx.eval_symbol_by_id(neovm_value::intern::intern("invocation-directory"))?;
    builtin_copy_sequence(vec![value])
}

#[doc(hidden)]
pub fn builtin_invocation_name(
    ctx: &mut super::super::eval::Context,
    args: Vec<Value>,
) -> EvalResult {
    expect_args("invocation-name", &args, 0)?;
    let value = ctx.eval_symbol_by_id(neovm_value::intern::intern("invocation-name"))?;
    builtin_copy_sequence(vec![value])
}

#[doc(hidden)]
pub fn builtin_secure_hash_algorithms(args: Vec<Value>) -> EvalResult {
    expect_args("secure-hash-algorithms", &args, 0)?;
    Ok(Value::list(vec![
        Value::symbol("md5"),
        Value::symbol("sha1"),
        Value::symbol("sha224"),
        Value::symbol("sha256"),
        Value::symbol("sha384"),
        Value::symbol("sha512"),
        Value::symbol("sha3-224"),
        Value::symbol("sha3-256"),
        Value::symbol("sha3-384"),
        Value::symbol("sha3-512"),
    ]))
}

#[doc(hidden)]
pub fn builtin_symbol_name_1(eval: &mut super::eval::Context, symbol: Value) -> EvalResult {
    builtin_symbol_name_value(symbol, eval.symbols_with_pos_enabled)
}

/// GNU `SYMBOL_NAME (arg)`: a symbol's name as the STRING OBJECT it was interned
/// from, carrying that string's text properties. `None` for a non-symbol.
///
/// `format`'s `%s` needs exactly this, and needs it to be the same object
/// `symbol-name` returns -- printing the name afresh would drop the properties a
/// symbol interned from buffer text carries.
pub(crate) fn symbol_name_string_for_format(value: Value) -> Option<Value> {
    // Plain symbols only: a symbol-with-position keeps `format`'s existing
    // printed representation, as it does in GNU when symbols-with-pos are not
    // enabled. NOT via builtin_symbol_name_value: do_format probes EVERY
    // argument through here, and constructing (then discarding) that
    // function's wrong-type-argument signal — which interns `symbolp` — for
    // every fixnum argument was a measured per-format cost.
    let id = super::symbols::symbol_id_checked(&value, false)?;
    Some(neovm_value::intern::materialize_symbol_name_value(id))
}

pub(crate) fn builtin_symbol_name_value(
    symbol: Value,
    symbols_with_pos_enabled: bool,
) -> EvalResult {
    // GNU backtrace--locals exposes the actual noncanonical Qunbound.
    // The general internal-symbol guard rejects it, but Lisp can ask for
    // the exposed symbol's name just as it can for any other symbol.
    if symbol.is_unbound() {
        return Ok(neovm_value::intern::materialize_symbol_name_value(
            neovm_value::intern::UNBOUND_SYM_ID,
        ));
    }
    match super::symbols::symbol_id_checked(&symbol, symbols_with_pos_enabled) {
        Some(id) => Ok(neovm_value::intern::materialize_symbol_name_value(id)),
        None => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), symbol],
        )),
    }
}

#[doc(hidden)]
pub fn builtin_make_symbol_1(_eval: &mut super::eval::Context, arg: Value) -> EvalResult {
    make_symbol_value(arg)
}

fn make_symbol_value(arg: Value) -> EvalResult {
    expect_lisp_string(&arg)?;
    Ok(Value::from_sym_id(
        neovm_value::intern::make_collectable_uninterned_symbol_with_name_value(arg),
    ))
}
