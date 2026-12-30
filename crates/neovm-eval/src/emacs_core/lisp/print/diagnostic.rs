//! Bounded, side-effect-free diagnostic rendering for Lisp `Value`s.
//!
//! Neomacs's Lisp printer (`print_value`, `print_value_with_eval`, `prin1`, ...)
//! implements GNU Emacs 31.1's observable semantics, which intentionally expand
//! shared acyclic DAGs exponentially when `print-circle` is `nil` and walk
//! closures, strings, and hash tables in full. That behavior is required for
//! Lisp compatibility, so it is never safe to invoke from internal tracing,
//! logging, or diagnostic capture paths (issue #975).
//!
//! This module provides the single bounded diagnostic surface for non-Lisp
//! observability:
//! - [`DiagnosticBudget`]: explicit traversal and byte limits enforced *during*
//!   traversal, never by slicing an unbounded `String` after the fact.
//! - [`DiagnosticValue`] / [`DiagnosticValues`]: zero-allocation lazy
//!   [`fmt::Display`] wrappers for `tracing::*!` call sites.
//! - [`DiagnosticText`]: a sealed owned newtype whose private inner `String`
//!   can only be constructed through bounded constructors, making unbounded
//!   strings unrepresentable in structured diagnostic records such as
//!   `UserCommandIdentity` and `CommandLoopDiagnostic`.
//!
//! Every [`ValueKind`] and [`VecLikeType`] is matched exhaustively without a
//! wildcard fallback so newly introduced heap objects require an explicit
//! diagnostic rendering decision at compile time.

use std::fmt::{self, Write as _};
use std::ops::{Deref, DerefMut};

use malachite::base::num::logic::traits::SignificantBits;
use rustc_hash::FxHashSet;
use strum::IntoStaticStr;

use neovm_text::emacs_core::chartable::bool_vector_length;
use neovm_value::emacs_char::{string_char, unibyte_to_char};
use neovm_value::intern::{SymId, resolve_lisp_visible_symbol_name, symbol_name_confusing};
use neovm_value::value::{Value, ValueKind, VecLikeType};

/// Explicit traversal and output bounds for diagnostic rendering.
///
/// All five caps are enforced *while* traversing and writing, guaranteeing
/// `O(min(max_nodes, max_bytes))` traversal work and `O(max_nodes)` scratch
/// memory on every Lisp heap graph — including shared acyclic DAGs, cycles,
/// massive vectors/lists, giant bignums, oversized symbol names, and
/// multi-megabyte strings. (The sole one-time exception is querying the length
/// of a dump-loaded hash table whose entries are still pending lazy hydration,
/// where `Value::as_hash_table` performs its one-time O(entries) hydration
/// without expanding nested values or altering Lisp-visible state.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagnosticBudget {
    /// Maximum container nesting depth before emitting `#`.
    pub max_depth: usize,
    /// Maximum elements formatted per list/vector/record/slice before `...`.
    pub max_length: usize,
    /// Hard upper bound on emitted UTF-8 payload bytes (before the `"..."`
    /// truncation marker when truncated).
    pub max_bytes: usize,
    /// Maximum container nodes entered in a single diagnostic render.
    pub max_nodes: usize,
    /// Maximum characters emitted from a single string literal before `...`.
    pub max_string_chars: usize,
}

impl DiagnosticBudget {
    /// Default compact budget for command bindings, input events, and single
    /// tracing fields.
    pub const COMPACT: Self = Self {
        max_depth: 3,
        max_length: 8,
        max_bytes: 256,
        max_nodes: 64,
        max_string_chars: 64,
    };

    /// Tight budget for individual arguments inside diagnostic backtraces.
    pub const BACKTRACE_ARG: Self = Self {
        max_depth: 2,
        max_length: 4,
        max_bytes: 64,
        max_nodes: 16,
        max_string_chars: 32,
    };

    /// Preview budget for slow macro-expansion / loop-warning log entries.
    pub const PREVIEW: Self = Self {
        max_depth: 3,
        max_length: 8,
        max_bytes: 200,
        max_nodes: 64,
        max_string_chars: 64,
    };

    /// Budget for diagnostic signal/flow summaries (`format_signal_data_with_eval`,
    /// `format_flow_with_eval`). Large enough for ordinary error payloads while
    /// strictly bounding adversarial DAGs and huge strings.
    pub const SIGNAL: Self = Self {
        max_depth: 3,
        max_length: 8,
        max_bytes: 512,
        max_nodes: 64,
        max_string_chars: 128,
    };

    /// Maximum bignum bit length formatted in decimal before falling back to
    /// `#<bignum bits=N>`.
    const MAX_BIGNUM_DECIMAL_BITS: u64 = 512;
}

impl Default for DiagnosticBudget {
    fn default() -> Self {
        Self::COMPACT
    }
}

/// Sealed owned diagnostic string guaranteed to have been produced under a
/// bounded diagnostic budget.
///
/// The inner `String` is private so structured diagnostic records
/// (`UserCommandIdentity`, `CommandLoopDiagnostic`, ...) cannot accidentally
/// accept unbounded `print_value(...)` output.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DiagnosticText(String);

impl DiagnosticText {
    /// Render `value` using [`DiagnosticBudget::COMPACT`].
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        Self::from_value_with_budget(value, DiagnosticBudget::COMPACT)
    }

    /// Render `value` using an explicit [`DiagnosticBudget`].
    #[must_use]
    pub fn from_value_with_budget(value: &Value, budget: DiagnosticBudget) -> Self {
        let mut out = String::with_capacity(budget.max_bytes.min(256));
        let _ = write!(out, "{}", DiagnosticValue::with_budget(value, budget));
        Self(out)
    }

    /// Render a sequence of values separated by `separator` within `budget`.
    #[must_use]
    pub fn from_values(values: &[Value], separator: &str, budget: DiagnosticBudget) -> Self {
        let mut out = String::with_capacity(budget.max_bytes.min(256));
        let mut writer = BoundedFmtWriter::new(&mut out, budget.max_bytes);
        let mut traversal = DiagnosticTraversal::new(budget);
        let _ = write_value_sequence(
            values.iter().copied(),
            separator,
            &mut writer,
            &mut traversal,
        );
        Self(out)
    }

    /// Render a single symbol name within `budget`.
    #[must_use]
    pub fn from_symbol(symbol: SymId, budget: DiagnosticBudget) -> Self {
        let mut out = String::with_capacity(budget.max_bytes.min(64));
        let mut writer = BoundedFmtWriter::new(&mut out, budget.max_bytes);
        let _ = write_bounded_symbol_name(symbol, &mut writer);
        Self(out)
    }

    /// Copy `text` into a bounded [`DiagnosticText`], truncating cleanly at a
    /// UTF-8 character boundary if it exceeds `max_bytes`.
    #[must_use]
    pub fn from_str_bounded(text: &str, max_bytes: usize) -> Self {
        let mut out = String::with_capacity(text.len().min(max_bytes));
        let mut writer = BoundedFmtWriter::new(&mut out, max_bytes);
        let _ = writer.write_str_bounded(text);
        Self(out)
    }

    /// Construct a [`DiagnosticText`] from a compile-time static sentinel such
    /// as `"<unbound>"` or `"nil"`.
    #[must_use]
    pub fn from_static(text: &'static str) -> Self {
        Self(text.to_owned())
    }

    /// Borrow the bounded text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper to hand the bounded `String` to an API that requires
    /// a plain `String`.
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for DiagnosticText {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for DiagnosticText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DiagnosticText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Lazy [`fmt::Display`] adapter that renders a single [`Value`] under a
/// [`DiagnosticBudget`] directly into the destination formatter.
#[derive(Clone, Copy)]
pub struct DiagnosticValue<'a> {
    value: &'a Value,
    budget: DiagnosticBudget,
}

impl<'a> DiagnosticValue<'a> {
    /// Wrap `value` with [`DiagnosticBudget::COMPACT`].
    #[must_use]
    pub const fn new(value: &'a Value) -> Self {
        Self {
            value,
            budget: DiagnosticBudget::COMPACT,
        }
    }

    /// Wrap `value` with an explicit [`DiagnosticBudget`].
    #[must_use]
    pub const fn with_budget(value: &'a Value, budget: DiagnosticBudget) -> Self {
        Self { value, budget }
    }
}

impl fmt::Display for DiagnosticValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut writer = BoundedFmtWriter::new(f, self.budget.max_bytes);
        let mut traversal = DiagnosticTraversal::new(self.budget);
        write_diagnostic_value(self.value, &mut writer, &mut traversal)?;
        Ok(())
    }
}

impl fmt::Debug for DiagnosticValue<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Lazy [`fmt::Display`] adapter that renders a slice of [`Value`]s as a
/// bounded bracketed list `[v0, v1, ...]` directly into the destination
/// formatter.
#[derive(Clone, Copy)]
pub struct DiagnosticValues<'a> {
    values: &'a [Value],
    budget: DiagnosticBudget,
}

impl<'a> DiagnosticValues<'a> {
    /// Wrap `values` with [`DiagnosticBudget::COMPACT`].
    #[must_use]
    pub const fn new(values: &'a [Value]) -> Self {
        Self {
            values,
            budget: DiagnosticBudget::COMPACT,
        }
    }

    /// Wrap `values` with an explicit [`DiagnosticBudget`].
    #[must_use]
    pub const fn with_budget(values: &'a [Value], budget: DiagnosticBudget) -> Self {
        Self { values, budget }
    }
}

impl fmt::Display for DiagnosticValues<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut writer = BoundedFmtWriter::new(f, self.budget.max_bytes);
        let mut traversal = DiagnosticTraversal::new(self.budget);
        if writer.write_str_bounded("[")? == EmitControl::Stop {
            return Ok(());
        }
        if write_value_sequence(
            self.values.iter().copied(),
            ", ",
            &mut writer,
            &mut traversal,
        )? == EmitControl::Stop
        {
            return Ok(());
        }
        let _ = writer.write_str_bounded("]")?;
        Ok(())
    }
}

impl fmt::Debug for DiagnosticValues<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Convenience constructor for a compact lazy diagnostic [`fmt::Display`] value.
#[must_use]
pub const fn diagnostic_value(value: &Value) -> DiagnosticValue<'_> {
    DiagnosticValue::new(value)
}

/// Convenience constructor for a budgeted lazy diagnostic [`fmt::Display`] value.
#[must_use]
pub const fn diagnostic_value_with_budget(
    value: &Value,
    budget: DiagnosticBudget,
) -> DiagnosticValue<'_> {
    DiagnosticValue::with_budget(value, budget)
}

/// Convenience constructor for a compact lazy diagnostic [`fmt::Display`] slice.
#[must_use]
pub const fn diagnostic_values(values: &[Value]) -> DiagnosticValues<'_> {
    DiagnosticValues::new(values)
}

/// Convenience constructor for a budgeted lazy diagnostic [`fmt::Display`] slice.
#[must_use]
pub const fn diagnostic_values_with_budget(
    values: &[Value],
    budget: DiagnosticBudget,
) -> DiagnosticValues<'_> {
    DiagnosticValues::with_budget(values, budget)
}

/// Render `value` as an owned bounded diagnostic `String` with
/// [`DiagnosticBudget::COMPACT`].
#[must_use]
pub fn format_value_for_diagnostic(value: &Value) -> String {
    DiagnosticText::from_value(value).into_inner()
}

/// Render `value` as an owned bounded diagnostic `String` with an explicit
/// [`DiagnosticBudget`].
#[must_use]
pub fn format_value_for_diagnostic_with_budget(value: &Value, budget: DiagnosticBudget) -> String {
    DiagnosticText::from_value_with_budget(value, budget).into_inner()
}

// ---------------------------------------------------------------------------
// Internal typed state machines, RAII guards, and exhaustive renderer
// ---------------------------------------------------------------------------

/// Truncation suffix appended once when a diagnostic render hits `max_bytes`.
const TRUNCATION_ELLIPSIS: &str = "...";

/// Explicit state of [`BoundedFmtWriter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriterState {
    Open,
    Truncated,
}

/// Explicit flow-control result returned by every bounded write step so callers
/// short-circuit traversal the instant a byte cap is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmitControl {
    Continue,
    Stop,
}

/// Writer adapter enforcing a hard UTF-8 byte cap with char-boundary-safe
/// truncation and immediate short-circuit signaling.
struct BoundedFmtWriter<'a, W: fmt::Write + ?Sized> {
    inner: &'a mut W,
    limit: usize,
    written: usize,
    state: WriterState,
}

impl<'a, W: fmt::Write + ?Sized> BoundedFmtWriter<'a, W> {
    fn new(inner: &'a mut W, limit: usize) -> Self {
        Self {
            inner,
            limit,
            written: 0,
            state: WriterState::Open,
        }
    }

    #[inline]
    fn is_truncated(&self) -> bool {
        self.state == WriterState::Truncated
    }

    #[inline]
    fn remaining_bytes(&self) -> usize {
        if self.is_truncated() {
            0
        } else {
            self.limit.saturating_sub(self.written)
        }
    }

    fn truncate_now(&mut self) -> Result<EmitControl, fmt::Error> {
        if !self.is_truncated() {
            self.inner.write_str(TRUNCATION_ELLIPSIS)?;
            self.state = WriterState::Truncated;
        }
        Ok(EmitControl::Stop)
    }

    fn write_str_bounded(&mut self, text: &str) -> Result<EmitControl, fmt::Error> {
        if self.is_truncated() {
            return Ok(EmitControl::Stop);
        }
        let remaining = self.limit.saturating_sub(self.written);
        if text.len() <= remaining {
            self.inner.write_str(text)?;
            self.written += text.len();
            return Ok(EmitControl::Continue);
        }

        let mut split = remaining;
        while split > 0 && !text.is_char_boundary(split) {
            split -= 1;
        }
        if split > 0 {
            self.inner.write_str(&text[..split])?;
            self.written += split;
        }
        self.inner.write_str(TRUNCATION_ELLIPSIS)?;
        self.state = WriterState::Truncated;
        Ok(EmitControl::Stop)
    }

    fn write_char_bounded(&mut self, ch: char) -> Result<EmitControl, fmt::Error> {
        let mut encoded = [0u8; 4];
        self.write_str_bounded(ch.encode_utf8(&mut encoded))
    }

    fn write_fmt_bounded(&mut self, args: fmt::Arguments<'_>) -> Result<EmitControl, fmt::Error> {
        if self.is_truncated() {
            return Ok(EmitControl::Stop);
        }
        // Bridge `fmt::Write` so formatting integers/hex/etc. never allocates a
        // temporary `String` and still obeys the exact byte cap.
        self.write_fmt(args)?;
        Ok(if self.is_truncated() {
            EmitControl::Stop
        } else {
            EmitControl::Continue
        })
    }
}

impl<W: fmt::Write + ?Sized> fmt::Write for BoundedFmtWriter<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _ = self.write_str_bounded(s)?;
        Ok(())
    }
}

/// Outcome of attempting to enter a composite container node during diagnostic
/// traversal.
enum VisitOutcome<'a> {
    /// Entered the container; the RAII guard restores `depth` and `active` on
    /// drop across every return path.
    Enter(TraversalFrameGuard<'a>),
    /// Node is currently an active ancestor on the call stack (cycle).
    Cycle,
    /// Node was already visited earlier in this traversal (DAG sharing).
    Shared,
    /// Reached `budget.max_depth`.
    DepthLimit,
    /// Reached `budget.max_nodes`.
    NodeLimit,
}

/// Per-render traversal state tracking visited heap pointers, active ancestors,
/// nesting depth, and total visited container count.
struct DiagnosticTraversal {
    budget: DiagnosticBudget,
    visited: FxHashSet<u64>,
    active: Vec<u64>,
    depth: usize,
    nodes: usize,
}

impl DiagnosticTraversal {
    fn new(budget: DiagnosticBudget) -> Self {
        Self {
            budget,
            visited: FxHashSet::default(),
            active: Vec::new(),
            depth: 0,
            nodes: 0,
        }
    }

    /// Attempt to enter container `node_key`. On `VisitOutcome::Enter(guard)`,
    /// dropping `guard` automatically decrements `depth` and pops `active`.
    fn enter_container(&mut self, node_key: u64) -> VisitOutcome<'_> {
        if self.active.contains(&node_key) {
            return VisitOutcome::Cycle;
        }
        if self.visited.contains(&node_key) {
            return VisitOutcome::Shared;
        }
        if self.depth >= self.budget.max_depth {
            return VisitOutcome::DepthLimit;
        }
        if self.nodes >= self.budget.max_nodes {
            return VisitOutcome::NodeLimit;
        }
        let active_len_before = self.active.len();
        self.visited.insert(node_key);
        self.active.push(node_key);
        self.depth += 1;
        self.nodes += 1;
        VisitOutcome::Enter(TraversalFrameGuard {
            traversal: self,
            active_len_before,
        })
    }
}

/// RAII scope guard that pairs every container entry with guaranteed teardown
/// of `active` (including any cons-spine ancestors pushed during the frame)
/// and `depth` when leaving the container, even on early stop or formatting
/// error.
struct TraversalFrameGuard<'a> {
    traversal: &'a mut DiagnosticTraversal,
    active_len_before: usize,
}

impl Deref for TraversalFrameGuard<'_> {
    type Target = DiagnosticTraversal;

    fn deref(&self) -> &Self::Target {
        self.traversal
    }
}

impl DerefMut for TraversalFrameGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.traversal
    }
}

impl Drop for TraversalFrameGuard<'_> {
    fn drop(&mut self) {
        self.traversal.active.truncate(self.active_len_before);
        self.traversal.depth = self.traversal.depth.saturating_sub(1);
    }
}

/// Canonical kebab-case tags for opaque `VecLikeType` objects that always
/// render in `O(1)` as `#<tag>` without traversing internal heap state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum OpaqueValueTag {
    Closure,
    ByteCode,
    Macro,
    ModuleFunction,
    Marker,
    Overlay,
    Finalizer,
    UserPtr,
    CharTable,
    SubCharTable,
    WindowConfiguration,
    XwidgetView,
    Thread,
    Mutex,
    CondVar,
    #[strum(serialize = "treesit-parser")]
    TreesitParser,
    TreesitNode,
    #[strum(serialize = "treesit-compiled-query")]
    TreesitCompiledQuery,
    Sqlite,
    Font,
    Process,
    Terminal,
}

fn write_opaque_tag<W: fmt::Write + ?Sized>(
    tag: OpaqueValueTag,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    let label: &'static str = tag.into();
    writer.write_fmt_bounded(format_args!("#<{label}>"))
}

fn write_value_sequence<W: fmt::Write + ?Sized>(
    values: impl IntoIterator<Item = Value>,
    separator: &str,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    let max_len = traversal.budget.max_length;
    for (idx, value) in values.into_iter().enumerate() {
        if idx > 0 && writer.write_str_bounded(separator)? == EmitControl::Stop {
            return Ok(EmitControl::Stop);
        }
        if idx >= max_len {
            return writer.write_str_bounded(TRUNCATION_ELLIPSIS);
        }
        if write_diagnostic_value(&value, writer, traversal)? == EmitControl::Stop {
            return Ok(EmitControl::Stop);
        }
    }
    Ok(EmitControl::Continue)
}

fn write_diagnostic_value<W: fmt::Write + ?Sized>(
    value: &Value,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    if writer.is_truncated() {
        return Ok(EmitControl::Stop);
    }
    match value.kind() {
        ValueKind::Nil => writer.write_str_bounded("nil"),
        ValueKind::T => writer.write_str_bounded("t"),
        ValueKind::Fixnum(n) => writer.write_fmt_bounded(format_args!("{n}")),
        ValueKind::Float => write_diagnostic_float(value.xfloat(), writer),
        ValueKind::Symbol(id) => write_bounded_symbol_name(id, writer),
        ValueKind::Subr(id) => write_bounded_subr(id, writer),
        ValueKind::Unbound => writer.write_str_bounded("#<unbound>"),
        ValueKind::Unknown => {
            writer.write_fmt_bounded(format_args!("#<unknown {:#x}>", value.bits()))
        }
        ValueKind::String => {
            write_bounded_lisp_string(value, writer, traversal.budget.max_string_chars)
        }
        ValueKind::Cons => write_bounded_cons(*value, writer, traversal),
        ValueKind::Veclike(ty) => write_diagnostic_veclike(value, ty, writer, traversal),
    }
}

fn write_diagnostic_veclike<W: fmt::Write + ?Sized>(
    value: &Value,
    ty: VecLikeType,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    // Exhaustive match over every `VecLikeType` variant: no wildcard fallback.
    match ty {
        VecLikeType::Vector => write_bounded_vector(value, writer, traversal),
        VecLikeType::Record => write_bounded_record(value, writer, traversal),
        VecLikeType::Bignum => {
            let Some(big) = value.as_bignum() else {
                return writer.write_str_bounded("#<bignum>");
            };
            let bits = big.significant_bits();
            if bits > DiagnosticBudget::MAX_BIGNUM_DECIMAL_BITS {
                writer.write_fmt_bounded(format_args!("#<bignum bits={bits}>"))
            } else {
                writer.write_fmt_bounded(format_args!("{big}"))
            }
        }
        VecLikeType::SymbolWithPos => {
            if let Some(swp) = value.as_symbol_with_pos()
                && let ValueKind::Symbol(id) = swp.sym.kind()
            {
                write_bounded_symbol_name(id, writer)
            } else {
                writer.write_str_bounded("#<symbol-with-pos>")
            }
        }
        VecLikeType::Subr => match value.as_subr_id() {
            Some(id) => write_bounded_subr(id, writer),
            None => writer.write_str_bounded("#<subr>"),
        },
        VecLikeType::Buffer => match value.as_buffer_id() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<buffer {}>", id.0)),
            None => writer.write_str_bounded("#<buffer>"),
        },
        VecLikeType::Window => match value.as_window_id() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<window {id}>")),
            None => writer.write_str_bounded("#<window>"),
        },
        VecLikeType::Frame => match value.as_frame_id() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<frame {id}>")),
            None => writer.write_str_bounded("#<frame>"),
        },
        VecLikeType::Timer => match value.as_timer_id() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<timer {id}>")),
            None => writer.write_str_bounded("#<timer>"),
        },
        VecLikeType::Xwidget => match value.as_xwidget() {
            Some(xw) => writer.write_fmt_bounded(format_args!("#<xwidget {}>", xw.xwidget_id)),
            None => writer.write_str_bounded("#<xwidget>"),
        },
        VecLikeType::SurfaceHandle => match value.as_surface_handle() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<neomacs-surface {id}>")),
            None => writer.write_str_bounded("#<neomacs-surface>"),
        },
        VecLikeType::VideoHandle => match value.as_video_handle() {
            Some(id) => writer.write_fmt_bounded(format_args!("#<neomacs-video {id}>")),
            None => writer.write_str_bounded("#<neomacs-video>"),
        },
        VecLikeType::HashTable => {
            let len = value.as_hash_table().map_or(0, |ht| ht.data.len());
            writer.write_fmt_bounded(format_args!("#<hash-table len={len}>"))
        }
        VecLikeType::Obarray => {
            let count = value.as_obarray_obj().map_or(0, |ob| ob.count);
            writer.write_fmt_bounded(format_args!("#<obarray len={count}>"))
        }
        VecLikeType::BoolVector => {
            let nbits = bool_vector_length(value).unwrap_or(0);
            writer.write_fmt_bounded(format_args!("#<bool-vector len={nbits}>"))
        }
        VecLikeType::Lambda => write_opaque_tag(OpaqueValueTag::Closure, writer),
        VecLikeType::ByteCode => write_opaque_tag(OpaqueValueTag::ByteCode, writer),
        VecLikeType::Macro => write_opaque_tag(OpaqueValueTag::Macro, writer),
        VecLikeType::ModuleFunction => write_opaque_tag(OpaqueValueTag::ModuleFunction, writer),
        VecLikeType::Marker => write_opaque_tag(OpaqueValueTag::Marker, writer),
        VecLikeType::Overlay => write_opaque_tag(OpaqueValueTag::Overlay, writer),
        VecLikeType::Finalizer => write_opaque_tag(OpaqueValueTag::Finalizer, writer),
        VecLikeType::UserPtr => write_opaque_tag(OpaqueValueTag::UserPtr, writer),
        VecLikeType::CharTable => write_opaque_tag(OpaqueValueTag::CharTable, writer),
        VecLikeType::SubCharTable => write_opaque_tag(OpaqueValueTag::SubCharTable, writer),
        VecLikeType::WindowConfiguration => {
            write_opaque_tag(OpaqueValueTag::WindowConfiguration, writer)
        }
        VecLikeType::XwidgetView => write_opaque_tag(OpaqueValueTag::XwidgetView, writer),
        VecLikeType::Thread => write_opaque_tag(OpaqueValueTag::Thread, writer),
        VecLikeType::Mutex => write_opaque_tag(OpaqueValueTag::Mutex, writer),
        VecLikeType::CondVar => write_opaque_tag(OpaqueValueTag::CondVar, writer),
        VecLikeType::TsParser => write_opaque_tag(OpaqueValueTag::TreesitParser, writer),
        VecLikeType::TsNode => write_opaque_tag(OpaqueValueTag::TreesitNode, writer),
        VecLikeType::TsCompiledQuery => {
            write_opaque_tag(OpaqueValueTag::TreesitCompiledQuery, writer)
        }
        VecLikeType::Sqlite => write_opaque_tag(OpaqueValueTag::Sqlite, writer),
        VecLikeType::Font | VecLikeType::FontSpec | VecLikeType::FontEntity => {
            write_opaque_tag(OpaqueValueTag::Font, writer)
        }
        VecLikeType::Process => write_opaque_tag(OpaqueValueTag::Process, writer),
        VecLikeType::Terminal => write_opaque_tag(OpaqueValueTag::Terminal, writer),
    }
}

fn write_diagnostic_float<W: fmt::Write + ?Sized>(
    f: f64,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    if f.is_nan() {
        writer.write_str_bounded("0.0e+NaN")
    } else if f.is_infinite() {
        writer.write_str_bounded(if f.is_sign_negative() {
            "-1.0e+INF"
        } else {
            "1.0e+INF"
        })
    } else if f == 0.0 && f.is_sign_negative() {
        writer.write_str_bounded("-0.0")
    } else {
        let mut buf = String::new();
        let _ = write!(buf, "{f}");
        if !buf.contains('.') && !buf.contains('e') && !buf.contains('E') {
            buf.push_str(".0");
        }
        writer.write_str_bounded(&buf)
    }
}

fn write_bounded_subr<W: fmt::Write + ?Sized>(
    id: SymId,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    if writer.write_str_bounded("#<subr ")? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    if write_bounded_symbol_name(id, writer)? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    writer.write_str_bounded(">")
}

/// Bounded confusing-prefix classification for diagnostic symbol rendering.
///
/// For symbols that fit within `remaining_bytes`, delegates directly to
/// [`symbol_name_confusing`] to preserve exact Lisp spelling. For oversized
/// names whose length exceeds the remaining byte budget, avoids scanning the
/// entire name and conservatively escapes numeric-looking prefixes (`[+-]?[0-9.]`)
/// in `O(1)`.
fn bounded_symbol_name_confusing(bytes: &[u8], remaining_bytes: usize) -> bool {
    if bytes.len() <= remaining_bytes {
        return symbol_name_confusing(bytes);
    }
    let Some(&first) = bytes.first() else {
        return false;
    };
    let after_sign = usize::from(matches!(first, b'+' | b'-'));
    let number_like_start = bytes
        .get(after_sign)
        .is_some_and(|byte| byte.is_ascii_digit() || *byte == b'.');
    number_like_start
        || first == b'?'
        || (first == b'.' && !bytes.get(1).is_some_and(u8::is_ascii_alphabetic))
}

/// Stream a symbol name directly through `writer` using the same escaping rules
/// as `neovm_value::intern::format_lisp_symbol_name_for_diagnostic`, without
/// allocating a full `String` or scanning past the remaining byte budget when
/// the symbol name is huge.
fn write_bounded_symbol_name<W: fmt::Write + ?Sized>(
    symbol: SymId,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    if writer.is_truncated() {
        return Ok(EmitControl::Stop);
    }
    let remaining = writer.remaining_bytes();
    if remaining == 0 {
        return writer.truncate_now();
    }
    let name_view = resolve_lisp_visible_symbol_name(symbol);
    let name = name_view.text();
    if name.is_empty() {
        return writer.write_str_bounded("##");
    }

    let bytes = name.as_bytes();
    let mut confusing_prefix = bounded_symbol_name_confusing(bytes, remaining);
    if !name.is_multibyte() {
        for &byte in bytes {
            if write_escaped_symbol_code(unibyte_to_char(byte), confusing_prefix, writer)?
                == EmitControl::Stop
            {
                return Ok(EmitControl::Stop);
            }
            confusing_prefix = false;
        }
        return Ok(EmitControl::Continue);
    }

    let mut pos = 0;
    while pos < bytes.len() {
        let (code, len) = string_char(&bytes[pos..]);
        if write_escaped_symbol_code(code.code(), confusing_prefix, writer)? == EmitControl::Stop {
            return Ok(EmitControl::Stop);
        }
        confusing_prefix = false;
        pos += len;
    }
    Ok(EmitControl::Continue)
}

fn write_escaped_symbol_code<W: fmt::Write + ?Sized>(
    code: u32,
    confusing_prefix: bool,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    if confusing_prefix && writer.write_char_bounded('\\')? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    let Some(ch) = char::from_u32(code) else {
        return writer.write_fmt_bounded(format_args!("\\x{{{code:X}}}"));
    };
    match ch {
        '\\' => writer.write_str_bounded("\\\\"),
        '\n' => writer.write_str_bounded("\\n"),
        '\r' => writer.write_str_bounded("\\r"),
        '\t' => writer.write_str_bounded("\\t"),
        ch if ch.is_control() => writer.write_fmt_bounded(format_args!("\\x{{{code:X}}}")),
        '"' | '\'' | ';' | '#' | '(' | ')' | ',' | '`' | '[' | ']' | ' ' => {
            if writer.write_char_bounded('\\')? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            writer.write_char_bounded(ch)
        }
        _ => writer.write_char_bounded(ch),
    }
}

/// Stream a quoted Lisp string up to `max_chars` characters and the writer's
/// byte budget, ignoring text-property plists so attached graphs cannot blow up
/// diagnostics.
fn write_bounded_lisp_string<W: fmt::Write + ?Sized>(
    value: &Value,
    writer: &mut BoundedFmtWriter<'_, W>,
    max_chars: usize,
) -> Result<EmitControl, fmt::Error> {
    let Some(ls) = value.as_lisp_string() else {
        return writer.write_str_bounded("#<string>");
    };
    if writer.write_char_bounded('"')? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    let bytes = ls.as_bytes();
    let mut emitted_chars = 0usize;
    let mut truncated_by_chars = false;

    if !ls.is_multibyte() {
        for &byte in bytes {
            if emitted_chars >= max_chars {
                truncated_by_chars = true;
                break;
            }
            if write_escaped_string_code(unibyte_to_char(byte), false, writer)? == EmitControl::Stop
            {
                return Ok(EmitControl::Stop);
            }
            emitted_chars += 1;
        }
    } else {
        let mut pos = 0;
        while pos < bytes.len() {
            if emitted_chars >= max_chars {
                truncated_by_chars = true;
                break;
            }
            let (code, len) = string_char(&bytes[pos..]);
            if write_escaped_string_code(code.code(), true, writer)? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            emitted_chars += 1;
            pos += len;
        }
    }

    if truncated_by_chars && writer.write_str_bounded(TRUNCATION_ELLIPSIS)? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    writer.write_char_bounded('"')
}

fn write_escaped_string_code<W: fmt::Write + ?Sized>(
    code: u32,
    multibyte: bool,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    if !multibyte && code >= 0x80 {
        return writer.write_fmt_bounded(format_args!("\\{:03o}", code & 0xFF));
    }
    let Some(ch) = char::from_u32(code) else {
        return writer.write_fmt_bounded(format_args!("\\x{{{code:X}}}"));
    };
    match ch {
        '\\' => writer.write_str_bounded("\\\\"),
        '"' => writer.write_str_bounded("\\\""),
        '\n' => writer.write_str_bounded("\\n"),
        '\r' => writer.write_str_bounded("\\r"),
        '\t' => writer.write_str_bounded("\\t"),
        ch if ch.is_control() => writer.write_fmt_bounded(format_args!("\\{:03o}", code)),
        _ => writer.write_char_bounded(ch),
    }
}

fn write_visit_limit_marker<W: fmt::Write + ?Sized>(
    outcome: &VisitOutcome<'_>,
    writer: &mut BoundedFmtWriter<'_, W>,
) -> Result<EmitControl, fmt::Error> {
    match outcome {
        VisitOutcome::Cycle => writer.write_str_bounded("#<cycle>"),
        VisitOutcome::Shared => writer.write_str_bounded("#<shared>"),
        VisitOutcome::DepthLimit => writer.write_str_bounded("#"),
        VisitOutcome::NodeLimit => writer.write_str_bounded(TRUNCATION_ELLIPSIS),
        VisitOutcome::Enter(_) => Ok(EmitControl::Continue),
    }
}

fn write_bounded_cons<W: fmt::Write + ?Sized>(
    head: Value,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    let head_key = head.bits() as u64;
    let mut guard = match traversal.enter_container(head_key) {
        VisitOutcome::Enter(guard) => guard,
        other => return write_visit_limit_marker(&other, writer),
    };

    if writer.write_char_bounded('(')? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }

    let max_len = guard.budget.max_length;
    let mut cursor = head;
    let mut count = 0usize;

    loop {
        if count > 0 && writer.write_char_bounded(' ')? == EmitControl::Stop {
            return Ok(EmitControl::Stop);
        }
        if count >= max_len {
            if writer.write_str_bounded(TRUNCATION_ELLIPSIS)? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            break;
        }
        let car = cursor.cons_car();
        if write_diagnostic_value(&car, writer, &mut guard)? == EmitControl::Stop {
            return Ok(EmitControl::Stop);
        }
        count += 1;

        let cdr = cursor.cons_cdr();
        if cdr.is_nil() {
            break;
        }
        if !cdr.is_cons() {
            if writer.write_str_bounded(" . ")? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            if write_diagnostic_value(&cdr, writer, &mut guard)? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            break;
        }

        let cdr_key = cdr.bits() as u64;
        if guard.active.contains(&cdr_key) {
            if writer.write_str_bounded(" . #<cycle>")? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            break;
        }
        if guard.visited.contains(&cdr_key) {
            if writer.write_str_bounded(" . #<shared>")? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            break;
        }
        if guard.nodes >= guard.budget.max_nodes {
            if writer.write_str_bounded(" ...")? == EmitControl::Stop {
                return Ok(EmitControl::Stop);
            }
            break;
        }
        guard.visited.insert(cdr_key);
        guard.active.push(cdr_key);
        guard.nodes += 1;
        cursor = cdr;
    }

    writer.write_char_bounded(')')
}

fn write_bounded_vector<W: fmt::Write + ?Sized>(
    value: &Value,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    let mut guard = match traversal.enter_container(value.bits() as u64) {
        VisitOutcome::Enter(guard) => guard,
        other => return write_visit_limit_marker(&other, writer),
    };
    let Some(items) = value.as_vector_data() else {
        return writer.write_str_bounded("#<vector>");
    };
    if writer.write_char_bounded('[')? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    if write_value_sequence(items.iter(), " ", writer, &mut guard)? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    writer.write_char_bounded(']')
}

fn write_bounded_record<W: fmt::Write + ?Sized>(
    value: &Value,
    writer: &mut BoundedFmtWriter<'_, W>,
    traversal: &mut DiagnosticTraversal,
) -> Result<EmitControl, fmt::Error> {
    let mut guard = match traversal.enter_container(value.bits() as u64) {
        VisitOutcome::Enter(guard) => guard,
        other => return write_visit_limit_marker(&other, writer),
    };
    let Some(items) = value.as_record_data() else {
        return writer.write_str_bounded("#<record>");
    };
    if writer.write_str_bounded("#s(")? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    if write_value_sequence(items.iter(), " ", writer, &mut guard)? == EmitControl::Stop {
        return Ok(EmitControl::Stop);
    }
    writer.write_char_bounded(')')
}

#[cfg(test)]
#[path = "tests/diagnostic_units.rs"]
mod tests;
