//! Extended hash-table and obarray builtins.
//!
//! Supplements the basic hash-table operations in `builtins.rs` with:
//! - `maphash`
//! - `hash-table-test`, `hash-table-size`, `hash-table-rehash-size`,
//!   `hash-table-rehash-threshold`, `hash-table-weakness`
//! - `copy-hash-table`
//! - `mapatoms`, `unintern`

use crate::error::LispCondition;
use crate::error::expect_args;
use crate::error::{EvalResult, Flow, signal};
use crate::intern::{RecordedSymbolName, recorded_symbol_name, resolve_sym_lisp_string};
use crate::tagged::SymbolMode;
use crate::tagged::gc::with_tagged_heap;
use crate::value::positions::{CharLen, CharPos0, CharRange};
use crate::value::*;
use std::collections::{BTreeMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

/// Entry operands for one synchronous, GC-inhibited user-test activation.
/// The owning mutator pins this on its stack and its Context selects it;
/// independent mutators never share it. Normalized scalar settings preserve
/// the entry countdown without holding Lisp values across callbacks.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct HashTestGcInhibitAccounting {
    pub(crate) bytes_at_start: usize,
    pub(crate) charged_bytes_at_start: usize,
    pub(crate) collector_threshold_at_start: usize,
    /// Resolved only when GC-maybe first needs the saved entry operands.
    pub(crate) threshold_at_start: Option<std::num::NonZeroUsize>,
    pub(crate) entry_threshold_bytes: usize,
    pub(crate) entry_percentage: Option<f64>,
    pub(crate) threshold_overridden: bool,
    pub(crate) memory_full: bool,
    pub(crate) startup_ceiling: bool,
}

// Callback knobs, read once per process:
// | Knob | Values | Default | Effect |
// | NEOVM_MAPHASH_BYTECODE | on, off | on | Call a bytecode maphash callback through the rooted two-argument entry without a LispArgVec on the armed path. |

#[cfg(not(feature = "test-support"))]
mod user_test_guard;
#[cfg(feature = "test-support")]
pub mod user_test_guard;
#[doc(hidden)]
pub use user_test_guard::gc_threshold_integer_fallback;
pub use user_test_guard::inhibited_user_test_since_gc;

const SXHASH_MAX_DEPTH: usize = 3;
#[doc(hidden)]
pub const SXHASH_MAX_LEN: usize = 7;
const SXHASH_FIXNUM_SHIFT: u32 = 2;
const SXHASH_FIXNUM_BITS: u32 = 62;
const SXHASH_INTMASK: u64 = (1_u64 << SXHASH_FIXNUM_BITS) - 1;
#[doc(hidden)]
pub const SXHASH_FALLBACK_NONNEG_MASK: u64 = (1_u64 << (SXHASH_FIXNUM_BITS - 1)) - 1;
const LISP_TYPE_INT0: u64 = 2;
const LISP_TYPE_INT1: u64 = 6;
const KNUTH_ALPHA: u32 = 2_654_435_769;

#[doc(hidden)]
pub fn sxhash_combine(x: u64, y: u64) -> u64 {
    x.rotate_left(4).wrapping_add(y)
}

/// Hash a bignum by its numeric value, mirroring GNU `sxhash_bignum`:
/// seed with the sign (1 if negative, else 0) then fold each machine limb
/// of the magnitude (least-significant first). On a 64-bit host malachite's
/// limbs are `u64`, matching GMP's `mpz_getlimbn` / `EMACS_UINT`, so two
/// numerically-equal bignums hash identically regardless of heap address.
fn sxhash_bignum(value: &Value) -> Option<u64> {
    let bignum = value.as_bignum()?;
    let mut hash: u64 = if *bignum < 0 { 1 } else { 0 };
    for limb in bignum.unsigned_abs_ref().to_limbs_asc() {
        hash = sxhash_combine(hash, limb);
    }
    Some(hash)
}

/// GNU `sxhash_bool_vector` (src/fns.c:5462): the size, then the first
/// `SXHASH_MAX_LEN` data words.
fn sxhash_bool_vector(value: &Value) -> Option<u64> {
    let bv = value.as_bool_vector_obj()?;
    let mut hash = bv.nbits as u64;
    for &word in bv.words().iter().take(SXHASH_MAX_LEN) {
        hash = sxhash_combine(hash, word);
    }
    Some(hash)
}

fn read_u16_ne(bytes: &[u8]) -> u16 {
    let mut arr = [0_u8; 2];
    arr.copy_from_slice(bytes);
    u16::from_ne_bytes(arr)
}

fn read_u32_ne(bytes: &[u8]) -> u32 {
    let mut arr = [0_u8; 4];
    arr.copy_from_slice(bytes);
    u32::from_ne_bytes(arr)
}

fn read_u64_ne(bytes: &[u8]) -> u64 {
    let mut arr = [0_u8; 8];
    arr.copy_from_slice(bytes);
    u64::from_ne_bytes(arr)
}

#[doc(hidden)]
pub fn emacs_hash_char_array(bytes: &[u8]) -> u64 {
    let mut hash = bytes.len() as u64;
    let word_bytes = std::mem::size_of::<u64>();
    if bytes.len() >= word_bytes {
        let mut p = 0_usize;
        let step = word_bytes.max(bytes.len() >> 3);
        while p + word_bytes <= bytes.len() {
            let chunk = read_u64_ne(&bytes[p..p + word_bytes]);
            hash = sxhash_combine(hash, chunk);
            p = p.saturating_add(step);
        }
        let tail = read_u64_ne(&bytes[bytes.len() - word_bytes..]);
        hash = sxhash_combine(hash, tail);
    } else {
        let mut tail = 0_u64;
        let mut p = 0_usize;
        if bytes.len().saturating_sub(p) >= 4 {
            let chunk = read_u32_ne(&bytes[p..p + 4]) as u64;
            tail = (tail << 32).wrapping_add(chunk);
            p += 4;
        }
        if bytes.len().saturating_sub(p) >= 2 {
            let chunk = read_u16_ne(&bytes[p..p + 2]) as u64;
            tail = (tail << 16).wrapping_add(chunk);
            p += 2;
        }
        if p < bytes.len() {
            tail = (tail << 8).wrapping_add(bytes[p] as u64);
        }
        hash = sxhash_combine(hash, tail);
    }
    hash
}

fn fallback_sxhash_emacs_uint(value: &Value, test: HashTableTest, symbol_mode: SymbolMode) -> u64 {
    let mut hasher = DefaultHasher::new();
    match test {
        HashTableTest::Equal => hash_value_for_equal(value, &mut hasher, 0, symbol_mode),
        _ => value.to_hash_key(&test).hash(&mut hasher),
    }
    // Keep fallback hashes in the non-negative fixnum lane. Exact Emacs
    // parity is only guaranteed for covered immediate/sequence fast paths.
    hasher.finish() & SXHASH_FALLBACK_NONNEG_MASK
}

#[doc(hidden)]
pub fn emacs_sxhash_obj_with_fallback(value: &Value, depth: usize, symbol_mode: SymbolMode) -> u64 {
    emacs_sxhash_obj(value, depth, symbol_mode)
        .unwrap_or_else(|| fallback_sxhash_emacs_uint(value, HashTableTest::Equal, symbol_mode))
}

fn emacs_sxhash_list(value: &Value, depth: usize, symbol_mode: SymbolMode) -> u64 {
    let mut hash = 0_u64;
    let mut cursor = *value;
    if depth < SXHASH_MAX_DEPTH {
        for _ in 0..SXHASH_MAX_LEN {
            if !cursor.is_cons() {
                break;
            };
            let pair_car = cursor.cons_car();
            let pair_cdr = cursor.cons_cdr();
            hash = sxhash_combine(
                hash,
                emacs_sxhash_obj_with_fallback(&pair_car, depth + 1, symbol_mode),
            );
            cursor = pair_cdr;
        }
    }
    if !cursor.is_nil() {
        hash = sxhash_combine(
            hash,
            emacs_sxhash_obj_with_fallback(&cursor, depth + 1, symbol_mode),
        );
    }
    hash
}

fn emacs_sxhash_structural_pseudovector(
    value: &Value,
    depth: usize,
    symbol_mode: SymbolMode,
) -> Option<u64> {
    let kind = value.veclike_type()?;
    // GNU deliberately does not traverse the packed prefix and deep tree of a
    // sub-char-table. All such nodes use the same valid (collision-heavy)
    // equal hash.
    if kind == VecLikeType::SubCharTable {
        return Some(42);
    }
    let view = StructuralPseudovectorView::from_value(value, kind)?;
    let mut hash = view.len() as u64;
    let count = view.len().min(SXHASH_MAX_LEN);
    for index in 0..count {
        hash = sxhash_combine(
            hash,
            emacs_sxhash_obj_with_fallback(&view.slot(index), depth + 1, symbol_mode),
        );
    }
    Some(hash)
}

fn emacs_sxhash_marker(value: &Value) -> Option<u64> {
    let marker = value.as_marker_data()?;
    let bytepos = if marker.buffer.is_attached() {
        marker.bytepos.get() as u64
    } else {
        0
    };
    Some(sxhash_combine(
        marker.buffer_id().map(|buffer| buffer.0).unwrap_or(0),
        bytepos,
    ))
}

fn emacs_sxhash_overlay(value: &Value, depth: usize, symbol_mode: SymbolMode) -> Option<u64> {
    let overlay = value.as_overlay_data()?;
    let (start, end) = overlay.current_range();
    let mut hash = start as u64;
    hash = sxhash_combine(hash, end as u64);
    hash = sxhash_combine(
        hash,
        emacs_sxhash_obj_with_fallback(&overlay.plist, depth, symbol_mode),
    );
    Some(hash)
}

fn emacs_sxhash_lambda(value: &Value, depth: usize, symbol_mode: SymbolMode) -> u64 {
    const LAMBDA_SXHASH_TAG: u64 = 0x4c41_4d42;
    let Some(slots) = value.closure_slots() else {
        return LAMBDA_SXHASH_TAG;
    };
    let arglist = slots
        .get(crate::tagged::header::CLOSURE_ARGLIST)
        .unwrap_or(Value::NIL);
    let body = slots
        .get(crate::tagged::header::CLOSURE_CODE)
        .unwrap_or(Value::NIL);
    let env = slots
        .get(crate::tagged::header::CLOSURE_CONSTANTS)
        .unwrap_or(Value::NIL);
    let doc = slots
        .get(crate::tagged::header::CLOSURE_DOC_STRING)
        .unwrap_or(Value::NIL);

    let mut hash = sxhash_combine(
        LAMBDA_SXHASH_TAG,
        emacs_sxhash_obj_with_fallback(&arglist, depth + 1, symbol_mode),
    );
    hash = sxhash_combine(
        hash,
        emacs_sxhash_obj_with_fallback(&body, depth + 1, symbol_mode),
    );
    hash = sxhash_combine(
        hash,
        emacs_sxhash_obj_with_fallback(&env, depth + 1, symbol_mode),
    );
    sxhash_combine(
        hash,
        emacs_sxhash_obj_with_fallback(&doc, depth + 1, symbol_mode),
    )
}

fn emacs_sxhash_obj(value: &Value, depth: usize, symbol_mode: SymbolMode) -> Option<u64> {
    if depth > SXHASH_MAX_DEPTH {
        return Some(0);
    }
    let value = &symbol_mode.unwrap(*value);
    match value.kind() {
        ValueKind::Fixnum(n) => Some(n as u64),
        ValueKind::Float => Some(value.xfloat().to_bits()),
        // GNU `src/fns.c:5511` (`case Lisp_Symbol: return XHASH (obj)`):
        // symbols (including `nil`/`t`) and subrs are `equal` iff `eq`.
        ValueKind::Nil
        | ValueKind::T
        | ValueKind::Symbol(_)
        | ValueKind::Subr(_)
        | ValueKind::Unbound
        | ValueKind::Unknown => Some(value.bits() as u64),
        ValueKind::String => Some(emacs_hash_char_array(
            value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload")
                .as_bytes(),
        )),
        ValueKind::Cons => Some(emacs_sxhash_list(value, depth, symbol_mode)),
        ValueKind::Veclike(kind) => match kind {
            VecLikeType::Vector
            | VecLikeType::Record
            | VecLikeType::TsNode
            | VecLikeType::CharTable
            | VecLikeType::SubCharTable => {
                emacs_sxhash_structural_pseudovector(value, depth, symbol_mode)
            }
            VecLikeType::ByteCode => {
                crate::value::bytecode_semantics().sxhash(value, depth, symbol_mode)
            }
            VecLikeType::Lambda => Some(emacs_sxhash_lambda(value, depth, symbol_mode)),
            VecLikeType::Bignum => sxhash_bignum(value),
            VecLikeType::BoolVector => sxhash_bool_vector(value),
            VecLikeType::Marker => emacs_sxhash_marker(value),
            VecLikeType::Overlay => emacs_sxhash_overlay(value, depth, symbol_mode),
            // GNU `src/fns.c:5558-5560`: all remaining pseudovector types are
            // `equal` iff `eq`, so hash by identity bits without SipHash.
            VecLikeType::Finalizer
            | VecLikeType::SymbolWithPos
            | VecLikeType::UserPtr
            | VecLikeType::Process
            | VecLikeType::Frame
            | VecLikeType::Window
            | VecLikeType::Buffer
            | VecLikeType::HashTable
            | VecLikeType::Obarray
            | VecLikeType::Terminal
            | VecLikeType::WindowConfiguration
            | VecLikeType::Subr
            | VecLikeType::Xwidget
            | VecLikeType::XwidgetView
            | VecLikeType::Thread
            | VecLikeType::Mutex
            | VecLikeType::CondVar
            | VecLikeType::ModuleFunction
            | VecLikeType::Sqlite
            | VecLikeType::Font
            | VecLikeType::Macro
            | VecLikeType::Timer
            | VecLikeType::SurfaceHandle
            | VecLikeType::VideoHandle => Some(value.bits() as u64),
        },
    }
}

fn plist_pairs_to_value(plist: &[(Value, Value)]) -> Value {
    let mut out = Value::NIL;
    for (key, value) in plist.iter().rev() {
        out = Value::cons(*value, out);
        out = Value::cons(*key, out);
    }
    out
}

fn sxhash_equal_including_properties_emacs_uint(value: &Value, symbol_mode: SymbolMode) -> u64 {
    let mut hash = sxhash_emacs_uint_for(value, HashTableTest::Equal, symbol_mode);
    if !value.is_string() {
        return hash;
    }

    let Some(string) = value.as_lisp_string() else {
        return hash;
    };
    if let Some(table) = get_string_text_properties_table_for_value(*value) {
        let _ = table.try_for_each_interval_in_char_range(
            CharRange::from_start_len(CharPos0::ZERO, CharLen::new(string.schars())),
            |range, plist| {
                hash = sxhash_combine(hash, range.start().get() as u64);
                hash = sxhash_combine(hash, range.len().get() as u64);
                let plist_value = plist_pairs_to_value(plist);
                hash = sxhash_combine(
                    hash,
                    emacs_sxhash_obj_with_fallback(&plist_value, 0, symbol_mode),
                );
                Ok::<(), ()>(())
            },
        );
    }
    hash
}

fn reduce_emacs_uint_to_fixnum(x: u64) -> i64 {
    let reduced = (x ^ (x >> SXHASH_FIXNUM_SHIFT)) & SXHASH_INTMASK;
    let sign_bit = 1_u64 << (SXHASH_FIXNUM_BITS - 1);
    if (reduced & sign_bit) != 0 {
        (reduced as i64) - ((1_i64) << SXHASH_FIXNUM_BITS)
    } else {
        reduced as i64
    }
}

#[doc(hidden)]
pub fn reduce_emacs_uint_to_hash_hash(x: u64) -> u32 {
    (x ^ (x >> 32)) as u32
}

pub(crate) fn sxhash_eq_fixnum_uint(raw: u64) -> u64 {
    let raw = raw & SXHASH_INTMASK;
    // GNU Emacs `sxhash-eq` uses `XHASH ^ XTYPE` for fixnums/chars.
    let xtype = if (raw & 1) == 0 {
        LISP_TYPE_INT0
    } else {
        LISP_TYPE_INT1
    };
    raw ^ xtype
}

#[doc(hidden)]
pub fn knuth_hash_index(hash: u32, bits: u32) -> usize {
    if bits == 0 {
        return 0;
    }
    let product = hash.wrapping_mul(KNUTH_ALPHA);
    ((product as u64) >> (32 - bits)) as usize
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SYMBOL_EQUAL_HASH_NAME_VALIDATIONS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
fn note_symbol_equal_hash_name_validation() {
    SYMBOL_EQUAL_HASH_NAME_VALIDATIONS.with(|count| count.set(count.get() + 1));
}

#[cfg(not(any(test, feature = "test-support")))]
fn note_symbol_equal_hash_name_validation() {}

#[cfg(test)]
#[cfg(test)]
fn reset_symbol_equal_hash_name_validations() {
    SYMBOL_EQUAL_HASH_NAME_VALIDATIONS.with(|count| count.set(0));
}

#[cfg(test)]
fn symbol_equal_hash_name_validations() -> usize {
    SYMBOL_EQUAL_HASH_NAME_VALIDATIONS.with(|count| count.get())
}

fn hash_symbol_name_for_equal(id: crate::intern::SymId, hasher: &mut DefaultHasher) {
    // UTF-8 names keep the `&str` hash the fallback used before. A raw-byte
    // name hashes its bytes. After this thread records the name, both views
    // come from that record, so a repeat does not call `from_utf8`.
    match recorded_symbol_name(id) {
        Some(RecordedSymbolName::Utf8(text)) => {
            text.hash(hasher);
        }
        Some(RecordedSymbolName::Raw(bytes)) => {
            bytes.hash(hasher);
        }
        None => {
            note_symbol_equal_hash_name_validation();
            let name = resolve_sym_lisp_string(id);
            match recorded_symbol_name(id) {
                Some(RecordedSymbolName::Utf8(text)) => text.hash(hasher),
                Some(RecordedSymbolName::Raw(_)) => name.as_bytes().hash(hasher),
                None => {
                    if let Some(text) = name.as_utf8_str() {
                        text.hash(hasher);
                    } else {
                        name.as_bytes().hash(hasher);
                    }
                }
            }
        }
    }
}

fn hash_value_for_equal(
    value: &Value,
    hasher: &mut DefaultHasher,
    depth: usize,
    symbol_mode: SymbolMode,
) {
    if depth > 4096 {
        0_u8.hash(hasher);
        return;
    }
    let value = &symbol_mode.unwrap(*value);
    match value.kind() {
        ValueKind::Nil => 0_u8.hash(hasher),
        ValueKind::T => 1_u8.hash(hasher),
        ValueKind::Fixnum(n) => {
            // `equal` treats chars and ints with same codepoint as equal.
            2_u8.hash(hasher);
            n.hash(hasher);
        }
        ValueKind::Float => {
            3_u8.hash(hasher);
            value.xfloat().to_bits().hash(hasher);
        }
        ValueKind::Symbol(id) => {
            4_u8.hash(hasher);
            hash_symbol_name_for_equal(id, hasher);
        }
        ValueKind::String => {
            6_u8.hash(hasher);
            let string = value
                .as_lisp_string()
                .expect("ValueKind::String must carry LispString payload");
            string.is_multibyte().hash(hasher);
            string.as_bytes().hash(hasher);
        }
        ValueKind::Cons => {
            7_u8.hash(hasher);
            let pair_car = value.cons_car();
            let pair_cdr = value.cons_cdr();
            hash_value_for_equal(&pair_car, hasher, depth + 1, symbol_mode);
            hash_value_for_equal(&pair_cdr, hasher, depth + 1, symbol_mode);
        }
        ValueKind::Veclike(VecLikeType::Vector)
        | ValueKind::Veclike(VecLikeType::Record)
        | ValueKind::Veclike(VecLikeType::TsNode) => {
            8_u8.hash(hasher);
            // Records aren't `is_vector()`, so as_vector_data() returns None for
            // them -- fall back to as_record_data() (mirrors GNU sxhash hashing a
            // record's slots like a vector). Previously this unwrap() panicked on
            // any record / cl-defstruct, aborting the whole process. Native
            // tree-sitter wrappers keep that private slot hash after gaining
            // their own opaque header; ordinary record access stays closed.
            let items = value
                .as_vector_data()
                .or_else(|| value.as_record_data())
                .or_else(|| value.as_treesit_node_data())
                .unwrap()
                .clone();
            items.len().hash(hasher);
            for item in items.iter() {
                hash_value_for_equal(item, hasher, depth + 1, symbol_mode);
            }
        }
        ValueKind::Veclike(VecLikeType::Window) => {
            9_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::Frame) => {
            10_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::Buffer) => {
            11_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::Timer) => {
            12_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Subr(id) => {
            13_u8.hash(hasher);
            hash_symbol_name_for_equal(id, hasher);
        }
        ValueKind::Veclike(VecLikeType::Subr) => {
            13_u8.hash(hasher);
            let id = value.as_subr_id().unwrap();
            hash_symbol_name_for_equal(id, hasher);
        }
        ValueKind::Veclike(VecLikeType::Lambda) => {
            14_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::Macro) => {
            15_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::HashTable) => {
            16_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            17_u8.hash(hasher);
            value.bits().hash(hasher);
        }
        ValueKind::Veclike(VecLikeType::Marker) => {
            18_u8.hash(hasher);
            if let Some(marker) = value.as_marker_data() {
                marker.buffer_id().map(|buffer| buffer.0).hash(hasher);
                if marker.buffer.is_attached() {
                    marker.bytepos.get().hash(hasher);
                } else {
                    0_usize.hash(hasher);
                }
            } else {
                value.bits().hash(hasher);
            }
        }
        ValueKind::Veclike(VecLikeType::Overlay) => {
            19_u8.hash(hasher);
            if let Some(overlay) = value.as_overlay_data() {
                let (start, end) = overlay.current_range();
                overlay.buffer.map(|buffer| buffer.0).hash(hasher);
                start.hash(hasher);
                end.hash(hasher);
                hash_value_for_equal(&overlay.plist, hasher, depth + 1, symbol_mode);
            } else {
                value.bits().hash(hasher);
            }
        }
        _ => {
            // Unknown or other types: hash by pointer bits
            20_u8.hash(hasher);
            value.bits().hash(hasher);
        }
    }
}

fn sxhash_emacs_uint_for(value: &Value, test: HashTableTest, symbol_mode: SymbolMode) -> u64 {
    let value = &symbol_mode.unwrap(*value);
    match test {
        HashTableTest::Equal => emacs_sxhash_obj_with_fallback(value, 0, symbol_mode),
        // GNU `src/fns.c:4766-4776`: `sxhash_eq` hashes object identity bits
        // (`XHASH(k) ^ XTYPE(k)`), and `sxhash_eql` hashes floats and bignums
        // by value and everything else by identity. Zero SipHash / `to_hash_key`.
        HashTableTest::Eq => match value.kind() {
            ValueKind::Fixnum(n) => sxhash_eq_fixnum_uint(n as u64),
            _ => value.bits() as u64,
        },
        HashTableTest::Eql => match value.kind() {
            ValueKind::Fixnum(n) => sxhash_eq_fixnum_uint(n as u64),
            ValueKind::Float => value.xfloat().to_bits(),
            ValueKind::Veclike(VecLikeType::Bignum) => {
                sxhash_bignum(value).unwrap_or(value.bits() as u64)
            }
            _ => value.bits() as u64,
        },
    }
}

/// Hash one operation using its owning mutator's symbol policy. This copied
/// policy owns no Lisp state and is threaded through recursive hashing; it is
/// never recovered from global/TLS state. GNU fns.c sxhash_obj unwraps a
/// positioned symbol only while symbols_with_pos_enabled (line 5555).
#[doc(hidden)]
pub fn sxhash_for(value: &Value, test: HashTableTest, symbol_mode: SymbolMode) -> i64 {
    reduce_emacs_uint_to_fixnum(sxhash_emacs_uint_for(value, test, symbol_mode))
}

fn next_pow2_saturating(value: usize) -> usize {
    value.checked_next_power_of_two().unwrap_or(usize::MAX)
}

fn internal_hash_table_index_size(table: &LispHashTable) -> usize {
    if table.size <= 0 {
        1
    } else {
        next_pow2_saturating((table.size as usize).saturating_add(1)).max(1)
    }
}

fn internal_hash_table_nonempty_buckets<K>(
    table: &LispHashTable,
    sort_key: K,
) -> Vec<Vec<(Value, i64)>>
where
    K: Fn(&Value) -> String,
{
    if table.data.is_empty() {
        return Vec::new();
    }
    let bucket_count = internal_hash_table_index_size(table).max(1);
    let index_bits = bucket_count.trailing_zeros();
    let is_user_defined = table.user_hash_function().is_some();
    let mut buckets: Vec<Vec<(Value, i64)>> = vec![Vec::new(); bucket_count];
    for (slot, stored_hash, entry) in table.data.slotted_entries_with_hashes() {
        // Recover the insertion-time GNU `HASH_HASH(h, i)` from the stored
        // entry hash (or remembered user hash), so mutating a key in place
        // after insertion preserves its original bucket hash as GNU does.
        let hash = if is_user_defined {
            table
                .data
                .user_hash(slot)
                .map(|user_hash| reduce_emacs_uint_to_hash_hash(user_hash as u64))
                .unwrap_or_else(|| stored_hash.unmix().to_diagnostic_u32())
        } else {
            stored_hash.unmix().to_diagnostic_u32()
        };
        let index = knuth_hash_index(hash, index_bits);
        buckets[index].push((entry.key, hash as i64));
    }
    for bucket in &mut buckets {
        bucket.sort_by_key(|(key, hash)| (sort_key(key), *hash));
    }
    buckets
        .into_iter()
        .filter(|bucket| !bucket.is_empty())
        .collect()
}

// ---------------------------------------------------------------------------
// Pure builtins
// ---------------------------------------------------------------------------

/// `(hash-table-test TABLE)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_test_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            let id = table.test_name().unwrap_or_else(|| table.test.sym_id());
            Ok(Value::from_sym_id(id))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (hash-table-test TABLE) -> symbol
#[doc(hidden)]
pub fn builtin_hash_table_test(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-test", &args, 1)?;
    builtin_hash_table_test_1(args[0])
}

/// `(hash-table-size TABLE)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_size_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            Ok(Value::fixnum(table.size))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (hash-table-size TABLE) -> integer
#[doc(hidden)]
pub fn builtin_hash_table_size(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-size", &args, 1)?;
    builtin_hash_table_size_1(args[0])
}

/// `(hash-table-rehash-size TABLE)` -- zero-allocation 1-arg entry point.
/// Matches GNU Emacs 31.1 `Fhash_table_rehash_size` (`src/fns.c:5826`).
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_rehash_size_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            Ok(Value::make_float(crate::value::GNU_HASH_TABLE_REHASH_SIZE))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (hash-table-rehash-size TABLE) -> float
#[doc(hidden)]
pub fn builtin_hash_table_rehash_size(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-rehash-size", &args, 1)?;
    builtin_hash_table_rehash_size_1(args[0])
}

/// `(hash-table-rehash-threshold TABLE)` -- zero-allocation 1-arg entry point.
/// Matches GNU Emacs 31.1 `Fhash_table_rehash_threshold` (`src/fns.c:5838`).
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_rehash_threshold_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => Ok(Value::make_float(
            crate::value::GNU_HASH_TABLE_REHASH_THRESHOLD,
        )),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (hash-table-rehash-threshold TABLE) -> float
#[doc(hidden)]
pub fn builtin_hash_table_rehash_threshold(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-rehash-threshold", &args, 1)?;
    builtin_hash_table_rehash_threshold_1(args[0])
}

/// `(hash-table-weakness TABLE)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_hash_table_weakness_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            Ok(match table.weakness {
                None => Value::NIL,
                Some(weakness) => Value::from_sym_id(weakness.sym_id()),
            })
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (hash-table-weakness TABLE) -> nil | symbol
#[doc(hidden)]
pub fn builtin_hash_table_weakness(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-weakness", &args, 1)?;
    builtin_hash_table_weakness_1(args[0])
}

/// `(copy-hash-table TABLE)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_copy_hash_table_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let new_table = table_val.as_hash_table().unwrap().clone();
            // GNU copies entries and test functions, but a running test's
            // logical immutability belongs only to its original table. The
            // nesting count lives on the object, and `alloc_hash_table`
            // starts the copy at zero even when the source is mid-test.
            // SAFETY: pure allocation (`alloc_hash_table`); never collects,
            // sweeps, re-enters `with_tagged_heap`, mints capability tokens,
            // or mutates existing payloads.
            Ok(unsafe { with_tagged_heap(|h| h.alloc_hash_table(new_table)) })
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// (copy-hash-table TABLE) -> new hash table with same entries
#[doc(hidden)]
pub fn builtin_copy_hash_table(args: Vec<Value>) -> EvalResult {
    expect_args("copy-hash-table", &args, 1)?;
    builtin_copy_hash_table_1(args[0])
}

/// (hash-table-keys TABLE) -> list of keys
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_hash_table_keys(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-keys", &args, 1)?;
    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = args[0].as_hash_table().unwrap();
            let keys: Vec<Value> = table
                .data
                .entries_in_slot_order()
                .map(|entry| entry.key)
                .collect();
            Ok(Value::list(keys))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), args[0]],
        )),
    }
}

/// (hash-table-values TABLE) -> list of values
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_hash_table_values(args: Vec<Value>) -> EvalResult {
    expect_args("hash-table-values", &args, 1)?;
    match args[0].kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = args[0].as_hash_table().unwrap();
            let values: Vec<Value> = table
                .data
                .entries_in_slot_order()
                .map(|entry| entry.value)
                .collect();
            Ok(Value::list(values))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), args[0]],
        )),
    }
}

/// `(sxhash-eq OBJECT)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_sxhash_eq_with_mode_1(obj: Value, symbol_mode: SymbolMode) -> EvalResult {
    Ok(Value::fixnum(sxhash_for(
        &obj,
        HashTableTest::Eq,
        symbol_mode,
    )))
}

/// `(sxhash-eq OBJECT)` -- hash OBJECT according to `eq` semantics.
#[doc(hidden)]
pub fn builtin_sxhash_eq_with_mode(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    expect_args("sxhash-eq", &args, 1)?;
    builtin_sxhash_eq_with_mode_1(args[0], symbol_mode)
}

/// `(sxhash-eql OBJECT)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_sxhash_eql_with_mode_1(obj: Value, symbol_mode: SymbolMode) -> EvalResult {
    Ok(Value::fixnum(sxhash_for(
        &obj,
        HashTableTest::Eql,
        symbol_mode,
    )))
}

/// `(sxhash-eql OBJECT)` -- hash OBJECT according to `eql` semantics.
#[doc(hidden)]
pub fn builtin_sxhash_eql_with_mode(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    expect_args("sxhash-eql", &args, 1)?;
    builtin_sxhash_eql_with_mode_1(args[0], symbol_mode)
}

/// `(sxhash-equal OBJECT)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_sxhash_equal_with_mode_1(obj: Value, symbol_mode: SymbolMode) -> EvalResult {
    Ok(Value::fixnum(sxhash_for(
        &obj,
        HashTableTest::Equal,
        symbol_mode,
    )))
}

/// `(sxhash-equal OBJECT)` -- hash OBJECT according to `equal` semantics.
#[doc(hidden)]
pub fn builtin_sxhash_equal_with_mode(args: Vec<Value>, symbol_mode: SymbolMode) -> EvalResult {
    expect_args("sxhash-equal", &args, 1)?;
    builtin_sxhash_equal_with_mode_1(args[0], symbol_mode)
}

/// `(sxhash-equal-including-properties OBJECT)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_sxhash_equal_including_properties_with_mode_1(
    obj: Value,
    symbol_mode: SymbolMode,
) -> EvalResult {
    Ok(Value::fixnum(reduce_emacs_uint_to_fixnum(
        sxhash_equal_including_properties_emacs_uint(&obj, symbol_mode),
    )))
}

/// `(sxhash-equal-including-properties OBJECT)` -- hash OBJECT like
/// `equal-including-properties`. NeoVM currently has no text properties, so
/// this matches `sxhash-equal`.
#[doc(hidden)]
pub fn builtin_sxhash_equal_including_properties_with_mode(
    args: Vec<Value>,
    symbol_mode: SymbolMode,
) -> EvalResult {
    expect_args("sxhash-equal-including-properties", &args, 1)?;
    builtin_sxhash_equal_including_properties_with_mode_1(args[0], symbol_mode)
}

// Bare adapters are available only to existing low-level unit tests.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_sxhash_eq(args: Vec<Value>) -> EvalResult {
    builtin_sxhash_eq_with_mode(args, SymbolMode::Bare)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_sxhash_eql(args: Vec<Value>) -> EvalResult {
    builtin_sxhash_eql_with_mode(args, SymbolMode::Bare)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_sxhash_equal(args: Vec<Value>) -> EvalResult {
    builtin_sxhash_equal_with_mode(args, SymbolMode::Bare)
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_sxhash_equal_including_properties(args: Vec<Value>) -> EvalResult {
    builtin_sxhash_equal_including_properties_with_mode(args, SymbolMode::Bare)
}

/// `(internal--hash-table-index-size TABLE)` -- zero-allocation 1-arg entry point.
#[inline]
#[doc(hidden)]
pub fn builtin_internal_hash_table_index_size_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            Ok(Value::fixnum(
                internal_hash_table_index_size(table).min(i64::MAX as usize) as i64,
            ))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// `(internal--hash-table-index-size TABLE)` -- report hash index width.
#[doc(hidden)]
pub fn builtin_internal_hash_table_index_size(args: Vec<Value>) -> EvalResult {
    expect_args("internal--hash-table-index-size", &args, 1)?;
    builtin_internal_hash_table_index_size_1(args[0])
}

/// `(internal--hash-table-buckets TABLE)` -- zero-allocation 1-arg entry point.
#[doc(hidden)]
pub fn builtin_internal_hash_table_buckets_1<K>(table_val: Value, sort_key: K) -> EvalResult
where
    K: Fn(&Value) -> String,
{
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            let buckets = internal_hash_table_nonempty_buckets(table, sort_key);
            if buckets.is_empty() {
                return Ok(Value::NIL);
            }
            let rendered = buckets
                .into_iter()
                .map(|bucket| {
                    let alist_items: Vec<Value> = bucket
                        .into_iter()
                        .map(|(key, hash)| Value::cons(key, Value::fixnum(hash)))
                        .collect();
                    Value::list(alist_items)
                })
                .collect();
            Ok(Value::list(rendered))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// `(internal--hash-table-buckets TABLE)` -- return non-empty bucket alists.
///
/// `sort_key` orders a bucket by a caller-provided stable key: the Lisp
/// builtin passes the printer, so this value-layer module never names it.
#[doc(hidden)]
pub fn builtin_internal_hash_table_buckets<K>(args: Vec<Value>, sort_key: K) -> EvalResult
where
    K: Fn(&Value) -> String,
{
    expect_args("internal--hash-table-buckets", &args, 1)?;
    builtin_internal_hash_table_buckets_1(args[0], sort_key)
}

/// `(internal--hash-table-histogram TABLE)` -- zero-allocation 1-arg entry point.
#[doc(hidden)]
pub fn builtin_internal_hash_table_histogram_1(table_val: Value) -> EvalResult {
    match table_val.kind() {
        ValueKind::Veclike(VecLikeType::HashTable) => {
            let table = table_val.as_hash_table().unwrap();
            // Only bucket SIZES are rendered; the within-bucket order never
            // reaches the result, so the value layer needs no printer here.
            let buckets = internal_hash_table_nonempty_buckets(table, |_key| String::new());
            if buckets.is_empty() {
                return Ok(Value::NIL);
            }
            let mut histogram: BTreeMap<i64, i64> = BTreeMap::new();
            for bucket in buckets {
                let size = bucket.len() as i64;
                *histogram.entry(size).or_insert(0) += 1;
            }
            let entries: Vec<Value> = histogram
                .into_iter()
                .map(|(size, count)| Value::cons(Value::fixnum(size), Value::fixnum(count)))
                .collect();
            Ok(Value::list(entries))
        }
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table_val],
        )),
    }
}

/// `(internal--hash-table-histogram TABLE)` -- return (bucket-size . count)
/// alist for non-empty buckets.
#[doc(hidden)]
pub fn builtin_internal_hash_table_histogram(args: Vec<Value>) -> EvalResult {
    expect_args("internal--hash-table-histogram", &args, 1)?;
    builtin_internal_hash_table_histogram_1(args[0])
}

// ---------------------------------------------------------------------------
// Eval-dependent builtins
// ---------------------------------------------------------------------------

#[doc(hidden)]
pub fn validate_maphash_args(args: &[Value]) -> Result<(Value, Value), Flow> {
    expect_args("maphash", args, 2)?;
    if !args[1].is_hash_table() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), args[1]],
        ));
    }
    Ok((args[0], args[1]))
}

pub use crate::value::MaphashSlotEntry;

#[doc(hidden)]
pub fn maphash_next_entry(table: Value, from_slot: usize) -> Option<MaphashSlotEntry> {
    let table = table.as_hash_table()?;
    table.next_entry_from_slot(from_slot)
}

#[cfg(test)]
#[path = "tests/symbol_mode_sxhash_test.rs"]
mod symbol_mode_sxhash_tests;

impl HashTestGcInhibitAccounting {
    #[inline]
    #[doc(hidden)]
    pub fn charged_bytes_at_start(&self) -> usize {
        self.charged_bytes_at_start
    }
    #[inline]
    #[doc(hidden)]
    pub fn collector_threshold_at_start(&self) -> usize {
        self.collector_threshold_at_start
    }
    #[inline]
    #[doc(hidden)]
    pub fn entry_percentage(&self) -> Option<f64> {
        self.entry_percentage
    }
    #[inline]
    #[doc(hidden)]
    pub fn entry_threshold_bytes(&self) -> usize {
        self.entry_threshold_bytes
    }
    #[inline]
    #[doc(hidden)]
    pub fn memory_full(&self) -> bool {
        self.memory_full
    }
    #[inline]
    #[doc(hidden)]
    pub fn startup_ceiling(&self) -> bool {
        self.startup_ceiling
    }
    #[inline]
    #[doc(hidden)]
    pub fn threshold_overridden(&self) -> bool {
        self.threshold_overridden
    }
}

impl HashTestGcInhibitAccounting {
    #[doc(hidden)]
    pub fn new(
        bytes_at_start: usize,
        charged_bytes_at_start: usize,
        collector_threshold_at_start: usize,
        threshold_at_start: Option<std::num::NonZeroUsize>,
        entry_threshold_bytes: usize,
        entry_percentage: Option<f64>,
        threshold_overridden: bool,
        memory_full: bool,
        startup_ceiling: bool,
    ) -> Self {
        Self {
            bytes_at_start,
            charged_bytes_at_start,
            collector_threshold_at_start,
            threshold_at_start,
            entry_threshold_bytes,
            entry_percentage,
            threshold_overridden,
            memory_full,
            startup_ceiling,
        }
    }
}
