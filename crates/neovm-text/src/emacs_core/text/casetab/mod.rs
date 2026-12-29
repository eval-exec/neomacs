//! Case-table support for Emacs case conversion.
//!
//! Provides a `CaseTable` struct holding upcase/downcase/canonicalize/equivalences
//! mappings, a `CaseTableManager` with standard ASCII case tables pre-initialized,
//! and pure builtins for case-table predicates and character case conversion.

use neovm_value::error::LispCondition;
use neovm_value::error::expect_args;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::intern::{SymId, intern};
use neovm_value::tagged::SymbolMode;
use neovm_value::value::*;

use std::cell::{Cell, RefCell};

thread_local! {
    static STANDARD_CASE_TABLE_OBJECT: RefCell<Option<Value>> = const { RefCell::new(None) };
    static STANDARD_CASE_TABLE_HEAP: Cell<usize> = const { Cell::new(0) };
}

#[doc(hidden)]
pub mod retirement;

/// Clear cached thread-local case table (must be called when heap changes).
pub fn reset_casetab_thread_locals() {
    STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow_mut() = None);
    STANDARD_CASE_TABLE_HEAP.with(|owner| {
        owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
    });
}

/// Install the cached standard-table object (the core-side
/// `set-standard-case-table` entry); the cache itself stays private to text.
#[doc(hidden)]
pub fn cache_standard_case_table_object(table: Value) {
    STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow_mut() = Some(table));
}

/// Record the tagged-heap identity of the cached standard table.
#[doc(hidden)]
pub fn cache_standard_case_table_heap(heap_identity: usize) {
    STANDARD_CASE_TABLE_HEAP.with(|owner| owner.set(heap_identity));
}

/// Collect GC roots from the cached case table.
pub fn collect_casetab_gc_roots(roots: &mut Vec<Value>, heap_identity: usize) {
    if STANDARD_CASE_TABLE_HEAP.with(Cell::get) != heap_identity {
        return;
    }
    STANDARD_CASE_TABLE_OBJECT.with(|slot| {
        if let Some(v) = *slot.borrow() {
            roots.push(v);
        }
    });
}

/// Invalidate the cached standard case table when an extra slot of that
/// exact table is mutated via `set-char-table-extra-slot`, so subsequent
/// `current-case-table` checks re-run full validation.
pub(crate) fn invalidate_standard_case_table_cache_if_eq(table: Value) {
    STANDARD_CASE_TABLE_OBJECT.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_some_and(|cached| cached.bits() == table.bits()) {
            *guard = None;
        }
    });
}

/// Restore the explicit standard-table cache without changing hot case lookups.
#[doc(hidden)]
pub fn activate_casetab_thread_locals(table: Option<Value>) {
    STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow_mut() = table);
    STANDARD_CASE_TABLE_HEAP.with(|owner| {
        owner.set(neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0))
    });
}

// ---------------------------------------------------------------------------
// CaseTable
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// CaseTableManager
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Signal `wrong-type-argument` with a predicate name.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn wrong_type(pred: &'static str, got: &Value) -> Flow {
    signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol(pred), *got],
    )
}

/// Extract a character from a Value (Int or Char), signal otherwise.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
fn expect_char(value: &Value) -> Result<char, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) => {
            neovm_value::emacs_char::character_code_to_rust_char(c).ok_or_else(|| {
                signal(
                    "error",
                    vec![Value::string("Invalid character code"), *value],
                )
            })
        }
        _other => Err(wrong_type("characterp", value)),
    }
}

// ---------------------------------------------------------------------------
// Builtins
// ---------------------------------------------------------------------------

/// `(case-table-p OBJ)` -- return t if OBJ is a case table.
///
/// A case table is a char-table with `case-table` sub-type and 3 extra slots
/// (upcase, canonicalize, equivalences).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_case_table_p(args: &[Value]) -> EvalResult {
    builtin_case_table_p_with_symbols(&args, SymbolMode::Bare)
}

pub(crate) fn builtin_case_table_p_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("case-table-p", &args, 1)?;
    Ok(Value::bool_val(is_case_table_with_symbols(&args[0], mode)))
}

// ---------------------------------------------------------------------------
// Case-table as char-table
// ---------------------------------------------------------------------------

// Phase 10D holdout 5: per-buffer case-table char-table now lives in
// `Buffer::slots[BUFFER_SLOT_CASE_TABLE.index()]`. NeoMacs collapses GNU's four
// separate `downcase_table_` / `upcase_table_` / `case_canon_table_` /
// `case_eqv_table_` BVAR slots (`buffer.h:408-417`) into a single
// downcase char-table whose extras[0..2] hold the upcase / canonicalize /
// equivalence subsidiary tables — the same value shape `Fcurrent_case_table`
// returns. The slot is non-Lisp-visible (`install_as_forwarder: false`),
// always-local (`local_flags_idx == -1`, matching GNU `buffer.c:4731-4734`).
// Reads/writes happen through `(current-case-table)` / `(set-case-table)`.
const STANDARD_CASE_TABLE_SYMBOL: &str = "neovm--standard-case-table-object";

/// The variable holding the standard case table: storage for what GNU
/// keeps in C globals (`Vascii_downcase_table`, casetab.c), so never a
/// thread projection (admission leaves it as it is).
#[inline(always)]
#[doc(hidden)]
pub fn standard_case_table_object_symbol_id() -> SymId {
    static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYMBOL.get_or_init(|| intern(STANDARD_CASE_TABLE_SYMBOL))
}

/// Create the standard case table: a char-table with `case-table` subtype,
/// 3 extra slots (upcase, canonicalize, equivalences), and ASCII case mappings.
fn case_table_sym_id() -> SymId {
    static ID: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *ID.get_or_init(|| intern("case-table"))
}

fn make_standard_case_table_value() -> Value {
    // GNU `init_casetab_once' (casetab.c): four `case-table' char-tables,
    // each carrying the purpose's three extra slots, filled for ASCII.
    // `set_case_table' later points canon's third slot at eqv.  These are
    // real char-tables, so a lookup indexes instead of scanning the pairs
    // `characters.el' adds for every cased character.
    let down = make_empty_case_table();
    let up = make_empty_case_table();
    let canon = make_empty_case_table();
    let eqv = make_empty_case_table();
    for i in 0i64..128 {
        let lower = if (b'A' as i64..=b'Z' as i64).contains(&i) {
            i + (b'a' as i64 - b'A' as i64)
        } else {
            i
        };
        let upper = if (b'a' as i64..=b'z' as i64).contains(&i) {
            i + (b'A' as i64 - b'a' as i64)
        } else {
            i
        };
        let other = if lower != i { lower } else { upper };
        super::chartable::ct_set_single(&down, i, Value::fixnum(lower));
        super::chartable::ct_set_single(&up, i, Value::fixnum(upper));
        super::chartable::ct_set_single(&canon, i, Value::fixnum(lower));
        super::chartable::ct_set_single(&eqv, i, Value::fixnum(other));
    }
    set_case_table_extra(down, 0, up);
    set_case_table_extra(down, 1, canon);
    set_case_table_extra(down, 2, eqv);
    set_case_table_extra(canon, 2, eqv);
    down
}

/// Build a custom case table equal to the standard ASCII table but with one
/// extra uppercase/lowercase pair installed, exactly as Lisp's
/// `(set-case-syntax-pair UC LC (copy-case-table (standard-case-table)))`
/// does (`lisp/case-table.el`): downcase[UC]=LC, downcase[LC]=LC, upcase[UC]=UC,
/// upcase[LC]=UC. The canon/eqv extras are left nil so they are recomputed from
/// the down/up tables by `ensure_case_table_derived_slots` (GNU `set_case_table`).
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn make_case_table_with_pair(uc: i64, lc: i64) -> Value {
    let mut downcase_pairs = Vec::with_capacity(128);
    let mut upcase_pairs = Vec::with_capacity(128);

    for i in 0i64..128 {
        let down = if (b'A' as i64..=b'Z' as i64).contains(&i) {
            i + (b'a' as i64 - b'A' as i64)
        } else {
            i
        };
        downcase_pairs.push((i, Value::fixnum(down)));

        let up = if (b'a' as i64..=b'z' as i64).contains(&i) {
            i + (b'A' as i64 - b'a' as i64)
        } else {
            i
        };
        upcase_pairs.push((i, Value::fixnum(up)));
    }

    // Apply the pair (set-case-syntax-pair UC LC).
    for (key, val) in [(uc, lc), (lc, lc)] {
        if let Some(slot) = downcase_pairs.get_mut(key as usize) {
            *slot = (key, Value::fixnum(val));
        }
    }
    for (key, val) in [(uc, uc), (lc, uc)] {
        if let Some(slot) = upcase_pairs.get_mut(key as usize) {
            *slot = (key, Value::fixnum(val));
        }
    }

    let upcase_ct = make_empty_case_table();
    for (ch, value) in upcase_pairs {
        super::chartable::ct_set_single(&upcase_ct, ch, value);
    }
    // canon (extras[1]) and eqv (extras[2]) are nil: recomputed on install.
    let downcase_ct = make_empty_case_table();
    for (ch, value) in downcase_pairs {
        super::chartable::ct_set_single(&downcase_ct, ch, value);
    }
    set_case_table_extra(downcase_ct, 0, upcase_ct);
    downcase_ct
}

#[doc(hidden)]
pub fn ensure_standard_case_table_object_in_state_with_symbols(
    obarray: &mut neovm_value::symbol::Obarray,
    mode: SymbolMode,
) -> EvalResult {
    if let Some(value) = obarray.canonical_value(
        neovm_value::symbol::CanonicalAccess::STORAGE,
        standard_case_table_object_symbol_id(),
    ) && is_case_table_with_symbols(&value, mode)
    {
        activate_casetab_thread_locals(Some(value));
        return Ok(value);
    }
    let table = make_standard_case_table_value();
    obarray.set_canonical_value(
        neovm_value::symbol::CanonicalAccess::STORAGE,
        standard_case_table_object_symbol_id(),
        table,
    );
    activate_casetab_thread_locals(Some(table));
    Ok(table)
}

#[doc(hidden)]
pub fn current_case_table_for_buffer_in_state_with_symbols(
    obarray: &mut neovm_value::symbol::Obarray,
    mut buffers: neovm_edit::buffer::BufferManagerMut<'_>,
    mode: SymbolMode,
) -> Result<Value, Flow> {
    use neovm_edit::buffer::buffer::BUFFER_SLOT_CASE_TABLE;
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let value = buffers
        .get(current_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?
        .slots()[BUFFER_SLOT_CASE_TABLE.index()];

    // Mirrors GNU `Fcurrent_case_table` (`casetab.c:65-72`):
    //     return BVAR (current_buffer, downcase_table);
    // Check cached standard-table identity (for the active tagged heap) first,
    // then full validation.
    if !value.is_nil() {
        let current_heap = neovm_value::tagged::gc::current_tagged_heap_identity().unwrap_or(0);
        let matches_standard = current_heap != 0
            && STANDARD_CASE_TABLE_HEAP.with(Cell::get) == current_heap
            && STANDARD_CASE_TABLE_OBJECT
                .with(|slot| slot.borrow().is_some_and(|s| s.bits() == value.bits()));
        if matches_standard || is_case_table_with_symbols(&value, mode) {
            return Ok(value);
        }
    }

    // Slot unset or invalid: seed from the standard table —
    // matches GNU `reset_buffer` cloning the standard tables
    // into a fresh buffer (`buffer.c:1149-1157`).
    let fallback = ensure_standard_case_table_object_in_state_with_symbols(obarray, mode)?;
    let _ = buffers.set_buffer_slot(current_id, BUFFER_SLOT_CASE_TABLE, fallback);
    Ok(fallback)
}

/// The case-fold canon char-table to use as the search translate table for a
/// search in `buf` -- GNU's `BVAR (current_buffer, case_canon_table)` used as
/// the search `trt`. Standard and buffer-local tables both supply their actual
/// canon table: standard-table identity does not imply Rust lowercase rules,
/// and Lisp can modify the standard table's equivalence classes too.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn buffer_case_canon_table(buf: &neovm_edit::buffer::Buffer) -> Option<Value> {
    buffer_case_canon_table_with_symbols(buf, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn buffer_case_canon_table_with_symbols(
    buf: &neovm_edit::buffer::Buffer,
    mode: SymbolMode,
) -> Option<Value> {
    use super::chartable::is_char_table;
    use neovm_edit::buffer::buffer::BUFFER_SLOT_CASE_TABLE;
    let table = buf.slots()[BUFFER_SLOT_CASE_TABLE.index()];
    let obj = table.as_char_table_obj()?;
    let purpose = case_table_sym_id();
    let purpose_matches = obj.purpose().bits() == Value::from_sym_id(purpose).bits()
        || obj.purpose().as_symbol_id(mode) == Some(purpose);
    if !purpose_matches || obj.extras.len() < 3 {
        return None;
    }
    let up = obj.extras[0];
    let canon = obj.extras[1];
    let eqv = obj.extras[2];
    if !is_char_table(&up) || !is_char_table(&canon) || !is_char_table(&eqv) {
        return None;
    }
    if case_table_extra(canon, 2).bits() != eqv.bits() {
        return None;
    }
    Some(canon)
}

/// Which subsidiary case char-table to consult for a per-buffer override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum CaseMap {
    /// The downcase (main) table — `BVAR (current_buffer, downcase_table)`.
    Down,
    /// The upcase table — extras[0] / `BVAR (current_buffer, upcase_table)`.
    Up,
    /// The canonicalize table — extras[1] / `BVAR (current_buffer, case_canon_table)`.
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    Canon,
}

/// Call-local case-table projection. Pure fallback, `(standard-case-table)`,
/// and custom installed tables are distinct modes:
/// - `None`: pure built-in Unicode mapping (no runtime table attached).
/// - `Standard`: consults `STANDARD_CASE_TABLE_OBJECT` for explicit entries
///   (so in-place mutations such as `set-case-syntax` take effect immediately),
///   falling back to built-in Unicode only for unpopulated `nil` slots (such as
///   non-ASCII characters in bare pre-`characters.el` test contexts).
/// - `Installed`: a custom table where a missing entry means identity, never
///   fallback to Unicode (GNU `buffer.h:1649-1663`).
///
/// Installed heap handles remain on the mutator that resolved them; no shared
/// cache is added.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum CaseTableOverride {
    None,
    Standard(SymbolMode),
    Installed(InstalledCaseTables),
}

/// Mutator-local heap handles borrowed from the current buffer's case table.
/// The buffer owns their roots throughout a synchronous casing operation.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct InstalledCaseTables {
    down: Value,
    up: Value,
    canon: Value,
    symbol_mode: SymbolMode,
    mutator: std::marker::PhantomData<*const ()>,
}

impl CaseTableOverride {
    /// Build an installed override from already-resolved subsidiary tables.
    ///
    /// Used by the core-side current-buffer override resolver: the evaluator
    /// phases select the tables, and this constructor keeps the private field
    /// layout in the text layer.
    #[doc(hidden)]
    pub fn from_installed_tables(
        down: Value,
        up: Value,
        canon: Value,
        symbol_mode: SymbolMode,
    ) -> Self {
        Self::Installed(InstalledCaseTables {
            down,
            up,
            canon,
            symbol_mode,
            mutator: std::marker::PhantomData,
        })
    }

    /// An override that never overrides — used by pure/test callers and the
    /// default path so the hardwired Unicode mapping is used verbatim.
    #[doc(hidden)]
    pub fn none() -> Self {
        Self::None
    }

    #[doc(hidden)]
    pub fn standard_with_symbols(mode: SymbolMode) -> Self {
        Self::Standard(mode)
    }

    /// True when a runtime case table (either `(standard-case-table)` or a
    /// custom buffer-local table) is attached and must be consulted instead of
    /// assuming hardcoded ASCII/Unicode rules.
    #[doc(hidden)]
    pub fn has_table(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Object identity for per-lookup caches (the active standard or installed
    /// downcase char-table's tagged bits, or `0` when no table is cached yet).
    pub(crate) fn cache_identity(&self) -> usize {
        match *self {
            Self::None => 0,
            Self::Standard(_) => {
                STANDARD_CASE_TABLE_OBJECT.with(|slot| slot.borrow().map_or(0, |v| v.bits()))
            }
            Self::Installed(tables) => tables.down.bits(),
        }
    }

    /// Read-only counterpart of [`Self::for_current_buffer`]: resolve the
    /// override straight from a buffer's installed case table (subsidiary tables
    /// already exist once `set-case-table` ran). Used where only an immutable
    /// buffer is in scope (replace-match case analysis).
    #[doc(hidden)]
    pub fn for_buffer_readonly_with_symbols(
        buf: &neovm_edit::buffer::Buffer,
        mode: SymbolMode,
    ) -> Self {
        use neovm_edit::buffer::buffer::BUFFER_SLOT_CASE_TABLE;
        let table = buf.slots()[BUFFER_SLOT_CASE_TABLE.index()];
        if table.is_nil() {
            return Self::Standard(mode);
        }
        let standard = STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow());
        if standard.is_some_and(|s| s.bits() == table.bits()) {
            return Self::Standard(mode);
        }
        if !is_case_table_with_symbols(&table, mode) {
            return Self::Standard(mode);
        }
        Self::Installed(InstalledCaseTables {
            down: table,
            up: case_table_extra(table, 0),
            canon: case_table_extra(table, 1),
            symbol_mode: mode,
            mutator: std::marker::PhantomData,
        })
    }

    /// GNU `UPPERCASEP(c)`: downcasing through the case table changes the char.
    /// Consults the installed table when custom, otherwise the active standard
    /// case table (`STANDARD_CASE_TABLE_OBJECT`) or GNU-compatible downcase.
    pub(crate) fn is_upper(&self, ch: char) -> bool {
        let code = ch as i64;
        match *self {
            Self::None => neovm_value::emacs_char::downcase_char_code_emacs_compat(code) != code,
            Self::Standard(mode) => standard_case_table_is_upper(ch, mode),
            Self::Installed(tables) => self.map(CaseMap::Down, code).map_or_else(
                || standard_case_table_is_upper(ch, tables.symbol_mode),
                |down| down != code,
            ),
        }
    }

    /// GNU `LOWERCASEP(c)`: not uppercase, and upcasing through the case table
    /// changes the char.
    pub(crate) fn is_lower(&self, ch: char) -> bool {
        if self.is_upper(ch) {
            return false;
        }
        let code = ch as i64;
        match *self {
            Self::None => neovm_value::emacs_char::upcase_char_code_emacs_compat(code) != code,
            Self::Standard(mode) => standard_case_table_is_lower(ch, mode),
            Self::Installed(tables) => self.map(CaseMap::Up, code).map_or_else(
                || standard_case_table_is_lower(ch, tables.symbol_mode),
                |up| up != code,
            ),
        }
    }

    /// Look up `code` in the active case table.
    ///
    /// - `None`: always defers to the built-in Unicode mapping (`None`).
    /// - `Standard`: consults `STANDARD_CASE_TABLE_OBJECT` (honoring in-place
    ///   mutations like `set-case-syntax`), returning `None` only when the
    ///   slot is unpopulated (`nil`) so bare pre-`characters.el` contexts fall
    ///   back to built-in Unicode.
    /// - `Installed`: returns the table's natnum entry or `Some(code)`
    ///   (identity) for every lookup.
    #[doc(hidden)]
    pub fn map(&self, which: CaseMap, code: i64) -> Option<i64> {
        match *self {
            Self::None => None,
            Self::Standard(mode) => {
                let standard = STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow())?;
                let table = match which {
                    CaseMap::Down => standard,
                    CaseMap::Up => case_table_extra(standard, 0),
                    CaseMap::Canon => case_table_extra(standard, 1),
                };
                if !is_case_table_subsidiary(&table) {
                    return None;
                }
                super::chartable::ct_lookup_with_symbols(&table, code, mode)
                    .ok()
                    .and_then(fixnum_char)
            }
            Self::Installed(tables) => {
                let table = match which {
                    CaseMap::Down => tables.down,
                    CaseMap::Up => tables.up,
                    CaseMap::Canon => tables.canon,
                };
                if !is_case_table_subsidiary(&table) {
                    return Some(code);
                }
                Some(
                    super::chartable::ct_lookup_with_symbols(&table, code, tables.symbol_mode)
                        .ok()
                        .and_then(fixnum_char)
                        .unwrap_or(code),
                )
            }
        }
    }
}

/// GNU `uppercasep(c)` against the standard case table (`src/buffer.h:1666-1670`):
/// true iff downcasing through `Vstandard_case_table` changes `c`.
pub(crate) fn standard_case_table_is_upper(ch: char, mode: SymbolMode) -> bool {
    let code = ch as i64;
    if let Some(table) = STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow())
        && is_case_table_subsidiary(&table)
    {
        let down = super::chartable::ct_lookup_with_symbols(&table, code, mode)
            .ok()
            .and_then(fixnum_char)
            .unwrap_or(code);
        return down != code;
    }
    neovm_value::emacs_char::downcase_char_code_emacs_compat(code) != code
}

/// GNU `lowercasep(c)` against the standard case table (`src/buffer.h:1673-1677`):
/// true iff `!uppercasep(c)` and upcasing through `Vstandard_case_table` changes `c`.
pub(crate) fn standard_case_table_is_lower(ch: char, mode: SymbolMode) -> bool {
    if standard_case_table_is_upper(ch, mode) {
        return false;
    }
    let code = ch as i64;
    if let Some(table) = STANDARD_CASE_TABLE_OBJECT.with(|slot| *slot.borrow()) {
        let up_table = case_table_extra(table, 0);
        if is_case_table_subsidiary(&up_table) {
            let up = super::chartable::ct_lookup_with_symbols(&up_table, code, mode)
                .ok()
                .and_then(fixnum_char)
                .unwrap_or(code);
            return up != code;
        }
    }
    neovm_value::emacs_char::upcase_char_code_emacs_compat(code) != code
}

fn is_case_table_subsidiary(table: &Value) -> bool {
    super::chartable::is_char_table(table)
}

#[doc(hidden)]
pub fn set_current_case_table_for_buffer_in_state(
    buffers: &mut neovm_edit::buffer::BufferManager,
    table: Value,
) -> Result<(), Flow> {
    use neovm_edit::buffer::buffer::BUFFER_SLOT_CASE_TABLE;
    let current_id = buffers
        .current_buffer_id()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    let buf = buffers
        .get_mut(current_id)
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
    // Mirrors GNU `Fset_case_table` (`casetab.c:82-86`) → `set_case_table`
    // (`casetab.c:135-202`) which decomposes the table into 4 BVAR slots
    // and bset_*'s each one. NeoMacs collapses those into a single slot,
    // so the write here is the equivalent of GNU's bset_downcase_table
    // plus the implicit consistency between extras[0..2] and the other
    // 3 case tables. The case-table slot is always-local
    // (`local_flags_idx == -1`), so no flag bit needs setting.
    buf.set_slot(BUFFER_SLOT_CASE_TABLE, table);
    Ok(())
}

#[doc(hidden)]
pub fn case_table_extra(table: Value, idx: usize) -> Value {
    table
        .as_char_table_obj()
        .and_then(|obj| obj.extras.as_slice().get(idx).copied())
        .unwrap_or(Value::NIL)
}

fn set_case_table_extra(table: Value, idx: usize, value: Value) {
    let _ = table.with_char_table_mut(|obj| {
        obj.set_extra(idx, value);
    });
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn make_empty_case_table() -> Value {
    Value::make_char_table(Value::symbol("case-table"), Value::NIL, 3)
}

fn fixnum_char(value: Value) -> Option<i64> {
    match value.kind() {
        ValueKind::Fixnum(n) if (0..=neovm_value::emacs_char::MAX_CHAR as i64).contains(&n) => {
            Some(n)
        }
        _ => None,
    }
}

fn range_bounds(key: Value) -> Option<(i64, i64)> {
    match key.kind() {
        ValueKind::Fixnum(n) => Some((n, n)),
        ValueKind::Cons => Some((key.cons_car().as_fixnum()?, key.cons_cdr().as_fixnum()?)),
        _ => None,
    }
}

fn set_char_table_range_value(table: Value, range: Value, value: Value) -> Result<(), Flow> {
    super::chartable::builtin_set_char_table_range(&[table, range, value], None)?;
    Ok(())
}

fn set_identity(table: Value, key: Value, elt: Value) -> Result<(), Flow> {
    let Some(_elt) = fixnum_char(elt) else {
        return Ok(());
    };
    let Some((from, to)) = range_bounds(key) else {
        return Ok(());
    };
    for ch in from..=to {
        set_char_table_range_value(table, Value::fixnum(ch), Value::fixnum(ch))?;
    }
    Ok(())
}

fn shuffle(table: Value, key: Value, elt: Value) -> Result<(), Flow> {
    let Some(elt) = fixnum_char(elt) else {
        return Ok(());
    };
    let Some((from, to)) = range_bounds(key) else {
        return Ok(());
    };
    for ch in from..=to {
        let tem = super::chartable::ct_lookup(&table, elt)?;
        set_char_table_range_value(table, Value::fixnum(elt), Value::fixnum(ch))?;
        set_char_table_range_value(table, Value::fixnum(ch), tem)?;
    }
    Ok(())
}

fn set_canon(case_table: Value, key: Value, elt: Value, mode: SymbolMode) -> Result<(), Flow> {
    let Some(elt) = fixnum_char(elt) else {
        return Ok(());
    };
    let up = case_table_extra(case_table, 0);
    let canon = case_table_extra(case_table, 1);
    let up_elt = super::chartable::ct_lookup_with_symbols(&up, elt, mode)?;
    let Some(up_elt) = fixnum_char(up_elt) else {
        return Ok(());
    };
    let canonical = super::chartable::ct_lookup_with_symbols(&case_table, up_elt, mode)?;
    set_char_table_range_value(canon, key, canonical)
}

#[doc(hidden)]
pub fn ensure_case_table_derived_slots_with_symbols(
    table: Value,
    mode: SymbolMode,
) -> Result<(), Flow> {
    if !is_case_table_with_symbols(&table, mode) {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("case-table-p"), table],
        ));
    }

    let mut up = case_table_extra(table, 0);
    if up.is_nil() {
        up = make_empty_case_table();
        map_case_table_with_symbols(table, |key, elt| set_identity(up, key, elt), mode)?;
        map_case_table_with_symbols(table, |key, elt| shuffle(up, key, elt), mode)?;
        set_case_table_extra(table, 0, up);
    }

    let mut canon = case_table_extra(table, 1);
    if canon.is_nil() {
        canon = make_empty_case_table();
        set_case_table_extra(table, 1, canon);
        map_case_table_with_symbols(table, |key, elt| set_canon(table, key, elt, mode), mode)?;
    }

    let mut eqv = case_table_extra(table, 2);
    if eqv.is_nil() {
        eqv = make_empty_case_table();
        map_case_table_with_symbols(canon, |key, elt| set_identity(eqv, key, elt), mode)?;
        map_case_table_with_symbols(canon, |key, elt| shuffle(eqv, key, elt), mode)?;
        set_case_table_extra(table, 2, eqv);
    }
    set_case_table_extra(canon, 2, eqv);

    Ok(())
}

pub fn is_case_table_with_symbols(v: &Value, mode: SymbolMode) -> bool {
    use super::chartable::is_char_table;
    let Some(obj) = v.as_char_table_obj() else {
        return false;
    };
    let purpose = case_table_sym_id();
    // GNU EQ accepts identical bits before consulting positioned-symbol policy.
    let purpose_matches = obj.purpose().bits() == Value::from_sym_id(purpose).bits()
        || obj.purpose().as_symbol_id(mode) == Some(purpose);
    if !purpose_matches || obj.extras.len() < 3 {
        return false;
    }
    let up = obj.extras[0];
    let canon = obj.extras[1];
    let eqv = obj.extras[2];
    (up.is_nil() || is_char_table(&up))
        && ((canon.is_nil() && eqv.is_nil())
            || (is_char_table(&canon) && (eqv.is_nil() || is_char_table(&eqv))))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn builtin_case_table_p_in_state<H: super::text_host::TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_case_table_p_with_symbols(args, eval.symbol_mode())
}

fn map_case_table_with_symbols(
    table: Value,
    f: impl FnMut(Value, Value) -> Result<(), Flow>,
    mode: SymbolMode,
) -> Result<(), Flow> {
    super::chartable::for_each_char_table_mapping_with_symbols(&table, f, mode)
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(h, STANDARD_CASE_TABLE_HEAP.with(|slot| slot.get() as u64));
    neovm_value::tls_fingerprint::mix(
        h,
        STANDARD_CASE_TABLE_OBJECT.with(|slot| slot.borrow().is_some() as u64),
    );
}

#[cfg(test)]
#[path = "tests/casetab_test.rs"]
mod tests;
