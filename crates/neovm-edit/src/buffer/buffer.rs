//! Buffer and BufferManager — the core text container for the Elisp VM.
//!
//! A `Buffer` wraps a [`BufferText`] with Emacs-style point, mark, narrowing,
//! markers, and buffer-local variables. Runtime buffer storage is World-owned;
//! `BufferManager` keeps its private selection and a storage lifetime lease.

#[path = "insdel.rs"]
mod insdel;

#[path = "buffer_list_cursor.rs"]
mod buffer_list_cursor;

use buffer_list_cursor::{BufferListCursor, BufferListLinks, BufferOrderChange};

use std::cell::{RefCell, UnsafeCell};
use std::collections::{HashMap, HashSet};
use std::fmt;

use neovm_value::emacs_char::EmacsChar;
use std::marker::PhantomData;
use std::mem;
use std::ops::Deref;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::OnceLock;

use super::buffer_text::{
    BufferText, NeutralSyntaxRuns, SyntaxRunMemoKey, SyntaxRunMemoLookup, SyntaxScanAdmission,
};
use super::manager_view::BufferManagerMut;
use super::marker_data::{marker_data_anchor, positioned_marker_data, set_marker_data_anchor};
use super::minibuffer_pool::{
    MinibufferAcquisition, MinibufferDepth, MinibufferPool, PooledMinibuffer,
};
use super::position::{
    AccessibleCharRange, AccessibleEmacsByteRange, BufferLispPos, CharLen, CharPos0, CharRange,
    EmacsByteLen, EmacsBytePos, EmacsByteRange, FullBufferLispCharRange, LispCharPos1,
    TextPositionAnchor,
};
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use super::text::BufferTextBytesSnapshot;
#[doc(hidden)]
pub use super::text::{BufferTextBackendKind, ImplementedBufferTextBackendKind};
// Phase 10F: BufferLocals is gone. Per-buffer Lisp bindings now live
// in `Buffer::local_var_alist` (for LOCALIZED), `Buffer::slots[]`
// (for FORWARDED BUFFER_OBJFWD), and `Buffer::keymap` / the
// `SharedUndoState` (for the two always-present slots that don't
// match either pattern). Mirrors GNU's struct buffer layout in
// buffer.h:330-462.
use super::overlay::{OverlayList, OverlaySnapshot};
use super::shared::{SavedPointBeforeCommand, SharedUndoState};
use super::text_props::{
    BorrowedIntervalPlist, PointPropertyRead, SyntaxNeutralRun, SyntaxPrivatePlists,
    SyntaxPropertyRunEnd, TextPropertyTable,
};
use super::undo;
#[cfg(any(test, feature = "test-support"))]
use super::visited_file_modtime::BaseVisitedFileModtime;
use super::visited_file_modtime::{FirstChangeModtime, VisitedFileModtime, VisitedFileModtimeSlot};
use crate::emacs_core::display_metrics::WindowId;
use crate::emacs_core::textprop::CharPropertyResolver;
use neovm_value::cold_retained::ColdWorldLease;
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::{SymId, WellKnown, intern};
use neovm_value::symbol::{HostMirrorMask, SetInternalAlist};
use neovm_value::value::{RuntimeBindingValue, Value, ValueKind, eq_value};
use rustc_hash::FxHashMap;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static BUFFER_LOCAL_VALUE_LOOKUP_PROBES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static LOCAL_VAR_ALIST_ENTRY_PROBES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static SLOT_DEFAULT_CWD_LOOKUPS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_buffer_local_value_lookup_probes() {
    BUFFER_LOCAL_VALUE_LOOKUP_PROBES.set(0);
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn buffer_local_value_lookup_probes() -> u64 {
    BUFFER_LOCAL_VALUE_LOOKUP_PROBES.get()
}

#[cfg(any(test, feature = "test-support"))]
fn note_local_var_alist_entry_probe() {
    LOCAL_VAR_ALIST_ENTRY_PROBES.set(LOCAL_VAR_ALIST_ENTRY_PROBES.get().saturating_add(1));
}

#[cfg(not(any(test, feature = "test-support")))]
#[inline(always)]
fn note_local_var_alist_entry_probe() {}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn reset_local_var_alist_entry_probes() {
    LOCAL_VAR_ALIST_ENTRY_PROBES.set(0);
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn local_var_alist_entry_probes() -> u64 {
    LOCAL_VAR_ALIST_ENTRY_PROBES.get()
}

pub use neovm_value::value::buffer_vocab::{
    BUFFER_SLOT_COUNT, BufferId, BufferLocalView, BufferSlot, BufferSlotMeta, BufferSlotPredicate,
    BufferSlotPredicateError,
};

// ---------------------------------------------------------------------------
// Phase 8b slot offset constants for the four hardcoded Buffer fields
// that will migrate from direct struct fields to slot accessors in
// follow-up commits. Mirrors GNU `buffer.c:5056-5500` where each
// `DEFVAR_PER_BUFFER` assigns a stable slot index.
// ---------------------------------------------------------------------------

/// Slot index for `buffer-file-name`. Mirrors GNU's slot for the
/// `file_name_` field in `struct buffer` (`buffer.h:319`).
pub const BUFFER_SLOT_FILE_NAME: BufferSlot = BufferSlot::new(0);
/// Slot index for `buffer-auto-save-file-name`. Mirrors GNU's
/// `auto_save_file_name_` (`buffer.h:323`).
pub const BUFFER_SLOT_AUTO_SAVE_FILE_NAME: BufferSlot = BufferSlot::new(1);
/// Slot index for `buffer-read-only`. Mirrors GNU's `read_only_`
/// (`buffer.h:338`).
pub const BUFFER_SLOT_READ_ONLY: BufferSlot = BufferSlot::new(2);
/// Slot index for `enable-multibyte-characters`. Mirrors GNU's
/// `enable_multibyte_characters_` (`buffer.h:346`).
pub const BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS: BufferSlot = BufferSlot::new(3);
/// Slot index for `buffer-file-truename`. Mirrors GNU's
/// `file_truename_` (`buffer.h:325`).
pub(crate) const BUFFER_SLOT_FILE_TRUENAME: BufferSlot = BufferSlot::new(4);
/// Slot index for `default-directory`. Mirrors GNU's
/// `directory_` (`buffer.h:321`).
pub(crate) const BUFFER_SLOT_DEFAULT_DIRECTORY: BufferSlot = BufferSlot::new(5);
/// Slot index for `buffer-saved-size`. Mirrors GNU's `save_length_`
/// (`buffer.h:340`).
pub(crate) const BUFFER_SLOT_SAVED_SIZE: BufferSlot = BufferSlot::new(6);
/// Slot index for `buffer-backed-up`. Mirrors GNU's `backed_up_`
/// (`buffer.h:341`).
pub(crate) const BUFFER_SLOT_BACKED_UP: BufferSlot = BufferSlot::new(7);
/// Slot index for `buffer-file-format`. Mirrors GNU's
/// `file_format_` (`buffer.h:342`).
pub(crate) const BUFFER_SLOT_FILE_FORMAT: BufferSlot = BufferSlot::new(8);
/// Slot index for `buffer-auto-save-file-format`. Mirrors GNU's
/// `auto_save_file_format_` (`buffer.h:343`).
pub(crate) const BUFFER_SLOT_AUTO_SAVE_FILE_FORMAT: BufferSlot = BufferSlot::new(9);
/// Slot index for `major-mode`. Mirrors GNU's `major_mode_`
/// (`buffer.h:347`).
pub(crate) const BUFFER_SLOT_MAJOR_MODE: BufferSlot = BufferSlot::new(10);
/// Slot index for `local-minor-modes`. Mirrors GNU's
/// `local_minor_modes_` (`buffer.h:349`).
pub(crate) const BUFFER_SLOT_LOCAL_MINOR_MODES: BufferSlot = BufferSlot::new(11);
/// Slot index for `mode-name`. Mirrors GNU's `mode_name_`
/// (`buffer.h:351`).
pub(crate) const BUFFER_SLOT_MODE_NAME: BufferSlot = BufferSlot::new(12);
/// Slot index for `mark-active`. Mirrors GNU's `mark_active_`
/// (`buffer.h:381`).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const BUFFER_SLOT_MARK_ACTIVE: BufferSlot = BufferSlot::new(13);
/// Slot index for `point-before-scroll`. Mirrors GNU's
/// `point_before_scroll_` (`buffer.h:413`).
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) const BUFFER_SLOT_POINT_BEFORE_SCROLL: BufferSlot = BufferSlot::new(14);
/// Slot index for `buffer-display-count`. Mirrors GNU's
/// `display_count_` (`buffer.h:418`).
pub(crate) const BUFFER_SLOT_DISPLAY_COUNT: BufferSlot = BufferSlot::new(15);
/// Slot index for `buffer-display-time`. Mirrors GNU's
/// `display_time_` (`buffer.h:432`).
pub(crate) const BUFFER_SLOT_DISPLAY_TIME: BufferSlot = BufferSlot::new(16);
/// Slot index for `buffer-invisibility-spec`. Mirrors GNU's
/// `invisibility_spec_` (`buffer.h:411`).
pub(crate) const BUFFER_SLOT_INVISIBILITY_SPEC: BufferSlot = BufferSlot::new(17);

// ---------------------------------------------------------------------------
// Phase 10D conditional slot offsets. These are BUFFER_OBJFWD slots
// with `local_flags_idx >= 0`: a fresh buffer's slot mirrors the
// global default in `BufferManager::buffer_defaults` until
// `make-local-variable` or a write through the slot flips the
// per-buffer `Buffer::local_flags` bit.
//
// Mirrors GNU `buffer.c:4742-4791` where each conditional `BVAR` slot
// gets a positive index assigned in `buffer_local_flags`.
// ---------------------------------------------------------------------------

/// Slot index for `fill-column`. Mirrors GNU's `fill_column_`
/// (`buffer.h:387`). First conditional slot migrated by Phase 10D
/// step 3 — picked because the value is a simple integer with a
/// non-trivial default (70) and dense test coverage.
pub(crate) const BUFFER_SLOT_FILL_COLUMN: BufferSlot = BufferSlot::new(18);
/// Slot index for `tab-width`. Mirrors GNU's `tab_width_`
/// (`buffer.h:386`). Default 8 (`buffer.c:4848`).
pub(crate) const BUFFER_SLOT_TAB_WIDTH: BufferSlot = BufferSlot::new(19);
/// Slot index for `left-margin`. Mirrors GNU's `left_margin_`
/// (`buffer.h:388`). Default 0 (`buffer.c:4867`).
pub(crate) const BUFFER_SLOT_LEFT_MARGIN: BufferSlot = BufferSlot::new(20);
/// Slot index for `abbrev-mode`. Mirrors GNU's `abbrev_mode_`
/// (`buffer.h:368`). Default nil (`buffer.c:4835`).
pub(crate) const BUFFER_SLOT_ABBREV_MODE: BufferSlot = BufferSlot::new(21);
/// Slot index for `overwrite-mode`. Mirrors GNU's `overwrite_mode_`
/// (`buffer.h:369`). Default nil (`buffer.c:4836`).
pub(crate) const BUFFER_SLOT_OVERWRITE_MODE: BufferSlot = BufferSlot::new(22);
/// Slot index for `selective-display`. Mirrors GNU's
/// `selective_display_` (`buffer.h:373`). Default nil (`buffer.c:4838`).
pub(crate) const BUFFER_SLOT_SELECTIVE_DISPLAY: BufferSlot = BufferSlot::new(23);
/// Slot index for `selective-display-ellipses`. Mirrors GNU's
/// `selective_display_ellipses_` (`buffer.h:374`). Default t
/// (`buffer.c:4839`).
pub(crate) const BUFFER_SLOT_SELECTIVE_DISPLAY_ELLIPSES: BufferSlot = BufferSlot::new(24);
/// Slot index for `truncate-lines`. Mirrors GNU's `truncate_lines_`
/// (`buffer.h:355`). Default nil (`buffer.c:4849`).
pub(crate) const BUFFER_SLOT_TRUNCATE_LINES: BufferSlot = BufferSlot::new(25);
/// Slot index for `word-wrap`. Mirrors GNU's `word_wrap_`
/// (`buffer.h:357`). Default nil (`buffer.c:4850`).
pub(crate) const BUFFER_SLOT_WORD_WRAP: BufferSlot = BufferSlot::new(26);
/// Slot index for `ctl-arrow`. Mirrors GNU's `ctl_arrow_`
/// (`buffer.h:359`). Default t (`buffer.c:4851`).
pub(crate) const BUFFER_SLOT_CTL_ARROW: BufferSlot = BufferSlot::new(27);
/// Slot index for `auto-fill-function`. Mirrors GNU's
/// `auto_fill_function_` (`buffer.h:367`). Default nil
/// (`buffer.c:4837`).
pub(crate) const BUFFER_SLOT_AUTO_FILL_FUNCTION: BufferSlot = BufferSlot::new(28);
/// Slot index for `mode-line-format`. Default `"%-"`.
pub(crate) const BUFFER_SLOT_MODE_LINE_FORMAT: BufferSlot = BufferSlot::new(29);
/// Slot index for `header-line-format`. Default nil.
pub(crate) const BUFFER_SLOT_HEADER_LINE_FORMAT: BufferSlot = BufferSlot::new(30);
/// Slot index for `tab-line-format`. Default nil.
pub(crate) const BUFFER_SLOT_TAB_LINE_FORMAT: BufferSlot = BufferSlot::new(31);
//
// Phase 10D step 5 batch 2 — display/bidi/fringe/scroll-bar slots.
/// Slot index for `bidi-display-reordering`. Default t.
pub(crate) const BUFFER_SLOT_BIDI_DISPLAY_REORDERING: BufferSlot = BufferSlot::new(32);
/// Slot index for `bidi-paragraph-direction`. Default nil.
pub(crate) const BUFFER_SLOT_BIDI_PARAGRAPH_DIRECTION: BufferSlot = BufferSlot::new(33);
/// Slot index for `bidi-paragraph-start-re`. Default nil.
pub(crate) const BUFFER_SLOT_BIDI_PARAGRAPH_START_RE: BufferSlot = BufferSlot::new(34);
/// Slot index for `bidi-paragraph-separate-re`. Default nil.
pub(crate) const BUFFER_SLOT_BIDI_PARAGRAPH_SEPARATE_RE: BufferSlot = BufferSlot::new(35);
/// Slot index for `cursor-type`. Default t.
pub(crate) const BUFFER_SLOT_CURSOR_TYPE: BufferSlot = BufferSlot::new(36);
/// Slot index for `line-spacing`. Default nil.
pub(crate) const BUFFER_SLOT_LINE_SPACING: BufferSlot = BufferSlot::new(37);
/// Slot index for `text-conversion-style`. Default nil.
pub(crate) const BUFFER_SLOT_TEXT_CONVERSION_STYLE: BufferSlot = BufferSlot::new(38);
/// Slot index for `cursor-in-non-selected-windows`. Default t.
pub(crate) const BUFFER_SLOT_CURSOR_IN_NON_SELECTED_WINDOWS: BufferSlot = BufferSlot::new(39);
/// Slot index for `left-margin-width`. Default nil.
pub(crate) const BUFFER_SLOT_LEFT_MARGIN_WIDTH: BufferSlot = BufferSlot::new(40);
/// Slot index for `right-margin-width`. Default nil.
pub(crate) const BUFFER_SLOT_RIGHT_MARGIN_WIDTH: BufferSlot = BufferSlot::new(41);
/// Slot index for `left-fringe-width`. Default nil.
pub(crate) const BUFFER_SLOT_LEFT_FRINGE_WIDTH: BufferSlot = BufferSlot::new(42);
/// Slot index for `right-fringe-width`. Default nil.
pub(crate) const BUFFER_SLOT_RIGHT_FRINGE_WIDTH: BufferSlot = BufferSlot::new(43);
/// Slot index for `fringes-outside-margins`. Default nil.
pub(crate) const BUFFER_SLOT_FRINGES_OUTSIDE_MARGINS: BufferSlot = BufferSlot::new(44);
/// Slot index for `scroll-bar-width`. Default nil.
pub(crate) const BUFFER_SLOT_SCROLL_BAR_WIDTH: BufferSlot = BufferSlot::new(45);
/// Slot index for `scroll-bar-height`. Default nil.
pub(crate) const BUFFER_SLOT_SCROLL_BAR_HEIGHT: BufferSlot = BufferSlot::new(46);
/// Slot index for `vertical-scroll-bar`. Default t.
pub(crate) const BUFFER_SLOT_VERTICAL_SCROLL_BAR: BufferSlot = BufferSlot::new(47);
/// Slot index for `horizontal-scroll-bar`. Default t.
pub(crate) const BUFFER_SLOT_HORIZONTAL_SCROLL_BAR: BufferSlot = BufferSlot::new(48);
/// Slot index for `indicate-empty-lines`. Default nil.
pub(crate) const BUFFER_SLOT_INDICATE_EMPTY_LINES: BufferSlot = BufferSlot::new(49);
/// Slot index for `indicate-buffer-boundaries`. Default nil.
pub(crate) const BUFFER_SLOT_INDICATE_BUFFER_BOUNDARIES: BufferSlot = BufferSlot::new(50);
/// Slot index for `fringe-indicator-alist`. Default nil.
pub(crate) const BUFFER_SLOT_FRINGE_INDICATOR_ALIST: BufferSlot = BufferSlot::new(51);
/// Slot index for `fringe-cursor-alist`. Default nil.
///
/// Cursor audit Finding 14 in `drafts/cursor-audit.md`: this
/// buffer-local slot exists and is registered as a forwarder, but
/// nothing in the layout engine or wgpu renderer reads it. GNU
/// uses it in `draw_fringe_bitmap_1` /
/// `get_logical_cursor_bitmap` to map fringe indicator types to
/// cursor bitmaps. Wiring it requires the fringe bitmap resolver,
/// which is itself still mostly stubbed.
pub(crate) const BUFFER_SLOT_FRINGE_CURSOR_ALIST: BufferSlot = BufferSlot::new(52);
/// Slot index for `scroll-up-aggressively`. Default nil.
pub(crate) const BUFFER_SLOT_SCROLL_UP_AGGRESSIVELY: BufferSlot = BufferSlot::new(53);
/// Slot index for `scroll-down-aggressively`. Default nil.
pub(crate) const BUFFER_SLOT_SCROLL_DOWN_AGGRESSIVELY: BufferSlot = BufferSlot::new(54);
/// Slot index for `cache-long-scans`. Default t.
pub(crate) const BUFFER_SLOT_CACHE_LONG_SCANS: BufferSlot = BufferSlot::new(55);
/// Slot index for `local-abbrev-table`. Default nil.
pub(crate) const BUFFER_SLOT_LOCAL_ABBREV_TABLE: BufferSlot = BufferSlot::new(56);
/// Slot index for `buffer-display-table`. Default nil.
pub(crate) const BUFFER_SLOT_BUFFER_DISPLAY_TABLE: BufferSlot = BufferSlot::new(57);
/// Slot index for `buffer-file-coding-system`. Default nil
/// (permanent).
pub const BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM: BufferSlot = BufferSlot::new(58);
/// Slot index for the buffer's syntax table (`BVAR(buf, syntax_table)`
/// in GNU `buffer.h:391`). Not exposed as a Lisp variable in GNU —
/// accessed only via `(syntax-table)` / `(set-syntax-table)`. Conditional
/// per GNU `buffer.c:4758` (`PER_BUFFER_VAR_IDX(syntax_table)`).
pub const BUFFER_SLOT_SYNTAX_TABLE: BufferSlot = BufferSlot::new(59);
/// Slot index for the buffer's category table (`BVAR(buf, category_table)`
/// in GNU `buffer.h:394`). Not exposed as a Lisp variable in GNU —
/// accessed only via `(category-table)` / `(set-category-table)`. Conditional
/// per GNU `buffer.c:4760`.
pub const BUFFER_SLOT_CATEGORY_TABLE: BufferSlot = BufferSlot::new(60);
/// Slot index for the buffer's case table (combined downcase/upcase/
/// canonicalize/equivalence as extras of a single char-table —
/// NeoMacs's collapse of GNU's 4-slot design in `buffer.h:408-417`).
/// Not exposed as a Lisp variable; accessed via `(current-case-table)`
/// / `(set-case-table)`. Always-local per GNU `buffer.c:4731-4734`
/// (flag=0 means every buffer has its own value, no conditional gate).
pub const BUFFER_SLOT_CASE_TABLE: BufferSlot = BufferSlot::new(61);

// ---------------------------------------------------------------------------
// BUFFER_SLOT_INFO table — declarative metadata for every BUFFER_OBJFWD
// slot. Mirrors GNU's `buffer_local_flags` + `defvar_per_buffer` table
// in `buffer.c:5056-5500`. Used by Phase 10C dispatch in `set_buffer_local`,
// `get_buffer_local`, `get_buffer_local_binding`, `ordered_buffer_local_*`
// and by the install loop in `Context::new` that flips the symbols to
// `SymbolRedirect::Forwarded`.
// ---------------------------------------------------------------------------

/// Default-value descriptor. Stored in the const table because
/// `Value::string` and `Value::fixnum` aren't `const`-friendly.
/// Materialised once per buffer storage by [`materialize_slot_defaults`].
#[derive(Copy, Clone, Debug)]
pub enum SlotDefault {
    /// A const immediate (`nil`, `t`). The table is a process-global static,
    /// so it holds no thread-confined `Value`.
    Const(neovm_value::tagged::transport::ImmediateValue),
    /// Encode an integer fixnum at install time.
    LazyFixnum(i64),
    /// Allocate a multibyte Lisp string at install time.
    LazyString(&'static str),
    /// Allocate a unibyte Lisp string at install time. Mirrors GNU's
    /// `make_unibyte_string` for `default-directory` during dump.
    LazyUnibyte(&'static str),
    /// Resolve to an interned symbol at install time.
    LazySymbol(&'static str),
    /// Resolve to the process's current working directory as a
    /// unibyte string with a trailing slash. Mirrors GNU
    /// `init_buffer_once`'s setup of `default-directory`
    /// (`buffer.c:5381`).
    LazyCwd,
}

impl SlotDefault {
    /// Materialise the default into a runtime [`Value`]. A buffer storage
    /// calls this once per slot and roots the result (`buffer_defaults`,
    /// `slot_seeds`); buffer creation copies those Values instead.
    pub fn to_value(self) -> neovm_value::value::Value {
        use neovm_value::value::Value;
        match self {
            SlotDefault::Const(v) => v.value(),
            SlotDefault::LazyFixnum(n) => Value::fixnum(n),
            SlotDefault::LazyString(s) => Value::string(s),
            SlotDefault::LazyUnibyte(s) => Value::unibyte_string(s),
            SlotDefault::LazySymbol(s) => Value::symbol(s),
            SlotDefault::LazyCwd => {
                #[cfg(any(test, feature = "test-support"))]
                SLOT_DEFAULT_CWD_LOOKUPS.set(SLOT_DEFAULT_CWD_LOOKUPS.get().saturating_add(1));
                std::env::current_dir()
                    .map_or_else(
                        |_| ForeignBytes::from("/"),
                        |directory| ForeignBytes::from_host_path(&directory).as_directory(),
                    )
                    .into_unibyte_value()
            }
        }
    }
}

/// Every slot's install-time default, materialized once. GNU's
/// `init_buffer_once` builds `buffer_defaults` the same way
/// (`buffer.c:4828-4889`), and a new buffer copies values rather than
/// recomputing them (`reset_buffer`, `buffer.c:1088`, and
/// `reset_buffer_local_variables`, `buffer.c:1136`).
fn materialize_slot_defaults() -> [neovm_value::value::Value; BUFFER_SLOT_COUNT] {
    let mut values = [neovm_value::value::Value::NIL; BUFFER_SLOT_COUNT];
    for info in BUFFER_SLOT_INFO {
        values[info.offset.index()] = info.default.to_value();
    }
    values
}

/// Global `buffer_defaults` slot values (`(default-value ...)`), matching GNU
/// `init_buffer_once` (`src/buffer.c:4816-4890`): `mode-name` and
/// `default-directory` stay `nil` in `buffer_defaults`, while fresh buffer
/// instances receive `"Fundamental"` and cwd from `slot_seeds`.
fn materialize_buffer_defaults() -> [neovm_value::value::Value; BUFFER_SLOT_COUNT] {
    let mut values = materialize_slot_defaults();
    values[BUFFER_SLOT_MODE_NAME.index()] = neovm_value::value::Value::NIL;
    values[BUFFER_SLOT_DEFAULT_DIRECTORY.index()] = neovm_value::value::Value::NIL;
    values
}

/// Per-slot metadata. Mirrors a GNU `defvar_per_buffer` entry.
#[derive(Copy, Clone, Debug)]
pub struct BufferSlotInfo {
    /// Lisp variable name (also used as the obarray symbol name).
    pub name: &'static str,
    /// Index into [`Buffer::slots`].
    pub offset: BufferSlot,
    /// Default value installed into every fresh buffer's slot.
    pub default: SlotDefault,
    /// Predicate checked by `store_symval_forwarding` on writes to a live
    /// buffer slot.
    pub predicate: BufferSlotPredicate,
    /// Whether `kill-all-local-variables` resets this *always-local*
    /// slot back to its default. Mirrors the explicit reset block at
    /// the top of GNU's `reset_buffer_local_variables`
    /// (`buffer.c:1143-1158`), which sets `bset_major_mode`,
    /// `bset_mode_name`, `bset_invisibility_spec`, the case tables,
    /// and the keymap. Other always-local slots
    /// (`buffer-file-name`, `default-directory`, etc.) are NOT
    /// reset and this flag stays `false` for them.
    ///
    /// **For conditional slots (`local_flags_idx >= 0`), use
    /// `permanent_local` instead** — conditional slots are reset by
    /// default and `permanent_local: true` opts them out.
    pub(crate) reset_on_kill: bool,
    /// Whether this *conditional* slot should be preserved across
    /// `kill-all-local-variables`. Mirrors GNU's
    /// `buffer_permanent_local_flags[idx]` table
    /// (`buffer.c:109,4751,4767`). Only `truncate-lines` and
    /// `buffer-file-coding-system` are marked permanent in upstream
    /// GNU; both survive the major-mode change.
    ///
    /// For always-local slots this field is ignored — always-local
    /// slots are governed by `reset_on_kill`.
    pub(crate) permanent_local: bool,
    /// GNU `buffer_local_flags` index. Mirrors `buffer.c:4703-4791`:
    /// - `-1`: always-local — every buffer has its own value, the
    ///   slot is authoritative without consulting `local_flags`.
    /// - `>= 0`: conditional — the slot only holds a per-buffer
    ///   value when the corresponding bit in
    ///   [`Buffer::local_flags`] is set; otherwise reads fall
    ///   through to [`BufferManager::buffer_defaults`].
    ///
    /// Phase 10A-C only used the always-local arm; Phase 10D adds
    /// conditional slots. The numeric index also serves as the bit
    /// position in `Buffer::local_flags` (NeoMacs collapses GNU's
    /// separate offset and `local_flags_idx` to keep dispatch a
    /// single bit shift).
    pub local_flags_idx: i16,
    /// Whether `install_buffer_objfwd` should install a FORWARDED
    /// symbol for this slot's `name`. GNU's DEFVAR_PER_BUFFER entries
    /// all become forwarded symbols (`syntax-table` / `category-table`
    /// / case tables are NOT DEFVAR_PER_BUFFER — they live in the
    /// BVAR slot block but are only accessible through builtins like
    /// `Fsyntax_table`). Setting this to `false` keeps the slot in
    /// the BVAR block (same storage, GC tracing, pdump round-trip)
    /// but leaves the symbol of that name untouched, matching GNU.
    pub install_as_forwarder: bool,
}

/// The complete table of `BUFFER_OBJFWD`-style slots. Phase 10C started
/// with the four names that Phase 8b moved to slots; subsequent Phase
/// 10C commits will add more entries as additional always-local
/// variables migrate from BufferLocals into the slot table.
pub const BUFFER_SLOT_INFO: &[BufferSlotInfo] = &[
    BufferSlotInfo {
        name: "buffer-file-name",
        offset: BUFFER_SLOT_FILE_NAME,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::String,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-auto-save-file-name",
        offset: BUFFER_SLOT_AUTO_SAVE_FILE_NAME,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::String,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-read-only",
        offset: BUFFER_SLOT_READ_ONLY,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "enable-multibyte-characters",
        offset: BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-file-truename",
        offset: BUFFER_SLOT_FILE_TRUENAME,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::String,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU buffer.c:5381 — default-directory defaults to the
        // process cwd resolved at startup. The slot table can't
        // compute that at const time so we use SlotDefault::LazyCwd
        // which calls std::env::current_dir() at install time.
        name: "default-directory",
        offset: BUFFER_SLOT_DEFAULT_DIRECTORY,
        default: SlotDefault::LazyCwd,
        predicate: BufferSlotPredicate::String,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-saved-size",
        offset: BUFFER_SLOT_SAVED_SIZE,
        default: SlotDefault::LazyFixnum(0),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-backed-up",
        offset: BUFFER_SLOT_BACKED_UP,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-file-format",
        offset: BUFFER_SLOT_FILE_FORMAT,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-auto-save-file-format",
        offset: BUFFER_SLOT_AUTO_SAVE_FILE_FORMAT,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "major-mode",
        offset: BUFFER_SLOT_MAJOR_MODE,
        default: SlotDefault::LazySymbol("fundamental-mode"),
        predicate: BufferSlotPredicate::Symbol,
        reset_on_kill: true,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "local-minor-modes",
        offset: BUFFER_SLOT_LOCAL_MINOR_MODES,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "mode-name",
        offset: BUFFER_SLOT_MODE_NAME,
        default: SlotDefault::LazyString("Fundamental"),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: true,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "mark-active",
        offset: BUFFER_SLOT_MARK_ACTIVE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "point-before-scroll",
        offset: BUFFER_SLOT_POINT_BEFORE_SCROLL,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-display-count",
        offset: BUFFER_SLOT_DISPLAY_COUNT,
        default: SlotDefault::LazyFixnum(0),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        name: "buffer-display-time",
        offset: BUFFER_SLOT_DISPLAY_TIME,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU sets this to t (a magic-bag value), not nil. The
        // legacy ALWAYS_LOCAL_BUFFER_LOCAL_NAMES table also used
        // Value::T, matching `init_buffer_once`.
        name: "buffer-invisibility-spec",
        offset: BUFFER_SLOT_INVISIBILITY_SPEC,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: true,
        local_flags_idx: -1,
        install_as_forwarder: true,
        permanent_local: false,
    },
    // Phase 10D conditional slots --------------------------------
    BufferSlotInfo {
        // GNU `buffer.c:4866` — fill_column defaults to 70.
        // GNU `buffer.c:4754` assigns this slot a positive index
        // in `buffer_local_flags`. NeoMacs reuses `offset` as the
        // bit index in `Buffer::local_flags`.
        name: "fill-column",
        offset: BUFFER_SLOT_FILL_COLUMN,
        default: SlotDefault::LazyFixnum(70),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_FILL_COLUMN.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4848` — tab-width defaults to 8.
        name: "tab-width",
        offset: BUFFER_SLOT_TAB_WIDTH,
        default: SlotDefault::LazyFixnum(8),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_TAB_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4867` — left-margin defaults to 0.
        name: "left-margin",
        offset: BUFFER_SLOT_LEFT_MARGIN,
        default: SlotDefault::LazyFixnum(0),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_LEFT_MARGIN.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4835` — abbrev-mode defaults to nil.
        name: "abbrev-mode",
        offset: BUFFER_SLOT_ABBREV_MODE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_ABBREV_MODE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4836` — overwrite-mode defaults to nil.
        name: "overwrite-mode",
        offset: BUFFER_SLOT_OVERWRITE_MODE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::OverwriteMode,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_OVERWRITE_MODE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4838` — selective-display defaults to nil.
        name: "selective-display",
        offset: BUFFER_SLOT_SELECTIVE_DISPLAY,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SELECTIVE_DISPLAY.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4839` — selective-display-ellipses defaults to t.
        name: "selective-display-ellipses",
        offset: BUFFER_SLOT_SELECTIVE_DISPLAY_ELLIPSES,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SELECTIVE_DISPLAY_ELLIPSES.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4849` — truncate-lines defaults to nil.
        // GNU `buffer.c:4751` flags this as `permanent_local`; the
        // `permanent_local` semantics aren't yet wired (Phase 10D
        // step 5+ will add a dedicated field), so for now we leave
        // `reset_on_kill` false to mirror the most common path.
        name: "truncate-lines",
        offset: BUFFER_SLOT_TRUNCATE_LINES,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_TRUNCATE_LINES.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: true,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4850` — word-wrap defaults to nil.
        name: "word-wrap",
        offset: BUFFER_SLOT_WORD_WRAP,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_WORD_WRAP.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4851` — ctl-arrow defaults to t.
        name: "ctl-arrow",
        offset: BUFFER_SLOT_CTL_ARROW,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_CTL_ARROW.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4837` — auto-fill-function defaults to nil.
        name: "auto-fill-function",
        offset: BUFFER_SLOT_AUTO_FILL_FUNCTION,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_AUTO_FILL_FUNCTION.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4832` — mode-line-format defaults to "%-".
        // Layout engine reads via `effective_buffer_value`, which
        // was updated to consult the slot table directly.
        name: "mode-line-format",
        offset: BUFFER_SLOT_MODE_LINE_FORMAT,
        default: SlotDefault::LazyString("%-"),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_MODE_LINE_FORMAT.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4833` — header-line-format defaults to nil.
        name: "header-line-format",
        offset: BUFFER_SLOT_HEADER_LINE_FORMAT,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_HEADER_LINE_FORMAT.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4834` — tab-line-format defaults to nil.
        name: "tab-line-format",
        offset: BUFFER_SLOT_TAB_LINE_FORMAT,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_TAB_LINE_FORMAT.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    //
    // Phase 10D step 5 batch 2 — display/bidi/fringe/scroll-bar slots.
    BufferSlotInfo {
        // GNU `buffer.c:4852` — bidi-display-reordering defaults to t.
        name: "bidi-display-reordering",
        offset: BUFFER_SLOT_BIDI_DISPLAY_REORDERING,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BIDI_DISPLAY_REORDERING.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4853` — bidi-paragraph-direction defaults to nil.
        name: "bidi-paragraph-direction",
        offset: BUFFER_SLOT_BIDI_PARAGRAPH_DIRECTION,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BIDI_PARAGRAPH_DIRECTION.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4854` — bidi-paragraph-start-re defaults to nil.
        name: "bidi-paragraph-start-re",
        offset: BUFFER_SLOT_BIDI_PARAGRAPH_START_RE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BIDI_PARAGRAPH_START_RE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4855` — bidi-paragraph-separate-re defaults to nil.
        name: "bidi-paragraph-separate-re",
        offset: BUFFER_SLOT_BIDI_PARAGRAPH_SEPARATE_RE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BIDI_PARAGRAPH_SEPARATE_RE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4856` — cursor-type defaults to t.
        name: "cursor-type",
        offset: BUFFER_SLOT_CURSOR_TYPE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_CURSOR_TYPE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4857` — extra-line-spacing defaults to nil.
        name: "line-spacing",
        offset: BUFFER_SLOT_LINE_SPACING,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_LINE_SPACING.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4861` — text-conversion-style defaults to nil.
        name: "text-conversion-style",
        offset: BUFFER_SLOT_TEXT_CONVERSION_STYLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_TEXT_CONVERSION_STYLE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4862` — cursor-in-non-selected-windows defaults to t.
        name: "cursor-in-non-selected-windows",
        offset: BUFFER_SLOT_CURSOR_IN_NON_SELECTED_WINDOWS,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_CURSOR_IN_NON_SELECTED_WINDOWS.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4871` — left-margin-cols defaults to 0.
        name: "left-margin-width",
        offset: BUFFER_SLOT_LEFT_MARGIN_WIDTH,
        default: SlotDefault::LazyFixnum(0),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_LEFT_MARGIN_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4872` — right-margin-cols defaults to 0.
        name: "right-margin-width",
        offset: BUFFER_SLOT_RIGHT_MARGIN_WIDTH,
        default: SlotDefault::LazyFixnum(0),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_RIGHT_MARGIN_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4873` — left-fringe-width defaults to nil.
        name: "left-fringe-width",
        offset: BUFFER_SLOT_LEFT_FRINGE_WIDTH,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_LEFT_FRINGE_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4874` — right-fringe-width defaults to nil.
        name: "right-fringe-width",
        offset: BUFFER_SLOT_RIGHT_FRINGE_WIDTH,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_RIGHT_FRINGE_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4875` — fringes-outside-margins defaults to nil.
        name: "fringes-outside-margins",
        offset: BUFFER_SLOT_FRINGES_OUTSIDE_MARGINS,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_FRINGES_OUTSIDE_MARGINS.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4876` — scroll-bar-width defaults to nil.
        name: "scroll-bar-width",
        offset: BUFFER_SLOT_SCROLL_BAR_WIDTH,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SCROLL_BAR_WIDTH.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4877` — scroll-bar-height defaults to nil.
        name: "scroll-bar-height",
        offset: BUFFER_SLOT_SCROLL_BAR_HEIGHT,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Integer,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SCROLL_BAR_HEIGHT.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4878` — vertical-scroll-bar defaults to t.
        name: "vertical-scroll-bar",
        offset: BUFFER_SLOT_VERTICAL_SCROLL_BAR,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::VerticalScrollBar,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_VERTICAL_SCROLL_BAR.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4879` — horizontal-scroll-bar defaults to t.
        name: "horizontal-scroll-bar",
        offset: BUFFER_SLOT_HORIZONTAL_SCROLL_BAR,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_HORIZONTAL_SCROLL_BAR.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4880` — indicate-empty-lines defaults to nil.
        name: "indicate-empty-lines",
        offset: BUFFER_SLOT_INDICATE_EMPTY_LINES,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_INDICATE_EMPTY_LINES.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4881` — indicate-buffer-boundaries defaults to nil.
        name: "indicate-buffer-boundaries",
        offset: BUFFER_SLOT_INDICATE_BUFFER_BOUNDARIES,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_INDICATE_BUFFER_BOUNDARIES.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4882` — fringe-indicator-alist defaults to nil.
        name: "fringe-indicator-alist",
        offset: BUFFER_SLOT_FRINGE_INDICATOR_ALIST,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_FRINGE_INDICATOR_ALIST.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4883` — fringe-cursor-alist defaults to nil.
        name: "fringe-cursor-alist",
        offset: BUFFER_SLOT_FRINGE_CURSOR_ALIST,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_FRINGE_CURSOR_ALIST.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4884` — scroll-up-aggressively defaults to nil.
        name: "scroll-up-aggressively",
        offset: BUFFER_SLOT_SCROLL_UP_AGGRESSIVELY,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Fraction,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SCROLL_UP_AGGRESSIVELY.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4885` — scroll-down-aggressively defaults to nil.
        name: "scroll-down-aggressively",
        offset: BUFFER_SLOT_SCROLL_DOWN_AGGRESSIVELY,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Fraction,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SCROLL_DOWN_AGGRESSIVELY.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4868` — cache-long-scans defaults to t.
        name: "cache-long-scans",
        offset: BUFFER_SLOT_CACHE_LONG_SCANS,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::T),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_CACHE_LONG_SCANS.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4840` — abbrev-table defaults to nil.
        name: "local-abbrev-table",
        offset: BUFFER_SLOT_LOCAL_ABBREV_TABLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_LOCAL_ABBREV_TABLE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4841` — display-table defaults to nil.
        name: "buffer-display-table",
        offset: BUFFER_SLOT_BUFFER_DISPLAY_TABLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BUFFER_DISPLAY_TABLE.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.c:4865` — buffer-file-coding-system defaults to nil.
        // GNU buffer.c:4767 flags this as `permanent_local`; the
        // permanent semantics are deferred until step 5+ adds the
        // dedicated field.
        name: "buffer-file-coding-system",
        offset: BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM.local_flags_idx(),
        install_as_forwarder: true,
        permanent_local: true,
    },
    // ---------- Internal-only slots (not exposed as Lisp variables) ----------
    //
    // These slots mirror GNU BVAR fields that are NOT `DEFVAR_PER_BUFFER`'d.
    // The slot offset lives in `Buffer::slots[]` so the storage, GC tracing,
    // pdump round-trip, and local_flags machinery all work uniformly, but the
    // `install_as_forwarder: false` flag tells the install loop to leave the
    // corresponding symbol alone — matching GNU where `(symbol-value
    // 'syntax-table)` signals void-variable.
    BufferSlotInfo {
        // GNU `buffer.h:391` `syntax_table_` + `buffer.c:4758` conditional
        // local_flags entry. Read via `Fsyntax_table` / written via
        // `Fset_syntax_table` (which also `SET_PER_BUFFER_VALUE_P`).
        name: "syntax-table",
        offset: BUFFER_SLOT_SYNTAX_TABLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_SYNTAX_TABLE.local_flags_idx(),
        install_as_forwarder: false,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.h:394` `category_table_` + `buffer.c:4760` conditional
        // local_flags entry. Read via `Fcategory_table` / written via
        // `Fset_category_table`.
        name: "category-table",
        offset: BUFFER_SLOT_CATEGORY_TABLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: BUFFER_SLOT_CATEGORY_TABLE.local_flags_idx(),
        install_as_forwarder: false,
        permanent_local: false,
    },
    BufferSlotInfo {
        // GNU `buffer.h:408-417` `downcase_table_` / `upcase_table_` /
        // `case_canon_table_` / `case_eqv_table_` + `buffer.c:4731-4734`
        // always-local (flag=0) entries. NeoMacs collapses the four GNU
        // slots into a single downcase char-table whose extras[0..2] hold
        // the upcase / canonicalize / equivalence subsidiary tables —
        // the same value shape `Fcurrent_case_table` returns. Read via
        // `Fcurrent_case_table` / written via `Fset_case_table`.
        name: "case-table",
        offset: BUFFER_SLOT_CASE_TABLE,
        default: SlotDefault::Const(neovm_value::tagged::transport::ImmediateValue::NIL),
        predicate: BufferSlotPredicate::Unrestricted,
        reset_on_kill: false,
        local_flags_idx: -1,
        install_as_forwarder: false,
        permanent_local: false,
    },
];

/// Look up a [`BufferSlotInfo`] by Lisp variable name. Returns `None`
/// for non-slot-backed names.
///
/// Only returns entries with `install_as_forwarder: true` — the
/// Lisp-visible slots. Internal BVAR-only slots (`syntax-table`,
/// `category-table`, `case-table`) are addressed by their
/// dedicated slot offset constants instead of by name, matching
/// GNU where those symbols signal void-variable if read as Lisp
/// variables.
pub fn lookup_buffer_slot(name: &str) -> Option<&'static BufferSlotInfo> {
    static BUFFER_SLOT_NAME_MAP: OnceLock<FxHashMap<&'static str, &'static BufferSlotInfo>> =
        OnceLock::new();
    BUFFER_SLOT_NAME_MAP
        .get_or_init(|| {
            let mut map = FxHashMap::default();
            for info in BUFFER_SLOT_INFO {
                if info.install_as_forwarder {
                    map.insert(info.name, info);
                }
            }
            map
        })
        .get(name)
        .copied()
}

fn buffer_slot_sym_map() -> &'static [Option<&'static BufferSlotInfo>] {
    static BUFFER_SLOT_SYM_MAP: OnceLock<Box<[Option<&'static BufferSlotInfo>]>> = OnceLock::new();
    BUFFER_SLOT_SYM_MAP
        .get_or_init(|| {
            let mut entries: Vec<Option<&'static BufferSlotInfo>> = Vec::new();
            let mut metas: Vec<Option<BufferSlotMeta>> = Vec::new();
            for info in BUFFER_SLOT_INFO {
                if !info.install_as_forwarder {
                    continue;
                }
                let sym_id = intern(info.name);
                let index = sym_id.to_raw() as usize;
                if entries.len() <= index {
                    entries.resize(index + 1, None);
                    metas.resize(index + 1, None);
                }
                entries[index] = Some(info);
                metas[index] = Some(BufferSlotMeta {
                    offset: info.offset,
                    local_flags_idx: info.local_flags_idx,
                });
            }
            neovm_value::value::buffer_vocab::install_slot_meta_table(metas.into_boxed_slice());
            entries.into_boxed_slice()
        })
        .as_ref()
}

/// Force the buffer slot schema and its value-layer `BufferSlotMeta` registry to be
/// built. Called during evaluator construction, before any value-layer slot
/// reader can run.
#[doc(hidden)]
pub fn force_slot_schema_install() {
    let _ = buffer_slot_sym_map();
}

pub fn lookup_buffer_slot_by_sym_id(sym_id: SymId) -> Option<&'static BufferSlotInfo> {
    buffer_slot_sym_map()
        .get(sym_id.to_raw() as usize)
        .and_then(|slot| *slot)
}

/// The curated set of per-buffer (`DEFVAR_PER_BUFFER`) variables whose
/// value affects how a window is laid out / painted, mirroring GNU's
/// `struct buffer` display slots (`src/buffer.c:5117-5899`).
///
/// In GNU Emacs there is *no* per-variable "redisplay" flag fired inside
/// the `setq`/`set` store path; instead `redisplay_window` re-reads every
/// live buffer-local display slot each cycle and the current-matrix diff
/// repaints any change (`src/xdisp.c:20535-20566`). Neomacs adds an
/// aggressive optimization GNU lacks — it short-circuits redisplay on an
/// unchanged `RedisplaySignature` — so to remain faithful it must mark
/// `variable_affects_display` keyed by `SymId`, for the hot variable-set
/// path. Derived directly from [`neovm_value::display_vocab::WindowLayoutVariable::display_invalidating_vars`]
/// so there is one authoritative list shared with every layout reader.
///
/// The three chrome formats. GNU reaches these through the same
/// `add-variable-watcher` list as the other display variables
/// (lisp/frame.el:3752-3779), but their effect is narrower: changing one
/// invalidates a window's mode / header / tab line specifically, which is the
/// flag redisplay's chrome skip consults.
const CHROME_FORMAT_VARS: &[&str] = &["mode-line-format", "header-line-format", "tab-line-format"];

/// Whether this NAME is one of the chrome formats. The by-name form exists for
/// the window-parameter path, which carries a symbol name rather than the
/// `SymId` the hot variable-set chokepoint has.
pub fn variable_affects_chrome(name: &str) -> bool {
    CHROME_FORMAT_VARS.contains(&name)
}

/// Whether setting this variable invalidates chrome (mode / header / tab
/// line). A subset of [`variable_affects_display_by_sym_id`].
pub fn variable_affects_chrome_by_sym_id(sym_id: SymId) -> bool {
    static CHROME_VAR_BY_SYM: OnceLock<Box<[bool]>> = OnceLock::new();
    CHROME_VAR_BY_SYM
        .get_or_init(|| {
            let mut entries: Vec<bool> = Vec::new();
            for &name in CHROME_FORMAT_VARS {
                let id = intern(name);
                let index = id.to_raw() as usize;
                if entries.len() <= index {
                    entries.resize(index + 1, false);
                }
                entries[index] = true;
            }
            entries.into_boxed_slice()
        })
        .get(sym_id.to_raw() as usize)
        .copied()
        .unwrap_or(false)
}

pub fn variable_affects_display_by_sym_id(sym_id: SymId) -> bool {
    static DISPLAY_VAR_BY_SYM: OnceLock<Box<[bool]>> = OnceLock::new();
    DISPLAY_VAR_BY_SYM
        .get_or_init(|| {
            let mut entries: Vec<bool> = Vec::new();
            for var in neovm_value::display_vocab::WindowLayoutVariable::display_invalidating_vars()
            {
                let index = var.sym_id().to_raw() as usize;
                if entries.len() <= index {
                    entries.resize(index + 1, false);
                }
                entries[index] = true;
            }
            entries.into_boxed_slice()
        })
        .get(sym_id.to_raw() as usize)
        .copied()
        .unwrap_or(false)
}

/// Whether `slot` backs a display-affecting buffer variable.
///
/// Computed once as a 64-bit mask from [`BUFFER_SLOT_INFO`] and
/// [`variable_affects_display_by_sym_id`] so hot slot writes check display
/// relevance in a single bit test.
#[inline]
pub fn buffer_slot_affects_display(slot: BufferSlot) -> bool {
    static DISPLAY_SLOT_MASK: OnceLock<u64> = OnceLock::new();
    let mask = *DISPLAY_SLOT_MASK.get_or_init(|| {
        const { assert!(BUFFER_SLOT_COUNT <= 64) };
        let mut bits = 0u64;
        for info in BUFFER_SLOT_INFO {
            if variable_affects_display_by_sym_id(intern(info.name)) {
                bits |= 1u64 << (info.offset.index() as u32);
            }
        }
        bits
    });
    (mask & (1u64 << (slot.index() as u32))) != 0
}

/// Whether a `let` bind/unwind/thread-switch transition on `sym_id` must call
/// `invalidate_redisplay()` (derived from
/// [`neovm_value::display_vocab::WindowLayoutVariable::invalidates_redisplay_on_let`]).
pub fn variable_invalidates_redisplay_on_let_by_sym_id(sym_id: SymId) -> bool {
    use strum::VariantArray;

    static LET_INVALIDATING_BY_SYM: OnceLock<Box<[bool]>> = OnceLock::new();
    LET_INVALIDATING_BY_SYM
        .get_or_init(|| {
            let mut entries: Vec<bool> = Vec::new();
            for &var in neovm_value::display_vocab::WindowLayoutVariable::VARIANTS {
                if !var.invalidates_redisplay_on_let() {
                    continue;
                }
                let index = var.sym_id().to_raw() as usize;
                if entries.len() <= index {
                    entries.resize(index + 1, false);
                }
                entries[index] = true;
            }
            entries.into_boxed_slice()
        })
        .get(sym_id.to_raw() as usize)
        .copied()
        .unwrap_or(false)
}

/// Neomacs stores per-buffer slots in a compact Rust table, but GNU exposes
/// their C `struct buffer` order through `buffer-local-variables`: it walks
/// from `name_` through `cursor_in_non_selected_windows_` and prepends each
/// visible slot.  Keep that externally visible walk independent from the
/// internal slot-offset numbering.
const GNU_STRUCT_BUFFER_SLOT_ORDER: &[BufferSlot] = &[
    BUFFER_SLOT_FILE_NAME,
    BUFFER_SLOT_DEFAULT_DIRECTORY,
    BUFFER_SLOT_BACKED_UP,
    BUFFER_SLOT_SAVED_SIZE,
    BUFFER_SLOT_AUTO_SAVE_FILE_NAME,
    BUFFER_SLOT_READ_ONLY,
    BUFFER_SLOT_MAJOR_MODE,
    BUFFER_SLOT_LOCAL_MINOR_MODES,
    BUFFER_SLOT_MODE_NAME,
    BUFFER_SLOT_MODE_LINE_FORMAT,
    BUFFER_SLOT_HEADER_LINE_FORMAT,
    BUFFER_SLOT_TAB_LINE_FORMAT,
    BUFFER_SLOT_LOCAL_ABBREV_TABLE,
    BUFFER_SLOT_SYNTAX_TABLE,
    BUFFER_SLOT_CATEGORY_TABLE,
    BUFFER_SLOT_TAB_WIDTH,
    BUFFER_SLOT_FILL_COLUMN,
    BUFFER_SLOT_LEFT_MARGIN,
    BUFFER_SLOT_AUTO_FILL_FUNCTION,
    BUFFER_SLOT_CASE_TABLE,
    BUFFER_SLOT_TRUNCATE_LINES,
    BUFFER_SLOT_WORD_WRAP,
    BUFFER_SLOT_CTL_ARROW,
    BUFFER_SLOT_BIDI_DISPLAY_REORDERING,
    BUFFER_SLOT_BIDI_PARAGRAPH_DIRECTION,
    BUFFER_SLOT_BIDI_PARAGRAPH_SEPARATE_RE,
    BUFFER_SLOT_BIDI_PARAGRAPH_START_RE,
    BUFFER_SLOT_SELECTIVE_DISPLAY,
    BUFFER_SLOT_SELECTIVE_DISPLAY_ELLIPSES,
    BUFFER_SLOT_OVERWRITE_MODE,
    BUFFER_SLOT_ABBREV_MODE,
    BUFFER_SLOT_BUFFER_DISPLAY_TABLE,
    BUFFER_SLOT_MARK_ACTIVE,
    BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS,
    BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM,
    BUFFER_SLOT_FILE_FORMAT,
    BUFFER_SLOT_AUTO_SAVE_FILE_FORMAT,
    BUFFER_SLOT_CACHE_LONG_SCANS,
    BUFFER_SLOT_POINT_BEFORE_SCROLL,
    BUFFER_SLOT_FILE_TRUENAME,
    BUFFER_SLOT_INVISIBILITY_SPEC,
    BUFFER_SLOT_DISPLAY_COUNT,
    BUFFER_SLOT_LEFT_MARGIN_WIDTH,
    BUFFER_SLOT_RIGHT_MARGIN_WIDTH,
    BUFFER_SLOT_LEFT_FRINGE_WIDTH,
    BUFFER_SLOT_RIGHT_FRINGE_WIDTH,
    BUFFER_SLOT_FRINGES_OUTSIDE_MARGINS,
    BUFFER_SLOT_SCROLL_BAR_WIDTH,
    BUFFER_SLOT_SCROLL_BAR_HEIGHT,
    BUFFER_SLOT_VERTICAL_SCROLL_BAR,
    BUFFER_SLOT_HORIZONTAL_SCROLL_BAR,
    BUFFER_SLOT_INDICATE_EMPTY_LINES,
    BUFFER_SLOT_INDICATE_BUFFER_BOUNDARIES,
    BUFFER_SLOT_FRINGE_INDICATOR_ALIST,
    BUFFER_SLOT_FRINGE_CURSOR_ALIST,
    BUFFER_SLOT_DISPLAY_TIME,
    BUFFER_SLOT_SCROLL_UP_AGGRESSIVELY,
    BUFFER_SLOT_SCROLL_DOWN_AGGRESSIVELY,
    BUFFER_SLOT_CURSOR_TYPE,
    BUFFER_SLOT_LINE_SPACING,
    BUFFER_SLOT_TEXT_CONVERSION_STYLE,
    BUFFER_SLOT_CURSOR_IN_NON_SELECTED_WINDOWS,
];

fn buffer_slot_info_by_offset(offset: BufferSlot) -> Option<&'static BufferSlotInfo> {
    BUFFER_SLOT_INFO.iter().find(|info| info.offset == offset)
}

/// Lisp name of the undo-list variable; reads and writes route through
/// [`SharedUndoState`], not the plain slot array (see `buffer_local_value`).
pub(crate) const BUFFER_UNDO_LIST_NAME: &str = "buffer-undo-list";

static BUFFER_UNDO_LIST_SYM: OnceLock<SymId> = OnceLock::new();

fn buffer_undo_list_sym() -> SymId {
    *BUFFER_UNDO_LIST_SYM.get_or_init(|| intern(BUFFER_UNDO_LIST_NAME))
}

/// A Lisp-visible buffer local whose backing store is neither a generic
/// `Buffer::slots` entry nor `local_var_alist`.
///
/// GNU represents `buffer-undo-list` as a `DEFVAR_PER_BUFFER` forwarder. In
/// Neomacs its value must instead live in [`SharedUndoState`] so indirect
/// buffers share one undo history. Keeping that exception in a closed enum
/// lets hot variable-read paths distinguish it by symbol identity without
/// probing every ordinary nil-valued global through the generic buffer-local
/// lookup machinery.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum DedicatedBufferLocal {
    UndoList,
}

impl DedicatedBufferLocal {
    #[inline]
    #[doc(hidden)]
    pub fn from_sym_id(sym_id: SymId) -> Option<Self> {
        (sym_id == buffer_undo_list_sym()).then_some(Self::UndoList)
    }

    /// Call-free fast predicate: returns `true` only when `buffer-undo-list`
    /// has already been interned AND `sym_id` is proven not to be it. Callers
    /// that receive `false` fall back to [`Self::from_sym_id`]. Keeping the
    /// `OnceLock` initialization out of the caller lets leaf readers such as
    /// `Vm::fast_path_var_ref` stay push-free and frame-free.
    #[inline(always)]
    #[doc(hidden)]
    pub fn is_not_dedicated_fast(sym_id: SymId) -> bool {
        BUFFER_UNDO_LIST_SYM
            .get()
            .is_some_and(|&undo_id| sym_id != undo_id)
    }

    #[inline]
    #[doc(hidden)]
    pub fn read(self, buffer: &Buffer) -> Value {
        match self {
            Self::UndoList => buffer.get_undo_list(),
        }
    }
}

/// Verdict for one entry during [`LocalVariableBindings::retain_bindings`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BindingRetention {
    /// Leave the binding cons linked into the list.
    Keep,
    /// Unlink the binding cons.
    Drop,
}

/// Lisp-visible per-buffer bindings plus a derived identity index.
///
/// GNU keeps these bindings solely in `buffer.local_var_alist` and resolves
/// them with `assq_no_quit` (`data.c:2409`). The Lisp alist remains Neomacs's
/// only source of truth as well; the map only remembers each symbol's first
/// binding cons. Reading the cons cdr preserves GNU's in-place update
/// semantics, including the `Qunbound` marker, without copying binding values
/// into a second store.
///
/// Keeping the alist private to this type makes cache coherence a compile-time
/// property: in-place value changes retain the indexed cons, while every
/// structural replacement invalidates the derived map. Structural edits that
/// unlink interior entries must go through [`Self::retain_bindings`], which
/// splices and invalidates on one path -- [`Self::replace_alist`]'s
/// head-identity fast path cannot see such an edit.
struct LocalVariableBindings {
    alist: Value,
    index: RefCell<Option<FxHashMap<SymId, Value>>>,
    /// The host-mirrored variables this list may hold an entry for. A bit may
    /// be stale-set (it costs a buffer switch a republish) but never
    /// stale-clear: a clear bit tells the switch the variable shows its
    /// default here. Every edit of the list goes through this type, so each
    /// one keeps the mask a superset.
    host_mirrors: HostMirrorMask,
}

/// The host-mirrored variables with an entry in ALIST, walking from its head
/// up to (not including) the cons STOP. The flag says whether STOP was met.
fn host_mirrors_of_alist_prefix(alist: Value, stop: Value) -> (HostMirrorMask, bool) {
    let mut mask = HostMirrorMask::EMPTY;
    let mut cursor = alist;
    while cursor.is_cons() {
        if cursor.bits() == stop.bits() {
            return (mask, true);
        }
        let entry = cursor.cons_car();
        if entry.is_cons()
            && let Some(id) = entry.cons_car().as_bare_symbol_id()
        {
            mask |= HostMirrorMask::of_symbol(id);
        }
        cursor = cursor.cons_cdr();
    }
    (mask, false)
}

impl Clone for LocalVariableBindings {
    fn clone(&self) -> Self {
        Self::from_alist(self.alist)
    }
}

impl LocalVariableBindings {
    fn from_alist(alist: Value) -> Self {
        Self {
            alist,
            index: RefCell::new(None),
            host_mirrors: host_mirrors_of_alist_prefix(alist, Value::NIL).0,
        }
    }

    /// The host-mirrored variables this list holds an entry for, counted
    /// from the list itself (the stored mask is a superset of it).
    fn host_mirrors_counted(&self) -> HostMirrorMask {
        host_mirrors_of_alist_prefix(self.alist, Value::NIL).0
    }

    fn as_lisp_alist(&self) -> Value {
        self.alist
    }

    fn replace_alist(&mut self, alist: Value) {
        // Identity guard: every LOCALIZED Bind/Set routes through
        // `set_internal_localized`, which either writes an existing entry's
        // cdr IN PLACE (alist head unchanged - the overwhelmingly common
        // case, dozens of times per keystroke via let-bound buffer-locals)
        // or prepends a new cons (new head). It never splices interior
        // entries, so an identical head proves identical structure and the
        // index's SymId -> entry-cons mapping is still live (values are read
        // through cons_cdr at lookup time). Unconditional invalidation here
        // made `has_buffer_local_by_sym_id` rebuild the whole index ~28x per
        // keystroke (~3.2M Ir of the 133M type-sim steady window).
        //
        // A caller that unlinks an INTERIOR entry breaks that premise: the
        // head cons is unchanged, so the guard would keep an index still
        // mapping the unlinked symbol to its orphaned cons. Such callers must
        // not come through here at all -- [`Self::retain_bindings`] performs
        // the whole filter inside this type so the invalidation cannot be
        // separated from the splice.
        if self.alist.bits() == alist.bits() {
            return;
        }
        // Entries prepended in front of the old head add their bits; a list
        // that no longer reaches the old head is counted whole.
        let (added, kept_old) = host_mirrors_of_alist_prefix(alist, self.alist);
        if kept_old {
            self.host_mirrors |= added;
        } else {
            self.host_mirrors = added;
        }
        self.alist = alist;
        *self.index.get_mut() = None;
    }

    /// Filter the binding list in place, keeping the entries for which
    /// `decide` returns [`BindingRetention::Keep`].
    ///
    /// This is GNU's `reset_buffer_local_variables' splice
    /// (`src/buffer.c:1168-1225'): a `last' cursor walks the list and each
    /// dropped entry is unlinked with `XSETCDR (last, XCDR (tmp))', so a
    /// retained entry keeps its original cons cell and any BLV valcell
    /// pointing at it stays live.
    ///
    /// `decide` receives the binding cons `(SYMBOL . VALUE)` itself, so a
    /// caller may also rewrite a retained entry's cdr in place (GNU's
    /// `permanent-local-hook' partial preserve) before returning `Keep`.
    ///
    /// Filtering is the one structural edit that can leave the head cons
    /// identical while unlinking interior entries, which is precisely what
    /// [`Self::replace_alist`]'s identity guard cannot detect. Owning the walk
    /// here makes that hazard unrepresentable: the index is dropped on the
    /// same code path that performs the splice.
    fn retain_bindings(&mut self, mut decide: impl FnMut(Value) -> BindingRetention) {
        let mut head = Value::NIL;
        let mut last: Option<Value> = None;
        let mut cursor = self.alist;
        let mut kept_mirrors = HostMirrorMask::EMPTY;
        while cursor.is_cons() {
            let next = cursor.cons_cdr();
            let entry = cursor.cons_car();
            // A non-cons element cannot name a symbol, so it can never be
            // reached through the index; GNU's loop would fault on it. Drop it.
            let keep = entry.is_cons() && matches!(decide(entry), BindingRetention::Keep);
            if keep {
                if let Some(id) = entry.cons_car().as_bare_symbol_id() {
                    kept_mirrors |= HostMirrorMask::of_symbol(id);
                }
                match last {
                    Some(tail) => tail.set_cdr(cursor),
                    None => head = cursor,
                }
                last = Some(cursor);
            }
            cursor = next;
        }
        if let Some(tail) = last {
            tail.set_cdr(Value::NIL);
        }
        self.alist = head;
        self.host_mirrors = kept_mirrors;
        *self.index.get_mut() = None;
    }

    fn binding_cons(&self, sym_id: SymId) -> Option<Value> {
        let mut index = self.index.borrow_mut();
        if index.is_none() {
            let mut rebuilt = FxHashMap::default();
            let mut cursor = self.alist;
            while cursor.is_cons() {
                note_local_var_alist_entry_probe();
                let entry = cursor.cons_car();
                cursor = cursor.cons_cdr();
                if !entry.is_cons() {
                    continue;
                }
                if let Some(id) = entry.cons_car().as_bare_symbol_id() {
                    // `assq` observes the first duplicate entry. Preserve that
                    // behavior even though ordinary mutation APIs never create
                    // duplicates.
                    rebuilt.entry(id).or_insert(entry);
                }
            }
            *index = Some(rebuilt);
        }
        index.as_ref()?.get(&sym_id).copied()
    }

    #[doc(hidden)]
    pub fn value(&self, sym_id: SymId) -> Option<Value> {
        self.binding_cons(sym_id).map(Value::cons_cdr)
    }

    fn set(&mut self, sym_id: SymId, value: Value) {
        let before = self.alist;
        set_local_var_alist_entry(&mut self.alist, Value::from_sym_id(sym_id), value);
        if self.alist.bits() == before.bits() {
            // An existing entry's cdr was written in place. The index stores
            // the cons itself, so it already observes the new value.
            return;
        }
        // A NEW entry was prepended, so it is the alist head -- and a changed
        // head proves `sym_id` was absent, because an entry that existed would
        // have been mutated in place above. Inserting it keeps the index exact
        // and costs one hash; dropping it instead made every buffer-local
        // creation invalidate the map, so the next lookup rebuilt all of it.
        //
        // That was quadratic exactly where it hurts: activating a major mode
        // creates dozens of buffer-locals interleaved with reads of them, and
        // `emacs-lisp-mode` measured 176 `reserve_rehash` calls per activation
        // against GNU's 41 `Fmake_local_variable`.
        if let Some(index) = self.index.get_mut() {
            index.insert(sym_id, self.alist.cons_car());
        }
        self.host_mirrors |= HostMirrorMask::of_symbol(sym_id);
    }

    fn remove(&mut self, sym_id: SymId) {
        remove_local_var_alist_entry(&mut self.alist, Value::from_sym_id(sym_id));
        // The list holds at most one entry per symbol (the mutators never
        // make a duplicate), so the symbol's bit goes with its entry.
        self.host_mirrors = self.host_mirrors.without(HostMirrorMask::of_symbol(sym_id));
        // Removing a non-head entry leaves the head identity unchanged, so the
        // requested symbol alone cannot prove that an existing map is valid.
        *self.index.get_mut() = None;
    }
}

/// Set `key` to `value` in a buffer-local alist. If `key` already
/// has an entry, mutate its cdr in place so any BLV valcell
/// pointing at the cell sees the new value without re-swapping.
/// Otherwise prepend a fresh `(key . value)` cons to the alist.
/// Mirrors the SYMBOL_LOCALIZED arm of GNU `set_internal` at
/// `data.c:1687-1762`.
fn set_local_var_alist_entry(
    alist: &mut neovm_value::value::Value,
    key: neovm_value::value::Value,
    value: neovm_value::value::Value,
) {
    use neovm_value::value::{Value, eq_value};
    let mut cursor = *alist;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if entry.is_cons() && eq_value(&entry.cons_car(), &key) {
            // In-place cdr write: a BLV valcell pointing at this cons
            // observes the new value directly — no epoch bump needed.
            entry.set_cdr(value);
            return;
        }
    }
    let cell = Value::cons(key, value);
    *alist = Value::cons(cell, *alist);
    // A binding now exists that a same-buffer BLV cache loaded before this
    // prepend cannot see (it may hold defcell/found=false for this buffer).
    neovm_value::symbol::note_blv_alist_structural_mutation();
}

/// Copy Lisp-level buffer-local bindings for a cloned indirect buffer.
///
/// GNU `clone_per_buffer_values` calls `buffer_lisp_local_variables(from, 1)`,
/// which allocates fresh alist cells by walking `from->local_var_alist` and
/// prepending `(SYMBOL . VALUE)` for each entry. Values themselves are not
/// deep-copied, but the alist structure and each binding cons are distinct.
pub(crate) fn clone_lisp_local_variables(
    alist: neovm_value::value::Value,
) -> neovm_value::value::Value {
    use neovm_value::value::Value;

    let mut result = Value::NIL;
    let mut cursor = alist;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if entry.is_cons() {
            result = Value::cons(Value::cons(entry.cons_car(), entry.cons_cdr()), result);
        }
    }
    result
}

/// Remove `key` from a buffer-local alist in place. Mirrors GNU's
/// `Fdelq`-over-`Fassq` pattern in `Fkill_local_variable`
/// (`data.c:2349-2378`).
fn remove_local_var_alist_entry(
    alist: &mut neovm_value::value::Value,
    key: neovm_value::value::Value,
) {
    use neovm_value::value::{Value, eq_value};
    let mut head = *alist;
    let mut prev: Option<Value> = None;
    let mut cursor = head;
    let mut removed = false;
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        let next = cursor.cons_cdr();
        if entry.is_cons() && eq_value(&entry.cons_car(), &key) {
            match prev {
                Some(p) => p.set_cdr(next),
                None => head = next,
            }
            removed = true;
        } else {
            prev = Some(cursor);
        }
        cursor = next;
    }
    *alist = head;
    if removed {
        // The removed cons may be some BLV's cached valcell (for this or
        // ANOTHER buffer) — force every cached localized read to re-swap.
        neovm_value::symbol::note_blv_alist_structural_mutation();
    }
}

/// Filter a `(perm-hook ...)` value to keep only entries that
/// are themselves `permanent-local-hook` per their symbol property,
/// plus the `t` element if present. Mirrors GNU
/// `reset_buffer_local_variables`'s permanent-local-hook handling
/// at `buffer.c:1308-1335`. Used by [`Buffer::kill_all_local_variables`]
/// when walking `local_var_alist` for LOCALIZED hook bindings.
pub(crate) fn preserve_partial_permanent_local_hook_value(
    obarray: &neovm_value::symbol::Obarray,
    value: neovm_value::value::Value,
) -> neovm_value::value::Value {
    use neovm_value::value::Value;
    if !value.is_cons() {
        return value;
    }
    let mut preserved = Vec::new();
    let mut cursor = value;
    while cursor.is_cons() {
        let elt = cursor.cons_car();
        cursor = cursor.cons_cdr();
        if elt.is_bare_symbol_named("t")
            || elt.as_bare_symbol_name().is_some_and(|name| {
                obarray
                    .get_property(name, "permanent-local-hook")
                    .is_some_and(|prop| !prop.is_nil())
            })
        {
            preserved.push(elt);
        }
    }
    Value::list(preserved)
}

// ---------------------------------------------------------------------------
// BufferId
// ---------------------------------------------------------------------------

/// A non-owning reference to a live heap marker, identified by the
/// `MarkerObj` pointer itself (GNU's marker identity is the Lisp object).
///
/// **Liveness contract.** A `MarkerRef` does not keep its marker alive. The
/// container that stores it owns that duty:
///
/// * [`Buffer::mark_marker`] and [`BufferStateMarkers`] are GC roots —
///   `BufferManager`'s `GcTrace` synthesizes a `Value` for each and seeds the
///   root set (mirrors GNU `mark_buffer` marking `BVAR (buf, mark)` /
///   `pt_marker` / `begv_marker` / `zv_marker`);
/// * `SavedRestrictionState` / labeled restrictions are rooted the same way by
///   `trace_marker_roots`;
/// * window position markers retain their Lisp `Value` handle.
///
/// The referent never moves: markers are `ObjectArena<MarkerObj>` slots
/// (fixed 64 KiB pages, never relocated) or pdump-mapped objects, and neither
/// GC generation compacts. Clearing the owning field (buffer kill, `set-mark`
/// replacement, restriction pop) drops the root; the chain's
/// `unchain_dead_markers` then splices the unmarked marker and the sweep frees
/// its slot. Reading a `MarkerRef` after its owner no longer roots it is a
/// use-after-free, so owners must clear on the same operations that drop the
/// marker's last root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct MarkerRef(Option<NonNull<neovm_value::tagged::header::MarkerObj>>);

impl MarkerRef {
    pub const NONE: Self = Self(None);

    /// # Safety
    /// `ptr` is null, or it points at a live `MarkerObj` that the caller
    /// roots for as long as this `MarkerRef` is read. Reading `anchor`,
    /// `insertion_type`, `buffer_id`, `is_chained`, or `as_value` after the
    /// last root is dropped is a use-after-free.
    #[inline]
    pub unsafe fn new(ptr: *mut neovm_value::tagged::header::MarkerObj) -> Self {
        Self(NonNull::new(ptr))
    }

    /// # Safety
    /// When `value` is a marker, the caller roots that marker for as long as
    /// the returned `MarkerRef` is read. A non-marker returns `None` and
    /// dereferences nothing.
    #[inline]
    pub unsafe fn from_value(value: &Value) -> Option<Self> {
        if !value.is_marker() {
            return None;
        }
        value.as_veclike_ptr().map(|ptr| {
            // SAFETY: `value` is a marker, so the veclike pointer is its
            // `MarkerObj`. The caller upholds the rooting contract above.
            unsafe { Self::new(ptr as *mut neovm_value::tagged::header::MarkerObj) }
        })
    }

    #[inline]
    pub const fn is_null(self) -> bool {
        self.0.is_none()
    }

    #[inline]
    pub const fn as_ptr(self) -> *mut neovm_value::tagged::header::MarkerObj {
        match self.0 {
            Some(ptr) => ptr.as_ptr(),
            None => std::ptr::null_mut(),
        }
    }

    #[inline]
    pub fn as_value(self) -> Option<Value> {
        self.0.map(|ptr| {
            // SAFETY: the owner of this reference keeps the marker allocated
            // (see the liveness contract above); `from_veclike_ptr` is a pure
            // bit-cast to the tagged encoding.
            unsafe {
                Value::from_veclike_ptr(
                    ptr.as_ptr() as *const neovm_value::tagged::header::VecLikeHeader
                )
            }
        })
    }

    /// The marker's `(charpos, bytepos)` pair, or `None` for `NONE`.
    #[inline]
    pub fn anchor(self) -> Option<TextPositionAnchor> {
        let ptr = self.0?;
        // SAFETY: the reference's owner guarantees the marker is allocated;
        // only its payload fields are read.
        Some(unsafe { marker_data_anchor(&(*ptr.as_ptr()).data) })
    }

    #[inline]
    pub fn insertion_type(self) -> InsertionType {
        match self.0 {
            // SAFETY: see `anchor`.
            Some(ptr) => {
                if unsafe { (*ptr.as_ptr()).data.insertion_type() } {
                    InsertionType::After
                } else {
                    InsertionType::Before
                }
            }
            None => InsertionType::Before,
        }
    }

    #[inline]
    pub fn buffer_id(self) -> Option<BufferId> {
        let ptr = self.0?;
        // SAFETY: see `anchor`.
        unsafe { (*ptr.as_ptr()).data.buffer_id() }
    }

    /// Whether the marker is still spliced into a chain.
    #[inline]
    pub(crate) fn is_chained(self) -> bool {
        match self.0 {
            // SAFETY: see `anchor`.
            Some(ptr) => unsafe { (*ptr.as_ptr()).data.chained() },
            None => false,
        }
    }
}

// ---------------------------------------------------------------------------
// InsertionType
// ---------------------------------------------------------------------------

/// Controls whether a marker advances when text is inserted exactly at its
/// position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertionType {
    /// Marker stays before the new text (does NOT advance).
    Before,
    /// Marker moves after the new text (advances).
    After,
}

// ---------------------------------------------------------------------------
// BufferStateMarkers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferStateMarkers {
    /// Non-Lisp-visible marker references for the three state markers.
    /// Allocated once per buffer in `ensure_buffer_state_markers` and
    /// reused on every `record_buffer_state_markers` re-registration
    /// (via `chain_unlink` + `register_marker`) so the intrusive chain
    /// precondition is upheld.
    ///
    /// These markers stay alive because
    /// `BufferManager::<GcTrace>::trace_roots` synthesises a tagged
    /// `Value` for each reference and seeds them into the GC's root set.
    /// Mirrors GNU `mark_buffer` marking the per-buffer `pt_marker` /
    /// `begv_marker` / `zv_marker` BVAR `Lisp_Object` slots in `alloc.c`.
    ///
    /// The intrusive marker chain by itself is NOT a GC root:
    /// `unchain_dead_markers` splices out any MarkerObj whose mark bit
    /// is clear between `mark_all` and `sweep_objects`. Without the
    /// explicit root above, an unmarked state marker would be unlinked
    /// and freed, leaving these references dangling.
    pub pt_marker: MarkerRef,
    pub begv_marker: MarkerRef,
    pub zv_marker: MarkerRef,
}

/// Whether a line count may build the text line index when none exists.
///
/// The index is a whole-buffer structure: building it costs a pass over the
/// text. A query decides both halves of that trade-off: whether the question
/// is one of the index's own line queries (a count the redisplay or Lisp will
/// ask again) or a one-off region scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineIndexBuild {
    /// Serve the count only from an index that already exists; otherwise
    /// `None`, and the caller scans the range.
    ///
    /// A count over a changed region is proportional to the change, not to
    /// the buffer: GNU counts it with `find_newline` over the changed area
    /// (src/search.c:675), and its newline cache (src/search.c:595) only ever
    /// covers regions something scanned. Such a count must never turn into a
    /// whole-buffer build.
    ExistingOnly,
    /// Build the index when the text and the queried range are large enough:
    /// a repeated line query the index is about to serve again (the
    /// line-number gutter, `line-number-at-pos`, a long `forward-line`).
    IfLarge,
}

/// Read-only snapshot of buffer text for layout and rendering.
///
/// A snapshot is intentionally separate from [`BufferText`]: callers can read
/// text and text properties, but cannot observe or mutate the concrete text
/// backend. `BufferText::Clone` isolates mutations, sharing immutable text
/// and properties copy-on-write. Lisp property values remain evaluator-owned;
/// this is not an input type for a background row worker.
#[derive(Clone)]
pub struct BufferTextSnapshot {
    text: BufferText,
}

/// Weak identity of the immutable property table held by a text snapshot.
/// This handle cannot read properties or keep the table alive on its own.
#[derive(Clone, Debug)]
pub struct TextPropertyRoots {
    table: Weak<TextPropertyTable>,
}
static_assertions::assert_not_impl_any!(TextPropertyRoots: Send, Sync);

impl TextPropertyRoots {
    /// Opaque native identity, used only to avoid re-enumerating a held table
    /// when several pending snapshots share its same immutable Rc.
    #[doc(hidden)]
    pub fn identity(&self) -> usize {
        self.table.as_ptr() as usize
    }

    /// Visit the held immutable table's operands at a collection boundary.
    /// The evaluator skips identities covered by the live-buffer root walk.
    #[doc(hidden)]
    pub fn trace_roots(&self, visit: &mut dyn FnMut(Value)) {
        if let Some(table) = self.table.upgrade() {
            table.for_each_root(visit);
        }
    }
}

impl BufferTextSnapshot {
    /// O(1) weak registration input for the evaluator's native GC lease.
    /// The snapshot itself remains the strong owner of its interval table.
    pub fn text_property_roots(&self) -> TextPropertyRoots {
        TextPropertyRoots {
            table: self.text.weak_text_property_table(),
        }
    }

    pub fn is_multibyte(&self) -> bool {
        self.text.is_multibyte()
    }

    pub fn emacs_byte_len(&self) -> EmacsByteLen {
        self.text.emacs_byte_len()
    }

    pub fn char_pos_to_emacs_byte_pos(&self, charpos: CharPos0) -> EmacsBytePos {
        self.text.char_pos_to_emacs_byte_pos(charpos)
    }

    pub fn emacs_byte_pos_to_char_pos(&self, bytepos: EmacsBytePos) -> CharPos0 {
        self.text.emacs_byte_pos_to_char_pos(bytepos)
    }

    pub fn copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>) {
        self.text.copy_emacs_byte_range_to(range, out);
    }

    pub fn try_for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.text.for_each_emacs_byte_range_chunk(range, f)
    }

    pub fn emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        self.text.emacs_byte_at_pos(pos)
    }

    /// `\n`s in RANGE from the text line index the snapshot shares with its
    /// buffer, or `None` when the index does not serve this count and the
    /// caller scans.  See [`BufferText::indexed_newline_count`]. BUILD says
    /// whether a missing index may be built for this query.
    pub fn indexed_newline_count(
        &self,
        range: EmacsByteRange,
        build: LineIndexBuild,
    ) -> Option<usize> {
        self.text
            .indexed_newline_count(range.start(), range.end(), build)
    }

    /// Position past the `n`th `\n` in `[from, limit)`, and how many were
    /// crossed, in one traversal.  See [`BufferText::nth_newline_emacs_byte`].
    pub fn nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        self.text.nth_newline_emacs_byte(from, limit, n)
    }

    /// Last `\n` in logical emacs-byte range `[floor, from)`, scanned in
    /// place.  See [`BufferText::prev_newline_emacs_byte`].
    pub fn prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text.prev_newline_emacs_byte(from, floor)
    }

    /// Constant-time absence proof over the complete, unprojected property table.
    pub fn text_props_is_empty(&self) -> bool {
        self.text.text_props_is_empty()
    }

    /// GNU `buffer_intervals (buffer) != NULL`: the interval tree exists,
    /// even if every property has been removed. `current_column` dispatches
    /// on this state (`src/indent.c:365-370`).
    pub fn text_props_tree_present(&self) -> bool {
        self.text.text_props_tree_present()
    }

    pub fn is_verified_fontified_in_char_range(&self, range: CharRange) -> bool {
        self.text.is_verified_fontified_in_char_range(range)
    }

    pub fn record_verified_fontified_char_range(&self, range: CharRange) {
        self.text.record_verified_fontified_char_range(range);
    }

    pub fn text_prop_at_emacs_byte_pos(&self, pos: EmacsBytePos, name: Value) -> Option<Value> {
        self.text
            .text_props_get_property_at_emacs_byte_pos(pos, name)
    }

    pub fn text_prop_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.text.text_props_get_property_at_char_pos(pos, name)
    }

    pub fn text_prop_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.text
            .text_props_get_property_at_char_pos_known_possible(pos, name)
    }

    pub fn next_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text.text_props_next_change_after_emacs_byte_pos(pos)
    }

    pub fn next_text_prop_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_interval_boundary_after_emacs_byte_pos(pos)
    }

    pub fn next_text_prop_boundary_after_char_pos(&self, pos: CharPos0) -> Option<CharPos0> {
        self.text
            .text_props_next_interval_boundary_after_char_pos(pos)
    }

    pub fn text_props_has_property_anywhere(&self, name: Value) -> bool {
        self.text.text_props_has_property_anywhere(name)
    }

    pub fn syntax_prop_free_run_end_at_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.text.syntax_prop_free_run_end_at_char_pos(pos, cap)
    }

    /// See [`buffer_text::BufferText::previous_syntax_prop_state_run_start_at_char_pos`].
    pub fn previous_syntax_prop_state_run_start_at_char_pos(&self, pos: CharPos0) -> CharPos0 {
        self.text
            .previous_syntax_prop_state_run_start_at_char_pos(pos)
    }

    pub fn next_watched_property_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .next_watched_property_state_change_after_emacs_byte_pos(pos, keys)
    }

    pub fn previous_watched_property_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .previous_watched_property_state_change_before_emacs_byte_pos(pos, keys)
    }

    pub fn next_single_text_prop_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_single_change_after_emacs_byte_pos(pos, name)
    }

    /// Display-engine bounded variant; see
    /// [`BufferText::text_props_next_single_change_after_emacs_byte_pos_bounded`].
    pub fn next_single_text_prop_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_single_change_after_emacs_byte_pos_bounded(pos, name, limit)
    }

    pub fn previous_single_text_prop_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_previous_single_change_before_emacs_byte_pos(pos, name)
    }

    pub fn single_text_prop_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)> {
        self.text
            .text_props_single_property_unclipped_char_range(pos, name, max_len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessibleBufferRegionSnapshot {
    start_char: CharPos0,
    start_emacs_byte: EmacsBytePos,
    end_char: CharPos0,
    end_emacs_byte: EmacsBytePos,
}

/// Cached `%l` coordinate inside one particular accessible buffer region.
///
/// GNU's `w->base_line_pos` / `w->base_line_number` is relative to BUF_BEGV.
/// Retaining that origin in the Rust value prevents an anchor created before
/// narrowing (or under a different restriction) from being reused as though
/// it still described the same line-number coordinate system.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ModeLineNumberAnchor {
    pub(crate) accessible_start: EmacsBytePos,
    pub(crate) line_start: EmacsBytePos,
    pub(crate) line_number: usize,
}

impl AccessibleBufferRegionSnapshot {
    fn start_anchor(self) -> TextPositionAnchor {
        TextPositionAnchor::new(self.start_char, self.start_emacs_byte)
    }

    fn end_anchor(self) -> TextPositionAnchor {
        TextPositionAnchor::new(self.end_char, self.end_emacs_byte)
    }

    pub fn end_emacs_byte(self) -> EmacsBytePos {
        self.end_emacs_byte
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LabeledRestrictionLabel {
    Outermost,
    User(Value),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LabeledRestrictionMarkers {
    pub(crate) beg_marker: MarkerRef,
    pub(crate) end_marker: MarkerRef,
}

/// One entry in a buffer's labeled-restriction stack.
///
/// The two bound markers are reference-counted because GNU's
/// `labeled_restrictions_save` (`editfns.c`) copies the restriction list with
/// `Fcopy_sequence`, sharing the marker objects between the live stack and any
/// saved `save-restriction` states. The `Rc` is what tells a pop/restore
/// whether a marker can be unlinked immediately or must stay chained for a
/// saved state that still references it.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct LabeledRestriction {
    pub label: LabeledRestrictionLabel,
    pub(crate) markers: Rc<LabeledRestrictionMarkers>,
}

impl LabeledRestriction {
    fn new(label: LabeledRestrictionLabel, beg_marker: MarkerRef, end_marker: MarkerRef) -> Self {
        Self {
            label,
            markers: Rc::new(LabeledRestrictionMarkers {
                beg_marker,
                end_marker,
            }),
        }
    }

    pub(crate) fn beg_marker(&self) -> MarkerRef {
        self.markers.beg_marker
    }

    pub(crate) fn end_marker(&self) -> MarkerRef {
        self.markers.end_marker
    }

    /// Whether this handle is the last owner of the marker pair. A saved
    /// restriction stack shares the same `Rc`, so `strong_count > 1` means
    /// the marker pair must stay chained until the saved state is restored or
    /// dropped (and GC later reclaims it, matching GNU).
    fn owns_markers_exclusively(&self) -> bool {
        Rc::strong_count(&self.markers) == 1
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SavedRestrictionKind {
    None,
    Markers {
        beg_marker: MarkerRef,
        end_marker: MarkerRef,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SavedRestrictionState {
    pub buffer_id: BufferId,
    pub restriction: SavedRestrictionKind,
    pub(crate) labeled_restrictions: SavedLabeledRestrictions,
}

/// The labeled-restriction stack a `save-restriction` entry saved, as GNU's
/// `save_restriction_save` (editfns.c) saves `labeled_restrictions_save ()`
/// beside the plain restriction.
///
/// Normal restoration transfers the vector back to the buffer. Dropping an
/// abandoned state or restoring it into a killed buffer frees the vector.
/// That free runs out of line in the
/// `#[cold] #[inline(never)]` [`Drop::drop`] below. As plain drop glue it was
/// free to fold into every function that owns a [`SavedRestrictionState`];
/// under fat LTO it folded into `Vm::run_loop` (about 25 instructions on the
/// 2026-10-06 vmport branch), moving the bytecode interpreter's code although
/// nothing in the interpreter had changed.
///
/// This wrapper owns the vector allocation. Labels and marker ids remain
/// traced through `SavedRestrictionState`; access and restoration follow the
/// enclosing evaluator's mutator ownership. It adds no shared mutable state
/// or thread-local cache.
#[repr(transparent)]
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SavedLabeledRestrictions(mem::ManuallyDrop<Option<Vec<LabeledRestriction>>>);

impl SavedLabeledRestrictions {
    /// The saved restrictions, outermost first, or `None` when the buffer had
    /// none.
    pub fn as_slice(&self) -> Option<&[LabeledRestriction]> {
        self.0.as_deref()
    }

    /// Hand the saved restrictions back for restoring.
    pub fn into_inner(mut self) -> Option<Vec<LabeledRestriction>> {
        let restrictions = self.0.take();
        // Nothing is left to free, so skip the out-of-line drop call.
        mem::forget(self);
        restrictions
    }
}

impl From<Option<Vec<LabeledRestriction>>> for SavedLabeledRestrictions {
    fn from(restrictions: Option<Vec<LabeledRestriction>>) -> Self {
        Self(mem::ManuallyDrop::new(restrictions))
    }
}

impl Drop for SavedLabeledRestrictions {
    #[cold]
    #[inline(never)]
    fn drop(&mut self) {
        drop(self.0.take());
    }
}

impl SavedRestrictionState {
    #[cfg(feature = "test-support")]
    /// Test-facing access to the labeled-restriction stack this entry saved.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn labeled_restrictions(&self) -> &SavedLabeledRestrictions {
        &self.labeled_restrictions
    }

    pub fn trace_roots(&self, roots: &mut Vec<Value>) {
        if let Some(restrictions) = self.labeled_restrictions.as_slice() {
            for restriction in restrictions {
                if let LabeledRestrictionLabel::User(label) = restriction.label {
                    roots.push(label);
                }
            }
        }
    }

    /// Root the restriction markers themselves. They are referenced only by
    /// `MarkerRef`s here, and an unmarked marker is spliced out of its
    /// buffer's chain and freed by `unchain_dead_markers` — after which the
    /// saved bounds silently resolve to the full buffer. GNU keeps these
    /// markers alive through the specpdl's Lisp save_restriction data
    /// (editfns.c); this is the precise-GC equivalent. Called at seed time,
    /// before the mark phase, so every marker is still findable in its chain.
    pub fn trace_marker_roots(&self, buffers: &BufferManager, roots: &mut Vec<Value>) {
        // Only a live buffer keeps its chain (and therefore these markers)
        // allocated; a stale restriction entry must not synthesize Values
        // for freed MarkerObj slots.
        if buffers.get(self.buffer_id).is_none() {
            return;
        }
        if let SavedRestrictionKind::Markers {
            beg_marker,
            end_marker,
        } = self.restriction
        {
            if let Some(value) = beg_marker.as_value() {
                roots.push(value);
            }
            if let Some(value) = end_marker.as_value() {
                roots.push(value);
            }
        }
        if let Some(restrictions) = self.labeled_restrictions.as_slice() {
            for restriction in restrictions {
                if let Some(value) = restriction.beg_marker().as_value() {
                    roots.push(value);
                }
                if let Some(value) = restriction.end_marker().as_value() {
                    roots.push(value);
                }
            }
        }
    }
}

/// Outcome of attempting a hook-free single-borrow point move within `[BEGV, ZV]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastPointMoveResult {
    /// Point was updated directly; no hooks, intangible adjustment, state
    /// markers, or boundary signals apply.
    Moved,
    /// Point was left unchanged; caller must run the full motion path.
    NeedsSlowPath,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutermostRestrictionResetState {
    pub(crate) affected_buffers: Vec<BufferId>,
}

/// Complete buffer state reconstructed from a pdump image.
///
/// This is intentionally crate-private: pdump loading needs to restore the
/// exact serialized state, but ordinary runtime code should construct buffers
/// through [`Buffer::new`] and mutate text through the Buffer APIs.
#[doc(hidden)]
pub struct BufferDumpParts {
    pub id: BufferId,
    pub name: Value,
    pub last_name: Value,
    pub base_buffer: Option<BufferId>,
    pub text: BufferText,
    pub point: TextPositionAnchor,
    pub mark_marker: MarkerRef,
    pub accessible_start: TextPositionAnchor,
    pub accessible_end: TextPositionAnchor,
    pub autosave_modified_tick: i64,
    /// GNU `struct buffer.auto_save_failure_time`. Seconds since the epoch,
    /// or 0 when unset. The pdump image copies it (`pdumper.c:2855`).
    pub auto_save_failure_time: i64,
    /// GNU `struct buffer.long_line_optimizations_p` (`pdumper.c:2866`).
    pub long_line_optimizations_p: bool,
    pub last_window_start: LispCharPos1,
    pub last_selected_window: Option<WindowId>,
    pub inhibit_buffer_hooks: bool,
    pub state_markers: Option<BufferStateMarkers>,
    pub local_var_alist: Value,
    pub keymap: Value,
    pub modtime: VisitedFileModtime,
    pub modtime_size: Option<i64>,
    pub slots: [Value; BUFFER_SLOT_COUNT],
    pub local_flags: u64,
    pub overlays: OverlayList,
    pub overlay_modified_tick: i64,
    pub undo_state: SharedUndoState,
    /// The editor-global saved-point cell every restored buffer must share.
    /// The dump does not carry it: GNU's globals are plain statics that start
    /// over on each startup, and there is no command to have run yet.
    pub saved_point_before_command: SavedPointBeforeCommand,
}

// ---------------------------------------------------------------------------
// Buffer
// ---------------------------------------------------------------------------

/// Category-independent syntax resolution for one synchronous parse scan.
///
/// The `&'a Buffer` is a compile-time fence: the scan has no `&mut` path to
/// the buffer while this handle lives, and `Buffer` is `!Sync` so the handle
/// is `!Send`. The admission is minted once by [`Buffer::direct_syntax_scan`]
/// and is never carried across Lisp. A quit poll that can run Lisp ENDS the
/// admission; the scan re-admits after the poll, the same way a
/// `PropertizeFrontier` restarts a match. Do not add such a poll to a scan
/// holding this handle without ending and re-minting the admission first.
#[doc(hidden)]
pub struct DirectSyntaxScan<'a> {
    buffer: &'a Buffer,
    resolver: CharPropertyResolver<'a>,
    range: CharRange,
    plists: SyntaxScanAdmission<'a>,
}

impl DirectSyntaxScan<'_> {
    /// Resolve a run using the scan's eligibility check at positions it covers.
    pub fn resolve_at(&self, pos: usize) -> (usize, usize, Option<Value>) {
        let position = CharPos0::new(pos);
        if self.range.start() <= position && position < self.range.end() {
            match &self.plists {
                SyntaxScanAdmission::Private(private) => self
                    .buffer
                    .resolve_syntax_char_run_with_memo(pos, &self.resolver, true, Some(*private)),
                SyntaxScanAdmission::NeutralExposures(neutral) => self
                    .buffer
                    .resolve_neutral_syntax_char_run(pos, &self.resolver, neutral),
            }
        } else {
            self.buffer.resolve_syntax_char_run(pos, &self.resolver)
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
/// A single text buffer with point, mark, narrowing, markers, and local vars.
#[derive(Clone)]
pub struct Buffer {
    /// Mode-line line-number anchor (GNU w->base_line_pos/base_line_number,
    /// xdisp.c:29486-29620, held per BUFFER here): the accessible-region
    /// origin plus a recently displayed line start, so `%l` counts newlines
    /// only from the anchor instead of from BUF_BEGV. Validity is checked
    /// against both the restriction and the unchanged-region accumulator (the
    /// BEG_UNCHANGED analog) at each use.
    pub(crate) line_number_anchor: std::cell::Cell<Option<ModeLineNumberAnchor>>,
    /// Unique identifier.
    pub(crate) id: BufferId,
    /// Buffer name (e.g. `"*scratch*"`). Mirrors GNU `struct buffer.name_`.
    pub(crate) name: Value,
    /// Buffer name before the last rename, or before death after kill.
    /// Mirrors GNU `struct buffer.last_name_` and `BVAR (buf, last_name)`.
    pub(crate) last_name: Value,
    /// Base buffer when this is an indirect buffer.
    pub(crate) base_buffer: Option<BufferId>,
    /// The underlying text storage.
    pub(in crate::buffer) text: BufferText,
    /// Point — paired character and Emacs-byte cursor position.
    pub(crate) point: TextPositionAnchor,
    /// GNU `BVAR(buf, mark)` — a real Lisp_Marker.  This IS the mark;
    /// there are no separate mark position fields (matching GNU's design).
    /// The marker tracks its own position through the chain; read it via
    /// `mark_byte()` / `mark_char()` / `mark()`. The reference is a GC root:
    /// `BufferManager`'s trace synthesizes its `Value`.
    pub(crate) mark_marker: MarkerRef,
    /// Beginning of accessible (narrowed) portion, inclusive.
    pub(crate) accessible_start: TextPositionAnchor,
    /// End of accessible (narrowed) portion, exclusive.
    pub(crate) accessible_end: TextPositionAnchor,
    /// GNU `BUF_AUTOSAVE_MODIFF`: recent auto-save state is
    /// `save_modiff < autosave_modified_tick`.
    pub(crate) autosave_modified_tick: i64,
    /// GNU `struct buffer.auto_save_failure_time` (`buffer.h`). Seconds since
    /// the epoch, or 0 when unset. `reset_buffer` (`buffer.c:1104`) stores 0.
    /// Not a Lisp variable. The pdump image copies it (`pdumper.c:2855`).
    auto_save_failure_time: i64,
    /// GNU `last_window_start`: start position of the most recently
    /// disconnected window that showed this buffer.
    pub(crate) last_window_start: LispCharPos1,
    /// GNU `last_selected_window`: most recently selected live window showing
    /// this buffer, when known.
    pub(crate) last_selected_window: Option<WindowId>,
    /// GNU `inhibit_buffer_hooks`: suppress buffer lifecycle hooks for
    /// temporary/internal buffers.
    pub(crate) inhibit_buffer_hooks: bool,
    /// GNU-style noncurrent PT/BEGV/ZV markers for buffers that share text.
    pub(crate) state_markers: Option<BufferStateMarkers>,
    /// `local_var_alist` — list of `(SYMBOL . VALUE)` per-buffer
    /// bindings for `SYMBOL_LOCALIZED` variables. Mirrors GNU
    /// `BVAR(buffer, local_var_alist)` (`buffer.h:362`). This is
    /// the single source of truth for all Lisp-side per-buffer
    /// bindings that are not slot-backed (FORWARDED) and not the
    /// special buffer-undo-list (which has its own SharedUndoState).
    local_var_alist: LocalVariableBindings,
    /// `BVAR(buffer, keymap)` — the buffer's local keymap
    /// (`buffer.h:385`). `Value::NIL` when no local keymap is set.
    pub(crate) keymap: neovm_value::value::Value,
    /// GNU `b->modtime` (`src/buffer.h:645-655`) plus the `b->base_buffer`
    /// link `record_first_change` follows to read it (`src/undo.c:213-214`).
    /// Reached only through [`Self::visited_file_modtime`],
    /// [`Self::set_visited_file_modtime`] and
    /// [`Self::first_change_modtime`], which are GNU's three readers.
    modtime: VisitedFileModtimeSlot,
    /// File size in bytes when `modtime` was captured.
    pub(crate) modtime_size: Option<i64>,
    /// `BUFFER_OBJFWD` slot table — per-buffer storage for variables
    /// that are forwarded into the C-side `struct buffer` in GNU.
    /// Mirrors the union of GNU's `Lisp_Object` slot fields in
    /// `buffer.h:319-462`. Indexed by [`neovm_value::forward::LispBufferObjFwd::offset`].
    ///
    /// Phase 8a of the symbol-redirect refactor adds the slot table.
    /// Phase 8b will migrate the hardcoded fields ([`Self::file_name`],
    /// [`Self::auto_save_file_name`], [`Self::read_only`],
    /// [`Self::multibyte`]) into slots and remove the duplicates.
    pub(crate) slots: [neovm_value::value::Value; BUFFER_SLOT_COUNT],
    /// Per-slot "is buffer-local in this buffer" bitmap. Bit `N` is
    /// set when this buffer has its own local value for the slot at
    /// offset `N`. Mirrors GNU `b->local_flags[]` (`buffer.h:646`,
    /// `char[MAX_PER_BUFFER_VARS]`); we use a `u64` bitmap because
    /// `BUFFER_SLOT_COUNT == 64`.
    ///
    /// **Semantics** (mirrors `set_internal` SYMBOL_FORWARDED arm at
    /// `data.c:1764-1791`):
    /// - Always-local slots (`local_flags_idx == -1`) ignore this
    ///   bitmap entirely; the slot is authoritative.
    /// - Conditional slots (`local_flags_idx >= 0`): a read returns
    ///   `slots[N]` iff bit `N` is set, otherwise the global default
    ///   from `Context::buffer_defaults[N]`. A write sets the bit
    ///   and writes the slot.
    ///
    /// Phase 10D wires the bitmap up; Phase 10A-C only used the
    /// always-local arm.
    pub(crate) local_flags: u64,
    /// Monotonic per-buffer write epoch bumped ONLY when a display-affecting
    /// buffer slot, `local_flags` bit, or `local_var_alist` binding is mutated
    /// on this buffer (or on whole-buffer local reset/kill/unscoped `slots_mut`).
    /// Non-display buffer-local writes (`font-lock-*`, `treesit-*`,
    /// `syntax-ppss-*`, etc.) leave this epoch untouched so
    /// `DisplayVarFingerprintMemo` Tier 2 stays warm across edits. Derived
    /// runtime invalidation state (not dumped).
    display_var_write_epoch: u64,
    /// Overlays attached to the buffer.
    pub(crate) overlays: OverlayList,
    /// GNU `BUF_OVERLAY_MODIFF`: incremented when live overlay ranges or
    /// properties change so redisplay observes overlay-only UI updates.
    pub(crate) overlay_modified_tick: i64,
    /// Memo for [`Self::overlay_content_digest`], keyed on the overlay tick.
    /// Not part of the buffer's identity: it is derived state, so clones and
    /// dumps may leave it empty and it recomputes on demand.
    pub(crate) overlay_digest_cache: std::cell::Cell<Option<(i64, u64)>>,
    /// Derived native wrap rules with mutator-local collection dependencies.
    /// No Lisp objects are retained; dumps start with an empty cache.
    pub(crate) word_wrap_policy_cache:
        std::cell::RefCell<Option<std::rc::Rc<crate::emacs_core::word_wrap::CachedWordWrapPolicy>>>,
    /// Memo for [`Self::automatic_composition_spans`], keyed on everything
    /// the scan reads. Derived state: clones and dumps may leave it empty and
    /// it recomputes on demand.
    pub(crate) automatic_composition_cache: std::cell::RefCell<
        Option<(
            AutomaticCompositionKey,
            std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>>,
        )>,
    >,
    /// Memo of the visible-range scan (`NEOMACS_COMPOSITION_FASTPATH`).
    pub(crate) automatic_composition_visible_cache: std::cell::RefCell<
        Option<(
            AutomaticCompositionVisibleKey,
            std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>>,
        )>,
    >,
    /// Shared undo owner for this text.
    pub(crate) undo_state: SharedUndoState,
    /// Handle on the editor's ONE saved point-before-command-or-undo, GNU's
    /// `point_before_last_command_or_undo` / `buffer_before_last_command_or_undo`
    /// globals (src/keyboard.c:232-233).  Every buffer a `BufferManager` owns
    /// holds a clone of the same cell, so a command-loop iteration in one
    /// buffer supersedes the point saved for every other one -- see
    /// [`SavedPointBeforeCommand`].
    pub(crate) saved_point_before_command: SavedPointBeforeCommand,
    /// GNU `struct buffer.long_line_optimizations_p` (`buffer.h`): redisplay
    /// found a line longer than `long-line-threshold`. Redisplay shortcuts and
    /// the fontification narrowing are in effect while this is set. Only
    /// [`Self::refresh_long_line_optimizations`] writes it.
    pub(crate) long_line_optimizations_p: bool,
    /// `chars_modified_tick` when the long-line scan last ran. Prevents
    /// redundant rescans within the same redisplay pass before
    /// `reset_unchanged_region` snaps `unchanged_modified_tick` to `modified_tick`
    /// (`src/xdisp.c:18303,20646-20663`).
    pub(crate) long_line_scan_tick: i64,
    /// Active depth of [`RawUnibyteCodingProbeGuard`] scopes mirroring GNU
    /// `bset_enable_multibyte_characters (current_buffer, Qnil)` at
    /// `src/fileio.c:5044`. While `> 0`, `BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS`
    /// holds `Value::NIL` without mutating non-empty `BufferText` `Z`, and
    /// insertions use GNU's unibyte byte/char accounting. Dropping the guard
    /// immediately restores the slot and decrements this counter.
    pub(crate) raw_unibyte_probe_depth: u32,
}
#[cfg(any(test, feature = "test-support"))]
/// A single text buffer with point, mark, narrowing, markers, and local vars.
#[derive(Clone)]
pub struct Buffer {
    /// Mode-line line-number anchor (GNU w->base_line_pos/base_line_number,
    /// xdisp.c:29486-29620, held per BUFFER here): the accessible-region
    /// origin plus a recently displayed line start, so `%l` counts newlines
    /// only from the anchor instead of from BUF_BEGV. Validity is checked
    /// against both the restriction and the unchanged-region accumulator (the
    /// BEG_UNCHANGED analog) at each use.
    pub(crate) line_number_anchor: std::cell::Cell<Option<ModeLineNumberAnchor>>,
    /// Unique identifier.
    pub(crate) id: BufferId,
    /// Buffer name (e.g. `"*scratch*"`). Mirrors GNU `struct buffer.name_`.
    pub(crate) name: Value,
    /// Buffer name before the last rename, or before death after kill.
    /// Mirrors GNU `struct buffer.last_name_` and `BVAR (buf, last_name)`.
    pub(crate) last_name: Value,
    /// Base buffer when this is an indirect buffer.
    pub(crate) base_buffer: Option<BufferId>,
    /// The underlying text storage.
    pub(crate) text: BufferText,
    /// Point — paired character and Emacs-byte cursor position.
    pub(crate) point: TextPositionAnchor,
    /// GNU `BVAR(buf, mark)` — a real Lisp_Marker.  This IS the mark;
    /// there are no separate mark position fields (matching GNU's design).
    /// The marker tracks its own position through the chain; read it via
    /// `mark_byte()` / `mark_char()` / `mark()`. The reference is a GC root:
    /// `BufferManager`'s trace synthesizes its `Value`.
    pub(crate) mark_marker: MarkerRef,
    /// Beginning of accessible (narrowed) portion, inclusive.
    pub(crate) accessible_start: TextPositionAnchor,
    /// End of accessible (narrowed) portion, exclusive.
    pub(crate) accessible_end: TextPositionAnchor,
    /// GNU `BUF_AUTOSAVE_MODIFF`: recent auto-save state is
    /// `save_modiff < autosave_modified_tick`.
    pub(crate) autosave_modified_tick: i64,
    /// GNU `struct buffer.auto_save_failure_time` (`buffer.h`). Seconds since
    /// the epoch, or 0 when unset. `reset_buffer` (`buffer.c:1104`) stores 0.
    /// Not a Lisp variable. The pdump image copies it (`pdumper.c:2855`).
    auto_save_failure_time: i64,
    /// GNU `last_window_start`: start position of the most recently
    /// disconnected window that showed this buffer.
    pub(crate) last_window_start: LispCharPos1,
    /// GNU `last_selected_window`: most recently selected live window showing
    /// this buffer, when known.
    pub(crate) last_selected_window: Option<WindowId>,
    /// GNU `inhibit_buffer_hooks`: suppress buffer lifecycle hooks for
    /// temporary/internal buffers.
    pub(crate) inhibit_buffer_hooks: bool,
    /// GNU-style noncurrent PT/BEGV/ZV markers for buffers that share text.
    pub(crate) state_markers: Option<BufferStateMarkers>,
    /// `local_var_alist` — list of `(SYMBOL . VALUE)` per-buffer
    /// bindings for `SYMBOL_LOCALIZED` variables. Mirrors GNU
    /// `BVAR(buffer, local_var_alist)` (`buffer.h:362`). This is
    /// the single source of truth for all Lisp-side per-buffer
    /// bindings that are not slot-backed (FORWARDED) and not the
    /// special buffer-undo-list (which has its own SharedUndoState).
    local_var_alist: LocalVariableBindings,
    /// `BVAR(buffer, keymap)` — the buffer's local keymap
    /// (`buffer.h:385`). `Value::NIL` when no local keymap is set.
    pub(crate) keymap: neovm_value::value::Value,
    /// GNU `b->modtime` (`src/buffer.h:645-655`) plus the `b->base_buffer`
    /// link `record_first_change` follows to read it (`src/undo.c:213-214`).
    /// Reached only through [`Self::visited_file_modtime`],
    /// [`Self::set_visited_file_modtime`] and
    /// [`Self::first_change_modtime`], which are GNU's three readers.
    modtime: VisitedFileModtimeSlot,
    /// File size in bytes when `modtime` was captured.
    pub(crate) modtime_size: Option<i64>,
    /// `BUFFER_OBJFWD` slot table — per-buffer storage for variables
    /// that are forwarded into the C-side `struct buffer` in GNU.
    /// Mirrors the union of GNU's `Lisp_Object` slot fields in
    /// `buffer.h:319-462`. Indexed by [`neovm_value::forward::LispBufferObjFwd::offset`].
    ///
    /// Phase 8a of the symbol-redirect refactor adds the slot table.
    /// Phase 8b will migrate the hardcoded fields ([`Self::file_name`],
    /// [`Self::auto_save_file_name`], [`Self::read_only`],
    /// [`Self::multibyte`]) into slots and remove the duplicates.
    pub(crate) slots: [neovm_value::value::Value; BUFFER_SLOT_COUNT],
    /// Per-slot "is buffer-local in this buffer" bitmap. Bit `N` is
    /// set when this buffer has its own local value for the slot at
    /// offset `N`. Mirrors GNU `b->local_flags[]` (`buffer.h:646`,
    /// `char[MAX_PER_BUFFER_VARS]`); we use a `u64` bitmap because
    /// `BUFFER_SLOT_COUNT == 64`.
    ///
    /// **Semantics** (mirrors `set_internal` SYMBOL_FORWARDED arm at
    /// `data.c:1764-1791`):
    /// - Always-local slots (`local_flags_idx == -1`) ignore this
    ///   bitmap entirely; the slot is authoritative.
    /// - Conditional slots (`local_flags_idx >= 0`): a read returns
    ///   `slots[N]` iff bit `N` is set, otherwise the global default
    ///   from `Context::buffer_defaults[N]`. A write sets the bit
    ///   and writes the slot.
    ///
    /// Phase 10D wires the bitmap up; Phase 10A-C only used the
    /// always-local arm.
    pub(crate) local_flags: u64,
    /// Monotonic per-buffer write epoch bumped ONLY when a display-affecting
    /// buffer slot, `local_flags` bit, or `local_var_alist` binding is mutated
    /// on this buffer (or on whole-buffer local reset/kill/unscoped `slots_mut`).
    /// Non-display buffer-local writes (`font-lock-*`, `treesit-*`,
    /// `syntax-ppss-*`, etc.) leave this epoch untouched so
    /// `DisplayVarFingerprintMemo` Tier 2 stays warm across edits. Derived
    /// runtime invalidation state (not dumped).
    display_var_write_epoch: u64,
    /// Overlays attached to the buffer.
    pub(crate) overlays: OverlayList,
    /// GNU `BUF_OVERLAY_MODIFF`: incremented when live overlay ranges or
    /// properties change so redisplay observes overlay-only UI updates.
    pub(crate) overlay_modified_tick: i64,
    /// Memo for [`Self::overlay_content_digest`], keyed on the overlay tick.
    /// Not part of the buffer's identity: it is derived state, so clones and
    /// dumps may leave it empty and it recomputes on demand.
    pub(crate) overlay_digest_cache: std::cell::Cell<Option<(i64, u64)>>,
    /// Derived native wrap rules with mutator-local collection dependencies.
    /// No Lisp objects are retained; dumps start with an empty cache.
    pub(crate) word_wrap_policy_cache:
        std::cell::RefCell<Option<std::rc::Rc<crate::emacs_core::word_wrap::CachedWordWrapPolicy>>>,
    /// Memo for [`Self::automatic_composition_spans`], keyed on everything
    /// the scan reads. Derived state: clones and dumps may leave it empty and
    /// it recomputes on demand.
    pub(crate) automatic_composition_cache: std::cell::RefCell<
        Option<(
            AutomaticCompositionKey,
            std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>>,
        )>,
    >,
    /// Memo of the visible-range scan (`NEOMACS_COMPOSITION_FASTPATH`).
    pub(crate) automatic_composition_visible_cache: std::cell::RefCell<
        Option<(
            AutomaticCompositionVisibleKey,
            std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>>,
        )>,
    >,
    /// Shared undo owner for this text.
    pub(crate) undo_state: SharedUndoState,
    /// Handle on the editor's ONE saved point-before-command-or-undo, GNU's
    /// `point_before_last_command_or_undo` / `buffer_before_last_command_or_undo`
    /// globals (src/keyboard.c:232-233).  Every buffer a `BufferManager` owns
    /// holds a clone of the same cell, so a command-loop iteration in one
    /// buffer supersedes the point saved for every other one -- see
    /// [`SavedPointBeforeCommand`].
    pub(crate) saved_point_before_command: SavedPointBeforeCommand,
    /// GNU `struct buffer.long_line_optimizations_p` (`buffer.h`): redisplay
    /// found a line longer than `long-line-threshold`. Redisplay shortcuts and
    /// the fontification narrowing are in effect while this is set. Only
    /// [`Self::refresh_long_line_optimizations`] writes it.
    pub(crate) long_line_optimizations_p: bool,
    /// `chars_modified_tick` when the long-line scan last ran. Prevents
    /// redundant rescans within the same redisplay pass before
    /// `reset_unchanged_region` snaps `unchanged_modified_tick` to `modified_tick`
    /// (`src/xdisp.c:18303,20646-20663`).
    pub(crate) long_line_scan_tick: i64,
    /// Active depth of [`RawUnibyteCodingProbeGuard`] scopes mirroring GNU
    /// `bset_enable_multibyte_characters (current_buffer, Qnil)` at
    /// `src/fileio.c:5044`.
    pub(crate) raw_unibyte_probe_depth: u32,
}

/// Stand-in digest for an overlay set that cannot be content-addressed. Mixed
/// with the overlay tick so consecutive frames differ, which is precisely the
/// pre-digest behaviour.
const NO_OVERLAY_CONTENT_DIGEST: u64 = 0x4e6f_4469_6765_7374;

/// Everything [`Buffer::automatic_composition_spans`] reads, so the memo can
/// say when its answer is still good.
///
/// The scan consumes the buffer TEXT and the composition rule table, and
/// matches rules with regexes that consult this buffer's syntax table -- so
/// all four belong in the key. Keying on the text ticks alone would go stale
/// on `set-syntax-table`, which is exactly the class of silent staleness that
/// makes a cache worse than no cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutomaticCompositionKey {
    chars_tick: i64,
    props_tick: i64,
    table: usize,
    syntax_table: usize,
    category_table: usize,
    char_table_tick: u64,
    begv: usize,
    zv: usize,
}

/// Everything the visible-range composition scan reads: the text and its
/// properties (ticks), the rule table (identity, plus the global char-table
/// write tick for edits of it or of the syntax and category tables), the
/// buffer's syntax and category tables, the accessible narrowing bounds
/// (`BEGV`/`ZV`, which bound anchored patterns like `\'`, `` \` ``, `\>`,
/// `\b`, `$` as in GNU `autocmp_chars` `src/composite.c:947`), and the
/// scanned range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AutomaticCompositionVisibleKey {
    chars_tick: i64,
    props_tick: i64,
    table: usize,
    syntax_table: usize,
    category_table: usize,
    char_table_tick: u64,
    begv: usize,
    zv: usize,
    start: usize,
    end: usize,
}

impl AutomaticCompositionVisibleKey {
    #[inline]
    fn same_invalidation_inputs(&self, other: &Self) -> bool {
        self.chars_tick == other.chars_tick
            && self.props_tick == other.props_tick
            && self.table == other.table
            && self.syntax_table == other.syntax_table
            && self.category_table == other.category_table
            && self.char_table_tick == other.char_table_tick
            && self.begv == other.begv
            && self.zv == other.zv
    }
}

impl Buffer {
    /// Test-support: copied GNU `last_window_start`.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn last_window_start_for_test(&self) -> LispCharPos1 {
        self.last_window_start
    }

    /// Test-support: typed write for GNU `last_window_start`; the authority
    /// fence is the only cross-crate write route.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_last_window_start_raw(&mut self, value: LispCharPos1) {
        self.last_window_start = value;
    }

    /// The cached category projection for this buffer, if one is present.
    #[doc(hidden)]
    pub fn cached_word_wrap_policy(
        &self,
    ) -> Option<std::rc::Rc<crate::emacs_core::word_wrap::CachedWordWrapPolicy>> {
        self.word_wrap_policy_cache.borrow().clone()
    }

    /// Replace the cached category projection (dump restores start empty).
    #[doc(hidden)]
    pub fn store_word_wrap_policy_cache(
        &self,
        cache: Option<std::rc::Rc<crate::emacs_core::word_wrap::CachedWordWrapPolicy>>,
    ) {
        *self.word_wrap_policy_cache.borrow_mut() = cache;
    }
}

impl Buffer {
    /// Return the chartable Value stored in this buffer's syntax-table
    /// slot. Mirrors GNU `BVAR (buf, syntax_table)` — reading directly
    /// from `buffer->syntax_table` without any compiled shadow form.
    /// Falls back to `Value::NIL` for fresh buffers; callers that need
    /// the standard defaults should go through
    /// `current_buffer_syntax_table_object_in_buffers`, which seeds
    /// the slot on first access.
    pub fn syntax_chartable(&self) -> Value {
        self.slots[BUFFER_SLOT_SYNTAX_TABLE.index()]
    }

    fn swap_slot_with(&mut self, other: &mut Self, slot: BufferSlot) {
        mem::swap(
            &mut self.slots[slot.index()],
            &mut other.slots[slot.index()],
        );
        if buffer_slot_affects_display(slot) {
            self.bump_display_var_write_epoch();
            other.bump_display_var_write_epoch();
        }
    }

    fn swap_owned_text_state_with(&mut self, other: &mut Self) {
        mem::swap(&mut self.text, &mut other.text);
        // GNU buffer-swap-text marks both buffers clip_changed. The witness
        // is keyed by buffer identity inside each newly owned text allocation.
        self.text.acknowledge_mode_line_clip(other.id);
        other.text.acknowledge_mode_line_clip(self.id);
        self.text.note_mode_line_clipped(self.id);
        other.text.note_mode_line_clipped(other.id);
        mem::swap(&mut self.point, &mut other.point);
        mem::swap(&mut self.accessible_start, &mut other.accessible_start);
        mem::swap(&mut self.accessible_end, &mut other.accessible_end);
        mem::swap(&mut self.mark_marker, &mut other.mark_marker);
        mem::swap(&mut self.state_markers, &mut other.state_markers);
        mem::swap(&mut self.undo_state, &mut other.undo_state);
        mem::swap(&mut self.overlays, &mut other.overlays);
        // GNU `buffer-swap-text` swaps the long-line flag with the text
        // (`src/buffer.c:2630`).
        mem::swap(
            &mut self.long_line_optimizations_p,
            &mut other.long_line_optimizations_p,
        );
        mem::swap(
            &mut self.long_line_scan_tick,
            &mut other.long_line_scan_tick,
        );
        self.swap_slot_with(other, BUFFER_SLOT_MARK_ACTIVE);
        self.swap_slot_with(other, BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS);
        mem::swap(
            &mut self.raw_unibyte_probe_depth,
            &mut other.raw_unibyte_probe_depth,
        );
        self.swap_slot_with(other, BUFFER_SLOT_BIDI_DISPLAY_REORDERING);
        self.swap_slot_with(other, BUFFER_SLOT_BIDI_PARAGRAPH_DIRECTION);
        self.swap_slot_with(other, BUFFER_SLOT_BIDI_PARAGRAPH_SEPARATE_RE);
        self.swap_slot_with(other, BUFFER_SLOT_BIDI_PARAGRAPH_START_RE);
        self.slots[BUFFER_SLOT_POINT_BEFORE_SCROLL.index()] = Value::NIL;
        other.slots[BUFFER_SLOT_POINT_BEFORE_SCROLL.index()] = Value::NIL;
    }

    fn note_buffer_swap_text_self(&mut self) {
        self.text.note_mode_line_clipped(self.id);
        self.slots[BUFFER_SLOT_POINT_BEFORE_SCROLL.index()] = Value::NIL;
        self.text.record_char_modification(2);
        self.increment_overlay_modified_tick();
        self.increment_overlay_modified_tick();
    }
}

/// Bytes handed to `LispString::from_emacs_bytes`, which counts their
/// characters, while a multibyte buffer slice became a Lisp string: by
/// `Buffer::buffer_substring_lisp_string_no_properties_range` and by the
/// edit layer's `lisp_string_from_buffer_bytes`.  It observes those two
/// routes only.  Process-wide, which is exact under nextest's one test per
/// process.
#[cfg(test)]
pub(crate) static BUFFER_SLICE_RECOUNT_BYTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

impl Buffer {
    // -- Construction --------------------------------------------------------

    /// Create a new, empty buffer.
    ///
    /// `saved_point_before_command` is the editor's ONE saved-point cell (GNU's
    /// `point_before_last_command_or_undo` pair, src/keyboard.c:232-233).  It
    /// is a required argument rather than something a buffer mints for itself
    /// precisely because a private cell is the bug this models away: a buffer
    /// with its own saved point can never observe that a command in another
    /// buffer superseded it.  Production callers pass
    /// `BufferManager::saved_point_before_command`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new(
        id: BufferId,
        name: Value,
        saved_point_before_command: SavedPointBeforeCommand,
    ) -> Self {
        Self::new_with_text_backend_kind(
            id,
            name,
            ImplementedBufferTextBackendKind::GAP_BUFFER,
            saved_point_before_command,
        )
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn try_new_with_text_backend_kind(
        id: BufferId,
        name: Value,
        text_backend_kind: BufferTextBackendKind,
        saved_point_before_command: SavedPointBeforeCommand,
    ) -> Result<Self, BufferTextBackendKind> {
        let implemented_kind = text_backend_kind.implemented().ok_or(text_backend_kind)?;
        Ok(Self::new_with_text_backend_kind(
            id,
            name,
            implemented_kind,
            saved_point_before_command,
        ))
    }

    /// Create a buffer that belongs to no editor, minting a saved-point cell
    /// for it alone.
    ///
    /// This exists for STANDALONE buffers: layout, rendering and bridge tests
    /// in other crates that need a `Buffer` without a `BufferManager` around
    /// it.  It is named for that and kept separate from [`Buffer::new`] on
    /// purpose, because a buffer holding a private cell is exactly the defect
    /// ledger 122 removed -- the saved point-before-command is editor-global
    /// (GNU's `point_before_last_command_or_undo`, src/keyboard.c:232-233), and
    /// a buffer with its own cell can never observe that a command in another
    /// buffer superseded it.  A buffer an editor owns must come from
    /// `BufferManager`, which hands out clones of the one cell.
    pub fn new_standalone(id: BufferId, name: Value) -> Self {
        Self::new(id, name, SavedPointBeforeCommand::new_editor_global())
    }

    #[cfg(feature = "test-support")]
    /// [`Buffer::new_standalone`] with an explicit text backend.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn try_new_standalone_with_text_backend_kind(
        id: BufferId,
        name: Value,
        text_backend_kind: BufferTextBackendKind,
    ) -> Result<Self, BufferTextBackendKind> {
        Self::try_new_with_text_backend_kind(
            id,
            name,
            text_backend_kind,
            SavedPointBeforeCommand::new_editor_global(),
        )
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn new_with_text_backend_kind(
        id: BufferId,
        name: Value,
        text_backend_kind: ImplementedBufferTextBackendKind,
        saved_point_before_command: SavedPointBeforeCommand,
    ) -> Self {
        Self::new_with_slot_seeds(
            id,
            name,
            text_backend_kind,
            saved_point_before_command,
            materialize_slot_defaults(),
        )
    }

    /// Construct a buffer whose slots start as `slots`. Mirrors GNU's
    /// `reset_buffer` (`buffer.c:1088`) and `reset_buffer_local_variables`
    /// (`buffer.c:1136`) filling a fresh buffer from values built once.
    fn new_with_slot_seeds(
        id: BufferId,
        name: Value,
        text_backend_kind: ImplementedBufferTextBackendKind,
        saved_point_before_command: SavedPointBeforeCommand,
        slots: [Value; BUFFER_SLOT_COUNT],
    ) -> Self {
        assert!(name.is_string(), "buffer name must be a Lisp string");
        Self {
            line_number_anchor: std::cell::Cell::new(None),
            long_line_optimizations_p: false,
            long_line_scan_tick: 0,
            id,
            name,
            last_name: Value::NIL,
            base_buffer: None,
            text: BufferText::new_with_backend_kind(text_backend_kind),
            point: TextPositionAnchor::new(CharPos0::ZERO, EmacsBytePos::ZERO),
            mark_marker: MarkerRef::NONE,
            accessible_start: TextPositionAnchor::new(CharPos0::ZERO, EmacsBytePos::ZERO),
            accessible_end: TextPositionAnchor::new(CharPos0::ZERO, EmacsBytePos::ZERO),
            autosave_modified_tick: 1,
            auto_save_failure_time: 0,
            last_window_start: LispCharPos1::ONE,
            last_selected_window: None,
            inhibit_buffer_hooks: false,
            state_markers: None,
            local_var_alist: LocalVariableBindings::from_alist(Value::NIL),
            keymap: neovm_value::value::Value::NIL,
            // GNU `reset_buffer`: `b->modtime = make_timespec (0,
            // UNKNOWN_MODTIME_NSECS); b->modtime_size = -1;`
            // (`src/buffer.c:1092-1093`).
            modtime: VisitedFileModtimeSlot::default(),
            modtime_size: None,
            slots,
            // Phase 10D: every fresh buffer starts with no conditional
            // local-flag bits set. Reads of conditional slots fall
            // through to `Context::buffer_defaults` until a write or
            // `make-local-variable` flips the bit.
            local_flags: 0,
            display_var_write_epoch: 0,
            overlays: OverlayList::new(),
            overlay_modified_tick: 1,
            overlay_digest_cache: std::cell::Cell::new(None),
            word_wrap_policy_cache: std::cell::RefCell::new(None),
            automatic_composition_cache: std::cell::RefCell::new(None),
            automatic_composition_visible_cache: std::cell::RefCell::new(None),
            undo_state: SharedUndoState::new(),
            saved_point_before_command,
            raw_unibyte_probe_depth: 0,
        }
    }

    #[doc(hidden)]
    pub fn from_dump_parts(parts: BufferDumpParts) -> Self {
        assert!(parts.name.is_string(), "buffer name must be a Lisp string");
        Self {
            line_number_anchor: std::cell::Cell::new(None),
            id: parts.id,
            name: parts.name,
            last_name: parts.last_name,
            base_buffer: parts.base_buffer,
            text: parts.text,
            point: parts.point,
            mark_marker: parts.mark_marker,
            accessible_start: parts.accessible_start,
            accessible_end: parts.accessible_end,
            autosave_modified_tick: parts.autosave_modified_tick,
            auto_save_failure_time: parts.auto_save_failure_time,
            long_line_optimizations_p: parts.long_line_optimizations_p,
            long_line_scan_tick: 0,
            last_window_start: parts.last_window_start,
            last_selected_window: parts.last_selected_window,
            inhibit_buffer_hooks: parts.inhibit_buffer_hooks,
            state_markers: parts.state_markers,
            local_var_alist: LocalVariableBindings::from_alist(parts.local_var_alist),
            keymap: parts.keymap,
            modtime: VisitedFileModtimeSlot::new(parts.modtime),
            modtime_size: parts.modtime_size,
            slots: parts.slots,
            local_flags: parts.local_flags,
            display_var_write_epoch: 0,
            overlays: parts.overlays,
            overlay_modified_tick: parts.overlay_modified_tick,
            overlay_digest_cache: std::cell::Cell::new(None),
            word_wrap_policy_cache: std::cell::RefCell::new(None),
            automatic_composition_cache: std::cell::RefCell::new(None),
            automatic_composition_visible_cache: std::cell::RefCell::new(None),
            undo_state: parts.undo_state,
            saved_point_before_command: parts.saved_point_before_command,
            raw_unibyte_probe_depth: 0,
        }
    }

    pub fn name_value(&self) -> Value {
        self.name
    }

    pub fn id(&self) -> BufferId {
        self.id
    }

    pub fn local_var_alist_value(&self) -> Value {
        self.local_var_alist.as_lisp_alist()
    }

    /// Store the binding list returned by `Obarray::set_internal_localized`.
    ///
    /// The [`SetInternalAlist`] witness is the point: only that function can
    /// mint one, and it only ever rewrites a binding cdr in place or prepends
    /// a new head. A caller that unlinks interior entries has no way to reach
    /// this method and must use [`LocalVariableBindings::retain_bindings`],
    /// which cannot leave the derived index stale.
    #[doc(hidden)]
    pub fn replace_local_var_alist(&mut self, resolved_sym: SymId, alist: SetInternalAlist) {
        self.local_var_alist.replace_alist(alist.into_value());
        if variable_affects_display_by_sym_id(resolved_sym) {
            self.bump_display_var_write_epoch();
        }
    }

    #[inline]
    pub fn display_var_write_epoch(&self) -> u64 {
        self.display_var_write_epoch
    }

    #[inline]
    pub fn bump_display_var_write_epoch(&mut self) {
        self.display_var_write_epoch = self.display_var_write_epoch.wrapping_add(1);
    }

    #[inline]
    pub fn set_slot(&mut self, slot: BufferSlot, value: Value) {
        self.slots[slot.index()] = value;
        if buffer_slot_affects_display(slot) {
            self.bump_display_var_write_epoch();
        }
    }

    pub fn slot_values_snapshot(&self) -> [Value; BUFFER_SLOT_COUNT] {
        self.slots
    }

    #[inline]
    pub(crate) fn is_raw_unibyte_probe_active(&self) -> bool {
        self.raw_unibyte_probe_depth > 0
    }

    pub fn overlays(&self) -> &OverlayList {
        &self.overlays
    }

    pub fn overlays_mut(&mut self) -> &mut OverlayList {
        &mut self.overlays
    }

    /// True when every live overlay can only change appearance, never row
    /// geometry: at most 32 overlays whose plists carry only `face`,
    /// `priority` or `window`. The bounded shape mirrors the layout engine's
    /// face-overlay coverage so both consumers accept the same set.
    ///
    /// This certifies the properties present, not the metrics of the faces they
    /// name. Callers must still invalidate retained row geometry when overlays
    /// change, since face-only overlays can affect font metrics and wrapping.
    pub fn overlays_are_face_only(&self) -> bool {
        let overlays = &self.overlays;
        if overlays.len() > 32 {
            return false;
        }
        for overlay in overlays.overlays_in_gnu_lists_order() {
            let Some(mut plist) = overlays.overlay_plist(overlay) else {
                return false;
            };
            let mut pairs = 0;
            while !plist.is_nil() {
                if pairs == 16 || !plist.is_cons() {
                    return false;
                }
                let key = plist.cons_car();
                let rest = plist.cons_cdr();
                if !rest.is_cons()
                    || !matches!(
                        key.as_bare_symbol_name().as_deref(),
                        Some("face" | "priority" | "window")
                    )
                {
                    return false;
                }
                plist = rest.cons_cdr();
                pairs += 1;
            }
        }
        true
    }

    pub fn last_name_value(&self) -> Value {
        self.last_name
    }

    pub fn name_runtime_string_owned(&self) -> String {
        // Buffer names are decoded text (ASCII/Unicode); to_utf8_lossy is exact
        // for those and only differs for pathological raw-eight-bit names.
        self.name
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
            .expect("buffer name must be a Lisp string")
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_name(&self, name: &str) -> bool {
        // Compare the bytes: `get-buffer' asks every buffer, and decoding each
        // name into a fresh `String' made that ~10x GNU.  A name that is
        // valid UTF-8 decodes to itself, so only a raw-byte name still needs
        // the lossy comparison.
        let bytes = self
            .name
            .as_lisp_string()
            .expect("buffer name must be a Lisp string")
            .as_bytes();
        if bytes == name.as_bytes() {
            return true;
        }
        if bytes.is_ascii() || std::str::from_utf8(bytes).is_ok() {
            return false;
        }
        neovm_value::emacs_char::to_utf8_lossy(bytes) == name
    }

    pub fn name_starts_with_space(&self) -> bool {
        self.name
            .as_lisp_string()
            .expect("buffer name must be a Lisp string")
            .as_bytes()
            .first()
            == Some(&b' ')
    }

    pub fn set_name_value(&mut self, name: Value) {
        assert!(name.is_string(), "buffer name must be a Lisp string");
        self.name = name;
    }

    /// Visit the Lisp values a killed buffer still holds: what a killed
    /// buffer object keeps queryable while Lisp can reach it.
    pub(crate) fn trace_killed_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        visit(self.name);
        visit(self.last_name);
        self.text.trace_text_prop_roots_with(visit);
        visit(self.undo_state.list());
        self.overlays.trace_roots_with(visit);
        for slot in &self.slots {
            visit(*slot);
        }
        visit(self.local_var_alist.as_lisp_alist());
        visit(self.keymap);
    }

    /// Mirror the final object-state mutations in GNU `Fkill_buffer`:
    /// reset local state first, then move `name` to `last_name` and leave
    /// the buffer object addressable but not live.
    pub(crate) fn mark_killed_after_local_reset(&mut self) {
        let old_name = self.name;
        debug_assert!(old_name.is_string());
        self.last_name = old_name;
        self.name = Value::NIL;
        self.local_var_alist.replace_alist(Value::NIL);
        self.local_flags = 0;
        self.bump_display_var_write_epoch();
        self.keymap = Value::NIL;
        self.overlays.delete_all_overlays();
        // Step 11 P3 r3 N1: drop cached `CachedWordWrapPolicy` (which holds a
        // `CollectionReads` observation certificate) at kill time before moving
        // the buffer into `dead_buffers`, so a killed category-wrapped buffer
        // never leaks a live certificate across era open or teardown.
        self.store_word_wrap_policy_cache(None);
        // GNU free_buffer_text releases bytes, not MODIFF/SAVE_MODIFF.
        // Removed cons nodes can still be visited by an active buffer walk.
        let modification_state = (
            self.text.modified_tick(),
            self.text.chars_modified_tick(),
            self.text.save_modified_tick(),
        );
        self.text = BufferText::new();
        self.text.set_modification_state(
            modification_state.0,
            modification_state.1,
            modification_state.2,
        );
        self.mark_marker = MarkerRef::NONE;
        self.state_markers = None;
        self.undo_state = SharedUndoState::new();
        self.narrow_to_emacs_byte_range(EmacsByteRange::EMPTY);
        self.goto_emacs_byte_pos(EmacsBytePos::new(0));
    }

    pub(crate) fn set_last_name_value(&mut self, name: Value) {
        debug_assert!(name.is_nil() || name.is_string());
        self.last_name = name;
    }

    // -- Phase 10D: per-slot local-flag bitmap accessors. Conditional
    // -- BUFFER_OBJFWD slots (those with `local_flags_idx >= 0`) only
    // -- hold buffer-local values when their bit is set in
    // -- [`Self::local_flags`]. Always-local slots ignore the bitmap.
    // -- Mirrors GNU's `PER_BUFFER_VALUE_P` / `SET_PER_BUFFER_VALUE_P`
    // -- (`buffer.h:1640-1645`).

    /// Test whether the conditional slot at `offset` has a per-buffer
    /// local value installed in this buffer. Mirrors GNU
    /// `PER_BUFFER_VALUE_P` (`buffer.h:1640`).
    #[inline]
    pub fn slot_local_flag(&self, slot: BufferSlot) -> bool {
        (self.local_flags >> (slot.index() as u32)) & 1 != 0
    }

    /// Set or clear the conditional-local flag for the slot at
    /// `offset`. Mirrors GNU `SET_PER_BUFFER_VALUE_P` (`buffer.h:1645`).
    #[inline]
    pub fn set_slot_local_flag(&mut self, slot: BufferSlot, on: bool) {
        let bit = 1u64 << (slot.index() as u32);
        if on {
            self.local_flags |= bit;
        } else {
            self.local_flags &= !bit;
        }
        if buffer_slot_affects_display(slot) {
            self.bump_display_var_write_epoch();
        }
    }

    // -- Slot accessors for the four hardcoded fields targeted by
    // -- Phase 8b of the symbol-redirect refactor. `file_name` now
    // -- lives in [`Self::slots`] at [`BUFFER_SLOT_FILE_NAME`],
    // -- mirroring GNU's `BVAR(buffer, filename)`. The other three
    // -- (`auto_save_file_name` / `read_only` / `multibyte`) still
    // -- have struct fields during the staggered migration.

    /// Read `buffer-file-name` as the underlying Lisp value, mirroring GNU
    /// `BVAR(buf, filename)` (`buffer.h:319`).
    pub fn file_name_value(&self) -> Value {
        self.slots[BUFFER_SLOT_FILE_NAME.index()]
    }

    /// Clone `buffer-file-name` as an owned runtime string.
    /// This is a boundary helper for filesystem-facing code.
    pub fn file_name_runtime_string_owned(&self) -> Option<String> {
        self.file_name_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
    }

    /// Borrow `buffer-file-name`'s payload, tied to the BUFFER's borrow.
    ///
    /// DIVERGENCES.md 163: returning `&'static` here laundered a `&self`
    /// borrow of a buffer — itself obtained from `&ctx.buffers` — into a
    /// reference with no owner, so a caller could keep reading the name after
    /// the slot had been overwritten and the old string collected. Eliding to
    /// `&self` makes that a borrow error and costs nothing: every caller
    /// either clones immediately or uses the name inside the same `&`-borrow.
    pub fn file_name_lisp_string(&self) -> Option<&neovm_value::heap_types::LispString> {
        self.slots[BUFFER_SLOT_FILE_NAME.index()].as_lisp_string()
    }

    /// Write `buffer-file-name`. Mirrors GNU `bset_filename`
    /// (`buffer.c`). The slot stores either a Lisp string or `nil`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_file_name_value(&mut self, v: Value) {
        assert!(
            v.is_nil() || v.is_string(),
            "buffer-file-name must be nil or a Lisp string"
        );
        self.slots[BUFFER_SLOT_FILE_NAME.index()] = v;
    }

    /// Read `buffer-auto-save-file-name` as the underlying Lisp value,
    /// mirroring GNU `BVAR(buf, auto_save_file_name)` (`buffer.h:323`).
    pub fn auto_save_file_name_value(&self) -> Value {
        self.slots[BUFFER_SLOT_AUTO_SAVE_FILE_NAME.index()]
    }

    #[cfg(feature = "test-support")]
    /// Clone `buffer-auto-save-file-name` as an owned runtime string.
    /// This is a boundary helper for filesystem-facing code.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn auto_save_file_name_runtime_string_owned(&self) -> Option<String> {
        self.auto_save_file_name_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
    }

    /// Tied to the buffer's borrow, not `'static` — see
    /// `file_name_lisp_string` (DIVERGENCES.md 163).
    pub fn auto_save_file_name_lisp_string(&self) -> Option<&neovm_value::heap_types::LispString> {
        self.slots[BUFFER_SLOT_AUTO_SAVE_FILE_NAME.index()].as_lisp_string()
    }

    /// Write `buffer-auto-save-file-name`. Mirrors GNU
    /// `bset_auto_save_file_name`. The slot stores either a Lisp string or
    /// `nil`.
    pub fn set_auto_save_file_name_value(&mut self, v: Value) {
        assert!(
            v.is_nil() || v.is_string(),
            "buffer-auto-save-file-name must be nil or a Lisp string"
        );
        self.slots[BUFFER_SLOT_AUTO_SAVE_FILE_NAME.index()] = v;
    }

    /// Read `buffer-read-only`, mirroring GNU
    /// `BVAR(buf, read_only)`. A non-nil slot maps to `true`.
    pub fn get_read_only(&self) -> bool {
        self.slots[BUFFER_SLOT_READ_ONLY.index()].is_truthy()
    }

    /// The raw `buffer-read-only` slot, for callers that must publish the
    /// exact Lisp value rather than its truthiness. GNU
    /// `frame-or-buffer-changed-p` stores `BVAR (buf, read_only)` itself in
    /// its state vector (src/dispnew.c:7098).
    pub fn read_only_value(&self) -> Value {
        self.slots[BUFFER_SLOT_READ_ONLY.index()]
    }

    /// Write `buffer-read-only`. `true` stores `Value::T`, `false`
    /// stores `Value::NIL`.
    pub fn set_read_only_value(&mut self, v: bool) {
        self.slots[BUFFER_SLOT_READ_ONLY.index()] = if v { Value::T } else { Value::NIL };
    }

    /// Read `enable-multibyte-characters`, mirroring GNU
    /// `BVAR(buf, enable_multibyte_characters)`. A non-nil slot
    /// maps to `true`.
    pub fn get_multibyte(&self) -> bool {
        self.slots[BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS.index()].is_truthy()
    }

    /// Write `enable-multibyte-characters`. `true` stores
    /// `Value::T`, `false` stores `Value::NIL`.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_multibyte_value(&mut self, v: bool) {
        self.raw_unibyte_probe_depth = 0;
        self.text.set_multibyte(v);
        self.set_slot(
            BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS,
            if v { Value::T } else { Value::NIL },
        );
    }

    // -- Point queries -------------------------------------------------------

    /// Current point as an Emacs byte position.
    pub fn point_emacs_byte_pos(&self) -> EmacsBytePos {
        self.point.emacs_byte_pos()
    }

    /// Current point as a paired character/byte anchor.
    pub fn point_anchor(&self) -> TextPositionAnchor {
        self.point
    }

    /// Beginning of the accessible portion as a paired character/byte anchor.
    pub(crate) fn point_min_anchor(&self) -> TextPositionAnchor {
        TextPositionAnchor::new(self.point_min_char_pos(), self.point_min_emacs_byte_pos())
    }

    /// End of the accessible portion as a paired character/byte anchor.
    pub(crate) fn point_max_anchor(&self) -> TextPositionAnchor {
        TextPositionAnchor::new(self.point_max_char_pos(), self.point_max_emacs_byte_pos())
    }

    /// Restore point from a paired character/byte anchor.
    ///
    /// This is the Rust-side equivalent of GNU's `SET_PT_BOTH`/
    /// `TEMP_SET_PT_BOTH`: callers that already preserved both coordinates
    /// can restore them atomically.  The active text backend still recomputes
    /// the authoritative character coordinate from the restored byte
    /// coordinate, and debug builds verify that the saved pair was coherent.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_point_anchor(&mut self, point: TextPositionAnchor) {
        let requested_byte = point.emacs_byte_pos();
        let restored = self.accessible_anchor_for_emacs_byte_pos(requested_byte);
        self.set_point_anchor_unchecked(restored);
        if restored.emacs_byte_pos() == requested_byte {
            debug_assert_eq!(
                restored.char_pos(),
                point.char_pos().min(self.total_char_end_pos())
            );
        }
    }

    /// Byte offsets of the three positions a compiled `(point)`, `(point-min)`
    /// or `(point-max)` reads, measured from the start of the buffer object.
    ///
    /// GNU answers each of these with a single bytecode opcode reading a field
    /// of `current_buffer`; these constants let the JIT do the same thing
    /// instead of calling a shim that does the load on its behalf. See
    /// [`TextPositionAnchor::CHAR_POS_OFFSET`] for why baking an offset is
    /// sound for JIT-generated code and not for an AOT object.
    #[doc(hidden)]
    pub const POINT_CHAR_POS_OFFSET: usize =
        std::mem::offset_of!(Self, point) + TextPositionAnchor::CHAR_POS_OFFSET;
    #[doc(hidden)]
    pub const BEGV_CHAR_POS_OFFSET: usize =
        std::mem::offset_of!(Self, accessible_start) + TextPositionAnchor::CHAR_POS_OFFSET;
    #[doc(hidden)]
    pub const ZV_CHAR_POS_OFFSET: usize =
        std::mem::offset_of!(Self, accessible_end) + TextPositionAnchor::CHAR_POS_OFFSET;
    /// The byte-coordinate twins, for `bobp`/`eobp`, which compare
    /// `point_emacs_byte_pos` against the accessible region's byte bounds.
    #[doc(hidden)]
    pub const POINT_EMACS_BYTE_POS_OFFSET: usize =
        std::mem::offset_of!(Self, point) + TextPositionAnchor::EMACS_BYTE_POS_OFFSET;
    #[doc(hidden)]
    pub const BEGV_EMACS_BYTE_POS_OFFSET: usize =
        std::mem::offset_of!(Self, accessible_start) + TextPositionAnchor::EMACS_BYTE_POS_OFFSET;
    #[doc(hidden)]
    pub const ZV_EMACS_BYTE_POS_OFFSET: usize =
        std::mem::offset_of!(Self, accessible_end) + TextPositionAnchor::EMACS_BYTE_POS_OFFSET;

    /// Current point converted to a character position.
    pub fn point_char_pos(&self) -> CharPos0 {
        self.point.char_pos()
    }

    /// Current point as a 1-based Lisp character position.
    pub fn point_lisp_char_pos(&self) -> LispCharPos1 {
        self.point_char_pos().to_lisp()
    }

    /// Beginning of the accessible portion (Emacs byte position).
    pub fn point_min_emacs_byte_pos(&self) -> EmacsBytePos {
        self.accessible_start.emacs_byte_pos()
    }

    /// Beginning of the accessible portion (character position).
    pub fn point_min_char_pos(&self) -> CharPos0 {
        self.accessible_start.char_pos()
    }

    /// Point, convertible to a fixnum without a range check.
    #[doc(hidden)]
    pub fn point_position(&self) -> BufferLispPos {
        BufferLispPos::of_live_buffer(self.point_char_pos())
    }

    /// `point-min`, convertible to a fixnum without a range check.
    #[doc(hidden)]
    pub fn point_min_position(&self) -> BufferLispPos {
        BufferLispPos::of_live_buffer(self.point_min_char_pos())
    }

    /// `point-max`, convertible to a fixnum without a range check.
    #[doc(hidden)]
    pub fn point_max_position(&self) -> BufferLispPos {
        BufferLispPos::of_live_buffer(self.point_max_char_pos())
    }

    /// Beginning of the accessible portion as a 1-based Lisp character position.
    pub fn point_min_lisp_char_pos(&self) -> LispCharPos1 {
        self.point_min_char_pos().to_lisp()
    }

    /// End of the accessible portion (Emacs byte position).
    pub fn point_max_emacs_byte_pos(&self) -> EmacsBytePos {
        self.accessible_end.emacs_byte_pos()
    }

    /// End of the accessible portion (character position).
    pub fn point_max_char_pos(&self) -> CharPos0 {
        self.accessible_end.char_pos()
    }

    /// End of the accessible portion as a 1-based Lisp character position.
    pub fn point_max_lisp_char_pos(&self) -> LispCharPos1 {
        self.point_max_char_pos().to_lisp()
    }

    /// GNU `struct buffer.long_line_optimizations_p` (`buffer.h`): redisplay
    /// found a line longer than `long-line-threshold`, so the long-line
    /// display shortcuts and the `fontification-functions` narrowing are in
    /// effect.
    pub fn long_line_optimizations_p(&self) -> bool {
        self.long_line_optimizations_p
    }

    /// GNU `BVAR (buffer, truncate_lines)`: lines too wide for the window are
    /// truncated rather than continued. Read by the long-line redisplay
    /// shortcuts (`src/indent.c:635`, `src/window.c:6157`).
    pub fn truncate_lines_p(&self) -> bool {
        !self.slots[BUFFER_SLOT_TRUNCATE_LINES.index()].is_nil()
    }

    /// Rescan the accessible region for a line longer than `threshold`
    /// characters, following GNU `redisplay_window` (`src/xdisp.c:20646-20663`):
    /// stop at the first line over the threshold, and rescan a buffer that has
    /// no long line only when `CHARS_MODIFF - UNCHANGED_MODIFIED > 8` or the
    /// restriction changed (`clip_changed`). As a Neomacs-only optimization,
    /// also skips rescanning when `long_line_scan_tick == chars_tick` and
    /// `!clip_changed`, avoiding redundant scans across multiple windows or
    /// fontification checks within the same redisplay pass before
    /// [`Self::reset_unchanged_region`] snaps `unchanged_modified_tick` to
    /// `modified_tick`. Non-positive thresholds are treated as disabled,
    /// matching GNU's "positive integer or nil" contract for
    /// `long-line-threshold`.
    ///
    /// Returns whether a long line is present. Because every Emacs character
    /// occupies at least one byte, a line whose byte length is at most
    /// `threshold` cannot exceed `threshold` characters; only lines whose byte
    /// span exceeds `threshold` convert endpoints to character positions.
    #[doc(hidden)]
    pub fn refresh_long_line_optimizations(&mut self, threshold: i64) -> bool {
        if self.long_line_optimizations_p {
            return true;
        }
        if threshold <= 0 {
            return false;
        }
        let chars_tick = self.chars_modified_tick();
        let unchanged = self.unchanged_modified_tick();
        if !self.mode_line_clip_changed()
            && (chars_tick.saturating_sub(unchanged) <= 8 || self.long_line_scan_tick == chars_tick)
        {
            return false;
        }
        self.long_line_scan_tick = chars_tick;
        #[cfg(test)]
        LONG_LINE_FULL_SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let limit = self.point_max_emacs_byte_pos();
        let mut byte = self.point_min_emacs_byte_pos();
        let mut found = false;
        while byte < limit {
            let (past, crossed) = self.nth_newline_emacs_byte(byte, limit, 1);
            let next = if crossed == 0 { limit } else { past };
            if (next.get() - byte.get()) as i64 > threshold {
                let start_chars = self.emacs_byte_pos_to_lisp_char_pos(byte).as_i64();
                let next_chars = self.emacs_byte_pos_to_lisp_char_pos(next).as_i64();
                if next_chars.saturating_sub(start_chars) > threshold {
                    found = true;
                    break;
                }
            }
            if crossed == 0 {
                break;
            }
            byte = next;
        }
        self.long_line_optimizations_p = found;
        found
    }

    /// Total number of characters in the buffer text.
    pub fn total_char_len(&self) -> CharLen {
        self.text.char_count()
    }

    /// Exclusive full-buffer end position in internal character coordinates.
    pub fn total_char_end_pos(&self) -> CharPos0 {
        CharPos0::ZERO.add_len(self.total_char_len())
    }

    /// GNU `Z` as a 1-based Lisp character position.
    pub fn z_lisp_char_pos(&self) -> LispCharPos1 {
        self.total_char_end_pos().to_lisp()
    }

    /// Full buffer bounds in Lisp character positions, ignoring narrowing.
    pub fn full_lisp_char_region(&self) -> FullBufferLispCharRange {
        FullBufferLispCharRange::new(self.z_lisp_char_pos())
    }

    /// Total number of Emacs bytes in the buffer text.
    pub fn total_emacs_byte_len(&self) -> EmacsByteLen {
        self.text.emacs_byte_len()
    }

    /// Exclusive full-buffer end position in Emacs byte coordinates.
    pub fn total_emacs_byte_end_pos(&self) -> EmacsBytePos {
        EmacsBytePos::ZERO.add_len(self.total_emacs_byte_len())
    }

    pub fn is_text_empty(&self) -> bool {
        self.text.is_empty()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn full_text_string(&self) -> String {
        self.text.full_text_string()
    }

    pub fn text_snapshot(&self) -> BufferTextSnapshot {
        BufferTextSnapshot {
            text: self.text.clone(),
        }
    }

    pub fn text_backend_kind(&self) -> BufferTextBackendKind {
        self.text.backend_kind()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn shares_text_storage_with(&self, other: &Self) -> bool {
        self.text.shares_storage_with(&other.text)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Whether both buffers share the one undo owner (VIS read arm, lead
    /// #1052).  The `undo_state` field is `pub(crate)` in every arm; this
    /// forwarder returns a bool and never exposes the `Rc<RefCell<_>>`.
    pub(crate) fn shares_undo_state_with_for_test(&self, other: &Self) -> bool {
        self.undo_state.shares_with(&other.undo_state)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied char-to-byte conversion through the live text (VIS read arm,
    /// lead #1052); the `text` field is `pub(crate)` in every arm.
    pub(crate) fn char_pos_to_emacs_byte_pos_for_test(&self, char_pos: CharPos0) -> EmacsBytePos {
        self.text.char_pos_to_emacs_byte_pos(char_pos)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied anchor-storage snapshot through the live text (VIS read arm,
    /// lead #1052); a plain `(lisp, emacs)` tuple, never a storage borrow.
    pub(crate) fn anchor_storage_snapshot_for_test(&self) -> (usize, usize) {
        self.text.anchor_storage_snapshot()
    }

    /// Test-support raw write for `BufferText::set_modified_tick`; the
    /// authority fence `test_support::authority::set_text_modified_tick_for_
    /// test` is the only cross-crate write route.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_text_modified_tick_raw(&self, tick: i64) {
        self.text.set_modified_tick(tick);
    }

    /// Test-support raw write for `BufferText::set_modification_state`; the
    /// authority fence `test_support::authority::set_text_modification_state_
    /// for_test` is the only cross-crate write route.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn set_text_modification_state_raw(
        &self,
        modified_tick: i64,
        chars_modified_tick: i64,
        save_modified_tick: i64,
    ) {
        self.text
            .set_modification_state(modified_tick, chars_modified_tick, save_modified_tick);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Address of the editor-global saved-point cell (VIS read arm, lead
    /// #1052).  The `saved_point_before_command` field is `pub(crate)` in
    /// every arm; the address is a plain scalar, so no `Rc<Cell<_>>` handle
    /// crosses the crate boundary.
    pub(crate) fn saved_point_cell_address_for_test(&self) -> usize {
        self.saved_point_before_command.cell_address()
    }

    /// Test-support raw write for `SavedPointBeforeCommand::save`; the
    /// authority fence `test_support::authority::save_point_before_command_
    /// for_test` is the only cross-crate write route and the interior
    /// `Rc<Cell<_>>` cell stays inside this crate.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn save_point_before_command_raw(&self, buffer: BufferId, point: CharPos0) {
        self.saved_point_before_command.save(buffer, point);
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn replace_text_snapshot_for_test(
        &mut self,
        snapshot: BufferTextBytesSnapshot,
        kind: ImplementedBufferTextBackendKind,
    ) {
        self.text = BufferText::from_snapshot_with_backend_kind(snapshot, kind);
    }

    #[doc(hidden)]
    pub fn dump_text_backend_kind(&self) -> ImplementedBufferTextBackendKind {
        self.text.implemented_backend_kind()
    }

    #[doc(hidden)]
    pub fn dump_text_bytes(&self) -> Vec<u8> {
        self.text.dump_text()
    }

    #[doc(hidden)]
    pub fn dump_gap_state(&self) -> (usize, usize) {
        self.text.dump_gap_state()
    }

    #[doc(hidden)]
    pub fn convert_text_backend_kind(&mut self, kind: ImplementedBufferTextBackendKind) {
        self.text.convert_backend_kind(kind);
    }

    pub fn gap_position_lisp(&self) -> i64 {
        self.text.gap_position_lisp()
    }

    pub fn gap_size_lisp(&self) -> i64 {
        self.text.gap_size_lisp()
    }

    /// Full buffer range in Emacs bytes, ignoring narrowing.
    pub fn full_emacs_byte_range(&self) -> EmacsByteRange {
        EmacsByteRange::from_start_len(EmacsBytePos::ZERO, self.total_emacs_byte_len())
    }

    /// Accessible buffer range in Emacs bytes, respecting narrowing.
    pub fn accessible_emacs_byte_range(&self) -> EmacsByteRange {
        EmacsByteRange::new(
            self.point_min_emacs_byte_pos(),
            self.point_max_emacs_byte_pos(),
        )
    }

    /// Accessible buffer bounds in Emacs bytes, preserving the narrowing
    /// meaning in the type for motion/search code.
    pub fn accessible_emacs_byte_region(&self) -> AccessibleEmacsByteRange {
        AccessibleEmacsByteRange::new(self.accessible_emacs_byte_range())
    }

    /// Accessible buffer bounds in internal character positions.
    pub fn accessible_char_region(&self) -> AccessibleCharRange {
        AccessibleCharRange::new(CharRange::new(
            self.point_min_char_pos(),
            self.point_max_char_pos(),
        ))
    }

    /// Character length of the accessible portion, respecting narrowing.
    pub fn accessible_char_len(&self) -> CharLen {
        self.point_max_char_pos()
            .saturating_offset_from(self.point_min_char_pos())
    }

    pub fn is_narrowed(&self) -> bool {
        let accessible = self.accessible_emacs_byte_region();
        accessible.start() > EmacsBytePos::ZERO
            || accessible.end() < self.total_emacs_byte_end_pos()
    }

    /// Convert a 0-based character position to an Emacs byte position,
    /// clamping to the buffer text length.
    pub fn char_pos_to_emacs_byte_pos_clamped(&self, char_pos: CharPos0) -> EmacsBytePos {
        let char_pos = char_pos.min(self.total_char_end_pos());
        // Point is a maintained (char, byte) pair, and scans resume AT
        // point constantly (parse-partial-sexp moves point to its stop and
        // the next call starts there) — the text layer would otherwise walk
        // from its nearest stride anchor for the same answer.
        if char_pos == self.point.char_pos() {
            return self.point.emacs_byte_pos();
        }
        self.text.char_pos_to_emacs_byte_pos(char_pos)
    }

    /// Convert an Emacs byte position to a 0-based character position,
    /// clamping to the buffer text length.
    pub fn emacs_byte_pos_to_char_pos_clamped(&self, byte_pos: EmacsBytePos) -> CharPos0 {
        let byte_pos = byte_pos.min(self.total_emacs_byte_end_pos());
        if byte_pos == self.point.emacs_byte_pos() {
            return self.point.char_pos();
        }
        self.text.emacs_byte_pos_to_char_pos(byte_pos)
    }

    /// Native fontification conversion which never grows a position cache.
    #[doc(hidden)]
    pub fn char_pos_to_emacs_byte_pos_clamped_no_alloc(&self, char_pos: CharPos0) -> EmacsBytePos {
        let char_pos = char_pos.min(self.total_char_end_pos());
        if char_pos == self.point.char_pos() {
            return self.point.emacs_byte_pos();
        }
        self.text.char_pos_to_emacs_byte_pos_no_alloc(char_pos)
    }

    /// Native fontification conversion for a character-boundary byte position.
    /// Clamp stale endpoints without publishing growing position-anchor storage.
    #[doc(hidden)]
    pub fn emacs_byte_pos_to_char_pos_clamped_no_alloc(&self, byte_pos: EmacsBytePos) -> CharPos0 {
        let byte_pos = byte_pos.min(self.total_emacs_byte_end_pos());
        if byte_pos == self.point.emacs_byte_pos() {
            return self.point.char_pos();
        }
        self.text.emacs_byte_pos_to_char_pos_no_alloc(byte_pos)
    }

    pub fn emacs_byte_pos_to_lisp_char_pos(&self, byte_pos: EmacsBytePos) -> LispCharPos1 {
        self.emacs_byte_pos_to_char_pos_clamped(byte_pos).to_lisp()
    }

    /// [`Self::emacs_byte_pos_to_lisp_char_pos`], clamped into this buffer, so
    /// it converts to a fixnum without a range check.
    #[doc(hidden)]
    pub fn emacs_byte_pos_to_position(&self, byte_pos: EmacsBytePos) -> BufferLispPos {
        BufferLispPos::of_live_buffer(self.emacs_byte_pos_to_char_pos_clamped(byte_pos))
    }

    /// See [`BufferText::single_byte_chars_end`]: where it is `Some(end)`,
    /// [`Self::emacs_byte_pos_to_lisp_char_pos`] of `p` is `min(p, end) + 1`.
    #[inline]
    pub fn text_single_byte_chars_end(
        &self,
    ) -> Option<super::buffer_text::SingleByteBufferEnd<'_>> {
        self.text.single_byte_chars_end()
    }

    /// Convert a 1-based Lisp character position to a byte position, clamping
    /// to the full buffer.
    pub fn lisp_pos_to_emacs_byte_pos(&self, lisp_pos: LispCharPos1) -> EmacsBytePos {
        let char_pos = lisp_pos.to_char_pos();
        self.char_pos_to_emacs_byte_pos_clamped(char_pos)
    }

    /// Convert a 1-based Lisp character position to a byte position, clamping
    /// to the accessible region.
    pub fn lisp_pos_to_accessible_emacs_byte_pos(&self, lisp_pos: LispCharPos1) -> EmacsBytePos {
        let char_pos = lisp_pos.to_char_pos();
        let clamped_char = char_pos.clamp(self.point_min_char_pos(), self.point_max_char_pos());
        self.text.char_pos_to_emacs_byte_pos(clamped_char)
    }

    /// Convert a 1-based Lisp character position to a byte position, clamping
    /// to the *full* buffer range (ignoring narrowing).
    ///
    /// GNU Emacs: `set-marker` clamps to the full buffer, not the narrowed
    /// region, so markers can be placed outside the accessible range.
    pub fn lisp_pos_to_full_buffer_emacs_byte_pos(&self, lisp_pos: LispCharPos1) -> EmacsBytePos {
        let char_pos = lisp_pos.to_char_pos();
        self.text
            .char_pos_to_emacs_byte_pos(char_pos.min(self.total_char_end_pos()))
    }

    // -- Point movement ------------------------------------------------------

    /// Set point in Emacs bytes, clamping to the accessible region `[begv, zv]`.
    pub fn goto_emacs_byte_pos(&mut self, pos: EmacsBytePos) {
        self.set_point_anchor_unchecked(self.accessible_anchor_for_emacs_byte_pos(pos));
    }

    /// Advance point by `displacement` characters in a single storage borrow
    /// when within `[BEGV, ZV]` and free of text properties, overlays, and
    /// indirect-buffer state markers.
    ///
    /// Returns [`FastPointMoveResult::NeedsSlowPath`] without mutating point
    /// whenever hooks, intangible adjustments, state markers, or boundary
    /// signals may apply.
    #[inline]
    pub fn step_point_by_chars_fast(&mut self, displacement: i64) -> FastPointMoveResult {
        if self.state_markers.is_some() || !self.overlays.is_empty() {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let cur_char = self.point.char_pos().get() as i64;
        let Some(desired) = cur_char.checked_add(displacement) else {
            return FastPointMoveResult::NeedsSlowPath;
        };
        if desired < self.accessible_start.char_pos().get() as i64
            || desired > self.accessible_end.char_pos().get() as i64
        {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let Some(new_anchor) =
            self.text
                .step_anchor_if_no_text_props(self.point, displacement, self.get_multibyte())
        else {
            return FastPointMoveResult::NeedsSlowPath;
        };
        self.set_point_anchor_unchecked(new_anchor);
        FastPointMoveResult::Moved
    }

    /// Move point to 1-based `lisp_pos` (clamped to `[BEGV, ZV]`) in a single
    /// storage borrow when free of text properties, overlays, and
    /// indirect-buffer state markers.
    ///
    /// Returns [`FastPointMoveResult::NeedsSlowPath`] without mutating point
    /// whenever hooks, intangible adjustments, or state markers may apply.
    #[inline]
    pub fn goto_lisp_char_fast(&mut self, lisp_pos: LispCharPos1) -> FastPointMoveResult {
        if self.state_markers.is_some() || !self.overlays.is_empty() {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let clamped_char = lisp_pos
            .to_char_pos()
            .clamp(self.point_min_char_pos(), self.point_max_char_pos());
        let Some(new_anchor) = self.text.anchor_for_char_pos_if_no_text_props(clamped_char) else {
            return FastPointMoveResult::NeedsSlowPath;
        };
        self.set_point_anchor_unchecked(new_anchor);
        FastPointMoveResult::Moved
    }

    /// Move point to 1-based `lisp_pos` (clamped to `[BEGV, ZV]`) when the
    /// caller has already proven no point-motion hooks or intangible properties
    /// can fire (even when unrelated text properties or overlays exist).
    #[inline]
    pub(crate) fn goto_lisp_char_without_motion_hooks(
        &mut self,
        lisp_pos: LispCharPos1,
    ) -> FastPointMoveResult {
        if self.state_markers.is_some() {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let clamped_char = lisp_pos
            .to_char_pos()
            .clamp(self.point_min_char_pos(), self.point_max_char_pos());
        let new_anchor = self.text.anchor_for_char_pos(clamped_char);
        self.set_point_anchor_unchecked(new_anchor);
        FastPointMoveResult::Moved
    }

    /// Advance point by `displacement` characters when the caller has already
    /// proven no point-motion hooks or intangible properties can fire and
    /// `self.state_markers.is_none()`.
    #[inline]
    pub(crate) fn step_point_by_chars_without_motion_hooks(
        &mut self,
        displacement: i64,
    ) -> FastPointMoveResult {
        if self.state_markers.is_some() {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let cur_char = self.point.char_pos().get() as i64;
        let Some(desired) = cur_char.checked_add(displacement) else {
            return FastPointMoveResult::NeedsSlowPath;
        };
        if desired < self.accessible_start.char_pos().get() as i64
            || desired > self.accessible_end.char_pos().get() as i64
        {
            return FastPointMoveResult::NeedsSlowPath;
        }
        let new_anchor = self.text.step_anchor_without_motion_hooks(
            self.point,
            displacement,
            self.get_multibyte(),
        );
        self.set_point_anchor_unchecked(new_anchor);
        FastPointMoveResult::Moved
    }

    // -- Undo helpers --------------------------------------------------------

    /// Get the current `buffer-undo-list` value from buffer-local properties.
    pub fn get_undo_list(&self) -> Value {
        self.undo_state.list()
    }

    /// Store the `buffer-undo-list` value into the shared undo
    /// state. The SharedUndoState is the single source of truth —
    /// reads of `buffer-undo-list` route through
    /// [`Self::get_undo_list`] regardless of which Buffer in an
    /// indirect-buffer chain is queried.
    pub fn set_undo_list(&mut self, value: Value) {
        self.undo_state.set_list(value);
    }

    // -- Text queries --------------------------------------------------------

    fn clamped_emacs_byte_pos(&self, pos: EmacsBytePos) -> EmacsBytePos {
        pos.min(self.total_emacs_byte_end_pos())
    }

    fn clamped_emacs_byte_range(&self, range: EmacsByteRange) -> EmacsByteRange {
        let total = self.total_emacs_byte_end_pos();
        let start = range.start().min(total);
        let end = range.end().max(start).min(total);
        EmacsByteRange::new(start, end)
    }

    pub fn copy_emacs_byte_range_to(&self, range: EmacsByteRange, out: &mut Vec<u8>) {
        self.text
            .copy_emacs_byte_range_to(self.clamped_emacs_byte_range(range), out);
    }

    pub fn emacs_byte_at_pos(&self, pos: EmacsBytePos) -> Option<u8> {
        self.text
            .emacs_byte_at_pos(self.clamped_emacs_byte_pos(pos))
    }

    /// Emacs character *code* (u32, including codes outside the Unicode range
    /// for raw bytes) at a byte position.
    pub fn char_code_at_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<u32> {
        self.text
            .char_code_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    /// See `BufferText::contiguous_window_at`: the gap half (or storage
    /// chunk) containing logical byte `pos`, for borrow-free sequential
    /// scans. Valid only until the next text mutation.
    pub fn contiguous_window_at(&self, pos: usize) -> Option<(usize, *const u8, usize)> {
        self.text.contiguous_window_at(pos)
    }

    /// The interval plist covering char `pos`, or `None` when no interval
    /// covers it. The callback runs under the storage borrow.
    pub fn with_interval_plist_at_char_pos<R>(
        &self,
        pos: CharPos0,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>) -> R,
    ) -> R {
        self.text.with_interval_plist_at_char_pos(pos, f)
    }

    /// The interval plist covering an Emacs byte position, or `None` when no
    /// interval covers it. The callback runs under the storage borrow.
    pub fn with_interval_plist_at_emacs_byte_pos<R>(
        &self,
        pos: EmacsBytePos,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>) -> R,
    ) -> R {
        self.text
            .with_interval_plist_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos), f)
    }

    pub fn text_props_get_property_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<Value> {
        self.text
            .text_props_get_property_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos), name)
    }

    /// Char-addressed property read: callers that already hold a char
    /// position must use this instead of converting to bytes just for the
    /// callee to convert straight back (a measured full round trip per
    /// property lookup on the font-lock path).
    pub fn text_props_get_property_at_char_pos(&self, pos: CharPos0, name: Value) -> Option<Value> {
        self.text
            .text_props_get_property_at_char_pos(pos.min(self.total_char_end_pos()), name)
    }

    pub fn text_props_get_property_at_char_pos_known_possible(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> Option<Value> {
        self.text
            .text_props_get_property_at_char_pos_known_possible(
                pos.min(self.total_char_end_pos()),
                name,
            )
    }

    #[inline]
    pub(crate) fn with_point_text_property_read<R>(
        &self,
        pos: CharPos0,
        read: impl FnOnce(PointPropertyRead<'_>) -> R,
    ) -> R {
        self.text.with_point_text_property_read(pos, read)
    }

    pub fn text_props_can_prove_name_absent_without_plist_read(&self, name: Value) -> bool {
        self.text
            .text_props_can_prove_name_absent_without_plist_read(name)
    }

    /// Conservative whole-buffer presence of text property `name`.
    pub fn text_props_property_name_presence(
        &self,
        name: Value,
    ) -> super::text_props::PropertyNamePresence {
        self.text.text_props_property_name_presence(name)
    }

    #[inline]
    pub(crate) fn text_props_property_names_are_absent(&self, names: &[Value]) -> bool {
        self.text.text_props_property_names_are_absent(names)
    }

    /// Property `name` at char `pos` plus the `[start, end)` char run over
    /// which it is constant.  See
    /// [`BufferText::get_property_run_at_char_pos`].
    pub fn get_property_run_at_char_pos(
        &self,
        pos: CharPos0,
        name: Value,
    ) -> (Option<Value>, CharPos0, CharPos0) {
        self.text.get_property_run_at_char_pos(pos, name)
    }

    /// Test hook: see `TextPropertyTable::debug_syntax_caches_consistent`.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn debug_syntax_caches_consistent(&self) -> Result<(), String> {
        self.text.debug_syntax_caches_consistent()
    }

    /// The interval plist covering char `pos` plus its `[start, end)` char run.
    /// The callback runs under the storage borrow.
    pub fn with_interval_plist_run_at_char_pos<R>(
        &self,
        pos: CharPos0,
        f: impl FnOnce(Option<BorrowedIntervalPlist<'_>>, CharPos0, CharPos0) -> R,
    ) -> R {
        self.text.with_interval_plist_run_at_char_pos(pos, f)
    }

    /// Single-descent display-stop probe at `pos` on the buffer's text-property
    /// interval tree.
    #[inline]
    pub fn display_stop_probe_at_char_pos(
        &self,
        pos: CharPos0,
    ) -> neovm_value::value::text_props::DirectDisplayStop {
        self.text.display_stop_probe_at_char_pos(pos)
    }

    /// See [`BufferText::run_end_while_property_char_pos`].
    pub fn run_end_while_property_char_pos(
        &self,
        start: CharPos0,
        limit: CharPos0,
        name: Value,
        category_sym: Value,
        resolve_category: impl FnMut(Value) -> Option<Value>,
        predicate: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        self.text.run_end_while_property_char_pos(
            start,
            limit,
            name,
            category_sym,
            resolve_category,
            predicate,
        )
    }

    /// Next char position in `(pos, cap)` where any of `keys` changes value.
    /// See [`text_props::TextPropertyTable::next_watched_property_change`].
    pub fn next_watched_property_change_at_char_pos(
        &self,
        pos: CharPos0,
        cap: CharPos0,
        keys: &[Value],
    ) -> CharPos0 {
        self.text
            .next_watched_property_change_at_char_pos(pos, cap, keys)
    }

    /// True when `name` may occur in any interval of this buffer's text.
    pub fn text_props_has_property_anywhere(&self, name: Value) -> bool {
        self.text.text_props_has_property_anywhere(name)
    }

    /// See [`buffer_text::BufferText::next_watched_property_state_change_after_emacs_byte_pos`].
    pub fn next_watched_property_state_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .next_watched_property_state_change_after_emacs_byte_pos(pos, keys)
    }

    /// See [`buffer_text::BufferText::next_watched_property_state_change_after_emacs_byte_pos_bounded`].
    pub(crate) fn next_watched_property_state_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .next_watched_property_state_change_after_emacs_byte_pos_bounded(pos, limit, keys)
    }

    /// See [`buffer_text::BufferText::previous_watched_property_state_change_before_emacs_byte_pos`].
    pub fn previous_watched_property_state_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .previous_watched_property_state_change_before_emacs_byte_pos(pos, keys)
    }

    /// See [`buffer_text::BufferText::previous_watched_property_state_change_before_emacs_byte_pos_bounded`].
    pub(crate) fn previous_watched_property_state_change_before_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        limit: EmacsBytePos,
        keys: &[Value],
    ) -> Option<EmacsBytePos> {
        self.text
            .previous_watched_property_state_change_before_emacs_byte_pos_bounded(pos, limit, keys)
    }

    /// See [`text_props::TextPropertyTable::syntax_prop_free_run_end`].
    pub fn syntax_prop_free_run_end_at_char_pos(&self, pos: CharPos0, cap: CharPos0) -> CharPos0 {
        self.text.syntax_prop_free_run_end_at_char_pos(pos, cap)
    }

    pub fn previous_syntax_prop_state_run_start_at_char_pos(&self, pos: CharPos0) -> CharPos0 {
        self.text
            .previous_syntax_prop_state_run_start_at_char_pos(pos)
    }

    /// See [`crate::buffer::buffer_text::BufferText::syntax_content_key`].
    #[doc(hidden)]
    pub fn syntax_content_key(&self) -> (u64, u64) {
        self.text.syntax_content_key()
    }

    /// The identity of this buffer text's syntax parse cache (stage-3 C7).
    #[inline]
    #[doc(hidden)]
    pub fn syntax_cache_id(&self) -> super::syntax_cache::SyntaxCacheId {
        self.text.syntax_cache_id()
    }

    /// What changed since the syntax parse cache last consumed the notes.
    #[inline]
    #[doc(hidden)]
    pub fn take_syntax_invalidation(&self) -> super::syntax_cache::Invalidation {
        self.text.take_syntax_invalidation()
    }

    /// See [`buffer_text::BufferText::with_syntax_parse_body`].
    #[doc(hidden)]
    pub fn with_syntax_parse_body<R>(
        &self,
        f: impl FnOnce(&mut Option<Box<dyn std::any::Any>>, super::syntax_cache::Invalidation) -> R,
    ) -> R {
        self.text.with_syntax_parse_body(f)
    }

    /// See [`buffer_text::BufferText::with_syntax_parse_body_ref`].
    #[doc(hidden)]
    pub fn with_syntax_parse_body_ref<R>(
        &self,
        f: impl FnOnce(Option<&dyn std::any::Any>) -> R,
    ) -> R {
        self.text.with_syntax_parse_body_ref(f)
    }

    /// See [`crate::buffer::buffer_text::SyntaxSafePositions`].
    #[doc(hidden)]
    pub fn take_syntax_safe_positions(&self) -> crate::buffer::buffer_text::SyntaxSafePositions {
        self.text.take_syntax_safe_positions()
    }

    #[doc(hidden)]
    pub fn put_syntax_safe_positions(
        &self,
        index: crate::buffer::buffer_text::SyntaxSafePositions,
    ) {
        self.text.put_syntax_safe_positions(index)
    }

    fn syntax_run_memo_eligible(
        &self,
        resolver: &crate::emacs_core::textprop::CharPropertyResolver<'_>,
    ) -> bool {
        let category = Value::from_sym_id(crate::emacs_core::textprop::category_sym_id());
        resolver.supports_presence_coalescing()
            && self.text_props_property_name_presence(category)
                == crate::buffer::text_props::PropertyNamePresence::DefinitelyAbsent
    }

    /// Admit a synchronous syntax scan whose property resolver uses no Lisp
    /// category, alias, or default fallback.
    ///
    /// The admission must cover every position a refill can read, not just
    /// the query range: `syntax_run_cap` coalesces up to the lookahead past
    /// `range.end()`. Minting the proof over that wider scope is what makes
    /// skipping the per-run exposure checks sound without shortening runs.
    #[doc(hidden)]
    pub fn direct_syntax_scan<'a>(
        &'a self,
        resolver: &'a CharPropertyResolver<'a>,
        range: CharRange,
    ) -> Option<DirectSyntaxScan<'a>> {
        if !resolver.supports_presence_coalescing() {
            return None;
        }
        let scope = CharRange::new(range.start(), self.syntax_run_cap(range.end()));
        Some(DirectSyntaxScan {
            buffer: self,
            resolver: *resolver,
            range,
            plists: self.text.syntax_scan_plists(scope)?,
        })
    }

    fn syntax_run_cap(&self, char_pos: CharPos0) -> CharPos0 {
        const COALESCE_LOOKAHEAD_CHARS: usize = 4096;
        let total = self.accessible_char_region().end();
        CharPos0::new(
            char_pos
                .get()
                .saturating_add(COALESCE_LOOKAHEAD_CHARS)
                .min(total.get()),
        )
    }

    fn coalesced_syntax_run_end(
        &self,
        char_pos: CharPos0,
        resolver: &CharPropertyResolver<'_>,
        memo_key: Option<SyntaxRunMemoKey>,
        private: Option<SyntaxPrivatePlists<'_>>,
    ) -> SyntaxPropertyRunEnd {
        let run = if resolver.supports_presence_coalescing() {
            self.text.syntax_prop_run_end_at_char_pos(
                char_pos,
                self.syntax_run_cap(char_pos),
                memo_key,
                private,
            )
        } else {
            SyntaxPropertyRunEnd::Untracked(
                self.with_interval_plist_run_at_char_pos(char_pos, |_, _, end| end),
            )
        };
        if run.position() <= char_pos {
            SyntaxPropertyRunEnd::Untracked(CharPos0::new(char_pos.get() + 1))
        } else {
            run
        }
    }

    /// Resolve the `syntax-table` property run covering `byte_pos`, consulting
    /// and populating the per-buffer byte-run memo only when resolution cannot
    /// depend on unobserved Lisp structures (`category` symbol plists,
    /// `char-property-alias-alist`, or `default-text-properties`).
    pub fn resolve_syntax_byte_run(
        &self,
        byte_pos: EmacsBytePos,
        resolver: &crate::emacs_core::textprop::CharPropertyResolver<'_>,
    ) -> (usize, usize, Option<Value>) {
        let memo_key = if self.syntax_run_memo_eligible(resolver) {
            match self.text.syntax_byte_run_memo_lookup(byte_pos) {
                SyntaxRunMemoLookup::Hit(run) => return run,
                SyntaxRunMemoLookup::Miss(key) => Some(key),
            }
        } else {
            None
        };
        // Conversions and resolution run synchronously with no storage loan
        // carried from the lookup and no Lisp callbacks before the store.
        let char_pos = self.emacs_byte_pos_to_char_pos_clamped(byte_pos);
        let (value, start) =
            self.with_interval_plist_run_at_char_pos(char_pos, |plist, start, _| {
                (
                    plist.and_then(|plist| resolver.resolve_borrowed_interval_plist(plist)),
                    start,
                )
            });
        let run = self.coalesced_syntax_run_end(char_pos, resolver, memo_key, None);
        let end_byte = self
            .char_pos_to_emacs_byte_pos_clamped(run.position())
            .get();
        let start_byte = if start < char_pos {
            self.char_pos_to_emacs_byte_pos_clamped(start).get()
        } else {
            byte_pos.get()
        };
        // The start returned by the point read is in the same interval as
        // char_pos, so its spine has the same exposure status.
        if let Some(key) = memo_key
            && matches!(run, SyntaxPropertyRunEnd::Private(_))
        {
            self.text
                .syntax_byte_run_memo_store(key, start_byte as u64, end_byte as u64, value);
        }
        (start_byte, end_byte, value)
    }

    /// Resolve the `syntax-table` property run covering zero-based char `pos`,
    /// consulting and populating the per-buffer char-run memo only when
    /// resolution cannot depend on unobserved Lisp structures (`category`
    /// symbol plists, `char-property-alias-alist`, or
    /// `default-text-properties`).
    pub fn resolve_syntax_char_run(
        &self,
        pos: usize,
        resolver: &crate::emacs_core::textprop::CharPropertyResolver<'_>,
    ) -> (usize, usize, Option<Value>) {
        let memo_ok = self.syntax_run_memo_eligible(resolver);
        self.resolve_syntax_char_run_with_memo(pos, resolver, memo_ok, None)
    }

    fn resolve_syntax_char_run_with_memo(
        &self,
        pos: usize,
        resolver: &CharPropertyResolver<'_>,
        memo_ok: bool,
        private: Option<SyntaxPrivatePlists<'_>>,
    ) -> (usize, usize, Option<Value>) {
        let memo_key = if memo_ok {
            match self
                .text
                .syntax_char_run_memo_lookup(pos, private.map(|proof| proof.range().end().get()))
            {
                SyntaxRunMemoLookup::Hit(run) => return run,
                SyntaxRunMemoLookup::Miss(key) => Some(key),
            }
        } else {
            None
        };
        let char_pos = CharPos0::new(pos);
        let (value, start) =
            self.with_interval_plist_run_at_char_pos(char_pos, |plist, start, _| {
                (
                    plist.and_then(|plist| resolver.resolve_borrowed_interval_plist(plist)),
                    start,
                )
            });
        let run = self.coalesced_syntax_run_end(char_pos, resolver, memo_key, private);
        if let (Some(key), SyntaxPropertyRunEnd::Private(end)) = (memo_key, run) {
            self.text.syntax_char_run_memo_store(key, start, end, value);
        }
        (start.get(), run.position().get(), value)
    }

    fn resolve_neutral_syntax_char_run(
        &self,
        pos: usize,
        resolver: &CharPropertyResolver<'_>,
        neutral: &NeutralSyntaxRuns<'_>,
    ) -> (usize, usize, Option<Value>) {
        if let Some(run) = neutral.memo_lookup(pos) {
            return run;
        }
        let char_pos = CharPos0::new(pos);
        let (start, end, value) = match neutral.plists.run(char_pos, self.syntax_run_cap(char_pos))
        {
            SyntaxNeutralRun::PropertyFree(range) => (range.start(), range.end(), None),
            SyntaxNeutralRun::ReadPlist { plist, start, end } => (
                start,
                end,
                plist.and_then(|plist| resolver.resolve_borrowed_interval_plist(plist)),
            ),
        };
        if end <= char_pos {
            return (start.get(), pos + 1, value);
        }
        neutral.memo_store(start, end, value);
        (start.get(), end.get(), value)
    }

    /// Whether any property in `keys` is non-nil inside the bounded character
    /// `range`.  See
    /// [`TextPropertyTable::has_any_non_nil_property_in_char_range`].
    pub fn has_any_non_nil_property_in_char_range(&self, range: CharRange, keys: &[Value]) -> bool {
        self.text
            .has_any_non_nil_property_in_char_range(range, keys)
    }

    pub fn text_props_get_properties_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> HashMap<Value, Value> {
        self.text
            .text_props_get_properties_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    pub(crate) fn text_props_get_properties_ordered_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Vec<(Value, Value)> {
        self.text
            .text_props_get_properties_ordered_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    pub(crate) fn expose_text_properties_plist_at_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Value {
        self.text
            .expose_text_properties_plist_at_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    pub fn text_props_put_property_in_emacs_byte_range(
        &mut self,
        range: EmacsByteRange,
        name: Value,
        value: Value,
    ) -> bool {
        self.text.text_props_put_property_in_emacs_byte_range(
            self.clamped_emacs_byte_range(range),
            name,
            value,
        )
    }

    pub fn text_props_apply_property_plist_in_emacs_byte_range(
        &mut self,
        range: EmacsByteRange,
        properties: &[(Value, Value)],
        application: crate::buffer::text_props::PropertyPlistApplication,
    ) -> bool {
        self.text
            .text_props_apply_property_plist_in_emacs_byte_range(
                self.clamped_emacs_byte_range(range),
                properties,
                application,
            )
    }

    pub(crate) fn text_props_remove_properties_in_emacs_byte_range(
        &mut self,
        range: EmacsByteRange,
        names: &[Value],
    ) -> bool {
        self.text.text_props_remove_properties_in_emacs_byte_range(
            self.clamped_emacs_byte_range(range),
            names,
        )
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn text_props_remove_property_in_emacs_byte_range(
        &mut self,
        range: EmacsByteRange,
        name: Value,
    ) -> bool {
        self.text.text_props_remove_property_in_emacs_byte_range(
            self.clamped_emacs_byte_range(range),
            name,
        )
    }

    /// The first position in `range` whose text-property interval
    /// `differs` (see [`TextPropertyTable::first_char_pos_where`]).
    /// The caller supplies validated character bounds; no byte conversion or
    /// position-anchor cache update is needed for this immutable query.
    pub(crate) fn text_props_first_char_pos_where_in_char_range(
        &self,
        range: CharRange,
        differs: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        self.text.text_props_first_char_pos_where(range, differs)
    }

    /// The first position in `range` whose text-property interval
    /// `differs` (see [`TextPropertyTable::first_char_pos_where`]).
    pub(crate) fn text_props_first_char_pos_where_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        differs: impl FnMut(Value) -> bool,
    ) -> Option<CharPos0> {
        let range = self.clamped_emacs_byte_range(range);
        let chars = CharRange::new(
            self.text.emacs_byte_pos_to_char_pos(range.start()),
            self.text.emacs_byte_pos_to_char_pos(range.end()),
        );
        self.text.text_props_first_char_pos_where(chars, differs)
    }

    /// Char-native bounded property query for native fontification admission.
    pub(crate) fn text_props_next_single_change_after_char_pos_bounded(
        &self,
        pos: CharPos0,
        name: Value,
        limit: CharPos0,
    ) -> Option<CharPos0> {
        self.text
            .text_props_next_single_change_after_char_pos_bounded(pos, name, limit)
    }

    pub fn text_props_next_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_change_after_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    /// The next property change after `pos` strictly before the character
    /// position `bound`, or `None`.
    pub(crate) fn text_props_next_change_after_emacs_byte_pos_before(
        &self,
        pos: EmacsBytePos,
        bound: CharPos0,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_change_after_emacs_byte_pos_before(
                self.clamped_emacs_byte_pos(pos),
                bound,
            )
    }

    pub fn text_props_next_single_change_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_single_change_after_emacs_byte_pos(
                self.clamped_emacs_byte_pos(pos),
                name,
            )
    }

    /// Display-engine bounded variant; see
    /// [`BufferText::text_props_next_single_change_after_emacs_byte_pos_bounded`].
    pub fn text_props_next_single_change_after_emacs_byte_pos_bounded(
        &self,
        pos: EmacsBytePos,
        name: Value,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_single_change_after_emacs_byte_pos_bounded(
                self.clamped_emacs_byte_pos(pos),
                name,
                self.clamped_emacs_byte_pos(limit),
            )
    }

    /// Direct GNU `get_property_and_range` (`src/intervals.c:2135-2168`) for a
    /// single text property at `pos`, unclipped by narrowing (`BEGV`/`ZV`).
    pub fn text_props_single_property_unclipped_char_range(
        &self,
        pos: CharPos0,
        name: Value,
        max_len: Option<usize>,
    ) -> Option<(Value, CharPos0, CharPos0)> {
        self.text
            .text_props_single_property_unclipped_char_range(pos, name, max_len)
    }

    /// GNU `compute_stop_pos`'s automatic-composition delimiter scan
    /// (`src/xdisp.c:4380-4398`): the first space, TAB, newline, or formfeed
    /// at or after FROM and before TO.  Those ASCII bytes never occur inside
    /// a multibyte sequence, so a byte scan is exact.
    pub fn first_composition_delimiter_emacs_byte(
        &self,
        from: EmacsBytePos,
        to: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let range = self.clamped_emacs_byte_range(EmacsByteRange::new(from, to));
        if range.is_empty() {
            return None;
        }
        let mut found = None;
        // A range straddling the gap buffer's hole is delivered as two
        // chunks: [start..gap_start) then [gap_end..end).  `index` is local to
        // the current chunk, so track the logical offset across chunks instead
        // of using range.start() for both.
        let mut offset = range.start().get();
        let _ = self
            .text
            .for_each_emacs_byte_range_chunk(range, |chunk| -> Result<(), ()> {
                if let Some(index) = chunk
                    .iter()
                    .position(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\x0c'))
                {
                    found = Some(EmacsBytePos::new(offset + index));
                    return Err(());
                }
                offset += chunk.len();
                Ok(())
            });
        found
    }

    pub fn text_props_previous_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_previous_change_before_emacs_byte_pos(self.clamped_emacs_byte_pos(pos))
    }

    pub fn text_props_previous_single_change_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
        name: Value,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_previous_single_change_before_emacs_byte_pos(
                self.clamped_emacs_byte_pos(pos),
                name,
            )
    }

    /// See `TextPropertyTable::for_each_interval_from_char_pos`.
    pub fn text_props_for_each_interval_from_char_pos<F>(&self, pos: CharPos0, f: F)
    where
        F: FnMut(CharPos0, CharPos0, BorrowedIntervalPlist<'_>) -> bool,
    {
        self.text
            .text_props_for_each_interval_from_char_pos(pos.min(self.total_char_end_pos()), f)
    }

    pub fn text_props_next_interval_boundary_after_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_next_interval_boundary_after_emacs_byte_pos(
                self.clamped_emacs_byte_pos(pos),
            )
    }

    pub fn text_props_next_interval_boundary_after_char_pos(
        &self,
        pos: CharPos0,
    ) -> Option<CharPos0> {
        self.text
            .text_props_next_interval_boundary_after_char_pos(pos.min(self.total_char_end_pos()))
    }

    pub(crate) fn text_props_previous_interval_boundary_before_emacs_byte_pos(
        &self,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text
            .text_props_previous_interval_boundary_before_emacs_byte_pos(
                self.clamped_emacs_byte_pos(pos),
            )
    }

    pub fn text_props_is_empty(&self) -> bool {
        self.text.text_props_is_empty()
    }

    /// Whether persistent native caches can use table revisions for plist spines.
    pub fn text_props_plist_facts_are_current(&self) -> bool {
        self.text.text_props_plist_facts_are_current()
    }

    /// Whether property-derived facts can be reused in these character bounds.
    pub fn text_props_plist_facts_are_current_in_range(&self, range: CharRange) -> bool {
        self.text.text_props_plist_facts_are_current_in_range(range)
    }

    #[doc(hidden)]
    pub fn text_props_syntax_facts_are_current_in_range(&self, range: CharRange) -> bool {
        self.text
            .text_props_syntax_facts_are_current_in_range(range)
    }

    #[doc(hidden)]
    pub fn can_ignore_syntax_properties_with_exposed_plists(&self) -> bool {
        self.text.can_ignore_syntax_properties_with_exposed_plists()
    }

    /// GNU `buffer_intervals (buffer) != NULL`: the interval tree exists,
    /// even if every property has been removed. `current_column` dispatches
    /// on this state (`src/indent.c:365-370`).
    pub fn text_props_tree_present(&self) -> bool {
        self.text.text_props_tree_present()
    }

    pub fn is_verified_fontified_in_char_range(&self, range: CharRange) -> bool {
        self.text.is_verified_fontified_in_char_range(range)
    }

    pub fn record_verified_fontified_char_range(&self, range: CharRange) {
        self.text.record_verified_fontified_char_range(range);
    }

    pub fn text_props_snapshot(&self) -> TextPropertyTable {
        self.text.text_props_snapshot()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn text_props_exposed_name_inspections_for_test(&self) -> usize {
        self.text.text_props_exposed_name_inspections_for_test()
    }

    #[doc(hidden)]
    pub fn expose_text_props_object_interval_plist_runs(&self) -> Vec<(CharPos0, CharPos0, Value)> {
        self.text
            .expose_text_props_object_interval_plist_runs(self.total_char_len())
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn text_props_intervals_snapshot_for_test(
        &self,
    ) -> Vec<super::text_props::PropertyInterval> {
        self.text.text_props_intervals_snapshot()
    }

    /// Raw test fixture replacement: bypasses byte/property edit publication.
    /// This is outside the motion source-authority revision contract.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn replace_text_props_for_test(&mut self, props: TextPropertyTable) {
        self.text.text_props_replace(props);
    }

    pub(crate) fn text_props_slice_emacs_byte_range(
        &self,
        range: EmacsByteRange,
    ) -> TextPropertyTable {
        let clamped = self.clamped_emacs_byte_range(range);
        self.text.text_props_slice_emacs_byte_range(clamped)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_lisp_string_with_text_props(
        &mut self,
        text: &neovm_value::heap_types::LispString,
        text_props: TextPropertyTable,
    ) {
        self.replace_lisp_string_with_text_props_storage(text, text_props);
    }

    #[cfg(not(any(test, feature = "test-support")))]
    pub(in crate::buffer) fn replace_lisp_string_with_text_props(
        &mut self,
        text: &neovm_value::heap_types::LispString,
        text_props: TextPropertyTable,
    ) {
        self.replace_lisp_string_with_text_props_storage(text, text_props);
    }

    fn replace_lisp_string_with_text_props_storage(
        &mut self,
        text: &neovm_value::heap_types::LispString,
        text_props: TextPropertyTable,
    ) {
        self.text.replace_lisp_string(text, text_props);
    }

    pub fn remap_text_marker_anchors<F>(&mut self, f: F)
    where
        F: FnMut(TextPositionAnchor) -> TextPositionAnchor,
    {
        self.text.remap_marker_anchors(f);
    }

    /// Walk the intrusive marker chain head→tail, passing each node's raw
    /// `MarkerObj` pointer together with its payload. Used by pdump to assign
    /// dump-local marker ids in chain order and serialize the chain entries.
    #[doc(hidden)]
    pub fn walk_marker_chain_for_dump<
        F: FnMut(*mut neovm_value::tagged::header::MarkerObj, &neovm_value::heap_types::LispMarker),
    >(
        &self,
        mut f: F,
    ) {
        self.text.chain_walk_nodes(|ptr| {
            // SAFETY: `chain_walk_nodes` yields live chain-owned MarkerObjs;
            // the payload reference is valid for the duration of the call.
            f(ptr, unsafe { &(*ptr).data });
        });
    }

    pub(crate) fn text_props_range_has_any_property_named_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        names: &[Value],
    ) -> bool {
        self.text
            .text_props_range_has_any_property_named_in_emacs_byte_range(
                self.clamped_emacs_byte_range(range),
                names,
            )
    }

    pub(crate) fn text_props_range_has_all_properties_in_emacs_byte_range(
        &self,
        range: EmacsByteRange,
        properties: &[(Value, Value)],
    ) -> bool {
        self.text
            .text_props_range_has_all_properties_in_emacs_byte_range(
                self.clamped_emacs_byte_range(range),
                properties,
            )
    }

    pub(crate) fn text_props_try_for_each_interval_in_emacs_byte_range<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(CharRange, &[(Value, Value)]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.text
            .text_props_try_for_each_interval_in_emacs_byte_range(
                self.clamped_emacs_byte_range(range),
                f,
            )
    }

    /// Borrowed plist twin: no per-interval pair-slice materialization.
    pub(crate) fn text_props_try_for_each_interval_plist_in_emacs_byte_range<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(CharRange, BorrowedIntervalPlist<'_>) -> Result<(), E>,
    ) -> Result<(), E> {
        self.text
            .text_props_try_for_each_interval_plist_in_emacs_byte_range(
                self.clamped_emacs_byte_range(range),
                f,
            )
    }

    pub fn try_for_each_emacs_byte_range_chunk<E>(
        &self,
        range: EmacsByteRange,
        f: impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        self.text
            .for_each_emacs_byte_range_chunk(self.clamped_emacs_byte_range(range), f)
    }

    #[doc(hidden)]
    pub fn has_contiguous_emacs_byte_range(&self, range: EmacsByteRange) -> bool {
        self.text
            .has_contiguous_emacs_byte_range(self.clamped_emacs_byte_range(range))
    }

    /// See [`BufferText::try_make_emacs_byte_range_contiguous`].
    #[doc(hidden)]
    pub fn try_make_emacs_byte_range_contiguous(&self, range: EmacsByteRange) -> bool {
        self.text
            .try_make_emacs_byte_range_contiguous(self.clamped_emacs_byte_range(range))
    }

    #[doc(hidden)]
    pub fn with_contiguous_emacs_byte_range<R>(
        &self,
        range: EmacsByteRange,
        f: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        self.text
            .with_contiguous_emacs_byte_range(self.clamped_emacs_byte_range(range), f)
    }

    /// First `\n` in logical emacs-byte range `[from, limit)`, scanned in
    /// place.  See [`BufferText::next_newline_emacs_byte`].
    pub(crate) fn next_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text.next_newline_emacs_byte(from, limit)
    }

    /// Position past the `n`th `\n` in `[from, limit)`, and how many were
    /// crossed, in one traversal.  See [`BufferText::nth_newline_emacs_byte`].
    #[doc(hidden)]
    pub fn nth_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        n: usize,
    ) -> (EmacsBytePos, usize) {
        self.text.nth_newline_emacs_byte(from, limit, n)
    }

    /// Whether this buffer's text holds a line index now (tests).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn has_line_index_for_test(&self) -> bool {
        self.text.has_line_index_for_test()
    }

    /// `forward-line -N`'s motion from the text line index, or `None` to
    /// walk back line by line.  See [`BufferText::lines_backward_emacs_byte`].
    #[doc(hidden)]
    pub fn lines_backward_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
        n: usize,
    ) -> Option<(EmacsBytePos, usize)> {
        self.text.lines_backward_emacs_byte(from, floor, n)
    }

    /// `\n`s in RANGE from the text line index, or `None` when the index
    /// does not serve this count and the caller scans.  See
    /// [`BufferText::indexed_newline_count`]. BUILD says whether a missing
    /// index may be built for this query.
    pub fn indexed_newline_count(
        &self,
        range: EmacsByteRange,
        build: LineIndexBuild,
    ) -> Option<usize> {
        self.text
            .indexed_newline_count(range.start(), range.end(), build)
    }

    /// Last `\n` in logical emacs-byte range `[floor, from)`, scanned in
    /// place.  See [`BufferText::prev_newline_emacs_byte`].
    #[doc(hidden)]
    pub fn prev_newline_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        self.text.prev_newline_emacs_byte(from, floor)
    }

    /// Byte position of the last line terminator strictly before `from` at or
    /// after `floor`, honoring `line_end`.
    pub(crate) fn prev_line_end_emacs_byte(
        &self,
        from: EmacsBytePos,
        floor: EmacsBytePos,
        line_end: crate::buffer::buffer_text::LineEnd,
    ) -> Option<EmacsBytePos> {
        self.text.prev_line_end_emacs_byte(from, floor, line_end)
    }

    /// What ends a line when this buffer's lines are counted: GNU
    /// `display_count_lines` also stops at `\r` while `selective-display` is
    /// non-nil and not an integer.
    pub(crate) fn line_end_for_counting(&self) -> crate::buffer::buffer_text::LineEnd {
        let selective_display = self.slots[BUFFER_SLOT_SELECTIVE_DISPLAY.index()];
        if !selective_display.is_nil() && !selective_display.is_fixnum() {
            crate::buffer::buffer_text::LineEnd::NewlineOrCarriageReturn
        } else {
            crate::buffer::buffer_text::LineEnd::Newline
        }
    }

    /// Number of line ends in logical emacs-byte range `[from, limit)`.
    /// See [`BufferText::count_line_ends_emacs_byte`].
    pub(crate) fn count_line_ends_emacs_byte(
        &self,
        from: EmacsBytePos,
        limit: EmacsBytePos,
        line_end: crate::buffer::buffer_text::LineEnd,
    ) -> usize {
        self.text.count_line_ends_emacs_byte(from, limit, line_end)
    }

    /// Number of `\n` in logical emacs-byte range `[from, limit)`.
    /// See [`BufferText::count_newlines_emacs_byte`].
    #[doc(hidden)]
    pub fn count_newlines_emacs_byte(&self, from: EmacsBytePos, limit: EmacsBytePos) -> usize {
        self.text.count_newlines_emacs_byte(from, limit)
    }

    /// Return a raw Emacs-byte copy of the range `[start, end)`.
    pub fn buffer_substring_bytes_range(&self, range: EmacsByteRange) -> Vec<u8> {
        let mut out = Vec::new();
        self.copy_emacs_byte_range_to(range, &mut out);
        out
    }

    /// Return the range `[start, end)` as a Lisp string preserving the
    /// buffer's multibyte/unibyte semantics.
    pub fn buffer_substring_lisp_string_range(
        &self,
        range: EmacsByteRange,
    ) -> neovm_value::heap_types::LispString {
        let string = self.buffer_substring_lisp_string_no_properties_range(range);
        let props = self
            .text
            .text_props_slice_emacs_byte_range(self.clamped_emacs_byte_range(range));
        if props.is_empty() {
            string
        } else {
            string.with_text_properties(props)
        }
    }

    /// Return the range `[start, end)` as a Lisp string without copying the
    /// buffer's text properties, preserving its multibyte/unibyte semantics.
    pub fn buffer_substring_lisp_string_no_properties_range(
        &self,
        range: EmacsByteRange,
    ) -> neovm_value::heap_types::LispString {
        let bytes = self.buffer_substring_bytes_range(range);
        if self.get_multibyte() {
            #[cfg(test)]
            BUFFER_SLICE_RECOUNT_BYTES.fetch_add(bytes.len(), std::sync::atomic::Ordering::Relaxed);
            neovm_value::heap_types::LispString::from_emacs_bytes(bytes)
        } else {
            neovm_value::heap_types::LispString::from_unibyte(bytes)
        }
    }

    /// Return the range `[start, end)` as a Lisp value string.
    pub fn buffer_substring_value_range(&self, range: EmacsByteRange) -> Value {
        Value::heap_string(self.buffer_substring_lisp_string_range(range))
    }

    /// Return a `String` copy of the Emacs-byte range `[start, end)`.
    pub fn buffer_substring_range(&self, range: EmacsByteRange) -> String {
        let bytes = self.buffer_substring_bytes_range(range);
        neovm_value::emacs_char::emacs_bytes_to_lossy_string(&bytes, self.get_multibyte())
    }

    /// Return the entire accessible portion of the buffer as a `String`.
    pub fn buffer_string(&self) -> String {
        self.buffer_substring_range(self.accessible_emacs_byte_range())
    }

    /// Character at Emacs byte position `pos`, or `None` if out of range.
    ///
    /// `None` means the end of the text and nothing else. A raw byte is a
    /// character of the buffer like any other, but no `char`, so the result
    /// is an [`EmacsChar`] and each caller says what a raw byte means to it.
    pub fn char_after_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsChar> {
        if pos >= self.total_emacs_byte_end_pos() {
            return None;
        }
        if !self.get_multibyte() {
            let byte = self.text.byte_at_emacs_byte_pos(pos);
            return EmacsChar::from_code(u32::from(byte));
        }
        self.text
            .char_code_at_emacs_byte_pos(pos)
            .and_then(EmacsChar::from_code)
    }

    /// Whether the character at `pos` is a newline.
    pub fn is_at_newline(&self, pos: EmacsBytePos) -> bool {
        self.char_after_emacs_byte_pos(pos)
            .is_some_and(|ch| ch == '\n')
    }

    /// Whether the character that ends at `pos` is a newline.
    pub fn is_after_newline(&self, pos: EmacsBytePos) -> bool {
        self.char_before_emacs_byte_pos(pos)
            .is_some_and(|ch| ch == '\n')
    }

    /// Single-borrow Emacs character code at point within `[BEGV, ZV)`, or `None`.
    #[inline]
    pub fn char_code_after_point(&self) -> Option<u32> {
        let point = self.point.emacs_byte_pos();
        if point < self.accessible_start.emacs_byte_pos()
            || point >= self.accessible_end.emacs_byte_pos()
        {
            return None;
        }
        if !self.get_multibyte() {
            return Some(u32::from(self.text.byte_at_emacs_byte_pos(point)));
        }
        self.text.char_code_at_emacs_byte_pos(point)
    }

    /// Single-borrow Emacs character code immediately before point within
    /// `(BEGV, ZV]`, or `None`.
    #[inline]
    pub fn char_code_before_point(&self) -> Option<u32> {
        let point = self.point.emacs_byte_pos();
        if point <= self.accessible_start.emacs_byte_pos()
            || point > self.accessible_end.emacs_byte_pos()
        {
            return None;
        }
        self.text
            .char_code_before_emacs_byte_pos(point, self.get_multibyte())
    }

    /// Emacs character code at 1-based Lisp character position `lisp_pos`
    /// within `[BEGV, ZV)`, or `None` if out of the accessible range.
    #[inline]
    pub fn char_code_after_lisp_char_pos(&self, lisp_pos: LispCharPos1) -> Option<u32> {
        let raw = lisp_pos.as_i64();
        if raw <= 0 {
            return None;
        }
        let Ok(char0) = usize::try_from(raw - 1) else {
            return None;
        };
        if char0 < self.accessible_start.char_pos().get()
            || char0 >= self.accessible_end.char_pos().get()
        {
            return None;
        }
        self.text
            .char_code_at_char_pos(CharPos0::new(char0), self.get_multibyte())
    }

    /// Read at a marker byte coordinate originating in another buffer.
    ///
    /// GNU editfns.c:1052-1072 reuses that byte coordinate in the current
    /// buffer. At a continuation byte it violates character.h:382's decoder
    /// precondition, so GNU provides no stable result there. Keep the normal
    /// character-boundary API strict and use bounded safe decoding for this
    /// input. This pure read retains no borrowed storage across callbacks.
    pub(crate) fn char_code_after_foreign_marker_byte_pos(&self, pos: EmacsBytePos) -> Option<u32> {
        let end = self.total_emacs_byte_end_pos();
        if pos >= end {
            return None;
        }
        let lead = self.text.byte_at_emacs_byte_pos(pos);
        if !self.get_multibyte() || (lead & 0xC0) != 0x80 {
            return self.char_after_emacs_byte_pos(pos).map(EmacsChar::code);
        }
        self.decode_foreign_marker_bytes(pos, end)
    }

    #[cold]
    #[inline(never)]
    fn decode_foreign_marker_bytes(&self, pos: EmacsBytePos, end: EmacsBytePos) -> Option<u32> {
        let available = end.saturating_offset_from(pos).get();
        let mut bytes = [0; neovm_value::emacs_char::MAX_MULTIBYTE_LENGTH];
        let length = available.min(bytes.len());
        for (offset, byte) in bytes[..length].iter_mut().enumerate() {
            *byte = self
                .text
                .byte_at_emacs_byte_pos(pos.add_len(EmacsByteLen::new(offset)));
        }
        Some(
            neovm_value::emacs_char::string_char(&bytes[..length])
                .0
                .code(),
        )
    }

    /// Character immediately before Emacs byte position `pos`, or `None` at
    /// the start of the text. See [`Self::char_after_emacs_byte_pos`].
    pub fn char_before_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsChar> {
        let prior_byte = self.prior_char_start_emacs_byte_pos(pos)?;
        self.text
            .char_code_at_emacs_byte_pos(prior_byte)
            .and_then(EmacsChar::from_code)
    }

    /// Byte position where the character ending at `pos` starts: step back
    /// over continuation bytes, at most 4 (the 5-byte internal encoding's
    /// worst case). The internal encoding is self-synchronizing like UTF-8,
    /// the same invariant the syntax scanner's backward step relies on —
    /// the previous implementation did a byte->char AND a char->byte
    /// conversion (two anchored scans) per backward peek, and regexp
    /// word-boundary checks peek backward per candidate position.
    fn prior_char_start_emacs_byte_pos(&self, pos: EmacsBytePos) -> Option<EmacsBytePos> {
        if pos == EmacsBytePos::ZERO || pos > self.total_emacs_byte_end_pos() {
            return None;
        }
        let mut prior = pos.get() - 1;
        if self.get_multibyte() {
            let mut steps = 0;
            while prior > 0
                && steps < 4
                && self
                    .emacs_byte_at_pos(EmacsBytePos::new(prior))
                    .is_some_and(|b| (b & 0xC0) == 0x80)
            {
                prior -= 1;
                steps += 1;
            }
        }
        Some(EmacsBytePos::new(prior))
    }

    /// Emacs-byte width of the character starting at `pos`.
    pub fn char_after_emacs_byte_len(&self, pos: EmacsBytePos) -> Option<EmacsByteLen> {
        let end = self.total_emacs_byte_end_pos();
        if pos >= end {
            return None;
        }
        // GNU `BYTES_BY_CHAR_HEAD`: at a character boundary the lead byte
        // alone gives the width — no byte->char->byte round trip (two
        // anchored scans per call, which dominated skip-chars-forward and
        // scan_for_column on multibyte buffers). A continuation byte means
        // the caller handed a mid-character position; keep the exact old
        // answer (distance to the next character start) for that case.
        if self.get_multibyte()
            && let Some(lead) = self.text.emacs_byte_at_pos(pos)
            && !(0x80..=0xBF).contains(&lead)
        {
            let len = neovm_value::emacs_char::bytes_by_char_head(lead);
            let remaining = end.get().saturating_sub(pos.get());
            return Some(EmacsByteLen::new(len.min(remaining).max(1)));
        }
        if !self.get_multibyte() {
            return Some(EmacsByteLen::new(1));
        }
        let char_idx = self.text.emacs_byte_pos_to_char_pos(pos);
        let next_byte = self
            .text
            .char_pos_to_emacs_byte_pos(char_idx.add_len(CharLen::new(1)));
        Some(next_byte.saturating_offset_from(pos))
    }

    /// Emacs-byte width of the character ending at `pos`.
    pub fn char_before_emacs_byte_len(&self, pos: EmacsBytePos) -> Option<EmacsByteLen> {
        let prior_byte = self.prior_char_start_emacs_byte_pos(pos)?;
        Some(pos.saturating_offset_from(prior_byte))
    }

    // -- Narrowing -----------------------------------------------------------

    /// Restrict the accessible portion to the Emacs-byte range.
    pub fn narrow_to_emacs_byte_range(&mut self, range: EmacsByteRange) {
        let total = self.total_emacs_byte_end_pos();
        let start_byte = range.start().min(total);
        let end_byte = range.end().clamp(start_byte, total);
        let start = self.text_anchor_for_emacs_byte_pos(start_byte);
        let end = self.text_anchor_for_emacs_byte_pos(end_byte);
        self.note_mode_line_restriction_change(start, end);
        self.set_accessible_region_anchors_unchecked(start, end);
        // Clamp point into the new accessible region.
        self.goto_emacs_byte_pos(self.point_emacs_byte_pos());
        crate::emacs_core::indent::invalidate_current_column();
    }

    #[cfg(feature = "test-support")]
    /// Set the accessible byte range and point as one coherent buffer state.
    ///
    /// This mirrors GNU's invariant that `PT`/`PT_BYTE`, `BEGV`/`BEGV_BYTE`
    /// and `ZV`/`ZV_BYTE` are paired coordinates.  Callers provide byte
    /// positions; the active text backend recomputes the matching character
    /// positions.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_accessible_region_and_point_from_emacs_bytes(
        &mut self,
        range: EmacsByteRange,
        point: EmacsBytePos,
    ) {
        self.narrow_to_emacs_byte_range(range);
        self.goto_emacs_byte_pos(point);
    }

    /// Remove narrowing — make the entire buffer accessible again.
    pub fn widen(&mut self) {
        self.narrow_to_emacs_byte_range(self.full_emacs_byte_range());
    }

    pub fn accessible_region_snapshot(&self) -> AccessibleBufferRegionSnapshot {
        AccessibleBufferRegionSnapshot {
            start_char: self.point_min_char_pos(),
            start_emacs_byte: self.point_min_emacs_byte_pos(),
            end_char: self.point_max_char_pos(),
            end_emacs_byte: self.point_max_emacs_byte_pos(),
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn restore_accessible_region(&mut self, snapshot: AccessibleBufferRegionSnapshot) {
        self.note_mode_line_restriction_change(snapshot.start_anchor(), snapshot.end_anchor());
        self.set_accessible_region_anchors_unchecked(
            snapshot.start_anchor(),
            snapshot.end_anchor(),
        );
        self.goto_emacs_byte_pos(self.point_emacs_byte_pos());
        crate::emacs_core::indent::invalidate_current_column();
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn restore_accessible_region_with_current_full_end(
        &mut self,
        snapshot: AccessibleBufferRegionSnapshot,
    ) {
        self.note_mode_line_restriction_change(
            snapshot.start_anchor(),
            self.text_anchor_for_emacs_byte_pos(self.total_emacs_byte_end_pos()),
        );
        self.set_accessible_region_anchors_unchecked(
            snapshot.start_anchor(),
            self.text_anchor_for_emacs_byte_pos(self.total_emacs_byte_end_pos()),
        );
        self.goto_emacs_byte_pos(self.point_emacs_byte_pos());
        crate::emacs_core::indent::invalidate_current_column();
    }

    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` from `TaggedHeap::alloc_marker`,
    /// not currently on a chain, and not collected during this call.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn register_marker_at_emacs_byte_pos(
        &mut self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        pos: EmacsBytePos,
        insertion_type: InsertionType,
    ) {
        let position = self.marker_anchor_for_emacs_byte_pos(pos);
        // SAFETY: same pointer and rooting contract as this function.
        unsafe { self.register_marker_at_anchor(marker_ptr, position, insertion_type) };
    }

    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` from `TaggedHeap::alloc_marker`,
    /// not currently on a chain, and not collected during this call.
    pub(crate) unsafe fn register_marker_at_anchor(
        &mut self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        position: TextPositionAnchor,
        insertion_type: InsertionType,
    ) {
        let position = self.canonical_marker_anchor(position);
        // SAFETY: in-crate marker registration paths pass a live `MarkerObj`
        // allocated by `TaggedHeap::alloc_marker`; a marker reaching this
        // wrapper has been `chain_unlink`ed from any previous buffer and the
        // chain precondition is asserted by `chain_splice_at_head`.
        unsafe {
            self.text
                .register_marker(marker_ptr, self.id, position, insertion_type);
        }
    }

    fn marker_anchor_for_emacs_byte_pos(&self, pos: EmacsBytePos) -> TextPositionAnchor {
        self.text_anchor_for_emacs_byte_pos(pos)
    }

    fn text_anchor_for_emacs_byte_pos(&self, pos: EmacsBytePos) -> TextPositionAnchor {
        let total_byte_end = self.total_emacs_byte_end_pos();
        let clamped = pos.min(total_byte_end);
        let char_pos = if clamped == total_byte_end {
            self.total_char_end_pos()
        } else {
            self.text.emacs_byte_pos_to_char_pos(clamped)
        };
        TextPositionAnchor::new(char_pos, clamped)
    }

    fn accessible_anchor_for_emacs_byte_pos(&self, pos: EmacsBytePos) -> TextPositionAnchor {
        let clamped = pos.clamp(
            self.point_min_emacs_byte_pos(),
            self.point_max_emacs_byte_pos(),
        );
        if clamped == self.point_min_emacs_byte_pos() {
            self.point_min_anchor()
        } else if clamped == self.point_max_emacs_byte_pos() {
            self.point_max_anchor()
        } else {
            self.text_anchor_for_emacs_byte_pos(clamped)
        }
    }

    pub(in crate::buffer) fn set_point_anchor_unchecked(&mut self, anchor: TextPositionAnchor) {
        self.point = anchor;
    }

    fn note_mode_line_restriction_change(
        &self,
        start: TextPositionAnchor,
        end: TextPositionAnchor,
    ) {
        if start.emacs_byte_pos() != self.point_min_emacs_byte_pos()
            || end.emacs_byte_pos() != self.point_max_emacs_byte_pos()
        {
            self.text.note_mode_line_clipped(self.id);
        }
    }

    /// GNU's durable restriction-change flag, cleared only on accepted redisplay.
    #[doc(hidden)]
    pub fn mode_line_clip_changed(&self) -> bool {
        self.text.mode_line_clipped(self.id)
    }

    /// Acknowledge the restriction-change witness, as an accepted redisplay
    /// does. A redisplay-internal restriction that is restored before the pass
    /// ends was never a user restriction change, so it must not leave the
    /// frame marked for a mode-line/whole-frame redisplay.
    #[doc(hidden)]
    pub fn acknowledge_mode_line_clip(&self) {
        self.text.acknowledge_mode_line_clip(self.id);
    }

    pub(in crate::buffer) fn set_accessible_region_anchors_unchecked(
        &mut self,
        start: TextPositionAnchor,
        end: TextPositionAnchor,
    ) {
        self.accessible_start = start;
        self.accessible_end = end;
    }

    fn canonical_marker_anchor(&self, position: TextPositionAnchor) -> TextPositionAnchor {
        self.marker_anchor_for_emacs_byte_pos(position.emacs_byte_pos())
    }

    pub(crate) fn remove_marker_entry(&mut self, marker: MarkerRef) {
        let _ = self.text.remove_marker_ptr(marker.as_ptr());
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_chain_anchor_lookup(
        &self,
        marker: MarkerRef,
    ) -> Option<(TextPositionAnchor, InsertionType)> {
        // SAFETY: `MarkerRef`'s constructor contract is that the owner roots
        // the marker for as long as this reference is read.
        unsafe { self.text.marker_chain_anchor_of(marker.as_ptr()) }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_chain_len(&self) -> usize {
        self.text.chain_walk_collect().len()
    }

    /// The chain's marker identities, head to tail.
    ///
    /// Chain ORDER is how "did this operation re-chain the marker?" becomes
    /// observable: a re-splice always lands at the head. Marker identity is
    /// the `MarkerObj` pointer, so tests compare these instead of ids.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_chain_ptrs(&self) -> Vec<*mut neovm_value::tagged::header::MarkerObj> {
        self.text.chain_walk_collect()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn marker_chain_contains_raw_for_test(
        &self,
        targets: [*mut neovm_value::tagged::header::MarkerObj; 3],
    ) -> [bool; 3] {
        let head_slot = unsafe { self.text.markers_head_slot_raw() };
        let mut contains = [false; 3];
        let mut curr = unsafe { *head_slot };
        let mut guard = 0usize;
        while !curr.is_null() && guard < 4096 {
            for (index, target) in targets.iter().enumerate() {
                if curr == *target {
                    contains[index] = true;
                }
            }
            curr = unsafe { (*curr).data.next_marker_ptr() };
            guard += 1;
        }
        contains
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_value(&self, marker: MarkerRef) -> Option<Value> {
        if marker.is_null() || !self.text.has_marker_ptr(marker.as_ptr()) {
            return None;
        }
        marker.as_value()
    }

    pub(crate) fn unlink_marker_ptr(&self, ptr: *mut neovm_value::tagged::header::MarkerObj) {
        self.text.chain_unlink(ptr);
    }

    pub fn move_marker_ref_to_anchor(&self, marker: MarkerRef, position: TextPositionAnchor) {
        // SAFETY: `marker` was constructed under `MarkerRef`'s rooting contract.
        unsafe {
            self.text
                .move_marker_ptr_to_anchor(marker.as_ptr(), position)
        };
    }

    /// Move a live Lisp marker `Value` attached to this buffer to `position`,
    /// keeping the buffer's marker position index synchronized.
    pub fn move_marker_value_to_anchor(&self, marker: Value, position: TextPositionAnchor) -> bool {
        if !marker.is_marker() {
            return false;
        }
        let Some(ptr) = marker.as_veclike_ptr() else {
            return false;
        };
        let marker_ptr = ptr
            .cast_mut()
            .cast::<neovm_value::tagged::header::MarkerObj>();
        // SAFETY: `marker` is a live GC marker Value; verify it belongs to
        // this buffer's chain before mutating its position.
        let belongs_here = unsafe {
            let data = &(*marker_ptr).data;
            data.buffer_id() == Some(self.id) && data.chained()
        };
        if !belongs_here {
            return false;
        }
        // SAFETY: verified live and chained on this buffer.
        unsafe { self.text.move_marker_ptr_to_anchor(marker_ptr, position) };
        true
    }

    /// Move a marker that is ALREADY on this buffer's chain to `pos`, GNU
    /// `attach_marker's same-buffer arm (src/marker.c).
    ///
    /// The anchor is canonicalised exactly as `register_marker_at_anchor`
    /// does, so the in-place and the re-chaining path cannot disagree about
    /// where a given byte position lands.
    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` already on this buffer's chain.
    /// The caller roots it for the duration of the write.
    pub(crate) unsafe fn move_marker_ptr_to_emacs_byte_pos(
        &self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        pos: EmacsBytePos,
    ) {
        let position = self.marker_anchor_for_emacs_byte_pos(pos);
        // SAFETY: the caller upholds this function's contract.
        unsafe { self.text.move_marker_ptr_to_anchor(marker_ptr, position) };
    }

    // -- Mark ----------------------------------------------------------------
    // GNU: the mark IS a Lisp_Marker (BVAR(buf, mark)).  There are no
    // separate position fields.  The marker tracks its own position
    // through the buffer's marker chain and auto-adjusts on edits.

    /// Set the mark to Emacs-byte position `pos`, creating the marker if needed.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_mark_emacs_byte_pos(&mut self, pos: EmacsBytePos) {
        let position = self.marker_anchor_for_emacs_byte_pos(pos);
        if self.mark_marker.is_null() {
            // Create the marker eagerly and register in the chain so it
            // auto-adjusts on edits.
            let marker = neovm_value::value::Value::make_marker(positioned_marker_data(
                self.id,
                position,
                super::InsertionType::Before,
            ));
            let ptr = marker
                .as_veclike_ptr()
                .expect("freshly allocated marker should have veclike ptr")
                as *mut neovm_value::tagged::header::MarkerObj;
            // SAFETY: `ptr` is the marker just allocated above through
            // `Value::make_marker(positioned_marker_data(..))`
            // (`TaggedHeap::alloc_marker`); it is live and not on any chain.
            unsafe {
                self.text
                    .register_marker(ptr, self.id, position, super::InsertionType::Before);
            }
            // SAFETY: `ptr` is the marker just registered on this buffer.
            self.mark_marker = unsafe { MarkerRef::new(ptr) };
            return;
        }
        let ptr = self.mark_marker.as_ptr();
        if self.mark_marker.buffer_id() == Some(self.id) && self.mark_marker.is_chained() {
            // Update existing marker position via the chain.
            unsafe {
                set_marker_data_anchor(&mut (*ptr).data, position);
            }
            return;
        }
        // GNU `set_marker_both (BVAR (buf, mark), buf, ...)`: the buffer's
        // mark is a real marker from birth (`Fmake_marker` in
        // `reset_buffer`), so setting the mark attaches that detached object
        // instead of replacing it. The manager unlinks a mark marker that
        // currently sits on another buffer's chain.
        // SAFETY: `ptr` is `self.mark_marker`'s live `MarkerObj` (the buffer's
        // GNU `BVAR (buf, mark)` marker); the branch above establishes that it
        // is detached from this buffer's chain, and the manager unlinks a mark
        // marker that sits on another buffer's chain before re-binding.
        unsafe {
            self.text
                .register_marker(ptr, self.id, position, self.mark_marker.insertion_type());
        }
    }

    /// Return the mark as an Emacs byte position, None if mark inactive.
    pub fn mark_emacs_byte_pos(&self) -> Option<EmacsBytePos> {
        // GNU `marker_position` reports nil for a detached marker: a mark
        // marker that `set-marker` moved out of this buffer (or detached)
        // does not name a position here.
        if self.mark_marker.buffer_id() != Some(self.id) {
            return None;
        }
        self.mark_marker
            .anchor()
            .map(TextPositionAnchor::emacs_byte_pos)
    }

    /// Return the mark character position, None if mark inactive.
    pub fn mark_char_pos(&self) -> Option<CharPos0> {
        if self.mark_marker.buffer_id() != Some(self.id) {
            return None;
        }
        self.mark_marker.anchor().map(TextPositionAnchor::char_pos)
    }

    /// GNU `buffer_visited_file_modtime (current_buffer)`
    /// (`src/fileio.c:6156-6175`): THIS buffer's recorded visited-file
    /// modification time, which is what `visited-file-modtime` returns.
    ///
    /// An indirect buffer's own modtime is the unknown sentinel
    /// `reset_buffer` left there -- it visits no file -- so this is NOT the
    /// value the first-change undo entry records; see
    /// [`Self::first_change_modtime`].
    pub fn visited_file_modtime(&self) -> VisitedFileModtime {
        self.modtime.own()
    }

    /// The Lisp value `visited-file-modtime` returns for this buffer.
    pub fn visited_file_modtime_value(
        &self,
        output: neovm_value::time_core::LispTimeOutput,
    ) -> Value {
        self.visited_file_modtime().to_lisp_value(output)
    }

    /// Record a visited-file modtime for THIS buffer. GNU's
    /// `Fset_visited_file_modtime`, `insert-file-contents` and `write-region`
    /// all write `current_buffer->modtime`, never a base buffer's.
    pub fn set_visited_file_modtime(&mut self, modtime: VisitedFileModtime) {
        self.modtime.set_own(modtime);
    }

    /// GNU `record_first_change` (`src/undo.c:209-223`): the modtime the
    /// `(t . TIME)` undo entry records -- the BASE buffer's when this is an
    /// indirect buffer, because the entry names the save that the shared TEXT
    /// would be returned to and only the base visits the file.
    ///
    /// The returned [`FirstChangeModtime`] is the only thing the undo recorder
    /// accepts, and this is its only source, so no call site can record the
    /// current buffer's own modtime instead.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) fn first_change_modtime(&self) -> FirstChangeModtime {
        self.modtime.for_first_change()
    }

    /// Test-facing: this buffer's own modtime cell, to assert an indirect
    /// buffer follows the base the manager owns rather than a copy.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) fn share_modtime_cell(&self) -> BaseVisitedFileModtime {
        self.modtime.share_own()
    }

    /// Test-facing counterpart of [`Self::share_modtime_cell`].
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(in crate::buffer) fn follows_modtime_cell_of(&self, base: &BaseVisitedFileModtime) -> bool {
        self.modtime.follows(base)
    }

    // -- Modified flag -------------------------------------------------------

    pub fn modified_tick(&self) -> i64 {
        self.text.modified_tick()
    }

    pub fn chars_modified_tick(&self) -> i64 {
        self.text.chars_modified_tick()
    }

    pub fn unchanged_modified_tick(&self) -> i64 {
        self.text.unchanged_modified_tick()
    }

    /// The accumulated dirty char range `[beg, end)` since the last redisplay
    /// ack, or `None` if nothing changed (incremental-layout Phase 3, spec §6).
    /// Buffer-absolute char positions; the window side intersects with the
    /// accessible/visible region.
    pub fn changed_char_range(&self) -> Option<(i64, i64)> {
        let current_z = self.text.char_count().get() as i64;
        self.text.changed_char_range(current_z)
    }

    /// Lower bound on the earliest 0-based character position whose text or
    /// text properties changed since the last [`Self::reset_unchanged_region`],
    /// covering both tracked edits/property builtins and direct interval-tree
    /// writes (`text_props_put_property_in_emacs_byte_range`).
    pub fn effective_dirty_char_start(&self) -> Option<i64> {
        let current_z = self.text.char_count().get() as i64;
        self.text.effective_dirty_char_start(current_z)
    }

    /// Reset the unchanged-region accumulator — the redisplay ack, performed at
    /// the committed (accepted) layout break.
    pub fn reset_unchanged_region(&self) {
        self.text.reset_unchanged_region();
        self.text.acknowledge_mode_line_clip(self.id);
    }

    /// Tick that advances on every text-PROPERTY change to this buffer
    /// (face/display/invisible/composition props), without moving the chars
    /// tick. Source-of-truth signal for incremental redisplay invalidation.
    pub fn props_modified_tick(&self) -> i64 {
        self.text.props_modified_tick()
    }

    /// Monotonic interval-tree mutation tick for this buffer's text properties.
    /// Advances on every interval write, including internal/test helpers that
    /// bypass Lisp `modify_text_properties` tick accounting.
    pub fn text_props_mutation_tick(&self) -> u64 {
        self.text.text_props_mutation_tick()
    }

    /// `text_props_mutation_tick()` snapped at the last
    /// [`Self::reset_unchanged_region`].
    pub fn unchanged_text_props_mutation_tick(&self) -> u64 {
        self.text.unchanged_text_props_mutation_tick()
    }

    /// Record a text-property modification on this buffer (advances
    /// `props_modified_tick` + `modified_tick`, not `chars_modified_tick`).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn record_text_property_modification(&mut self) {
        self.text.record_text_property_modification();
    }

    /// Fold a text-property change over `byte_range` into the unchanged-region
    /// accumulator. GNU `modify_text_properties` (textprop.c) runs
    /// `BUF_COMPUTE_UNCHANGED (buf, start, end)` for every property write,
    /// exactly like a char edit; mirroring that lets incremental layout treat
    /// font-lock's per-keystroke refontification as a bounded dirty span
    /// instead of escalating the whole window to a Full rebuild. A property
    /// change never moves characters, so `old_z` is the current char count.
    pub(crate) fn note_changed_property_region(&self, byte_range: EmacsByteRange) {
        let range = self.text.byte_range_to_char_range(byte_range);
        let z = self.text.char_count().get() as i64;
        self.text
            .note_changed_char_region(range.start().get() as i64, range.end().get() as i64, z);
        // GNU's `modify_text_properties` never runs for an empty range
        // (`put-text-property` returns first), so neither does its shifted
        // `BEG_UNCHANGED` accounting.
        if range.start() < range.end() {
            self.text
                .note_changed_property_start(range.start().get() as i64);
        }
    }

    /// GNU `BEG_UNCHANGED` for this buffer: the unchanged-prefix char count
    /// with property changes shifted one char earlier, as GNU's
    /// `text_outside_line_unchanged_p` sees it. `None` when nothing changed.
    pub fn gnu_beg_unchanged(&self) -> Option<i64> {
        self.text.gnu_beg_unchanged()
    }

    pub fn save_modified_tick(&self) -> i64 {
        self.text.save_modified_tick()
    }

    pub fn overlay_modified_tick(&self) -> i64 {
        self.overlay_modified_tick
    }

    /// The buffer's overlay content digest, recomputed only when the overlay
    /// tick has moved since the last call.
    ///
    /// Redisplay asks for this once per window per frame, so it must not walk
    /// the overlay set every time: the tick is the cheap "something touched an
    /// overlay" signal and the digest is only interesting when it moves. See
    /// `OverlayList::content_digest` for what the digest covers and why it
    /// exists.
    pub fn overlay_content_digest(&self) -> u64 {
        let tick = self.overlay_modified_tick;
        if let Some((cached_tick, digest)) = self.overlay_digest_cache.get()
            && cached_tick == tick
        {
            return digest;
        }
        // No digest means the set cannot be content-addressed at all (an
        // overlay carries `category`, whose real properties live on a symbol
        // plist nothing here can watch). Falling back to the tick reproduces
        // exactly the pre-digest behaviour: every touch invalidates.
        let digest = self
            .overlays()
            .content_digest()
            .unwrap_or(NO_OVERLAY_CONTENT_DIGEST ^ tick as u64);
        self.overlay_digest_cache.set(Some((tick, digest)));
        digest
    }

    /// Immutable overlay view containing only the overlays a layout walk can
    /// observe inside the character span `[first, end)`.
    pub fn overlay_snapshot_in_char_span(&self, first: usize, end: usize) -> OverlaySnapshot {
        let end = end.min(self.total_char_end_pos().get());
        let start = self.char_pos_to_emacs_byte_pos_clamped_no_alloc(CharPos0::new(first));
        let end_byte = self.char_pos_to_emacs_byte_pos_clamped_no_alloc(CharPos0::new(end));
        self.overlays
            .snapshot_in_range(EmacsByteRange::new(start, end_byte))
    }

    /// The buffer's automatic-composition spans, recomputed only when
    /// something the scan reads has changed.
    ///
    /// GNU never sweeps a whole buffer for this -- `composition_compute_stop_pos`
    /// searches from the current position toward a bounded stop inside the
    /// visible region. Until this port does the same, the scan is O(buffer),
    /// and it was being run once per WINDOW per FRAME. Memoizing on the inputs
    /// makes it once per change, which is what lets an idle frame and every
    /// extra window on the same buffer cost nothing.
    pub fn automatic_composition_spans(
        &self,
        composition_function_table: Value,
    ) -> std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>> {
        self.automatic_composition_spans_with_symbols(
            composition_function_table,
            neovm_value::tagged::SymbolMode::Bare,
        )
    }

    /// Capture-time symbol policy; positioned scans bypass the bare-only memo.
    pub fn automatic_composition_spans_with_symbols(
        &self,
        composition_function_table: Value,
        symbol_mode: neovm_value::tagged::SymbolMode,
    ) -> std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>> {
        let key = AutomaticCompositionKey {
            chars_tick: self.chars_modified_tick(),
            props_tick: self.props_modified_tick(),
            table: composition_function_table.bits(),
            syntax_table: self.slots[BUFFER_SLOT_SYNTAX_TABLE.index()].bits(),
            category_table: self.slots[BUFFER_SLOT_CATEGORY_TABLE.index()].bits(),
            char_table_tick: neovm_value::value::char_table_write_tick(),
            begv: self.point_min_char_pos().get(),
            zv: self.point_max_char_pos().get(),
        };
        if let Some((cached_key, spans)) = self.automatic_composition_cache.borrow().as_ref()
            && *cached_key == key
            && symbol_mode == neovm_value::tagged::SymbolMode::Bare
        {
            return std::rc::Rc::clone(spans);
        }
        let text = self.buffer_string();
        tracing::debug!(
            text_chars = text.chars().count(),
            table_non_nil = !composition_function_table.is_nil(),
            buffer_head = ?text.chars().take(24).collect::<Vec<_>>(),
            "automatic composition spans: scan start"
        );
        super::composition::BYTES_SCANNED
            .fetch_add(text.len(), std::sync::atomic::Ordering::Relaxed);
        // Absolute char coordinates, like the visible-bounded scan next door.
        // `buffer_string` yields the ACCESSIBLE portion, so a narrowed buffer
        // starts at point-min, not zero -- and a caller that then added the
        // offset itself would count it twice.
        let spans = std::rc::Rc::new(super::composition::seams().spans(
            self,
            composition_function_table,
            &text,
            self.point_min_char_pos().get(),
            symbol_mode,
        ));
        if symbol_mode == neovm_value::tagged::SymbolMode::Bare {
            *self.automatic_composition_cache.borrow_mut() =
                Some((key, std::rc::Rc::clone(&spans)));
        }
        spans
    }

    #[cfg(feature = "test-support")]
    /// The composition spans a window could show, scanning only that much text.
    ///
    /// `first_char` is the window's start and `budget` an upper bound on the
    /// characters it can display. GNU never sweeps a whole buffer for this
    /// (`composition_compute_stop_pos` searches toward a bounded stop inside
    /// the visible region); sweeping one costs time proportional to buffer
    /// size on every frame, which is what made this scan 53% of an edit.
    ///
    /// The scan starts `MAX_AUTO_COMPOSITION_LOOKBACK` characters early
    /// because a rule may claim that many before its trigger -- the bound is
    /// GNU's own (composite.c:156), and
    /// `bounded_scan_finds_the_same_spans_as_the_whole_text_scan` is what says
    /// starting there is enough. Over-scanning is safe; under-scanning drops a
    /// composition, which is a wrong glyph rather than a slow one.
    ///
    /// NOT memoized: the range moves with the window, so a memo keyed on the
    /// buffer alone would answer a different question than the one asked.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn automatic_composition_spans_visible(
        &self,
        composition_function_table: Value,
        first_char: usize,
        budget: usize,
    ) -> std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>> {
        self.automatic_composition_spans_visible_with_symbols(
            composition_function_table,
            first_char,
            budget,
            neovm_value::tagged::SymbolMode::Bare,
        )
    }

    /// Capture-time symbol policy; positioned scans bypass the bare-only memo.
    pub fn automatic_composition_spans_visible_with_symbols(
        &self,
        composition_function_table: Value,
        first_char: usize,
        budget: usize,
        symbol_mode: neovm_value::tagged::SymbolMode,
    ) -> std::rc::Rc<Vec<super::composition::AutomaticCompositionSpan>> {
        use super::composition::MAX_AUTO_COMPOSITION_LOOKBACK;
        let accessible_start = self.point_min_char_pos().get();
        let accessible_end = self.point_max_char_pos().get();
        let start = first_char
            .saturating_sub(MAX_AUTO_COMPOSITION_LOOKBACK)
            .max(accessible_start);
        let end = first_char
            .saturating_add(budget)
            .saturating_add(MAX_AUTO_COMPOSITION_LOOKBACK)
            .min(accessible_end);
        if start >= end {
            return std::rc::Rc::new(Vec::new());
        }
        let byte_range = EmacsByteRange::new(
            self.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(start)),
            self.char_pos_to_emacs_byte_pos_clamped(CharPos0::new(end)),
        );
        let fast = super::composition::fast_path::enabled();
        let key = (fast && symbol_mode == neovm_value::tagged::SymbolMode::Bare).then(|| {
            AutomaticCompositionVisibleKey {
                chars_tick: self.chars_modified_tick(),
                props_tick: self.props_modified_tick(),
                table: composition_function_table.bits(),
                syntax_table: self.slots[BUFFER_SLOT_SYNTAX_TABLE.index()].bits(),
                category_table: self.slots[BUFFER_SLOT_CATEGORY_TABLE.index()].bits(),
                char_table_tick: neovm_value::value::char_table_write_tick(),
                begv: accessible_start,
                zv: accessible_end,
                start,
                end,
            }
        });
        if let Some(key) = key {
            if let Some((cached_key, spans)) =
                self.automatic_composition_visible_cache.borrow().as_ref()
                && cached_key.same_invalidation_inputs(&key)
                && cached_key.start <= start
                && end <= cached_key.end
            {
                if cached_key.start == start && cached_key.end == end {
                    return std::rc::Rc::clone(spans);
                }
                // Subset hit inside a wider cached viewport scan (e.g. a narrow
                // `next-line` / `vertical-motion` query inside the displayed
                // window): when no cached span straddles `start` or `end`, the
                // spans inside `[start, end)` are identical and we avoid copying
                // from the gap buffer, re-scanning, or evicting the wider cache.
                let lo = spans.partition_point(|s| s.start() < start);
                let straddles_start = lo > 0 && spans[lo - 1].end() > start;
                let hi = spans.partition_point(|s| s.start() < end);
                let straddles_end = hi > lo && spans[hi - 1].end() > end;
                if !straddles_start && !straddles_end {
                    return std::rc::Rc::new(spans[lo..hi].to_vec());
                }
            }
            // Pure ASCII with no ASCII rule composes nothing: skip the copy
            // and the per-character walk (see the predicate's doc).
            if self.text.emacs_byte_range_is_ascii(byte_range)
                && super::composition::seams()
                    .ascii_no_rules(composition_function_table, symbol_mode)
            {
                let spans = std::rc::Rc::new(Vec::new());
                let mut cache = self.automatic_composition_visible_cache.borrow_mut();
                let keep_wider = cache.as_ref().is_some_and(|(existing, _)| {
                    existing.same_invalidation_inputs(&key)
                        && existing.start <= start
                        && end <= existing.end
                });
                if !keep_wider {
                    *cache = Some((key, std::rc::Rc::clone(&spans)));
                }
                return spans;
            }
        }
        let text = self.buffer_substring_range(byte_range);
        super::composition::BYTES_SCANNED
            .fetch_add(text.len(), std::sync::atomic::Ordering::Relaxed);
        let spans = std::rc::Rc::new(super::composition::seams().spans(
            self,
            composition_function_table,
            &text,
            start,
            symbol_mode,
        ));
        if let Some(key) = key {
            let mut cache = self.automatic_composition_visible_cache.borrow_mut();
            // Intentionally keep a valid wider viewport entry rather than
            // replacing it with a narrow straddling slice: a rare straddling
            // narrow query will rescan, while the common full-viewport
            // redisplay keeps hitting the wider cache with 0 bytes scanned.
            let keep_wider = cache.as_ref().is_some_and(|(existing, _)| {
                existing.same_invalidation_inputs(&key)
                    && existing.start <= start
                    && end <= existing.end
            });
            if !keep_wider {
                *cache = Some((key, std::rc::Rc::clone(&spans)));
            }
        }
        spans
    }

    pub(crate) fn increment_overlay_modified_tick(&mut self) {
        self.overlay_modified_tick = self.overlay_modified_tick.wrapping_add(1);
    }

    pub fn is_modified(&self) -> bool {
        self.save_modified_tick() < self.modified_tick()
    }

    pub fn modified_state_value(&self) -> Value {
        if self.save_modified_tick() < self.modified_tick() {
            if self.autosave_modified_tick == self.modified_tick() {
                Value::symbol("autosaved")
            } else {
                Value::T
            }
        } else {
            Value::NIL
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn recent_auto_save_p(&self) -> bool {
        self.save_modified_tick() < self.autosave_modified_tick
    }

    pub fn set_modified(&mut self, flag: bool) {
        if flag {
            if self.save_modified_tick() >= self.modified_tick() {
                self.text.increment_modified_tick(1);
            }
        } else {
            self.text.set_save_modified_tick(self.modified_tick());
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn restore_modified_state(&mut self, flag: Value) -> Value {
        if flag.is_nil() {
            self.text.set_save_modified_tick(self.modified_tick());
        } else {
            if self.save_modified_tick() >= self.modified_tick() {
                self.text.increment_modified_tick(1);
            }
            if flag == Value::symbol("autosaved") {
                self.autosave_modified_tick = self.modified_tick();
            }
        }
        flag
    }

    pub(crate) fn mark_auto_saved(&mut self) {
        self.autosave_modified_tick = self.modified_tick();
    }

    /// GNU `b->auto_save_failure_time` (`fileio.c:6446`). `0` means none.
    pub fn auto_save_failure_time(&self) -> i64 {
        self.auto_save_failure_time
    }

    /// Record or clear GNU `auto_save_failure_time`. `0` is the clear used by
    /// `Fset_buffer_auto_saved`, `Fclear_buffer_auto_save_failure`, and
    /// `reset_buffer` (`fileio.c:6528`, `:6537`, `buffer.c:1104`).
    pub fn set_auto_save_failure_time(&mut self, secs: i64) {
        self.auto_save_failure_time = secs;
    }

    // -- Buffer-local variables ----------------------------------------------

    /// Write a per-buffer binding. Mirrors GNU `set_internal`
    /// SYMBOL_FORWARDED arm (`data.c:1774-1786`) for slot-backed
    /// names and the SYMBOL_LOCALIZED arm for everything else:
    ///
    /// * Slot-backed (BUFFER_OBJFWD) — write
    ///   `slots[offset]`, setting the per-buffer local-flags bit
    ///   for conditional slots (`SET_PER_BUFFER_VALUE_P`).
    /// * `buffer-undo-list` — writes to [`SharedUndoState`], which
    ///   is the single source of truth shared across indirect
    ///   buffers.
    /// * Everything else — intern `name` to a SymId and store the
    ///   binding in [`Self::local_var_alist`]. Existing entries
    ///   are mutated in place so any [`LispBufferLocalValue`]
    ///   `valcell` still points at the same cons. New entries are
    ///   prepended to the alist.
    pub fn set_buffer_local(&mut self, name: &str, value: Value) {
        self.set_buffer_local_by_sym_id(intern(name), value);
    }

    pub fn set_buffer_local_by_sym_id(&mut self, sym_id: SymId, value: Value) {
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            self.slots[info.offset.index()] = value;
            if info.local_flags_idx >= 0 {
                self.set_slot_local_flag(info.offset, true);
            } else if buffer_slot_affects_display(info.offset) {
                self.bump_display_var_write_epoch();
            }
            return;
        }
        if sym_id == buffer_undo_list_sym() {
            self.undo_state.set_list(value);
            if value.is_nil() {
                self.undo_state.set_recorded_first_change(false);
            }
            return;
        }
        self.local_var_alist.set(sym_id, value);
        if variable_affects_display_by_sym_id(sym_id) {
            self.bump_display_var_write_epoch();
        }
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_buffer_local_void_by_sym_id(&mut self, sym_id: SymId) {
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            self.set_slot(info.offset, Value::NIL);
            return;
        }
        if sym_id == buffer_undo_list_sym() {
            self.undo_state.set_list(Value::NIL);
            self.undo_state.set_recorded_first_change(false);
            return;
        }
        self.local_var_alist.remove(sym_id);
        if variable_affects_display_by_sym_id(sym_id) {
            self.bump_display_var_write_epoch();
        }
    }

    /// Drop a per-buffer binding. Returns the previous binding if
    /// one existed. Mirrors the non-special path of GNU
    /// `Fkill_local_variable` (`data.c:2314-2378`).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn kill_buffer_local(&mut self, name: &str) -> Option<RuntimeBindingValue> {
        self.kill_buffer_local_by_sym_id(intern(name))
    }

    pub fn kill_buffer_local_by_sym_id(&mut self, sym_id: SymId) -> Option<RuntimeBindingValue> {
        if sym_id == buffer_undo_list_sym() {
            return None;
        }
        let existing = self.local_var_alist.value(sym_id)?;
        self.local_var_alist.remove(sym_id);
        if variable_affects_display_by_sym_id(sym_id) {
            self.bump_display_var_write_epoch();
        }
        Some(RuntimeBindingValue::Bound(existing))
    }

    pub fn kill_all_local_variables(
        &mut self,
        obarray: &mut neovm_value::symbol::Obarray,
        kill_permanent: bool,
        buffer_defaults: &[neovm_value::value::Value; BUFFER_SLOT_COUNT],
    ) {
        // Mirrors GNU `reset_buffer_local_variables'
        // (`buffer.c:1135-1234'). Three things happen:
        //
        //   1. Specific always-local slots get reset (major-mode,
        //      mode-name, invisibility-spec, the case tables, the
        //      keymap). GNU does these explicitly at the top of
        //      `reset_buffer_local_variables'. Neomacs encodes them
        //      via `BufferSlotInfo.reset_on_kill = true' for the
        //      slot-backed ones; the keymap is reset at the end.
        //
        //   2. Conditional slots are reset by clearing
        //      `local_flags[idx]', UNLESS `permanent_local' is set
        //      (matches GNU's `buffer_permanent_local_flags' table
        //      at `buffer.c:109,4751,4767'). Permanent conditional
        //      slots in upstream GNU are `truncate-lines' and
        //      `buffer-file-coding-system' -- both survive
        //      kill-all-local-variables.
        //
        //   3. The LOCALIZED `local_var_alist' is walked and
        //      non-`permanent-local' entries are spliced out
        //      (`buffer.c:1163-1228'). The `permanent-local-hook'
        //      partial-preserve filter runs in-place. See the
        //      walking loop below.
        //
        // Always-local slots that GNU does NOT explicitly reset
        // (`buffer-file-name', `default-directory', `mark-active',
        // `point-before-scroll', `buffer-display-count',
        // `buffer-display-time', `buffer-read-only', etc.) are
        // left untouched here. They have `reset_on_kill: false'.
        for info in BUFFER_SLOT_INFO {
            if info.local_flags_idx >= 0 {
                // Conditional slot. Skip if permanent (matches
                // GNU's `buffer_permanent_local_flags[idx] != 0'
                // gate at `buffer.c:1232'). The `kill_permanent'
                // flag overrides permanence -- it's used by
                // internal callers like `reset_buffer_local_variables(b, 1)'
                // for buffer creation/deletion. Ordinary
                // `kill-all-local-variables' calls pass
                // `kill_permanent = false' so permanent slots
                // survive.
                if info.permanent_local && !kill_permanent {
                    continue;
                }
                self.set_slot_local_flag(info.offset, false);
                // GNU `buffer.c:1242` — `set_per_buffer_value(b, offset,
                // per_buffer_default(offset))`. The reset target is the
                // CURRENT runtime buffer-defaults slot, NOT the
                // install-time `BufferSlotInfo::default` seed. The
                // distinction matters for any slot whose default got
                // updated by `setq-default` (e.g. bindings.el sets the
                // rich `mode-line-format` list — before this fix, the
                // reset here would clobber it back to the install-time
                // "%-" seed after any kill-all-local-variables call,
                // leaving the layout engine to render only the buffer
                // name).
                self.slots[info.offset.index()] = buffer_defaults[info.offset.index()];
            } else if info.reset_on_kill {
                // Always-local slot in GNU's explicit reset list
                // (major-mode, mode-name, invisibility-spec). These are
                // hardcoded resets in GNU (Qfundamental_mode, QSFundamental,
                // Qt) that don't participate in buffer-defaults, so the
                // install-time seed is the right value here.
                self.slots[info.offset.index()] = info.default.to_value();
            }
        }

        // Phase 10E: walk `local_var_alist` and remove non-permanent
        // entries IN PLACE. Mirrors GNU `reset_buffer_local_variables`
        // at `buffer.c:1168-1225`, whose `last'-cursor loop unlinks each
        // dropped entry with `XSETCDR (last, XCDR (tmp))'.
        //
        // Permanent locals (`(get sym 'permanent-local)`) survive
        // unconditionally. Permanent-local-hook variables get their
        // hook list filtered to keep only the permanent entries.
        // The filter MUTATES the existing cell's cdr in place so
        // any BLV whose valcell points at the cell still observes
        // the filtered value without needing a re-swap.
        //
        // Removed entries trigger a BLV cache reset so the next
        // read for that LOCALIZED variable falls through to the
        // global default.
        //
        // The splice runs inside `LocalVariableBindings::retain_bindings` so
        // the derived SymId -> binding-cons index is invalidated on the same
        // path. It has to be: when the newest local is the permanent one it
        // sits at the alist HEAD and survives, so the filtered list starts at
        // the very cons it started at before and only interior entries are
        // unlinked. Head identity therefore proves nothing here.
        self.local_var_alist.retain_bindings(|entry| {
            let Some(name) = entry.cons_car().as_bare_symbol_name() else {
                return BindingRetention::Drop;
            };
            if !kill_permanent
                && let Some(prop) = obarray
                    .get_property(name, "permanent-local")
                    .filter(|v| !v.is_nil())
            {
                if prop.is_bare_symbol_named("permanent-local-hook") {
                    // Partial-preserve: filter the value and mutate the
                    // existing cell's cdr in place, so a BLV valcell aimed at
                    // this cons observes the filtered list without re-swapping.
                    let preserved =
                        preserve_partial_permanent_local_hook_value(obarray, entry.cons_cdr());
                    entry.set_cdr(preserved);
                }
                return BindingRetention::Keep;
            }
            // Dropped. Reset the BLV cache for this LOCALIZED variable so
            // subsequent reads re-swap to the global default. Mirrors GNU's
            // `swap_in_global_binding' call at `buffer.c:1185'.
            let id = neovm_value::intern::intern(name);
            obarray.reset_blv_cache_to_default(id);
            BindingRetention::Drop
        });
        self.bump_display_var_write_epoch();

        // GNU `reset_buffer_local_variables` also clears the
        // buffer's local keymap (`buffer.c:1337`).
        self.keymap = Value::NIL;
    }

    pub fn get_buffer_local(&self, name: &str) -> Option<Value> {
        self.get_buffer_local_by_sym_id(intern(name))
    }

    pub fn get_buffer_local_by_sym_id(&self, sym_id: SymId) -> Option<Value> {
        self.get_buffer_local_by_sym_id_gated(sym_id, true)
    }

    /// Same as [`Self::get_buffer_local_by_sym_id`], but the caller passes
    /// whether `sym_id` is a `Localized` symbol (via `Obarray::is_localized`).
    /// When it is not, the `local_var_alist` walk is skipped: a non-localized
    /// symbol can never have an alist entry (see `Obarray::is_localized`), so
    /// the scan would only ever return `None` after walking the whole list.
    /// This is the hot path for display/VM variable resolution, where most
    /// referenced specials are global. Slot-backed and `buffer-undo-list`
    /// names are always resolved (they are per-buffer without being localized).
    #[doc(hidden)]
    pub fn get_buffer_local_by_sym_id_gated(
        &self,
        sym_id: SymId,
        localized: bool,
    ) -> Option<Value> {
        #[cfg(any(test, feature = "test-support"))]
        BUFFER_LOCAL_VALUE_LOOKUP_PROBES
            .set(BUFFER_LOCAL_VALUE_LOOKUP_PROBES.get().saturating_add(1));
        // Slot-backed names resolve to the live slot value, mirroring
        // GNU's `BVAR(buf, …)` accessor. Conditional slots only
        // report a per-buffer binding when the local-flags bit is
        // set; the caller falls through to the global default at a
        // higher layer that has access to `BufferManager::buffer_defaults`.
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            if info.local_flags_idx >= 0 && !self.slot_local_flag(info.offset) {
                return None;
            }
            return Some(self.slots[info.offset.index()]);
        }
        // `buffer-undo-list` reads through `SharedUndoState` so
        // indirect buffers see the root buffer's undo state.
        if let Some(dedicated) = DedicatedBufferLocal::from_sym_id(sym_id) {
            return Some(dedicated.read(self));
        }
        if !localized {
            return None;
        }
        // Everything else: identity-lookup the binding cons derived from
        // `local_var_alist`. This has the same first-entry semantics as GNU's
        // `assq_no_quit (var, BVAR (buf, local_var_alist))` at `data.c:2409`,
        // while repeated reads do not rewalk the entire list. A `Qunbound` cdr
        // is a "local but void" marker — report it as absent for this
        // read-style API. Use `get_buffer_local_binding` when the
        // Bound/Void/absent distinction matters.
        self.local_var_alist
            .value(sym_id)
            .filter(|v| !v.is_unbound())
    }

    /// Walk this buffer's `local_var_alist` for an `(sym . val)`
    /// pair whose car matches `key`. Returns the cdr if found.
    /// Mirrors GNU's `assq_no_quit (variable, BVAR (buf, local_var_alist))`
    /// at `data.c:2409`.
    ///
    /// Used by Phase 10E callers that need to look up per-buffer
    /// values for LOCALIZED symbols without going through the
    /// obarray's BLV swap-in.
    pub(crate) fn find_in_local_var_alist(&self, key: Value) -> Option<Value> {
        if let Some(sym_id) = key.as_bare_symbol_id() {
            return self.local_var_alist.value(sym_id);
        }
        let mut alist = self.local_var_alist.as_lisp_alist();
        while alist.is_cons() {
            let entry = alist.cons_car();
            if entry.is_cons() && neovm_value::value::eq_value(&entry.cons_car(), &key) {
                return Some(entry.cons_cdr());
            }
            alist = alist.cons_cdr();
        }
        None
    }

    pub fn get_buffer_local_binding(&self, name: &str) -> Option<RuntimeBindingValue> {
        self.get_buffer_local_binding_by_sym_id(intern(name))
    }

    pub fn get_buffer_local_binding_by_sym_id(&self, sym_id: SymId) -> Option<RuntimeBindingValue> {
        self.get_buffer_local_binding_by_sym_id_gated(sym_id, true)
    }

    /// Gated form of [`Self::get_buffer_local_binding_by_sym_id`]; see
    /// [`Self::get_buffer_local_by_sym_id_gated`] for the `localized` contract.
    #[doc(hidden)]
    pub fn get_buffer_local_binding_by_sym_id_gated(
        &self,
        sym_id: SymId,
        localized: bool,
    ) -> Option<RuntimeBindingValue> {
        // BUFFER_OBJFWD slots are always live and bypass any
        // "present/absent" short-circuit. They never go void in
        // GNU — a nil slot still resolves as Bound(nil).
        // Conditional slots (`local_flags_idx >= 0`) only report a
        // per-buffer binding when the local-flag bit is set;
        // otherwise the caller falls through to the global default.
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            if info.local_flags_idx >= 0 && !self.slot_local_flag(info.offset) {
                return None;
            }
            return Some(RuntimeBindingValue::Bound(self.slots[info.offset.index()]));
        }
        if let Some(dedicated) = DedicatedBufferLocal::from_sym_id(sym_id) {
            return Some(RuntimeBindingValue::Bound(dedicated.read(self)));
        }
        if !localized {
            return None;
        }
        // An UNBOUND cdr in the alist marks a void per-buffer
        // binding — the variable IS local (Some) but has no
        // value (Void). Mirrors GNU's `(var . Qunbound)` alist
        // entries created by `Fmake_local_variable` on a void
        // symbol at `data.c:2285-2289`.
        self.local_var_alist.value(sym_id).map(|v| {
            if v.is_unbound() {
                RuntimeBindingValue::Void
            } else {
                RuntimeBindingValue::Bound(v)
            }
        })
    }

    pub fn has_buffer_local_by_sym_id(&self, sym_id: SymId) -> bool {
        self.has_buffer_local_by_sym_id_gated(sym_id, true)
    }

    /// Gated form of [`Self::has_buffer_local_by_sym_id`]; the caller passes
    /// whether `sym_id` is `Localized` (via `Obarray::is_localized`). A
    /// non-localized symbol can never have an alist entry (see
    /// `Obarray::is_localized`), so the alist walk is skipped for it. Slot and
    /// `buffer-undo-list` names are still resolved (always per-buffer).
    #[doc(hidden)]
    pub fn has_buffer_local_by_sym_id_gated(&self, sym_id: SymId, localized: bool) -> bool {
        // BUFFER_OBJFWD-style names are conceptually always
        // per-buffer (mirrors GNU's `local-variable-p` returning t
        // for DEFVAR_PER_BUFFER variables regardless of whether the
        // user explicitly called `make-local-variable`).
        // Conditional slots only count as local when the per-buffer
        // flag bit is set — mirrors GNU `local-variable-p`
        // dispatching through `PER_BUFFER_VALUE_P` at
        // `data.c:2347-2380`.
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            if info.local_flags_idx >= 0 {
                return self.slot_local_flag(info.offset);
            }
            return true;
        }
        // `buffer-undo-list` is always present (its SharedUndoState
        // is unconditionally allocated; there's no "unset" state).
        if sym_id == buffer_undo_list_sym() {
            return true;
        }
        if !localized {
            return false;
        }
        self.local_var_alist.value(sym_id).is_some()
    }

    pub fn local_map(&self) -> Value {
        self.keymap
    }

    pub(crate) fn set_local_map(&mut self, keymap: Value) {
        self.keymap = keymap;
    }

    /// Mirror of GNU `buffer_local_value` at `buffer.c:1359-1413`.
    ///
    /// For `SYMBOL_FORWARDED` BUFFER_OBJFWD vars (our `BufferSlotInfo`
    /// slot-backed names), GNU unconditionally reads
    /// `per_buffer_value(buf, offset)` at `buffer.c:1405` — it does NOT
    /// check `PER_BUFFER_VALUE_P`. The flag only distinguishes "this
    /// buffer has a local override" from "this buffer uses the
    /// runtime default"; the slot itself is always populated.
    ///
    /// `get_buffer_local_binding` returns `None` when the flag is
    /// clear (it's the lower-level "is there a local override?"
    /// primitive), which is correct for callers like `local-variable-p`.
    /// But `buffer_local_value` should NOT return `None` in that
    /// case — it should return the slot value. Before this fix, the
    /// layout engine's mode-line read was getting `None` for every
    /// conditional slot in its "virgin" state, falling back to the
    /// obarray value cell (which for forwarded vars is `nil`), and
    /// therefore asking `format-mode-line` to render `nil`, which
    /// produced an empty mode-line containing only the buffer name.
    pub fn buffer_local_value(&self, name: &str) -> Option<Value> {
        if let Some(info) = lookup_buffer_slot(name) {
            return Some(self.slots[info.offset.index()]);
        }
        if name == BUFFER_UNDO_LIST_NAME {
            return Some(self.get_undo_list());
        }
        match self.get_buffer_local_binding(name) {
            Some(RuntimeBindingValue::Bound(value)) => Some(value),
            Some(RuntimeBindingValue::Void) | None => None,
        }
    }

    /// [`Self::buffer_local_value`] for a pre-interned symbol — the form hot
    /// callers (layout reads every redisplay) use to skip the per-call string
    /// hash + obarray probe.
    pub fn buffer_local_value_id(&self, sym_id: SymId) -> Option<Value> {
        if let Some(info) = lookup_buffer_slot_by_sym_id(sym_id) {
            return Some(self.slots[info.offset.index()]);
        }
        if sym_id == buffer_undo_list_sym() {
            return Some(self.get_undo_list());
        }
        match self.get_buffer_local_binding_by_sym_id(sym_id) {
            Some(RuntimeBindingValue::Bound(value)) => Some(value),
            Some(RuntimeBindingValue::Void) | None => None,
        }
    }

    /// The actual first alist binding, for the localized-symbol runtime to
    /// install as its shared valcell. Keep lookup and index coherence owned
    /// by the buffer; callers must not reconstruct an index of Lisp bindings.
    #[doc(hidden)]
    pub fn local_variable_binding_cell(&self, sym_id: SymId) -> Option<Value> {
        self.local_var_alist.binding_cons(sym_id)
    }

    /// The host-mirrored variables this buffer may hold a local of: a
    /// superset (a bit may be stale-set, never stale-clear). A buffer switch
    /// republishes only these and the ones of the buffer it leaves, as GNU's
    /// `set_buffer_internal_2` swaps only the bindings found in the old and
    /// the new buffer's `local_var_alist` (src/buffer.c:2374-2391).
    #[inline]
    pub fn host_mirror_mask(&self) -> HostMirrorMask {
        self.local_var_alist.host_mirrors
    }

    /// [`Self::host_mirror_mask`] counted from the bindings themselves, for
    /// the superset check.
    pub fn host_mirror_mask_counted(&self) -> HostMirrorMask {
        self.local_var_alist.host_mirrors_counted()
    }

    pub fn ordered_buffer_local_bindings(&self) -> Vec<(SymId, RuntimeBindingValue)> {
        // Returns entries in REVERSED GNU order so the caller can
        // `.rev()' to get GNU's prepend-based final order.
        //
        // GNU `Fbuffer_local_variables' (`buffer.c:1471-1502'):
        //
        //   1. `buffer_lisp_local_variables(buf, 0)' walks
        //      `local_var_alist' forward, prepending each entry.
        //      Result: alist entries in REVERSE iteration order.
        //
        //   2. `FOR_EACH_PER_BUFFER_OBJECT_AT (offset)' walks slot
        //      offsets forward, prepending each applicable slot
        //      entry. Result so far: slot entries (reversed) at the
        //      FRONT of the alist entries.
        //
        //   3. Finally prepends the special `undo_list' slot via
        //      `buffer_local_variables_1(buf, ..., Qbuffer_undo_list)'.
        //
        // Final GNU order:
        //
        //     [undo_list,
        //      slot_N_rev, slot_N-1_rev, ..., slot_0_rev,
        //      alist_N_rev, alist_N-1_rev, ..., alist_0_rev]
        //
        // This function returns the REVERSE of that:
        //
        //     [alist_0, alist_1, ..., alist_N,
        //      slot_0, slot_1, ..., slot_N,
        //      undo_list]
        //
        // so `.rev()' in `builtin_buffer_local_variables' yields
        // GNU's exact order. The bare-symbol-vs-cons mapping for
        // `Qunbound' values happens at the caller's `.map()' step.
        //
        // Slot filter mirrors GNU's `buffer_local_variables_1':
        // emit when `local_flags_idx == -1' (always-local) OR
        // `PER_BUFFER_VALUE_P (buf, idx)' (the local-flag bit is
        // set). Internal-only slots (`install_as_forwarder: false')
        // are omitted because GNU skips slots with no Lisp variable
        // name (syntax_table_ etc.).
        let mut out: Vec<(SymId, RuntimeBindingValue)> = Vec::new();

        // Step 1: alist entries, walked forward, used UNREVERSED so
        // that `.rev()' in the caller flips them to match GNU's
        // `buffer_lisp_local_variables' prepend-based reversal.
        let mut cursor = self.local_var_alist.as_lisp_alist();
        while cursor.is_cons() {
            let entry = cursor.cons_car();
            cursor = cursor.cons_cdr();
            if !entry.is_cons() {
                continue;
            }
            if let Some(sym_id) = entry.cons_car().as_bare_symbol_id() {
                let cdr = entry.cons_cdr();
                let binding = if cdr.is_unbound() {
                    RuntimeBindingValue::Void
                } else {
                    RuntimeBindingValue::Bound(cdr)
                };
                out.push((sym_id, binding));
            }
        }

        // Step 2: BUFFER_OBJFWD slots in GNU `struct buffer' order.
        // Same forward iteration; the `.rev()' in the caller flips
        // them to match GNU's prepend reversal.
        for offset in GNU_STRUCT_BUFFER_SLOT_ORDER {
            let Some(info) = buffer_slot_info_by_offset(*offset) else {
                continue;
            };
            if !info.install_as_forwarder {
                continue;
            }
            // GNU's filter: emit only when always-local
            // (local_flags_idx == -1) or the per-buffer flag bit is
            // set. Always-local slots in GNU correspond to neomacs
            // slots with `local_flags_idx < 0'.
            if info.local_flags_idx >= 0 && !self.slot_local_flag(info.offset) {
                continue;
            }
            out.push((
                intern(info.name),
                RuntimeBindingValue::Bound(self.slots[info.offset.index()]),
            ));
        }

        // Step 3: `buffer-undo-list' last in this Vec so `.rev()'
        // puts it FIRST in the final list, matching GNU's special
        // tail-prepend at `buffer.c:1496-1499'.
        out.push((
            buffer_undo_list_sym(),
            RuntimeBindingValue::Bound(self.get_undo_list()),
        ));

        out
    }

    pub fn ordered_buffer_local_names(&self) -> Vec<SymId> {
        self.ordered_buffer_local_bindings()
            .into_iter()
            .map(|(sym_id, _)| sym_id)
            .collect()
    }
}

impl Buffer {
    pub(in crate::buffer) fn set_text_properties_with_undo_range(
        &mut self,
        byte_range: EmacsByteRange,
        plist: Vec<(Value, Value)>,
    ) {
        let entries = text_properties_set_undo_entries(self, byte_range, &plist);
        record_buffer_text_property_undo_entries(self, entries);
        self.text
            .text_props_set_properties_in_emacs_byte_range(byte_range, plist);
    }
}

// ---------------------------------------------------------------------------
// BufferManager
// ---------------------------------------------------------------------------

/// The outcome of `BufferManager::add_undo_boundary`, mirroring the two paths
/// through GNU's `Fundo_boundary' (src/undo.c:251-282).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoBoundaryOutcome {
    /// The boundary was consed on and the editor-global saved point updated.
    /// GNU also sets `undo-auto--last-boundary-cause' to `explicit' on this
    /// path (:277); a caller that owns the obarray must do that.
    Recorded,
    /// `buffer-undo-list' is `t', so GNU returned at :258-259 and touched
    /// nothing at all -- no boundary, no saved point, no cause.
    UndoDisabled,
}

/// Live buffers indexed by their dense `BufferId` (a counter from 1), so the
/// hot lookups -- `current_buffer()` and the buffer-local access/bind path
/// (specbind, get_buffer_local) -- are a bounds check and a deref instead of
/// a hash probe. GNU's `current_buffer` is a global pointer; this is the
/// safe-Rust equivalent, and it iterates in id order, which makes anything
/// derived from a walk (the pdump image) deterministic.
///
/// Buffers are boxed so a live buffer's address is stable for its whole life:
/// growing the slab moves 8-byte slots, never a `Buffer`. The GC hands raw
/// pointers into a buffer's storage across a cycle (`markers_head_slot_raw`);
/// with values inline in a hash map those were only safe because no buffer
/// happened to be created mid-cycle.
#[derive(Clone, Default)]
struct LiveBuffers {
    slots: Vec<Option<Box<Buffer>>>,
    /// The occupied slots' indices, ascending. Ids are never reused -- a
    /// killed buffer's id stays its identity -- so `slots` only grows, one
    /// hole per buffer ever killed, and a session makes thousands through
    /// `with-temp-buffer`. Every name lookup and buffer walk goes through
    /// the live ones; this list lets them skip the holes.
    live_ids: Vec<u32>,
    live: usize,
    /// How many live buffers are indirect, i.e. carry a base buffer.
    ///
    /// `kill-buffer` has to kill a buffer's indirect children with it, and
    /// finding them means asking every buffer who its base is.  Sessions that
    /// never make an indirect buffer -- which is nearly all of them -- can
    /// answer that question without looking: there are none.  Keeping the
    /// count here rather than at a call site means the two mutation points
    /// below are the only places it can be wrong, and the scan asserts it in
    /// debug builds.
    indirect: usize,
}

/// What JIT-generated code needs in order to read the current buffer's point
/// and accessible bounds without calling a shim to do it.
///
/// GNU answers `(point)`, `(point-min)`, `(bobp)` and friends with a single
/// bytecode opcode reading a field of `current_buffer`; we called a C-ABI shim
/// whose own prologue and epilogue cost more than the read. These let the
/// generated code walk the same chain the shim walks --
/// `Context` -> private `BufferManager::current_ptr` -> `Buffer`.
/// The canonical-storage slab walk remains a test oracle for the projection.
///
/// Everything here is JIT-ONLY. A baked host offset is a constant for the
/// process that generated the code, not a portable fact, so an AOT object --
/// which is loaded into a DIFFERENT build -- must never contain one.
///
/// The canonical-storage oracle has two hops that CANNOT be baked, because
/// std promises nothing about them:
/// `Vec`'s field order and `Option<BufferId>`'s tag position. Those are probed
/// on live values instead, in the shape of
/// [`neovm_value::tagged::header::LispValueVec::jit_slice_offsets`], and every probe
/// returns `None` rather than a guess when it cannot prove what it found --
/// the caller then emits nothing and keeps the shim.
#[doc(hidden)]
pub mod jit_layout {
    #[cfg(any(test, feature = "test-support"))]
    use super::LiveBuffers;
    use super::{Buffer, BufferId, BufferManager, BufferStorage};
    #[cfg(any(test, feature = "test-support"))]
    use std::sync::OnceLock;

    /// `Option<Box<Buffer>>` is a single niche-optimised pointer word, so a
    /// free slot reads as null and the generated code needs no tag test.
    const _: () = assert!(
        std::mem::size_of::<Option<Box<Buffer>>>() == std::mem::size_of::<usize>(),
        "a slot must be one pointer word for the null test to mean `empty`"
    );
    const _: () = assert!(std::mem::size_of::<Option<BufferId>>() == 2 * WORD);

    const WORD: usize = std::mem::size_of::<usize>();

    #[cfg(any(feature = "jit", test, feature = "test-support"))]
    #[doc(hidden)]
    pub const BUFFER_MANAGER_STORAGE_PTR_OFFSET: usize =
        std::mem::offset_of!(BufferManager, storage_ptr);
    #[cfg(any(feature = "jit", test, feature = "test-support"))]
    #[doc(hidden)]
    pub const BUFFER_STORAGE_BUFFERS_OFFSET: usize = std::mem::offset_of!(BufferStorage, buffers);
    #[cfg(any(feature = "jit", test, feature = "test-support"))]
    #[doc(hidden)]
    pub const BUFFER_MANAGER_CURRENT_PTR_OFFSET: usize =
        std::mem::offset_of!(BufferManager, current_ptr);
    const _: () = assert!(
        std::mem::size_of::<Option<std::ptr::NonNull<Buffer>>>() == WORD,
        "the current-buffer designator must use the null pointer niche"
    );
    #[doc(hidden)]
    pub const BUFFER_MANAGER_CURRENT_OFFSET: usize =
        std::mem::offset_of!(BufferManager, current_nz);
    const _: () = assert!(
        std::mem::size_of::<Option<std::num::NonZeroU64>>() == WORD,
        "current_nz must use the zero niche"
    );
    /// `BufferManager::current_raw`: the current buffer's id as one `u64`,
    /// 0 for none.
    #[doc(hidden)]
    pub const BUFFER_MANAGER_CURRENT_RAW_OFFSET: usize =
        std::mem::offset_of!(BufferManager, current_raw);
    const _: () = assert!(std::mem::size_of::<BufferId>() == std::mem::size_of::<u64>());
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) const LIVE_BUFFERS_SLOTS_OFFSET: usize = std::mem::offset_of!(LiveBuffers, slots);

    #[cfg(any(test, feature = "test-support"))]
    fn find_unique(words: &[usize], want: usize) -> Option<usize> {
        let mut hits = words.iter().enumerate().filter(|&(_, &w)| w == want);
        let (index, _) = hits.next()?;
        // A second hit means the value is ambiguous and the probe has proved
        // nothing -- decline rather than pick one.
        hits.next().is_none().then_some(index * WORD)
    }

    #[cfg(any(test, feature = "test-support"))]
    fn read_words<T>(value: &T) -> Vec<usize> {
        let base = std::ptr::from_ref(value).cast::<usize>();
        // SAFETY: reads whole words inside `value`.
        (0..std::mem::size_of::<T>() / WORD)
            .map(|i| unsafe { base.add(i).read_unaligned() })
            .collect()
    }

    /// Byte offsets of the slot vector's data pointer and length, within the
    /// `Vec` itself. `None` if they cannot be identified unambiguously.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn slots_vec_offsets() -> Option<(usize, usize)> {
        static OFFSETS: OnceLock<Option<(usize, usize)>> = OnceLock::new();
        *OFFSETS.get_or_init(|| {
            // Length and capacity are kept different so neither can be
            // mistaken for the other.
            let probe = |capacity: usize, length: usize| -> Option<(usize, usize)> {
                let mut slots: Vec<Option<Box<Buffer>>> = Vec::with_capacity(capacity);
                slots.resize_with(length, || None);
                let words = read_words(&slots);
                Some((
                    find_unique(&words, slots.as_ptr() as usize)?,
                    find_unique(&words, length)?,
                ))
            };
            let first = probe(5, 3)?;
            // A second, differently shaped vector must agree, or the match was
            // a coincidence of this one's contents.
            (first == probe(9, 7)?).then_some(first)
        })
    }

    /// `(tag offset, payload offset, the tag value that means `None`)` for
    /// `Option<BufferId>`. `BufferId` wraps a `u64` and so has no niche: the
    /// option is two words whose order std does not fix.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn current_option_layout() -> Option<(usize, usize, u64)> {
        static LAYOUT: OnceLock<Option<(usize, usize, u64)>> = OnceLock::new();
        *LAYOUT.get_or_init(|| {
            const SENTINEL: u64 = 0x5EED_1234_ABCD_9876;
            let read = |value: &Option<BufferId>| -> [u64; 2] {
                let base = std::ptr::from_ref(value).cast::<u64>();
                // SAFETY: the const assert above fixes this at two words.
                unsafe { [base.read_unaligned(), base.add(1).read_unaligned()] }
            };
            let none = read(&None);
            let some = read(&Some(BufferId(SENTINEL)));
            let payload = match (some[0] == SENTINEL, some[1] == SENTINEL) {
                (true, false) => 0,
                (false, true) => 1,
                // The sentinel landed in both words or neither: prove nothing.
                _ => return None,
            };
            let tag = 1 - payload;
            // The tag has to actually distinguish the two, or a null current
            // buffer would read as present.
            (none[tag] != some[tag]).then_some((tag * WORD, payload * WORD, none[tag]))
        })
    }

    /// The direct selection designator read by generated code.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn current_buffer_ptr_via_projection(
        manager: &BufferManager,
    ) -> Option<*const Buffer> {
        let base = std::ptr::from_ref(manager).cast::<u8>();
        // SAFETY: offset_of points at the pinned one-word nullable pointer.
        // The selection writer publishes null before removal and refreshes
        // the pointer only from a live allocation.
        let ptr = unsafe {
            base.add(BUFFER_MANAGER_CURRENT_PTR_OFFSET)
                .cast::<*const Buffer>()
                .read_unaligned()
        };
        (!ptr.is_null()).then_some(ptr)
    }

    /// The current allocation independently reached through the storage slab.
    /// Test-only: compares the direct generated projection with canonical
    /// storage and `BufferManager::current_buffer`.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn current_buffer_ptr_via_walk(manager: &BufferManager) -> Option<*const Buffer> {
        let (ptr_off, len_off) = slots_vec_offsets()?;
        let base = std::ptr::from_ref(manager).cast::<u8>();
        // SAFETY: every offset below is `offset_of!` or a validated probe on
        // this very type, so each read is inside `manager`.
        unsafe {
            let raw = base
                .add(BUFFER_MANAGER_CURRENT_OFFSET)
                .cast::<u64>()
                .read_unaligned();
            if raw == 0 {
                return None;
            }
            let id = raw as usize;
            let storage = base
                .add(BUFFER_MANAGER_STORAGE_PTR_OFFSET)
                .cast::<*const u8>()
                .read_unaligned();
            let slots = storage
                .add(BUFFER_STORAGE_BUFFERS_OFFSET)
                .add(LIVE_BUFFERS_SLOTS_OFFSET);
            if id >= slots.add(len_off).cast::<usize>().read_unaligned() {
                return None;
            }
            // Each slot is ONE pointer word (the const assert above), so the
            // vector's data pointer addresses an array of buffer pointers.
            let slot = slots
                .add(ptr_off)
                .cast::<*const *const Buffer>()
                .read_unaligned()
                .add(id)
                .read();
            (!slot.is_null()).then_some(slot)
        }
    }
}

impl LiveBuffers {
    #[inline]
    #[doc(hidden)]
    pub fn get(&self, id: &BufferId) -> Option<&Buffer> {
        self.slots.get(id.0 as usize)?.as_deref()
    }
    #[inline]
    fn get_mut(&mut self, id: &BufferId) -> Option<&mut Buffer> {
        self.slots.get_mut(id.0 as usize)?.as_deref_mut()
    }
    #[inline]
    fn buffer_ptr(&mut self, id: BufferId) -> Option<NonNull<Buffer>> {
        let buffer = self.slots.get_mut(id.0 as usize)?.as_mut()?;
        // SAFETY: the raw place is the payload of this live Box. Taking its
        // address creates no temporary mutable reference to the Buffer.
        Some(unsafe { NonNull::new_unchecked(&raw mut **buffer) })
    }
    fn contains_key(&self, id: &BufferId) -> bool {
        self.get(id).is_some()
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn len(&self) -> usize {
        self.live
    }
    /// Install `buffer` under `id`, returning the buffer previously there.
    fn insert(&mut self, id: BufferId, buffer: Buffer) -> Option<Buffer> {
        let index = id.0 as usize;
        // Ids come from `next_id` (a counter restored by pdump); a sparse id
        // would make this slab a memory bomb, so it is a bug, not a case.
        debug_assert!(
            index < 1 << 24,
            "BufferId {index} is not a dense counter value"
        );
        if index >= self.slots.len() {
            self.slots.resize_with(index + 1, || None);
        }
        let indirect = buffer.base_buffer.is_some();
        let previous = self.slots[index].replace(Box::new(buffer)).map(|b| *b);
        if previous.is_none() {
            self.live += 1;
            // New ids are the largest yet, so this is a push; only a dump
            // restore inserts out of order.
            if let Err(pos) = self.live_ids.binary_search(&(index as u32)) {
                self.live_ids.insert(pos, index as u32);
            }
        }
        self.indirect += usize::from(indirect);
        self.indirect -= usize::from(previous.as_ref().is_some_and(|b| b.base_buffer.is_some()));
        previous
    }
    fn remove(&mut self, id: &BufferId) -> Option<Buffer> {
        let removed = self.slots.get_mut(id.0 as usize)?.take().map(|b| *b);
        if let Some(removed) = removed.as_ref() {
            self.live -= 1;
            if let Ok(pos) = self.live_ids.binary_search(&(id.0 as u32)) {
                self.live_ids.remove(pos);
            }
            self.indirect -= usize::from(removed.base_buffer.is_some());
        }
        removed
    }
    /// Whether any live buffer is indirect.
    #[inline]
    fn any_indirect(&self) -> bool {
        self.indirect != 0
    }
    fn keys(&self) -> impl Iterator<Item = BufferId> + '_ {
        self.live_ids
            .iter()
            .map(|&index| BufferId(u64::from(index)))
    }
    fn values(&self) -> impl Iterator<Item = &Buffer> {
        self.live_ids
            .iter()
            .filter_map(|&index| self.slots[index as usize].as_deref())
    }
    fn values_mut(&mut self) -> impl Iterator<Item = &mut Buffer> {
        self.slots.iter_mut().filter_map(|slot| slot.as_deref_mut())
    }
    fn iter(&self) -> impl Iterator<Item = (BufferId, &Buffer)> {
        self.live_ids.iter().filter_map(|&index| {
            self.slots[index as usize]
                .as_deref()
                .map(|buffer| (BufferId(u64::from(index)), buffer))
        })
    }
    fn from_map(map: FxHashMap<BufferId, Buffer>) -> Self {
        let mut slab = Self::default();
        for (id, buffer) in map {
            slab.insert(id, buffer);
        }
        slab
    }
}

/// Host that lends an exclusive [`BufferManagerMut`] view for a
/// scoped [`RawUnibyteCodingProbeGuard`].
pub trait RawUnibyteProbeHost {
    fn raw_unibyte_probe_buffers(&mut self) -> BufferManagerMut<'_>;
}

impl RawUnibyteProbeHost for BufferManager {
    fn raw_unibyte_probe_buffers(&mut self) -> BufferManagerMut<'_> {
        BufferManagerMut::new(self)
    }
}

/// RAII guard for GNU `fileio.c:5044`'s raw unibyte coding probe
/// (`bset_enable_multibyte_characters (current_buffer, Qnil)`).
///
/// While alive, `BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS` holds `Value::NIL`
/// without recomputing `BufferText` `Z` on a non-empty buffer, and insertions
/// use GNU's unibyte byte/char accounting. Dropping the guard immediately
/// restores the slot and exits the raw probe state, so no caller can leave a
/// buffer in the raw state outside this guard's scope.
#[must_use = "dropping RawUnibyteCodingProbeGuard immediately exits the raw unibyte coding probe"]
pub struct RawUnibyteCodingProbeGuard<'a, H: RawUnibyteProbeHost + ?Sized> {
    host: &'a mut H,
    buffer_id: BufferId,
    saved_multibyte: bool,
}

impl<'a, H: RawUnibyteProbeHost + ?Sized> RawUnibyteCodingProbeGuard<'a, H> {
    /// Enter a scoped raw unibyte coding probe on `buffer_id`.
    ///
    /// Returns `None` if `buffer_id` does not exist.
    pub fn enter(host: &'a mut H, buffer_id: BufferId) -> Option<Self> {
        let saved_multibyte = host
            .raw_unibyte_probe_buffers()
            .enter_raw_unibyte_coding_probe_internal(buffer_id)?;
        Some(Self {
            host,
            buffer_id,
            saved_multibyte,
        })
    }

    pub fn buffer_id(&self) -> BufferId {
        self.buffer_id
    }

    pub fn saved_multibyte(&self) -> bool {
        self.saved_multibyte
    }

    /// Exit the probe explicitly, restoring the buffer's multibyte slot.
    pub fn restore(self) {}
}

impl<H: RawUnibyteProbeHost + ?Sized> std::ops::Deref for RawUnibyteCodingProbeGuard<'_, H> {
    type Target = H;

    fn deref(&self) -> &Self::Target {
        self.host
    }
}

impl<H: RawUnibyteProbeHost + ?Sized> std::ops::DerefMut for RawUnibyteCodingProbeGuard<'_, H> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.host
    }
}

impl<H: RawUnibyteProbeHost + ?Sized> Drop for RawUnibyteCodingProbeGuard<'_, H> {
    fn drop(&mut self) {
        self.host
            .raw_unibyte_probe_buffers()
            .exit_raw_unibyte_coding_probe_internal(self.buffer_id, self.saved_multibyte);
    }
}

#[cfg(not(any(test, feature = "test-support")))]
/// A current-buffer selection and a stable view of editor buffer storage.
///
/// A runtime World owns the storage allocation. Standalone managers and
/// detached clones own their storage here; cloning always copies buffers.
/// No second mutable view or thread-switch authority is created by this type.
#[repr(C)]
pub struct BufferManager {
    storage_ptr: NonNull<BufferStorage>,
    /// Written only by `set_current_id`, along with `current_id_shared`,
    /// `current_raw`, and `current_ptr`. Together with `current_id_shared`
    /// this occupies the exact 16 bytes previously held by `Option<BufferId>`,
    /// preserving `offset_of!(BufferManager, current_raw)` and `Context`'s
    /// pinned ABI layout (#18052 r9 Item 1).
    current_nz: Option<std::num::NonZeroU64>,
    /// Per-owner live current-buffer id cell (`0` = none), updated exclusively
    /// by `set_current_id` so the cold `quit_pending()` slow path reads the
    /// active owner's live current buffer without caching or aliasing
    /// `&mut BufferManager`.
    current_id_shared: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Zero means there is no current buffer; real ids begin at one.
    current_raw: u64,
    /// Points into a stable live-buffer allocation, or is null for no selection.
    current_ptr: Option<NonNull<Buffer>>,
    backing: BufferBacking,
}
#[cfg(any(test, feature = "test-support"))]
/// A current-buffer selection and a stable view of editor buffer storage.
///
/// A runtime World owns the storage allocation. Standalone managers and
/// detached clones own their storage here; cloning always copies buffers.
/// No second mutable view or thread-switch authority is created by this type.
#[repr(C)]
pub struct BufferManager {
    pub(crate) storage_ptr: NonNull<BufferStorage>,
    /// Written only by `set_current_id`, along with `current_id_shared`,
    /// `current_raw`, and `current_ptr`.
    current_nz: Option<std::num::NonZeroU64>,
    /// Per-owner live current-buffer id cell (`0` = none), updated exclusively
    /// by `set_current_id` (#18052 r9 Item 1).
    current_id_shared: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Zero means there is no current buffer; real ids begin at one.
    pub(crate) current_raw: u64,
    /// Points into a stable live-buffer allocation, or is null for no selection.
    current_ptr: Option<NonNull<Buffer>>,
    pub(crate) backing: BufferBacking,
}

/// Plain-data projection of `BufferBacking` for the moved storage tests
/// (VIS read arm, lead #1052).  The backing enum itself carries owned
/// storage handles, so the tests classify it through this copy-only view;
/// the exhaustive match below forces a future backing variant to update it.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferBackingKindForTest {
    Standalone,
    LeasedAttached,
    LeasedDetached,
}

#[cfg(any(test, feature = "test-support"))]
impl BufferManager {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Address of the manager's storage allocation (VIS read arm, lead
    /// #1052): a plain scalar for the identity assertions, never the
    /// `NonNull` handle.
    pub(crate) fn storage_address_for_test(&self) -> usize {
        self.storage_ptr.as_ptr() as usize
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied raw current-buffer id (VIS read arm, lead #1052).
    pub(crate) fn current_raw_for_test(&self) -> u64 {
        self.current_raw
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    /// Copied backing classification (VIS read arm, lead #1052).
    pub(crate) fn backing_kind_for_test(&self) -> BufferBackingKindForTest {
        match &self.backing {
            BufferBacking::Standalone(_) => BufferBackingKindForTest::Standalone,
            BufferBacking::Leased { detached: None, .. } => {
                BufferBackingKindForTest::LeasedAttached
            }
            BufferBacking::Leased {
                detached: Some(_), ..
            } => BufferBackingKindForTest::LeasedDetached,
        }
    }
}

/// Stable editor-owned storage behind a BufferManager view.
///
/// This type is public solely as the smart-pointer Deref target. Its only
/// public field preserves BufferManager's existing default-slot API. Mutable
/// access is a short manager phase, never an aggregate World borrow.
#[doc(hidden)]
pub struct BufferStorage {
    // Dense-id slab (was FxHashMap, before that SipHash): `buffers` is looked
    // up on the hot buffer-local access/bind path (specbind, get_buffer_local)
    // and by every `current_buffer()`, so the lookup is an index, not a probe.
    buffers: LiveBuffers,
    /// Killed buffer objects. GNU does not destroy the Lisp buffer object;
    /// it makes `BUFFER_LIVE_P` false while keeping slots like
    /// `last_name` and `filename` queryable.
    dead_buffers: FxHashMap<BufferId, Buffer>,
    buffer_order: Vec<BufferId>,
    next_id: u64,
    labeled_restrictions: FxHashMap<BufferId, Vec<LabeledRestriction>>,
    default_text_backend_kind: ImplementedBufferTextBackendKind,
    /// Global default values for `BUFFER_OBJFWD` slots. Mirrors GNU's
    /// `buffer_defaults` (`buffer.c:84-90`), which is itself a
    /// sentinel `struct buffer` whose fields hold the global default
    /// for every per-buffer variable. Reads of a conditional slot
    /// (`local_flags_idx >= 0`) fall through here when the per-buffer
    /// `Buffer::local_flags` bit is clear; `setq-default` writes
    /// here directly. Phase 10D wires this in.
    pub buffer_defaults: [neovm_value::value::Value; BUFFER_SLOT_COUNT],
    /// The editor's ONE saved point-before-command-or-undo (GNU's
    /// `point_before_last_command_or_undo` / `buffer_before_last_command_or_undo`,
    /// src/keyboard.c:232-233).  Every buffer this manager creates is handed a
    /// clone, which is why saving a point in one buffer supersedes the point
    /// saved in every other one -- see [`SavedPointBeforeCommand`].
    saved_point_before_command: SavedPointBeforeCommand,
    // Native links exist only while an owned cursor observes this storage.
    // Keep cold observer state after the existing fields: shipping codegen
    // gates verify that hot default-slot displacements remain unchanged.
    buffer_order_observer: Option<Weak<RefCell<BufferListLinks>>>,
    /// Host mirrors a switch owes beyond the two buffers it compares: set
    /// when a buffer became current with no buffer left behind outside the
    /// Context seam ([`BufferManagerMut::adopt_current_buffer`] from none),
    /// whose previous bindings a mirror may still show. The next
    /// `switch_current_with_recording` hands them out and clears them; an
    /// adoption onto the buffer already current owes them again.
    ///
    /// The debt belongs to a selection, but it lives here on the storage
    /// every owner shares, because the selection sits in the pinned
    /// `BufferManager` layout (lead #22357 N2). Another owner's switch may
    /// therefore take it. That is safe: an owner resuming republishes every
    /// host mirror (`resume_owner`), so the adopting owner owes nothing once
    /// another owner has run.
    host_mirrors_owed: HostMirrorMask,
    /// Install-time value of every slot, materialized once per storage,
    /// apart from `buffer_defaults`. A new buffer starts from a copy, so
    /// creating one computes no default (no cwd lookup, no string
    /// allocation); the always-local slots keep these, as GNU's
    /// `reset_buffer_local_variables` gives every buffer the one
    /// `QSFundamental` mode name (`buffer.c:1146`). GC-rooted with
    /// `buffer_defaults`.
    slot_seeds: [neovm_value::value::Value; BUFFER_SLOT_COUNT],
    /// GNU `Vminibuffer_list` (`src/minibuf.c:47`): the buffer serving each
    /// minibuffer depth, by identity. Not dumped: GNU clears the list after
    /// a pdump load (`init_minibuf_once_for_pdumper`, `src/minibuf.c:2275`),
    /// and the next `get_minibuffer` adopts the dumped ` *Minibuf-N*` by
    /// name.
    minibuffer_pool: MinibufferPool,
    /// Killed buffers currently armed as GC ephemerons. Records stay in
    /// `dead_buffers` so Lisp accessors resolve during a concurrent mark;
    /// only armed ids are skipped by the ordinary root walk.
    armed_killed_buffers: rustc_hash::FxHashSet<BufferId>,
    /// Live buffers in [`BufferListing::DelistedForKill`]: absent from
    /// `buffer_order` and skipped by name lookup and list fallbacks. Empty
    /// outside a `kill-buffer` call, except after a signal in its last window
    /// repair, which leaves the buffer live and unlisted as in GNU.
    delisted_for_kill: Vec<BufferId>,
}

/// Cold ownership is separate from the common hot storage pointer.
///
/// `Leased` carries the two World-backed states as one variant: a live
/// World view (`detached: None`) and a detached clone with its own
/// storage copy (`detached: Some`). The lease is the evaluator's opaque
/// [`ColdWorldLease`] — allocation lifetime only; edit never sees the
/// World.
#[deny(clippy::wildcard_enum_match_arm)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum BufferBacking {
    Standalone(Box<UnsafeCell<BufferStorage>>),
    Leased {
        lease: ColdWorldLease,
        detached: Option<Box<UnsafeCell<BufferStorage>>>,
    },
}
// The pre-`ColdWorldLease` three-variant enum measured 24 bytes (3 words,
// niche-packed) on 6bfd9a2ea7; the erased-lease restructure must not grow
// `BufferManager` (and therefore `Context`, pinned by context_layout_test).
static_assertions::assert_eq_size!(BufferBacking, [usize; 3]);

/// Owner-private selection transported only during closed World construction.
#[derive(Debug)]
#[doc(hidden)]
pub struct BufferSelection {
    current: Option<BufferId>,
    owner: PhantomData<*const ()>,
}

impl BufferSelection {
    /// A further owner's selection over an existing World's buffers (a Green
    /// Lisp thread), starting in CURRENT.
    #[doc(hidden)]
    pub fn for_owner(current: Option<BufferId>) -> Self {
        Self {
            current,
            owner: PhantomData,
        }
    }
}

/// Owned construction payload; cannot contain a borrowed World view.
/// Only consuming conversion exposes its parts to the World constructor.
#[derive(Debug)]
#[doc(hidden)]
pub struct OwnedBufferStorageParts {
    storage: Box<UnsafeCell<BufferStorage>>,
    selection: BufferSelection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[doc(hidden)]
pub enum BufferStorageOwnershipError {
    #[error("a World-backed buffer view cannot surrender its World allocation")]
    WorldBacked,
    #[error("a detached buffer clone must retain its originating World lease")]
    DetachedFromWorld,
}

/// Whether a live buffer is on the buffer list (GNU `Vbuffer_alist`).
///
/// GNU `Fkill_buffer` takes the buffer off the list (`src/buffer.c:2093`)
/// before its last window repair, `replace_buffer_in_windows_safely` (2095),
/// whose `other_buffer_safely` can run Lisp and signal.  For that phase, and
/// for good if it signals, the buffer is live but unlisted: `get-buffer` no
/// longer finds it by name, `buffer-list` and `other-buffer` skip it.  GNU
/// never puts such a buffer back on the list (`record_buffer`,
/// `src/buffer.c:2205-2222`, expects an entry to exist).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferListing {
    /// On the buffer list: the state of every live buffer outside a kill.
    Listed,
    /// Taken off the buffer list by `kill-buffer` ahead of retirement.
    DelistedForKill,
}

/// Hook policy for newly created buffers (GNU `Fget_buffer_create`'s
/// `INHIBIT-BUFFER-HOOKS` argument, `src/buffer.c:568-595`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferCreationHooks {
    Enabled,
    Inhibited,
}

/// Outcome of looking up or creating a live buffer by name (GNU
/// `Fget_buffer_create`, `src/buffer.c:568-595`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferAcquisition {
    /// A live buffer with this name already existed and was reused.
    Reused(BufferId),
    /// No live buffer had this name, so a new buffer was allocated.
    Created(BufferId),
}

impl BufferAcquisition {
    #[inline]
    pub const fn id(self) -> BufferId {
        match self {
            Self::Reused(id) | Self::Created(id) => id,
        }
    }

    #[inline]
    pub const fn was_created(self) -> bool {
        matches!(self, Self::Created(_))
    }
}

impl OwnedBufferStorageParts {
    #[doc(hidden)]
    pub fn into_parts(self) -> (Box<UnsafeCell<BufferStorage>>, BufferSelection) {
        (self.storage, self.selection)
    }
}

impl TryFrom<BufferManager> for OwnedBufferStorageParts {
    type Error = BufferStorageOwnershipError;

    fn try_from(manager: BufferManager) -> Result<Self, Self::Error> {
        match manager {
            BufferManager {
                backing: BufferBacking::Standalone(storage),
                current_nz,
                ..
            } => Ok(Self {
                storage,
                selection: BufferSelection {
                    current: current_nz.map(|nz| BufferId(nz.get())),
                    owner: PhantomData,
                },
            }),
            BufferManager {
                backing: BufferBacking::Leased { detached: None, .. },
                ..
            } => Err(BufferStorageOwnershipError::WorldBacked),
            BufferManager {
                backing:
                    BufferBacking::Leased {
                        detached: Some(_), ..
                    },
                ..
            } => Err(BufferStorageOwnershipError::DetachedFromWorld),
        }
    }
}

impl From<OwnedBufferStorageParts> for BufferManager {
    fn from(parts: OwnedBufferStorageParts) -> Self {
        let (storage, selection) = parts.into_parts();
        // SAFETY: UnsafeCell::get addresses the live owned Box payload; it
        // cannot be null and backing retains this same allocation.
        let storage_ptr = unsafe { NonNull::new_unchecked(storage.get()) };
        let mut manager = Self {
            storage_ptr,
            current_nz: None,
            current_id_shared: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            current_raw: 0,
            current_ptr: None,
            backing: BufferBacking::Standalone(storage),
        };
        manager.set_current_id(selection.current);
        manager
    }
}

static_assertions::assert_not_impl_any!(OwnedBufferStorageParts: Send, Sync, Clone);
static_assertions::assert_impl_all!(BufferCreationHooks: Send, Sync, fmt::Debug, Copy);
static_assertions::assert_impl_all!(OwnedBufferStorageParts: fmt::Debug);
static_assertions::assert_impl_all!(BufferStorageOwnershipError: Send, Sync, fmt::Debug, std::error::Error);

static_assertions::assert_not_impl_any!(BufferManager: Send, Sync);
static_assertions::assert_not_impl_any!(BufferStorage: Send, Sync);
static_assertions::assert_not_impl_any!(BufferBacking: Send, Sync);
static_assertions::assert_not_impl_any!(BufferSelection: Send, Sync);
static_assertions::assert_impl_all!(BufferManager: fmt::Debug);
static_assertions::assert_impl_all!(BufferStorage: fmt::Debug);
static_assertions::assert_impl_all!(BufferSelection: fmt::Debug);
const _: () = assert!(std::mem::offset_of!(BufferManager, storage_ptr) == 0);
const _: () = assert!(std::mem::offset_of!(BufferManager, current_raw) == 24);
static_assertions::assert_eq_size!(BufferManager, [usize; 8]);

impl fmt::Debug for BufferManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferManager")
            .field("storage", &self.storage_ptr)
            .field("current", &self.current_id_opt())
            .field("backing", &self.backing)
            .finish()
    }
}

impl fmt::Debug for BufferStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferStorage")
            .field("live_buffers", &self.buffers.len())
            .field("dead_buffers", &self.dead_buffers.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for BufferBacking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Standalone(_) => f.write_str("Standalone"),
            Self::Leased { detached: None, .. } => f.write_str("World"),
            Self::Leased {
                detached: Some(_), ..
            } => f.write_str("DetachedClone"),
        }
    }
}

impl Deref for BufferManager {
    type Target = BufferStorage;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        // SAFETY: closed construction derives this pointer from a stable
        // UnsafeCell allocation retained by backing. No second runtime view
        // exists, and this shared phase is bounded by the manager borrow.
        unsafe { self.storage_ptr.as_ref() }
    }
}

impl BufferStorage {
    /// Read-only lookup of a live buffer for the cold live quit-poll hook
    /// (`neovm-eval`, #18052 r9 Item 1).
    #[doc(hidden)]
    #[inline]
    pub fn buffer_for_quit_poll(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(&id)
    }
    /// O(buffers) identities covered by the ordinary native root walk, with
    /// no interval enumeration. Killed buffers never supply this proof.
    #[doc(hidden)]
    pub fn live_text_property_table_identities(&self) -> impl Iterator<Item = usize> + '_ {
        self.buffers
            .values()
            .map(|buffer| buffer.text.text_property_table_identity())
    }

    #[inline]
    fn observe_buffer_order(&mut self, change: BufferOrderChange) {
        if self.buffer_order_observer.is_some() {
            self.observe_buffer_order_active(change);
        }
    }

    #[cold]
    #[inline(never)]
    fn observe_buffer_order_active(&mut self, change: BufferOrderChange) {
        if let Some(links) = self.buffer_order_observer.as_ref().and_then(Weak::upgrade) {
            links.borrow_mut().apply(change);
        } else {
            self.buffer_order_observer = None;
        }
    }

    fn create_buffer(
        &mut self,
        current: Option<BufferId>,
        name: &str,
        hooks: BufferCreationHooks,
    ) -> BufferId {
        let id = BufferId(self.next_id);
        self.next_id += 1;
        let name_value = Value::string(name);
        let mut buf = Buffer::new_with_slot_seeds(
            id,
            name_value,
            self.default_text_backend_kind,
            self.saved_point_before_command.clone(),
            self.slot_seeds,
        );
        buf.set_last_name_value(name_value);
        // Phase 10D: seed every conditional slot from
        // `BufferManager::buffer_defaults` so a buffer created
        // *after* a `setq-default`/`set-default` observes the live
        // global default rather than the static `BufferSlotInfo`
        // seed. Always-local slots (-1) keep their per-buffer
        // initial value from `slot_seeds`.
        for info in BUFFER_SLOT_INFO {
            if info.local_flags_idx >= 0 {
                buf.slots[info.offset.index()] = self.buffer_defaults[info.offset.index()];
            }
        }
        buf.inhibit_buffer_hooks = match hooks {
            BufferCreationHooks::Enabled => false,
            BufferCreationHooks::Inhibited => true,
        };
        if let Some(default_directory) = current
            .and_then(|current| self.buffers.get(&current))
            .and_then(|current| current.buffer_local_value("default-directory"))
        {
            buf.set_buffer_local("default-directory", default_directory);
        }
        // GNU buffer.c:667 — buffers whose names start with a space have
        // undo recording disabled by default.
        if name.starts_with(' ') {
            buf.set_buffer_local(BUFFER_UNDO_LIST_NAME, neovm_value::value::Value::T);
        }
        self.buffers.insert(id, buf);
        self.buffer_order.push(id);
        self.observe_buffer_order(BufferOrderChange::Append(id));
        id
    }

    fn clone_storage(&self) -> Self {
        Self {
            buffers: self.buffers.clone(),
            dead_buffers: self.dead_buffers.clone(),
            buffer_order: self.buffer_order.clone(),
            buffer_order_observer: None,
            host_mirrors_owed: self.host_mirrors_owed,
            next_id: self.next_id,
            labeled_restrictions: self.labeled_restrictions.clone(),
            default_text_backend_kind: self.default_text_backend_kind,
            buffer_defaults: self.buffer_defaults,
            saved_point_before_command: self.saved_point_before_command.clone(),
            slot_seeds: self.slot_seeds,
            minibuffer_pool: self.minibuffer_pool.clone(),
            armed_killed_buffers: rustc_hash::FxHashSet::default(),
            delisted_for_kill: self.delisted_for_kill.clone(),
        }
    }
}

impl Clone for BufferManager {
    /// Deep-copy buffer storage and rebuild the independent selection.
    ///
    /// A World lease retains allocations, not GC reachability. A clone that
    /// can cross collection must publish its own copied Values with the
    /// existing explicit root API and refresh that publication after mutation.
    #[cold]
    fn clone(&self) -> Self {
        let storage = Box::new(UnsafeCell::new(self.deref().clone_storage()));
        // SAFETY: UnsafeCell::get points into this live Box allocation.
        let storage_ptr = unsafe { NonNull::new_unchecked(storage.get()) };
        let backing = match &self.backing {
            BufferBacking::Standalone(_) => BufferBacking::Standalone(storage),
            // A clone always detaches: it owns its own storage copy, while
            // the lease keeps the originating World's allocation alive.
            BufferBacking::Leased { lease, .. } => BufferBacking::Leased {
                lease: lease.duplicate_for_view(),
                detached: Some(storage),
            },
        };
        let mut clone = Self {
            storage_ptr,
            current_nz: None,
            current_id_shared: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            current_raw: 0,
            current_ptr: None,
            backing,
        };
        clone.set_current_id(self.current_id_opt());
        clone
    }
}

#[derive(Clone)]
struct TextPropertyUndoRun {
    range: CharRange,
    source_range: CharRange,
    plist: Vec<(Value, Value)>,
}

impl TextPropertyUndoRun {
    fn covers_full_source_range(&self) -> bool {
        self.range == self.source_range
    }
}

struct TextPropertyUndoEntry {
    name: Value,
    old_value: Value,
    range: CharRange,
}

impl TextPropertyUndoEntry {
    fn new(name: Value, old_value: Value, range: CharRange) -> Self {
        Self {
            name,
            old_value,
            range,
        }
    }
}

fn plist_get_eq(plist: &[(Value, Value)], name: Value) -> Option<Value> {
    plist
        .iter()
        .find(|(prop, _)| eq_value(prop, &name))
        .map(|(_, value)| *value)
}

fn buffer_text_property_undo_runs(
    buf: &Buffer,
    byte_range: EmacsByteRange,
) -> Vec<TextPropertyUndoRun> {
    if byte_range.is_empty() {
        return Vec::new();
    }
    if undo::undo_list_is_disabled(&buf.get_undo_list()) {
        return Vec::new();
    }

    let changed_range = CharRange::new(
        buf.text.emacs_byte_pos_to_char_pos(byte_range.start()),
        buf.text.emacs_byte_pos_to_char_pos(byte_range.end()),
    );
    if changed_range.is_empty() {
        return Vec::new();
    }

    let mut runs = Vec::new();
    let mut cursor = changed_range.start();
    let _ = buf
        .text
        .text_props_try_for_each_interval_in_emacs_byte_range(byte_range, |source_range, plist| {
            let clipped_range = CharRange::new(
                source_range.start().max(changed_range.start()),
                source_range.end().min(changed_range.end()),
            );
            if clipped_range.is_empty() {
                return Ok::<(), ()>(());
            }
            if cursor < clipped_range.start() {
                runs.push(TextPropertyUndoRun {
                    range: CharRange::new(cursor, clipped_range.start()),
                    source_range: CharRange::new(cursor, clipped_range.start()),
                    plist: Vec::new(),
                });
            }
            runs.push(TextPropertyUndoRun {
                range: clipped_range,
                source_range,
                plist: plist.to_vec(),
            });
            cursor = clipped_range.end();
            Ok(())
        });
    if cursor < changed_range.end() {
        runs.push(TextPropertyUndoRun {
            range: CharRange::new(cursor, changed_range.end()),
            source_range: CharRange::new(cursor, changed_range.end()),
            plist: Vec::new(),
        });
    }
    runs
}

fn record_text_property_first_change(buf: &mut Buffer, undo_list: &mut Value) {
    // GNU `record_property_change` (undo.c:241) calls `record_first_change`
    // whenever `MODIFF <= SAVE_MODIFF` — the same clean->modified re-arm rule as
    // `record_point`.  Gate purely on the modified-tick comparison so the
    // sentinel is re-emitted after every `(set-buffer-modified-p nil)`.
    if undo::undo_list_is_disabled(undo_list) {
        return;
    }
    if buf.modified_tick() > buf.save_modified_tick() {
        return;
    }
    undo::undo_list_record_first_change(undo_list, buf.first_change_modtime());
    buf.undo_state.set_recorded_first_change(true);
}

fn record_buffer_text_property_undo_entries(buf: &mut Buffer, entries: Vec<TextPropertyUndoEntry>) {
    if entries.is_empty() {
        return;
    }
    let mut ul = buf.get_undo_list();
    if undo::undo_list_is_disabled(&ul) {
        return;
    }
    record_text_property_first_change(buf, &mut ul);
    for entry in entries {
        undo::undo_list_record_property_change(&mut ul, entry.name, entry.old_value, entry.range);
    }
    buf.set_undo_list(ul);
}

fn text_properties_set_undo_entries(
    buf: &Buffer,
    byte_range: EmacsByteRange,
    plist: &[(Value, Value)],
) -> Vec<TextPropertyUndoEntry> {
    let mut entries = Vec::new();
    for run in buffer_text_property_undo_runs(buf, byte_range) {
        // GNU's set_text_properties_1 calls split_interval_right/left without
        // copying properties into the changed split interval except for the
        // untouched remainder.  Therefore set_properties sees a nil old plist
        // for partial source intervals and records nil in undo.
        let old_plist: &[(Value, Value)] = if run.covers_full_source_range() {
            &run.plist
        } else {
            &[]
        };
        for (old_name, old_value) in old_plist {
            match plist_get_eq(plist, *old_name) {
                Some(new_value) if eq_value(&new_value, old_value) => {}
                _ => entries.push(TextPropertyUndoEntry::new(*old_name, *old_value, run.range)),
            }
        }
        for (new_name, _) in plist {
            if plist_get_eq(old_plist, *new_name).is_none() {
                entries.push(TextPropertyUndoEntry::new(*new_name, Value::NIL, run.range));
            }
        }
    }
    entries
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) enum BufferSwapTextError {
    DeadBuffer,
    IndirectBuffer,
    HasIndirectBuffers,
}

impl BufferSwapTextError {
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::DeadBuffer => "Cannot swap a dead buffer's text",
            Self::IndirectBuffer => "Cannot swap indirect buffers's text",
            Self::HasIndirectBuffers => "One of the buffers to swap has indirect buffers",
        }
    }
}

impl BufferManager {
    #[inline(always)]
    fn storage_mut(&mut self) -> &mut BufferStorage {
        // SAFETY: backing retains the stable allocation and construction
        // installs one manager view. This exclusive manager phase grants
        // mutable storage access; no aggregate World reference is formed.
        unsafe { self.storage_ptr.as_mut() }
    }

    /// Reinitialize a minimal runtime without detaching its World allocation.
    /// This cold constructor phase runs before Lisp or manager views escape.
    #[cfg(any(test, feature = "test-support"))]
    #[cold]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn reset_for_minimal_runtime(&mut self) {
        let (storage, selection) = Self::new_world_parts().into_parts();
        // Retire the designator before assignment drops the former slab.
        self.set_current_id(None);
        *self.storage_mut() = (*storage).into_inner();
        self.set_current_id(selection.current);
    }

    /// Mutable access to only the global default slots.
    ///
    /// A whole mutable BufferStorage reference is intentionally private:
    /// replacing its slab would invalidate this manager's private selection.
    #[inline]
    pub fn buffer_defaults_mut(&mut self) -> &mut [Value; BUFFER_SLOT_COUNT] {
        &mut self.storage_mut().buffer_defaults
    }

    fn with_owned_storage(storage: BufferStorage) -> Self {
        let storage = Box::new(UnsafeCell::new(storage));
        // SAFETY: UnsafeCell::get points into this live Box allocation.
        let storage_ptr = unsafe { NonNull::new_unchecked(storage.get()) };
        Self {
            storage_ptr,
            current_nz: None,
            current_id_shared: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            current_raw: 0,
            current_ptr: None,
            backing: BufferBacking::Standalone(storage),
        }
    }

    /// Consume independent storage at the closed World construction boundary.
    /// An installed World view cannot surrender another owner's allocation.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn into_world_parts(
        self,
    ) -> Result<(Box<UnsafeCell<BufferStorage>>, BufferSelection), Self> {
        match self {
            Self {
                backing: BufferBacking::Standalone(storage),
                current_nz,
                ..
            } => Ok((
                storage,
                BufferSelection {
                    current: current_nz.map(|nz| BufferId(nz.get())),
                    owner: PhantomData,
                },
            )),
            retained_view @ Self {
                backing: BufferBacking::Leased { .. },
                ..
            } => Err(retained_view),
        }
    }

    /// Install the sole runtime view of this World's buffer allocation.
    ///
    /// # Safety
    /// `storage_ptr` must originate from the UnsafeCell allocation owned by
    /// `lease`, with no other mutable manager view. The constructing owner
    /// must remain the only mutator. The lease must retain that same World.
    #[doc(hidden)]
    pub unsafe fn from_world_parts(
        storage_ptr: NonNull<BufferStorage>,
        selection: BufferSelection,
        lease: ColdWorldLease,
    ) -> Self {
        let mut manager = Self {
            storage_ptr,
            current_nz: None,
            current_id_shared: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            current_raw: 0,
            current_ptr: None,
            backing: BufferBacking::Leased {
                lease,
                detached: None,
            },
        };
        manager.set_current_id(selection.current);
        manager
    }

    /// Create a new `BufferManager` pre-populated with a `*scratch*` buffer.
    pub fn new() -> Self {
        Self::new_world_parts().into()
    }

    /// Infallible standalone construction for a new runtime World.
    #[doc(hidden)]
    pub fn new_world_parts() -> OwnedBufferStorageParts {
        // Phase 10D: seed `buffer_defaults` from `BUFFER_SLOT_INFO`,
        // mirroring GNU `init_buffer_once` which materializes
        // `buffer_defaults` from the per-slot `default` literals
        // (`buffer.c:4828-4889`). Slots that are not in
        // BUFFER_SLOT_INFO start as `Value::NIL`.
        let slot_seeds = materialize_slot_defaults();
        let mut storage = BufferStorage {
            buffers: LiveBuffers::default(),
            dead_buffers: FxHashMap::default(),
            buffer_order: Vec::new(),
            buffer_order_observer: None,
            host_mirrors_owed: HostMirrorMask::EMPTY,
            next_id: 1,
            labeled_restrictions: FxHashMap::default(),
            default_text_backend_kind: ImplementedBufferTextBackendKind::GAP_BUFFER,
            // Separate materialization with GNU `buffer_defaults` semantics
            // (`mode-name` and `default-directory` default to `nil`).
            buffer_defaults: materialize_buffer_defaults(),
            saved_point_before_command: SavedPointBeforeCommand::new_editor_global(),
            slot_seeds,
            minibuffer_pool: MinibufferPool::default(),
            armed_killed_buffers: rustc_hash::FxHashSet::default(),
            delisted_for_kill: Vec::new(),
        };
        let scratch = storage.create_buffer(None, "*scratch*", BufferCreationHooks::Enabled);
        if let Some(buf) = storage.buffers.get_mut(&scratch) {
            buf.set_last_name_value(neovm_value::value::Value::NIL);
        }
        // This first buffer is already the sole ordering entry.
        OwnedBufferStorageParts {
            storage: Box::new(UnsafeCell::new(storage)),
            selection: BufferSelection {
                current: Some(scratch),
                owner: PhantomData,
            },
        }
    }

    /// Allocate a new buffer with the given name and return its id.
    pub fn create_buffer(&mut self, name: &str) -> BufferId {
        self.create_buffer_with_hook_inhibition(name, false)
    }

    /// GNU `Fget_buffer_create (NAME, Qnil)` (`src/buffer.c:568-595`): return
    /// the existing live buffer with `name`, or allocate a new one. Preserves
    /// Emacs's unique-live-buffer-name invariant.
    pub fn get_or_create_buffer(&mut self, name: &str) -> BufferId {
        self.get_or_create_buffer_with_hooks(name, BufferCreationHooks::Enabled)
            .id()
    }

    /// GNU `Fget_buffer_create (NAME, INHIBIT-BUFFER-HOOKS)`: return the
    /// existing live buffer with `name`, or allocate a new one with the
    /// requested hook policy, distinguishing reuse from creation.
    pub fn get_or_create_buffer_with_hooks(
        &mut self,
        name: &str,
        hooks: BufferCreationHooks,
    ) -> BufferAcquisition {
        if let Some(id) = self.find_buffer_by_name(name) {
            return BufferAcquisition::Reused(id);
        }
        let current = self.current_id_opt();
        let id = self.storage_mut().create_buffer(current, name, hooks);
        BufferAcquisition::Created(id)
    }

    /// GNU `get_minibuffer (DEPTH)` (`src/minibuf.c:1031-1066`): the buffer
    /// serving DEPTH. A live buffer already in the slot is reused; otherwise
    /// the buffer named ` *Minibuf-DEPTH*` is looked up or created
    /// (`Fget_buffer_create`) and installed in the slot.
    pub fn acquire_minibuffer(&mut self, depth: MinibufferDepth) -> MinibufferAcquisition {
        if let Some(buffer) = self
            .minibuffer_pool
            .slot(depth)
            .filter(|buffer| self.buffers.contains_key(buffer))
        {
            return MinibufferAcquisition::Reused(PooledMinibuffer::new(depth, buffer));
        }
        let name = depth.buffer_name();
        let buffer = self.get_or_create_buffer(&name);
        MinibufferAcquisition::Installed(self.storage_mut().minibuffer_pool.install(depth, buffer))
    }

    /// The minibuffer a new mini-window shows: GNU `make_frame` and
    /// `make_minibuffer_frame`'s `NILP (Vminibuffer_list) ? get_minibuffer
    /// (0) : Fcar (Vminibuffer_list)` (`src/frame.c:1293-1298, 1395-1399`).
    /// An existing ` *Minibuf-0*` is taken as is, without the reset a reuse
    /// through `get_minibuffer` performs. Where GNU would take a killed
    /// ` *Minibuf-0*` from the list, a live replacement is installed instead,
    /// so a window never shows a dead buffer.
    pub fn inactive_minibuffer(&mut self) -> PooledMinibuffer {
        let depth = MinibufferDepth::INACTIVE;
        match self
            .minibuffer_pool
            .slot(depth)
            .filter(|buffer| self.buffers.contains_key(buffer))
        {
            Some(buffer) => PooledMinibuffer::new(depth, buffer),
            None => self.acquire_minibuffer(depth).minibuffer(),
        }
    }

    /// Install BUFFER as DEPTH's minibuffer: a test fixture standing in for
    /// `get_minibuffer` on a buffer the test built itself.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn install_minibuffer_for_test(
        &mut self,
        depth: MinibufferDepth,
        buffer: BufferId,
    ) -> PooledMinibuffer {
        // One buffer serves one depth. A fixture that hands the pool a buffer
        // it already holds elsewhere (typically ` *Minibuf-0*` for a depth-1
        // session) builds a state `get_minibuffer` never would.
        let held = self.minibuffer_pool.depth_of(buffer);
        assert!(
            held.is_none_or(|held| held == depth),
            "fixture buffer {buffer:?} already serves minibuffer depth {held:?}, not {depth:?}"
        );
        self.storage_mut().minibuffer_pool.install(depth, buffer)
    }

    /// GNU `this_minibuffer_depth` (`src/minibuf.c:457-470`): the active
    /// session BUFFER serves, at a depth in `1..=innermost`.
    pub fn active_minibuffer(
        &self,
        buffer: BufferId,
        innermost: MinibufferDepth,
    ) -> Option<PooledMinibuffer> {
        self.minibuffer_pool
            .active_depth_of(buffer, innermost)
            .map(|depth| PooledMinibuffer::new(depth, buffer))
    }

    /// GNU `live_minibuffer_p` (`src/minibuf.c:387-400`): BUFFER serves an
    /// active depth. ` *Minibuf-0*` is never live, even if it also fills an
    /// active slot.
    pub fn is_live_minibuffer(&self, buffer: BufferId, innermost: MinibufferDepth) -> bool {
        self.minibuffer_pool.slot(MinibufferDepth::INACTIVE) != Some(buffer)
            && self.active_minibuffer(buffer, innermost).is_some()
    }

    /// `(nth DEPTH Vminibuffer_list)`: the buffer in DEPTH's slot, live or
    /// killed, if the pool has reached that depth.
    pub fn minibuffer_at(&self, depth: MinibufferDepth) -> Option<PooledMinibuffer> {
        self.minibuffer_pool
            .slot(depth)
            .map(|buffer| PooledMinibuffer::new(depth, buffer))
    }

    /// `(memq BUFFER Vminibuffer_list)`: the depth BUFFER serves, if it is a
    /// minibuffer. Membership is by identity, so a renamed minibuffer stays
    /// one and a buffer merely named ` *Minibuf-N*` is not.
    pub fn pooled_minibuffer(&self, buffer: BufferId) -> Option<PooledMinibuffer> {
        self.minibuffer_pool
            .depth_of(buffer)
            .map(|depth| PooledMinibuffer::new(depth, buffer))
    }

    /// Allocate a new buffer with the given name and hook-inhibition state.
    pub fn create_buffer_with_hook_inhibition(
        &mut self,
        name: &str,
        inhibit_buffer_hooks: bool,
    ) -> BufferId {
        let current = self.current_id_opt();
        let hooks = if inhibit_buffer_hooks {
            BufferCreationHooks::Inhibited
        } else {
            BufferCreationHooks::Enabled
        };
        self.storage_mut().create_buffer(current, name, hooks)
    }

    pub fn default_text_backend_kind(&self) -> BufferTextBackendKind {
        self.default_text_backend_kind.public_kind()
    }

    #[doc(hidden)]
    pub fn implemented_default_text_backend_kind(&self) -> ImplementedBufferTextBackendKind {
        self.default_text_backend_kind
    }

    #[doc(hidden)]
    pub fn set_default_text_backend_kind(&mut self, kind: ImplementedBufferTextBackendKind) {
        self.storage_mut().default_text_backend_kind = kind;
    }

    fn has_indirect_buffers(&self, id: BufferId) -> bool {
        self.buffers
            .values()
            .any(|buffer| buffer.base_buffer == Some(id))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn swap_buffer_text(
        &mut self,
        current_id: BufferId,
        other_id: BufferId,
    ) -> Result<(), BufferSwapTextError> {
        let Some(current) = self.buffers.get(&current_id) else {
            return Err(BufferSwapTextError::DeadBuffer);
        };
        let Some(other) = self.buffers.get(&other_id) else {
            return Err(BufferSwapTextError::DeadBuffer);
        };

        if current.base_buffer.is_some() || other.base_buffer.is_some() {
            return Err(BufferSwapTextError::IndirectBuffer);
        }
        if self.has_indirect_buffers(current_id) || self.has_indirect_buffers(other_id) {
            return Err(BufferSwapTextError::HasIndirectBuffers);
        }

        if current_id == other_id {
            self.storage_mut()
                .buffers
                .get_mut(&current_id)
                .ok_or(BufferSwapTextError::DeadBuffer)?
                .note_buffer_swap_text_self();
            let _ = self.record_buffer_state_markers(current_id);
            return Ok(());
        }

        let selected = self.current_id_opt();
        if selected == Some(current_id) {
            self.set_current_id(None);
        }
        let mut current = self
            .storage_mut()
            .buffers
            .remove(&current_id)
            .ok_or(BufferSwapTextError::DeadBuffer)?;
        {
            let other = self
                .storage_mut()
                .buffers
                .get_mut(&other_id)
                .ok_or(BufferSwapTextError::DeadBuffer)?;
            current.swap_owned_text_state_with(other);
            current
                .text
                .retarget_markers_for_buffer_swap(other_id, current_id);
            other
                .text
                .retarget_markers_for_buffer_swap(current_id, other_id);
            current
                .overlays
                .retarget_buffer_for_swap(other_id, current_id);
            other
                .overlays
                .retarget_buffer_for_swap(current_id, other_id);
            current.text.record_char_modification(1);
            other.text.record_char_modification(1);
            current.increment_overlay_modified_tick();
            other.increment_overlay_modified_tick();
        }
        self.storage_mut().buffers.insert(current_id, current);
        self.set_current_id(selected);
        let _ = self.record_buffer_state_markers(current_id);
        let _ = self.record_buffer_state_markers(other_id);
        Ok(())
    }

    /// Point an indirect buffer's visited-file modtime slot at its base's, the
    /// `b->base_buffer` dereference in GNU `record_first_change`
    /// (`src/undo.c:213-214`), and clear the indirect buffer's own modtime the
    /// way `reset_buffer` does (`src/buffer.c:1092-1093`).
    ///
    /// Both buffers are looked up in `self.buffers` here on purpose: a `Buffer`
    /// clone carries a *copy* of the modtime cell (see
    /// `VisitedFileModtimeSlot`'s `Clone`), so linking through a clone would
    /// freeze the indirect buffer's view of its base.  The same trap already
    /// applies to `text` and `undo_state` in [`Self::from_dump`].
    fn link_indirect_visited_file_modtime(&mut self, indirect_id: BufferId, base_id: BufferId) {
        let Some(base_cell) = self
            .buffers
            .get(&base_id)
            .map(|base| base.modtime.share_own())
        else {
            return;
        };
        if let Some(indirect) = self.storage_mut().buffers.get_mut(&indirect_id) {
            indirect.modtime.reset_as_indirect_of(base_cell);
            // GNU `reset_buffer`: `b->modtime_size = -1` (`src/buffer.c:1093`).
            indirect.modtime_size = None;
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    /// Allocate a new indirect buffer that shares its root base buffer's text.
    ///
    /// This mirrors GNU Emacs's `make-indirect-buffer` C boundary:
    /// indirect buffers share the root base buffer's text object, and double
    /// indirection is flattened so every indirect points at the same root.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn create_indirect_buffer(
        &mut self,
        base_id: BufferId,
        name: &str,
        clone: bool,
    ) -> Option<BufferId> {
        self.create_indirect_buffer_with_hook_inhibition(base_id, name, clone, false)
    }

    pub(crate) fn create_indirect_buffer_with_hook_inhibition(
        &mut self,
        base_id: BufferId,
        name: &str,
        clone: bool,
        inhibit_buffer_hooks: bool,
    ) -> Option<BufferId> {
        if name.is_empty() || self.find_buffer_by_name(name).is_some() {
            return None;
        }

        let root_id = self.shared_text_root_id(base_id)?;
        let root = self.buffers.get(&root_id)?.clone();
        let shared_text = self.buffers.get(&root_id)?.text.shared_clone();

        let id = BufferId(self.next_id);
        self.storage_mut().next_id += 1;

        let root_mark = if clone {
            root.mark_emacs_byte_pos()
        } else {
            None
        };

        let mut indirect = if clone {
            let mut cloned = root.clone();
            cloned.id = id;
            cloned.overlays.retarget_buffer(root_id, id);
            cloned.set_name_value(Value::string(name));
            cloned
                .local_var_alist
                .replace_alist(clone_lisp_local_variables(
                    root.local_var_alist.as_lisp_alist(),
                ));
            // GNU `clone_per_buffer_values` copies marker-valued per-buffer
            // slots by building fresh markers owned by the new buffer.  Raw
            // marker pointers copied from the base would make the indirect
            // buffer share point/narrowing/mark state with its base.
            cloned.mark_marker = MarkerRef::NONE;
            cloned.state_markers = None;
            cloned
        } else {
            let name_value = Value::string(name);
            let mut fresh = Buffer::new(id, name_value, self.saved_point_before_command.clone());
            fresh.set_last_name_value(name_value);
            if let Some(default_directory) = self
                .current_id_opt()
                .and_then(|current| self.buffers.get(&current))
                .and_then(|current| current.buffer_local_value("default-directory"))
            {
                fresh.set_buffer_local("default-directory", default_directory);
            }
            fresh
        };

        indirect.base_buffer = Some(root_id);
        indirect.inhibit_buffer_hooks = inhibit_buffer_hooks;
        indirect.text = shared_text;
        indirect.undo_state = root.undo_state.clone();
        indirect.narrow_to_emacs_byte_range(root.accessible_emacs_byte_range());
        indirect.goto_emacs_byte_pos(root.point_emacs_byte_pos());
        indirect.set_multibyte_value(root.get_multibyte());
        indirect.autosave_modified_tick = root.autosave_modified_tick;
        // GNU `Fmake_indirect_buffer` runs `reset_buffer`, which zeros
        // `auto_save_failure_time` (`buffer.c:1104`) even when CLONE copied
        // the base buffer.
        indirect.auto_save_failure_time = 0;
        indirect.slots[BUFFER_SLOT_FILE_NAME.index()] = Value::NIL;
        if !clone {
            indirect.overlays = OverlayList::new();
            indirect.mark_marker = MarkerRef::NONE;
            /* mark_byte removed */
        }

        self.storage_mut().buffers.insert(id, indirect);
        self.storage_mut().buffer_order.push(id);
        self.storage_mut()
            .observe_buffer_order(BufferOrderChange::Append(id));
        // GNU `Fmake_indirect_buffer` runs `reset_buffer` on the new buffer,
        // which clears its own modtime (`src/buffer.c:1092-1093`) whatever
        // CLONE says -- an indirect buffer visits no file -- and sets
        // `b->base_buffer`, which is the link `record_first_change` follows.
        // Both halves are one call, and it reads the base slot out of the map
        // rather than from the `root` clone above, whose cell is a copy.
        self.link_indirect_visited_file_modtime(id, root_id);
        let _ = self.ensure_buffer_state_markers(root_id);
        let _ = self.ensure_buffer_state_markers(id);
        if let Some(mark) = root_mark {
            self.storage_mut()
                .buffers
                .get_mut(&id)?
                .set_mark_emacs_byte_pos(mark);
        }
        Some(id)
    }

    fn note_buffer_order_head(&mut self, id: BufferId) {
        if self.delisted_for_kill.contains(&id) {
            return;
        }
        self.storage_mut()
            .buffer_order
            .retain(|existing| *existing != id);
        self.storage_mut().buffer_order.insert(0, id);
        self.storage_mut()
            .observe_buffer_order(BufferOrderChange::MoveFirst(id));
    }

    /// Move a live buffer to the end of buffer-list order.
    ///
    /// GNU's `bury-buffer-internal` makes the buffer least preferred for
    /// `other-buffer`/`last-buffer` by placing it at the tail of the buffer
    /// list while leaving the current-buffer selection to Lisp callers.
    pub fn note_buffer_order_tail(&mut self, id: BufferId) -> bool {
        if !self.buffers.contains_key(&id) || self.delisted_for_kill.contains(&id) {
            return false;
        }
        self.storage_mut()
            .buffer_order
            .retain(|existing| *existing != id);
        self.storage_mut().buffer_order.push(id);
        self.storage_mut()
            .observe_buffer_order(BufferOrderChange::MoveLast(id));
        true
    }

    /// Move a live buffer immediately after another live buffer in global
    /// buffer-list order without recording display or selection.
    #[doc(hidden)]
    pub fn note_buffer_order_after(&mut self, id: BufferId, after: BufferId) -> bool {
        if id == after
            || !self.buffers.contains_key(&id)
            || !self.buffers.contains_key(&after)
            || self.delisted_for_kill.contains(&id)
            || self.delisted_for_kill.contains(&after)
        {
            return false;
        }
        self.storage_mut()
            .buffer_order
            .retain(|existing| *existing != id);
        let insert_at = self
            .buffer_order
            .iter()
            .position(|existing| *existing == after)
            .map_or(self.buffer_order.len(), |index| index + 1);
        self.storage_mut().buffer_order.insert(insert_at, id);
        self.storage_mut()
            .observe_buffer_order(BufferOrderChange::MoveAfter(id, after));
        true
    }

    /// Move a displayed buffer to the head of buffer-list order (the
    /// `Vbuffer_alist` half of GNU `record_buffer`, `src/buffer.c:2212-2221`)
    /// and return its listing, or `None` for a dead buffer.  A buffer that
    /// `kill-buffer` delisted keeps its place off the list, so callers record
    /// it in a frame's buffer list only when this returns
    /// [`BufferListing::Listed`].
    pub fn note_buffer_display(&mut self, id: BufferId) -> Option<BufferListing> {
        let listing = self.buffer_listing(id)?;
        match listing {
            BufferListing::Listed => self.note_buffer_order_head(id),
            BufferListing::DelistedForKill => {}
        }
        Some(listing)
    }

    /// Immutable access to a buffer by id.
    pub fn get(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(&id)
    }

    #[cfg(test)]
    /// Immutable access to a killed buffer by id.
    pub(crate) fn get_dead(&self, id: BufferId) -> Option<&Buffer> {
        self.dead_buffers.get(&id)
    }

    /// Immutable access to a buffer object, live or killed.
    pub fn get_any(&self, id: BufferId) -> Option<&Buffer> {
        self.buffers.get(&id).or_else(|| self.dead_buffers.get(&id))
    }

    /// Mutable access to a buffer by id.
    pub fn get_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.storage_mut().buffers.get_mut(&id)
    }

    /// Propagate a newly-installed per-buffer default into every live buffer
    /// that is still using the old default for `slot`. GNU buffers read
    /// `buffer_defaults` live, so a late `setq-default` is visible everywhere;
    /// neomacs copies the default into each buffer's slot at creation, so a
    /// default installed *after* some buffers exist must be pushed into those
    /// copies. Only buffers without an explicit local override (the slot-local
    /// flag is clear, or — for unconditional slots — the slot is still nil) are
    /// updated; a buffer that set its own value keeps it.
    #[doc(hidden)]
    pub fn seed_default_slot_into_unset_buffers(&mut self, slot: BufferSlot, value: Value) {
        let conditional =
            buffer_slot_info_by_offset(slot).is_some_and(|info| info.local_flags_idx >= 0);
        for buffer in self.storage_mut().buffers.values_mut() {
            let unset = if conditional {
                !buffer.slot_local_flag(slot)
            } else {
                buffer.slots[slot.index()].is_nil()
            };
            if unset {
                buffer.set_slot(slot, value);
            }
        }
    }

    /// Collect a raw `*mut *mut MarkerObj` pointer to every live buffer's
    /// marker-chain head slot. Used by the GC to feed
    /// `TaggedHeap::unchain_dead_markers` between mark and sweep so dead
    /// markers are spliced out of the intrusive chain before the sweep
    /// frees them. Mirrors GNU `sweep_buffer → unchain_dead_markers` (`alloc.c`).
    ///
    /// # Safety
    ///
    /// Callers must ensure no concurrent borrows of the returned storage
    /// exist. Stop-the-world GC is the only caller.
    pub unsafe fn collect_marker_chain_head_slots(
        &self,
    ) -> Vec<*mut *mut neovm_value::tagged::header::MarkerObj> {
        self.buffers
            .values()
            .map(|buf| unsafe { buf.text.markers_head_slot_raw() })
            .collect()
    }

    /// Immutable access to the current buffer.
    #[inline]
    pub fn current_buffer(&self) -> Option<&Buffer> {
        // SAFETY: selection points to the stable live Box retained by backing.
        // Removal clears it before freeing; reinsertion and cloning rederive
        // it. The returned shared borrow remains bounded by this manager.
        self.current_ptr.map(|ptr| unsafe { ptr.as_ref() })
    }

    /// Mutable access to the current buffer.
    #[inline]
    pub fn current_buffer_mut(&mut self) -> Option<&mut Buffer> {
        // SAFETY: the same stable-selection invariant applies. Construction
        // permits one manager view, so this exclusive manager phase grants
        // mutable access to the selected Buffer without another World loan.
        self.current_ptr.map(|mut ptr| unsafe { ptr.as_mut() })
    }

    pub(in crate::buffer) fn buffer_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.storage_mut().buffers.get_mut(&id)
    }

    /// Internal helper decoding `current_nz` as `Option<BufferId>`.
    #[inline(always)]
    fn current_id_opt(&self) -> Option<BufferId> {
        self.current_nz.map(|nz| BufferId(nz.get()))
    }

    /// Return the live per-owner current-buffer id atomic (`0` = none) and the
    /// backing `BufferStorage` provenance root for read-only cold-path lookups
    /// (`neovm-eval` live quit-poll hook, #18052 r9 Item 1).
    #[doc(hidden)]
    #[inline(always)]
    pub fn live_quit_poll_parts(
        &self,
    ) -> (
        NonNull<BufferStorage>,
        std::sync::Arc<std::sync::atomic::AtomicU64>,
    ) {
        (
            self.storage_ptr,
            std::sync::Arc::clone(&self.current_id_shared),
        )
    }

    /// Per-owner live current-buffer id cell identity (`Arc::ptr_eq` uniquely
    /// identifies this `BufferManager` / `Context`).
    #[doc(hidden)]
    #[inline(always)]
    pub fn current_id_shared(&self) -> &std::sync::Arc<std::sync::atomic::AtomicU64> {
        &self.current_id_shared
    }

    /// Return the current buffer id.
    #[inline]
    pub fn current_buffer_id(&self) -> Option<BufferId> {
        let current = self.current_id_opt();
        debug_assert_eq!(
            self.current_raw,
            current.map_or(0, |id| id.0),
            "a writer of `current` bypassed set_current_id"
        );
        current
    }

    /// Make ID (or nothing) the current buffer: the one writer of `current_nz`,
    /// `current_id_shared`, `current_raw`, and `current_ptr`.
    #[inline]
    fn set_current_id(&mut self, id: Option<BufferId>) {
        debug_assert!(id.is_none_or(|id| id.0 != 0), "buffer ids start at 1");
        let selected = id.and_then(|id| {
            self.storage_mut()
                .buffers
                .buffer_ptr(id)
                .map(|ptr| (id, ptr))
        });
        let raw = selected.map_or(0, |(id, _)| id.0);
        self.current_nz = std::num::NonZeroU64::new(raw);
        self.current_raw = raw;
        self.current_id_shared
            .store(raw, std::sync::atomic::Ordering::Relaxed);
        self.current_ptr = selected.map(|(_, ptr)| ptr);
    }

    /// Clear `current`, `current_raw`, and `current_ptr` if the selected
    /// buffer was killed while this `BufferManager` view was detached or
    /// parked, ensuring `current_buffer()` can never dereference a freed
    /// `Box<Buffer>`.
    #[inline]
    pub fn clear_current_if_dead(&mut self) {
        if let Some(id) = self.current_id_opt()
            && !self.buffers.contains_key(&id)
        {
            self.set_current_id(None);
        }
    }

    pub fn buffer_hooks_inhibited(&self, id: BufferId) -> bool {
        self.buffers
            .get(&id)
            .is_some_and(|buffer| buffer.inhibit_buffer_hooks)
    }

    pub(in crate::buffer) fn buffer_has_state_markers(&self, id: BufferId) -> bool {
        self.buffers
            .get(&id)
            .and_then(|buffer| buffer.state_markers)
            .is_some()
    }

    fn ensure_buffer_state_markers(&mut self, buffer_id: BufferId) -> Option<()> {
        if self.buffer_has_state_markers(buffer_id) {
            return Some(());
        }
        let (pt, begv, zv) = {
            let buffer = self.buffers.get(&buffer_id)?;
            (
                buffer.point_emacs_byte_pos(),
                buffer.point_min_emacs_byte_pos(),
                buffer.point_max_emacs_byte_pos(),
            )
        };
        let pt_marker = self.create_marker_at_emacs_byte_pos(buffer_id, pt, InsertionType::Before);
        let begv_marker =
            self.create_marker_at_emacs_byte_pos(buffer_id, begv, InsertionType::Before);
        let zv_marker = self.create_marker_at_emacs_byte_pos(buffer_id, zv, InsertionType::After);
        self.storage_mut()
            .buffers
            .get_mut(&buffer_id)?
            .state_markers = Some(BufferStateMarkers {
            // SAFETY: each pointer is the live node just returned. Nothing
            // collects before these `MarkerRef::new` calls. `BufferStateMarkers`
            // is the owner that traces them once they are stored. The marker
            // chain is weak and is not a root.
            pt_marker: unsafe { MarkerRef::new(pt_marker) },
            begv_marker: unsafe { MarkerRef::new(begv_marker) },
            zv_marker: unsafe { MarkerRef::new(zv_marker) },
        });
        Some(())
    }

    /// Save the buffer being left's point and restriction in its state
    /// markers. Returns the host-mirrored variables it may hold a local of
    /// (every one when the buffer is gone), read from the same lookup.
    fn record_buffer_state_markers(&mut self, buffer_id: BufferId) -> HostMirrorMask {
        let Some(buffer) = self.buffers.get(&buffer_id) else {
            return HostMirrorMask::ALL;
        };
        let mirrors = buffer.host_mirror_mask();
        let Some(markers) = buffer.state_markers else {
            return mirrors;
        };
        let (pt, begv, zv) = (
            buffer.point_emacs_byte_pos(),
            buffer.point_min_emacs_byte_pos(),
            buffer.point_max_emacs_byte_pos(),
        );
        // State markers live on this buffer's chain already; unlink before
        // re-registering so chain_splice_at_head's precondition holds.
        buffer.text.chain_unlink(markers.pt_marker.as_ptr());
        buffer.text.chain_unlink(markers.begv_marker.as_ptr());
        buffer.text.chain_unlink(markers.zv_marker.as_ptr());
        let _ = self.reregister_state_markers(buffer_id, markers, pt, begv, zv);
        mirrors
    }

    fn reregister_state_markers(
        &mut self,
        buffer_id: BufferId,
        markers: BufferStateMarkers,
        pt: EmacsBytePos,
        begv: EmacsBytePos,
        zv: EmacsBytePos,
    ) -> Option<()> {
        // SAFETY: these are the buffer's own state markers, unlinked just
        // above, and the buffer roots them.
        unsafe {
            self.register_marker_at_emacs_byte_pos(
                markers.pt_marker.as_ptr(),
                buffer_id,
                pt,
                InsertionType::Before,
            )?;
            self.register_marker_at_emacs_byte_pos(
                markers.begv_marker.as_ptr(),
                buffer_id,
                begv,
                InsertionType::Before,
            )?;
            self.register_marker_at_emacs_byte_pos(
                markers.zv_marker.as_ptr(),
                buffer_id,
                zv,
                InsertionType::After,
            )?;
        }
        Some(())
    }

    pub(in crate::buffer) fn fetch_buffer_state_markers(
        &mut self,
        buffer_id: BufferId,
    ) -> Option<()> {
        let markers = self.buffers.get(&buffer_id)?.state_markers?;
        let pt = markers.pt_marker.anchor()?;
        let begv = markers.begv_marker.anchor()?;
        let zv = markers.zv_marker.anchor()?;
        let buffer = self.storage_mut().buffers.get_mut(&buffer_id)?;
        // GNU buffer.c:795-802 restores the three paired coordinates
        // independently. Transposition moves the state markers along with
        // the text (editfns.c:4500-4523), so saved point can lie outside the
        // saved accessible region. This is full-text state restoration,
        // not explicit narrowing or goto-char: neither anchor is clamped.
        buffer.set_accessible_region_anchors_unchecked(begv, zv);
        buffer.set_point_anchor_unchecked(pt);
        Some(())
    }

    fn switch_current_with_recording(&mut self, id: BufferId, record_order: bool) -> BufferSwitch {
        let Some(entered) = self.buffers.get(&id) else {
            return BufferSwitch::Deleted;
        };
        if self.current_id_opt() == Some(id) {
            if record_order {
                self.note_buffer_order_head(id);
            }
            return BufferSwitch::Selected {
                host_mirrors: self.take_owed_host_mirrors(),
            };
        }
        let entered_mirrors = entered.host_mirror_mask();

        let old_id = self.current_id_opt();
        self.set_current_id(Some(id));
        // GNU `set_buffer_internal_2` (src/buffer.c:2351): any actual buffer
        // switch invalidates `last_known_column_point`, even when switching
        // away and returning to the same buffer without calling `current-column`.
        crate::emacs_core::indent::invalidate_current_column();
        if record_order {
            self.note_buffer_order_head(id);
        }

        // With no buffer left, or one already gone, whatever it held may
        // still show: every host mirror is owed.
        let left_mirrors = match old_id {
            Some(old_id) => self.record_buffer_state_markers(old_id),
            None => HostMirrorMask::ALL,
        };
        let _ = self.fetch_buffer_state_markers(id);
        BufferSwitch::Selected {
            host_mirrors: left_mirrors | entered_mirrors | self.take_owed_host_mirrors(),
        }
    }

    /// The mirrors an adoption from no current buffer owed
    /// ([`Self::owe_all_host_mirrors`]), cleared as they are handed out.
    /// Almost always empty: a load and a test, no store.
    #[inline(always)]
    fn take_owed_host_mirrors(&mut self) -> HostMirrorMask {
        let owed = self.host_mirrors_owed;
        if !owed.is_empty() {
            self.storage_mut().host_mirrors_owed = HostMirrorMask::EMPTY;
        }
        owed
    }

    /// Switch the current buffer, recording it as GNU `record_buffer` does
    /// when RECORDING says so. Raw: a Context's host mirrors do not follow;
    /// production switches go through `Context::select_current_buffer`.
    pub fn switch_current_as(&mut self, id: BufferId, recording: BufferRecording) -> BufferSwitch {
        self.switch_current_with_recording(id, recording == BufferRecording::Recorded)
    }

    /// Switch the current buffer and record it as recently selected.
    ///
    /// This mirrors GNU Emacs's visible-selection path, where `record_buffer`
    /// moves a buffer to the head of the buffer lists once the selection is
    /// meant to count for `other-buffer`.
    pub fn switch_current(&mut self, id: BufferId) -> bool {
        self.switch_current_with_recording(id, true) != BufferSwitch::Deleted
    }

    /// Switch the current buffer without changing buffer-list recency.
    ///
    /// GNU Emacs uses `set_buffer_internal` for temporary internal work
    /// without calling `record_buffer`; callers such as `message_dolog`
    /// rely on that to avoid making `*Messages*` the preferred
    /// `other-buffer`.
    pub fn switch_current_unrecorded(&mut self, id: BufferId) -> bool {
        self.switch_current_with_recording(id, false) != BufferSwitch::Deleted
    }

    /// Backwards-compatible alias while call sites migrate to `switch_current`.
    pub fn set_current(&mut self, id: BufferId) {
        let _ = self.switch_current(id);
    }

    /// Find a buffer by name, returning its id if it exists.
    ///
    /// Like GNU `Fget_buffer`, which searches `Vbuffer_alist`
    /// (`src/buffer.c:479-489`), a buffer `kill-buffer` has delisted is not
    /// found: see [`BufferListing`].
    pub fn find_buffer_by_name(&self, name: &str) -> Option<BufferId> {
        self.buffers
            .values()
            .find(|b| b.has_name(name) && !self.delisted_for_kill.contains(&b.id))
            .map(|b| b.id)
    }

    /// Whether live buffer ID is on the buffer list; `None` when ID is not a
    /// live buffer.
    pub fn buffer_listing(&self, id: BufferId) -> Option<BufferListing> {
        self.buffers.contains_key(&id).then(|| {
            if self.delisted_for_kill.contains(&id) {
                BufferListing::DelistedForKill
            } else {
                BufferListing::Listed
            }
        })
    }

    /// Take the live buffers in IDS off the buffer list ahead of their
    /// retirement (GNU `Fkill_buffer`, `src/buffer.c:2093`).  They stay live;
    /// [`Self::kill_buffer_collect`] retires them.  Dead and already delisted
    /// ids are skipped.
    #[doc(hidden)]
    pub fn delist_for_kill(&mut self, ids: &[BufferId]) {
        for &id in ids {
            if !self.buffers.contains_key(&id) || self.delisted_for_kill.contains(&id) {
                continue;
            }
            let storage = self.storage_mut();
            if let Some(index) = storage.buffer_order.iter().position(|&listed| listed == id) {
                storage.buffer_order.remove(index);
                storage.observe_buffer_order(BufferOrderChange::Remove(id));
            }
            storage.delisted_for_kill.push(id);
        }
    }

    /// Remove a buffer.  Returns `true` if the buffer existed.
    ///
    /// If the killed buffer was current, `current` is set to `None`.
    pub fn kill_buffer(&mut self, id: BufferId) -> bool {
        self.kill_buffer_collect(id).is_some()
    }

    pub fn kill_buffer_collect(&mut self, id: BufferId) -> Option<Vec<BufferId>> {
        let killed_ids = self.collect_killed_buffer_ids(id)?;
        let killed_set: HashSet<BufferId> = killed_ids.iter().copied().collect();

        for killed_id in &killed_ids {
            self.replace_labeled_restrictions(*killed_id, None);
        }

        // Detach every marker that belongs to one of the dying buffers from
        // the (possibly shared, in the indirect-buffer case) chain. A single
        // chain walk filters by `LispMarker.buffer ∈ killed_set`, which is
        // correct for both kill-root (killed_set = {root, indirects}) and
        // kill-indirect (killed_set = {indirect}, root's markers untouched).
        // Mirrors GNU `kill_buffer` calling `unchain_marker` on each entry of
        // the dying buffer's marker list.
        self.buffers
            .get(&id)?
            .text
            .remove_markers_for_buffers(&killed_set);

        // Retire the selection before any selected allocation is removed,
        // including exceptional or partially completed kill paths.
        if self
            .current_id_opt()
            .is_some_and(|current| killed_set.contains(&current))
        {
            self.set_current_id(None);
            crate::emacs_core::indent::invalidate_current_column();
        }
        for killed_id in &killed_ids {
            let mut buf = self.storage_mut().buffers.remove(killed_id)?;
            let storage = self.storage_mut();
            // A delisted buffer already left the order and its observer.
            if let Some(index) = storage
                .delisted_for_kill
                .iter()
                .position(|delisted| delisted == killed_id)
            {
                storage.delisted_for_kill.swap_remove(index);
            } else {
                storage.observe_buffer_order(BufferOrderChange::Remove(*killed_id));
            }
            buf.mark_killed_after_local_reset();
            self.storage_mut().dead_buffers.insert(*killed_id, buf);
        }
        self.storage_mut()
            .buffer_order
            .retain(|buffer_id| !killed_set.contains(buffer_id));

        if self
            .current_id_opt()
            .is_some_and(|current| killed_set.contains(&current))
        {
            self.set_current_id(None);
            crate::emacs_core::indent::invalidate_current_column();
        }

        Some(killed_ids)
    }

    /// Arm killed buffers as GC ephemerons for the next major collection.
    ///
    /// Records stay in `dead_buffers` so Lisp accessors (`buffer-last-name`,
    /// `buffer-live-p`, `prin1-to-string`, etc.) keep resolving during an
    /// in-flight concurrent mark; only armed ids are skipped by
    /// [`BufferStorage::trace_roots_with`] and `GcTrace for BufferManager` so
    /// reachability is decided solely through the heap's ephemeron fixpoint.
    ///
    /// A killed buffer an active buffer-list cursor can still step onto
    /// stays an ordinary root: the cursor holds its id, not its object, where
    /// GNU's walk holds the removed cons and so the buffer.
    #[doc(hidden)]
    pub fn arm_killed_buffers_for_gc(&mut self) -> (Vec<(BufferId, Vec<Value>)>, Vec<BufferId>) {
        let storage = self.storage_mut();
        debug_assert!(
            storage.armed_killed_buffers.is_empty(),
            "previous killed-buffer ephemeron arm must be settled before re-arming"
        );
        let links = storage
            .buffer_order_observer
            .as_ref()
            .and_then(Weak::upgrade);
        let links_ref = links.as_ref().map(|links| links.borrow());
        let mut ephemerons = Vec::new();
        let mut armed_ids = Vec::new();
        for (&id, buffer) in &storage.dead_buffers {
            if links_ref.as_ref().is_some_and(|links| links.retains(id)) {
                continue;
            }
            let mut values = Vec::new();
            buffer.trace_killed_roots_with(&mut |value| values.push(value));
            ephemerons.push((id, values));
            armed_ids.push(id);
        }
        storage
            .armed_killed_buffers
            .extend(armed_ids.iter().copied());
        (ephemerons, armed_ids)
    }

    /// Re-snapshot the GC-visible fields of one armed killed buffer before a
    /// concurrent mark terminates.
    #[doc(hidden)]
    pub fn killed_buffer_fields(&self, id: BufferId) -> Option<Vec<Value>> {
        self.dead_buffers.get(&id).map(|buffer| {
            let mut values = Vec::new();
            buffer.trace_killed_roots_with(&mut |value| values.push(value));
            values
        })
    }

    /// Drop the killed buffers whose heap objects this collection reclaimed,
    /// and disarm every remaining armed id.
    #[doc(hidden)]
    pub fn commit_reclaimed_killed_buffers(&mut self, reclaimed: &[BufferId]) {
        let storage = self.storage_mut();
        for id in reclaimed {
            storage.dead_buffers.remove(id);
        }
        storage.armed_killed_buffers.clear();
    }

    /// Disarm without reclaiming: an abandoned or unwinding collection leaves
    /// every killed buffer in `dead_buffers` and restores ordinary root
    /// tracing on the next cycle.
    #[doc(hidden)]
    pub fn abandon_armed_killed_buffers(&mut self) {
        self.storage_mut().armed_killed_buffers.clear();
    }

    /// Return the last known name for a dead buffer id, if available.
    pub fn dead_buffer_last_name_value(&self, id: BufferId) -> Option<Value> {
        self.dead_buffers.get(&id).map(Buffer::last_name_value)
    }

    /// Own a GNU buffer-list cons-tail walk without borrowing the manager.
    ///
    /// Each advance reads the preceding node's current successor, including
    /// links retained after removal. Returned IDs may therefore name killed
    /// buffers; callers must inspect the appropriate live or retained state.
    /// Nested walks share the current owner's mutation graph, not a snapshot.
    #[doc(hidden)]
    #[cold]
    pub fn buffer_list_cursor(&mut self) -> impl Iterator<Item = BufferId> + use<> {
        let storage = self.storage_mut();
        let links = storage
            .buffer_order_observer
            .as_ref()
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| {
                let links = Rc::new(RefCell::new(BufferListLinks::new(&storage.buffer_order)));
                storage.buffer_order_observer = Some(Rc::downgrade(&links));
                links
            });
        BufferListCursor::new(links)
    }

    /// Release every buffer's cached `CachedWordWrapPolicy` (which holds a
    /// `CollectionReads` observation certificate) before a parallel-era heap
    /// transfer or teardown (`Step 11 P3`) so `detach_source_observations()`
    /// observes zero leased certificates. `mark_killed_after_local_reset()`
    /// already clears killed buffers at kill time; we also sweep `dead_buffers`
    /// defensively so no killed buffer can ever retain a certificate. The next
    /// layout pass rebuilds live buffers' memoization caches transparently.
    pub fn clear_all_word_wrap_policy_caches(&self) {
        for buffer in self.buffers.values() {
            buffer.store_word_wrap_policy_cache(None);
        }
        for buffer in self.dead_buffers.values() {
            buffer.store_word_wrap_policy_cache(None);
        }
    }

    /// Find the first live buffer in `buffer_list()` order matching `predicate`
    /// without allocating a temporary `Vec<BufferId>`.
    pub fn find_live_buffer_in_order(
        &self,
        mut predicate: impl FnMut(&Buffer) -> bool,
    ) -> Option<BufferId> {
        let mut visited = 0usize;
        for id in &self.buffer_order {
            if let Some(buf) = self.buffers.get(id) {
                visited += 1;
                if predicate(buf) {
                    return Some(*id);
                }
            }
        }
        if visited + self.delisted_for_kill.len() < self.buffers.len() {
            let mut missing: Vec<BufferId> = self
                .buffers
                .keys()
                .filter(|id| {
                    !self.buffer_order.contains(id) && !self.delisted_for_kill.contains(id)
                })
                .collect();
            missing.sort_by_key(|id| id.0);
            for id in missing {
                if let Some(buf) = self.buffers.get(&id)
                    && predicate(buf)
                {
                    return Some(id);
                }
            }
        }
        None
    }

    /// List all live buffer ids in buffer-list order, with the most recently
    /// displayed or selected buffers first.
    pub fn buffer_list(&self) -> Vec<BufferId> {
        let mut ids = Vec::with_capacity(self.buffers.len());
        for id in &self.buffer_order {
            if self.buffers.contains_key(id) {
                ids.push(*id);
            }
        }
        if ids.len() + self.delisted_for_kill.len() < self.buffers.len() {
            let mut missing: Vec<BufferId> = self
                .buffers
                .keys()
                .filter(|id| !ids.contains(id) && !self.delisted_for_kill.contains(id))
                .collect();
            missing.sort_by_key(|id| id.0);
            ids.extend(missing);
        }
        ids
    }

    #[inline]
    #[doc(hidden)]
    pub fn any_indirect_buffers(&self) -> bool {
        self.buffers.any_indirect()
    }

    #[doc(hidden)]
    pub fn shared_text_root_id(&self, id: BufferId) -> Option<BufferId> {
        let buf = self.buffers.get(&id)?;
        Some(buf.base_buffer.unwrap_or(buf.id))
    }

    #[doc(hidden)]
    pub fn collect_killed_buffer_ids(&self, id: BufferId) -> Option<Vec<BufferId>> {
        let buf = self.buffers.get(&id)?;
        let mut killed_ids = vec![id];
        debug_assert_eq!(
            self.buffers.indirect,
            self.buffers
                .values()
                .filter(|buffer| buffer.base_buffer.is_some())
                .count(),
            "the indirect-buffer count must match the buffers themselves"
        );
        // GNU's `Fkill_buffer` walks the buffer list for indirect children
        // (`src/buffer.c`), and so does this -- but only when the session has
        // an indirect buffer at all.  `kill-buffer` asks four times per kill
        // (the answer can change across the Lisp each step runs), so on a
        // workload that kills thousands of temporary buffers the walk was
        // 158.7M instructions of a magit-status run, all of it finding
        // nothing.
        if buf.base_buffer.is_none() && self.buffers.any_indirect() {
            let mut indirects = self
                .buffers
                .values()
                .filter_map(|buffer| (buffer.base_buffer == Some(id)).then_some(buffer.id))
                .collect::<Vec<_>>();
            indirects.sort_by_key(|buffer_id| buffer_id.0);
            killed_ids.extend(indirects);
        }
        Some(killed_ids)
    }

    pub fn full_buffer_emacs_byte_range(&self, id: BufferId) -> Option<EmacsByteRange> {
        let buf = self.buffers.get(&id)?;
        Some(buf.full_emacs_byte_range())
    }

    fn labeled_restriction_at(&self, id: BufferId, outermost: bool) -> Option<&LabeledRestriction> {
        let restrictions = self.labeled_restrictions.get(&id)?;
        if outermost {
            restrictions.first()
        } else {
            restrictions.last()
        }
    }

    fn labeled_restriction_emacs_byte_range(
        &self,
        id: BufferId,
        outermost: bool,
    ) -> Option<EmacsByteRange> {
        let restriction = self.labeled_restriction_at(id, outermost)?;
        let beg = self.marker_emacs_byte_pos(restriction.beg_marker())?;
        let end = self.marker_emacs_byte_pos(restriction.end_marker())?;
        Some(EmacsByteRange::new(beg, end))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn current_labeled_restriction_bounds(
        &self,
        id: BufferId,
    ) -> Option<EmacsByteRange> {
        self.labeled_restriction_emacs_byte_range(id, false)
    }

    pub(crate) fn current_labeled_restriction_char_bounds(
        &self,
        id: BufferId,
    ) -> Option<CharRange> {
        let restriction = self.labeled_restriction_at(id, false)?;
        let beg = self.marker_char_pos(restriction.beg_marker())?;
        let end = self.marker_char_pos(restriction.end_marker())?;
        Some(CharRange::new(beg, end))
    }

    pub(crate) fn current_labeled_restriction_matches_label(
        &self,
        id: BufferId,
        label: &Value,
    ) -> bool {
        let Some(restriction) = self.labeled_restriction_at(id, false) else {
            return false;
        };
        match restriction.label {
            LabeledRestrictionLabel::User(current) => neovm_value::value::eq_value(&current, label),
            LabeledRestrictionLabel::Outermost => false,
        }
    }

    /// Snapshot the labeled-restriction stack for `save-restriction`.
    ///
    /// Mirrors GNU `labeled_restrictions_save` (`src/editfns.c:2862`):
    /// `Fcopy_sequence` copies the restriction list and shares the existing
    /// marker objects. The saved markers keep tracking edits while the dynamic
    /// extent is active, and restoring an unchanged stack does not allocate or
    /// unlink markers.
    fn clone_labeled_restrictions(
        &self,
        buffer_id: BufferId,
    ) -> Option<Option<Vec<LabeledRestriction>>> {
        let restrictions = self.labeled_restrictions.get(&buffer_id)?.clone();
        Some(Some(restrictions))
    }

    fn replace_labeled_restrictions(
        &mut self,
        buffer_id: BufferId,
        restrictions: Option<Vec<LabeledRestriction>>,
    ) {
        let new_restrictions = restrictions.filter(|restrictions| !restrictions.is_empty());
        let unchanged = match (
            self.labeled_restrictions.get(&buffer_id),
            new_restrictions.as_ref(),
        ) {
            (None, None) => true,
            (Some(old), Some(new)) => old == new,
            _ => false,
        };
        if unchanged {
            return;
        }

        let old = self.storage_mut().labeled_restrictions.remove(&buffer_id);
        if self.buffers.contains_key(&buffer_id)
            && let Some(restrictions) = new_restrictions
        {
            self.storage_mut()
                .labeled_restrictions
                .insert(buffer_id, restrictions);
        }

        let Some(old) = old else {
            return;
        };
        for restriction in old.into_iter().rev() {
            let still_live = self
                .labeled_restrictions
                .get(&buffer_id)
                .is_some_and(|live| {
                    live.iter()
                        .any(|candidate| Rc::ptr_eq(&candidate.markers, &restriction.markers))
                });
            if still_live {
                continue;
            }
            // A saved restriction stack shares the same `Rc`. Only unlink when
            // this removed entry was the last owner; otherwise a live saved
            // state still needs the markers on the chain, and GC will unchain
            // them once that state is gone (as GNU does).
            if restriction.owns_markers_exclusively() {
                self.remove_marker(restriction.end_marker());
                self.remove_marker(restriction.beg_marker());
            }
        }
    }

    pub fn clear_buffer_labeled_restrictions(&mut self, buffer_id: BufferId) -> Option<()> {
        self.buffers.get(&buffer_id)?;
        self.replace_labeled_restrictions(buffer_id, None);
        Some(())
    }

    fn push_labeled_restriction_for_current_bounds(
        &mut self,
        buffer_id: BufferId,
        label: LabeledRestrictionLabel,
    ) -> Option<()> {
        let (begv, zv) = {
            let buf = self.buffers.get(&buffer_id)?;
            (
                buf.point_min_emacs_byte_pos(),
                buf.point_max_emacs_byte_pos(),
            )
        };
        let beg_marker =
            self.create_marker_at_emacs_byte_pos(buffer_id, begv, InsertionType::Before);
        let end_marker = self.create_marker_at_emacs_byte_pos(buffer_id, zv, InsertionType::After);
        self.storage_mut()
            .labeled_restrictions
            .entry(buffer_id)
            .or_default()
            .push(LabeledRestriction::new(
                label,
                // SAFETY: both pointers were just created and chained above.
                unsafe { MarkerRef::new(beg_marker) },
                unsafe { MarkerRef::new(end_marker) },
            ));
        Some(())
    }

    fn pop_labeled_restriction(&mut self, buffer_id: BufferId) -> Option<LabeledRestriction> {
        let (restriction, remove_entry) = {
            let restrictions = self
                .storage_mut()
                .labeled_restrictions
                .get_mut(&buffer_id)?;
            let restriction = restrictions.pop()?;
            let remove_entry = restrictions.is_empty();
            (restriction, remove_entry)
        };
        if remove_entry {
            self.storage_mut().labeled_restrictions.remove(&buffer_id);
        }
        if restriction.owns_markers_exclusively() {
            self.remove_marker(restriction.end_marker());
            self.remove_marker(restriction.beg_marker());
        }
        Some(restriction)
    }

    fn widen_buffer_fully(&mut self, id: BufferId) -> Option<()> {
        let range = self.full_buffer_emacs_byte_range(id)?;
        self.restore_buffer_emacs_byte_restriction(id, range)
    }

    /// Whether any live buffer is indirect.
    ///
    /// `LiveBuffers` maintains this as a counter at its two mutation points,
    /// so asking is a load and a compare rather than a walk over every buffer.
    pub(in crate::buffer) fn any_indirect_buffer(&self) -> bool {
        self.buffers.any_indirect()
    }

    pub(in crate::buffer) fn buffers_sharing_root_ids(&self, root_id: BufferId) -> Vec<BufferId> {
        // With no indirect buffer alive a buffer shares its text with nobody,
        // so skip asking every buffer who its base is -- every text edit asks
        // (magit inserts process output a line at a time, dozens of buffers
        // live).
        if !self.buffers.any_indirect() {
            return if self.buffers.contains_key(&root_id) {
                vec![root_id]
            } else {
                Vec::new()
            };
        }
        self.buffers
            .values()
            .filter_map(|buf| (buf.base_buffer.unwrap_or(buf.id) == root_id).then_some(buf.id))
            .collect()
    }

    #[doc(hidden)]
    pub fn shared_text_buffer_ids(&self, root_id: BufferId) -> Vec<BufferId> {
        self.buffers_sharing_root_ids(root_id)
    }

    pub(crate) fn modified_state_root_id(&self, id: BufferId) -> Option<BufferId> {
        self.shared_text_root_id(id)
    }

    pub fn goto_buffer_emacs_byte_pos(
        &mut self,
        id: BufferId,
        pos: EmacsBytePos,
    ) -> Option<EmacsBytePos> {
        let (point, has_state_markers) = {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            buf.goto_emacs_byte_pos(pos);
            (buf.point_emacs_byte_pos(), buf.state_markers.is_some())
        };
        // One buffer lookup per point move: the state markers (indirect-buffer
        // base state) exist for few buffers, and this runs ~13.5K times per
        // org font-lock op.
        if has_state_markers {
            let _ = self.record_buffer_state_markers(id);
        }
        Some(point)
    }

    pub fn set_buffer_point_anchor(
        &mut self,
        id: BufferId,
        point: TextPositionAnchor,
    ) -> Option<TextPositionAnchor> {
        {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            buf.set_point_anchor(point);
        }
        let point = self.buffers.get(&id)?.point_anchor();
        let _ = self.record_buffer_state_markers(id);
        Some(point)
    }

    /// Publish an actual overlay modification to the owner's shared text group.
    /// GNU's `BUF_OVERLAY_MODIFF` lives in shared buffer text, while our existing
    /// overlay counters and lists live on each Buffer. Only the mutator with
    /// exclusive access to this BufferManager updates the live sibling counters;
    /// the overlay lists and their property values remain private to each owner.
    /// No Lisp state or group membership is cached here.
    #[inline]
    #[doc(hidden)]
    pub fn note_overlay_modification(&mut self, id: BufferId) -> Option<()> {
        if !self.buffers.any_indirect() {
            self.storage_mut()
                .buffers
                .get_mut(&id)?
                .increment_overlay_modified_tick();
            return Some(());
        }
        let root = self.shared_text_root_id(id)?;
        for buffer in self.storage_mut().buffers.values_mut() {
            if buffer.base_buffer.unwrap_or(buffer.id) == root {
                buffer.increment_overlay_modified_tick();
            }
        }
        Some(())
    }

    pub fn delete_all_buffer_overlays(&mut self, id: BufferId) -> Option<()> {
        let changed = {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            if buf.overlays.is_empty() {
                false
            } else {
                buf.overlays.delete_all_overlays();
                true
            }
        };
        if changed {
            self.note_overlay_modification(id)?;
        }
        Some(())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn delete_buffer_overlay(&mut self, id: BufferId, overlay_id: Value) -> Option<()> {
        let changed = self
            .storage_mut()
            .buffers
            .get_mut(&id)?
            .overlays
            .delete_overlay(overlay_id);
        if changed {
            self.note_overlay_modification(id)?;
        }
        Some(())
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn put_buffer_overlay_property(
        &mut self,
        id: BufferId,
        overlay_id: Value,
        name: Value,
        value: Value,
    ) -> Option<()> {
        let changed = self
            .storage_mut()
            .buffers
            .get_mut(&id)?
            .overlays
            .overlay_put(overlay_id, name, value)
            .ok()?;
        // Actual face/display/before-string/invisible changes affect GNU's
        // shared overlay modiff without modifying buffer text. Keep this API's
        // older owner-only no-op invalidation without extending it to siblings.
        if changed {
            self.note_overlay_modification(id)?;
        } else {
            self.storage_mut()
                .buffers
                .get_mut(&id)?
                .increment_overlay_modified_tick();
        }
        Some(())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn narrow_buffer_to_emacs_byte_range(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .narrow_to_emacs_byte_range(range);
        let _ = self.record_buffer_state_markers(id);
        Some(())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn widen_buffer(&mut self, id: BufferId) -> Option<()> {
        self.buffers.get(&id)?;
        let Some(restriction) = self.labeled_restriction_at(id, false) else {
            return self.widen_buffer_fully(id);
        };
        let outermost = matches!(restriction.label, LabeledRestrictionLabel::Outermost);
        let Some(range) = self.labeled_restriction_emacs_byte_range(id, false) else {
            self.replace_labeled_restrictions(id, None);
            return self.widen_buffer_fully(id);
        };
        self.restore_buffer_emacs_byte_restriction(id, range)?;
        if outermost {
            let _ = self.pop_labeled_restriction(id);
        }
        Some(())
    }

    pub(in crate::buffer) fn replace_buffer_contents_raw(
        &mut self,
        id: BufferId,
        text: &str,
    ) -> Option<()> {
        let delete_range = {
            let buf = self.buffers.get(&id)?;
            buf.full_emacs_byte_range()
        };
        if !delete_range.is_empty() {
            self.delete_buffer_emacs_byte_range_raw(id, delete_range)?;
        }
        {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            buf.widen();
            buf.goto_emacs_byte_pos(EmacsBytePos::new(0));
        }
        if !text.is_empty() {
            self.insert_into_buffer_raw(id, text)?;
            self.goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(0))?;
        }
        Some(())
    }

    pub(in crate::buffer) fn replace_buffer_contents_lisp_string_raw(
        &mut self,
        id: BufferId,
        text: &neovm_value::heap_types::LispString,
    ) -> Option<()> {
        debug_assert_eq!(
            self.buffers.get(&id)?.get_multibyte(),
            text.is_multibyte(),
            "replace_buffer_contents_lisp_string expects text already converted to target buffer representation",
        );
        let delete_range = {
            let buf = self.buffers.get(&id)?;
            buf.full_emacs_byte_range()
        };
        if !delete_range.is_empty() {
            self.delete_buffer_emacs_byte_range_raw(id, delete_range)?;
        }
        {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            buf.widen();
            buf.goto_emacs_byte_pos(EmacsBytePos::new(0));
        }
        if !text.is_empty() {
            self.insert_lisp_string_into_buffer_raw(id, text)?;
            self.goto_buffer_emacs_byte_pos(id, EmacsBytePos::new(0))?;
        }
        Some(())
    }

    /// Replace the whole buffer named by `permit`.
    pub fn replace_contents(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &str,
    ) -> Option<()> {
        self.replace_buffer_contents_raw(permit.buffer_id(), text)
    }

    /// Replace the whole buffer named by `permit` with a Lisp string.
    pub fn replace_contents_lisp(
        &mut self,
        permit: &crate::buffer::ModificationPermit,
        text: &neovm_value::heap_types::LispString,
    ) -> Option<()> {
        self.replace_buffer_contents_lisp_string_raw(permit.buffer_id(), text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_buffer_contents(&mut self, id: BufferId, text: &str) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.replace_contents(&permit, text)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn replace_buffer_contents_lisp_string(
        &mut self,
        id: BufferId,
        text: &neovm_value::heap_types::LispString,
    ) -> Option<()> {
        let permit = crate::buffer::ModificationPermit::fixture(id);
        self.replace_contents_lisp(&permit, text)
    }

    pub fn clear_buffer_local_properties(
        &mut self,
        id: BufferId,
        obarray: &mut neovm_value::symbol::Obarray,
        kill_permanent: bool,
    ) -> Option<()> {
        // Snapshot the runtime buffer_defaults before we take a
        // mutable borrow of the individual buffer. Mirrors GNU's
        // `reset_buffer_local_variables` at `buffer.c:1242`, which
        // reads `per_buffer_default(offset)` (the runtime default)
        // rather than the C-level static initializer.
        let defaults_snapshot = self.buffer_defaults;
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        buf.kill_all_local_variables(obarray, kill_permanent, &defaults_snapshot);
        Some(())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn put_buffer_text_property_in_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        name: Value,
        value: Value,
    ) -> Option<bool> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let entries = buffer_text_property_undo_runs(buf, byte_range)
            .into_iter()
            .filter_map(|run| {
                let old_value = plist_get_eq(&run.plist, name);
                if old_value.is_some_and(|old_value| eq_value(&old_value, &value)) {
                    None
                } else {
                    Some(TextPropertyUndoEntry::new(
                        name,
                        old_value.unwrap_or(Value::NIL),
                        run.range,
                    ))
                }
            })
            .collect();
        record_buffer_text_property_undo_entries(buf, entries);
        Some(buf.text_props_put_property_in_emacs_byte_range(byte_range, name, value))
    }

    pub(crate) fn apply_buffer_text_property_plist_in_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        properties: &[(Value, Value)],
        application: crate::buffer::text_props::PropertyPlistApplication,
    ) -> Option<bool> {
        if properties.is_empty() {
            return Some(false);
        }
        if properties.len() == 1 {
            let (name, value) = properties[0];
            return self.put_buffer_text_property_in_emacs_byte_range(id, byte_range, name, value);
        }
        let has_duplicate_key = properties.len() > 32
            || properties.iter().enumerate().any(|(i, &(name, _))| {
                properties[i + 1..]
                    .iter()
                    .any(|&(other, _)| eq_value(&name, &other))
            });
        if has_duplicate_key {
            let mut any_changed = false;
            match application {
                crate::buffer::text_props::PropertyPlistApplication::AddProperties => {
                    for &(name, value) in properties {
                        any_changed |= self.put_buffer_text_property_in_emacs_byte_range(
                            id, byte_range, name, value,
                        )?;
                    }
                }
                crate::buffer::text_props::PropertyPlistApplication::PreserveSuppliedOrder => {
                    for &(name, value) in properties.iter().rev() {
                        any_changed |= self.put_buffer_text_property_in_emacs_byte_range(
                            id, byte_range, name, value,
                        )?;
                    }
                }
            }
            return Some(any_changed);
        }
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let runs = buffer_text_property_undo_runs(buf, byte_range);
        if !runs.is_empty() {
            let record_one = |buf: &mut Buffer, name: Value, value: Value| {
                let entries = runs
                    .iter()
                    .filter_map(|run| {
                        let old_value = plist_get_eq(&run.plist, name);
                        if old_value.is_some_and(|old_value| eq_value(&old_value, &value)) {
                            None
                        } else {
                            Some(TextPropertyUndoEntry::new(
                                name,
                                old_value.unwrap_or(Value::NIL),
                                run.range,
                            ))
                        }
                    })
                    .collect();
                record_buffer_text_property_undo_entries(buf, entries);
            };
            match application {
                crate::buffer::text_props::PropertyPlistApplication::AddProperties => {
                    for &(name, value) in properties {
                        record_one(buf, name, value);
                    }
                }
                crate::buffer::text_props::PropertyPlistApplication::PreserveSuppliedOrder => {
                    for &(name, value) in properties.iter().rev() {
                        record_one(buf, name, value);
                    }
                }
            }
        }
        Some(buf.text_props_apply_property_plist_in_emacs_byte_range(
            byte_range,
            properties,
            application,
        ))
    }

    pub(crate) fn append_buffer_text_properties(
        &mut self,
        id: BufferId,
        table: &TextPropertyTable,
        byte_pos: EmacsBytePos,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .text
            .text_props_append_shifted_at_emacs_byte_pos(table, byte_pos);
        Some(())
    }

    pub(crate) fn merge_missing_buffer_text_properties(
        &mut self,
        id: BufferId,
        table: &TextPropertyTable,
        byte_pos: EmacsBytePos,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .text
            .text_props_merge_missing_shifted_at_emacs_byte_pos(table, byte_pos);
        Some(())
    }

    pub(crate) fn merge_adjacent_equal_buffer_text_properties(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .text
            .text_props_merge_adjacent_equal_around_emacs_byte_range(byte_range);
        Some(())
    }

    /// Batched sibling of
    /// [`Self::remove_buffer_text_property_in_emacs_byte_range`]: one
    /// undo-run walk and one interval walk cover every name. Undo entries
    /// for distinct names commute, so per-run interleaving is equivalent
    /// to the per-name sequential order.
    pub(crate) fn remove_buffer_text_properties_in_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        names: &[Value],
    ) -> Option<bool> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let mut entries = Vec::new();
        for run in buffer_text_property_undo_runs(buf, byte_range) {
            for &name in names {
                if let Some(old_value) = plist_get_eq(&run.plist, name) {
                    entries.push(TextPropertyUndoEntry::new(name, old_value, run.range));
                }
            }
        }
        record_buffer_text_property_undo_entries(buf, entries);
        Some(buf.text_props_remove_properties_in_emacs_byte_range(byte_range, names))
    }

    /// Char-range variant: the caller already knows the inserted char range, so
    /// this skips the byte->char conversion done by the byte-range version.
    #[doc(hidden)]
    pub fn clear_inserted_plain_text_properties_in_char_range(
        &mut self,
        id: BufferId,
        char_range: CharRange,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .text
            .text_props_set_properties_in_char_range(char_range, Vec::new());
        Some(())
    }

    pub(crate) fn set_buffer_text_properties_in_emacs_byte_range(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
        plist: Vec<(Value, Value)>,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_text_properties_with_undo_range(byte_range, plist);
        Some(())
    }

    pub(crate) fn record_buffer_text_property_modification(
        &mut self,
        id: BufferId,
        byte_range: EmacsByteRange,
    ) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        // Bumps `modified_tick` (as before) AND the dedicated
        // `props_modified_tick` — the single choke point every text-property
        // builtin (put/add/set/remove) routes through, so redisplay sees an
        // appearance change without a char edit. The changed range also feeds
        // the unchanged-region accumulator (GNU BUF_COMPUTE_UNCHANGED parity)
        // so the change invalidates rows, not the whole window.
        buf.record_text_property_modification();
        buf.note_changed_property_region(byte_range);
        Some(())
    }

    pub fn set_buffer_multibyte_flag(&mut self, id: BufferId, flag: bool) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        buf.set_multibyte_value(flag);
        buf.set_buffer_local(
            "enable-multibyte-characters",
            if flag {
                neovm_value::value::Value::T
            } else {
                neovm_value::value::Value::NIL
            },
        );
        Some(())
    }

    pub(super) fn enter_raw_unibyte_coding_probe_internal(&mut self, id: BufferId) -> Option<bool> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let saved_multibyte = buf.get_multibyte();
        if buf.text.is_empty() {
            buf.text.set_multibyte(false);
        }
        buf.raw_unibyte_probe_depth = buf
            .raw_unibyte_probe_depth
            .checked_add(1)
            .expect("raw unibyte coding probe depth overflow");
        buf.set_slot(BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS, Value::NIL);
        Some(saved_multibyte)
    }

    pub(super) fn exit_raw_unibyte_coding_probe_internal(
        &mut self,
        id: BufferId,
        saved_multibyte: bool,
    ) {
        let Some(buf) = self.storage_mut().buffers.get_mut(&id) else {
            return;
        };
        buf.raw_unibyte_probe_depth = buf.raw_unibyte_probe_depth.saturating_sub(1);
        if buf.raw_unibyte_probe_depth == 0 {
            if buf.text.is_empty() {
                buf.text.set_multibyte(saved_multibyte);
            }
            buf.set_slot(
                BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS,
                if saved_multibyte {
                    Value::T
                } else {
                    Value::NIL
                },
            );
        }
    }

    pub fn set_buffer_modified_flag(&mut self, id: BufferId, flag: bool) -> Option<()> {
        let root_id = self.modified_state_root_id(id)?;
        self.storage_mut()
            .buffers
            .get_mut(&root_id)?
            .set_modified(flag);
        Some(())
    }

    pub(crate) fn restore_buffer_modified_state(
        &mut self,
        id: BufferId,
        flag: Value,
    ) -> Option<Value> {
        let root_id = self.modified_state_root_id(id)?;
        let out = self
            .storage_mut()
            .buffers
            .get_mut(&root_id)?
            .restore_modified_state(flag);
        Some(out)
    }

    pub fn set_buffer_auto_saved(&mut self, id: BufferId) -> Option<()> {
        self.storage_mut().buffers.get_mut(&id)?.mark_auto_saved();
        Some(())
    }

    pub(crate) fn set_buffer_modified_tick(&mut self, id: BufferId, tick: i64) -> Option<()> {
        let root_id = self.modified_state_root_id(id)?;
        let buf = self.storage_mut().buffers.get_mut(&root_id)?;
        buf.text.set_modified_tick(tick);
        Some(())
    }

    pub fn set_buffer_file_name(&mut self, id: BufferId, file_name: Value) -> Option<()> {
        // GNU keeps `buffer-file-name` and `buffer-file-truename` as
        // distinct BUFFER_OBJFWD slots.  `insert-file-contents` and
        // `write-region` with VISIT set only the former; file-visiting
        // code such as `find-file-noselect-1` sets the truename slot
        // separately.
        debug_assert!(file_name.is_nil() || file_name.is_string());
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        buf.set_file_name_value(file_name);
        Some(())
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_buffer_file_truename(
        &mut self,
        id: BufferId,
        file_truename: Value,
    ) -> Option<()> {
        debug_assert!(file_truename.is_nil() || file_truename.is_string());
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        buf.slots[BUFFER_SLOT_FILE_TRUENAME.index()] = file_truename;
        Some(())
    }

    pub fn rename_buffer(&mut self, id: BufferId, name: Value) -> Option<()> {
        debug_assert!(name.is_string());
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let old_name = buf.name_value();
        buf.set_last_name_value(old_name);
        buf.set_name_value(name);
        Some(())
    }

    pub fn set_buffer_mark_emacs_byte_pos(
        &mut self,
        id: BufferId,
        pos: EmacsBytePos,
    ) -> Option<()> {
        // GNU `set_marker_both` on `BVAR (buf, mark)` attaches THAT marker to
        // `buf`; if a previous `set-marker` moved the mark marker into another
        // buffer, `attach_marker` unchains it there first.
        let mark = self.get(id)?.mark_marker;
        if let Some(other) = mark.buffer_id()
            && other != id
        {
            let _ = self.unlink_marker_ptr(other, mark.as_ptr());
        }
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_mark_emacs_byte_pos(pos);
        Some(())
    }

    pub fn set_buffer_last_window_start(
        &mut self,
        id: BufferId,
        lisp_char_pos: LispCharPos1,
    ) -> Option<()> {
        self.storage_mut().buffers.get_mut(&id)?.last_window_start =
            lisp_char_pos.max(LispCharPos1::ONE);
        Some(())
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn move_buffer_overlay_to_emacs_byte_range(
        &mut self,
        id: BufferId,
        overlay_id: Value,
        range: EmacsByteRange,
    ) -> Option<()> {
        let present = {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            let present = buf.overlays.get(overlay_id).is_some();
            buf.overlays
                .move_overlay_to_emacs_byte_range(overlay_id, range);
            present
        };
        // GNU modifies the overlay even when endpoints are unchanged. An absent
        // overlay retains this API's older owner-only invalidation behavior.
        if present {
            self.note_overlay_modification(id)?;
        } else {
            self.storage_mut()
                .buffers
                .get_mut(&id)?
                .increment_overlay_modified_tick();
        }
        Some(())
    }

    pub fn clear_buffer_mark(&mut self, id: BufferId) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        buf.mark_marker = MarkerRef::NONE;
        /* mark_byte removed */
        Some(())
    }

    pub fn set_buffer_local_property(
        &mut self,
        id: BufferId,
        name: &str,
        value: Value,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_buffer_local(name, value);
        Some(())
    }

    pub fn set_buffer_local_property_by_sym_id(
        &mut self,
        id: BufferId,
        sym_id: SymId,
        value: Value,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_buffer_local_by_sym_id(sym_id, value);
        Some(())
    }

    pub fn buffer_local_map(&self, id: BufferId) -> Option<Value> {
        Some(self.buffers.get(&id)?.local_map())
    }

    pub fn current_local_map(&self) -> Value {
        self.current_id_opt()
            .and_then(|id| self.buffer_local_map(id))
            .unwrap_or(Value::NIL)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_buffer_local_map(&mut self, id: BufferId, keymap: Value) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_local_map(keymap);
        Some(())
    }

    pub fn set_current_local_map(&mut self, keymap: Value) -> Option<()> {
        let id = self.current_id_opt()?;
        self.set_buffer_local_map(id, keymap)
    }

    pub fn set_buffer_local_void_property_by_sym_id(
        &mut self,
        id: BufferId,
        sym_id: SymId,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .set_buffer_local_void_by_sym_id(sym_id);
        Some(())
    }

    pub fn remove_buffer_local_property(
        &mut self,
        id: BufferId,
        name: &str,
    ) -> Option<Option<RuntimeBindingValue>> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        Some(buf.kill_buffer_local(name))
    }

    /// GNU `Fundo_boundary` (src/undo.c:251-282).
    ///
    /// The whole body is guarded by one early return: a buffer whose
    /// `buffer-undo-list` is `t` gets neither the boundary nor the
    /// editor-global saved point.  That guard is load-bearing for the *other*
    /// buffers -- `lisp/` calls `(undo-boundary)` unconditionally in three
    /// dozen places, each in whatever buffer happens to be current, and a
    /// disabled buffer must not spend a point saved for one that records.
    /// Which of `Fundo_boundary`'s two paths ran (GNU src/undo.c:251-282).
    ///
    /// GNU returns early for a buffer whose `buffer-undo-list' is `t'
    /// (:258-259) -- before it sets `undo-auto--last-boundary-cause' (:277) and
    /// before it saves the point/buffer pair (:278-279).  Naming the two
    /// outcomes is what lets the callers set that variable on exactly the path
    /// GNU sets it on: the boundary itself runs below the obarray and cannot
    /// reach a Lisp symbol, so without this the caller would have to guess, and
    /// the previous `Option<()>' gave it nothing to guess from -- the disabled
    /// path and the recorded path both returned `Some(())'.
    pub fn add_undo_boundary(&mut self, id: BufferId) -> Option<UndoBoundaryOutcome> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        let mut ul = buf.get_undo_list();
        match undo::UndoRecording::of(&ul) {
            undo::UndoRecording::Disabled => return Some(UndoBoundaryOutcome::UndoDisabled),
            undo::UndoRecording::Enabled => {}
        }
        undo::undo_list_boundary(&mut ul);
        // No truncation here: GNU's `Fundo_boundary' (src/undo.c:251-282)
        // only conses the boundary on.  Undo lists are shortened at garbage
        // collection, from `compact_buffer' (src/buffer.c:1854-1885) — see
        // `crate::emacs_core::undo::compact_buffers_for_gc'.
        buf.set_undo_list(ul);
        // GNU saves point AND buffer into the editor-global pair
        // (src/undo.c:278-279), overwriting whatever was there.
        buf.saved_point_before_command
            .save(id, buf.point_char_pos());
        Some(UndoBoundaryOutcome::Recorded)
    }

    pub fn record_undo_point_before_command(&mut self, id: BufferId) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&id)?;
        // GNU's command loop saves point AND buffer into the editor-global pair
        // (src/keyboard.c:1536-1537).  It runs for EVERY command-loop
        // iteration, including the minibuffer's own, which is what supersedes
        // the point saved for the buffer an `M-x` command later edits.
        buf.saved_point_before_command
            .save(id, buf.point_char_pos());
        Some(())
    }

    pub fn restore_buffer_emacs_byte_restriction(
        &mut self,
        id: BufferId,
        range: EmacsByteRange,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .narrow_to_emacs_byte_range(range);
        let _ = self.record_buffer_state_markers(id);
        Some(())
    }

    pub fn restore_buffer_accessible_region(
        &mut self,
        id: BufferId,
        snapshot: AccessibleBufferRegionSnapshot,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .restore_accessible_region(snapshot);
        let _ = self.record_buffer_state_markers(id);
        Some(())
    }

    pub fn restore_buffer_accessible_region_with_current_full_end(
        &mut self,
        id: BufferId,
        snapshot: AccessibleBufferRegionSnapshot,
    ) -> Option<()> {
        self.storage_mut()
            .buffers
            .get_mut(&id)?
            .restore_accessible_region_with_current_full_end(snapshot);
        let _ = self.record_buffer_state_markers(id);
        Some(())
    }

    #[inline(never)]
    pub fn save_current_restriction_state(&mut self) -> Option<SavedRestrictionState> {
        let buffer_id = self.current_buffer_id()?;
        let (begv, zv, len) = {
            let buffer = self.get(buffer_id)?;
            (
                buffer.point_min_emacs_byte_pos(),
                buffer.point_max_emacs_byte_pos(),
                buffer.total_emacs_byte_len(),
            )
        };
        let restriction = if begv == EmacsBytePos::ZERO && zv.get() == len.get() {
            SavedRestrictionKind::None
        } else {
            let beg_marker =
                self.create_marker_at_emacs_byte_pos(buffer_id, begv, InsertionType::Before);
            let end_marker =
                self.create_marker_at_emacs_byte_pos(buffer_id, zv, InsertionType::After);
            SavedRestrictionKind::Markers {
                // SAFETY: both pointers were just created and chained above.
                beg_marker: unsafe { MarkerRef::new(beg_marker) },
                end_marker: unsafe { MarkerRef::new(end_marker) },
            }
        };
        let labeled_restrictions = self.clone_labeled_restrictions(buffer_id).unwrap_or(None);
        Some(SavedRestrictionState {
            buffer_id,
            restriction,
            labeled_restrictions: labeled_restrictions.into(),
        })
    }

    #[tracing::instrument(level = "trace", skip(self))]
    pub fn reset_outermost_restrictions(&mut self) -> OutermostRestrictionResetState {
        if self.labeled_restrictions.is_empty() {
            return OutermostRestrictionResetState {
                affected_buffers: Vec::new(),
            };
        }
        let mut affected_buffers: Vec<BufferId> =
            self.labeled_restrictions.keys().copied().collect();
        affected_buffers.sort_by_key(|buffer_id| buffer_id.0);

        let mut retained_buffers = Vec::with_capacity(affected_buffers.len());
        for buffer_id in affected_buffers {
            let Some(range) = self.labeled_restriction_emacs_byte_range(buffer_id, true) else {
                self.replace_labeled_restrictions(buffer_id, None);
                continue;
            };
            if self
                .restore_buffer_emacs_byte_restriction(buffer_id, range)
                .is_some()
            {
                retained_buffers.push(buffer_id);
            } else {
                self.replace_labeled_restrictions(buffer_id, None);
            }
        }

        OutermostRestrictionResetState {
            affected_buffers: retained_buffers,
        }
    }

    #[tracing::instrument(level = "trace", skip(self, state))]
    pub fn restore_outermost_restrictions(&mut self, state: OutermostRestrictionResetState) {
        for buffer_id in state.affected_buffers {
            if let Some(range) = self.current_labeled_restriction_bounds(buffer_id) {
                let _ = self.restore_buffer_emacs_byte_restriction(buffer_id, range);
            } else {
                self.replace_labeled_restrictions(buffer_id, None);
            }
        }
    }

    pub fn restore_saved_restriction_state(&mut self, saved: SavedRestrictionState) {
        // GNU `save_restriction_restore_1` (src/editfns.c:3126) unconditionally
        // calls `invalidate_current_column ()`, even if bounds did not move or
        // the saved buffer is no longer live.
        crate::emacs_core::indent::invalidate_current_column();
        let buffer_id = saved.buffer_id;
        if !self.buffers.contains_key(&buffer_id) {
            self.replace_labeled_restrictions(buffer_id, None);
            return;
        }
        self.replace_labeled_restrictions(buffer_id, saved.labeled_restrictions.into_inner());
        match saved.restriction {
            SavedRestrictionKind::None => {
                let _ = self.widen_buffer_fully(buffer_id);
            }
            SavedRestrictionKind::Markers {
                beg_marker,
                end_marker,
            } => {
                let beg = self.marker_emacs_byte_pos(beg_marker);
                let end = self.marker_emacs_byte_pos(end_marker);
                if let (Some(begv), Some(zv), Some(len)) = (
                    beg,
                    end,
                    self.buffers
                        .get(&buffer_id)
                        .map(|buffer| buffer.total_emacs_byte_len()),
                ) {
                    let end = EmacsBytePos::ZERO.add_len(len);
                    let mut restored_begv = begv.min(end);
                    let mut restored_zv = zv.min(end);
                    if restored_begv > restored_zv {
                        std::mem::swap(&mut restored_begv, &mut restored_zv);
                    }
                    let _ = self.restore_buffer_emacs_byte_restriction(
                        buffer_id,
                        EmacsByteRange::new(restored_begv, restored_zv),
                    );
                }
                self.remove_marker(end_marker);
                self.remove_marker(beg_marker);
            }
        }
    }

    pub fn internal_labeled_narrow_to_emacs_byte_range(
        &mut self,
        buffer_id: BufferId,
        range: EmacsByteRange,
        label: Value,
    ) -> Option<()> {
        self.buffers.get(&buffer_id)?;
        if self.labeled_restriction_at(buffer_id, false).is_none() {
            self.push_labeled_restriction_for_current_bounds(
                buffer_id,
                LabeledRestrictionLabel::Outermost,
            )?;
        }
        self.restore_buffer_emacs_byte_restriction(buffer_id, range)?;
        self.push_labeled_restriction_for_current_bounds(
            buffer_id,
            LabeledRestrictionLabel::User(label),
        )?;
        Some(())
    }

    pub fn internal_labeled_widen(&mut self, buffer_id: BufferId, label: &Value) -> Option<()> {
        self.buffers.get(&buffer_id)?;
        if self.current_labeled_restriction_matches_label(buffer_id, label) {
            let _ = self.pop_labeled_restriction(buffer_id);
        }
        self.widen_buffer(buffer_id)
    }

    pub fn configure_buffer_undo_list(&mut self, id: BufferId, value: Value) -> Option<()> {
        {
            let buf = self.storage_mut().buffers.get_mut(&id)?;
            match value.kind() {
                ValueKind::T => {
                    buf.set_buffer_local_by_sym_id(WellKnown::BufferUndoList.id(), Value::T);
                }
                ValueKind::Nil => {
                    buf.set_buffer_local_by_sym_id(WellKnown::BufferUndoList.id(), Value::NIL);
                    buf.undo_state.set_recorded_first_change(false);
                }
                _other => {
                    buf.set_buffer_local(BUFFER_UNDO_LIST_NAME, value);
                }
            }
        }
        Some(())
    }

    /// Turn undo recording ON for `id`, GNU's `Fbuffer_enable_undo`
    /// (src/buffer.c:1845-1847):
    ///
    /// ```c
    ///   if (EQ (BVAR (XBUFFER (real_buffer), undo_list), Qt))
    ///     bset_undo_list (XBUFFER (real_buffer), Qnil);
    /// ```
    ///
    /// Enabling is a transition out of [`undo::UndoRecording::Disabled`], not an
    /// assignment: a buffer whose undo is already on keeps its history.  That
    /// distinction is load-bearing for indirect buffers, which share one undo
    /// list with their base (GNU copies the base's value in
    /// `make_indirect_buffer`, src/buffer.c:894, and re-syncs the pair on every
    /// buffer switch in `set_buffer_internal_2`, src/buffer.c:2352-2367), so an
    /// unconditional reset here erased the BASE buffer's history.
    pub(crate) fn enable_buffer_undo(&mut self, id: BufferId) -> Option<()> {
        let undo_list = self.buffers.get(&id)?.get_undo_list();
        match undo::UndoRecording::of(&undo_list) {
            undo::UndoRecording::Disabled => self.configure_buffer_undo_list(id, Value::NIL),
            undo::UndoRecording::Enabled => Some(()),
        }
    }

    // No `undo_buffer' here.  There used to be a third undo replay loop at
    // this spot, reachable only through a Rust `undo' subr that preloaded
    // Lisp shadowed in every real session (DIVERGENCES.md 150).  It popped
    // groups off `buffer-undo-list' DESTRUCTIVELY, where GNU's `undo'
    // (lisp/simple.el:3466) never removes anything from that list -- it
    // walks `pending-undo-list' and pushes redo records -- and it could not
    // run an `apply' entry at all, because this layer has no evaluator.
    // Replay belongs to `primitive-undo' (lisp/simple.el:3645), which is
    // Lisp, and this layer's job is RECORDING.

    /// Generate a unique buffer name.  If `base` is not taken, returns it
    /// unchanged; otherwise follows GNU `generate-new-buffer-name`.
    pub fn generate_new_buffer_name(&self, base: &str) -> String {
        self.generate_new_buffer_name_ignoring_with_random(base, None, || {
            neovm_value::random::emacs_get_random()
        })
    }

    /// Generate a unique buffer name, allowing `ignore` to be reused even if
    /// a live buffer already owns that name.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn generate_new_buffer_name_ignoring(
        &self,
        base: &str,
        ignore: Option<&str>,
    ) -> String {
        self.generate_new_buffer_name_ignoring_with_random(base, ignore, || {
            neovm_value::random::emacs_get_random()
        })
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn generate_new_buffer_name_ignoring_with_random(
        &self,
        base: &str,
        ignore: Option<&str>,
        mut random: impl FnMut() -> i64,
    ) -> String {
        if ignore == Some(base) || self.find_buffer_by_name(base).is_none() {
            return base.to_string();
        }
        let genbase = if base.as_bytes().first() == Some(&b' ') {
            let random_suffix = random().rem_euclid(1_000_000);
            let candidate = format!("{base}-{random_suffix}");
            if self.find_buffer_by_name(&candidate).is_none() {
                return candidate;
            }
            candidate
        } else {
            base.to_string()
        };
        let mut n = 2u64;
        loop {
            let candidate = format!("{genbase}<{n}>");
            if ignore == Some(candidate.as_str()) || self.find_buffer_by_name(&candidate).is_none()
            {
                return candidate;
            }
            n += 1;
        }
    }

    /// Create a marker in `buffer_id` at byte position `pos` with the given
    /// insertion type.  Returns the new marker's id and the raw
    /// `MarkerObj` pointer for the backing allocation.
    ///
    /// The backing `MarkerObj` is allocated via the tagged heap and
    /// spliced onto the owning buffer's intrusive chain. Chain
    /// membership is NOT a GC root: `unchain_dead_markers` splices out
    /// any MarkerObj that isn't marked by the mark phase, so Lisp-side
    /// code must keep a live `Value` reference (or an explicit root —
    /// see `BufferStateMarkers` for the pt/begv/zv case) for the
    /// marker to survive GC. Callers that need to re-register this marker
    /// later (e.g. state-marker buffer switch plumbing) should retain the
    /// returned pointer and pass it to `register_marker_id_at_emacs_byte_pos`
    /// after first calling `chain_unlink` on the
    /// owning buffer's `BufferText` to satisfy the
    /// `chain_splice_at_head` precondition.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn create_marker_at_emacs_byte_pos(
        &mut self,
        buffer_id: BufferId,
        pos: EmacsBytePos,
        insertion_type: InsertionType,
    ) -> *mut neovm_value::tagged::header::MarkerObj {
        let marker_ptr = Self::allocate_marker_node(buffer_id, insertion_type);
        // SAFETY: `allocate_marker_node` just built this MarkerObj. It is
        // live, not on a chain, and not collected during registration. The
        // marker chain is weak (`unchain_dead_markers` drops unmarked nodes),
        // so it is not a root. The caller must root the node before a later
        // collection.
        let _ = unsafe {
            self.register_marker_at_emacs_byte_pos(marker_ptr, buffer_id, pos, insertion_type)
        };
        marker_ptr
    }

    pub fn create_marker_at_anchor(
        &mut self,
        buffer_id: BufferId,
        position: TextPositionAnchor,
        insertion_type: InsertionType,
    ) -> *mut neovm_value::tagged::header::MarkerObj {
        let marker_ptr = Self::allocate_marker_node(buffer_id, insertion_type);
        // SAFETY: the node was just allocated. It is live, not on a chain,
        // and not collected during registration. The marker chain is weak
        // and is not a root.
        let _ = unsafe {
            self.register_marker_at_anchor(marker_ptr, buffer_id, position, insertion_type)
        };
        marker_ptr
    }

    fn allocate_marker_node(
        buffer_id: BufferId,
        insertion_type: InsertionType,
    ) -> *mut neovm_value::tagged::header::MarkerObj {
        // Allocate a backing MarkerObj so the new chain has a valid node.
        // Position fields are overwritten inside register_marker; starting
        // values are placeholders.
        let marker_value =
            neovm_value::value::Value::make_marker(neovm_value::heap_types::LispMarker::new(
                neovm_value::heap_types::MarkerBuffer::attached(buffer_id),
                CharPos0::default(),
                EmacsBytePos::default(),
                insertion_type == InsertionType::After,
                true,
            ));
        marker_value
            .as_veclike_ptr()
            .expect("freshly allocated marker should have a veclike ptr")
            as *mut neovm_value::tagged::header::MarkerObj
    }

    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` not currently on a chain, and not
    /// collected during this call.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) unsafe fn register_marker_at_emacs_byte_pos(
        &mut self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        buffer_id: BufferId,
        pos: EmacsBytePos,
        insertion_type: InsertionType,
    ) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&buffer_id)?;
        // SAFETY: the caller upholds this function's contract.
        unsafe { buf.register_marker_at_emacs_byte_pos(marker_ptr, pos, insertion_type) };
        Some(())
    }

    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` not currently on a chain, and not
    /// collected during this call.
    pub(crate) unsafe fn register_marker_at_anchor(
        &mut self,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        buffer_id: BufferId,
        position: TextPositionAnchor,
        insertion_type: InsertionType,
    ) -> Option<()> {
        let buf = self.storage_mut().buffers.get_mut(&buffer_id)?;
        // SAFETY: the caller upholds this function's contract.
        unsafe { buf.register_marker_at_anchor(marker_ptr, position, insertion_type) };
        Some(())
    }

    #[cfg(test)]
    pub(crate) fn marker_anchor_position(&self, marker: MarkerRef) -> Option<TextPositionAnchor> {
        marker.anchor()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_emacs_byte_pos(&self, marker: MarkerRef) -> Option<EmacsBytePos> {
        marker.anchor().map(TextPositionAnchor::emacs_byte_pos)
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_char_pos(&self, marker: MarkerRef) -> Option<CharPos0> {
        marker.anchor().map(TextPositionAnchor::char_pos)
    }

    #[cfg(feature = "test-support")]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn marker_value(&self, marker: MarkerRef) -> Option<Value> {
        marker.as_value()
    }

    pub(crate) fn unlink_marker_ptr(
        &self,
        buffer_id: BufferId,
        ptr: *mut neovm_value::tagged::header::MarkerObj,
    ) -> Option<()> {
        self.buffers.get(&buffer_id)?.unlink_marker_ptr(ptr);
        Some(())
    }

    /// See `Buffer::move_marker_ptr_to_emacs_byte_pos`.
    ///
    /// # Safety
    /// `marker_ptr` is a live `MarkerObj` already on `buffer_id`'s chain.
    /// The caller roots it.
    pub(crate) unsafe fn move_marker_ptr_to_emacs_byte_pos(
        &self,
        buffer_id: BufferId,
        marker_ptr: *mut neovm_value::tagged::header::MarkerObj,
        pos: EmacsBytePos,
    ) -> Option<()> {
        // SAFETY: the caller upholds this function's contract.
        unsafe {
            self.buffers
                .get(&buffer_id)?
                .move_marker_ptr_to_emacs_byte_pos(marker_ptr, pos);
        }
        Some(())
    }

    pub fn move_marker_ref_to_anchor(
        &mut self,
        buffer_id: BufferId,
        marker: MarkerRef,
        position: TextPositionAnchor,
    ) -> Option<()> {
        if marker.is_chained() && marker.buffer_id() == Some(buffer_id) {
            self.storage_mut()
                .buffers
                .get_mut(&buffer_id)?
                .move_marker_ref_to_anchor(marker, position);
            return Some(());
        }
        let insertion_type = marker.insertion_type();
        if marker.is_chained() || marker.buffer_id().is_some() {
            self.remove_marker(marker);
        }
        // SAFETY: `marker` is a live `MarkerRef` under the rooting contract,
        // and any prior chain membership was removed above.
        unsafe {
            self.register_marker_at_anchor(marker.as_ptr(), buffer_id, position, insertion_type)
        }
    }

    pub(crate) fn unchain_marker_value(&mut self, marker: &Value) {
        if !marker.is_marker() {
            return;
        }
        let Some(ptr) = marker
            .as_veclike_ptr()
            .map(|p| p as *mut neovm_value::tagged::header::MarkerObj)
        else {
            return;
        };
        // SAFETY: `marker.is_marker()` was verified above, so `ptr` is the
        // live `MarkerObj` veclike payload.
        let marker_ref = unsafe { MarkerRef::new(ptr) };
        if let Some(buffer_id) = marker_ref.buffer_id() {
            let _ = self.unlink_marker_ptr(buffer_id, ptr);
            let _ = marker.with_marker_data_mut(|data| data.detach());
        }
        if marker_ref.is_chained() {
            self.remove_marker(marker_ref);
        }
    }

    pub(crate) fn register_marker_value_at_emacs_byte_pos(
        &mut self,
        marker: &Value,
        buffer_id: Option<BufferId>,
        byte_pos: Option<EmacsBytePos>,
    ) {
        if !marker.is_marker() {
            return;
        }
        let Some(ptr) = marker
            .as_veclike_ptr()
            .map(|p| p as *mut neovm_value::tagged::header::MarkerObj)
        else {
            return;
        };
        // SAFETY: `marker.is_marker()` was verified above, so `ptr` is the
        // live `MarkerObj` veclike payload.
        let marker_ref = unsafe { MarkerRef::new(ptr) };
        let ins_type = marker_ref.insertion_type();

        if let (Some(buf_id), Some(pos)) = (buffer_id, byte_pos)
            && marker_ref.is_chained()
            && marker_ref.buffer_id() == Some(buf_id)
        {
            // SAFETY: `ptr` is the live marker Value's object, already chained
            // on `buf_id`.
            let _ = unsafe { self.move_marker_ptr_to_emacs_byte_pos(buf_id, ptr, pos) };
            return;
        }

        if marker_ref.is_chained() || marker_ref.buffer_id().is_some() {
            self.unchain_marker_value(marker);
        }

        if let (Some(buf_id), Some(pos)) = (buffer_id, byte_pos) {
            // SAFETY: `ptr` is the live marker Value, unchained above when attached.
            let _ = unsafe { self.register_marker_at_emacs_byte_pos(ptr, buf_id, pos, ins_type) };
        }
    }

    /// Phase 10D: write the global default for a `BUFFER_OBJFWD`
    /// slot, propagating the new default to every live buffer
    /// whose `local_flags` bit for that slot is clear.
    ///
    /// Mirrors GNU `set_default_internal` SYMBOL_FORWARDED arm
    /// (`data.c:2044-2078`): the new default is stored in
    /// `buffer_defaults` and broadcast into every buffer that
    /// shares the global value (i.e. has not made the variable
    /// local). Always-local slots (`local_flags_idx == -1`) are
    /// per-buffer in every buffer, so the propagation is a no-op
    /// for them — only `buffer_defaults` is updated.
    pub fn set_buffer_default_slot(&mut self, info: &BufferSlotInfo, value: Value) {
        debug_assert!(info.offset.index() < BUFFER_SLOT_COUNT);
        self.storage_mut().buffer_defaults[info.offset.index()] = value;
        if info.local_flags_idx >= 0 {
            // Conditional slot: propagate to non-local buffers.
            for buf in self.storage_mut().buffers.values_mut() {
                if !buf.slot_local_flag(info.offset) {
                    buf.set_slot(info.offset, value);
                }
            }
        }
    }

    /// Remove a marker registration from its owning buffer.
    ///
    /// Mirrors GNU `unchain_marker` (`src/marker.c:684`): the marker's buffer
    /// field names the chain to walk, so a normal removal must not scan every
    /// live buffer. The all-buffer fallback is only for the defensive case
    /// where a marker still claims chain membership after its buffer slot was
    /// cleared or points at a dead buffer.
    pub fn remove_marker(&mut self, marker: MarkerRef) {
        if marker.is_null() {
            return;
        }
        if let Some(buffer_id) = marker.buffer_id() {
            if let Some(buf) = self.storage_mut().buffers.get_mut(&buffer_id) {
                buf.remove_marker_entry(marker);
            }
            if !marker.is_chained() {
                return;
            }
        }
        if marker.is_chained() {
            for buf in self.storage_mut().buffers.values_mut() {
                buf.remove_marker_entry(marker);
            }
        }
    }

    // pdump accessors
    /// Live buffers in id order (deterministic for the dump image).
    #[doc(hidden)]
    pub fn dump_buffers(&self) -> impl Iterator<Item = (BufferId, &Buffer)> {
        self.buffers.iter()
    }
    #[doc(hidden)]
    pub fn dump_buffer_order(&self) -> &[BufferId] {
        &self.buffer_order
    }
    #[doc(hidden)]
    pub fn dump_current(&self) -> Option<BufferId> {
        self.current_id_opt()
    }
    #[doc(hidden)]
    pub fn dump_next_id(&self) -> u64 {
        self.next_id
    }
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)]
    pub fn from_dump(
        mut buffers: FxHashMap<BufferId, Buffer>,
        current: Option<BufferId>,
        next_id: u64,
        dumped_buffer_order: Option<&[BufferId]>,
        dumped_buffer_defaults: Option<&[neovm_value::value::Value]>,
        default_text_backend_kind: ImplementedBufferTextBackendKind,
        saved_point_before_command: SavedPointBeforeCommand,
    ) -> Self {
        // The restored editor gets ONE saved-point cell, like GNU's statics on
        // a fresh startup.  Attaching here rather than trusting the caller is
        // what keeps a restored buffer from carrying a private cell forward.
        for buffer in buffers.values_mut() {
            buffer.saved_point_before_command = saved_point_before_command.clone();
        }
        let indirect_buffers: Vec<(BufferId, BufferId)> = buffers
            .iter()
            .filter_map(|(id, buffer)| buffer.base_buffer.map(|base_id| (*id, base_id)))
            .collect();
        for (buffer_id, base_id) in indirect_buffers {
            // Borrow base buffer's text/undo state directly from the
            // map. `BufferText::Clone` is a deep clone (it allocates a
            // fresh `Rc<RefCell<BufferTextStorage>>`), so cloning a
            // base Buffer first and then `shared_clone`ing its text
            // would link the indirect buffer to the *temporary* base,
            // not the one in `buffers`. Use `shared_clone` directly on
            // the base buffer's `BufferText` to preserve Rc identity.
            // The visited-file modtime cell is the third thing an indirect
            // buffer borrows from its base (GNU `record_first_change` follows
            // `b->base_buffer`, src/undo.c:213-214) and it has exactly the
            // same aliasing hazard as the two above: `share_own` hands out the
            // base's live cell, `clone()` would hand out a copy.
            let (shared_text, shared_undo, base_modtime) = match buffers.get(&base_id) {
                Some(root) => (
                    root.text.shared_clone(),
                    root.undo_state.clone(),
                    root.modtime.share_own(),
                ),
                None => continue,
            };
            let Some(buffer) = buffers.get_mut(&buffer_id) else {
                continue;
            };
            buffer.text = shared_text;
            buffer.undo_state = shared_undo;
            buffer.modtime.reset_as_indirect_of(base_modtime);
        }

        // Seed `buffer_defaults` from BUFFER_SLOT_INFO's install-time
        // defaults, then overlay any values the dump carried. The
        // overlay preserves runtime defaults set by `setq-default`
        // during pdump creation (e.g. bindings.el's rich
        // `mode-line-format` list); the seed provides backward
        // compatibility for older dumps that didn't carry the
        // `buffer_defaults` field.
        let slot_seeds = materialize_slot_defaults();
        let mut buffer_defaults = materialize_buffer_defaults();
        if let Some(dumped) = dumped_buffer_defaults {
            for (idx, value) in dumped.iter().enumerate() {
                if idx >= BUFFER_SLOT_COUNT {
                    break;
                }
                buffer_defaults[idx] = *value;
            }
        }
        let mut manager = Self::with_owned_storage(BufferStorage {
            buffers: LiveBuffers::from_map(buffers),
            buffer_order: Vec::new(),
            buffer_order_observer: None,
            host_mirrors_owed: HostMirrorMask::EMPTY,
            next_id,
            labeled_restrictions: FxHashMap::default(),
            dead_buffers: FxHashMap::default(),
            default_text_backend_kind,
            buffer_defaults,
            saved_point_before_command,
            slot_seeds,
            minibuffer_pool: MinibufferPool::default(),
            armed_killed_buffers: rustc_hash::FxHashSet::default(),
            delisted_for_kill: Vec::new(),
        });
        manager.set_current_id(current);
        if let Some(dumped_order) = dumped_buffer_order {
            let mut seen = HashSet::new();
            for id in dumped_order {
                if manager.buffers.contains_key(id) && seen.insert(*id) {
                    manager.storage_mut().buffer_order.push(*id);
                }
            }
            let mut missing: Vec<BufferId> = manager
                .buffers
                .keys()
                .filter(|id| seen.insert(*id))
                .collect();
            missing.sort_by_key(|id| id.0);
            // The dumped order is GNU's `Vbuffer_alist`, and every listed
            // live buffer is on it. A live buffer absent from it was
            // delisted by a `kill-buffer` whose last window repair signalled
            // (see [`BufferListing`]); it stays unlisted, as GNU's dumped
            // alist keeps it.
            manager.storage_mut().delisted_for_kill = missing;
        } else {
            manager.storage_mut().buffer_order = manager.buffers.keys().collect();
            manager.storage_mut().buffer_order.sort_by_key(|id| id.0);
            if let Some(current) = manager.current_id_opt()
                && manager.buffers.contains_key(&current)
            {
                manager.note_buffer_order_head(current);
            }
        }
        manager
    }
}

impl Default for BufferManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GcTrace for BufferManager {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        self.trace_roots_with(&mut |value| roots.push(value));
    }

    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for buffer in self.buffers.values() {
            visit(buffer.name);
            visit(buffer.last_name);
            buffer.text.trace_text_prop_roots_with(visit);
            visit(buffer.undo_state.list());
            buffer.overlays.trace_roots_with(visit);
            // BUFFER_OBJFWD slot table holds Lisp values that must
            // be GC-rooted. Mirrors GNU's `mark_buffer` walking the
            // C-side BVAR slots in `alloc.c`.
            for slot in &buffer.slots {
                visit(*slot);
            }
            // Phase 10F: `local_var_alist` is the single source of
            // truth for non-slot per-buffer bindings. The cons
            // cells forming the alist must be rooted (along with
            // every entry's value). A single push of the alist
            // head is sufficient — the GC's reachability walk
            // follows the spine.
            visit(buffer.local_var_alist.as_lisp_alist());
            // `local_map` (buffer's keymap) must also be rooted.
            visit(buffer.keymap);
            // GNU stores the buffer mark in `BVAR (buffer, mark)`, so
            // `mark_vectorlike (&buffer->header)` in `mark_buffer` roots it
            // with the rest of the buffer's Lisp slots.  Neomacs stores the
            // same live marker as a raw pointer in Buffer; synthesize the
            // tagged Value here so GC does not reclaim it while the buffer
            // remains live.
            if let Some(value) = buffer.mark_marker.as_value() {
                visit(value);
            }
            // T8 C-1: the noncurrent PT/BEGV/ZV markers stashed in
            // `state_markers` are referenced only by raw pointers and
            // the intrusive marker chain. Neither is a GC root on its
            // own: the chain is spliced by `unchain_dead_markers` in
            // the mark/sweep gap, so anything not independently marked
            // would be freed here and leave `BufferStateMarkers`
            // holding dangling pointers. Synthesize a Value for each
            // `MarkerObj*` and seed it into the root set so the mark
            // phase walks them. Mirrors GNU `mark_buffer` walking the
            // buffer's `pt_marker` / `begv_marker` / `zv_marker`
            // `Lisp_Object` BVAR slots in `alloc.c`.
            if let Some(sm) = buffer.state_markers {
                // SAFETY: the pointers were obtained from
                // `as_veclike_ptr()` on freshly allocated marker
                // values in `create_marker` and stored in
                // `state_markers`; they remain valid as long as the
                // buffer exists. `from_veclike_ptr` is a pure bit-cast
                // to the tagged encoding.
                for marker in [sm.pt_marker, sm.begv_marker, sm.zv_marker] {
                    if let Some(value) = marker.as_value() {
                        visit(value);
                    }
                }
            }
        }
        for (id, buffer) in &self.dead_buffers {
            if !self.armed_killed_buffers.contains(id) {
                buffer.trace_killed_roots_with(visit);
            }
        }
        // Phase 10D: `buffer_defaults` holds the global default
        // values for every per-buffer slot. Mirrors GNU's
        // `mark_buffer (&buffer_defaults)` in `alloc.c`.
        for slot in &self.buffer_defaults {
            visit(*slot);
        }
        // Seeds for new buffers, e.g. GNU's `staticpro (&QSFundamental)`.
        for slot in &self.slot_seeds {
            visit(*slot);
        }
        for restrictions in self.labeled_restrictions.values() {
            for restriction in restrictions {
                if let LabeledRestrictionLabel::User(label) = restriction.label {
                    visit(label);
                }
                // The bounds markers are non-owning references; an unmarked
                // marker is spliced out and freed by unchain_dead_markers,
                // silently widening the restriction. Synthesize Lisp handles
                // so the mark phase walks them (same hazard and fix as
                // state_markers above; GNU keeps these alive via staticpro'd
                // narrowing_locks, editfns.c).
                if let Some(value) = restriction.beg_marker().as_value() {
                    visit(value);
                }
                if let Some(value) = restriction.end_marker().as_value() {
                    visit(value);
                }
            }
        }
    }
}

// ===========================================================================
// Tests
// ===========================================================================

// Cold proof-1 collector projection; no change to the serial root walk.
#[path = "parallel_roots.rs"]
mod parallel_roots;

impl BufferLocalView for Buffer {
    #[inline]
    fn buffer_id(&self) -> BufferId {
        self.id
    }

    #[inline]
    fn slot_value(&self, slot: BufferSlot) -> Value {
        self.slots[slot.index()]
    }

    #[inline]
    fn local_binding(
        &self,
        id: SymId,
        localized: bool,
    ) -> Option<neovm_value::value::RuntimeBindingValue> {
        self.get_buffer_local_binding_by_sym_id_gated(id, localized)
    }

    #[inline]
    fn local_binding_cell(&self, id: SymId) -> Option<Value> {
        self.local_variable_binding_cell(id)
    }
}

#[doc(hidden)]
impl Buffer {
    #[inline]
    pub fn slots(&self) -> &[neovm_value::value::Value; BUFFER_SLOT_COUNT] {
        &self.slots
    }
    /// Direct O(1) read of `buffer-invisibility-spec` (always-local slot 17).
    #[inline]
    pub fn invisibility_spec_slot_value(&self) -> Value {
        self.slots[BUFFER_SLOT_INVISIBILITY_SPEC.index()]
    }
    #[inline]
    pub fn slots_mut(&mut self) -> &mut [neovm_value::value::Value; BUFFER_SLOT_COUNT] {
        self.bump_display_var_write_epoch();
        &mut self.slots
    }
    #[inline]
    pub fn base_buffer(&self) -> Option<BufferId> {
        self.base_buffer
    }
    #[inline]
    pub fn modtime_size(&self) -> Option<i64> {
        self.modtime_size
    }
    #[inline]
    pub fn set_modtime_size(&mut self, value: Option<i64>) {
        self.modtime_size = value;
    }
    #[inline]
    pub fn last_selected_window(&self) -> Option<WindowId> {
        self.last_selected_window
    }
    #[inline]
    pub fn set_last_selected_window(&mut self, value: Option<WindowId>) {
        self.last_selected_window = value;
    }
    #[inline]
    pub fn last_window_start(&self) -> LispCharPos1 {
        self.last_window_start
    }
    #[inline]
    pub fn set_last_window_start(&mut self, value: LispCharPos1) {
        self.last_window_start = value;
    }
    #[inline]
    pub fn local_flags(&self) -> u64 {
        self.local_flags
    }
    #[inline]
    pub fn autosave_modified_tick(&self) -> i64 {
        self.autosave_modified_tick
    }
    #[inline]
    pub fn state_markers(&self) -> Option<BufferStateMarkers> {
        self.state_markers
    }
    #[inline]
    pub fn line_number_anchor(&self) -> &std::cell::Cell<Option<ModeLineNumberAnchor>> {
        &self.line_number_anchor
    }
    #[inline]
    pub fn mark_marker(&self) -> MarkerRef {
        self.mark_marker
    }
}

#[doc(hidden)]
impl ModeLineNumberAnchor {
    #[inline]
    pub fn accessible_start(&self) -> EmacsBytePos {
        self.accessible_start
    }
    #[inline]
    pub fn line_start(&self) -> EmacsBytePos {
        self.line_start
    }
    #[inline]
    pub fn line_number(&self) -> usize {
        self.line_number
    }
}

#[doc(hidden)]
impl ModeLineNumberAnchor {
    #[inline]
    pub const fn new(
        accessible_start: EmacsBytePos,
        line_start: EmacsBytePos,
        line_number: usize,
    ) -> Self {
        Self {
            accessible_start,
            line_start,
            line_number,
        }
    }
}

#[cfg(test)]
static LONG_LINE_FULL_SCANS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
#[path = "buffer/tests/buffer_test.rs"]
mod tests;

#[cfg(test)]
#[path = "buffer/tests/world_storage_test.rs"]
mod world_storage_tests;

#[cfg(test)]
#[path = "buffer/tests/slot_seeds_test.rs"]
mod slot_seeds_tests;

/// Whether a switch of the current buffer counts as a selection for
/// `other-buffer` (GNU `record_buffer`, src/buffer.c:1658), or is internal
/// work that leaves the buffer lists alone (`set_buffer_internal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferRecording {
    Recorded,
    Unrecorded,
}

/// What a raw switch of the current buffer did.
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferSwitch {
    /// The buffer is dead; the current buffer is unchanged.
    Deleted,
    /// The buffer is current. HOST_MIRRORS holds the host-mirrored variables
    /// the buffer left or the buffer entered may hold a local of (every one,
    /// when no live buffer was left), plus any an adoption owed: the host
    /// copies a switch owes a republish, as GNU's `set_buffer_internal_2`
    /// swaps only those two buffers' bindings (src/buffer.c:2374-2391). It
    /// is empty when the buffer was already current and nothing was owed.
    /// One variant for both, so the seam decodes a switch with one test.
    Selected { host_mirrors: HostMirrorMask },
}

impl BufferManager {
    /// Owe OWED to the next switch: a buffer became current outside the
    /// Context seam, which no one republished for.
    pub(crate) fn owe_host_mirrors(&mut self, owed: HostMirrorMask) {
        self.storage_mut().host_mirrors_owed |= owed;
    }

    /// The host mirrors the next switch owes beyond its two buffers.
    pub(crate) fn host_mirrors_owed(&self) -> HostMirrorMask {
        self.host_mirrors_owed
    }
}
