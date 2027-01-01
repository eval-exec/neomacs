use std::collections::{HashMap, HashSet};
use std::mem::MaybeUninit;
use std::ops::Range;
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use tree_sitter::{InputEdit, Language, Parser, Point, Query, QueryError, Tree, ffi};

use neovm_edit::buffer::{Buffer, BufferId, EmacsBytePos, EmacsByteRange};
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::intern::SymId;
pub use neovm_value::tagged::gc::{TreesitNodeId, TreesitParserId, TreesitQueryId};
use neovm_value::tagged::header::VecLikeType;
use neovm_value::value::Value;

/// Buffer identity pair `(orig, root)` captured before `kill-buffer` retires a
/// buffer so `TreeSitterManager` can detach either a whole base buffer's parser
/// list or only an indirect child's entries within its surviving base's list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct KilledBuffer {
    pub orig: BufferId,
    pub root: BufferId,
}

impl KilledBuffer {
    #[doc(hidden)]
    pub const fn new(orig: BufferId, root: BufferId) -> Self {
        Self { orig, root }
    }
}

pub(crate) const TREESIT_PARSER_TAG: &str = "treesit-parser";
pub(crate) const TREESIT_NODE_TAG: &str = "treesit-node";
pub(crate) const TREESIT_COMPILED_QUERY_TAG: &str = "treesit-compiled-query";

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) const PARSER_SLOT_TYPE: usize = 0;
pub(crate) const PARSER_SLOT_ID: usize = 1;
#[doc(hidden)]
pub const PARSER_SLOT_LANGUAGE: usize = 2;
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) const PARSER_SLOT_BUFFER: usize = 3;
#[doc(hidden)]
pub const PARSER_SLOT_TAG: usize = 4;
#[doc(hidden)]
pub const PARSER_SLOT_EMBED_LEVEL: usize = 5;
#[doc(hidden)]
pub const PARSER_SLOT_NOTIFIERS: usize = 6;
#[doc(hidden)]
pub const PARSER_SLOT_INCLUDED_RANGES: usize = 7;

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) const NODE_SLOT_TYPE: usize = 0;
pub(crate) const NODE_SLOT_ID: usize = 1;
#[doc(hidden)]
pub const NODE_SLOT_PARSER: usize = 2;
const NODE_SLOT_REPARSE_EPOCH: usize = 3;

#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) const QUERY_SLOT_TYPE: usize = 0;
pub(crate) const QUERY_SLOT_ID: usize = 1;
#[doc(hidden)]
pub const QUERY_SLOT_LANGUAGE: usize = 2;
#[doc(hidden)]
pub const QUERY_SLOT_SOURCE: usize = 3;

const _: () = {
    assert!(PARSER_SLOT_ID == neovm_value::tagged::gc::TREESIT_RECORD_ID_SLOT);
    assert!(NODE_SLOT_ID == neovm_value::tagged::gc::TREESIT_RECORD_ID_SLOT);
    assert!(QUERY_SLOT_ID == neovm_value::tagged::gc::TREESIT_RECORD_ID_SLOT);
};

/// Marker for an upper-layer owner of a dynamically loaded native library.
///
/// `neovm-text` never names `libloading`: a grammar's `tree_sitter::Language`
/// holds function pointers into the shared object, so the text layer only has
/// to keep the library alive for as long as the language is in use.  The
/// concrete owner is a core newtype over `libloading::Library` (the orphan
/// rule requires the newtype).  No methods, no downcast: retention only.
#[doc(hidden)]
pub trait RetainedNativeLibrary: Send + Sync + 'static {}

/// Keeps a caller-provided native library alive until this value is dropped.
///
/// Constructed only by the grammar loader in
/// `lisp/native/builtins/treesit.rs` (signed exact-caller row).
#[doc(hidden)]
#[allow(dead_code)] // retention only: the field is never read, only dropped
pub struct RetainedLibrary(Box<dyn RetainedNativeLibrary>);

impl RetainedLibrary {
    /// Take ownership of a live native library.
    ///
    /// Sole caller: the treesit grammar loader.  Dropping the returned value
    /// unloads the library, so it must outlive every `Language` created from
    /// it (see `LoadedLanguage`'s field order).
    #[doc(hidden)]
    pub fn from_native_library(library: Box<dyn RetainedNativeLibrary>) -> Self {
        Self(library)
    }
}

#[doc(hidden)]
pub struct LoadedLanguage {
    pub(crate) language: Language,
    pub(crate) filename: Option<ForeignBytes>,
    // Kept last so the language (whose function pointers live in the loaded
    // library) drops before the library unloads.
    pub(crate) _library: Option<RetainedLibrary>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
pub struct LineColCache {
    pub(crate) line: i64,
    pub(crate) col: i64,
    pub(crate) bytepos: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct SourceByteRange {
    start: usize,
    end: usize,
}

/// GNU `TREESIT_TS_POINT_1_0` (`src/treesit.c`), deliberately distinct from
/// the real first-byte coordinate `(0, 0)`.
const TREESIT_TS_POINT_1_0: Point = Point { row: 1, column: 0 };

/// Version of a buffer's *text*, as a parser sees it.
///
/// Tree-sitter does not consume text properties, so GNU's `chars_modiff`
/// rather than the broader buffer modification tick is the correct content
/// version.
///
/// The buffer restriction is deliberately **not** part of this identity.  A
/// parser's own view of the buffer is tracked separately, on its tree
/// ([`ParsedTree::visible`]), exactly as GNU keeps `visible_beg`/`visible_end`
/// on the parser (`src/treesit.h:98-118`); narrowing therefore moves a tree's
/// window instead of invalidating the tree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct ParserInputRevision {
    chars_modified_tick: i64,
}

impl ParserInputRevision {
    #[doc(hidden)]
    pub fn for_buffer(buffer: &Buffer) -> Self {
        Self {
            chars_modified_tick: buffer.chars_modified_tick(),
        }
    }

    #[doc(hidden)]
    pub const fn for_killed_buffer() -> Self {
        Self {
            chars_modified_tick: 0,
        }
    }
}

/// A parse tree together with the buffer byte window its offsets are relative
/// to.
///
/// GNU keeps that window on the parser as `visible_beg`/`visible_end`
/// (`src/treesit.h:98-118`) and never lets it drift: every recorded change is
/// clipped into it (`treesit_record_change_1`, `src/treesit.c:1503-1560`) and
/// every reparse first reconciles it with the buffer's restriction by editing
/// the tree (`treesit_sync_visible_region`, `src/treesit.c:1626-1740`).
///
/// Pairing the window with the tree makes a tree whose frame is unknown
/// unrepresentable, which is what lets `treesit_ensure_parsed`
/// (`src/treesit.c:1901-1949`) hand the previous tree back to tree-sitter on
/// every reparse -- and therefore what keeps the whole-buffer affected range
/// (`treesit_get_affected_ranges`, `src/treesit.c:1857-1880`) to the one case
/// GNU uses it for: a parser that has never parsed.
#[doc(hidden)]
pub struct ParsedTree {
    tree: Tree,
    visible: EmacsByteRange,
}

impl ParsedTree {
    #[doc(hidden)]
    pub(crate) const fn new(tree: Tree, visible: EmacsByteRange) -> Self {
        Self { tree, visible }
    }

    /// Crate-private. Other crates must not see a `&Tree`: `Tree::clone` is
    /// public, and an uncounted copy shares the root that an in-place edit
    /// rewrites.
    pub(crate) const fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Uncounted `ts_tree_copy`. Reparse and the in-walk edit snapshot are
    /// the only callers, and both drop the copy before returning. A walk
    /// uses [`ParserEntry::walk_clone`], which counts the extra owner.
    pub(crate) fn clone_tree(&self) -> Tree {
        self.tree.clone()
    }

    #[doc(hidden)]
    pub const fn visible(&self) -> EmacsByteRange {
        self.visible
    }

    /// The only `ts_tree_edit` on a parser tree. Callers go through
    /// [`TreeSitterManager::apply_parser_edits`], which bumps `generation`
    /// and, while a walk clone is alive, remaps published nodes.
    fn edit_tree(&mut self, edit: &InputEdit) {
        self.tree.edit(edit);
    }

    fn set_visible(&mut self, visible: EmacsByteRange) {
        self.visible = visible;
    }

    /// Edits that move this tree's window onto BUFFER's restriction, GNU
    /// `treesit_sync_visible_region` (`src/treesit.c:1626-1740`).
    ///
    /// `None` means the window already matches. The edits are not applied
    /// here: a direct `ts_tree_edit` would skip the node remap.
    fn plan_visible_sync(
        &self,
        buffer: &Buffer,
        tracking: ParserPointTracking,
    ) -> Option<(Vec<InputEdit>, EmacsByteRange)> {
        let accessible = buffer.accessible_emacs_byte_range();
        if self.visible == accessible {
            return None;
        }
        let (begv, zv) = (accessible.start(), accessible.end());
        let mut visible = self.visible;
        let mut edits = Vec::new();

        // 1. Make sure visible.start <= BEGV: tree-sitter sees an insertion at
        //    the beginning.
        if visible.start() > begv {
            let new_end = visible.start().get() - begv.get();
            let new_end_position = parser_point_at(buffer, begv, visible.start(), tracking);
            edits.push(InputEdit {
                start_byte: 0,
                old_end_byte: 0,
                new_end_byte: new_end,
                start_position: TREESIT_TS_POINT_1_0,
                old_end_position: TREESIT_TS_POINT_1_0,
                new_end_position,
            });
            visible = EmacsByteRange::new(begv, visible.end());
        }

        // 2. Make sure visible.end = ZV: an insertion or a deletion at the end.
        let visible_start = visible.start();
        if visible.end() < zv {
            let old_end = visible.end().get() - visible_start.get();
            let start_position = parser_point_at(buffer, visible_start, visible.end(), tracking);
            let new_end_position = parser_point_at(buffer, visible_start, zv, tracking);
            edits.push(InputEdit {
                start_byte: old_end,
                old_end_byte: old_end,
                new_end_byte: zv.get() - visible_start.get(),
                start_position,
                old_end_position: start_position,
                new_end_position,
            });
            visible = EmacsByteRange::new(visible_start, zv);
        } else if visible.end() > zv {
            let start = zv.get().saturating_sub(visible_start.get());
            let start_position = parser_point_at(buffer, visible_start, zv, tracking);
            let old_end_position = parser_point_at(buffer, visible_start, visible.end(), tracking);
            edits.push(InputEdit {
                start_byte: start,
                old_end_byte: visible.end().get() - visible_start.get(),
                new_end_byte: start,
                start_position,
                old_end_position,
                new_end_position: start_position,
            });
            visible = EmacsByteRange::new(visible_start, zv);
        }

        // 3. Make sure visible.start = BEGV: a deletion at the beginning.
        if visible.start() < begv {
            let old_end = begv.get() - visible.start().get();
            let old_end_position = parser_point_at(buffer, visible.start(), begv, tracking);
            edits.push(InputEdit {
                start_byte: 0,
                old_end_byte: old_end,
                new_end_byte: 0,
                start_position: TREESIT_TS_POINT_1_0,
                old_end_position,
                new_end_position: TREESIT_TS_POINT_1_0,
            });
            visible = EmacsByteRange::new(begv, visible.end());
        }

        debug_assert_eq!(visible, accessible);
        Some((edits, visible))
    }
}

/// Whether a parser's tree can be reused, incrementally reparsed, or must be
/// rebuilt.  Keeping this separate from `generation` prevents a buffer edit
/// revision from being confused with the generation used to invalidate Lisp
/// node handles.
///
/// GNU carries a single `need_reparse` bit (`src/treesit.h`) because every
/// text change reaches `treesit_record_change`.  `Clean`/`ReparsePending` are
/// that bit; the extra `FullReparseRequired` state exists only for a text
/// change that never reached [`TreeSitterManager::finish_buffer_edit`], where
/// the tree's window is no longer known to describe the buffer and reusing it
/// would corrupt the parse rather than merely widen a range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ParserFreshness {
    Unparsed,
    Clean(ParserInputRevision),
    /// The tree is in sync with the buffer (every change since the last parse
    /// was applied to it) and a reparse is due -- GNU `need_reparse`.
    ReparsePending(ParserInputRevision),
    FullReparseRequired,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ParserReparseKind {
    Incremental,
    Full,
}

impl ParserFreshness {
    #[doc(hidden)]
    pub fn reparse_kind(&mut self, current: ParserInputRevision) -> Option<ParserReparseKind> {
        match *self {
            Self::Clean(parsed) if parsed == current => None,
            Self::ReparsePending(edited) if edited == current => {
                Some(ParserReparseKind::Incremental)
            }
            Self::Unparsed => Some(ParserReparseKind::Full),
            Self::Clean(_) | Self::ReparsePending(_) | Self::FullReparseRequired => {
                *self = Self::FullReparseRequired;
                Some(ParserReparseKind::Full)
            }
        }
    }

    /// GNU sets `need_reparse` when a parser's window had to move onto a new
    /// buffer restriction (`src/treesit.c:1654-1656`).  The tree itself was
    /// moved with it, so this is a pending reparse, never an invalidation.
    fn note_window_moved(&mut self, current: ParserInputRevision) {
        if let Self::Clean(revision) = *self
            && revision == current
        {
            *self = Self::ReparsePending(revision);
        }
    }

    fn accepts_incremental_edit(self, old: ParserInputRevision) -> bool {
        matches!(
            self,
            Self::Clean(revision) | Self::ReparsePending(revision)
                if revision == old
        )
    }
}

impl SourceByteRange {
    #[doc(hidden)]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    #[doc(hidden)]
    pub const fn start(self) -> usize {
        self.start
    }

    #[doc(hidden)]
    pub const fn end(self) -> usize {
        self.end
    }
}

/// Explicit lifecycle state of a [`ParserEntry`].
///
/// Mirrors GNU Emacs's split between membership in `BVAR(buf, ts_parser_list)`
/// (which roots the parser and exposes it to buffer-scoped operations) and the
/// `Lisp_TS_Parser::deleted` flag (`src/treesit.c:2446-2463`, `2882-2885`,
/// `src/buffer.c:2147`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ParserState {
    /// Attached to `live_parsers_by_buffer[orig_buffer_id]`. Rooted by
    /// `TreeSitterManager::roots()`, visible to `treesit-parser-list`,
    /// reusable by `treesit-parser-create`, and updated on buffer edits.
    Attached,
    /// Detached from its buffer's parser list (`treesit-parse-string` or
    /// `kill-buffer`). Not rooted by the buffer, not explicitly deleted.
    Detached,
    /// Explicitly deleted via `treesit-parser-delete`. Detached from its
    /// buffer's parser list and not rooted; retained only while Lisp still
    /// holds the parser or one of its nodes until GC reclaims it.
    Deleted,
}

#[doc(hidden)]
pub struct ParserEntry {
    pub(crate) value: Value,
    pub(crate) orig_buffer_id: BufferId,
    pub(crate) root_buffer_id: BufferId,
    pub(crate) language: SymId,
    pub(crate) tag: Value,
    pub(crate) parser: Parser,
    pub(crate) tree: Option<ParsedTree>,
    pub(crate) freshness: ParserFreshness,
    pub(crate) generation: u64,
    /// Advances only when a reparse replaces the tree. Lisp node handles
    /// compare this, matching GNU's parser timestamp (`src/treesit.c:1941`).
    /// `generation` also advances on a buffer edit and stays the query `:pred`
    /// check.
    pub(crate) reparse_epoch: u64,
    /// Live walk clones. An edit snapshots only while this is non-zero.
    pub(crate) walk_clones: Arc<AtomicU32>,
    pub(crate) need_to_gc_buffer: bool,
    pub(crate) state: ParserState,
    pub(crate) tracking_linecol: bool,
    pub(crate) last_changed_ranges: Vec<SourceByteRange>,
    /// Node registry IDs currently owned by this parser so reparsing, walk
    /// remapping, and GC reclamation are O(nodes of this parser), never O(all
    /// nodes in the session).
    pub(crate) node_ids: HashSet<TreesitNodeId>,
}

#[doc(hidden)]
pub struct NodeEntry {
    pub(crate) parser_id: TreesitParserId,
    pub(crate) raw: tree_sitter::ffi::TSNode,
    pub(crate) reparse_epoch: u64,
}

#[doc(hidden)]
pub struct QueryEntry {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    pub(crate) language: SymId,
    pub(crate) compiled: Option<EmacsQuery>,
}

/// One argument in a tree-sitter query predicate.
///
/// GNU Emacs deliberately interprets these itself instead of adopting the
/// Rust binding's predicate rules.  Keeping the raw distinction lets the
/// builtin layer implement GNU's accepted argument orders for `eq?`,
/// `match?`, and `pred?`.
#[derive(Clone, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum QueryPredicateArg {
    Capture(u32),
    String(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub struct QueryPredicate {
    pub(crate) steps: Vec<QueryPredicateArg>,
}

#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct RawQueryCapture {
    pub(crate) index: u32,
    pub(crate) node: ffi::TSNode,
}

#[derive(Clone)]
#[doc(hidden)]
pub struct RawQueryMatch {
    pub(crate) pattern_index: usize,
    pub(crate) captures: Vec<RawQueryCapture>,
}

/// An owning wrapper around `TSQuery` which intentionally bypasses the Rust
/// binding's built-in predicate validation and filtering.
///
/// GNU Emacs accepts predicate forms that the Rust wrapper rejects (notably
/// regex-first `#match?`) and evaluates them with Emacs Lisp semantics.  The
/// raw C query API preserves those predicate steps for the builtin layer.
#[doc(hidden)]
pub struct EmacsQuery {
    raw: NonNull<ffi::TSQuery>,
    language: Language,
    capture_names: Vec<String>,
    predicates: Vec<Vec<QueryPredicate>>,
}

impl EmacsQuery {
    #[doc(hidden)]
    pub fn new(language: &Language, source: &str) -> Result<Self, QueryError> {
        let raw = NonNull::new(Query::new_raw(language, source)?)
            .expect("tree-sitter returned a null query without an error");
        let mut query = Self {
            raw,
            language: language.clone(),
            capture_names: Vec::new(),
            predicates: Vec::new(),
        };
        query.capture_names = query.read_capture_names();
        query.predicates = query.read_predicates();
        Ok(query)
    }

    #[doc(hidden)]
    pub fn language(&self) -> &Language {
        &self.language
    }

    #[doc(hidden)]
    pub fn capture_names(&self) -> &[String] {
        &self.capture_names
    }

    #[doc(hidden)]
    pub fn predicates(&self) -> &[Vec<QueryPredicate>] {
        &self.predicates
    }

    /// Execute this compiled query against `node` within `byte_range`.
    ///
    /// # Safety
    /// `node` must be a valid `TSNode` belonging to a live `TSTree` parsed with
    /// `self.language()` that remains alive and unmutated for the duration of
    /// this call.
    #[doc(hidden)]
    pub unsafe fn matches(
        &self,
        node: ffi::TSNode,
        byte_range: Option<Range<usize>>,
    ) -> Result<Vec<RawQueryMatch>, &'static str> {
        // SAFETY: `self.raw` is a live `TSQuery` owned by `self` for the
        // duration of `&self`, the caller guarantees `node` belongs to a live,
        // unmutated tree, and `cursor` is dropped before `matches` returns.
        let cursor = unsafe { RawQueryCursor::new(self.raw, node, byte_range) }?;
        let mut matches = Vec::new();
        loop {
            let mut raw_match = MaybeUninit::<ffi::TSQueryMatch>::uninit();
            if !unsafe {
                ffi::ts_query_cursor_next_match(cursor.raw.as_ptr(), raw_match.as_mut_ptr())
            } {
                break;
            }
            // SAFETY: tree-sitter returned true and initialized `raw_match`.
            matches.push(unsafe { copy_raw_query_match(raw_match.assume_init_ref()) });
        }
        Ok(matches)
    }

    fn read_capture_names(&self) -> Vec<String> {
        let count = unsafe { ffi::ts_query_capture_count(self.raw.as_ptr()) };
        (0..count)
            .map(|index| unsafe { query_text(self.raw, index, ffi::ts_query_capture_name_for_id) })
            .collect()
    }

    fn read_predicates(&self) -> Vec<Vec<QueryPredicate>> {
        let pattern_count = unsafe { ffi::ts_query_pattern_count(self.raw.as_ptr()) };
        (0..pattern_count)
            .map(|pattern_index| {
                let mut step_count = 0u32;
                let raw_steps = unsafe {
                    ffi::ts_query_predicates_for_pattern(
                        self.raw.as_ptr(),
                        pattern_index,
                        &mut step_count,
                    )
                };
                let steps = if step_count == 0 {
                    &[][..]
                } else {
                    // SAFETY: the query owns this array, which remains valid
                    // for the duration of this immutable borrow.
                    unsafe { std::slice::from_raw_parts(raw_steps, step_count as usize) }
                };
                steps
                    .split(|step| step.type_ == ffi::TSQueryPredicateStepTypeDone)
                    .filter(|predicate| !predicate.is_empty())
                    .map(|predicate| QueryPredicate {
                        steps: predicate
                            .iter()
                            .filter_map(|step| match step.type_ {
                                ffi::TSQueryPredicateStepTypeCapture => {
                                    Some(QueryPredicateArg::Capture(step.value_id))
                                }
                                ffi::TSQueryPredicateStepTypeString => {
                                    Some(QueryPredicateArg::String(unsafe {
                                        query_text(
                                            self.raw,
                                            step.value_id,
                                            ffi::ts_query_string_value_for_id,
                                        )
                                    }))
                                }
                                _ => None,
                            })
                            .collect(),
                    })
                    .collect()
            })
            .collect()
    }
}

impl Drop for EmacsQuery {
    fn drop(&mut self) {
        unsafe { ffi::ts_query_delete(self.raw.as_ptr()) }
    }
}

// The underlying tree-sitter query is immutable after construction, matching
// the guarantees of the crate's high-level `Query` wrapper.
unsafe impl Send for EmacsQuery {}
unsafe impl Sync for EmacsQuery {}

struct RawQueryCursor {
    raw: NonNull<ffi::TSQueryCursor>,
}

impl RawQueryCursor {
    /// # Safety
    /// `query` must point to a live `TSQuery` that outlives the returned
    /// `RawQueryCursor`, and `node` must belong to a live tree compatible with
    /// that query.
    unsafe fn new(
        query: NonNull<ffi::TSQuery>,
        node: ffi::TSNode,
        byte_range: Option<Range<usize>>,
    ) -> Result<Self, &'static str> {
        let raw = NonNull::new(unsafe { ffi::ts_query_cursor_new() })
            .expect("tree-sitter failed to allocate a query cursor");
        let cursor = Self { raw };
        if let Some(range) = byte_range {
            let start = u32::try_from(range.start)
                .map_err(|_| "tree-sitter query range exceeds 32-bit byte offsets")?;
            let end = u32::try_from(range.end)
                .map_err(|_| "tree-sitter query range exceeds 32-bit byte offsets")?;
            if !unsafe { ffi::ts_query_cursor_set_byte_range(cursor.raw.as_ptr(), start, end) } {
                return Err("invalid tree-sitter query byte range");
            }
        }
        unsafe { ffi::ts_query_cursor_exec(cursor.raw.as_ptr(), query.as_ptr(), node) };
        Ok(cursor)
    }
}

impl Drop for RawQueryCursor {
    fn drop(&mut self) {
        unsafe { ffi::ts_query_cursor_delete(self.raw.as_ptr()) }
    }
}

unsafe fn query_text(
    query: NonNull<ffi::TSQuery>,
    index: u32,
    getter: unsafe extern "C" fn(*const ffi::TSQuery, u32, *mut u32) -> *const std::ffi::c_char,
) -> String {
    let mut length = 0u32;
    let ptr = unsafe { getter(query.as_ptr(), index, &mut length) }.cast::<u8>();
    if length == 0 {
        return String::new();
    }
    // SAFETY: tree-sitter returns `length` bytes owned by the live query.
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, length as usize) })
        .into_owned()
}

unsafe fn copy_raw_query_match(raw: &ffi::TSQueryMatch) -> RawQueryMatch {
    let captures = if raw.capture_count == 0 {
        Vec::new()
    } else {
        // SAFETY: this is copied before advancing the query cursor, while the
        // match's capture array is still valid.
        unsafe { std::slice::from_raw_parts(raw.captures, raw.capture_count as usize) }
            .iter()
            .map(|capture| RawQueryCapture {
                index: capture.index,
                node: capture.node,
            })
            .collect()
    };
    RawQueryMatch {
        pattern_index: raw.pattern_index as usize,
        captures,
    }
}

/// A buffer change in progress, recorded in **absolute** buffer bytes.
///
/// GNU's `treesit_record_change_1` (`src/treesit.c:1503-1560`) receives
/// absolute byte positions and clips them into each parser's own window, so
/// the buffer's restriction at the moment of the edit never enters the
/// arithmetic.  That is what makes an edit inside `comment-with-narrowing`
/// (`lisp/newcomment.el:1094-1112`) an ordinary incremental edit.
struct PendingBufferEdit {
    content_revision: ParserInputRevision,
    point_tracking: ParserPointTracking,
    start_byte: EmacsBytePos,
    old_end_byte: EmacsBytePos,
    /// Pre-edit tree coordinates of the clipped endpoints, one entry per
    /// parser that holds a tree, because each parser clips into its own
    /// window.  GNU derives the same points from per-parser
    /// `visi_beg_linecol` (`src/treesit.c:1543-1560`); measuring them here,
    /// while the old text is still present, is the same value without the
    /// incremental line/column bookkeeping.
    points: Vec<PendingEditPoints>,
}

struct PendingEditPoints {
    parser_id: TreesitParserId,
    start: Point,
    old_end: Point,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ParserPointTracking {
    BytesOnly,
    LineAndColumn,
}

/// The edit as one parser's tree sees it: tree-relative offsets plus the
/// window the tree covers afterwards.  GNU computes both in the same block
/// (`src/treesit.c:1420-1457`).
struct TreeRelativeEdit {
    edit: InputEdit,
    new_visible: EmacsByteRange,
}

impl PendingBufferEdit {
    fn for_buffer(
        buffer: &Buffer,
        byte_range: EmacsByteRange,
        point_tracking: ParserPointTracking,
        windows: impl Iterator<Item = (TreesitParserId, EmacsByteRange)>,
    ) -> Self {
        let points = if point_tracking == ParserPointTracking::LineAndColumn {
            windows
                .map(|(parser_id, visible)| PendingEditPoints {
                    parser_id,
                    start: parser_point_at(
                        buffer,
                        visible.start(),
                        clamp_into(byte_range.start(), visible),
                        point_tracking,
                    ),
                    old_end: parser_point_at(
                        buffer,
                        visible.start(),
                        clamp_into(byte_range.end(), visible),
                        point_tracking,
                    ),
                })
                .collect()
        } else {
            Vec::new()
        };
        Self {
            content_revision: ParserInputRevision::for_buffer(buffer),
            point_tracking,
            start_byte: byte_range.start(),
            old_end_byte: byte_range.end(),
            points,
        }
    }

    /// Express this change in one parser's tree coordinates, GNU
    /// `treesit_record_change_1` (`src/treesit.c:1420-1457`).
    fn for_window(
        &self,
        buffer: &Buffer,
        parser_id: TreesitParserId,
        visible: EmacsByteRange,
        new_end: EmacsBytePos,
    ) -> TreeRelativeEdit {
        let base = visible.start().get();
        let start_offset = clamp_into(self.start_byte, visible).get() - base;
        let old_end_offset = clamp_into(self.old_end_byte, visible).get() - base;
        // GNU deliberately leaves NEW_END unclipped above the window: inserting
        // into a narrowed region grows that region (Bug#61369).
        let new_end_offset = new_end.max(visible.start()).get() - base;

        // Move the window with the text that shifted it (GNU
        // `visi_beg_delta`, `src/treesit.c:1439-1453`).
        let (old_end, new_end_abs) = (self.old_end_byte.get(), new_end.get());
        let visi_beg_delta: i64 = if old_end > new_end_abs {
            base.min(new_end_abs) as i64 - base.min(old_end) as i64
        } else if old_end < base {
            new_end_abs as i64 - old_end as i64
        } else {
            0
        };
        let new_base = (base as i64 + visi_beg_delta).max(0) as usize;
        let new_visible_end = (visible.end().get() as i64 + visi_beg_delta + new_end_offset as i64
            - old_end_offset as i64)
            .max(new_base as i64) as usize;

        let (start_position, old_end_position) = self
            .points
            .iter()
            .find(|points| points.parser_id == parser_id)
            .map_or((TREESIT_TS_POINT_1_0, TREESIT_TS_POINT_1_0), |points| {
                (points.start, points.old_end)
            });

        TreeRelativeEdit {
            edit: InputEdit {
                start_byte: start_offset,
                old_end_byte: old_end_offset,
                new_end_byte: new_end_offset,
                start_position,
                old_end_position,
                new_end_position: parser_point_at(
                    buffer,
                    EmacsBytePos::new(new_base),
                    new_end,
                    self.point_tracking,
                ),
            },
            new_visible: EmacsByteRange::from_usize(new_base, new_visible_end),
        }
    }
}

fn clamp_into(pos: EmacsBytePos, range: EmacsByteRange) -> EmacsBytePos {
    pos.max(range.start()).min(range.end())
}

/// Owns one `ts_tree_copy` and the parser's live-walk count.
///
/// The tree is not `Clone`. Another copy would share the root without being
/// counted, and the next edit would rewrite that root in place.
#[doc(hidden)]
pub struct WalkClone {
    tree: Tree,
    live: Arc<AtomicU32>,
}

impl Drop for WalkClone {
    fn drop(&mut self) {
        self.live.fetch_sub(1, Ordering::Release);
    }
}

impl WalkClone {
    #[doc(hidden)]
    pub fn root_node(&self) -> tree_sitter::Node<'_> {
        self.tree.root_node()
    }
}

#[derive(Default)]
#[doc(hidden)]
pub struct TreeSitterManager {
    next_parser_id: u64,
    next_node_id: u64,
    next_query_id: u64,
    next_parse_string_buffer_id: u64,
    loaded_languages: HashMap<SymId, LoadedLanguage>,
    parsers: HashMap<TreesitParserId, ParserEntry>,
    /// Per-root-buffer index of currently attached live parsers in creation
    /// order (oldest first; `.iter().rev()` yields GNU `BVAR(base_buffer,
    /// ts_parser_list)` newest-first order). Indirect buffers share their base
    /// buffer's entry, matching GNU `src/treesit.c:1382-1385`, `2441`, `2504`.
    /// Keys are pruned when their list becomes empty so dead/idle buffers never
    /// accumulate in the index.
    live_parsers_by_root_buffer: HashMap<BufferId, Vec<TreesitParserId>>,
    nodes: HashMap<TreesitNodeId, NodeEntry>,
    queries: HashMap<TreesitQueryId, QueryEntry>,
    linecol_tracking_buffers: HashSet<BufferId>,
    linecol_caches: HashMap<BufferId, LineColCache>,
    pending_edits: HashMap<BufferId, PendingBufferEdit>,
}

impl TreeSitterManager {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            next_parser_id: 1,
            next_node_id: 1,
            next_query_id: 1,
            next_parse_string_buffer_id: 1,
            loaded_languages: HashMap::new(),
            parsers: HashMap::new(),
            live_parsers_by_root_buffer: HashMap::new(),
            nodes: HashMap::new(),
            queries: HashMap::new(),
            linecol_tracking_buffers: HashSet::new(),
            linecol_caches: HashMap::new(),
            pending_edits: HashMap::new(),
        }
    }

    /// Replace the parser tree. The previous tree is cloned only here, for
    /// `ts_parser_parse` to diff against, and dropped before return. That
    /// copy is not a walk.
    ///
    /// `TreeSitterManager` owns raw `TSNode` invalidation: replacing
    /// `parser.tree` frees the previous `TSTree`, so this method bumps
    /// `reparse_epoch` and clears all `self.nodes` entries for `parser_id`
    /// atomically before returning. `finish_buffer_edit`'s
    /// `BufferEditAction::Invalidate` also clears raw entries for safety,
    /// but only an actual reparse advances `reparse_epoch`.
    ///
    /// The callback type matches `Parser::parse_with_options` so a slice
    /// borrowed from the caller's buffer stays a concrete `T`, not a
    /// higher-ranked `&[u8]`.
    #[doc(hidden)]
    pub fn reparse_parser<T, F>(
        &mut self,
        parser_id: TreesitParserId,
        visible: EmacsByteRange,
        revision: ParserInputRevision,
        incremental: bool,
        collect_changes: bool,
        read: &mut F,
    ) -> Result<Vec<SourceByteRange>, ()>
    where
        T: AsRef<[u8]>,
        F: FnMut(usize, Point) -> T,
    {
        let Some(parser) = self.parsers.get_mut(&parser_id) else {
            return Err(());
        };
        let old_tree = if incremental {
            parser.tree.as_ref().map(ParsedTree::clone_tree)
        } else {
            None
        };
        let tree = parser
            .parser
            .parse_with_options(read, old_tree.as_ref(), None)
            .ok_or(())?;
        let changed_ranges = if !collect_changes {
            Vec::new()
        } else if let Some(old_tree) = old_tree.as_ref() {
            old_tree
                .changed_ranges(&tree)
                .map(|range| SourceByteRange::new(range.start_byte, range.end_byte))
                .collect()
        } else if visible.is_empty() {
            Vec::new()
        } else {
            vec![SourceByteRange::new(0, visible.len().get())]
        };
        parser.tree = Some(ParsedTree::new(tree, visible));
        parser.freshness = ParserFreshness::Clean(revision);
        parser.generation = parser.generation.saturating_add(1);
        parser.reparse_epoch = parser.reparse_epoch.saturating_add(1);
        if collect_changes {
            parser.last_changed_ranges = changed_ranges.clone();
        }
        self.clear_nodes_for_parser(parser_id);
        Ok(changed_ranges)
    }

    /// Trace every native Value owner attached to a live buffer's parser list,
    /// mirroring GNU's `BVAR(buf, ts_parser_list)` ownership. Detached and
    /// deleted parsers are intentionally NOT rooted here so GC can sweep and
    /// reclaim them once Lisp drops its last reference to the parser and its
    /// nodes. Both the serial census and stopped World walk use this list.
    #[doc(hidden)]
    pub fn roots(&self) -> Vec<Value> {
        self.live_parsers_by_root_buffer
            .values()
            .flatten()
            .filter_map(|id| self.parsers.get(id))
            .flat_map(|entry| {
                debug_assert_eq!(entry.state, ParserState::Attached);
                [entry.value, entry.tag]
            })
            .chain(
                self.loaded_languages
                    .keys()
                    .copied()
                    .map(Value::from_sym_id),
            )
            .collect()
    }

    #[doc(hidden)]
    pub fn next_parse_string_buffer_id(&mut self) -> u64 {
        let id = self.next_parse_string_buffer_id.max(1);
        self.next_parse_string_buffer_id = id.saturating_add(1);
        id
    }

    #[doc(hidden)]
    pub fn parser_count(&self) -> usize {
        self.parsers.len()
    }

    #[doc(hidden)]
    pub fn live_parser_count(&self) -> usize {
        self.live_parsers_by_root_buffer
            .values()
            .map(Vec::len)
            .sum()
    }

    #[doc(hidden)]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    #[doc(hidden)]
    pub fn query_count(&self) -> usize {
        self.queries.len()
    }

    #[doc(hidden)]
    pub fn loaded_language(&self, key: SymId) -> Option<(Language, Option<ForeignBytes>)> {
        self.loaded_languages
            .get(&key)
            .map(|loaded| (loaded.language.clone(), loaded.filename.clone()))
    }

    #[doc(hidden)]
    pub fn cache_loaded_language(&mut self, key: SymId, loaded: LoadedLanguage) {
        self.loaded_languages.entry(key).or_insert(loaded);
    }

    #[doc(hidden)]
    pub fn find_reusable_parser(
        &self,
        root_buffer_id: BufferId,
        orig_buffer_id: BufferId,
        language: SymId,
        tag: Value,
    ) -> Option<Value> {
        let ids = self.live_parsers_by_root_buffer.get(&root_buffer_id)?;
        ids.iter()
            .rev()
            .filter_map(|id| self.parsers.get(id))
            .find(|entry| {
                entry.state == ParserState::Attached
                    && entry.orig_buffer_id == orig_buffer_id
                    && entry.language == language
                    && entry.tag == tag
            })
            .map(|entry| entry.value)
    }

    #[allow(clippy::too_many_arguments)] // parser registry stores the full GNU-visible parser identity
    #[doc(hidden)]
    pub fn insert_parser(
        &mut self,
        value: Value,
        orig_buffer_id: BufferId,
        root_buffer_id: BufferId,
        language: SymId,
        tag: Value,
        parser: Parser,
        tracking_linecol: bool,
    ) -> TreesitParserId {
        let raw_id = self.next_parser_id.max(1);
        self.next_parser_id = raw_id.saturating_add(1);
        let id = TreesitParserId::new(raw_id).expect("next_parser_id is non-zero");
        self.parsers.insert(
            id,
            ParserEntry {
                value,
                orig_buffer_id,
                root_buffer_id,
                language,
                tag,
                parser,
                tree: None,
                freshness: ParserFreshness::Unparsed,
                generation: 0,
                reparse_epoch: 0,
                walk_clones: Arc::new(AtomicU32::new(0)),
                need_to_gc_buffer: false,
                state: ParserState::Attached,
                tracking_linecol,
                last_changed_ranges: Vec::new(),
                node_ids: HashSet::new(),
            },
        );
        self.live_parsers_by_root_buffer
            .entry(root_buffer_id)
            .or_default()
            .push(id);
        id
    }

    fn unindex_live_parser(&mut self, root_buffer_id: BufferId, parser_id: TreesitParserId) {
        if let Some(ids) = self.live_parsers_by_root_buffer.get_mut(&root_buffer_id) {
            ids.retain(|&id| id != parser_id);
            if ids.is_empty() {
                self.live_parsers_by_root_buffer.remove(&root_buffer_id);
            }
        }
    }

    #[doc(hidden)]
    pub fn parser(&self, id: TreesitParserId) -> Option<&ParserEntry> {
        self.parsers.get(&id)
    }

    #[doc(hidden)]
    pub fn parser_mut(&mut self, id: TreesitParserId) -> Option<&mut ParserEntry> {
        self.parsers.get_mut(&id)
    }

    #[doc(hidden)]
    pub fn parser_values_for(
        &self,
        root_buffer_id: BufferId,
        orig_buffer_id: BufferId,
        language: Option<SymId>,
        tag_filter: ParserTagFilter,
    ) -> Vec<Value> {
        let Some(ids) = self.live_parsers_by_root_buffer.get(&root_buffer_id) else {
            return Vec::new();
        };
        let mut items = ids
            .iter()
            .rev()
            .filter_map(|id| {
                let entry = self.parsers.get(id)?;
                if entry.orig_buffer_id != orig_buffer_id || entry.state != ParserState::Attached {
                    return None;
                }
                if let Some(language) = language
                    && entry.language != language
                {
                    return None;
                }
                if !tag_filter.matches(entry.tag) {
                    return None;
                }
                Some(entry.value)
            })
            .collect::<Vec<_>>();
        items.shrink_to_fit();
        items
    }

    /// Detach a parser from its buffer's live parser list without marking it
    /// deleted (GNU `Ftreesit_parse_string`, `src/treesit.c:2882-2885`).
    #[doc(hidden)]
    pub fn detach_parser(&mut self, id: TreesitParserId) -> bool {
        let Some(entry) = self.parsers.get_mut(&id) else {
            return false;
        };
        let root_buffer_id = entry.root_buffer_id;
        if entry.state == ParserState::Attached {
            entry.state = ParserState::Detached;
            self.unindex_live_parser(root_buffer_id, id);
        }
        true
    }

    #[doc(hidden)]
    pub fn mark_parser_deleted(&mut self, id: TreesitParserId) -> bool {
        let Some(entry) = self.parsers.get_mut(&id) else {
            return false;
        };
        let root_buffer_id = entry.root_buffer_id;
        let was_attached = entry.state == ParserState::Attached;
        entry.state = ParserState::Deleted;
        if was_attached {
            self.unindex_live_parser(root_buffer_id, id);
        }
        true
    }

    /// Mirror GNU `Fkill_buffer` -> `reset_buffer_local_variables`
    /// (`src/buffer.c:2147`): detach every killed buffer's parsers from the
    /// live root-buffer index so dead buffers stop rooting them, and drop
    /// per-buffer linecol / pending-edit state.
    ///
    /// When a base buffer (`orig == root`) is killed, its whole root bucket
    /// and linecol/pending-edit state are dropped. When only an indirect child
    /// (`orig != root`) is killed, only that child's parsers are detached from
    /// the surviving base's bucket.
    #[doc(hidden)]
    pub fn on_buffers_killed(&mut self, killed: &[KilledBuffer]) {
        for &kb in killed {
            if kb.orig == kb.root {
                if let Some(ids) = self.live_parsers_by_root_buffer.remove(&kb.root) {
                    for id in ids {
                        if let Some(entry) = self.parsers.get_mut(&id)
                            && entry.state == ParserState::Attached
                        {
                            entry.state = ParserState::Detached;
                        }
                    }
                }
                self.linecol_tracking_buffers.remove(&kb.root);
                self.linecol_caches.remove(&kb.root);
                self.pending_edits.remove(&kb.root);
            } else if let Some(ids) = self.live_parsers_by_root_buffer.get_mut(&kb.root) {
                let mut detached = Vec::new();
                ids.retain(|id| {
                    let belongs_to_killed = self
                        .parsers
                        .get(id)
                        .is_some_and(|entry| entry.orig_buffer_id == kb.orig);
                    if belongs_to_killed {
                        detached.push(*id);
                    }
                    !belongs_to_killed
                });
                if ids.is_empty() {
                    self.live_parsers_by_root_buffer.remove(&kb.root);
                }
                for id in detached {
                    if let Some(entry) = self.parsers.get_mut(&id)
                        && entry.state == ParserState::Attached
                    {
                        entry.state = ParserState::Detached;
                    }
                }
            }
            self.linecol_tracking_buffers.remove(&kb.orig);
            self.linecol_caches.remove(&kb.orig);
            self.pending_edits.remove(&kb.orig);
        }
    }

    /// Reclaim a GC-swept parser and every remaining `NodeEntry` it owns
    /// (GNU `treesit_delete_parser`, `src/treesit.c:2097-2103`).
    ///
    /// Returns `Some(buffer_id)` when `need_to_gc_buffer` is set so the
    /// evaluator can kill the private `treesit-parse-string` scratch buffer.
    #[doc(hidden)]
    pub fn reclaim_parser(&mut self, id: TreesitParserId) -> Option<BufferId> {
        let entry = self.parsers.remove(&id)?;
        debug_assert_ne!(
            entry.state,
            ParserState::Attached,
            "attached parser {id} must be rooted while in live_parsers_by_root_buffer"
        );
        if entry.state == ParserState::Attached {
            self.unindex_live_parser(entry.root_buffer_id, id);
        }
        for node_id in entry.node_ids {
            self.nodes.remove(&node_id);
        }
        entry.need_to_gc_buffer.then_some(entry.orig_buffer_id)
    }

    /// Reclaim a GC-swept node handle from both `self.nodes` and its owning
    /// parser's node-id set in O(1).
    #[doc(hidden)]
    pub fn reclaim_node(&mut self, id: TreesitNodeId) -> bool {
        let Some(entry) = self.nodes.remove(&id) else {
            return false;
        };
        if let Some(parser) = self.parsers.get_mut(&entry.parser_id) {
            parser.node_ids.remove(&id);
        }
        true
    }

    /// Reclaim a GC-swept compiled query (GNU `treesit_delete_query`,
    /// `src/treesit.c:2106-2112`).
    #[doc(hidden)]
    pub fn reclaim_query(&mut self, id: TreesitQueryId) -> bool {
        self.queries.remove(&id).is_some()
    }

    /// Store a node belonging to `parser_id`'s current live tree.
    ///
    /// Note that `node`'s `Node<'_>` lifetime is unrelated to `self` (the
    /// manager) and ends at return once `node.into_raw()` is stored. The
    /// runtime assertions below — deliberate production panics if `parser_id`
    /// does not exist, has no parsed tree, `node` does not belong to that
    /// parser's current live `TSTree`, or `reparse_epoch` does not match the
    /// parser's current epoch — are therefore the sole soundness guard
    /// guaranteeing that every `NodeEntry.raw` names its parser's live tree
    /// (until `apply_parser_edits` retargets it or a reparse clears it).
    #[doc(hidden)]
    pub fn insert_node(
        &mut self,
        parser_id: TreesitParserId,
        node: tree_sitter::Node<'_>,
        reparse_epoch: u64,
    ) -> TreesitNodeId {
        let Some(parser) = self.parsers.get(&parser_id) else {
            panic!("insert_node requires an existing parser {parser_id}");
        };
        let Some(live_root) = parser.root_raw() else {
            panic!("insert_node requires parser {parser_id} to have a live tree");
        };
        let raw = node.into_raw();
        assert!(
            !live_root.tree.is_null() && raw.tree == live_root.tree,
            "insert_node requires a node belonging to parser {parser_id}'s current live tree"
        );
        assert_eq!(
            reparse_epoch,
            parser.reparse_epoch(),
            "insert_node requires parser {parser_id}'s current reparse_epoch"
        );
        let raw_id = self.next_node_id.max(1);
        self.next_node_id = raw_id.saturating_add(1);
        let id = TreesitNodeId::new(raw_id).expect("next_node_id is non-zero");
        self.nodes.insert(
            id,
            NodeEntry {
                parser_id,
                raw,
                reparse_epoch,
            },
        );
        if let Some(parser) = self.parsers.get_mut(&parser_id) {
            parser.node_ids.insert(id);
        }
        id
    }

    #[doc(hidden)]
    pub fn node(&self, id: TreesitNodeId) -> Option<&NodeEntry> {
        self.nodes.get(&id)
    }

    fn clear_nodes_for_parser(&mut self, parser_id: TreesitParserId) {
        let Some(parser) = self.parsers.get_mut(&parser_id) else {
            return;
        };
        for node_id in std::mem::take(&mut parser.node_ids) {
            self.nodes.remove(&node_id);
        }
    }

    #[doc(hidden)]
    pub fn insert_query(&mut self, language: SymId) -> TreesitQueryId {
        let raw_id = self.next_query_id.max(1);
        self.next_query_id = raw_id.saturating_add(1);
        let id = TreesitQueryId::new(raw_id).expect("next_query_id is non-zero");
        self.queries.insert(
            id,
            QueryEntry {
                language,
                compiled: None,
            },
        );
        id
    }

    #[doc(hidden)]
    pub fn query(&self, id: TreesitQueryId) -> Option<&QueryEntry> {
        self.queries.get(&id)
    }

    #[doc(hidden)]
    pub fn query_mut(&mut self, id: TreesitQueryId) -> Option<&mut QueryEntry> {
        self.queries.get_mut(&id)
    }

    #[doc(hidden)]
    pub fn is_tracking_linecol(&self, buffer_id: BufferId) -> bool {
        self.linecol_tracking_buffers.contains(&buffer_id)
    }

    #[doc(hidden)]
    pub fn linecol_cache(&self, buffer_id: BufferId) -> LineColCache {
        self.linecol_caches
            .get(&buffer_id)
            .copied()
            .unwrap_or(LineColCache::EMPTY)
    }

    /// GNU `Ftreesit__linecol_cache_set` (`src/treesit.c:5206-5225`): sets only
    /// `BUF_TS_LINECOL_POINT`, without enabling buffer-wide linecol tracking
    /// (`BUF_TS_LINECOL_BEGV`).
    #[doc(hidden)]
    pub fn set_linecol_cache(&mut self, buffer_id: BufferId, cache: LineColCache) {
        self.linecol_caches.insert(buffer_id, cache);
    }

    /// GNU `treesit.c:2431-2438`: enables line-column tracking on `root_buffer_id`
    /// (`BUF_TS_LINECOL_BEGV`/`POINT`/`ZV = TREESIT_BOB_LINECOL = {1, 1, 0}`
    /// i.e. bytepos 1, line 1, col 0).
    #[doc(hidden)]
    pub fn enable_linecol_tracking(&mut self, root_buffer_id: BufferId) {
        if self.linecol_tracking_buffers.insert(root_buffer_id) {
            self.linecol_caches
                .insert(root_buffer_id, LineColCache::BOB);
        }
        if let Some(ids) = self.live_parsers_by_root_buffer.get(&root_buffer_id) {
            for &id in ids {
                if let Some(parser) = self.parsers.get_mut(&id)
                    && parser.state == ParserState::Attached
                {
                    parser.tracking_linecol = true;
                }
            }
        }
    }

    #[doc(hidden)]
    pub fn note_buffer_change(&mut self, root_buffer_id: BufferId, start_byte: EmacsBytePos) {
        if !self.linecol_tracking_buffers.contains(&root_buffer_id) {
            return;
        }
        let start_byte_1based = start_byte.get() as i64 + 1;
        if let Some(cache) = self.linecol_caches.get_mut(&root_buffer_id)
            && cache.bytepos > start_byte_1based
        {
            *cache = LineColCache::BOB;
        }
    }

    /// Catch one parser up with the buffer's restriction before it is asked to
    /// parse, GNU `treesit_sync_visible_region` called from
    /// `treesit_ensure_parsed` (`src/treesit.c:1908-1914`) and from
    /// `Ftreesit_parser_set_included_ranges` (`src/treesit.c:2745-2746`).
    ///
    /// The tree is moved onto the new window rather than discarded, so a
    /// narrowing is a reason to reparse, never a reason to lose the tree.
    #[doc(hidden)]
    pub fn sync_visible_region(&mut self, parser_id: TreesitParserId, buffer: &Buffer) {
        let plan = {
            let Some(parser) = self.parsers.get(&parser_id) else {
                return;
            };
            let tracking = if parser.tracking_linecol {
                ParserPointTracking::LineAndColumn
            } else {
                ParserPointTracking::BytesOnly
            };
            let Some(tree) = parser.tree.as_ref() else {
                return;
            };
            tree.plan_visible_sync(buffer, tracking)
        };
        let Some((edits, visible)) = plan else {
            return;
        };
        // One generation bump for the whole window move, including when a
        // walk is live. `reparse_epoch` stays put, so `outdated` stays nil.
        self.apply_parser_edits(parser_id, &edits, visible);
        if let Some(parser) = self.parsers.get_mut(&parser_id) {
            parser
                .freshness
                .note_window_moved(ParserInputRevision::for_buffer(buffer));
        }
    }

    #[doc(hidden)]
    pub fn has_editable_tree(&self, root_buffer_id: BufferId) -> bool {
        let Some(ids) = self.live_parsers_by_root_buffer.get(&root_buffer_id) else {
            return false;
        };
        ids.iter().any(|id| {
            self.parsers.get(id).is_some_and(|parser| {
                parser.state == ParserState::Attached && parser.tree.is_some()
            })
        })
    }

    #[doc(hidden)]
    pub fn has_pending_edit(&self, root_buffer_id: BufferId) -> bool {
        self.pending_edits.contains_key(&root_buffer_id)
    }

    #[doc(hidden)]
    pub fn begin_buffer_edit(
        &mut self,
        root_buffer_id: BufferId,
        buffer: &Buffer,
        byte_range: EmacsByteRange,
    ) {
        if !self.has_editable_tree(root_buffer_id) {
            return;
        }
        let point_tracking = if self.linecol_tracking_buffers.contains(&root_buffer_id) {
            ParserPointTracking::LineAndColumn
        } else {
            // GNU passes its `(1, 0)` dummy TSPoint when this buffer did not opt
            // into line and column tracking; byte offsets are sufficient for
            // the common parser path and make preparing a keystroke O(1).
            ParserPointTracking::BytesOnly
        };
        let windows = self.parser_windows(root_buffer_id);
        self.pending_edits.insert(
            root_buffer_id,
            PendingBufferEdit::for_buffer(buffer, byte_range, point_tracking, windows.into_iter()),
        );
    }

    fn parser_windows(&self, root_buffer_id: BufferId) -> Vec<(TreesitParserId, EmacsByteRange)> {
        let Some(ids) = self.live_parsers_by_root_buffer.get(&root_buffer_id) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|&id| {
                let parser = self.parsers.get(&id)?;
                if parser.state != ParserState::Attached {
                    return None;
                }
                parser.tree.as_ref().map(|tree| (id, tree.visible()))
            })
            .collect()
    }

    #[doc(hidden)]
    pub fn cancel_buffer_edit(&mut self, root_buffer_id: BufferId) {
        self.pending_edits.remove(&root_buffer_id);
    }

    #[doc(hidden)]
    pub fn finish_buffer_edit(
        &mut self,
        root_buffer_id: BufferId,
        buffer: &Buffer,
        new_end_byte: EmacsBytePos,
    ) {
        let Some(edit) = self.pending_edits.remove(&root_buffer_id) else {
            return;
        };
        let new_revision = ParserInputRevision::for_buffer(buffer);
        // A reservation can finish without changing characters. Consume it
        // without altering existing parser freshness or node lifetimes.
        if new_revision == edit.content_revision {
            return;
        }
        let Some(parser_ids) = self
            .live_parsers_by_root_buffer
            .get(&root_buffer_id)
            .cloned()
        else {
            return;
        };
        for parser_id in parser_ids {
            let action = {
                let Some(parser) = self.parsers.get(&parser_id) else {
                    continue;
                };
                if parser.state != ParserState::Attached || parser.root_buffer_id != root_buffer_id
                {
                    continue;
                }
                let Some(tree) = parser.tree.as_ref() else {
                    continue;
                };
                if parser
                    .freshness
                    .accepts_incremental_edit(edit.content_revision)
                {
                    let relative = edit.for_window(buffer, parser_id, tree.visible(), new_end_byte);
                    BufferEditAction::Apply(relative.edit, relative.new_visible)
                } else {
                    BufferEditAction::Invalidate
                }
            };
            match action {
                BufferEditAction::Apply(input, visible) => {
                    self.apply_parser_edits(parser_id, &[input], visible);
                    if let Some(parser) = self.parsers.get_mut(&parser_id) {
                        parser.freshness = ParserFreshness::ReparsePending(new_revision);
                        parser.last_changed_ranges.clear();
                    }
                }
                BufferEditAction::Invalidate => {
                    // A text change that never reached this hook left the tree's
                    // window describing text that is no longer there. This is
                    // Neomacs-only safety recovery: GNU records every change.
                    // Retire raw nodes now, so ordinary node access signals,
                    // but preserve the parser epoch until an actual reparse.
                    // Previously current nodes remain non-outdated until then.
                    if let Some(parser) = self.parsers.get_mut(&parser_id) {
                        parser.freshness = ParserFreshness::FullReparseRequired;
                        parser.generation = parser.generation.saturating_add(1);
                        parser.last_changed_ranges.clear();
                    }
                    self.clear_nodes_for_parser(parser_id);
                }
            }
        }
    }

    /// Every `ts_tree_edit` on a parser tree. With no live walk clone the
    /// tree is the only owner of its subtrees, so the edit is in place and
    /// published ids stay valid. Cost is the edit itself: no snapshot and no
    /// per-node path walk. While a walk holds `ts_tree_copy`, `ts_tree_edit`
    /// copy-on-writes; snapshot, keep each node's `TSNode.context`, and
    /// replace only `id` and `tree`. `generation` advances either way so a
    /// walk stops retargeting clone ids in O(1). `reparse_epoch` does not,
    /// matching GNU's parser timestamp (`src/treesit.c:1941`), which moves
    /// only on reparse.
    fn apply_parser_edits(
        &mut self,
        parser_id: TreesitParserId,
        edits: &[InputEdit],
        new_visible: EmacsByteRange,
    ) {
        if edits.is_empty() {
            return;
        }
        let walk_live = self
            .parsers
            .get(&parser_id)
            .is_some_and(|parser| parser.walk_clones.load(Ordering::Acquire) > 0);
        let updates = if walk_live {
            self.edit_parser_keeping_walk_clone(parser_id, edits, new_visible)
        } else {
            self.edit_parser_in_place(parser_id, edits, new_visible);
            Vec::new()
        };
        for (id, mapped) in updates {
            match mapped {
                Some(raw) => {
                    if let Some(entry) = self.nodes.get_mut(&id) {
                        entry.raw = raw;
                    }
                }
                None => {
                    self.reclaim_node(id);
                }
            }
        }
    }

    fn edit_parser_in_place(
        &mut self,
        parser_id: TreesitParserId,
        edits: &[InputEdit],
        new_visible: EmacsByteRange,
    ) {
        let Some(parser) = self.parsers.get_mut(&parser_id) else {
            return;
        };
        if parser.tree.is_none() {
            return;
        }
        if let Some(tree) = parser.tree.as_mut() {
            for edit in edits {
                tree.edit_tree(edit);
            }
            tree.set_visible(new_visible);
        }
        parser.generation = parser.generation.saturating_add(1);
    }

    fn collect_nodes_for_walk_edit(
        &self,
        parser_id: TreesitParserId,
        parser_reparse_epoch: u64,
        live_tree_addr: usize,
    ) -> (
        Vec<(TreesitNodeId, ffi::TSNode)>,
        Vec<(TreesitNodeId, Option<ffi::TSNode>)>,
    ) {
        let mut live_nodes = Vec::new();
        let mut stale_removals = Vec::new();
        let Some(parser) = self.parsers.get(&parser_id) else {
            return (live_nodes, stale_removals);
        };
        for &id in &parser.node_ids {
            let Some(entry) = self.nodes.get(&id) else {
                continue;
            };
            if entry.reparse_epoch != parser_reparse_epoch
                || (entry.raw.tree as usize) != live_tree_addr
            {
                stale_removals.push((id, None));
                continue;
            }
            live_nodes.push((id, entry.raw));
        }
        (live_nodes, stale_removals)
    }

    fn edit_parser_keeping_walk_clone(
        &mut self,
        parser_id: TreesitParserId,
        edits: &[InputEdit],
        new_visible: EmacsByteRange,
    ) -> Vec<(TreesitNodeId, Option<ffi::TSNode>)> {
        let (snapshot, snap_ptr, live_tree_addr, root_id, parser_reparse_epoch) = {
            let Some(parser) = self.parsers.get(&parser_id) else {
                return Vec::new();
            };
            let Some(tree) = parser.tree.as_ref() else {
                return Vec::new();
            };
            let snapshot = tree.clone_tree();
            let snap_ptr = snapshot.root_node().into_raw().tree;
            let live_root_raw = tree.tree().root_node().into_raw();
            (
                snapshot,
                snap_ptr,
                live_root_raw.tree as usize,
                live_root_raw.id,
                parser.reparse_epoch(),
            )
        };
        let (node_raws, stale_removals) =
            self.collect_nodes_for_walk_edit(parser_id, parser_reparse_epoch, live_tree_addr);
        let mut planned = Vec::with_capacity(node_raws.len());
        for (id, raw) in node_raws {
            if raw.id == root_id {
                // `&TSTree.root` does not move, and path-walking it against
                // the snapshot fails because the snapshot has its own field.
                // Leave the published context in place.
                planned.push((id, PlannedNode::Keep(raw)));
                continue;
            }
            let mut on_snapshot = raw;
            on_snapshot.tree = snap_ptr;
            // SAFETY: `snapshot` is a `ts_tree_copy` of the pre-edit parser
            // tree, and `collect_nodes_for_walk_edit` verified that `entry`
            // matches both `parser.reparse_epoch()` and `live_tree_addr`
            // (in addition to `reparse_parser` clearing `self.nodes` on tree
            // replacement), so `snapshot` owns the subtree `raw.id` names.
            // The node stored later comes from the parser tree. A failed path
            // drops the entry rather than leaving an id the snapshot will free
            // (GNU bug#60127). That drop is safety, not a GNU match.
            let path = node_index_path(unsafe { tree_sitter::Node::from_raw(on_snapshot) });
            planned.push((id, PlannedNode::Path { old: raw, path }));
        }
        drop(snapshot);

        {
            let Some(parser) = self.parsers.get_mut(&parser_id) else {
                return stale_removals;
            };
            let Some(tree) = parser.tree.as_mut() else {
                return stale_removals;
            };
            for edit in edits {
                tree.edit_tree(edit);
            }
            tree.set_visible(new_visible);
        }

        let updates = {
            let Some(parser) = self.parsers.get(&parser_id) else {
                return stale_removals;
            };
            let Some(tree) = parser.tree.as_ref() else {
                return stale_removals;
            };
            let live_root = tree.tree().root_node();
            let mut updates = Vec::with_capacity(stale_removals.len() + planned.len());
            updates.extend(stale_removals);
            for (id, planned_node) in planned {
                match planned_node {
                    PlannedNode::Keep(raw) => updates.push((id, Some(raw))),
                    PlannedNode::Path { old, path } => {
                        let mapped = path
                            .and_then(|path| node_at_index_path(live_root, &path))
                            .map(|node| {
                                let mut live = node.into_raw();
                                // `ts_node_end_byte` is the context start plus
                                // the subtree size (`lib/src/node.c`). Keeping
                                // the pre-edit context leaves both ends stale
                                // when the edit did not change that size.
                                live.context = old.context;
                                live
                            });
                        updates.push((id, mapped));
                    }
                }
            }
            updates
        };
        if let Some(parser) = self.parsers.get_mut(&parser_id) {
            parser.generation = parser.generation.saturating_add(1);
        }
        updates
    }
}

enum BufferEditAction {
    Apply(InputEdit, EmacsByteRange),
    Invalidate,
}

enum PlannedNode {
    Keep(ffi::TSNode),
    Path {
        old: ffi::TSNode,
        path: Option<Vec<u32>>,
    },
}

#[doc(hidden)]
pub fn node_index_path(node: tree_sitter::Node<'_>) -> Option<Vec<u32>> {
    let mut reversed = Vec::new();
    let mut current = node;
    while let Some(parent) = current.parent() {
        let mut index = None;
        for child_index in 0..parent.child_count() {
            if parent
                .child(child_index)
                .is_some_and(|child| child.id() == current.id())
            {
                index = Some(child_index);
                break;
            }
        }
        reversed.push(index?);
        current = parent;
    }
    reversed.reverse();
    Some(reversed)
}

#[doc(hidden)]
pub fn node_at_index_path<'tree>(
    mut node: tree_sitter::Node<'tree>,
    path: &[u32],
) -> Option<tree_sitter::Node<'tree>> {
    for &index in path {
        node = node.child(index)?;
    }
    Some(node)
}

#[cfg(test)]
#[path = "tests/treesit_test.rs"]
mod tests;

fn parser_point_at(
    buffer: &Buffer,
    visible_start: EmacsBytePos,
    target: EmacsBytePos,
    tracking: ParserPointTracking,
) -> Point {
    if tracking == ParserPointTracking::BytesOnly {
        // GNU `TREESIT_TS_POINT_1_0` (`treesit.c`) is deliberately distinct
        // from the real first-byte coordinate `(0, 0)`.
        return Point::new(1, 0);
    }
    let target = target.max(visible_start);
    let row = buffer.count_newlines_emacs_byte(visible_start, target);
    let line_start = buffer
        .prev_newline_emacs_byte(target, visible_start)
        .map_or(visible_start.get(), |newline| newline.get() + 1);
    Point {
        row,
        column: target.get().saturating_sub(line_start),
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)]
pub enum ParserTagFilter {
    Any,
    Exact(Value),
}

impl ParserTagFilter {
    fn matches(self, candidate: Value) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(expected) => candidate == expected,
        }
    }
}

#[doc(hidden)]
pub fn make_parser_value(
    id: TreesitParserId,
    language_symbol: Value,
    buffer: Value,
    tag: Value,
) -> Value {
    Value::make_treesit_parser(vec![
        Value::symbol(TREESIT_PARSER_TAG),
        Value::fixnum(id.get() as i64),
        language_symbol,
        buffer,
        tag,
        Value::NIL,
        Value::NIL,
        Value::NIL,
    ])
}

#[doc(hidden)]
pub fn make_node_value(id: TreesitNodeId, parser: Value, reparse_epoch: u64) -> Value {
    Value::make_treesit_node(vec![
        Value::symbol(TREESIT_NODE_TAG),
        Value::fixnum(id.get() as i64),
        parser,
        Value::make_integer(reparse_epoch.into()),
    ])
}

/// Immutable Lisp-node identity survives retirement of its raw TSNode.
/// Reading this metadata never accesses a TSTree or requires a raw registry entry.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct NodeMetadata {
    parser: Value,
    reparse_epoch: u64,
}

#[doc(hidden)]
impl NodeMetadata {
    #[doc(hidden)]
    pub fn parser(self) -> Value {
        self.parser
    }

    #[doc(hidden)]
    pub fn reparse_epoch(self) -> u64 {
        self.reparse_epoch
    }
}

#[doc(hidden)]
pub fn node_metadata(value: Value) -> Option<NodeMetadata> {
    node_id(value)?;
    let items = value.as_treesit_node_data()?;
    let parser = items.get(NODE_SLOT_PARSER)?;
    let epoch = items.get(NODE_SLOT_REPARSE_EPOCH)?;
    let reparse_epoch = if let Some(epoch) = epoch.as_fixnum() {
        u64::try_from(epoch).ok()?
    } else {
        u64::try_from(epoch.as_bignum()?).ok()?
    };
    Some(NodeMetadata {
        parser,
        reparse_epoch,
    })
}

#[doc(hidden)]
pub fn make_query_value(id: TreesitQueryId, language_symbol: Value, source: Value) -> Value {
    Value::make_treesit_compiled_query(vec![
        Value::symbol(TREESIT_COMPILED_QUERY_TAG),
        Value::fixnum(id.get() as i64),
        language_symbol,
        source,
    ])
}

/// Construct an uncompiled compiled-query placeholder for pdump load
/// (`dump_treesit_compiled_query`, `src/pdumper.c:2244-2254`). Slot 1 stores
/// `0` so `query_id()` returns `None` until lazy recompilation assigns a live
/// `TreesitQueryId`.
#[doc(hidden)]
pub fn make_pdump_query_placeholder() -> Value {
    Value::make_treesit_compiled_query(vec![
        Value::symbol(TREESIT_COMPILED_QUERY_TAG),
        Value::fixnum(0),
        Value::NIL,
        Value::NIL,
    ])
}

/// Extract `(language, source)` from a compiled tree-sitter query for pdump
/// serialization (`dump_treesit_compiled_query`, `src/pdumper.c:2244-2254`).
#[doc(hidden)]
pub fn query_language_and_source(value: Value) -> Option<(Value, Value)> {
    let items = value.as_treesit_compiled_query_data()?;
    Some((
        items.get(QUERY_SLOT_LANGUAGE)?,
        items.get(QUERY_SLOT_SOURCE)?,
    ))
}

/// Populate `(language, source)` on a pdump-restored compiled query placeholder.
#[doc(hidden)]
pub fn set_query_language_and_source(value: Value, language: Value, source: Value) -> bool {
    value.set_treesit_compiled_query_slot(QUERY_SLOT_LANGUAGE, language)
        && value.set_treesit_compiled_query_slot(QUERY_SLOT_SOURCE, source)
}

/// Update the runtime `QueryEntry` id stored on a compiled tree-sitter query
/// (used when lazily recompiling a query restored from a portable dump).
#[doc(hidden)]
pub fn set_query_id(value: Value, id: TreesitQueryId) -> bool {
    value.set_treesit_compiled_query_slot(QUERY_SLOT_ID, Value::fixnum(id.get() as i64))
}

#[doc(hidden)]
pub fn parser_id(value: Value) -> Option<TreesitParserId> {
    let items = value.as_treesit_parser_data()?;
    TreesitParserId::from_fixnum(items.get(PARSER_SLOT_ID)?)
}

#[doc(hidden)]
pub fn node_id(value: Value) -> Option<TreesitNodeId> {
    let items = value.as_treesit_node_data()?;
    TreesitNodeId::from_fixnum(items.get(NODE_SLOT_ID)?)
}

/// State of slot 1 on a valid `TsCompiledQuery` record.
///
/// A query restored from a portable dump stores `0` (`PdumpPlaceholder`,
/// matching GNU `dump_treesit_compiled_query` clearing its C pointers) until
/// lazy compilation binds a live [`TreesitQueryId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CompiledQuerySlot {
    PdumpPlaceholder,
    Live(TreesitQueryId),
}

#[doc(hidden)]
pub fn query_slot(value: Value) -> Option<CompiledQuerySlot> {
    let items = value.as_treesit_compiled_query_data()?;
    let slot = items.get(QUERY_SLOT_ID)?;
    if let Some(id) = TreesitQueryId::from_fixnum(slot) {
        return Some(CompiledQuerySlot::Live(id));
    }
    (slot.as_fixnum() == Some(0)).then_some(CompiledQuerySlot::PdumpPlaceholder)
}

#[doc(hidden)]
pub fn query_id(value: Value) -> Option<TreesitQueryId> {
    match query_slot(value)? {
        CompiledQuerySlot::Live(id) => Some(id),
        CompiledQuerySlot::PdumpPlaceholder => None,
    }
}

#[doc(hidden)]
pub fn is_parser(value: Value) -> bool {
    value.veclike_type() == Some(VecLikeType::TsParser)
}

#[doc(hidden)]
pub fn is_node(value: Value) -> bool {
    value.veclike_type() == Some(VecLikeType::TsNode)
}

#[doc(hidden)]
pub fn is_compiled_query(value: Value) -> bool {
    value.veclike_type() == Some(VecLikeType::TsCompiledQuery)
}

#[doc(hidden)]
impl LineColCache {
    /// GNU `TREESIT_EMPTY_LINECOL` (`src/treesit.c:493`): `{ 0, 0, 0 }`.
    pub const EMPTY: Self = Self {
        line: 0,
        col: 0,
        bytepos: 0,
    };

    /// GNU `TREESIT_BOB_LINECOL` (`src/treesit.c:491`): `{ .bytepos = 1, .line = 1, .col = 0 }`.
    pub const BOB: Self = Self {
        line: 1,
        col: 0,
        bytepos: 1,
    };

    #[doc(hidden)]
    pub fn line(&self) -> i64 {
        self.line
    }

    #[doc(hidden)]
    pub fn col(&self) -> i64 {
        self.col
    }

    #[doc(hidden)]
    pub fn bytepos(&self) -> i64 {
        self.bytepos
    }
}

#[doc(hidden)]
impl LoadedLanguage {
    #[doc(hidden)]
    pub fn language(&self) -> &Language {
        &self.language
    }

    #[doc(hidden)]
    pub fn filename(&self) -> &Option<ForeignBytes> {
        &self.filename
    }
}

#[doc(hidden)]
impl QueryPredicate {
    #[doc(hidden)]
    pub fn steps(&self) -> &[QueryPredicateArg] {
        &self.steps
    }
}

#[doc(hidden)]
impl ParserEntry {
    #[doc(hidden)]
    pub fn value(&self) -> Value {
        self.value
    }

    #[doc(hidden)]
    pub fn set_value(&mut self, value: Value) {
        self.value = value;
    }

    #[doc(hidden)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[doc(hidden)]
    pub fn reparse_epoch(&self) -> u64 {
        self.reparse_epoch
    }

    /// Counted `ts_tree_copy`. The guard is the only walk clone other crates
    /// can hold. Dropping it releases the count that chooses an in-place edit.
    #[doc(hidden)]
    pub fn walk_clone(&self) -> Option<WalkClone> {
        let tree = self.tree.as_ref()?.clone_tree();
        self.walk_clones.fetch_add(1, Ordering::AcqRel);
        Some(WalkClone {
            tree,
            live: Arc::clone(&self.walk_clones),
        })
    }

    #[doc(hidden)]
    pub fn root_raw(&self) -> Option<ffi::TSNode> {
        self.tree
            .as_ref()
            .map(|parsed| parsed.tree().root_node().into_raw())
    }

    #[doc(hidden)]
    pub fn node_raw_at_index_path(&self, path: &[u32]) -> Option<ffi::TSNode> {
        let root = self.tree.as_ref()?.tree().root_node();
        node_at_index_path(root, path).map(|node| node.into_raw())
    }

    #[doc(hidden)]
    pub fn orig_buffer_id(&self) -> BufferId {
        self.orig_buffer_id
    }

    #[doc(hidden)]
    pub fn deleted(&self) -> bool {
        self.state == ParserState::Deleted
    }

    #[doc(hidden)]
    pub fn need_to_gc_buffer(&self) -> bool {
        self.need_to_gc_buffer
    }

    #[doc(hidden)]
    pub fn set_need_to_gc_buffer(&mut self, need: bool) {
        self.need_to_gc_buffer = need;
    }

    #[doc(hidden)]
    pub fn freshness(&self) -> ParserFreshness {
        self.freshness
    }

    #[doc(hidden)]
    pub fn set_freshness(&mut self, freshness: ParserFreshness) {
        self.freshness = freshness;
    }

    #[doc(hidden)]
    pub fn tree(&self) -> Option<&ParsedTree> {
        self.tree.as_ref()
    }

    #[doc(hidden)]
    pub fn last_changed_ranges_mut(&mut self) -> &mut Vec<SourceByteRange> {
        &mut self.last_changed_ranges
    }

    #[doc(hidden)]
    pub fn tracking_linecol(&self) -> bool {
        self.tracking_linecol
    }

    #[doc(hidden)]
    pub fn parser_mut(&mut self) -> &mut Parser {
        &mut self.parser
    }

    /// The `TSLanguage` loaded into this parser (`ts_parser_language`).
    #[doc(hidden)]
    pub fn language(&self) -> Option<tree_sitter::LanguageRef<'_>> {
        self.parser.language()
    }
}

#[doc(hidden)]
impl NodeEntry {
    #[doc(hidden)]
    pub fn parser_id(&self) -> TreesitParserId {
        self.parser_id
    }

    #[doc(hidden)]
    pub fn raw(&self) -> tree_sitter::ffi::TSNode {
        self.raw
    }

    #[doc(hidden)]
    pub fn reparse_epoch(&self) -> u64 {
        self.reparse_epoch
    }
}

#[doc(hidden)]
impl QueryEntry {
    #[doc(hidden)]
    pub fn compiled(&self) -> Option<&EmacsQuery> {
        self.compiled.as_ref()
    }

    #[doc(hidden)]
    pub fn set_compiled(&mut self, compiled: Option<EmacsQuery>) {
        self.compiled = compiled;
    }
}

#[doc(hidden)]
impl RawQueryMatch {
    #[doc(hidden)]
    pub fn pattern_index(&self) -> usize {
        self.pattern_index
    }

    #[doc(hidden)]
    pub fn captures_len(&self) -> usize {
        self.captures.len()
    }

    #[doc(hidden)]
    pub fn into_captures(self) -> Vec<RawQueryCapture> {
        self.captures
    }
}

#[doc(hidden)]
impl RawQueryCapture {
    #[doc(hidden)]
    pub fn index(&self) -> u32 {
        self.index
    }

    #[doc(hidden)]
    pub fn node(&self) -> tree_sitter::ffi::TSNode {
        self.node
    }
}

#[doc(hidden)]
impl LoadedLanguage {
    #[doc(hidden)]
    pub fn from_loaded_parts(
        language: Language,
        filename: Option<ForeignBytes>,
        library: Option<RetainedLibrary>,
    ) -> Self {
        Self {
            language,
            filename,
            _library: library,
        }
    }
}

#[doc(hidden)]
impl LineColCache {
    #[doc(hidden)]
    pub fn from_parts(line: i64, col: i64, bytepos: i64) -> Self {
        Self { line, col, bytepos }
    }
}

/// VIS read row (lead #1052): copy getter for the parser tag; `value` already
/// has the plain-pub value()/set_value() accessors.
#[cfg(any(test, feature = "test-support"))]
impl ParserEntry {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn tag(&self) -> Value {
        self.tag
    }
}
