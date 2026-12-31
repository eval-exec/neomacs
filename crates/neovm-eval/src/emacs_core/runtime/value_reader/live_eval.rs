//! Live evaluator host for parse-boundary user-defined `#s(hash-table ...)`
//! literal population (`src/lread.c`).
//!
//! GNU Emacs populates `#s(hash-table ...)` literals via `Fputhash` immediately
//! when each literal finishes parsing, while the enclosing reader state is
//! GC-rooted and live stream cursors reflect the exact parse position. That
//! guarantees:
//!
//! 1. Side effects of an earlier literal's hash/comparison callbacks (such as
//!    calling `define-hash-table-test`, mutating `obarray`, or reading from
//!    `standard-input`/buffer/marker streams) take effect before subsequent
//!    tokens in the same form are parsed.
//! 2. Evaluator-less standalone readers (`ReaderEnvironment::Variables`) keep
//!    their direct construction path without thread-local side channels.
//!
//! State belongs exclusively to the calling mutator (`!Send`, `!Sync`).

use super::callable::RootScope;
use super::{
    BoundaryPosition, BufferReadcharOffsetOrigin, CharacterReadRange, LispReadSource,
    LispReaderRange, LiveBufferSource, ReadError, ReadErrorKind, ReadLabels, ReadSymbolShorthands,
    Reader, ReaderEnvironment, ReaderObarrayBinding, ReaderShorthands, ReaderSource,
    ReaderSourceSemantics, SavedDocBlocks, SymbolPositionMode,
};
use crate::emacs_core::doc::DocBytePosition;
use crate::emacs_core::eval::{Context, LoadReadCursorSource, push_scratch_gc_root};
use neovm_edit::buffer::{Buffer, BufferId, CharPos0, EmacsBytePos, EmacsByteRange};
use neovm_value::error::{Flow, LispCondition, signal};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;

/// How a live evaluator-backed read resolves `read-symbol-shorthands`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum LiveShorthands<'a> {
    /// Query `read-symbol-shorthands` live from `Context` at each symbol token
    /// (matching GNU `lread.c`), so callbacks that mutate it take effect for
    /// subsequent tokens in the same form.
    Live,
    /// Fixed file-local snapshot captured at `load` start (`None` = unbound).
    FileSnapshot(Option<&'a ReadSymbolShorthands>),
}

impl<'a> LiveShorthands<'a> {
    fn into_reader_shorthands(self, host: &'a LiveEvalHost<'a>) -> ReaderShorthands<'a> {
        match self {
            Self::Live => ReaderShorthands::LiveEval(host),
            Self::FileSnapshot(snapshot) => snapshot.into(),
        }
    }
}

/// How a live evaluator-backed read synchronizes its byte offset with an
/// external Lisp-visible stream before and after invoking user hash-table
/// callbacks.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum LiveStreamSync {
    /// String / `eval_str` / worker source with no shared Lisp-visible cursor.
    None,
    /// Shared `Context::load_read_cursors` top entry (`.el` load, `.elc` load,
    /// `eval-buffer`, `eval-region`, `(read)` on `standard-input`).
    ActiveLoadCursor,
    /// Live buffer stream (`(read buf)`): synchronizes buffer point and
    /// accessible limit across callbacks.
    BufferPoint(BufferId),
    /// Live marker stream (`(read marker)`): synchronizes marker position,
    /// current attached buffer (supporting cross-buffer `set-marker` hops),
    /// and accessible limit across callbacks.
    Marker { marker: Value },
}

/// Failure from a live evaluator-backed read, keeping Lisp callback signals
/// distinct from syntax/reader errors.
#[derive(Debug)]
#[doc(hidden)]
pub enum LiveReadError {
    /// Syntax or reader error (e.g. `invalid-read-syntax`, `end-of-file`,
    /// `obarrayp`).
    Read(ReadError),
    /// Lisp the reader ran mid-form (a user hash-table test, or
    /// `char-from-name`) signalled or threw.
    ///
    /// `resumable_pos` is `Some(pos)` only when the call ran just after a
    /// complete top-level datum (`BoundaryPosition::AfterDatum` with no open
    /// delimiter), so a multi-form batch caller (`eval_str_each`) can record
    /// the error in that form's slot and continue with the next form.  It is
    /// `None` inside an unclosed compound delimiter or inside a token, such as
    /// a `\N{NAME}` in a string, where the text after the call is not code.
    CallbackFlow {
        flow: Flow,
        resumable_pos: Option<usize>,
    },
}

/// Post-callback cursor update returned to `Reader` when a live stream may
/// have been repositioned, resized, or detached by a user hash-table callback.
#[derive(Clone, Copy, Debug)]
pub(super) enum LiveCursorUpdate {
    /// Shared `Context::load_read_cursors` top entry repositioned by callback.
    ActiveLoadCursor { pos: usize },
    /// Live buffer stream (`(read buf)`) refreshed from buffer point and
    /// accessible limit.
    ///
    /// GNU `source_buffer_get` captures `src->multibyte` at initialization and
    /// retains that decoding mode even if a callback calls
    /// `set-buffer-multibyte`, so `source_semantics` is intentionally left
    /// unchanged.
    BufferPoint { pos: usize, limit: usize },
    /// Live buffer stream whose buffer was killed during a callback.
    KilledBuffer { pos: usize },
    /// Live marker stream (`(read marker)`) refreshed from its attached buffer.
    ///
    /// GNU `source_marker_get` keeps the marker stream's initial encoding
    /// across buffer hops, so `source_semantics` is intentionally untouched.
    /// `pos` is kept unclamped relative to `limit` so a marker moved past a
    /// narrowed buffer's `point-max` stays where the callback placed it when
    /// no further characters are read.
    MarkerAttached {
        buffer_id: BufferId,
        pos: usize,
        limit: usize,
    },
    /// Live marker stream whose marker was detached (or whose target buffer
    /// was killed) during a callback.
    DetachedMarker,
}

#[derive(Debug)]
struct LiveCallbackFailure {
    flow: Flow,
    resumable_pos: Option<usize>,
}

/// Active attached-marker coordinate anchor for the current contiguous read
/// segment (from read start or from the last callback hop).
///
/// Mirrors GNU `source_marker_get` (`src/lread.c:371-408`), which advances a
/// marker's `bytepos` by decoded byte width and its `charpos` by 1 per stream
/// character independently, even across unibyte/multibyte buffer hops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct MarkerSegmentAnchor {
    buffer_id: BufferId,
    start_byte: EmacsBytePos,
    start_char: CharPos0,
}

/// Mutator-local live evaluator host for non-callable reader sources.
pub(super) struct LiveEvalHost<'a> {
    ctx: RefCell<&'a mut Context>,
    stream_sync: LiveStreamSync,
    marker_anchor: Cell<Option<MarkerSegmentAnchor>>,
    failed: RefCell<Option<LiveCallbackFailure>>,
    _not_send_sync: PhantomData<*const ()>,
}

static_assertions::assert_not_impl_any!(LiveEvalHost<'static>: Send, Sync);

impl std::fmt::Debug for LiveEvalHost<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveEvalHost")
            .field("stream_sync", &self.stream_sync)
            .field("marker_anchor", &self.marker_anchor.get())
            .field("failed", &self.failed.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl<'a> LiveEvalHost<'a> {
    fn new(ctx: &'a mut Context, stream_sync: LiveStreamSync) -> Self {
        let marker_anchor = match stream_sync {
            LiveStreamSync::Marker { marker } => marker.as_marker_data().and_then(|data| {
                let buffer_id = data.buffer_id()?;
                let buf = ctx.edit.buffers.get(buffer_id)?;
                let start_byte = data
                    .bytepos
                    .min(EmacsBytePos::new(buf.total_emacs_byte_len().get()));
                Some(MarkerSegmentAnchor {
                    buffer_id,
                    start_byte,
                    start_char: data.charpos,
                })
            }),
            LiveStreamSync::None
            | LiveStreamSync::ActiveLoadCursor
            | LiveStreamSync::BufferPoint(_) => None,
        };
        Self {
            ctx: RefCell::new(ctx),
            stream_sync,
            marker_anchor: Cell::new(marker_anchor),
            failed: RefCell::new(None),
            _not_send_sync: PhantomData,
        }
    }

    #[inline]
    pub(super) fn can_reposition_stream(&self) -> bool {
        !matches!(self.stream_sync, LiveStreamSync::None)
    }

    #[inline]
    pub(super) fn marker_segment_start(&self) -> Option<(BufferId, EmacsBytePos)> {
        self.marker_anchor
            .get()
            .map(|anchor| (anchor.buffer_id, anchor.start_byte))
    }

    pub(super) fn sync_marker_to(&self, current_pos: usize, consumed_stream_chars: usize) {
        let LiveStreamSync::Marker { marker } = self.stream_sync else {
            return;
        };
        let Some(anchor) = self.marker_anchor.get() else {
            return;
        };
        if current_pos <= anchor.start_byte.get() && consumed_stream_chars == 0 {
            return;
        }
        let guard = self.ctx.borrow();
        let Some(buf) = guard.edit.buffers.get(anchor.buffer_id) else {
            return;
        };
        let max_byte = buf.total_emacs_byte_len().get();
        let new_byte = EmacsBytePos::new(current_pos.min(max_byte));
        let new_char = CharPos0::new(
            anchor
                .start_char
                .get()
                .saturating_add(consumed_stream_chars),
        );
        let new_anchor = neovm_edit::buffer::position::TextPositionAnchor::new(new_char, new_byte);
        if !buf.move_marker_value_to_anchor(marker, new_anchor) {
            let _ = marker.with_marker_data_mut(|data| {
                if data.buffer_id() == Some(anchor.buffer_id) {
                    data.bytepos = new_byte;
                    data.charpos = new_char;
                    data.set_last_position_valid(true);
                }
            });
        }
        self.marker_anchor.set(Some(MarkerSegmentAnchor {
            buffer_id: anchor.buffer_id,
            start_byte: new_byte,
            start_char: new_char,
        }));
    }

    #[inline]
    pub(super) fn symbol_mode(&self) -> SymbolMode {
        self.ctx.borrow().symbol_mode()
    }

    #[inline]
    pub(super) fn variable(&self, name: &str) -> Option<Value> {
        self.ctx
            .borrow()
            .visible_runtime_variable_value_by_id(super::intern(name))
            .ok()
            .flatten()
    }

    #[inline]
    pub(super) fn symbol_property(&self, symbol: Value, prop: Value) -> Option<Value> {
        let guard = self.ctx.borrow();
        crate::emacs_core::builtins::symbols::symbol_property_get(&guard, symbol, prop)
            .ok()
            .and_then(|(_, value)| value)
    }

    #[inline]
    pub(super) fn publish_global_symbol_id(&self, id: neovm_value::intern::SymId) {
        self.ctx
            .borrow_mut()
            .obarray_mut()
            .ensure_interned_global_id(id);
    }

    #[inline]
    pub(super) fn with_buffer<R>(
        &self,
        buf_id: BufferId,
        f: impl FnOnce(&Buffer) -> R,
    ) -> Option<R> {
        let guard = self.ctx.borrow();
        guard.edit.buffers.get(buf_id).map(f)
    }

    pub(super) fn record_detached_marker_error(&self) {
        let mut failed = self.failed.borrow_mut();
        if failed.is_none() {
            *failed = Some(LiveCallbackFailure {
                flow: signal(
                    LispCondition::Error,
                    vec![Value::string("Marker does not point anywhere")],
                ),
                resumable_pos: None,
            });
        }
    }

    fn take_failure(&self) -> Option<LiveReadError> {
        self.failed
            .borrow_mut()
            .take()
            .map(|failure| LiveReadError::CallbackFlow {
                flow: failure.flow,
                resumable_pos: failure.resumable_pos,
            })
    }

    /// Run `call` at the reader's current parse boundary, the way GNU's
    /// reader calls Lisp in the middle of a form (`Fputhash` for a
    /// `#s(hash-table ...)` literal, `char-from-name` for `\N{NAME}`,
    /// lread.c:2587).  GNU reads a buffer or marker stream by moving its
    /// point or marker character by character (lread.c:331-408), so Lisp run
    /// mid-form sees the stream at the parse position, and the reader resumes
    /// wherever that Lisp leaves it.
    ///
    /// The stream is synchronized before `call` and read back after it.  A
    /// signal from `call` is kept as this host's failure and surfaces as the
    /// read's error, after the parser unwinds.
    pub(super) fn call_at_parse_boundary<T>(
        &self,
        position: BoundaryPosition,
        current_pos: usize,
        open_delimiters: usize,
        saved_doc_blocks: &mut Option<&mut SavedDocBlocks>,
        call: impl FnOnce(&mut Context) -> Result<T, Flow>,
    ) -> Result<(T, Option<LiveCursorUpdate>), ReadError> {
        let mut guard = self.ctx.borrow_mut();

        // 1. Sync external stream position and encoded saved doc blocks BEFORE
        //    invoking Lisp so `(read)` inside the call observes the exact
        //    parse boundary (matching GNU `lread.c`).
        let cursor_index = match self.stream_sync {
            LiveStreamSync::None => None,
            LiveStreamSync::ActiveLoadCursor => {
                let idx = guard.load_read_cursors.len().checked_sub(1);
                if let Some(idx) = idx
                    && let Some(cursor) = guard.load_read_cursors.get_mut(idx)
                {
                    cursor.pos = current_pos;
                    if let Some(blocks) = saved_doc_blocks.as_deref_mut()
                        && let LoadReadCursorSource::EncodedFileBytes {
                            saved_doc_blocks: cursor_blocks,
                            ..
                        } = &mut cursor.source
                    {
                        *cursor_blocks = std::mem::replace(blocks, SavedDocBlocks::new());
                    }
                }
                idx
            }
            LiveStreamSync::BufferPoint(buf_id) => {
                let _ = guard
                    .edit
                    .buffers
                    .goto_buffer_emacs_byte_pos(buf_id, EmacsBytePos::new(current_pos));
                None
            }
            LiveStreamSync::Marker { .. } => {
                // Marker `(bytepos, charpos)` was already synchronized via
                // `sync_marker_to` before entering this boundary.
                None
            }
        };

        // 2. Run the Lisp call, keeping a synced marker stream rooted across
        //    any GC it triggers.
        let roots = guard.save_specpdl_roots();
        if let LiveStreamSync::Marker { marker } = self.stream_sync {
            guard.push_specpdl_root(marker);
        }
        let call_result = call(&mut guard);
        guard.restore_specpdl_roots(roots);

        // 3. Always restore encoded `saved_doc_blocks` back to the reader's
        //    slot, even if the call signalled.
        if let Some(idx) = cursor_index
            && let Some(blocks) = saved_doc_blocks.as_deref_mut()
            && let Some(cursor) = guard.load_read_cursors.get_mut(idx)
            && let LoadReadCursorSource::EncodedFileBytes {
                saved_doc_blocks: cursor_blocks,
                ..
            } = &mut cursor.source
        {
            *blocks = std::mem::replace(cursor_blocks, SavedDocBlocks::new());
        }

        let value = match call_result {
            Ok(value) => value,
            Err(flow) => {
                *self.failed.borrow_mut() = Some(LiveCallbackFailure {
                    flow,
                    resumable_pos: match position {
                        BoundaryPosition::AfterDatum => {
                            (open_delimiters == 0).then_some(current_pos)
                        }
                        BoundaryPosition::InsideToken => None,
                    },
                });
                return Err(ReadError {
                    position: current_pos,
                    message: "reader callback signalled".to_string(),
                    kind: ReadErrorKind::Error,
                    signal_symbol: None,
                    signal_data: Vec::new(),
                });
            }
        };

        // 4. Read back any stream progress, cross-buffer marker hops, or buffer
        //    edits made by the call.
        let update = match self.stream_sync {
            LiveStreamSync::None => None,
            LiveStreamSync::ActiveLoadCursor => cursor_index
                .and_then(|idx| guard.load_read_cursors.get(idx))
                .map(|cursor| LiveCursorUpdate::ActiveLoadCursor { pos: cursor.pos }),
            LiveStreamSync::BufferPoint(buf_id) => Some(match guard.edit.buffers.get(buf_id) {
                Some(buf) => LiveCursorUpdate::BufferPoint {
                    pos: buf.point_emacs_byte_pos().get(),
                    limit: buf.accessible_emacs_byte_region().end().get(),
                },
                None => LiveCursorUpdate::KilledBuffer { pos: current_pos },
            }),
            LiveStreamSync::Marker { marker } => {
                // GNU `source_marker_get` reads from `XMARKER(m)->buffer` on
                // every character, retains the marker stream's initial
                // encoding across buffer hops, carries both `(bytepos,
                // charpos)` independently, and signals
                // `(error "Marker does not point anywhere")` on the next
                // character fetch if the marker was detached or its buffer was
                // killed.
                let updated = match marker.as_marker_data().and_then(|data| {
                    let new_buf_id = data.buffer_id()?;
                    let buf = guard.edit.buffers.get(new_buf_id)?;
                    let byte_pos = data
                        .bytepos
                        .min(EmacsBytePos::new(buf.total_emacs_byte_len().get()));
                    Some((
                        new_buf_id,
                        byte_pos,
                        data.charpos,
                        buf.accessible_emacs_byte_region().end().get(),
                    ))
                }) {
                    Some((new_buf_id, byte_pos, char_pos, limit)) => {
                        self.marker_anchor.set(Some(MarkerSegmentAnchor {
                            buffer_id: new_buf_id,
                            start_byte: byte_pos,
                            start_char: char_pos,
                        }));
                        LiveCursorUpdate::MarkerAttached {
                            buffer_id: new_buf_id,
                            pos: byte_pos.get(),
                            limit,
                        }
                    }
                    None => {
                        self.marker_anchor.set(None);
                        LiveCursorUpdate::DetachedMarker
                    }
                };
                Some(updated)
            }
        };

        Ok((value, update))
    }

    fn map_error(&self, error: ReadError) -> LiveReadError {
        if let Some(failure) = self.take_failure() {
            return failure;
        }
        LiveReadError::Read(error)
    }
}

/// Read one top-level form from a Rust `&str` with live evaluator-backed
/// user hash-table population at each literal's parse boundary.
#[doc(hidden)]
pub fn read_one_from_str_live(
    ctx: &mut Context,
    input: &str,
    start: usize,
) -> Result<Option<(Value, usize)>, LiveReadError> {
    let _roots = RootScope::new();
    let host = LiveEvalHost::new(ctx, LiveStreamSync::None);
    let mut reader = Reader {
        source: ReaderSource::Runtime(input),
        source_semantics: ReaderSourceSemantics::MultibyteCharacters,
        pos: start.min(input.len()),
        limit: input.len(),
        source_bytes: super::SourceBytes::Whole(input.as_bytes()),
        character_cursor: super::SourceCharacterCursor::Bytes,
        original_string: super::OriginalStringCacheBinding::Uncached,
        dot_unread: Cell::new(None),
        read_labels: ReadLabels::Retained(std::collections::HashMap::new()),
        symbol_position_scope: super::SymbolPositionScope::Bare,
        symbol_mode: SymbolMode::Bare,
        readchar_offset_origin: super::ReadcharOffsetOrigin::relative(0),
        environment: ReaderEnvironment::LiveEval(&host),
        obarray: ReaderObarrayBinding::LiveEval(&host),
        lazy_doc_policy: Cell::new(super::lazy_doc::LazyDocPolicy::Unknown),
        file_origin: None,
        saved_doc_blocks: None,
        shorthands: ReaderShorthands::LiveEval(&host),
        step_cache: Cell::new(None),
        dot_syntax: Cell::new(None),
        open_delimiters: 0,
    };
    if !reader.skip_ws_and_comments() {
        return Ok(None);
    }
    let value = reader.read_form().map_err(|e| host.map_error(e))?;
    push_scratch_gc_root(value);
    Ok(Some((value, reader.pos)))
}

/// Read one top-level form from raw encoded `.elc` bytes with live
/// evaluator-backed user hash-table population and cursor/doc-block sync.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub(crate) fn read_one_from_encoded_file_bytes_live(
    ctx: &mut Context,
    input: &[u8],
    start: usize,
    origin: DocBytePosition,
    saved_doc_blocks: &mut SavedDocBlocks,
    shorthands: LiveShorthands<'_>,
    symbol_position_mode: SymbolPositionMode,
    stream_sync: LiveStreamSync,
) -> Result<Option<(Value, usize)>, LiveReadError> {
    let _roots = RootScope::new();
    let host = LiveEvalHost::new(ctx, stream_sync);
    let mut reader = Reader {
        source: ReaderSource::FileBytes(input),
        source_semantics: ReaderSourceSemantics::EncodedFileBytes,
        pos: start.min(input.len()),
        limit: input.len(),
        source_bytes: super::SourceBytes::Whole(input),
        character_cursor: super::SourceCharacterCursor::Bytes,
        original_string: super::OriginalStringCacheBinding::Uncached,
        dot_unread: Cell::new(None),
        read_labels: ReadLabels::Retained(std::collections::HashMap::new()),
        symbol_position_scope: symbol_position_mode.into(),
        symbol_mode: SymbolMode::Bare,
        readchar_offset_origin: super::ReadcharOffsetOrigin::relative(0),
        environment: ReaderEnvironment::LiveEval(&host),
        obarray: ReaderObarrayBinding::LiveEval(&host),
        lazy_doc_policy: Cell::new(super::lazy_doc::LazyDocPolicy::Unknown),
        file_origin: Some(origin),
        saved_doc_blocks: Some(saved_doc_blocks),
        shorthands: shorthands.into_reader_shorthands(&host),
        step_cache: Cell::new(None),
        dot_syntax: Cell::new(None),
        open_delimiters: 0,
    };
    if !reader.skip_ws_and_comments() {
        return Ok(None);
    }
    let value = reader.read_form().map_err(|e| host.map_error(e))?;
    push_scratch_gc_root(value);
    Ok(Some((value, reader.pos)))
}

/// Read one top-level form directly from a live buffer with parse-boundary
/// user hash-table population and live point/marker synchronization.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn read_one_from_buffer_live(
    ctx: &mut Context,
    buf_id: BufferId,
    range: EmacsByteRange,
    readchar_offset_origin: BufferReadcharOffsetOrigin,
    symbol_position_mode: SymbolPositionMode,
    shorthands: LiveShorthands<'_>,
    stream_sync: LiveStreamSync,
) -> Result<(Option<Value>, EmacsBytePos), LiveReadError> {
    let start = range.start().get();
    let end = range.end().get();
    let (multibyte, input_len) = {
        let buf = ctx
            .edit
            .buffers
            .get(buf_id)
            .expect("live buffer reader requires an existing buffer");
        (buf.get_multibyte(), buf.total_emacs_byte_len().get())
    };
    assert!(start <= end, "invalid buffer reader range: {start}..{end}");
    assert!(
        end <= input_len,
        "buffer reader end {end} exceeds logical length {input_len}"
    );
    let _roots = RootScope::new();
    let host = LiveEvalHost::new(ctx, stream_sync);
    let mut reader = Reader {
        source: ReaderSource::LiveBuffer(LiveBufferSource::Attached(buf_id)),
        source_semantics: ReaderSourceSemantics::for_lisp_object(multibyte),
        pos: start,
        limit: end,
        source_bytes: super::SourceBytes::Window(super::BufferTextWindow::empty()),
        character_cursor: super::SourceCharacterCursor::Bytes,
        original_string: super::OriginalStringCacheBinding::Uncached,
        dot_unread: Cell::new(None),
        read_labels: ReadLabels::Retained(std::collections::HashMap::new()),
        symbol_position_scope: symbol_position_mode.into(),
        symbol_mode: SymbolMode::Bare,
        readchar_offset_origin: match readchar_offset_origin {
            BufferReadcharOffsetOrigin::BufferPoint => {
                super::ReadcharOffsetOrigin::AbsoluteBufferPosition
            }
            BufferReadcharOffsetOrigin::Zero => super::ReadcharOffsetOrigin::relative(start),
        },
        environment: ReaderEnvironment::LiveEval(&host),
        obarray: ReaderObarrayBinding::LiveEval(&host),
        lazy_doc_policy: Cell::new(super::lazy_doc::LazyDocPolicy::Unknown),
        file_origin: None,
        saved_doc_blocks: None,
        shorthands: shorthands.into_reader_shorthands(&host),
        step_cache: Cell::new(None),
        dot_syntax: Cell::new(None),
        open_delimiters: 0,
    };
    if !reader.skip_ws_and_comments() {
        if let Some(failure) = host.take_failure() {
            return Err(failure);
        }
        let consumed = reader.marker_segment_consumed_chars(&host, reader.pos);
        host.sync_marker_to(reader.pos, consumed);
        return Ok((None, EmacsBytePos::new(reader.pos)));
    }
    let value = match reader.read_form() {
        Ok(value) => value,
        Err(err) => match host.map_error(err) {
            LiveReadError::Read(error) => {
                let consumed = reader.marker_segment_consumed_chars(&host, error.position);
                host.sync_marker_to(error.position, consumed);
                return Err(LiveReadError::Read(error));
            }
            callback_err @ LiveReadError::CallbackFlow { .. } => return Err(callback_err),
        },
    };
    if let Some(failure) = host.take_failure() {
        return Err(failure);
    }
    let consumed = reader.marker_segment_consumed_chars(&host, reader.pos);
    host.sync_marker_to(reader.pos, consumed);
    push_scratch_gc_root(value);
    Ok((Some(value), EmacsBytePos::new(reader.pos)))
}

/// Read one top-level form directly from a rooted live Lisp string `Value`
/// (`read-from-string`), so in-place string mutations (e.g. `aset`) performed
/// by a user hash-table callback are immediately visible to subsequent tokens
/// (matching GNU `src/lread.c`).
#[doc(hidden)]
pub(crate) fn read_one_from_live_lisp_string(
    ctx: &mut Context,
    string_value: Value,
    range: CharacterReadRange<'_>,
    symbol_position_mode: SymbolPositionMode,
    shorthands: LiveShorthands<'_>,
) -> Result<Option<(Value, CharPos0)>, LiveReadError> {
    let (start, end, multibyte, character_cursor) = {
        let input = string_value
            .as_lisp_string()
            .expect("live LispString reader requires a string Value");
        let (start, end, character_cursor, _) =
            Reader::lisp_string_range_parts(input, LispReaderRange::Characters(range));
        (start, end, input.is_multibyte(), character_cursor)
    };
    let _roots = RootScope::new();
    push_scratch_gc_root(string_value);
    let host = LiveEvalHost::new(ctx, LiveStreamSync::None);
    let mut reader = Reader {
        source: ReaderSource::LiveLispString(string_value),
        source_semantics: ReaderSourceSemantics::for_lisp_object(multibyte),
        pos: start,
        limit: end,
        source_bytes: super::SourceBytes::PerCharacter,
        character_cursor,
        original_string: super::OriginalStringCacheBinding::Live(string_value),
        dot_unread: Cell::new(None),
        read_labels: ReadLabels::Retained(std::collections::HashMap::new()),
        symbol_position_scope: symbol_position_mode.into(),
        symbol_mode: SymbolMode::Bare,
        readchar_offset_origin: super::ReadcharOffsetOrigin::relative(start),
        environment: ReaderEnvironment::LiveEval(&host),
        obarray: ReaderObarrayBinding::LiveEval(&host),
        lazy_doc_policy: Cell::new(super::lazy_doc::LazyDocPolicy::Unknown),
        file_origin: None,
        saved_doc_blocks: None,
        shorthands: shorthands.into_reader_shorthands(&host),
        step_cache: Cell::new(None),
        dot_syntax: Cell::new(None),
        open_delimiters: 0,
    };
    if !reader.skip_ws_and_comments() {
        return Ok(None);
    }
    let value = reader.read_form().map_err(|e| host.map_error(e))?;
    push_scratch_gc_root(value);
    let position = reader.character_cursor.position().ok_or_else(|| {
        LiveReadError::Read(reader.ordinary_error("Character cursor unavailable for byte source"))
    })?;
    Ok(Some((value, position)))
}

impl<'a> LispReadSource<'a> {
    /// Return true if there is another non-whitespace, non-comment token at or
    /// after `start` without parsing any form or running Lisp callbacks.
    /// Delegates to `Reader::skip_ws_and_comments` so line comments (`;`),
    /// nested block comments (`#| ... |#`), and non-ASCII whitespace stay a
    /// single source of truth.
    pub(crate) fn has_next_form(
        &self,
        start: usize,
        vars: crate::emacs_core::eval::VariableView<'_>,
    ) -> bool {
        let mut reader = Reader::new_lisp_string(
            self.input,
            LispReaderRange::Bytes(EmacsByteRange::new(
                EmacsBytePos::new(start),
                EmacsBytePos::new(self.logical_len()),
            )),
            vars,
        );
        reader.skip_ws_and_comments()
    }

    /// Read one form from `start..self.logical_len()` with live evaluator
    /// callbacks at each user hash-table literal parse boundary.
    pub(crate) fn read_one_with_shorthands_live(
        &self,
        ctx: &mut Context,
        start: usize,
        shorthands: LiveShorthands<'_>,
        stream_sync: LiveStreamSync,
    ) -> Result<Option<(Value, usize)>, LiveReadError> {
        self.read_one_range_with_locate_syms_live(
            ctx,
            start,
            self.logical_len(),
            SymbolPositionMode::Bare,
            shorthands,
            stream_sync,
        )
    }

    /// Read one form from `start..end` with live evaluator callbacks at each
    /// user hash-table literal parse boundary.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn read_one_range_with_locate_syms_live(
        &self,
        ctx: &mut Context,
        start: usize,
        end: usize,
        symbol_position_mode: SymbolPositionMode,
        shorthands: LiveShorthands<'_>,
        stream_sync: LiveStreamSync,
    ) -> Result<Option<(Value, usize)>, LiveReadError> {
        assert!(start <= end, "invalid Lisp reader range: {start}..{end}");
        assert!(
            end <= self.input.sbytes(),
            "Lisp reader end {end} exceeds logical length {}",
            self.input.sbytes()
        );
        let _roots = RootScope::new();
        let host = LiveEvalHost::new(ctx, stream_sync);
        let mut reader = Reader {
            source: ReaderSource::LispString(self.input),
            source_semantics: ReaderSourceSemantics::for_lisp_object(self.input.is_multibyte()),
            pos: start,
            limit: end,
            source_bytes: super::SourceBytes::Whole(&self.input.as_bytes()[..end]),
            character_cursor: super::SourceCharacterCursor::Bytes,
            original_string: super::OriginalStringCacheBinding::Uncached,
            dot_unread: Cell::new(None),
            read_labels: ReadLabels::Retained(std::collections::HashMap::new()),
            symbol_position_scope: symbol_position_mode.into(),
            symbol_mode: SymbolMode::Bare,
            readchar_offset_origin: super::ReadcharOffsetOrigin::relative(start),
            environment: ReaderEnvironment::LiveEval(&host),
            obarray: ReaderObarrayBinding::LiveEval(&host),
            lazy_doc_policy: Cell::new(super::lazy_doc::LazyDocPolicy::Unknown),
            file_origin: None,
            saved_doc_blocks: None,
            shorthands: shorthands.into_reader_shorthands(&host),
            step_cache: Cell::new(None),
            dot_syntax: Cell::new(None),
            open_delimiters: 0,
        };
        if !reader.skip_ws_and_comments() {
            return Ok(None);
        }
        let value = reader.read_form().map_err(|e| host.map_error(e))?;
        push_scratch_gc_root(value);
        Ok(Some((value, reader.pos)))
    }
}
