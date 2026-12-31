//! Charset builtins for the Elisp interpreter.
//!
//! Charsets in Emacs define sets of characters with encoding properties.
//! For neovm we primarily support Unicode; other charsets are registered
//! for compatibility but map through to the Unicode code-point space.
//!
//! The `CharsetRegistry` stores known charset names, IDs, and plists.
//! It is initialized with GNU's five C charsets: ascii, iso-8859-1, unicode,
//! emacs, and eight-bit. Lisp defines the remaining charsets during loadup.

use crate::emacs_core::text_host::TextHost;
use neovm_edit::buffer::{EmacsBytePos, LispCharPos1};
use neovm_value::error::LispCondition;
use neovm_value::error::{EvalResult, Flow, signal};
use neovm_value::error::{expect_args, expect_max_args, expect_min_args};
use neovm_value::intern::{SymId, intern, lookup_interned, resolve_sym};
use neovm_value::tagged::value::SymbolMode;
use neovm_value::value::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

#[cfg(not(any(test, feature = "test-support")))]
mod prepared_mule;
#[cfg(any(test, feature = "test-support"))]
pub mod prepared_mule;
pub(crate) use prepared_mule::EmacsMuleEncoder;

#[cfg(test)]
mod allocator_tests;
#[cfg(test)]
mod mule_table_tests;

// GNU charset.c:1127-1148 bounds the table's count by both int and fixnum.
const MAX_CHARSET_COUNT: i64 = if Value::MOST_POSITIVE_FIXNUM < i32::MAX as i64 {
    Value::MOST_POSITIVE_FIXNUM
} else {
    i32::MAX as i64
};

const RAW_BYTE_SENTINEL_MIN: u32 = 0xE080;
const RAW_BYTE_SENTINEL_MAX: u32 = 0xE0FF;
const UNIBYTE_BYTE_SENTINEL_MIN: u32 = 0xE300;
const UNIBYTE_BYTE_SENTINEL_MAX: u32 = 0xE3FF;

/// Cache key for a parsed charset `.map` file.  GNU's `load_charset_map`
/// converts every code point in the map to a *linear index* via
/// `CODE_POINT_TO_INDEX` (which depends on the owning charset's code-space and
/// minimum code), so the same `.map` file parsed for two charsets with
/// different code-spaces yields different code↔char tables.  The cache must
/// therefore key on the code-space identity, not just the file name.
#[derive(Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
struct CharsetMapCacheKey {
    pub(crate) map_name: String,
    pub(crate) code_space: [i64; 8],
    pub(crate) min_code: i64,
}

static CHARSET_MAP_CACHE: OnceLock<
    RwLock<HashMap<CharsetMapCacheKey, Option<Arc<CharsetMapData>>>>,
> = OnceLock::new();

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn charset_map_cache() -> &'static RwLock<HashMap<CharsetMapCacheKey, Option<Arc<CharsetMapData>>>>
{
    CHARSET_MAP_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn charset_map_dir() -> PathBuf {
    // Resolve at RUNTIME, never via the compile-time `env!("CARGO_MANIFEST_DIR")`:
    // that path is the build machine's source tree, which is absent in an
    // installed release, so every charset-map load (e.g. `make-char
    // 'latin-jisx0201` from kinsoku.el during normal startup) would silently
    // fail -> `decode-char` returns nil -> "Invalid code(s)".
    // `charset_map_directory()` resolves under the install data dir
    // (`<runtime_root>/etc/charsets`), the neomacs equivalent of GNU's
    // `charset-map-path`. Memoized: the runtime root does not change mid-process.
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(neovm_value::runtime_root::charset_map_directory)
        .clone()
}

fn parse_hex_i64(value: &str) -> Option<i64> {
    i64::from_str_radix(value.trim().trim_start_matches("0x"), 16).ok()
}

fn parse_hex_range(value: &str) -> Option<(i64, i64)> {
    let value = value.trim();
    if let Some((from, to)) = value.split_once('-') {
        Some((parse_hex_i64(from)?, parse_hex_i64(to)?))
    } else {
        let code = parse_hex_i64(value)?;
        Some((code, code))
    }
}

fn parse_charset_map_file(path: &Path, info: &CharsetInfo) -> Option<CharsetMapData> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut code_to_char = rustc_hash::FxHashMap::default();
    let mut char_to_code = rustc_hash::FxHashMap::default();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        // GNU skips an entry it cannot use and carries on with the rest of the
        // file (`load_charset_map_from_file', src/charset.c). Every one of
        // these used to abandon the WHOLE map, which is not a hypothetical:
        // `big5-hkscs''s map opens with `0x8740', below that charset's own
        // minimum lead byte, so the entire charset was silently dead and every
        // `decode-char' for it answered the raw code offset instead.
        let (Some(source), Some(target)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Some((from, to)), Some(from_char)) = (parse_hex_range(source), parse_hex_i64(target))
        else {
            continue;
        };
        // GNU `load_charset_map` (src/charset.c): a map entry "FROM-TO C" maps
        // the *code-point* range [FROM, TO] to consecutive characters starting
        // at C, but the stepping follows the charset's code-space — i.e. it is
        // linear in the CODE INDEX, not in the raw 32-bit code point.  For a
        // multi-dimensional code-space (e.g. the gb18030 4-byte charsets, whose
        // valid bytes are 0x30-0x39 / 0x81-0xFE) most raw integers between FROM
        // and TO are NOT valid code points.  So convert both ends to indices,
        // then walk index by index, materializing each real code point via
        // INDEX_TO_CODE_POINT.  (The old code iterated raw integers, which
        // produced bogus code↔char pairs for every 4-byte charset.)
        // GNU's own range filter (src/charset.c:530-531), which also keeps the
        // loop below bounded: for a code-LINEAR charset
        // `charset_code_point_to_index' is a plain subtraction with no upper
        // bound, so a code past `max_code' would otherwise produce an enormous
        // index range to walk.
        if from < info.min_code
            || to > info.max_code
            || from > to
            || from_char > i64::from(neovm_value::emacs_char::MAX_CHAR)
        {
            continue;
        }
        let Some(from_index) = charset_code_point_to_index(info, from) else {
            continue;
        };
        let to_index = if from == to {
            from_index
        } else {
            match charset_code_point_to_index(info, to) {
                Some(index) => index,
                None => continue,
            }
        };
        if from_index < 0 || to_index < 0 || to_index < from_index {
            continue;
        }
        for offset in 0..=(to_index - from_index) {
            let index = from_index + offset;
            let Some(code) = charset_index_to_code_point(info, index) else {
                continue;
            };
            let ch = from_char + offset;
            code_to_char.insert(code, ch);
            char_to_code.entry(ch).or_insert(code);
        }
    }

    Some(CharsetMapData {
        code_to_char,
        char_to_code,
    })
}

/// Load (and cache) the code↔char tables of a charset `.map` file.  The owning
/// `info` supplies the code-space used to convert the map's code points to
/// linear indices (GNU `CODE_POINT_TO_INDEX`), so it is part of the cache key.
/// One resolved charset map, remembered per charset.
struct CharsetMapMemo {
    map_name: String,
    code_space: [i64; 8],
    min_code: i64,
    map: Option<Arc<CharsetMapData>>,
}

thread_local! {
    /// The map each charset last resolved to, indexed by charset id.
    ///
    /// Decoding or encoding a string asks for the same few charset maps once
    /// per character, and the global cache's key OWNS its name: every
    /// character allocated a `String`, hashed it with SipHash and probed a
    /// map -- 848 of the 1,450 instructions a KOI8-R character cost, against
    /// GNU's table lookup. Charset ids are small and dense, so one slot each
    /// keeps the lookup an index. A single-entry memo would thrash: encoding
    /// Shift_JIS alternates between three charsets per line.
    static CHARSET_MAP_MEMO: std::cell::RefCell<Vec<Option<CharsetMapMemo>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn memoized_charset_map(map_name: &str, info: &CharsetInfo) -> Option<Option<Arc<CharsetMapData>>> {
    let index = usize::try_from(info.id).ok()?;
    CHARSET_MAP_MEMO.with(|memo| {
        let memo = memo.borrow();
        let entry = memo.get(index)?.as_ref()?;
        (entry.map_name == map_name
            && entry.code_space == info.code_space
            && entry.min_code == info.min_code)
            .then(|| entry.map.clone())
    })
}

fn load_charset_map(map_name: &str, info: &CharsetInfo) -> Option<Arc<CharsetMapData>> {
    if let Some(hit) = memoized_charset_map(map_name, info) {
        return hit;
    }
    let key = CharsetMapCacheKey {
        map_name: map_name.to_string(),
        code_space: info.code_space,
        min_code: info.min_code,
    };
    if let Ok(cache) = charset_map_cache().read()
        && let Some(cached) = cache.get(&key)
    {
        let cached = cached.clone();
        remember_charset_map(map_name, info, &cached);
        return cached;
    }

    let loaded = parse_charset_map_file(&charset_map_dir().join(format!("{map_name}.map")), info)
        .map(Arc::new);
    if let Ok(mut cache) = charset_map_cache().write() {
        cache.insert(key, loaded.clone());
    }
    remember_charset_map(map_name, info, &loaded);
    loaded
}

fn remember_charset_map(map_name: &str, info: &CharsetInfo, map: &Option<Arc<CharsetMapData>>) {
    let Ok(index) = usize::try_from(info.id) else {
        return;
    };
    // A charset id indexes the registry, so this stays as small as the number
    // of charsets ever defined.
    if index > 4096 {
        return;
    }
    CHARSET_MAP_MEMO.with(|memo| {
        let mut memo = memo.borrow_mut();
        if memo.len() <= index {
            memo.resize_with(index + 1, || None);
        }
        memo[index] = Some(CharsetMapMemo {
            map_name: map_name.to_string(),
            code_space: info.code_space,
            min_code: info.min_code,
            map: map.clone(),
        });
    });
}

// ---------------------------------------------------------------------------
// Charset data types
// ---------------------------------------------------------------------------

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// How a charset maps code points to characters.
#[derive(Clone, Debug)]
pub(crate) enum CharsetMethod {
    /// code → code + offset (most common, e.g. ASCII, latin-iso8859-1)
    Offset(i64),
    /// Explicit mapping table backed by an Emacs `.map` file.
    Map(String),
    /// Subset of another charset
    Subset(CharsetSubsetSpec),
    /// Superset of other charsets
    Superset(Vec<(SymId, i64)>),
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum CharsetMethodSnapshot {
    Offset(i64),
    Map(String),
    Subset(CharsetSubsetSpecSnapshot),
    Superset(Vec<(SymId, i64)>),
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Debug)]
struct CharsetMapData {
    // Keyed by code point and character code -- small integers, hashed once
    // per decoded or encoded character. SipHash's mixing is for adversarial
    // keys; these are dense and internal.
    pub(crate) code_to_char: rustc_hash::FxHashMap<i64, i64>,
    pub(crate) char_to_code: rustc_hash::FxHashMap<i64, i64>,
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Debug)]
pub(crate) struct CharsetSubsetSpec {
    pub parent: SymId,
    pub parent_min_code: i64,
    pub parent_max_code: i64,
    pub offset: i64,
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct CharsetSubsetSpecSnapshot {
    pub parent: SymId,
    pub parent_min_code: i64,
    pub parent_max_code: i64,
    pub offset: i64,
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct CharsetInfoSnapshot {
    pub id: i64,
    pub name: SymId,
    pub dimension: i64,
    pub code_space: [i64; 8],
    pub min_code: i64,
    pub max_code: i64,
    pub iso_final_char: Option<i64>,
    pub iso_revision: Option<i64>,
    pub emacs_mule_id: Option<i64>,
    pub ascii_compatible_p: bool,
    pub supplementary_p: bool,
    pub unified_p: bool,
    pub invalid_code: Option<i64>,
    pub unify_map: Value,
    pub method: CharsetMethodSnapshot,
    pub plist: Vec<(SymId, Value)>,
}

/// A key of GNU's `iso_charset_table`: (dimension, chars-96?, final char).
pub(crate) type IsoDesignationKey = (i64, bool, i64);

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct CharsetRegistrySnapshot {
    pub charsets: Vec<CharsetInfoSnapshot>,
    pub priority: Vec<SymId>,
    pub emacs_mule_order: Vec<SymId>,
    /// Exact GNU Mule decode slots and independent historical header widths.
    /// Redefinition writes only its new slot; old slots are retained.
    pub emacs_mule_tables: ([Option<SymId>; 256], [u8; 256]),
    /// Modern snapshots preserve physical definition identities and explicit
    /// aliases. None reconstructs old materialized-alias snapshots.
    pub priority_identities: Option<Vec<SymId>>,
    pub aliases: Option<Vec<(SymId, SymId)>>,
    /// GNU's `iso_charset_table` winners, `((dimension, chars-96?, final
    /// char), charset name)`, sorted by key. None (older dumps) rebuilds the
    /// table approximately from the charsets.
    pub iso_designations: Option<Vec<(IsoDesignationKey, SymId)>>,
    /// `(identity, CHARSET_NAME)` when a redefinition kept the table id and
    /// published a different symbol (`charset.c:1114-1154`). None on older
    /// snapshots: every table key is its own published name.
    pub published_names: Option<Vec<(SymId, SymId)>>,
    /// `(name, identity, plist slot)`. None rebuilds sharing by comparing
    /// plist contents, which is what sections before version 5 stored.
    pub binding_slots: Option<Vec<(SymId, SymId, u32)>>,
    /// Plist slots in index order. `None` inside the vec is an unmaterialized
    /// slot. The outer None means the snapshot has no slot table.
    pub plist_slots: Option<Vec<Option<Vec<(SymId, Value)>>>>,
    /// The `charset-plist` object cached in each slot, parallel to
    /// `plist_slots`. An atom such as `42` is not a pair list. None on
    /// sections before version 6: restore rebuilds a list from the pairs.
    pub plist_lisp: Option<Vec<Option<Value>>>,
    /// Identities that joined `Viso_2022_charset_list` on their first
    /// definition (`charset.c:1167-1168`). A later definition does not add or
    /// remove that membership. None on older snapshots: every charset that
    /// still has an ISO final is treated as a member.
    pub iso2022_members: Option<Vec<SymId>>,
    /// `set-charset-priority` generation. Not stored in the dump: a reload
    /// starts at 0 and the first use rebinds to the dumped safe vector.
    pub iso2022_epoch: u64,
    /// `(coding-system, epoch bound at define or at the last refresh)`,
    /// sorted by name. Not stored in the dump.
    pub iso2022_coding_epochs: Vec<(SymId, u64)>,
    /// `(coding-system, members copied when the epoch matched or was
    /// rebound)`, sorted by name. Not stored in the dump.
    pub iso2022_coding_members: Vec<(SymId, Vec<SymId>)>,
    pub next_id: i64,
    /// Index into `priority` of the first non-preferred charset, mirroring GNU's
    /// `Vcharset_non_preferred_head` (charset.c:85). `char_charset` returns the
    /// `unicode` parent charset once a Unicode character crosses this boundary
    /// without matching a preferred charset. `None` means the boundary is the
    /// end of the list (GNU's `Qnil`).
    pub non_preferred_head: Option<usize>,
}

/// A charset's plist storage.
///
/// C-level charsets are registered by the build before a tagged heap may
/// exist, so their plists start `Unmaterialized`; only that state is replaced
/// by GNU's canonical C-level plist (charset.c:1268-1273) on the first
/// `charset-plist` read.  A snapshot restore and a Lisp `set-charset-plist`
/// always store `Set`, so an empty (`nil`) or one-pair Lisp value stays
/// authoritative instead of being mistaken for a build placeholder.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Clone, Debug)]
pub(crate) enum CharsetPlist {
    Unmaterialized,
    Set(Vec<(SymId, Value)>),
}

/// One GNU charset attribute vector (`Vcharset_hash_table` value).
///
/// `define-charset-alias` stores the target's current vector (`charset.c:1296`).
/// A later `define-charset-internal` of that name replaces only the name's hash
/// slot and `charset_table[id]` (`charset.c:1114-1154`); aliases that already
/// hold the old vector keep it. `set-charset-plist` mutates the vector in
/// place, so names that still share a slot observe the same Lisp object.
struct PlistSlot {
    plist: CharsetPlist,
    /// `charset-plist`'s return value. Built once so two reads are `eq`.
    lisp: Option<Value>,
}

/// A hash-table entry: the `charset_table` identity plus its attribute vector.
#[derive(Clone, Copy, Debug)]
struct CharsetBinding {
    identity: SymId,
    plist: u32,
}

fn plist_pairs_to_value(pairs: &[(SymId, Value)]) -> Value {
    let mut elems = Vec::with_capacity(pairs.len() * 2);
    for (key, val) in pairs {
        elems.push(Value::from_sym_id(*key));
        elems.push(*val);
    }
    Value::list(elems)
}

impl CharsetPlist {
    fn as_slice(&self) -> &[(SymId, Value)] {
        match self {
            Self::Unmaterialized => &[],
            Self::Set(plist) => plist,
        }
    }

    fn as_mut_vec(&mut self) -> Option<&mut Vec<(SymId, Value)>> {
        match self {
            Self::Unmaterialized => None,
            Self::Set(plist) => Some(plist),
        }
    }

    fn into_vec(self) -> Vec<(SymId, Value)> {
        match self {
            Self::Unmaterialized => Vec::new(),
            Self::Set(plist) => plist,
        }
    }
}

#[cfg(not(any(test, feature = "test-support")))]
/// Information about a single charset.
#[derive(Clone, Debug)]
struct CharsetInfo {
    id: i64,
    name: SymId,
    dimension: i64,
    code_space: [i64; 8],
    min_code: i64,
    max_code: i64,
    iso_final_char: Option<i64>,
    iso_revision: Option<i64>,
    emacs_mule_id: Option<i64>,
    ascii_compatible_p: bool,
    supplementary_p: bool,
    unified_p: bool,
    invalid_code: Option<i64>,
    unify_map: Value,
    method: CharsetMethod,
    plist: CharsetPlist,
}
#[cfg(any(test, feature = "test-support"))]
/// Information about a single charset.
#[derive(Clone, Debug)]
pub struct CharsetInfo {
    pub(crate) id: i64,
    pub(crate) name: SymId,
    pub(crate) dimension: i64,
    pub(crate) code_space: [i64; 8],
    pub(crate) min_code: i64,
    pub(crate) max_code: i64,
    iso_final_char: Option<i64>,
    iso_revision: Option<i64>,
    pub(crate) emacs_mule_id: Option<i64>,
    ascii_compatible_p: bool,
    pub(crate) supplementary_p: bool,
    pub(crate) unified_p: bool,
    invalid_code: Option<i64>,
    pub(crate) unify_map: Value,
    pub(crate) method: CharsetMethod,
    pub(crate) plist: CharsetPlist,
}

#[cfg(not(any(test, feature = "test-support")))]
/// Registry of known charsets, keyed by name.
#[doc(hidden)]
pub struct CharsetRegistry {
    // Keyed by SymId: small, dense, and probed twice per decoded or
    // encoded character, so the hash is the fast one.
    charsets: rustc_hash::FxHashMap<SymId, CharsetInfo>,
    /// Numeric physical slots, independent of public aliases and wire IDs.
    /// Derived from real physical membership on restore; never serialized.
    physical_ids: Vec<Option<SymId>>,
    /// Name → attribute vector captured at `define-charset-alias` (or the
    /// name's own vector). The identity is the `charset_table` key. Sharing a
    /// `plist` index is GNU sharing the attribute vector; redefinition installs
    /// a new slot for that name only.
    bindings: rustc_hash::FxHashMap<SymId, CharsetBinding>,
    plists: Vec<PlistSlot>,
    /// Names whose method identity is not the name itself. Derived from
    /// `bindings` for snapshots and the legacy alias mirror.
    aliases: rustc_hash::FxHashMap<SymId, SymId>,
    /// Priority-ordered list of charset names.
    priority: Vec<SymId>,
    /// GNU's ordered charset-ID list, represented by stable physical
    /// definition keys. Alias lookup may replace a public name's meaning but
    /// never changes an existing identity in this list. Its membership also
    /// reconstructs the numeric physical index; its order is only priority.
    /// The per-mutator registry snapshots/restores these plain symbol IDs
    /// with its own runtime state.
    priority_identities: Vec<SymId>,
    /// GNU's `Vemacs_mule_charset_list`: new Mule definitions append, while
    /// `set-charset-priority` reorders its existing members. This can differ
    /// from `priority` after an ordinary definition follows a supplementary
    /// charset. The existing runtime registry owns this plain symbol-id list;
    /// each mutator snapshots/restores its own registry and encoding views
    /// borrow no shared mutable state or GC-managed Values.
    emacs_mule_order: Vec<SymId>,
    /// GNU's last-definition-wins physical charset slots (charset.c:1181).
    emacs_mule_charsets: [Option<SymId>; 256],
    /// Header widths are historical writes, independent of current metadata.
    emacs_mule_bytes: [u8; 256],
    /// Index into `priority` of the first *non-preferred* charset, mirroring
    /// GNU's `Vcharset_non_preferred_head` (charset.c:85). When `char_charset`
    /// walks `priority` for a Unicode character (`<= MAX_UNICODE_CHAR`) and
    /// crosses this boundary without a match, it returns the `unicode` parent
    /// charset (charset.c:1990-1993) instead of continuing into the
    /// non-preferred subset charsets (`unicode-bmp`, `latin-iso8859-1`, ...).
    /// `None` means the boundary is the end of the list (GNU's `Qnil`).
    non_preferred_head: Option<usize>,
    /// The preferred charsets (`priority` up to `non_preferred_head`) by
    /// canonical name, captured when the priority is set.  GNU's ordered list
    /// holds charset ids, so re-pointing an alias later does not change which
    /// charsets are preferred.
    preferred_identities: Vec<SymId>,
    /// GNU's `iso_charset_table` (charset.c:103): (dimension, chars-96?,
    /// final char) -> charset name.  Written whenever a charset with an
    /// `:iso-final-char` is defined, so the last definition wins
    /// (charset.c:1163-1166), and never cleared.
    iso_charset_table: rustc_hash::FxHashMap<IsoDesignationKey, SymId>,
    /// `CHARSET_NAME` of a table slot whose published symbol differs from the
    /// stable map key. `iso-charset` and decoded charset properties read it.
    published_names: rustc_hash::FxHashMap<SymId, SymId>,
    /// Identities appended to GNU `Viso_2022_charset_list` when they were
    /// first defined with an ISO final (`charset.c:1167-1168`). Redefinition
    /// does not add or remove an identity.
    iso2022_members: rustc_hash::FxHashSet<SymId>,
    /// GNU's `Viso_2022_charset_list` in live order: new ISO-2022 definitions
    /// append (`charset.c:1167-1168`), while `set-charset-priority` reorders
    /// existing members into `priority_identities` order (`charset.c:2201-2219`).
    iso2022_order: Vec<SymId>,
    /// Bumped only by `set_priority`. This is the in-process stand-in for
    /// GNU replacing `Viso_2022_charset_list` (`charset.c:2173-2223`).
    iso2022_epoch: u64,
    /// Coding-system name to the epoch bound at define or at the last refresh.
    coding_iso2022_epochs: rustc_hash::FxHashMap<SymId, u64>,
    /// Coding-system name to the member list copied at that bind.
    coding_iso2022_members: rustc_hash::FxHashMap<SymId, Vec<SymId>>,
    /// Next auto-assigned charset ID.
    next_id: i64,
    /// True once any non-canonical (uninterned) symbol has been stored in this
    /// registry, allowing GC root collection to skip ~4,300 permanent canonical
    /// symbol pushes in steady state.
    has_non_canonical_syms: bool,
}
#[cfg(any(test, feature = "test-support"))]
/// Registry of known charsets, keyed by name.
#[doc(hidden)]
pub struct CharsetRegistry {
    // Keyed by SymId: small, dense, and probed twice per decoded or
    // encoded character, so the hash is the fast one.
    pub(crate) charsets: rustc_hash::FxHashMap<SymId, CharsetInfo>,
    /// See the production-struct comment. Sparse holes support raw fixtures.
    physical_ids: Vec<Option<SymId>>,
    /// Name → attribute vector captured at `define-charset-alias` (or the
    /// name's own vector). See the production-struct comment.
    bindings: rustc_hash::FxHashMap<SymId, CharsetBinding>,
    plists: Vec<PlistSlot>,
    /// Names whose method identity is not the name itself.
    aliases: rustc_hash::FxHashMap<SymId, SymId>,
    /// Priority-ordered list of charset names.
    pub(crate) priority: Vec<SymId>,
    /// GNU's ordered charset-ID list, represented by stable physical
    /// definition keys. Alias lookup may replace a public name's meaning but
    /// never changes an existing identity in this list. Its membership also
    /// reconstructs the numeric physical index; its order is only priority.
    /// The per-mutator registry snapshots/restores these plain symbol IDs
    /// with its own runtime state.
    priority_identities: Vec<SymId>,
    /// GNU's `Vemacs_mule_charset_list`: new Mule definitions append, while
    /// `set-charset-priority` reorders its existing members. This can differ
    /// from `priority` after an ordinary definition follows a supplementary
    /// charset. The existing runtime registry owns this plain symbol-id list;
    /// each mutator snapshots/restores its own registry and encoding views
    /// borrow no shared mutable state or GC-managed Values.
    emacs_mule_order: Vec<SymId>,
    /// GNU's last-definition-wins physical charset slots (charset.c:1181).
    emacs_mule_charsets: [Option<SymId>; 256],
    /// Header widths are historical writes, independent of current metadata.
    emacs_mule_bytes: [u8; 256],
    /// Index into `priority` of the first *non-preferred* charset, mirroring
    /// GNU's `Vcharset_non_preferred_head` (charset.c:85). When `char_charset`
    /// walks `priority` for a Unicode character (`<= MAX_UNICODE_CHAR`) and
    /// crosses this boundary without a match, it returns the `unicode` parent
    /// charset (charset.c:1990-1993) instead of continuing into the
    /// non-preferred subset charsets (`unicode-bmp`, `latin-iso8859-1`, ...).
    /// `None` means the boundary is the end of the list (GNU's `Qnil`).
    non_preferred_head: Option<usize>,
    /// The preferred charsets by canonical identity (test read surface; the
    /// production struct keeps this private). See the production definition.
    pub(crate) preferred_identities: Vec<SymId>,
    /// GNU's `iso_charset_table` (charset.c:103): (dimension, chars-96?,
    /// final char) -> charset name.  Written whenever a charset with an
    /// `:iso-final-char` is defined, so the last definition wins
    /// (charset.c:1163-1166), and never cleared.
    iso_charset_table: rustc_hash::FxHashMap<IsoDesignationKey, SymId>,
    /// `CHARSET_NAME` of a table slot whose published symbol differs from the
    /// stable map key. See the production-struct comment.
    published_names: rustc_hash::FxHashMap<SymId, SymId>,
    /// See the production-struct comment.
    iso2022_members: rustc_hash::FxHashSet<SymId>,
    /// See the production-struct comment.
    iso2022_order: Vec<SymId>,
    /// Bumped only by `set_priority`. This is the in-process stand-in for
    /// GNU replacing `Viso_2022_charset_list` (`charset.c:2173-2223`).
    iso2022_epoch: u64,
    /// Coding-system name to the epoch bound at define or at the last refresh.
    coding_iso2022_epochs: rustc_hash::FxHashMap<SymId, u64>,
    /// Coding-system name to the member list copied at that bind.
    coding_iso2022_members: rustc_hash::FxHashMap<SymId, Vec<SymId>>,
    /// Next auto-assigned charset ID.
    next_id: i64,
    /// See the production-struct comment.
    has_non_canonical_syms: bool,
}

/// GNU coding.c:11729-11736 initializes these before charset definitions.
fn initial_emacs_mule_bytes() -> [u8; 256] {
    let mut bytes = [1; 256];
    bytes[0x9A] = 3;
    bytes[0x9B] = 3;
    bytes[0x9C] = 4;
    bytes[0x9D] = 4;
    bytes
}

impl CharsetRegistry {
    /// Match charset.c:1181-1185: write only this slot, including on an
    /// existing physical definition. Old slots and widths survive moves,
    /// aliases and priority changes. The arrays belong to this heap registry.
    fn record_emacs_mule_definition(&mut self, identity: SymId) {
        let Some(info) = self.charsets.get(&identity) else {
            return;
        };
        let Some(id) = info.emacs_mule_id.and_then(|id| u8::try_from(id).ok()) else {
            return;
        };
        self.emacs_mule_charsets[usize::from(id)] = Some(identity);
        self.emacs_mule_bytes[usize::from(id)] =
            info.dimension as u8 + if id < 0xA0 { 1 } else { 2 };
    }

    /// Create a new registry pre-populated with the standard charsets.
    ///
    /// The canonical plists hold Lisp `Value`s and are materialized only when
    /// a tagged heap is available (always in tests, which use the fallback
    /// heap). A thread with no heap (the GUI render thread) keeps the plain
    /// fields and empty plists.
    pub fn new() -> Self {
        Self::build(cfg!(test) || neovm_value::tagged::gc::current_tagged_heap_identity().is_some())
    }

    fn build(materialize_plists: bool) -> Self {
        let mut reg = Self {
            charsets: rustc_hash::FxHashMap::default(),
            physical_ids: Vec::new(),
            bindings: rustc_hash::FxHashMap::default(),
            plists: Vec::new(),
            aliases: rustc_hash::FxHashMap::default(),
            priority: Vec::new(),
            priority_identities: Vec::new(),
            emacs_mule_order: Vec::new(),
            emacs_mule_charsets: [None; 256],
            emacs_mule_bytes: initial_emacs_mule_bytes(),
            non_preferred_head: None,
            preferred_identities: Vec::new(),
            iso_charset_table: rustc_hash::FxHashMap::default(),
            published_names: rustc_hash::FxHashMap::default(),
            iso2022_members: rustc_hash::FxHashSet::default(),
            iso2022_order: Vec::new(),
            iso2022_epoch: 0,
            coding_iso2022_epochs: rustc_hash::FxHashMap::default(),
            coding_iso2022_members: rustc_hash::FxHashMap::default(),
            next_id: 0,
            has_non_canonical_syms: false,
        };
        reg.init_standard_charsets(materialize_plists);
        // GNU's dumped Emacs has only `ascii` preferred by default (the locale
        // setup runs `set-charset-priority` with the ASCII-first list), so a
        // freshly started session classifies non-ASCII BMP characters as the
        // `unicode` parent charset, never the non-preferred `unicode-bmp`
        // subset (`(char-charset ?é)` => `unicode`). Seed the boundary to match:
        // index 1 == everything after `ascii` (priority[0]) is non-preferred.
        // `set-language-environment` / `set-charset-priority` override this at
        // runtime (e.g. the UTF-8 environment moves `unicode-bmp` to the front).
        reg.non_preferred_head = Some(1);
        reg.capture_preferred_identities();
        reg
    }

    /// Root-free detached placeholder. [`Self::new`] and [`Self::build`] still
    /// install the standard charsets.
    fn empty() -> Self {
        Self {
            charsets: rustc_hash::FxHashMap::default(),
            physical_ids: Vec::new(),
            bindings: rustc_hash::FxHashMap::default(),
            plists: Vec::new(),
            aliases: rustc_hash::FxHashMap::default(),
            priority: Vec::new(),
            priority_identities: Vec::new(),
            emacs_mule_order: Vec::new(),
            emacs_mule_charsets: [None; 256],
            emacs_mule_bytes: initial_emacs_mule_bytes(),
            non_preferred_head: None,
            preferred_identities: Vec::new(),
            iso_charset_table: rustc_hash::FxHashMap::default(),
            published_names: rustc_hash::FxHashMap::default(),
            iso2022_members: rustc_hash::FxHashSet::default(),
            iso2022_order: Vec::new(),
            iso2022_epoch: 0,
            coding_iso2022_epochs: rustc_hash::FxHashMap::default(),
            coding_iso2022_members: rustc_hash::FxHashMap::default(),
            next_id: 0,
            has_non_canonical_syms: false,
        }
    }

    #[inline]
    fn note_sym_id(&mut self, sym: SymId) {
        if !neovm_value::intern::is_canonical_id(sym) {
            self.has_non_canonical_syms = true;
        }
    }

    fn note_plist_keys(&mut self, plist: &[(SymId, Value)]) {
        if self.has_non_canonical_syms {
            return;
        }
        for &(key, _) in plist {
            if !neovm_value::intern::is_canonical_id(key) {
                self.has_non_canonical_syms = true;
                return;
            }
        }
    }

    fn recompute_has_non_canonical_syms(&mut self) {
        let is_non_canon = |id: SymId| !neovm_value::intern::is_canonical_id(id);
        self.has_non_canonical_syms = self.charsets.iter().any(|(&name, info)| {
            is_non_canon(name)
                || info
                    .plist
                    .as_slice()
                    .iter()
                    .any(|&(key, _)| is_non_canon(key))
        }) || self.bindings.keys().any(|&name| is_non_canon(name))
            || self
                .aliases
                .iter()
                .any(|(&a, &t)| is_non_canon(a) || is_non_canon(t))
            || self.iso_charset_table.values().any(|&n| is_non_canon(n))
            || self
                .published_names
                .iter()
                .any(|(&a, &b)| is_non_canon(a) || is_non_canon(b))
            || self.iso2022_members.iter().any(|&m| is_non_canon(m))
            || self.coding_iso2022_epochs.keys().any(|&c| is_non_canon(c))
            || self
                .coding_iso2022_members
                .iter()
                .any(|(&c, ms)| is_non_canon(c) || ms.iter().any(|&m| is_non_canon(m)))
            || self.plists.iter().any(|slot| {
                slot.plist
                    .as_slice()
                    .iter()
                    .any(|&(key, _)| is_non_canon(key))
            });
    }

    /// Method identity captured for `name`.
    ///
    /// GNU `CHECK_CHARSET_GET_ID` reads the id stored in the name's attribute
    /// vector (`charset.h:374-381`). `define-charset-alias` copies that vector
    /// (`charset.c:1296`), so a later alias of the target name does not retarget
    /// this one, and one lookup is the whole chain.
    fn resolve_name(&self, name: SymId) -> SymId {
        self.bindings
            .get(&name)
            .map(|binding| binding.identity)
            .unwrap_or(name)
    }

    fn slot_is_referenced(&self, index: u32) -> bool {
        self.bindings.values().any(|binding| binding.plist == index)
    }

    /// Drop a vector no binding still holds. An alias that captured it stays
    /// rooted; a redefinition that nobody captured does not.
    fn release_plist_slot(&mut self, index: u32) {
        if self.slot_is_referenced(index) {
            return;
        }
        let Some(slot) = self.plists.get_mut(index as usize) else {
            return;
        };
        slot.plist = CharsetPlist::Unmaterialized;
        slot.lisp = None;
    }

    fn push_plist(&mut self, plist: CharsetPlist) -> u32 {
        let mut referenced = vec![false; self.plists.len()];
        for binding in self.bindings.values() {
            if let Some(flag) = referenced.get_mut(binding.plist as usize) {
                *flag = true;
            }
        }
        if let Some(index) = self.plists.iter().enumerate().find_map(|(index, slot)| {
            let empty = matches!(slot.plist, CharsetPlist::Unmaterialized) && slot.lisp.is_none();
            (empty && !referenced[index]).then_some(index)
        }) {
            self.plists[index] = PlistSlot { plist, lisp: None };
            return u32::try_from(index).unwrap_or(u32::MAX);
        }
        let index = u32::try_from(self.plists.len()).unwrap_or(u32::MAX);
        self.plists.push(PlistSlot { plist, lisp: None });
        index
    }

    /// Bind `name` to a fresh vector whose identity is the table slot `name`.
    fn bind_new_slot(&mut self, name: SymId) {
        let plist = self
            .charsets
            .get(&name)
            .map(|info| info.plist.clone())
            .unwrap_or(CharsetPlist::Unmaterialized);
        let plist = self.push_plist(plist);
        let previous = self.bindings.get(&name).map(|old| old.plist);
        self.bindings.insert(
            name,
            CharsetBinding {
                identity: name,
                plist,
            },
        );
        self.aliases.remove(&name);
        if let Some(previous) = previous
            && previous != plist
        {
            self.release_plist_slot(previous);
        }
    }

    fn remember_alias(&mut self, name: SymId, binding: CharsetBinding) {
        let previous = self.bindings.get(&name).map(|old| old.plist);
        self.bindings.insert(name, binding);
        if binding.identity != name {
            self.aliases.insert(name, binding.identity);
        } else {
            self.aliases.remove(&name);
        }
        if let Some(previous) = previous
            && previous != binding.plist
        {
            self.release_plist_slot(previous);
        }
    }

    fn published_name(&self, identity: SymId) -> SymId {
        self.published_names
            .get(&identity)
            .copied()
            .unwrap_or(identity)
    }

    fn prepare_defined_plist(info: &mut CharsetInfo) {
        if let Some(plist) = info.plist.as_mut_vec() {
            let dim_sym = intern(":dimension");
            if !plist.iter().any(|(k, _)| *k == dim_sym) {
                plist.push((dim_sym, Value::fixnum(info.dimension)));
            }
        }
    }

    /// Install a Lisp `define-charset-internal`.
    ///
    /// A name already in the hash keeps the id in its current vector and
    /// overwrites `charset_table[id]` (`charset.c:1114-1154`). Only that name's
    /// hash slot receives the new attribute vector. The ordered list gains an
    /// entry only the first time this identity appears there.
    fn define_charset(&mut self, mut info: CharsetInfo) -> Result<(), Flow> {
        Self::prepare_defined_plist(&mut info);
        self.note_sym_id(info.name);
        self.note_plist_keys(info.plist.as_slice());
        let name = info.name;
        let supplementary_p = info.supplementary_p;
        if let Some(binding) = self.bindings.get(&name).copied() {
            let identity = binding.identity;
            if let Some(old) = self.charsets.get(&identity) {
                info.id = old.id;
            }
            // The map key stays the id's original name. GNU overwrites
            // `charset_table[id]` and publishes `args[charset_arg_name]`
            // (`charset.c:1114-1154`), so `iso-charset` returns this
            // definition's symbol, not the key the table slot is stored under.
            let published = info.name;
            info.name = identity;
            if published != identity {
                self.published_names.insert(identity, published);
            } else {
                self.published_names.remove(&identity);
            }
            self.charsets.insert(identity, info);
            self.record_emacs_mule_definition(identity);
            self.record_iso_designation(identity);
            let plist = self
                .charsets
                .get(&identity)
                .map(|stored| stored.plist.clone())
                .unwrap_or(CharsetPlist::Unmaterialized);
            let plist = self.push_plist(plist);
            self.remember_alias(name, CharsetBinding { identity, plist });
            if !self.priority.contains(&identity) {
                self.add_to_ordered(identity, supplementary_p);
            }
            if !self.priority_identities.contains(&identity) {
                self.add_to_identity_order(identity, supplementary_p);
                if self
                    .charsets
                    .get(&identity)
                    .is_some_and(|stored| stored.emacs_mule_id.is_some())
                {
                    self.emacs_mule_order.push(identity);
                }
            }
            return Ok(());
        }
        // Only a new hash entry consumes a physical slot. A Mule wire byte
        // is a separate designation (charset.c:1114-1154,1181-1185).
        info.id = self.alloc_id()?;
        self.register_inner(info);
        Ok(())
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn make_default(id: i64, name: &str) -> CharsetInfo {
        CharsetInfo {
            id,
            name: intern(name),
            dimension: 1,
            code_space: [0, 127, 0, 0, 0, 0, 0, 0],
            min_code: 0,
            max_code: 127,
            iso_final_char: None,
            iso_revision: None,
            emacs_mule_id: None,
            ascii_compatible_p: false,
            supplementary_p: false,
            unified_p: false,
            invalid_code: None,
            unify_map: Value::NIL,
            method: CharsetMethod::Offset(0),
            plist: CharsetPlist::Unmaterialized,
        }
    }

    fn init_standard_charsets(&mut self, materialize_plists: bool) {
        // The five C-level charsets are defined by GNU's `init_charset_once`
        // (charset.c:2444-2468) in this exact order — ascii, iso-8859-1,
        // unicode, emacs, eight-bit — and each is appended to
        // `Vcharset_ordered_list`.  `emacs` and `eight-bit` are supplementary
        // (the 2nd-to-last argument to `define_charset_internal` is 1), so they
        // accrue at the tail of the ordered list.  Registering them here in the
        // same order seeds the priority list to match GNU before mule-conf.el
        // defines the remaining ~174 Lisp charsets.
        let mut ascii = Self::make_default(0, "ascii");
        ascii.ascii_compatible_p = true;
        ascii.iso_final_char = Some(66); // ISO final char 'B'
        ascii.emacs_mule_id = Some(0);
        self.register_builtin(ascii, materialize_plists);

        // iso-8859-1 is a full 0-255 charset with identity mapping
        // (code_offset=0, min_code=0, max_code=255, ascii_compatible=true),
        // matching the built-in definition in GNU Emacs charset.c.
        // This is distinct from latin-iso8859-1 which only covers the
        // right-hand part (code points 32-127 mapping to characters 160-255).
        let mut iso_8859_1 = Self::make_default(1, "iso-8859-1");
        iso_8859_1.code_space = [0, 255, 0, 0, 0, 0, 0, 0];
        iso_8859_1.min_code = 0;
        iso_8859_1.max_code = 255;
        iso_8859_1.ascii_compatible_p = true;
        iso_8859_1.method = CharsetMethod::Offset(0);
        self.register_builtin(iso_8859_1, materialize_plists);

        let mut unicode = Self::make_default(2, "unicode");
        unicode.dimension = 3;
        unicode.code_space = [0, 255, 0, 255, 0, 16, 0, 0];
        unicode.max_code = 0x10FFFF;
        unicode.ascii_compatible_p = true; // GNU charset-plist :ascii-compatible-p t
        self.register_builtin(unicode, materialize_plists);

        let mut emacs = Self::make_default(3, "emacs");
        emacs.dimension = 3;
        emacs.code_space = [0, 255, 0, 255, 0, 63, 0, 0];
        emacs.max_code = 0x3FFF7F;
        emacs.ascii_compatible_p = true; // GNU charset-plist :ascii-compatible-p t
        emacs.supplementary_p = true; // GNU define_charset_internal: supplementary=1
        self.register_builtin(emacs, materialize_plists);

        let mut eight_bit = Self::make_default(4, "eight-bit");
        eight_bit.code_space = [128, 255, 0, 0, 0, 0, 0, 0];
        eight_bit.min_code = 128;
        eight_bit.max_code = 255;
        eight_bit.supplementary_p = true;
        eight_bit.method = CharsetMethod::Offset(0x3FFF80);
        self.register_builtin(eight_bit, materialize_plists);

        self.define_alias(intern("ucs"), intern("unicode"));
    }

    /// Register a built-in (C-level) charset, giving it GNU's canonical
    /// charset plist before insertion.  GNU defines these charsets in C via
    /// `define_charset_internal` (charset.c:1268), which builds the plist as
    /// `:name :dimension :code-space :iso-final-char :emacs-mule-id
    /// :ascii-compatible-p :code-offset` in that order; mule-conf.el then
    /// appends `:docstring`/`:short-name`/`:long-name` via put-charset-property.
    /// Charsets created from Lisp `define-charset` keep the plist they were
    /// defined with, so they go through the plain `register`.
    fn register_builtin(&mut self, mut info: CharsetInfo, materialize_plists: bool) {
        // The canonical plist holds Lisp `Value`s (the `:code-space` vector
        // allocates on the tagged heap). `CharsetRegistry` is a thread-local
        // lazily built on whatever thread first needs it — including the GUI
        // render thread, which does font/char matching through the registry's
        // plain fields but has no VM heap. Only materialize the Lisp plist when
        // a heap is available (always so in tests via the fallback heap, and on
        // the Lisp thread); the render thread keeps the fields and an empty
        // plist (it never reads `charset-plist`). Without this guard,
        // `Value::vector` panics with "no TaggedHeap set for this thread".
        if matches!(info.plist, CharsetPlist::Unmaterialized) && materialize_plists {
            info.plist = CharsetPlist::Set(Self::canonical_builtin_plist(&info));
        }
        self.register(info);
    }

    /// GNU's C-level `define_charset_internal` plist (charset.c:1268-1273):
    /// `:name :dimension :code-space :iso-final-char :emacs-mule-id
    /// :ascii-compatible-p :code-offset`, in that order.  Materializing it
    /// allocates the `:code-space` vector on the tagged heap; the caller
    /// guarantees a heap is available.
    fn canonical_builtin_plist(info: &CharsetInfo) -> Vec<(SymId, Value)> {
        let code_offset = match info.method {
            CharsetMethod::Offset(n) => n,
            _ => 0,
        };
        let code_space = info
            .code_space
            .iter()
            .map(|&n| Value::fixnum(n))
            .collect::<Vec<_>>();
        vec![
            (intern(":name"), Value::from_sym_id(info.name)),
            (intern(":dimension"), Value::fixnum(info.dimension)),
            (intern(":code-space"), Value::vector(code_space)),
            (
                intern(":iso-final-char"),
                info.iso_final_char.map_or(Value::NIL, Value::fixnum),
            ),
            (
                intern(":emacs-mule-id"),
                info.emacs_mule_id.map_or(Value::NIL, Value::fixnum),
            ),
            (
                intern(":ascii-compatible-p"),
                if info.ascii_compatible_p {
                    Value::T
                } else {
                    Value::NIL
                },
            ),
            (intern(":code-offset"), Value::fixnum(code_offset)),
        ]
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    fn register(&mut self, info: CharsetInfo) {
        self.register_inner(info);
    }

    fn register_inner(&mut self, mut info: CharsetInfo) {
        // Ensure the plist includes :dimension so that Elisp
        // charset-dimension (which reads the plist) returns a value.
        // GNU define-charset includes :dimension in the plist
        // (charset.c:1269-1273).  Dynamic charsets from define-charset carry
        // a real Set plist and only gain :dimension when absent; an
        // Unmaterialized build plist stays empty until the canonical
        // materialization supplies the full list.
        Self::prepare_defined_plist(&mut info);
        self.note_sym_id(info.name);
        self.note_plist_keys(info.plist.as_slice());
        let name = info.name;
        let supplementary_p = info.supplementary_p;
        let iso_final = info.iso_final_char;
        // A low-level register of a name that is already an alias keeps a
        // separate table entry under that name (the Mule redefinition
        // fallback). The public binding stays on the identity captured before
        // this register: encode, decode, and id still follow that charset, and
        // the new key does not become a second ordered-list member.
        let prior = self.resolve_name(name);
        let keep_public_identity = prior != name && self.charsets.contains_key(&prior);
        let existing_physical = self.priority_identities.contains(&name);
        if !keep_public_identity || existing_physical {
            // Raw register is the C-builtin/test-fixture seam. Explicit sparse
            // IDs reserve slots, but replacing a physical slot cannot move it.
            if let Some(old) = self.charsets.get(&name)
                && existing_physical
            {
                info.id = old.id;
            }
            self.index_physical_id(name, info.id);
        }
        // GNU `new_definition_p` is a hash miss (`charset.c:1114-1148`). Only
        // that first definition with an ISO final joins `Viso_2022_charset_list`.
        let new_definition =
            !self.bindings.contains_key(&name) && !self.charsets.contains_key(&name);
        // `charset.c:967-975` rejects a final outside `'0'..=127` before any
        // registry write. `nil` is stored as "no final" and does not join.
        let joined = new_definition
            && iso_final.is_some_and(|final_char| (i64::from(b'0')..=127).contains(&final_char))
            && !keep_public_identity;
        self.charsets.insert(name, info);
        self.record_emacs_mule_definition(name);
        if joined && self.iso2022_members.insert(name) {
            self.iso2022_order.push(name);
        }
        if !keep_public_identity {
            self.bind_new_slot(name);
        }
        self.record_iso_designation(name);
        // GNU's `Fdefine_charset_internal` appends every NEWLY-defined charset
        // to `Vcharset_ordered_list` (charset.c:1191-1219).  This is what makes
        // `charset-priority-list` return the full registered set in definition
        // order. Only add a charset the first time it enters the ordered list.
        let resolved = if keep_public_identity { prior } else { name };
        if !self.priority.contains(&resolved) {
            self.add_to_ordered(resolved, supplementary_p);
        }
        if !self.priority_identities.contains(&resolved) {
            self.add_to_identity_order(resolved, supplementary_p);
            // GNU appends Mule members on first definition, even when
            // the ordinary priority list inserts before supplementary
            // charsets (charset.c:1181-1189).
            if self
                .charsets
                .get(&resolved)
                .is_some_and(|info| info.emacs_mule_id.is_some())
            {
                self.emacs_mule_order.push(resolved);
            }
        }
    }

    /// Insert NAME into the priority/ordered list following GNU's
    /// `Fdefine_charset_internal` rule (charset.c:1191-1219):
    /// - supplementary charsets are appended to the end;
    /// - non-supplementary charsets are inserted just before the first
    ///   supplementary charset (or at the end if there is no supplementary
    ///   charset yet).
    fn add_to_ordered(&mut self, name: SymId, supplementary_p: bool) {
        if supplementary_p {
            self.priority.push(name);
            return;
        }
        // Find the position of the first supplementary charset.
        let first_supp = self.priority.iter().position(|&id| {
            self.charsets
                .get(&id)
                .map(|cs| cs.supplementary_p)
                .unwrap_or(false)
        });
        match first_supp {
            Some(idx) => self.priority.insert(idx, name),
            None => self.priority.push(name),
        }
    }

    /// Keep the physical-ID ordering GNU uses, independently of alias names
    /// that the existing public priority list may contain.
    fn add_to_identity_order(&mut self, name: SymId, supplementary_p: bool) {
        if supplementary_p {
            self.priority_identities.push(name);
            return;
        }
        let first_supp = self.priority_identities.iter().position(|id| {
            self.charsets
                .get(id)
                .is_some_and(|info| info.supplementary_p)
        });
        match first_supp {
            Some(index) => self.priority_identities.insert(index, name),
            None => self.priority_identities.push(name),
        }
    }

    /// Reserve the next physical slot before committing a new definition.
    fn alloc_id(&mut self) -> Result<i64, Flow> {
        let id = self.next_id;
        if !(0..MAX_CHARSET_COUNT).contains(&id) {
            return Err(neovm_value::error::memory_exhausted_error());
        }
        let length = id as usize + 1;
        self.physical_ids
            .try_reserve(length.saturating_sub(self.physical_ids.len()))
            .map_err(|_| neovm_value::error::memory_exhausted_error())?;
        self.next_id = id + 1;
        Ok(id)
    }

    /// Index trusted C definitions, explicit raw fixtures, or validated
    /// snapshot members. Distinct real identities may never share a slot.
    /// Alias mirrors never call this method. Sparse fixtures reserve their
    /// claimed IDs so later ordinary allocations cannot collide with them.
    fn index_physical_id(&mut self, identity: SymId, id: i64) {
        assert!(
            (0..MAX_CHARSET_COUNT).contains(&id),
            "invalid physical charset ID"
        );
        let index = id as usize;
        if self.physical_ids.len() <= index {
            self.physical_ids.resize(index + 1, None);
        }
        assert!(
            self.physical_ids[index].is_none_or(|stored| stored == identity),
            "distinct physical charsets share an ID"
        );
        self.physical_ids[index] = Some(identity);
        self.next_id = self.next_id.max(id + 1);
    }

    fn physical_identity(&self, id: i64) -> Option<SymId> {
        let index = usize::try_from(id).ok()?;
        self.physical_ids.get(index).copied().flatten()
    }

    fn rebuild_physical_ids(&mut self) {
        let frontier = self.next_id;
        assert!(
            (0..=MAX_CHARSET_COUNT).contains(&frontier),
            "invalid charset frontier"
        );
        self.physical_ids.clear();
        // Priority can reorder these identities but cannot change physical
        // membership. Public bindings and snapshot alias clones cannot supply
        // that membership: even a name rebound as an alias keeps its old slot.
        for index in 0..self.priority_identities.len() {
            let identity = self.priority_identities[index];
            let id = self.charsets[&identity].id;
            assert!(id < frontier, "physical charset lies beyond its frontier");
            self.index_physical_id(identity, id);
        }
        assert_eq!(self.next_id, frontier);
    }

    /// Return true if a charset with the given name exists.
    pub fn contains(&self, name: &str) -> bool {
        lookup_interned(name).is_some_and(|id| self.contains_symbol(id))
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn contains_symbol(&self, name: SymId) -> bool {
        self.charsets.contains_key(&self.resolve_name(name))
    }

    /// GNU `charset->ascii_compatible_p`, the flag `Fset_fontset_font`
    /// (`src/fontset.c:1619`) reads to decide that an ASCII font changed.
    fn ascii_compatible(&self, name: &str) -> bool {
        lookup_interned(name).is_some_and(|id| {
            self.charsets
                .get(&self.resolve_name(id))
                .is_some_and(|info| info.ascii_compatible_p)
        })
    }

    /// Return the list of all charset names (unordered).
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub fn names(&self) -> Vec<String> {
        self.charsets
            .keys()
            .map(|name| resolve_sym(*name).to_string())
            .collect()
    }

    /// Return the priority-ordered list of charset names.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn priority_list(&self) -> &[SymId] {
        &self.priority
    }

    /// Capture the preferred charsets, GNU's `Vcharset_ordered_list` up to
    /// `Vcharset_non_preferred_head`, by canonical name.
    fn capture_preferred_identities(&mut self) {
        let end = self.non_preferred_head.unwrap_or(self.priority.len());
        self.preferred_identities = self.priority[..end.min(self.priority.len())]
            .iter()
            .map(|&name| self.resolve_name(name))
            .collect();
    }

    /// Classify a character into the highest-priority charset that contains it,
    /// mirroring GNU `char_charset` (charset.c:1968-1998) walking
    /// `Vcharset_ordered_list`.
    ///
    /// ASCII (`< 0x80`) short-circuits to `ascii` (GNU `CHAR_CHARSET`,
    /// charset.h:404). Otherwise the charsets are tried in priority order and
    /// the first whose `ENCODE_CHAR` succeeds wins. When a Unicode character
    /// (`<= MAX_UNICODE_CHAR`) crosses the `non_preferred_head` boundary
    /// without a match, GNU returns the dimension-3 `unicode` parent charset
    /// rather than descend into the non-preferred subsets such as
    /// `unicode-bmp`/`latin-iso8859-1` (charset.c:1990-1993). Characters past
    /// Unicode fall back to `emacs` (`<= MAX_5_BYTE_CHAR`) or `eight-bit`.
    ///
    /// This is what makes `(char-charset ?é)` follow the active charset
    /// priority: `unicode` under the default ASCII-only priority, but
    /// `unicode-bmp` once `set-language-environment "UTF-8"` moves the BMP
    /// subset to the front.
    pub(crate) fn classify_char(&self, ch: i64) -> SymId {
        // GNU `CHAR_CHARSET (c)` (`src/charset.h`): ASCII bypasses
        // `Vcharset_ordered_list` and always classifies as `ascii`.
        if (0..=0x7F).contains(&ch) {
            return intern("ascii");
        }
        self.classify_char_in_priority_order(ch)
    }

    /// GNU `char_charset (c, Qnil, NULL)` (`src/charset.c:1969-1998`): walks
    /// `Vcharset_ordered_list` without the `CHAR_CHARSET` ASCII shortcut. Used
    /// when a coding-system restriction (such as `raw-text` or `no-conversion`)
    /// has a `nil` `:charset-list`.
    pub(crate) fn classify_char_in_priority_order(&self, ch: i64) -> SymId {
        const MAX_UNICODE_CHAR: i64 = 0x10_FFFF;
        const MAX_5_BYTE_CHAR: i64 = 0x3F_FF7F;

        for (i, &charset) in self.priority.iter().enumerate() {
            if self.encode_char(charset, ch).is_some() {
                return charset;
            }
            // GNU advances past `priority[i]`; before examining the next
            // charset it returns `unicode` when that next slot begins the
            // non-preferred region and `ch` is within Unicode.
            if ch <= MAX_UNICODE_CHAR && self.non_preferred_head == Some(i + 1) {
                return intern("unicode");
            }
        }

        // End of the ordered list (GNU's `charset_list == Qnil`): a Unicode
        // char with a `None` (== `Qnil`) boundary still resolves to `unicode`.
        if ch <= MAX_UNICODE_CHAR {
            intern("unicode")
        } else if ch <= MAX_5_BYTE_CHAR {
            intern("emacs")
        } else {
            intern("eight-bit")
        }
    }

    /// Move the requested charset names to the front of the priority list
    /// (deduplicated, preserving relative order for remaining entries).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn set_priority(&mut self, requested: &[SymId]) {
        let mut identity_seen = HashSet::with_capacity(self.priority_identities.len());
        let mut identity_order = Vec::with_capacity(self.priority_identities.len());
        for &name in requested {
            let identity = self.resolve_name(name);
            if self.priority_identities.contains(&identity) && identity_seen.insert(identity) {
                identity_order.push(identity);
            }
        }
        for &identity in &self.priority_identities {
            if identity_seen.insert(identity) {
                identity_order.push(identity);
            }
        }
        self.priority_identities = identity_order;

        let mut seen = HashSet::with_capacity(self.priority.len() + requested.len());
        let mut reordered = Vec::with_capacity(self.priority.len() + requested.len());

        for &name in requested {
            if seen.insert(name) {
                reordered.push(name);
            }
        }

        // GNU `Fset_charset_priority` (charset.c:2184-2196) sets
        // `Vcharset_non_preferred_head` to the old ordered list with the
        // requested charsets removed: the boundary therefore sits right after
        // the prepended preferred charsets. That count is exactly the prefix
        // built by the loop above.
        self.non_preferred_head = Some(reordered.len());

        for &name in &self.priority {
            if seen.insert(name) {
                reordered.push(name);
            }
        }

        self.priority = reordered;
        self.capture_preferred_identities();
        // GNU sorts existing Mule-list membership into the newly chosen
        // global order (charset.c:2201-2219); a priority change never adds a
        // charset that was absent from the Mule list.
        let mule_members: HashSet<_> = self.emacs_mule_order.iter().copied().collect();
        self.emacs_mule_order = self
            .priority_identities
            .iter()
            .copied()
            .filter(|identity| mule_members.contains(identity))
            .collect();
        self.iso2022_order = self
            .priority_identities
            .iter()
            .copied()
            .filter(|identity| self.iso2022_members.contains(identity))
            .collect();
        // GNU assigns a new `Viso_2022_charset_list` object here
        // (`charset.c:2213-2222`). A later `nconc2` keeps that object, so
        // only this call moves the epoch.
        self.iso2022_epoch = self.iso2022_epoch.saturating_add(1);
    }

    /// Return the plist for a charset, or None if not found.
    ///
    /// This is the name's attribute vector, not `charset_table[id]`. An alias
    /// keeps the vector it captured even after the canonical name is redefined.
    pub fn plist(&self, name: SymId) -> Option<&[(SymId, Value)]> {
        let index = self.bindings.get(&name)?.plist as usize;
        self.plists.get(index).map(|slot| slot.plist.as_slice())
    }

    /// Materialize a built-in charset's canonical C-level plist on first
    /// `charset-plist` use, when the registry was built before this thread
    /// had a tagged heap (a test-support dependency build whose registry TLS
    /// initialized first).  `charset-plist` only runs on a Lisp thread, where
    /// a Context heap -- or the test fallback heap under the A-prime feature
    /// -- is installed, so the `:code-space` vector allocation is safe.
    ///
    /// Only an `Unmaterialized` entry is replaced.  `Set` is authoritative by
    /// construction: a snapshot restore and a Lisp `set-charset-plist` always
    /// store `Set`, so `nil` or a one-pair plist is never sniffed back into
    /// the canonical list (GNU keeps the Lisp value verbatim).
    pub(crate) fn ensure_builtin_plist(&mut self, name: SymId) {
        let Some(binding) = self.bindings.get(&name).copied() else {
            return;
        };
        let index = binding.plist as usize;
        let Some(slot) = self.plists.get(index) else {
            return;
        };
        if !matches!(slot.plist, CharsetPlist::Unmaterialized) {
            return;
        }
        let Some(info) = self.charsets.get(&binding.identity).cloned() else {
            return;
        };
        let plist = CharsetPlist::Set(Self::canonical_builtin_plist(&info));
        if let Some(slot) = self.plists.get_mut(index) {
            slot.plist = plist.clone();
            slot.lisp = None;
        }
        if self
            .bindings
            .get(&binding.identity)
            .is_some_and(|primary| primary.plist == binding.plist)
            && let Some(stored) = self.charsets.get_mut(&binding.identity)
        {
            stored.plist = plist;
        }
    }

    /// The Lisp object `charset-plist` returns. Materialized once per vector
    /// so two names that share the vector are `eq`, and a redefinition that
    /// installs a new vector is not.
    fn charset_plist_lisp(&mut self, name: SymId) -> Option<Value> {
        self.ensure_builtin_plist(name);
        let index = self.bindings.get(&name)?.plist as usize;
        let slot = self.plists.get_mut(index)?;
        if slot.lisp.is_none() {
            slot.lisp = Some(plist_pairs_to_value(slot.plist.as_slice()));
        }
        slot.lisp
    }

    /// Return the internal ID for a charset, if known.
    pub fn id(&self, name: SymId) -> Option<i64> {
        self.charsets
            .get(&self.resolve_name(name))
            .map(|info| info.id)
    }

    /// GNU `Fdefine_charset_internal` (charset.c:1163-1166): record NAME in
    /// the ISO designation table, overwriting any earlier entry.
    fn record_iso_designation(&mut self, name: SymId) {
        if let Some(key) = self.charsets.get(&name).and_then(iso_designation_key) {
            self.iso_charset_table.insert(key, name);
        }
    }

    /// Approximate the ISO designation table for a snapshot that does not
    /// carry it (older dumps).  Alias clones that `snapshot` materialized into
    /// `charsets` are skipped, and the physical charsets are ordered by id, so
    /// for a shared designation the higher id wins.  Ids are not definition
    /// order (an explicit `:emacs-mule-id` can sit below an earlier
    /// auto-assigned id), so this can differ from GNU's last definition; live
    /// registration and snapshots that carry the table keep the exact write
    /// order.  `priority_identities` is not used: `set-charset-priority`
    /// reorders it, which would flip winners.
    fn rebuild_iso_charset_table(&mut self) {
        let mut order: Vec<(i64, SymId)> = self
            .charsets
            .iter()
            // A clone is a copy of its alias target: same id and same
            // designation. A physical charset whose name was later reused as
            // an alias differs from the new target in at least one of them
            // (ids can coincide through `:emacs-mule-id`), and GNU keeps its
            // designation (the table holds ids, `define-charset-alias` only
            // rebinds the name).
            .filter(|(name, info)| {
                let target = self.resolve_name(**name);
                target == **name
                    || self.charsets.get(&target).is_none_or(|target_info| {
                        target_info.id != info.id
                            || iso_designation_key(target_info) != iso_designation_key(info)
                    })
            })
            .map(|(name, info)| (info.id, *name))
            .collect();
        order.sort_by_key(|(id, _)| *id);
        self.iso_charset_table.clear();
        for (_, name) in order {
            self.record_iso_designation(name);
        }
    }

    /// GNU `Fdeclare_equiv_charset` (charset.c:1428-1440): point the KEY
    /// designation at CHARSET.  GNU stores the id from `CHECK_CHARSET_GET_ID`,
    /// so an alias stands for its target and `iso-charset` answers the
    /// target's own name.
    fn declare_iso_designation(&mut self, key: IsoDesignationKey, charset: SymId) {
        let name = self.resolve_name(charset);
        self.iso_charset_table.insert(key, name);
    }

    /// Register ALIAS as another name for TARGET.
    ///
    /// GNU `Fdefine_charset_alias` stores TARGET's current attribute vector
    /// (`charset.c:1296-1297`). Later `set-charset-plist` on that vector is
    /// visible through every name that still holds it. Rebinding or redefining
    /// TARGET replaces only TARGET's hash slot.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn define_alias(&mut self, alias: SymId, target: SymId) {
        self.note_sym_id(alias);
        self.note_sym_id(target);
        let Some(binding) = self.bindings.get(&target).copied() else {
            return;
        };
        if self.charsets.contains_key(&binding.identity) {
            self.remember_alias(alias, binding);
        }
    }

    /// Pairs a dump should store for this slot. A cached Lisp object wins:
    /// `setcar` on the `charset-plist` return value is visible, and the
    /// stored pairs may still be the ones from before that mutation.
    fn plist_pairs_for_snapshot(&self, index: u32) -> Vec<(SymId, Value)> {
        let Some(slot) = self.plists.get(index as usize) else {
            return Vec::new();
        };
        if let Some(lisp) = slot.lisp
            && list_to_vec(&lisp).is_some()
        {
            return parse_plist(&lisp, SymbolMode::Bare);
        }
        slot.plist.clone().into_vec()
    }

    fn slot_for_snapshot(&self, index: u32) -> Option<Vec<(SymId, Value)>> {
        let slot = self.plists.get(index as usize)?;
        if matches!(slot.plist, CharsetPlist::Unmaterialized) && slot.lisp.is_none() {
            return None;
        }
        Some(self.plist_pairs_for_snapshot(index))
    }

    fn snapshot(&self) -> CharsetRegistrySnapshot {
        // Physical slots survive even when their public names become aliases.
        // Other entries are materialized mirrors, not physical definitions:
        // rebuild them from current captured bindings on every snapshot. A
        // previous restore or raw fixture may leave a stale mirror in the map
        // after an alias is rebound; exporting it would pair an obsolete ID
        // with the authoritative new binding.
        let alias_clones = self.bindings.iter().filter_map(|(&alias, binding)| {
            if self
                .charsets
                .get(&alias)
                .is_some_and(|info| self.physical_identity(info.id) == Some(alias))
            {
                return None;
            }
            self.plists.get(binding.plist as usize)?;
            self.charsets.get(&binding.identity).map(|info| {
                let mut clone = info.clone();
                clone.name = alias;
                // The captured vector, not the identity's vector after a
                // redefinition of that name. Pairs come from the live Lisp
                // object when `charset-plist` has already built one.
                clone.plist = CharsetPlist::Set(self.plist_pairs_for_snapshot(binding.plist));
                clone
            })
        });
        let mut charsets = self
            .charsets
            .values()
            .filter(|info| self.physical_identity(info.id) == Some(info.name))
            .cloned()
            .chain(alias_clones)
            .map(|info| CharsetInfoSnapshot {
                id: info.id,
                name: info.name,
                dimension: info.dimension,
                code_space: info.code_space,
                min_code: info.min_code,
                max_code: info.max_code,
                iso_final_char: info.iso_final_char,
                iso_revision: info.iso_revision,
                emacs_mule_id: info.emacs_mule_id,
                ascii_compatible_p: info.ascii_compatible_p,
                supplementary_p: info.supplementary_p,
                unified_p: info.unified_p,
                invalid_code: info.invalid_code,
                unify_map: info.unify_map,
                method: match info.method {
                    CharsetMethod::Offset(offset) => CharsetMethodSnapshot::Offset(offset),
                    CharsetMethod::Map(ref map_name) => {
                        CharsetMethodSnapshot::Map(map_name.clone())
                    }
                    CharsetMethod::Subset(ref subset) => {
                        CharsetMethodSnapshot::Subset(CharsetSubsetSpecSnapshot {
                            parent: subset.parent,
                            parent_min_code: subset.parent_min_code,
                            parent_max_code: subset.parent_max_code,
                            offset: subset.offset,
                        })
                    }
                    CharsetMethod::Superset(ref members) => {
                        CharsetMethodSnapshot::Superset(members.clone())
                    }
                },
                plist: self
                    .bindings
                    .get(&info.name)
                    .filter(|binding| binding.identity == info.name)
                    .map(|binding| self.plist_pairs_for_snapshot(binding.plist))
                    .unwrap_or_else(|| info.plist.clone().into_vec()),
            })
            .collect::<Vec<_>>();
        charsets.sort_by(|left, right| resolve_sym(left.name).cmp(resolve_sym(right.name)));
        let mut aliases: Vec<_> = self
            .bindings
            .iter()
            .filter_map(|(&name, binding)| {
                (binding.identity != name).then_some((name, binding.identity))
            })
            .collect();
        aliases.sort_by(|left, right| resolve_sym(left.0).cmp(resolve_sym(right.0)));

        let mut iso_designations: Vec<_> = self
            .iso_charset_table
            .iter()
            .map(|(&key, &name)| (key, name))
            .collect();
        iso_designations.sort_by_key(|(key, _)| *key);

        let mut published_names: Vec<_> = self
            .published_names
            .iter()
            .map(|(&identity, &published)| (identity, published))
            .collect();
        published_names.sort_by(|left, right| resolve_sym(left.0).cmp(resolve_sym(right.0)));
        let mut binding_slots: Vec<_> = self
            .bindings
            .iter()
            .map(|(&name, binding)| (name, binding.identity, binding.plist))
            .collect();
        binding_slots.sort_by(|left, right| resolve_sym(left.0).cmp(resolve_sym(right.0)));
        let plist_slots: Vec<_> = (0..self.plists.len())
            .map(|index| self.slot_for_snapshot(index as u32))
            .collect();
        let plist_lisp = (0..self.plists.len())
            .map(|index| self.plists.get(index).and_then(|slot| slot.lisp))
            .collect();
        let iso2022_members = self.iso2022_order.clone();
        let mut iso2022_coding_epochs: Vec<_> = self
            .coding_iso2022_epochs
            .iter()
            .map(|(&name, &epoch)| (name, epoch))
            .collect();
        iso2022_coding_epochs.sort_by(|left, right| resolve_sym(left.0).cmp(resolve_sym(right.0)));
        let mut iso2022_coding_members: Vec<_> = self
            .coding_iso2022_members
            .iter()
            .map(|(&name, members)| (name, members.clone()))
            .collect();
        iso2022_coding_members.sort_by(|left, right| resolve_sym(left.0).cmp(resolve_sym(right.0)));

        CharsetRegistrySnapshot {
            charsets,
            priority: self.priority.clone(),
            emacs_mule_order: self.emacs_mule_order.clone(),
            emacs_mule_tables: (self.emacs_mule_charsets, self.emacs_mule_bytes),
            priority_identities: Some(self.priority_identities.clone()),
            aliases: Some(aliases),
            iso_designations: Some(iso_designations),
            published_names: Some(published_names),
            binding_slots: Some(binding_slots),
            plist_slots: Some(plist_slots),
            plist_lisp: Some(plist_lisp),
            iso2022_members: Some(iso2022_members),
            iso2022_epoch: self.iso2022_epoch,
            iso2022_coding_epochs,
            iso2022_coding_members,
            next_id: self.next_id,
            non_preferred_head: self.non_preferred_head,
        }
    }

    fn restore(snapshot: CharsetRegistrySnapshot) -> Self {
        let mut charsets = rustc_hash::FxHashMap::with_capacity_and_hasher(
            snapshot.charsets.len(),
            Default::default(),
        );
        for info in snapshot.charsets {
            let name = info.name;
            charsets.insert(
                name,
                CharsetInfo {
                    id: info.id,
                    name,
                    dimension: info.dimension,
                    code_space: info.code_space,
                    min_code: info.min_code,
                    max_code: info.max_code,
                    iso_final_char: info.iso_final_char,
                    iso_revision: info.iso_revision,
                    emacs_mule_id: info.emacs_mule_id,
                    ascii_compatible_p: info.ascii_compatible_p,
                    supplementary_p: info.supplementary_p,
                    unified_p: info.unified_p,
                    invalid_code: info.invalid_code,
                    unify_map: info.unify_map,
                    method: match info.method {
                        CharsetMethodSnapshot::Offset(offset) => CharsetMethod::Offset(offset),
                        CharsetMethodSnapshot::Map(map_name) => CharsetMethod::Map(map_name),
                        CharsetMethodSnapshot::Subset(subset) => {
                            CharsetMethod::Subset(CharsetSubsetSpec {
                                parent: subset.parent,
                                parent_min_code: subset.parent_min_code,
                                parent_max_code: subset.parent_max_code,
                                offset: subset.offset,
                            })
                        }
                        CharsetMethodSnapshot::Superset(members) => {
                            CharsetMethod::Superset(members)
                        }
                    },
                    plist: CharsetPlist::Set(info.plist),
                },
            );
        }

        // Aliases were materialized into `charsets` at snapshot time, each as
        // a clone of its target whose `name` is the ALIAS. That keeps the
        // alias usable, but it loses which name is canonical -- and GNU
        // publishes the canonical one (`CHARSET_NAME`, src/coding.c:7257), so
        // a decoded string would say `koi8' where GNU says `koi8-r'.
        //
        // The clone carries its target's plist, whose `:name` IS the
        // canonical name, so the mapping can be rebuilt here: ONCE per load,
        // off data the snapshot already holds, rather than per decoded
        // character. Every `resolve_name` caller is correct again afterwards.
        let name_key = neovm_value::intern::intern(":name");
        let published_names = snapshot.published_names.unwrap_or_default();
        let plist_lisp = snapshot.plist_lisp.unwrap_or_default();
        let (plists, bindings, aliases) = if let (Some(slots), Some(records)) =
            (snapshot.plist_slots, snapshot.binding_slots)
        {
            // Version 5 stores the slot id on each binding. Equal plist
            // contents must not join two vectors, and a captured vector stays
            // shared after the target is redefined with different pairs.
            // Version 6 also stores the cached Lisp object, so an atom plist
            // survives and names that share the slot stay `eq`.
            let plists = slots
                .into_iter()
                .enumerate()
                .map(|(index, slot)| PlistSlot {
                    plist: match slot {
                        Some(pairs) => CharsetPlist::Set(pairs),
                        None => CharsetPlist::Unmaterialized,
                    },
                    lisp: plist_lisp.get(index).copied().flatten(),
                })
                .collect();
            let mut bindings = rustc_hash::FxHashMap::default();
            let mut aliases = rustc_hash::FxHashMap::default();
            for (name, identity, plist) in records {
                if identity != name {
                    aliases.insert(name, identity);
                }
                bindings.insert(name, CharsetBinding { identity, plist });
            }
            (plists, bindings, aliases)
        } else {
            let aliases: rustc_hash::FxHashMap<SymId, SymId> = match snapshot.aliases {
                Some(aliases) => aliases.into_iter().collect(),
                None => charsets
                    .values()
                    .filter_map(|info| {
                        let canonical = info
                            .plist
                            .as_slice()
                            .iter()
                            .find(|(key, _)| *key == name_key)
                            .and_then(|(_, value)| value.as_bare_symbol_id())?;
                        (canonical != info.name).then_some((info.name, canonical))
                    })
                    .collect(),
            };
            // Sections before version 5 stored alias pairs without slot ids.
            // Each dumped charset starts as its own attribute vector. Alias
            // pairs are applied onto those original slots, not onto a slot a
            // previous pair already retargeted. The live Lisp object is not in
            // that snapshot, so `eq` is rebuilt on the next `charset-plist`
            // read; the pairs survive.
            let mut plists = Vec::with_capacity(charsets.len());
            let mut bindings: rustc_hash::FxHashMap<SymId, CharsetBinding> =
                rustc_hash::FxHashMap::default();
            for (&name, info) in &charsets {
                let plist = u32::try_from(plists.len()).unwrap_or(u32::MAX);
                plists.push(PlistSlot {
                    plist: info.plist.clone(),
                    lisp: None,
                });
                bindings.insert(
                    name,
                    CharsetBinding {
                        identity: name,
                        plist,
                    },
                );
            }
            let initial = bindings.clone();
            for (&alias, &identity) in &aliases {
                let Some(target_initial) = initial.get(&identity).copied() else {
                    continue;
                };
                let Some(alias_binding) = initial.get(&alias).copied() else {
                    bindings.insert(alias, target_initial);
                    continue;
                };
                let share_target = match (charsets.get(&alias), charsets.get(&identity)) {
                    (Some(alias_info), Some(target_info)) => {
                        let same_slot = alias_info.id == target_info.id
                            && iso_designation_key(alias_info) == iso_designation_key(target_info);
                        !same_slot
                            || plists[alias_binding.plist as usize].plist.as_slice()
                                == plists[target_initial.plist as usize].plist.as_slice()
                    }
                    _ => true,
                };
                if share_target {
                    bindings.insert(alias, target_initial);
                } else {
                    bindings.insert(
                        alias,
                        CharsetBinding {
                            identity,
                            plist: alias_binding.plist,
                        },
                    );
                }
            }
            (plists, bindings, aliases)
        };

        let legacy_identities = snapshot.priority_identities.is_none();
        let iso_designations = snapshot.iso_designations;
        let (iso2022_members, iso2022_order) = match snapshot.iso2022_members {
            Some(names) => {
                let set = names.iter().copied().collect();
                (set, names)
            }
            None => {
                let set: rustc_hash::FxHashSet<SymId> = charsets
                    .iter()
                    .filter(|(_, info)| info.iso_final_char.is_some())
                    .map(|(name, _)| *name)
                    .collect();
                let order: Vec<SymId> = snapshot
                    .priority_identities
                    .as_deref()
                    .unwrap_or(&snapshot.priority)
                    .iter()
                    .copied()
                    .filter(|id| set.contains(id))
                    .collect();
                (set, order)
            }
        };
        let mut registry = Self {
            charsets,
            physical_ids: Vec::new(),
            bindings,
            plists,
            aliases,
            priority: snapshot.priority,
            priority_identities: snapshot.priority_identities.unwrap_or_default(),
            emacs_mule_order: snapshot.emacs_mule_order,
            emacs_mule_charsets: snapshot.emacs_mule_tables.0,
            emacs_mule_bytes: snapshot.emacs_mule_tables.1,
            non_preferred_head: snapshot.non_preferred_head,
            preferred_identities: Vec::new(),
            iso_charset_table: rustc_hash::FxHashMap::default(),
            published_names: published_names.into_iter().collect(),
            iso2022_members,
            iso2022_order,
            iso2022_epoch: snapshot.iso2022_epoch,
            coding_iso2022_epochs: snapshot.iso2022_coding_epochs.into_iter().collect(),
            coding_iso2022_members: snapshot.iso2022_coding_members.into_iter().collect(),
            next_id: snapshot.next_id,
            has_non_canonical_syms: false,
        };
        match iso_designations {
            Some(winners) => registry.iso_charset_table = winners.into_iter().collect(),
            None => registry.rebuild_iso_charset_table(),
        }
        registry.recompute_has_non_canonical_syms();
        registry.capture_preferred_identities();
        if legacy_identities {
            // Old snapshots stored public names, including materialized
            // aliases. Resolve those once into physical definition identities;
            // modern snapshots already carry exact immutable membership.
            let mut seen = HashSet::new();
            registry.priority_identities = registry
                .priority
                .iter()
                .copied()
                .map(|name| registry.resolve_name(name))
                .filter(|identity| {
                    registry.charsets.contains_key(identity) && seen.insert(*identity)
                })
                .collect();
            seen.clear();
            registry.emacs_mule_order = registry
                .emacs_mule_order
                .iter()
                .copied()
                .map(|name| registry.resolve_name(name))
                .filter(|identity| {
                    registry.charsets.contains_key(identity) && seen.insert(*identity)
                })
                .collect();
            seen.clear();
            registry.iso2022_order = registry
                .iso2022_order
                .iter()
                .copied()
                .map(|name| registry.resolve_name(name))
                .filter(|identity| {
                    registry.charsets.contains_key(identity) && seen.insert(*identity)
                })
                .collect();
            registry.iso2022_members = registry.iso2022_order.iter().copied().collect();
        }
        registry.rebuild_physical_ids();
        registry
    }

    /// Replace the plist for a charset.
    ///
    /// A Lisp `set-charset-plist` always stores `Set`, so the value it wrote
    /// (`nil` included) is authoritative on every later `charset-plist` read.
    /// The write mutates the name's attribute vector. Names that still share
    /// that vector observe it; a redefinition that installed a new vector does
    /// not.
    pub fn set_plist(&mut self, name: SymId, plist: Vec<(SymId, Value)>) {
        self.set_plist_keeping(name, plist, None);
    }

    fn set_plist_keeping(&mut self, name: SymId, plist: Vec<(SymId, Value)>, lisp: Option<Value>) {
        self.note_sym_id(name);
        self.note_plist_keys(&plist);
        let Some(binding) = self.bindings.get(&name).copied() else {
            return;
        };
        let lisp = lisp.unwrap_or_else(|| plist_pairs_to_value(&plist));
        let stored = CharsetPlist::Set(plist);
        if let Some(slot) = self.plists.get_mut(binding.plist as usize) {
            slot.plist = stored.clone();
            slot.lisp = Some(lisp);
        }
        if self
            .bindings
            .get(&binding.identity)
            .is_some_and(|primary| primary.plist == binding.plist)
            && let Some(info) = self.charsets.get_mut(&binding.identity)
        {
            info.plist = stored;
        }
    }

    fn superset_members(info: &CharsetInfo) -> Vec<(SymId, i64)> {
        match &info.method {
            CharsetMethod::Superset(members) => members.clone(),
            _ => Vec::new(),
        }
    }

    /// Decode a code-point in the given charset to an Emacs internal
    /// character code.  Returns `None` when the code-point is outside
    /// the charset's valid range or the charset method cannot handle it.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn decode_char(&self, name: SymId, code_point: i64) -> Option<i64> {
        self.decode_identity(self.resolve_name(name), code_point)
    }

    /// Decode through one `charset_table` slot.
    ///
    /// ISO-2022 stores that slot's name. A later alias of the public name
    /// must not change a designation that already captured the slot.
    fn decode_identity(&self, identity: SymId, code_point: i64) -> Option<i64> {
        let info = self.charsets.get(&identity)?;
        if info.ascii_compatible_p && (0..=0x7f).contains(&code_point) {
            return Some(code_point);
        }
        if code_point < info.min_code || code_point > info.max_code {
            return None;
        }
        if info.unified_p
            && let Some(unify_map) = charset_value_text(&info.unify_map)
            && let Some(decoded) = load_charset_map(&unify_map, info)
                .and_then(|map| map.code_to_char.get(&code_point).copied())
        {
            return Some(decoded);
        }
        match &info.method {
            CharsetMethod::Offset(offset) => {
                charset_code_point_to_index(info, code_point).map(|index| index + offset)
            }
            CharsetMethod::Map(map_name) => load_charset_map(map_name, info)
                .and_then(|map| map.code_to_char.get(&code_point).copied()),
            CharsetMethod::Subset(subset) => {
                let parent_code = code_point - subset.offset;
                if parent_code < subset.parent_min_code || parent_code > subset.parent_max_code {
                    None
                } else {
                    self.decode_char(subset.parent, parent_code)
                }
            }
            CharsetMethod::Superset(_) => {
                Self::superset_members(info)
                    .into_iter()
                    .find_map(|(parent_name, code_offset)| {
                        self.decode_char(parent_name, code_point - code_offset)
                    })
            }
        }
    }

    /// Encode an Emacs internal character code back to a code-point in
    /// the given charset.  Returns `None` when the character cannot be
    /// represented in the charset.
    pub fn encode_char(&self, name: SymId, ch: i64) -> Option<i64> {
        let info = self.charsets.get(&self.resolve_name(name))?;
        self.encode_char_info(info, ch)
    }

    /// Encode through a stored physical charset identity, independent of a
    /// later alias replacing the public name's lookup entry.
    #[inline]
    fn encode_member_char(&self, identity: SymId, ch: i64) -> Option<i64> {
        self.encode_char_info(self.charsets.get(&identity)?, ch)
    }

    #[inline]
    fn encode_char_info(&self, info: &CharsetInfo, ch: i64) -> Option<i64> {
        if info.unified_p
            && let Some(unify_map) = charset_value_text(&info.unify_map)
            && let Some(encoded) = load_charset_map(&unify_map, info)
                .and_then(|map| map.char_to_code.get(&ch).copied())
        {
            return Some(encoded);
        }
        match &info.method {
            CharsetMethod::Offset(offset) => {
                if info.ascii_compatible_p && (0..=0x7f).contains(&ch) {
                    return Some(ch);
                }
                let code_point = charset_index_to_code_point(info, ch.checked_sub(*offset)?)?;
                if code_point >= info.min_code && code_point <= info.max_code {
                    Some(code_point)
                } else {
                    None
                }
            }
            CharsetMethod::Map(map_name) => {
                load_charset_map(map_name, info).and_then(|map| map.char_to_code.get(&ch).copied())
            }
            CharsetMethod::Subset(subset) => {
                let parent_code = self.encode_char(subset.parent, ch)?;
                if parent_code < subset.parent_min_code || parent_code > subset.parent_max_code {
                    None
                } else {
                    Some(parent_code + subset.offset)
                }
            }
            CharsetMethod::Superset(_) => {
                Self::superset_members(info)
                    .into_iter()
                    .find_map(|(parent_name, code_offset)| {
                        self.encode_char(parent_name, ch)
                            .map(|code| code + code_offset)
                    })
            }
        }
    }

    /// Decode the next character of `bytes` in the charset, reading one byte
    /// per charset dimension as a big-endian code point. Returns the decoded
    /// Emacs character code and the number of bytes consumed, or `None` when
    /// there are too few bytes or the code point is not assigned in the
    /// charset (the caller then falls back to an eight-bit raw byte).
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn decode_char_from_bytes(&self, name: SymId, bytes: &[u8]) -> Option<(i64, usize)> {
        let dimension = self
            .charsets
            .get(&self.resolve_name(name))
            .map(|info| info.dimension.clamp(1, 4) as usize)?;
        if bytes.len() < dimension {
            return None;
        }
        let code = bytes[..dimension]
            .iter()
            .fold(0i64, |acc, &byte| (acc << 8) | i64::from(byte));
        let ch = self.decode_char(name, code)?;
        Some((ch, dimension))
    }

    /// Encode `ch` in the charset and return the code point as its big-endian
    /// byte sequence (one byte per charset dimension) — the bytes a simple
    /// charset-based coding system emits for that character. Returns `None`
    /// when `ch` is not representable in the charset.
    pub(crate) fn encode_char_bytes(&self, name: SymId, ch: i64) -> Option<Vec<u8>> {
        let code = self.encode_char(name, ch)?;
        let dimension = self
            .charsets
            .get(&self.resolve_name(name))
            .map(|info| info.dimension.clamp(1, 4) as u32)?;
        let bytes = (0..dimension)
            .rev()
            .map(|i| ((code >> (8 * i)) & 0xFF) as u8)
            .collect();
        Some(bytes)
    }
}

// ---------------------------------------------------------------------------
// Singleton registry
// ---------------------------------------------------------------------------

use neovm_value::heap_registry::{HeapRegistryHandle, HeapRegistrySlot};

mod registry_detach;
#[doc(hidden)]
pub use registry_detach::detach_charset_registry;

thread_local! {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    static CHARSET_REGISTRY: HeapRegistrySlot<CharsetRegistry> =
        HeapRegistrySlot::new(CharsetRegistry::new());
}

/// Build the thread-local registry before a carrier park or a fresh-job TLS
/// fingerprint. In test builds the lazy initializer allocates the canonical
/// charset plists through the fallback heap; doing that first lets the caller
/// clear the tagged-heap slot before the reset steps or snapshot run.
#[doc(hidden)]
pub fn warm_carrier_charset_registry() {
    CHARSET_REGISTRY.with(|_| ());
}

/// Give fontset lookups this thread's current charset preference.  GNU
/// reorders fontset entries whenever `charset_ordered_list_tick` changes, so
/// this runs where the preferred charsets change (`set-charset-priority` and
/// dump restore), not when a context is created or activated: another context
/// must not replace the editor's language-environment order.  Defining a
/// charset never changes them, since they are captured when the priority is
/// set.
fn publish_charset_preference() {
    let preferred = CHARSET_REGISTRY.with(|slot| slot.borrow().preferred_identities.clone());
    // The fontset lives above this crate after the split (display); the hook is
    // installed at fontset reset and is a no-op until then.
    crate::emacs_core::substrate_hooks::publish_charset_preference(preferred);
}

/// Reset charset registry to default state (called from Context::new).
#[doc(hidden)]
pub fn reset_charset_registry() {
    // A Context activatable on a different heap needs its own mutable registry
    // bound to the current heap: callers may define charsets through the slot
    // before installing the Context's registry.
    CHARSET_REGISTRY.with(|slot| slot.reset(CharsetRegistry::new()));
    if let Ok(mut cache) = charset_map_cache().write() {
        cache.clear();
    }
}

/// Collect GC roots from charset runtime state.
///
/// GNU Emacs keeps charset Lisp attributes reachable from `Vcharset_hash_table`
/// and also marks `charset_table[i].attributes` in `mark_charset`.  Neomacs's
/// Rust-side charset registry stores the plist values directly, so those Lisp
/// values must be surfaced explicitly as GC roots.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn collect_charset_gc_roots(roots: &mut Vec<Value>, heap_identity: usize) {
    let handle = current_charset_registry_handle();
    if handle.heap_identity() == heap_identity {
        collect_charset_registry_gc_roots(&handle, roots);
    }
}

#[doc(hidden)]
pub type CharsetRegistryHandle = HeapRegistryHandle<CharsetRegistry>;

#[doc(hidden)]
pub fn current_charset_registry_handle() -> CharsetRegistryHandle {
    CHARSET_REGISTRY.with(HeapRegistrySlot::current)
}

#[doc(hidden)]
pub fn install_charset_registry_handle(handle: &CharsetRegistryHandle) {
    CHARSET_REGISTRY.with(|slot| slot.install(handle));
}

/// Context-owned registries remain roots while another heap is active.
#[doc(hidden)]
pub fn collect_charset_registry_gc_roots(handle: &CharsetRegistryHandle, roots: &mut Vec<Value>) {
    let registry = handle.borrow_for_gc("charset_registry");
    let trace_non_canon = registry.has_non_canonical_syms;
    for (&name, info) in &registry.charsets {
        if trace_non_canon && !neovm_value::intern::is_canonical_id(name) {
            roots.push(Value::from_sym_id(name));
        }
        if !info.unify_map.is_nil() {
            roots.push(info.unify_map);
        }
        if trace_non_canon {
            for &(key, value) in info.plist.as_slice() {
                if !neovm_value::intern::is_canonical_id(key) {
                    roots.push(Value::from_sym_id(key));
                }
                roots.push(value);
            }
        } else {
            roots.extend(info.plist.as_slice().iter().map(|(_, value)| *value));
        }
    }
    // A redefinition detaches the alias's vector from `CharsetInfo`. Root a
    // slot only while some binding still holds it. An abandoned slot is
    // cleared in `release_plist_slot` and must not keep those values alive.
    let mut referenced = vec![false; registry.plists.len()];
    for (&name, binding) in &registry.bindings {
        if trace_non_canon && !neovm_value::intern::is_canonical_id(name) {
            roots.push(Value::from_sym_id(name));
        }
        if let Some(flag) = referenced.get_mut(binding.plist as usize) {
            *flag = true;
        }
    }
    if trace_non_canon {
        let mut push_non_canon = |sym: SymId| {
            if !neovm_value::intern::is_canonical_id(sym) {
                roots.push(Value::from_sym_id(sym));
            }
        };
        for (&alias, &target) in &registry.aliases {
            push_non_canon(alias);
            push_non_canon(target);
        }
        for &name in registry.iso_charset_table.values() {
            push_non_canon(name);
        }
        for (&name, &published) in &registry.published_names {
            push_non_canon(name);
            push_non_canon(published);
        }
        for &member in &registry.iso2022_members {
            push_non_canon(member);
        }
        for &coding in registry.coding_iso2022_epochs.keys() {
            push_non_canon(coding);
        }
        for (&coding, members) in &registry.coding_iso2022_members {
            push_non_canon(coding);
            for &member in members {
                push_non_canon(member);
            }
        }
    }
    for (index, slot) in registry.plists.iter().enumerate() {
        if !referenced[index] {
            continue;
        }
        if trace_non_canon {
            for &(key, value) in slot.plist.as_slice() {
                if !neovm_value::intern::is_canonical_id(key) {
                    roots.push(Value::from_sym_id(key));
                }
                roots.push(value);
            }
        } else {
            roots.extend(slot.plist.as_slice().iter().map(|(_, value)| *value));
        }
        if let Some(lisp) = slot.lisp {
            roots.push(lisp);
        }
    }
}

#[doc(hidden)]
pub fn snapshot_charset_registry() -> CharsetRegistrySnapshot {
    CHARSET_REGISTRY.with(|slot| slot.borrow().snapshot())
}

#[doc(hidden)]
pub fn restore_charset_registry(snapshot: CharsetRegistrySnapshot) {
    CHARSET_REGISTRY.with(|slot| *slot.borrow_mut() = CharsetRegistry::restore(snapshot));
    publish_charset_preference();
}

/// Set the plist for a charset (used by `set-charset-plist` builtin).
#[doc(hidden)]
pub fn set_charset_plist_registry(name: SymId, plist: Vec<(SymId, Value)>) {
    CHARSET_REGISTRY.with(|slot| slot.borrow_mut().set_plist(name, plist));
}

/// Store `lisp` as the object `charset-plist` returns for this vector.
///
/// GNU `Fset_charset_plist` (charset.c:1313-1322) keeps the argument object,
/// so two names that share the vector are `eq` to it and to each other.
#[doc(hidden)]
pub fn set_charset_plist_value(name: SymId, plist: Vec<(SymId, Value)>, lisp: Value) {
    CHARSET_REGISTRY.with(|slot| {
        slot.borrow_mut().set_plist_keeping(name, plist, Some(lisp));
    });
}

/// GNU `charset->ascii_compatible_p` for a charset name.
#[doc(hidden)]
pub fn charset_ascii_compatible(name: &str) -> bool {
    CHARSET_REGISTRY.with(|slot| slot.borrow().ascii_compatible(name))
}

#[doc(hidden)]
pub fn charset_target_ranges(name: &str) -> Option<Vec<(u32, u32)>> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let name = lookup_interned(name)?;
        let info = reg.charsets.get(&name)?;
        match info.method {
            CharsetMethod::Offset(offset) => {
                offset_charset_char_ranges(info, offset, info.min_code, info.max_code)
            }
            CharsetMethod::Map(ref map_name) => {
                let values = load_charset_map(map_name, info)?
                    .code_to_char
                    .values()
                    .filter_map(|ch| u32::try_from(*ch).ok())
                    .collect();
                coalesce_u32_ranges(values)
            }
            CharsetMethod::Subset(ref subset) => {
                let values = (subset.parent_min_code..=subset.parent_max_code)
                    .filter_map(|parent_code| reg.decode_char(subset.parent, parent_code))
                    .filter_map(|ch| u32::try_from(ch).ok())
                    .collect();
                coalesce_u32_ranges(values)
            }
            CharsetMethod::Superset(_) => {
                let mut values = Vec::new();
                for (parent_name, _) in CharsetRegistry::superset_members(info) {
                    let ranges = charset_target_ranges(resolve_sym(parent_name))?;
                    for (from, to) in ranges {
                        values.extend(from..=to);
                    }
                }
                coalesce_u32_ranges(values)
            }
        }
    })
}

fn offset_raw_range(
    info: &CharsetInfo,
    offset: i64,
    from_code: i64,
    to_code: i64,
) -> Option<(u32, u32)> {
    let from_idx = charset_code_point_to_index(info, from_code)?;
    let to_idx = charset_code_point_to_index(info, to_code)?;
    let from = u32::try_from(from_idx.checked_add(offset)?).ok()?;
    let to = u32::try_from(to_idx.checked_add(offset)?).ok()?;
    Some((from.min(to), from.max(to)))
}

fn offset_unified_ranges(info: &CharsetInfo, from_code: i64, to_code: i64) -> Vec<(u32, u32)> {
    if !info.unified_p {
        return Vec::new();
    }
    let Some(unify_map) = charset_value_text(&info.unify_map) else {
        return Vec::new();
    };
    let Some(map) = load_charset_map(&unify_map, info) else {
        return Vec::new();
    };

    let partial = from_code > info.min_code || to_code < info.max_code;
    let values = if partial {
        map.char_to_code
            .iter()
            .filter_map(|(ch, code)| {
                if *code >= from_code && *code <= to_code {
                    u32::try_from(*ch).ok()
                } else {
                    None
                }
            })
            .collect()
    } else {
        map.char_to_code
            .keys()
            .filter_map(|ch| u32::try_from(*ch).ok())
            .collect()
    };
    coalesce_u32_ranges(values).unwrap_or_default()
}

fn offset_charset_char_ranges(
    info: &CharsetInfo,
    offset: i64,
    from_code: i64,
    to_code: i64,
) -> Option<Vec<(u32, u32)>> {
    let mut ranges = offset_unified_ranges(info, from_code, to_code);
    if let Some(raw) = offset_raw_range(info, offset, from_code, to_code) {
        ranges.push(raw);
    }
    if ranges.is_empty() {
        None
    } else {
        Some(ranges)
    }
}

#[doc(hidden)]
pub fn map_charset_char_ranges(
    name: &str,
    from_code: Option<i64>,
    to_code: Option<i64>,
) -> Option<Vec<(u32, u32)>> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let name = lookup_interned(name)?;
        let info = reg.charsets.get(&name)?;
        let from = from_code
            .map(|code| code.max(info.min_code))
            .unwrap_or(info.min_code);
        let to = to_code
            .map(|code| code.min(info.max_code))
            .unwrap_or(info.max_code);
        if from > to {
            return Some(Vec::new());
        }

        match &info.method {
            CharsetMethod::Offset(offset) => offset_charset_char_ranges(info, *offset, from, to),
            CharsetMethod::Map(map_name) => {
                let values = load_charset_map(map_name, info)?
                    .code_to_char
                    .iter()
                    .filter_map(|(code, ch)| {
                        if *code >= from && *code <= to {
                            u32::try_from(*ch).ok()
                        } else {
                            None
                        }
                    })
                    .collect();
                Some(coalesce_u32_ranges(values).unwrap_or_default())
            }
            _ => {
                let values: Vec<u32> = (from..=to)
                    .filter_map(|code| reg.decode_char(name, code))
                    .filter_map(|ch| u32::try_from(ch).ok())
                    .collect();
                Some(coalesce_u32_ranges(values).unwrap_or_default())
            }
        }
    })
}

#[doc(hidden)]
pub fn charset_exists(name: &str) -> bool {
    CHARSET_REGISTRY.with(|slot| slot.borrow().contains(name))
}

#[doc(hidden)]
pub fn charset_contains_char(name: &str, ch: u32) -> Option<bool> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let name = lookup_interned(name)?;
        reg.charsets.get(&name)?;
        Some(reg.encode_char(name, i64::from(ch)).is_some())
    })
}

/// Encode `ch` in the charset named by `charset` and return the code point's
/// big-endian bytes (one per dimension), or `None` if it is not encodable.
pub(crate) fn charset_encode_char_bytes(charset: SymId, ch: i64) -> Option<Vec<u8>> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().encode_char_bytes(charset, ch))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Decode the next character of `bytes` in `charset`, returning the Emacs
/// character code and how many bytes were consumed, or `None` when the leading
/// bytes are not an assigned code point of the charset.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn charset_decode_char_from_bytes(charset: SymId, bytes: &[u8]) -> Option<(i64, usize)> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().decode_char_from_bytes(charset, bytes))
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Encode `ch` in `charset` to its raw code point (not split into bytes), or
/// `None` if unrepresentable. Used by codecs that transform the code point
/// (e.g. Shift-JIS).
pub(crate) fn charset_encode_char(charset: SymId, ch: i64) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().encode_char(charset, ch))
}

/// Internal id of a charset symbol, if it is registered.
pub(crate) fn charset_id_of(name: SymId) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().id(name))
}

/// Numeric ID of a captured physical definition, without public alias lookup.
/// Mule's annotated work buffer stores this ID even if its name is rebound.
pub(crate) fn charset_physical_id(identity: SymId) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().charsets.get(&identity).map(|info| info.id))
}

/// Charset symbol whose internal id is `id`, if one is registered.
pub(crate) fn charset_sym_by_id(id: i64) -> Option<SymId> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().physical_identity(id))
}

/// Physical charset key stored on `name`'s binding.
///
/// GNU `CHECK_CHARSET_GET_CHARSET` reads that name's attribute vector
/// (`coding.c:11048`). Two charsets may share an `:emacs-mule-id`, so the
/// key is the binding, not a search by id.
pub(crate) fn charset_defined_identity(name: SymId) -> Option<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let identity = reg.resolve_name(name);
        reg.charsets.contains_key(&identity).then_some(identity)
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Decode a raw code point in `charset` to an Emacs character code, or `None`.
pub(crate) fn charset_decode_char(charset: SymId, code: i64) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().decode_char(charset, code))
}

/// Decode `code` in the physical charset `charset` names, without following
/// a later `define-charset-alias` of that name.
pub(crate) fn charset_decode_char_physical(charset: SymId, code: i64) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().decode_identity(charset, code))
}

/// Encode `ch` in the physical charset `charset` names.
pub(crate) fn charset_encode_char_physical(charset: SymId, ch: i64) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().encode_member_char(charset, ch))
}

/// Whether `charset` is ASCII-compatible (`CHARSET_ASCII_COMPATIBLE_P`). Used
/// by the coding-system plist to compute `:ascii-compatible-p` like GNU.
pub(crate) fn charset_is_ascii_compatible(charset: SymId) -> bool {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        reg.charsets
            .get(&reg.resolve_name(charset))
            .is_some_and(|info| info.ascii_compatible_p)
    })
}

/// Which bytes can BEGIN a character of a charset, and how many bytes that
/// character has.
///
/// This is the data GNU builds `coding_attr_charset_valids` out of.  When a
/// `charset`-type coding system is defined, GNU walks each charset in
/// `:charset-list` and marks every byte from `code_space[(dim - 1) * 4]`
/// through `code_space[(dim - 1) * 4 + 1]` as one that charset can start
/// (src/coding.c:11122-11165); `decode_coding_charset` then consults the
/// resulting 256-entry vector BEFORE it reads a second byte (:5526-5528).
/// This port's `code_space` is GNU's table without the size and multiplier
/// columns, so the same range is at `[(dim - 1) * 2]` and `[+ 1]`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CharsetLeadingByte {
    /// `CHARSET_DIMENSION`: how many bytes one character occupies.
    pub dimension: usize,
    first: u8,
    last: u8,
}

impl CharsetLeadingByte {
    /// GNU's `AREF (valids, c)` naming this charset.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn accepts(self, byte: u8) -> bool {
        (self.first..=self.last).contains(&byte)
    }
}

/// [`CharsetLeadingByte`] for `charset`, or `None` when the charset is not
/// registered or its leading byte range is not a byte range (which is the same
/// thing GNU's vector says by leaving every element nil for it: no byte can
/// start it, so it decodes nothing).
pub(crate) fn charset_leading_byte(charset: SymId) -> Option<CharsetLeadingByte> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&reg.resolve_name(charset))?;
        let dimension = charset_dimension(info);
        let first = u8::try_from(charset_byte_min(info, dimension - 1)).ok()?;
        let last = u8::try_from(charset_byte_max(info, dimension - 1)).ok()?;
        (first <= last).then_some(CharsetLeadingByte {
            dimension,
            first,
            last,
        })
    })
}

/// Byte ranges of a registered charset, in external (most significant first)
/// order. Detection validates this code space, independently of Unicode maps.
pub(crate) struct CharsetCodeSpace {
    bytes: Vec<std::ops::RangeInclusive<u8>>,
}

impl CharsetCodeSpace {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dimension(&self) -> usize {
        self.bytes.len()
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn accepts(&self, index: usize, byte: i32) -> bool {
        u8::try_from(byte)
            .ok()
            .is_some_and(|byte| self.bytes[index].contains(&byte))
    }
}

/// Snapshot the structural byte ranges without loading the character map.
pub(crate) fn charset_code_space(charset: SymId) -> Option<CharsetCodeSpace> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&reg.resolve_name(charset))?;
        let bytes = (0..charset_dimension(info))
            .rev()
            .map(|index| {
                let first = u8::try_from(charset_byte_min(info, index)).ok()?;
                let last = u8::try_from(charset_byte_max(info, index)).ok()?;
                (first <= last).then_some(first..=last)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(CharsetCodeSpace { bytes })
    })
}

/// A charset resolved ONCE, so decoding a string does not re-resolve it for
/// every character.
///
/// GNU holds a `struct charset *` for the duration of a decode and indexes its
/// decoder vector directly (`CODING_DECODE_CHAR`, src/charset.h:436-440). We
/// went back through the thread-local registry per character: two
/// `resolve_name` + map probes in `decode_char_from_bytes`, then the map memo
/// check inside `decode_char`.
///
/// The fast body is deliberately narrow. It covers ONLY a `Map` charset with
/// no unify map, which is the shape the 8-bit and 2-byte legacy codecs use,
/// and it reproduces `CharsetRegistry::decode_char`'s order exactly for that
/// shape: the ASCII short-circuit, then the code range, then the map. Every
/// other shape -- `Offset`, `Subset`, `Superset`, and ANY unified charset,
/// where a unify hit must win over the method -- keeps going through the
/// registry, so there is one implementation of those rules and not two.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct CharsetDecoder {
    /// Resolved name, used by the fallback body.
    name: SymId,
    dimension: usize,
    fast: Option<FastCharsetDecode>,
}

struct FastCharsetDecode {
    ascii_compatible_p: bool,
    min_code: i64,
    max_code: i64,
    map: Arc<CharsetMapData>,
}

impl CharsetDecoder {
    /// How many bytes one character of this charset occupies.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dimension(&self) -> usize {
        self.dimension
    }

    /// Decode the code point at the front of `bytes`, answering the character
    /// and how many bytes it consumed -- the same contract as
    /// [`charset_decode_char_from_bytes`], which this replaces at call sites
    /// that can resolve once.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn decode_from_bytes(&self, bytes: &[u8]) -> Option<(i64, usize)> {
        if bytes.len() < self.dimension {
            return None;
        }
        let code = bytes[..self.dimension]
            .iter()
            .fold(0i64, |acc, &byte| (acc << 8) | i64::from(byte));
        let ch = match &self.fast {
            Some(fast) => {
                if fast.ascii_compatible_p && (0..=0x7f).contains(&code) {
                    code
                } else if code < fast.min_code || code > fast.max_code {
                    return None;
                } else {
                    fast.map.code_to_char.get(&code).copied()?
                }
            }
            None => charset_decode_char(self.name, code)?,
        };
        Some((ch, self.dimension))
    }
}

/// Resolve `charset` for decoding, or `None` on exactly the condition
/// [`charset_leading_byte`] declines: the charset is not registered. Callers
/// must treat `None` the same way, or a charset silently drops out of a
/// coding system's candidate list and a different one claims its bytes.
/// Every registered charset name, for the decoder equivalence sweep.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn registered_charset_names() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().charsets.keys().copied().collect())
}

/// `(min_code, max_code, dimension)` for the sweep's range.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn charset_code_bounds(charset: SymId) -> Option<(i64, i64, usize)> {
    CHARSET_REGISTRY.with(|slot| {
        let registry = slot.borrow();
        let info = registry.charsets.get(&registry.resolve_name(charset))?;
        Some((
            info.min_code,
            info.max_code,
            info.dimension.clamp(1, 4) as usize,
        ))
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn charset_decoder(charset: SymId) -> Option<CharsetDecoder> {
    CHARSET_REGISTRY.with(|slot| {
        let registry = slot.borrow();
        let name = registry.resolve_name(charset);
        let info = registry.charsets.get(&name)?;
        let fast = match &info.method {
            CharsetMethod::Map(map_name) if !info.unified_p => load_charset_map(map_name, info)
                .map(|map| FastCharsetDecode {
                    ascii_compatible_p: info.ascii_compatible_p,
                    min_code: info.min_code,
                    max_code: info.max_code,
                    map,
                }),
            _ => None,
        };
        Some(CharsetDecoder {
            name,
            dimension: info.dimension.clamp(1, 4) as usize,
            fast,
        })
    })
}

/// The charset's CANONICAL name -- what GNU publishes as the `charset` text
/// property of a decoded run (`CHARSET_NAME`, src/coding.c:7257).
///
/// A coding system's `:charset-list` may name an ALIAS (`koi8` for `koi8-r`,
/// `ibm866` for `cp866`, `cp850` for `ibm850`, `pt154` for `ptcp154`), and the
/// decoder is handed whatever the list said. Publishing that verbatim made a
/// decoded string disagree with GNU for the eight coding systems reachable
/// through those four aliases. Those aliases are either absent from
/// `charsets` or a snapshot clone of the target (same id and same ISO
/// designation), so they publish the captured identity.
///
/// A physical table slot whose public name was later aliased is different:
/// `latin-iso8859-1` still occupies id 5 after `(define-charset-alias
/// 'latin-iso8859-1 'ascii)`. GNU's `CHARSET_NAME` is that slot, not the new
/// hash target. A clone is only "same id AND same ISO designation"; a
/// different id or a different final stays on its own name.
///
/// Falls back to the resolved identity when the charset is unregistered, so an
/// unknown symbol publishes as itself rather than disappearing.
#[doc(hidden)]
pub fn charset_canonical_name(charset: SymId) -> SymId {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let identity = reg.resolve_name(charset);
        if let (Some(own), Some(target)) = (reg.charsets.get(&charset), reg.charsets.get(&identity))
        {
            let clone =
                own.id == target.id && iso_designation_key(own) == iso_designation_key(target);
            if !clone {
                return reg.published_name(own.name);
            }
        }
        reg.charsets
            .get(&identity)
            .map(|info| reg.published_name(info.name))
            .unwrap_or(identity)
    })
}

/// Resolve a Lisp `charset` text-property symbol (including charset aliases) to
/// its registered physical charset identity, or `None` if it does not name a
/// charset. Mirrors GNU `CHARSETP(val)` + `CHARSET_SYMBOL_ID(val)` in
/// `handle_charset_annotation` (`src/coding.c:7592-7596`).
pub(crate) fn resolve_charset_identity(charset: SymId) -> Option<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let identity = reg.resolve_name(charset);
        reg.charsets.contains_key(&identity).then_some(identity)
    })
}

/// The dimension of `charset` (1 or 2), or `None` if unknown. Used by the
/// ISO-2022 category computation.
pub(crate) fn charset_dimension_by_sym(charset: SymId) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        reg.charsets
            .get(&reg.resolve_name(charset))
            .map(|info| info.dimension)
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// Highest-priority charset that has an emacs-mule id and can encode `ch`,
/// returned as (emacs-mule-id, dimension, code point). The emacs-mule codec
/// selects charsets through the same priority order GNU uses.
pub(crate) fn emacs_mule_encode_char(ch: i64) -> Option<(i64, i64, i64)> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        // GNU selects from `Vemacs_mule_charset_list` in charset-priority order.
        // The emacs-mule ids are assigned to roughly follow that priority
        // (latin < CJK < CNS), so iterate every emacs-mule charset by ascending
        // id and take the first that can represent the character.
        let jisx0208_1978 = lookup_interned("japanese-jisx0208-1978");
        let mut candidates: Vec<(i64, SymId, i64)> = reg
            .charsets
            .iter()
            // GNU's charset priority ranks the deprecated 1978 JIS after gb2312
            // and the 1990 JIS, but its emacs-mule id (144) sorts ahead of
            // gb2312's (145). Its repertoire is covered by those, so drop it
            // from the candidates to keep the priority order GNU uses.
            .filter(|(name, _)| Some(**name) != jisx0208_1978)
            .filter_map(|(name, info)| info.emacs_mule_id.map(|id| (id, *name, info.dimension)))
            .collect();
        candidates.sort_by_key(|(id, _, _)| *id);
        for (id, name, dimension) in candidates {
            if let Some(code) = reg.encode_char(name, ch) {
                return Some((id, dimension, code));
            }
        }
        None
    })
}

/// All charsets that can be designated in ISO-2022 (they have an iso-final
/// char), in ascending charset-id order, excluding the deprecated
/// japanese-jisx0208-1978. Used as the candidate set for FULL_SUPPORT ISO-2022
/// coding systems (those whose `:charset-list` is the symbol `iso-2022`).
pub(crate) fn iso2022_full_charset_candidates() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let jisx0208_1978 = lookup_interned("japanese-jisx0208-1978");
        let mut out: Vec<(i64, SymId)> = reg
            .charsets
            .iter()
            .filter(|(name, info)| info.iso_final_char.is_some() && Some(**name) != jisx0208_1978)
            .map(|(name, info)| (info.id, *name))
            .collect();
        out.sort_by_key(|(id, name)| (*id, resolve_sym(*name)));
        out.into_iter().map(|(_, name)| name).collect()
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// ISO-2022 designation properties of a charset: `(iso-final-char, dimension,
/// chars_96)`. `chars_96` is GNU iso_chars_96: the first code-space range has width 96.
/// `[33 128]` is a 96-set even though it does not start at 0x20.
/// Returns `None` when the charset has no ISO-2022 final char.
pub(crate) fn charset_iso2022_designation(charset: SymId) -> Option<(i64, i64, bool)> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&reg.resolve_name(charset))?;
        let final_char = info.iso_final_char?;
        Some((
            final_char,
            info.dimension,
            code_space_is_96(&info.code_space),
        ))
    })
}

/// Designation of the table slot `charset` names. `None` when that slot has
/// no ISO final, which is what keeps it out of `Viso_2022_charset_list`
/// (charset.c:1163-1168) and fails `SAFE_CHARSET_P` (coding.c:2852).
pub(crate) fn charset_iso2022_designation_physical(charset: SymId) -> Option<(i64, i64, bool)> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&charset)?;
        let final_char = info.iso_final_char?;
        Some((
            final_char,
            info.dimension,
            code_space_is_96(&info.code_space),
        ))
    })
}

/// Dimension and 96-set width of the table slot `charset` names.
///
/// Unlike [`charset_iso2022_designation_physical`], this does not require a
/// current ISO final. GNU keeps the old `iso_charset_table` entry and the
/// `Viso_2022_charset_list` membership when a redefinition clears the final
/// (`charset.c:1163-1168`) and decodes with the new mapping.
pub(crate) fn charset_table_shape(charset: SymId) -> Option<(i64, bool)> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&charset)?;
        Some((info.dimension, code_space_is_96(&info.code_space)))
    })
}

/// True when this identity joined `Viso_2022_charset_list` on its first
/// definition. A charset that never had an ISO final, including one later
/// pointed at by `declare-equiv-charset` or redefined with a final, is not
/// a member (`charset.c:1167-1168`).
pub(crate) fn charset_iso2022_member(charset: SymId) -> bool {
    CHARSET_REGISTRY.with(|slot| slot.borrow().iso2022_members.contains(&charset))
}

/// Identities currently in `Viso_2022_charset_list` in GNU's live list order
/// (`charset.c:1167-1168`, `charset.c:2201-2219`, `coding.c:5909-5916`): new
/// ISO-2022 charsets append at definition time and `set-charset-priority`
/// reorders existing members into `Vcharset_ordered_list` order.
pub(crate) fn charset_iso2022_priority_members() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().iso2022_order.clone())
}

/// Identities currently in `Vemacs_mule_charset_list` in GNU's live list order
/// (`charset.c:1181-1189`, `charset.c:2201-2219`, `coding.c:5918-5921`): new
/// Mule charsets append at definition time and `set-charset-priority` reorders
/// existing members into `Vcharset_ordered_list` order.
pub(crate) fn charset_emacs_mule_priority_members() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| slot.borrow().emacs_mule_order.clone())
}

/// Identities currently in `Viso_2022_charset_list`, in a stable order.
///
/// Decode only tests membership. Encode re-sorts the intersection by charset
/// id, the same order as [`iso2022_full_charset_candidates`].
pub(crate) fn charset_iso2022_members() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let mut out: Vec<SymId> = reg.iso2022_members.iter().copied().collect();
        out.sort_by_key(|name| resolve_sym(*name));
        out
    })
}

/// Identities currently in `Vemacs_mule_charset_list` (those with an
/// `emacs-mule-id`), in deterministic ascending `emacs-mule-id` order.
pub(crate) fn charset_emacs_mule_members() -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let mut out: Vec<(i64, SymId)> = reg
            .charsets
            .iter()
            .filter_map(|(name, info)| info.emacs_mule_id.map(|id| (id, *name)))
            .collect();
        out.sort_by_key(|(id, name)| (*id, resolve_sym(*name)));
        out.into_iter().map(|(_, name)| name).collect()
    })
}

/// [`iso2022_full_charset_candidates`] limited to identities captured when a
/// full-support coding system was defined.
pub(crate) fn iso2022_encode_candidates_among(allowed: &[SymId]) -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let allowed: rustc_hash::FxHashSet<SymId> = allowed.iter().copied().collect();
        let jisx0208_1978 = lookup_interned("japanese-jisx0208-1978");
        let mut out: Vec<(i64, SymId)> = reg
            .charsets
            .iter()
            .filter(|(name, info)| {
                info.iso_final_char.is_some()
                    && Some(**name) != jisx0208_1978
                    && allowed.contains(*name)
            })
            .map(|(name, info)| (info.id, *name))
            .collect();
        out.sort_by_key(|(id, name)| (*id, resolve_sym(*name)));
        out.into_iter().map(|(_, name)| name).collect()
    })
}

/// ISO final stored on the physical definition, if any.
pub(crate) fn charset_iso_final_of(identity: SymId) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| {
        slot.borrow()
            .charsets
            .get(&identity)
            .and_then(|info| info.iso_final_char)
    })
}

/// Emacs-mule id stored on the physical definition, if any.
pub(crate) fn charset_emacs_mule_id_of(identity: SymId) -> Option<i64> {
    CHARSET_REGISTRY.with(|slot| {
        slot.borrow()
            .charsets
            .get(&identity)
            .and_then(|info| info.emacs_mule_id)
    })
}

/// Bind a full-support coding system to the members safe at define time and
/// to the current `set-charset-priority` epoch.
pub(crate) fn iso2022_note_full_support(name: SymId, members: &[SymId]) {
    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        let epoch = reg.iso2022_epoch;
        reg.note_sym_id(name);
        for &member in members {
            reg.note_sym_id(member);
        }
        reg.coding_iso2022_epochs.insert(name, epoch);
        reg.coding_iso2022_members.insert(name, members.to_vec());
    });
}

/// Drop the session bind. The loadup release hook calls this so a preloaded
/// full-support system stays on the live list.
pub(crate) fn iso2022_forget_full_support(name: SymId) {
    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        reg.coding_iso2022_epochs.remove(&name);
        reg.coding_iso2022_members.remove(&name);
    });
}

/// Members a full-support coding system should use now.
///
/// A matching epoch returns the bound copy. A `set-charset-priority` since
/// the bind copies the live `Viso` list and rebinds, so a later append stays
/// out (`coding.c:2868-2874`, `charset.c:2213-2222`). A missing bind (a dump
/// reload, whose epoch restarts at 0) keeps `stored` and binds the current
/// epoch.
pub(crate) fn iso2022_refresh_full_support(name: SymId, stored: &[SymId]) -> Vec<SymId> {
    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        let current = reg.iso2022_epoch;
        let bound = reg.coding_iso2022_epochs.get(&name).copied();
        match bound {
            Some(epoch) if epoch == current => reg
                .coding_iso2022_members
                .get(&name)
                .cloned()
                .unwrap_or_else(|| stored.to_vec()),
            Some(_) => {
                let mut live: Vec<SymId> = reg.iso2022_members.iter().copied().collect();
                live.sort_by_key(|member| resolve_sym(*member));
                reg.note_sym_id(name);
                for &member in &live {
                    reg.note_sym_id(member);
                }
                reg.coding_iso2022_epochs.insert(name, current);
                reg.coding_iso2022_members.insert(name, live.clone());
                live
            }
            None => {
                let kept = stored.to_vec();
                reg.note_sym_id(name);
                for &member in &kept {
                    reg.note_sym_id(member);
                }
                reg.coding_iso2022_epochs.insert(name, current);
                reg.coding_iso2022_members.insert(name, kept.clone());
                kept
            }
        }
    })
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
/// The charset (and its dimension) designated by an ISO-2022 designation --
/// final char, dimension and set size -- or `None`. Used when detecting and
/// decoding an ESC designation sequence. GNU reads `iso_charset_table` there
/// (coding.c:3000-3020 in `detect_coding_iso_2022`, coding.c:3193 in
/// `DECODE_DESIGNATION`), the table `iso-charset` reads: the last definition
/// of a designation wins, and `declare-equiv-charset` can redirect it to a
/// charset of another shape, whose own dimension is returned.
pub(crate) fn charset_by_iso_final(
    final_char: i64,
    dimension: i64,
    chars_96: bool,
) -> Option<(SymId, i64)> {
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let name = *reg
            .iso_charset_table
            .get(&(dimension, chars_96, final_char))?;
        // The table holds the physical definition, not a public name that a
        // later `define-charset-alias` may have rebound.
        let info = reg.charsets.get(&name)?;
        Some((name, info.dimension))
    })
}

/// GNU's last-written physical charset slot and its current dimension.
/// Public aliases do not retarget the physical definition stored here.
pub(crate) fn charset_by_emacs_mule_id(id: i64) -> Option<(SymId, i64)> {
    let index = usize::from(u8::try_from(id).ok()?);
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let identity = reg.emacs_mule_charsets[index]?;
        let info = reg.charsets.get(&identity)?;
        Some((identity, info.dimension))
    })
}

/// GNU's independently stored `emacs_mule_bytes[c]`, including defaults.
/// A redefinition can change the charset dimension without rewriting an old
/// slot, so deriving this width from the current metadata would be incorrect.
pub(crate) fn emacs_mule_leading_code_bytes(c: u8) -> u8 {
    CHARSET_REGISTRY.with(|slot| slot.borrow().emacs_mule_bytes[usize::from(c)])
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

fn expect_int_or_marker(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("integer-or-marker-p"), *value],
        )),
    }
}

fn optional_charset_lisp_pos_to_byte(
    buf: &neovm_edit::buffer::Buffer,
    pos: Option<&Value>,
) -> Result<Option<EmacsBytePos>, Flow> {
    let Some(pos) = pos.filter(|pos| !pos.is_nil()) else {
        return Ok(Some(buf.point_emacs_byte_pos()));
    };
    let pos = LispCharPos1::new(expect_int_or_marker(pos)?);
    let point_min = buf.point_min_lisp_char_pos();
    let point_max = buf.point_max_lisp_char_pos();
    if pos < point_min || pos > point_max {
        return Ok(None);
    }
    Ok(Some(buf.lisp_pos_to_accessible_emacs_byte_pos(pos)))
}

fn require_known_charset(value: &Value, mode: SymbolMode) -> Result<SymId, Flow> {
    let name = value.as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("charsetp"), *value],
        )
    })?;
    let known = CHARSET_REGISTRY.with(|slot| slot.borrow().contains_symbol(name));
    if known {
        Ok(name)
    } else {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("charsetp"), Value::from_sym_id(name)],
        ))
    }
}

fn decode_char_codepoint_arg(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) if n >= 0 => Ok(n),
        ValueKind::Float => {
            let f = value.as_float().unwrap();
            if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= i64::MAX as f64 {
                Ok(f as i64)
            } else {
                Err(signal(
                    "error",
                    vec![Value::string(
                        "Not an in-range integer, integral float, or cons of integers",
                    )],
                ))
            }
        }
        _ => Err(signal(
            "error",
            vec![Value::string(
                "Not an in-range integer, integral float, or cons of integers",
            )],
        )),
    }
}

fn expect_wholenump(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) if n >= 0 => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("wholenump"), *value],
        )),
    }
}

fn expect_fixnump(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(n) => Ok(n),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("fixnump"), *value],
        )),
    }
}

fn encode_char_input(value: &Value) -> Result<i64, Flow> {
    match value.kind() {
        ValueKind::Fixnum(c) if (0..=0x3F_FFFF).contains(&c) => Ok(c),
        _ => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("characterp"), *value],
        )),
    }
}

fn charset_value_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String => value
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes())),
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_string()),
        _ => None,
    }
}

fn parse_map_name(value: &Value, mode: SymbolMode) -> Option<String> {
    value
        .as_symbol_name(mode)
        .map(str::to_owned)
        .or_else(|| charset_value_text(value))
}

fn parse_subset_spec(value: &Value, mode: SymbolMode) -> Option<CharsetSubsetSpec> {
    let items = list_to_vec(value)?;
    if items.len() != 4 {
        return None;
    }
    Some(CharsetSubsetSpec {
        parent: items[0].as_symbol_id(mode)?,
        parent_min_code: decode_code_arg(&items[1]),
        parent_max_code: decode_code_arg(&items[2]),
        offset: int_or_zero(&items[3]),
    })
}

fn parse_superset_spec(value: &Value, mode: SymbolMode) -> Option<Vec<(SymId, i64)>> {
    let items = list_to_vec(value)?;
    let members = items
        .into_iter()
        .map(|item| match item.kind() {
            _ if item.is_symbol(mode) => Some((item.as_symbol_id(mode)?, 0)),
            ValueKind::Cons => {
                let car = item.cons_car();
                let cdr = item.cons_cdr();
                let name = car.as_symbol_id(mode)?;
                Some((name, int_or_zero(&cdr)))
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    Some(members)
}

// ---------------------------------------------------------------------------
// Pure builtins (Vec<Value> -> EvalResult)
// ---------------------------------------------------------------------------

/// `(charsetp OBJECT)` -- return t if OBJECT names a known charset.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_charsetp(args: &[Value]) -> EvalResult {
    builtin_charsetp_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_charsetp_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_charsetp_with_symbols(args, eval.symbol_mode())
}

fn builtin_charsetp_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("charsetp", &args, 1)?;
    let Some(name) = args[0].as_symbol_id(mode) else {
        return Ok(Value::NIL);
    };
    let found = CHARSET_REGISTRY.with(|slot| slot.borrow().contains_symbol(name));
    Ok(Value::bool_val(found))
}

/// `(charset-list)` -- return charset symbols in priority order.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_charset_list(args: &[Value]) -> EvalResult {
    expect_args("charset-list", &args, 0)?;
    let names: Vec<Value> = CHARSET_REGISTRY.with(|slot| {
        slot.borrow()
            .priority_list()
            .iter()
            .map(|name| Value::from_sym_id(*name))
            .collect()
    });
    Ok(Value::list(names))
}

/// `(unibyte-charset)` -- return the charset used for unibyte strings.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_unibyte_charset(args: &[Value]) -> EvalResult {
    expect_args("unibyte-charset", &args, 0)?;
    Ok(Value::symbol("eight-bit"))
}

/// `(charset-priority-list &optional HIGHESTP)` -- return list of charsets
/// in priority order.  If HIGHESTP is non-nil, return only the highest
/// priority charset.
#[doc(hidden)]
pub fn builtin_charset_priority_list(args: &[Value]) -> EvalResult {
    expect_max_args("charset-priority-list", &args, 1)?;
    let highestp = args.first().map(|v| v.is_truthy()).unwrap_or(false);
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let priority = reg.priority_list();
        if highestp {
            // GNU Fcharset_priority_list (charset.c:2163): HIGHESTP returns
            // the highest-priority charset's NAME SYMBOL itself, not a list.
            if let Some(first) = priority.first() {
                Ok(Value::from_sym_id(*first))
            } else {
                Ok(Value::NIL)
            }
        } else {
            let syms: Vec<Value> = priority.iter().map(|s| Value::from_sym_id(*s)).collect();
            Ok(Value::list(syms))
        }
    })
}

/// `(set-charset-priority &rest CHARSETS)` -- set charset detection priority.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_set_charset_priority(args: &[Value]) -> EvalResult {
    builtin_set_charset_priority_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_set_charset_priority_in_state<H: TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_set_charset_priority_with_symbols(args, eval.symbol_mode())
}

fn builtin_set_charset_priority_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_min_args("set-charset-priority", args, 1)?;

    let mut requested = Vec::with_capacity(args.len());
    for arg in args {
        let name = arg.as_symbol_id(mode).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), *arg],
            )
        })?;
        let known = CHARSET_REGISTRY.with(|slot| slot.borrow().contains_symbol(name));
        if !known {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), *arg],
            ));
        }
        requested.push(name);
    }
    CHARSET_REGISTRY.with(|slot| slot.borrow_mut().set_priority(&requested));
    publish_charset_preference();
    Ok(Value::NIL)
}

/// `(sort-charsets CHARSETS)` -- sort CHARSETS by charset priority, in place,
/// and return it.
///
/// GNU `Fsort_charsets` (charset.c:2254): `list_length` rejects an improper or
/// circular list before any element is looked at, then every element must be
/// a charset (`CHECK_CHARSET_GET_ATTR`). A charset ranks by where its id
/// stands in `Vcharset_ordered_list`, which is `priority_identities` here, so
/// an alias ranks with its target. The sorted elements are stored back into
/// the conses of CHARSETS.
#[doc(hidden)]
pub fn builtin_sort_charsets_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_args("sort-charsets", &args, 1)?;
    let charsets = args[0];
    let mode = eval.symbol_mode();
    let items = neovm_value::list_scan::collect_proper_list_items(charsets)?;
    let mut ranked = CHARSET_REGISTRY.with(|slot| {
        let registry = slot.borrow();
        items
            .into_iter()
            .map(|item| {
                let name = item
                    .as_symbol_id(mode)
                    .filter(|&name| registry.contains_symbol(name))
                    .ok_or_else(|| {
                        signal(
                            LispCondition::WrongTypeArgument,
                            vec![Value::symbol("charsetp"), item],
                        )
                    })?;
                let identity = registry.resolve_name(name);
                // GNU's list holds every defined physical charset.
                let rank = registry
                    .priority_identities
                    .iter()
                    .position(|&id| id == identity)
                    .unwrap_or(usize::MAX);
                Ok((rank, item))
            })
            .collect::<Result<Vec<_>, Flow>>()
    })?;
    // GNU sorts with `qsort`, which C does not require to be stable. The
    // oracle keeps names that tie (an alias and its target) in their input
    // order, as this stable sort does.
    ranked.sort_by_key(|&(rank, _)| rank);
    let mut tail = charsets;
    for (_, item) in ranked {
        tail.set_car(item);
        tail = tail.cons_cdr();
    }
    Ok(charsets)
}

/// Classify a character code into the name of the highest-priority charset
/// that contains it, mirroring GNU's `CHAR_CHARSET` for the default priority
/// order.  Used by both `char-charset` and `split-char`.
///
/// GNU `char_charset` (charset.c) classifies the high code ranges by the
/// internal char boundaries: codes above MAX_5_BYTE_CHAR (0x3FFF7F) are raw
/// bytes in the `eight-bit` charset, codes above the Unicode maximum
/// (0x10FFFF) but within MAX_5_BYTE_CHAR are in the internal `emacs` charset,
/// and the rest are Unicode.
///
/// Whether GNU surfaces the `unicode-bmp` subset depends on the active charset
/// priority: `char_charset` walks `Vcharset_ordered_list`, so once
/// `set-language-environment "UTF-8"` moves `unicode-bmp` ahead of the
/// `non_preferred_head` boundary, BMP characters classify as `unicode-bmp`;
/// under the default ASCII-only priority they fall through to the `unicode`
/// parent. The live ordered list and boundary are consulted via
/// `CharsetRegistry::classify_char` (a faithful port of GNU `char_charset`).
#[doc(hidden)]
pub fn char_charset_name(ch: i64) -> &'static str {
    let sym = CHARSET_REGISTRY.with(|slot| slot.borrow().classify_char(ch));
    resolve_sym(sym)
}

/// `(char-charset CH &optional RESTRICTION)` -- return charset for character.
///
/// Mirrors GNU `Fchar_charset` (src/charset.c:2032).  Without RESTRICTION the
/// char is classified by `CHAR_CHARSET` (see `char_charset_name`): ASCII chars
/// map to `ascii`, all other Unicode chars to the dimension-3 `unicode`
/// charset.
///
/// When RESTRICTION is a non-nil list of charsets, GNU walks it in order and
/// returns the first charset that contains CH (`ENCODE_CHAR` !=
/// `CHARSET_INVALID_CODE`), or nil if none does.  Each element must be a real
/// charset or a `wrong-type-argument`/`charsetp` error is signalled, exactly
/// as `CHECK_CHARSET_GET_CHARSET` does.  The literal list element is returned,
/// not its alias target.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_char_charset(args: &[Value]) -> EvalResult {
    builtin_char_charset_with_symbols(args, SymbolMode::Bare, None)
}

#[doc(hidden)]
pub fn builtin_char_charset_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_char_charset_with_symbols(args, eval.symbol_mode(), Some(eval.coding_systems()))
}

fn builtin_char_charset_with_symbols(
    args: &[Value],
    mode: SymbolMode,
    coding_systems: Option<&crate::emacs_core::coding::CodingSystemManager>,
) -> EvalResult {
    expect_min_args("char-charset", &args, 1)?;
    expect_max_args("char-charset", &args, 2)?;
    let ch = encode_char_input(&args[0])?;

    let restriction = args.get(1).copied().unwrap_or(Value::NIL);
    if restriction.is_nil() {
        return Ok(Value::symbol(char_charset_name(ch)));
    }

    if !matches!(restriction.kind(), ValueKind::Cons) {
        let Some(mgr) = coding_systems else {
            return Ok(Value::symbol(char_charset_name(ch)));
        };
        return match crate::emacs_core::coding::coding_system_charsets_for_restriction(
            mgr,
            restriction,
            mode,
        )? {
            crate::emacs_core::coding::CodingCharsetRestriction::Unrestricted => {
                let sym =
                    CHARSET_REGISTRY.with(|slot| slot.borrow().classify_char_in_priority_order(ch));
                Ok(Value::from_sym_id(sym))
            }
            crate::emacs_core::coding::CodingCharsetRestriction::Charsets(charsets) => {
                for cs in charsets {
                    let canonical = charset_canonical_name(cs);
                    let contains = CHARSET_REGISTRY.with(|slot| {
                        let reg = slot.borrow();
                        reg.encode_member_char(cs, ch)
                            .or_else(|| {
                                (!reg.charsets.contains_key(&cs))
                                    .then(|| reg.encode_char(cs, ch))
                                    .flatten()
                            })
                            .is_some()
                    });
                    if contains {
                        return Ok(Value::from_sym_id(canonical));
                    }
                }
                Ok(Value::NIL)
            }
        };
    }

    let mut tail = restriction;
    while matches!(tail.kind(), ValueKind::Cons) {
        let elem = tail.cons_car();
        // CHECK_CHARSET_GET_CHARSET: each element must be a known charset.
        let name = require_known_charset(&elem, mode)?;
        let contains = CHARSET_REGISTRY.with(|slot| slot.borrow().encode_char(name, ch).is_some());
        if contains {
            return Ok(elem);
        }
        tail = tail.cons_cdr();
    }
    Ok(Value::NIL)
}

/// `(split-char CH)` -- return a list of the charset symbol and the one to
/// four position-codes of CH in that charset.
///
/// GNU `Fsplit_char` (src/charset.c): validates CHARACTER, classifies the
/// char into its highest-priority charset (`CHAR_CHARSET`), encodes it
/// (`ENCODE_CHAR`) to a code point, then splits that code into
/// `CHARSET_DIMENSION` bytes big-endian and conses the charset name onto the
/// front.  Since `CHAR_CHARSET` canonicalizes every Unicode char to the
/// dimension-3 `unicode` charset (see `char_charset_name`), non-ASCII chars
/// yield four-element lists.  Examples (UTF-8 language environment):
/// `(split-char ?A)` => `(ascii 65)`, `(split-char ?中)` => `(unicode 0 78 45)`.
#[doc(hidden)]
pub fn builtin_split_char(args: &[Value]) -> EvalResult {
    expect_args("split-char", &args, 1)?;
    // CHECK_CHARACTER: reject non-characters like GNU (encode_char_input
    // enforces the 0..=0x3FFFFF character range and signals otherwise).
    let ch = encode_char_input(&args[0])?;
    let charset_name = char_charset_name(ch);
    let charset_sym = intern(charset_name);
    // ENCODE_CHAR: the code point of CH within its charset. For the
    // unicode/ascii/eight-bit/emacs charsets this is an identity-ish map, but
    // we go through the registry so any code-offset is honored like GNU.
    let code = charset_encode_char(charset_sym, ch).unwrap_or(ch);
    let dimension = charset_dimension_by_sym(charset_sym).unwrap_or(1).max(1);
    // Split the code into `dimension` bytes, big-endian, as in GNU.
    let mut codes = Vec::with_capacity(dimension as usize);
    for shift in (0..dimension).rev() {
        let byte = (code >> (8 * shift)) & 0xFF;
        codes.push(Value::fixnum(byte));
    }
    let mut elems = Vec::with_capacity(dimension as usize + 1);
    elems.push(Value::from_sym_id(charset_sym));
    elems.extend(codes);
    Ok(Value::list(elems))
}

/// `(charset-plist CHARSET)` -- return property list for CHARSET.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_charset_plist(args: &[Value]) -> EvalResult {
    builtin_charset_plist_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_charset_plist_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_charset_plist_with_symbols(args, eval.symbol_mode())
}

fn builtin_charset_plist_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("charset-plist", &args, 1)?;
    let name = require_known_charset(&args[0], mode)?;
    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        reg.charset_plist_lisp(name).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), Value::from_sym_id(name)],
            )
        })
    })
}

/// `(charset-id-internal &optional CHARSET)` -- return internal charset id.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_charset_id_internal(args: &[Value]) -> EvalResult {
    builtin_charset_id_internal_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_charset_id_internal_in_state<H: TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_charset_id_internal_with_symbols(args, eval.symbol_mode())
}

fn builtin_charset_id_internal_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_max_args("charset-id-internal", &args, 1)?;
    let arg = args.first().cloned().unwrap_or(Value::NIL);
    let name = arg.as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("charsetp"), arg],
        )
    })?;

    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        if let Some(id) = reg.id(name) {
            Ok(Value::fixnum(id))
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), Value::from_sym_id(name)],
            ))
        }
    })
}

/// Extract an integer from a Value, or return 0 for nil.
fn int_or_zero(val: &Value) -> i64 {
    match val.kind() {
        ValueKind::Fixnum(n) => n,
        _ => 0,
    }
}

/// Extract an optional integer from a Value (nil → None).
fn opt_int(val: &Value) -> Option<i64> {
    match val.kind() {
        ValueKind::Fixnum(n) => Some(n),
        ValueKind::Nil => None,
        _ => None,
    }
}

/// Decode a code point argument that may be a plain int or a cons (HI . LO).
fn decode_code_arg(val: &Value) -> i64 {
    match val.kind() {
        ValueKind::Fixnum(n) => n,
        ValueKind::Cons => {
            let pair_car = val.cons_car();
            let pair_cdr = val.cons_cdr();
            let hi = int_or_zero(&pair_car);
            let lo = int_or_zero(&pair_cdr);
            (hi << 16) | lo
        }
        _ => 0,
    }
}

/// Parse a plist Value into a Vec of (key, value) pairs.
fn parse_plist(val: &Value, mode: SymbolMode) -> Vec<(SymId, Value)> {
    let mut result = Vec::new();
    let Some(items) = list_to_vec(val) else {
        return result;
    };
    let mut i = 0;
    while i + 1 < items.len() {
        if let Some(key) = items[i].as_symbol_id(mode) {
            result.push((key, items[i + 1]));
        }
        i += 2;
    }
    result
}

fn coalesce_u32_ranges(mut values: Vec<u32>) -> Option<Vec<(u32, u32)>> {
    if values.is_empty() {
        return None;
    }

    values.sort_unstable();
    values.dedup();

    let mut ranges = Vec::new();
    let mut start = values[0];
    let mut end = values[0];

    for value in values.into_iter().skip(1) {
        if value == end.saturating_add(1) {
            end = value;
        } else {
            ranges.push((start, end));
            start = value;
            end = value;
        }
    }

    ranges.push((start, end));
    Some(ranges)
}

fn charset_dimension(info: &CharsetInfo) -> usize {
    usize::try_from(info.dimension).unwrap_or(1).clamp(1, 4)
}

fn charset_byte_min(info: &CharsetInfo, byte_index: usize) -> i64 {
    info.code_space.get(byte_index * 2).copied().unwrap_or(0)
}

fn charset_byte_max(info: &CharsetInfo, byte_index: usize) -> i64 {
    info.code_space
        .get(byte_index * 2 + 1)
        .copied()
        .unwrap_or(0)
}

fn charset_byte_size(info: &CharsetInfo, byte_index: usize) -> Option<i64> {
    let min = charset_byte_min(info, byte_index);
    let max = charset_byte_max(info, byte_index);
    if max < min { None } else { Some(max - min + 1) }
}

fn charset_code_linear_p(info: &CharsetInfo) -> bool {
    let dimension = charset_dimension(info);
    dimension == 1
        || (0..dimension.saturating_sub(1)).all(|index| charset_byte_size(info, index) == Some(256))
}

fn charset_raw_code_index(info: &CharsetInfo, code_point: i64) -> Option<i64> {
    let mut index = 0i64;
    let mut stride = 1i64;
    for byte_index in 0..4 {
        let byte = (code_point >> (byte_index * 8)) & 0xff;
        let min = charset_byte_min(info, byte_index);
        let max = charset_byte_max(info, byte_index);
        if byte < min || byte > max {
            return None;
        }
        index = index.checked_add(byte.checked_sub(min)?.checked_mul(stride)?)?;
        stride = stride.checked_mul(charset_byte_size(info, byte_index)?)?;
    }
    Some(index)
}

fn charset_code_point_to_index(info: &CharsetInfo, code_point: i64) -> Option<i64> {
    if charset_code_linear_p(info) {
        return code_point.checked_sub(info.min_code);
    }
    let raw_index = charset_raw_code_index(info, code_point)?;
    let min_index = charset_raw_code_index(info, info.min_code)?;
    raw_index.checked_sub(min_index)
}

fn charset_index_to_code_point(info: &CharsetInfo, index: i64) -> Option<i64> {
    if index < 0 {
        return None;
    }
    if charset_code_linear_p(info) {
        return info.min_code.checked_add(index);
    }

    let mut index = index.checked_add(charset_raw_code_index(info, info.min_code)?)?;
    let mut code_point = 0i64;
    for byte_index in 0..4 {
        let size = charset_byte_size(info, byte_index)?;
        let min = charset_byte_min(info, byte_index);
        let byte = min.checked_add(index % size)?;
        if byte > charset_byte_max(info, byte_index) {
            return None;
        }
        code_point |= byte << (byte_index * 8);
        index /= size;
    }
    if index == 0 { Some(code_point) } else { None }
}

fn make_char_position_code(info: &CharsetInfo, args: &[Value]) -> Result<i64, Flow> {
    let Some(code1) = args.get(1).filter(|value| !value.is_nil()) else {
        return Ok(if info.ascii_compatible_p {
            0
        } else {
            info.min_code
        });
    };

    let dimension = charset_dimension(info);
    let mut code = expect_make_char_code_byte(code1)?;
    for low_dimension in (0..dimension.saturating_sub(1)).rev() {
        code <<= 8;
        let code_arg_index = dimension - low_dimension;
        let next = match args.get(code_arg_index) {
            Some(value) if !value.is_nil() => expect_make_char_code_byte(value)?,
            _ => charset_byte_min(info, low_dimension),
        };
        code |= next;
    }

    if info.iso_final_char.is_some() {
        code &= 0x7f7f7f7f;
    }
    Ok(code)
}

fn expect_make_char_code_byte(value: &Value) -> Result<i64, Flow> {
    let code = expect_wholenump(value)?;
    if code >= 0x100 {
        Err(signal(
            LispCondition::ArgsOutOfRange,
            vec![Value::fixnum(0xff), *value],
        ))
    } else {
        Ok(code)
    }
}

/// `(make-char CHARSET &optional CODE1 CODE2 CODE3 CODE4)` -- return a
/// character at the charset position codes.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_make_char(args: &[Value]) -> EvalResult {
    builtin_make_char_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_make_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_make_char_with_symbols(args, eval.symbol_mode())
}

fn builtin_make_char_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    if args.is_empty() || args.len() > 5 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![Value::symbol("make-char"), Value::fixnum(args.len() as i64)],
        ));
    }

    let name = require_known_charset(&args[0], mode)?;
    let decoded = CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let info = reg.charsets.get(&name).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("charsetp"), args[0]],
            )
        })?;
        let code = make_char_position_code(info, args)?;
        Ok(reg.decode_char(name, code))
    })?;

    match decoded {
        Some(ch) => Ok(Value::fixnum(ch)),
        None => Err(signal("error", vec![Value::string("Invalid code(s)")])),
    }
}

/// `(define-charset-internal NAME DIM CODE-SPACE MIN-CODE MAX-CODE
///    ISO-FINAL ISO-REVISION EMACS-MULE-ID ASCII-COMPAT-P SUPPLEMENTARY-P
///    INVALID-CODE CODE-OFFSET MAP SUBSET SUPERSET UNIFY-MAP PLIST)`
///
/// Internal charset initializer — registers a charset in the registry.
/// Accepts exactly 17 arguments matching the Emacs C function.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_define_charset_internal(args: &[Value]) -> EvalResult {
    builtin_define_charset_internal_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_define_charset_internal_in_state<H: TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_define_charset_internal_with_symbols(args, eval.symbol_mode())
}

fn builtin_define_charset_internal_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("define-charset-internal", &args, 17)?;

    // arg[0]: name (symbol)
    let name = args[0].as_symbol_id(mode).ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("symbolp"), args[0]],
        )
    })?;

    // arg[1]: dimension (vector or integer — the define-charset macro passes
    //         a vector of the form [dim ...], but we also accept a plain int)
    let dimension = match args[1].kind() {
        ValueKind::Fixnum(n) => n,
        ValueKind::Veclike(VecLikeType::Vector) => {
            let vec = args[1].as_vector_data().unwrap().clone();
            if vec.is_empty() {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![args[1], Value::fixnum(0)],
                ));
            }
            int_or_zero(&vec[0])
        }
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("arrayp"), args[1]],
            ));
        }
    };

    // arg[2]: code-space (vector of 8 integers — byte ranges per dimension)
    let code_space = match args[2].kind() {
        ValueKind::Veclike(VecLikeType::Vector) => {
            let vec = args[2].as_vector_data().unwrap().clone();
            if vec.len() < 2 {
                return Err(signal(
                    LispCondition::ArgsOutOfRange,
                    vec![args[2], Value::fixnum(vec.len() as i64)],
                ));
            }
            let mut cs = [0i64; 8];
            for (i, v) in vec.iter().enumerate().take(8) {
                cs[i] = int_or_zero(v);
            }
            cs
        }
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("arrayp"), args[2]],
            ));
        }
    };

    // Compute default min/max code from code-space, matching official Emacs
    // charset.c: min = cs[0] | cs[2]<<8 | cs[4]<<16 | cs[6]<<24
    let cs_min =
        code_space[0] | (code_space[2] << 8) | (code_space[4] << 16) | (code_space[6] << 24);
    let cs_max =
        code_space[1] | (code_space[3] << 8) | (code_space[5] << 16) | (code_space[7] << 24);

    // arg[3]: min-code, arg[4]: max-code (override from code-space if given)
    let min_code = if args[3].is_nil() {
        cs_min
    } else {
        decode_code_arg(&args[3])
    };
    let max_code = if args[4].is_nil() {
        cs_max
    } else {
        decode_code_arg(&args[4])
    };

    // arg[5]: iso-final-char. `nil` is "no final". A fixnum must be
    // `'0'..=127` (`charset.c:967-975`). Anything else is `fixnump`.
    // The check is before `define_charset`, so a bad final leaves the
    // previous definition untouched.
    let iso_final_char = match args[5].kind() {
        ValueKind::Nil => None,
        ValueKind::Fixnum(final_char) => {
            if !(i64::from(b'0')..=127).contains(&final_char) {
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Invalid iso-final-char: {final_char}"
                    ))],
                ));
            }
            Some(final_char)
        }
        _ => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), args[5]],
            ));
        }
    };

    // arg[6]: iso-revision (int or nil)
    let iso_revision = opt_int(&args[6]);

    // arg[7]: emacs-mule-id (int or nil)
    let emacs_mule_id = opt_int(&args[7]);

    // arg[8]: ascii-compatible-p
    let ascii_compatible_p = args[8].is_truthy();

    // arg[9]: supplementary-p
    let supplementary_p = args[9].is_truthy();

    // arg[10]: invalid-code (int or nil)
    let invalid_code = opt_int(&args[10]);

    // arg[11]: code-offset  → CHARSET_METHOD_OFFSET
    // arg[12]: map           → CHARSET_METHOD_MAP
    // arg[13]: subset        → CHARSET_METHOD_SUBSET
    // arg[14]: superset      → CHARSET_METHOD_SUPERSET
    let method = if !args[11].is_nil() {
        CharsetMethod::Offset(int_or_zero(&args[11]))
    } else if !args[12].is_nil() {
        CharsetMethod::Map(parse_map_name(&args[12], mode).unwrap_or_default())
    } else if !args[13].is_nil() {
        CharsetMethod::Subset(parse_subset_spec(&args[13], mode).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), args[13]],
            )
        })?)
    } else if !args[14].is_nil() {
        CharsetMethod::Superset(parse_superset_spec(&args[14], mode).ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("listp"), args[14]],
            )
        })?)
    } else {
        // Default to offset 0 if nothing specified
        CharsetMethod::Offset(0)
    };

    // arg[15]: unify-map
    // arg[16]: plist
    let unify_map = args[15];
    let plist = parse_plist(&args[16], mode);

    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        let info = CharsetInfo {
            // define_charset owns allocation, including alias redefinitions.
            id: 0,
            name,
            dimension,
            code_space,
            min_code,
            max_code,
            iso_final_char,
            iso_revision,
            emacs_mule_id,
            ascii_compatible_p,
            supplementary_p,
            unified_p: false,
            invalid_code,
            unify_map,
            method,
            plist: CharsetPlist::Set(plist),
        };
        reg.define_charset(info)
    })?;

    Ok(Value::NIL)
}

/// Context-aware variant of `(find-charset-region BEG END &optional TABLE)`.
///
/// Returns charset symbols present in the region `[BEG, END)` where BEG/END are
/// Emacs 1-based character positions inside the accessible region.
#[doc(hidden)]
pub fn builtin_find_charset_region<H: TextHost>(h: &mut H, args: &[Value]) -> EvalResult {
    expect_min_args("find-charset-region", &args, 2)?;
    expect_max_args("find-charset-region", &args, 3)?;
    let region = neovm_edit::emacs_core::position::LispRegionArgs::from_values(
        h.buffers(),
        args[0],
        args[1],
    )?;

    let buf = h
        .buffers()
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;

    let byte_range = region.accessible_byte_range(buf)?;
    if byte_range.is_empty() {
        return Ok(Value::list(vec![Value::symbol("ascii")]));
    }

    let string = buf.buffer_substring_lisp_string_range(byte_range);
    let charsets = classify_string_charsets(&string);
    if charsets.is_empty() {
        return Ok(Value::list(vec![Value::symbol("ascii")]));
    }
    Ok(Value::list(
        charsets.into_iter().map(Value::symbol).collect::<Vec<_>>(),
    ))
}

/// Mirrors GNU `SJIS_TO_JIS` (`src/coding.h:567-580`).
fn sjis_to_jis_code(code: i64) -> i64 {
    let s1 = code >> 8;
    let s2 = code & 0xFF;
    let (j1, j2) = if s2 >= 0x9F {
        (s1 * 2 - if s1 >= 0xE0 { 0x160 } else { 0xE0 }, s2 - 0x7E)
    } else {
        (
            s1 * 2 - if s1 >= 0xE0 { 0x161 } else { 0xE1 },
            s2 - if s2 >= 0x7F { 0x20 } else { 0x1F },
        )
    };
    (j1 << 8) | j2
}

/// Mirrors GNU `JIS_TO_SJIS` (`src/coding.h:608-620`).
fn jis_to_sjis_code(code: i64) -> i64 {
    let j1 = code >> 8;
    let j2 = code & 0xFF;
    let (s1, s2) = if (j1 & 1) != 0 {
        (
            j1 / 2 + if j1 < 0x5F { 0x71 } else { 0xB1 },
            j2 + if j2 >= 0x60 { 0x20 } else { 0x1F },
        )
    } else {
        (j1 / 2 + if j1 < 0x5F { 0x70 } else { 0xB0 }, j2 + 0x7E)
    };
    (s1 << 8) | s2
}

fn format_unencodable_char(ch: i64) -> String {
    char::from_u32(ch as u32)
        .map(|c| c.to_string())
        .unwrap_or_else(|| format!("\\x{ch:x}"))
}

fn decode_sjis_char_with_spec(code: i64, ascii_compat: bool, charsets: &[SymId]) -> EvalResult {
    if code <= 0x7F && ascii_compat {
        return Ok(Value::fixnum(code));
    }
    // Deliberate safety guard: GNU `decode-sjis-char` (`src/coding.c`) assumes
    // the shift-jis coding system's charset list has 3 elements and would
    // dereference `XCAR(nil)` on a malformed list; Neomacs signals a Lisp error.
    if charsets.len() < 3 {
        return Err(signal(
            "error",
            vec![Value::string(format!("Invalid code: {code}"))],
        ));
    }
    let (charset, charset_code) = if code <= 0x7F {
        (charsets[0], code)
    } else if (0xA0..0xDF).contains(&code) {
        (charsets[1], code - 0x80)
    } else {
        let c1 = code >> 8;
        let c2 = code & 0xFF;
        let valid_lead = (0x81..=0x9F).contains(&c1) || (0xE0..=0xEF).contains(&c1);
        let valid_trail = (0x40..=0xFC).contains(&c2) && c2 != 0x7F;
        if !valid_lead || !valid_trail {
            return Err(signal(
                "error",
                vec![Value::string(format!("Invalid code: {code}"))],
            ));
        }
        (charsets[2], sjis_to_jis_code(code))
    };
    match charset_decode_char(charset, charset_code) {
        Some(decoded) => Ok(Value::fixnum(decoded)),
        None => Err(signal(
            "error",
            vec![Value::string(format!("Invalid code: {code}"))],
        )),
    }
}

fn encode_sjis_char_with_spec(ch: i64, ascii_compat: bool, charsets: &[SymId]) -> EvalResult {
    if ch <= 0x7F && ascii_compat {
        return Ok(Value::fixnum(ch));
    }
    for &charset in charsets {
        if let Some(code) = charset_encode_char(charset, ch) {
            return Ok(Value::fixnum(jis_to_sjis_code(code)));
        }
    }
    // Deliberate safety divergence from GNU Emacs 31.1 (`a360712c9d27`): for an
    // unencodable char, GNU's `char_charset` returns NULL on an explicit charset
    // list (`src/charset.c:1968-1997`) and `CHARSET_INVALID_CODE(NULL)` segfaults
    // (rc=139, attested) before reaching `error(...)`. Neomacs signals a Lisp
    // error instead; the message text is Neomacs's own (pinned by unit tests as a
    // safety invariant, not a GNU parity expectation).
    Err(signal(
        "error",
        vec![Value::string(format!(
            "Can't encode by shift_jis encoding: {}",
            format_unencodable_char(ch)
        ))],
    ))
}

fn decode_big5_char_with_spec(code: i64, ascii_compat: bool, charsets: &[SymId]) -> EvalResult {
    if code <= 0x7F && ascii_compat {
        return Ok(Value::fixnum(code));
    }
    // Deliberate safety guard: GNU `decode-big5-char` (`src/coding.c`) assumes
    // the big5 coding system's charset list has 2 elements and would dereference
    // `XCAR(nil)` on a malformed list; Neomacs signals a Lisp error.
    if charsets.len() < 2 {
        return Err(signal(
            "error",
            vec![Value::string(format!("Invalid code: {code}"))],
        ));
    }
    let (charset, charset_code) = if code <= 0x7F {
        (charsets[0], code)
    } else {
        let b1 = code >> 8;
        // Mirrors GNU `src/coding.c:10646`: `int b2 = ch & 0x7F;`.
        let b2 = code & 0x7F;
        if !(0xA1..=0xFE).contains(&b1) || !(0x40..=0x7E).contains(&b2) {
            return Err(signal(
                "error",
                vec![Value::string(format!("Invalid code: {code}"))],
            ));
        }
        (charsets[1], code)
    };
    match charset_decode_char(charset, charset_code) {
        Some(decoded) => Ok(Value::fixnum(decoded)),
        None => Err(signal(
            "error",
            vec![Value::string(format!("Invalid code: {code}"))],
        )),
    }
}

fn encode_big5_char_with_spec(ch: i64, ascii_compat: bool, charsets: &[SymId]) -> EvalResult {
    if ch <= 0x7F && ascii_compat {
        return Ok(Value::fixnum(ch));
    }
    for &charset in charsets {
        if let Some(code) = charset_encode_char(charset, ch) {
            return Ok(Value::fixnum(code));
        }
    }
    // Deliberate safety divergence from GNU Emacs 31.1 (`a360712c9d27`): for an
    // unencodable char, GNU's `char_charset` returns NULL on an explicit charset
    // list (`src/charset.c:1968-1997`) and `CHARSET_INVALID_CODE(NULL)` segfaults
    // (rc=139, attested) before reaching `error(...)`. Neomacs signals a Lisp
    // error instead; the message text is Neomacs's own (pinned by unit tests as a
    // safety invariant, not a GNU parity expectation).
    Err(signal(
        "error",
        vec![Value::string(format!(
            "Can't encode by Big5 encoding: {}",
            format_unencodable_char(ch)
        ))],
    ))
}

/// `(encode-big5-char CH)` -- encode character CH in BIG5 space using the
/// active `Vbig5_coding_system` (`src/coding.c:10659-10683`).
#[doc(hidden)]
pub fn builtin_encode_big5_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_args("encode-big5-char", &args, 1)?;
    let ch = encode_char_input(&args[0])?;
    let (ascii_compat, charsets) = eval
        .coding_systems()
        .big5_coding_system_spec(eval.symbol_mode())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("coding-system-p"), Value::NIL],
            )
        })?;
    encode_big5_char_with_spec(ch, ascii_compat, &charsets)
}

/// `(decode-big5-char CODE)` -- decode BIG5 code to Emacs character code
/// using the active `Vbig5_coding_system` (`src/coding.c:10615-10657`).
#[doc(hidden)]
pub fn builtin_decode_big5_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_args("decode-big5-char", &args, 1)?;
    let code = expect_wholenump(&args[0])?;
    let (ascii_compat, charsets) = eval
        .coding_systems()
        .big5_coding_system_spec(eval.symbol_mode())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("coding-system-p"), Value::NIL],
            )
        })?;
    decode_big5_char_with_spec(code, ascii_compat, &charsets)
}

/// `(encode-sjis-char CH)` -- encode character CH in Shift-JIS space using
/// the active `Vsjis_coding_system` (`src/coding.c:10587-10613`).
#[doc(hidden)]
pub fn builtin_encode_sjis_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_args("encode-sjis-char", &args, 1)?;
    let ch = encode_char_input(&args[0])?;
    let (ascii_compat, charsets) = eval
        .coding_systems()
        .sjis_coding_system_spec(eval.symbol_mode())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("coding-system-p"), Value::NIL],
            )
        })?;
    encode_sjis_char_with_spec(ch, ascii_compat, &charsets)
}

/// `(decode-sjis-char CODE)` -- decode Shift-JIS code to Emacs character code
/// using the active `Vsjis_coding_system` (`src/coding.c:10534-10584`).
#[doc(hidden)]
pub fn builtin_decode_sjis_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    expect_args("decode-sjis-char", &args, 1)?;
    let code = expect_wholenump(&args[0])?;
    let (ascii_compat, charsets) = eval
        .coding_systems()
        .sjis_coding_system_spec(eval.symbol_mode())
        .ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("coding-system-p"), Value::NIL],
            )
        })?;
    decode_sjis_char_with_spec(code, ascii_compat, &charsets)
}

/// `(encode-big5-char CH)` -- standalone helper using default `(ascii big5)`.
#[doc(hidden)]
pub fn builtin_encode_big5_char(args: &[Value]) -> EvalResult {
    expect_args("encode-big5-char", &args, 1)?;
    let ch = encode_char_input(&args[0])?;
    encode_big5_char_with_spec(ch, true, &[intern("ascii"), intern("big5")])
}

/// `(decode-big5-char CODE)` -- standalone helper using default `(ascii big5)`.
#[doc(hidden)]
pub fn builtin_decode_big5_char(args: &[Value]) -> EvalResult {
    expect_args("decode-big5-char", &args, 1)?;
    let code = expect_wholenump(&args[0])?;
    decode_big5_char_with_spec(code, true, &[intern("ascii"), intern("big5")])
}

/// `(encode-sjis-char CH)` -- standalone helper using default
/// `(ascii katakana-jisx0201 japanese-jisx0208)`.
#[doc(hidden)]
pub fn builtin_encode_sjis_char(args: &[Value]) -> EvalResult {
    expect_args("encode-sjis-char", &args, 1)?;
    let ch = encode_char_input(&args[0])?;
    encode_sjis_char_with_spec(
        ch,
        true,
        &[
            intern("ascii"),
            intern("katakana-jisx0201"),
            intern("japanese-jisx0208"),
        ],
    )
}

/// `(decode-sjis-char CODE)` -- standalone helper using default
/// `(ascii katakana-jisx0201 japanese-jisx0208)`.
#[doc(hidden)]
pub fn builtin_decode_sjis_char(args: &[Value]) -> EvalResult {
    expect_args("decode-sjis-char", &args, 1)?;
    let code = expect_wholenump(&args[0])?;
    decode_sjis_char_with_spec(
        code,
        true,
        &[
            intern("ascii"),
            intern("katakana-jisx0201"),
            intern("japanese-jisx0208"),
        ],
    )
}

/// `(get-unused-iso-final-char DIMENSION CHARS)` -- the first private-use
/// final char (`?0'..`??') whose DIMENSION/CHARS designation is free, or nil.
/// Mirrors GNU `Fget_unused_iso_final_char` (charset.c:1407-1425), which scans
/// the same `iso_charset_table` that `iso-charset` reads, so definitions and
/// `declare-equiv-charset` both occupy a final char.
#[doc(hidden)]
pub fn builtin_get_unused_iso_final_char(args: &[Value]) -> EvalResult {
    expect_args("get-unused-iso-final-char", &args, 2)?;
    let (dimension, chars_96, _) = check_iso_charset_parameter(&args[0], &args[1], None)?;
    Ok(CHARSET_REGISTRY
        .with(|slot| {
            let registry = slot.borrow();
            (i64::from(b'0')..=i64::from(b'?')).find(|&final_char| {
                !registry
                    .iso_charset_table
                    .contains_key(&(dimension, chars_96, final_char))
            })
        })
        .map_or(Value::NIL, Value::fixnum))
}

/// The `iso_charset_table` slot a charset definition writes
/// (charset.c:1163-1166), or `None` when it has no usable ISO final char.
fn iso_designation_key(info: &CharsetInfo) -> Option<IsoDesignationKey> {
    let final_char = info.iso_final_char?;
    ((1..=3).contains(&info.dimension) && (0..128).contains(&final_char)).then(|| {
        (
            info.dimension,
            code_space_is_96(&info.code_space),
            final_char,
        )
    })
}

/// GNU's `iso_chars_96` (charset.c:912): a charset is a 96-set when the
/// character count of its first code-space byte range (`code_space[2]` in
/// GNU) is 96.  This port stores only the min/max pair.
fn code_space_is_96(code_space: &[i64; 8]) -> bool {
    code_space[1] - code_space[0] + 1 == 96
}

/// GNU `check_iso_charset_parameter` (charset.c:1385), shared by
/// `get-unused-iso-final-char` and `iso-charset`.  Checks the argument types
/// (DIMENSION and CHARS fixnums, then FINAL-CHAR a character when given),
/// then the ranges, in GNU's order.  Returns `(dimension, chars_96,
/// final_char)`, with `final_char` 0 when FINAL-CHAR is not given.
fn check_iso_charset_parameter(
    dimension: &Value,
    chars: &Value,
    final_char: Option<&Value>,
) -> Result<(i64, bool, i64), Flow> {
    let dimension = expect_fixnump(dimension)?;
    let chars = expect_fixnump(chars)?;
    let final_char = match final_char {
        None => None,
        Some(value) => match value.kind() {
            ValueKind::Fixnum(c) if (0..=0x3F_FFFF).contains(&c) => Some(c),
            _ => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("characterp"), *value],
                ));
            }
        },
    };
    let chars_96 = check_iso_dimension_and_chars(dimension, chars)?;
    if let Some(c) = final_char
        && !(i64::from(b'0')..=i64::from(b'~')).contains(&c)
    {
        // GNU formats the character with `%c` inside quotes.  Known
        // differences: raw-byte chars print as U+FFFD here (GNU emits the raw
        // byte), and the quotes are always curved (GNU follows
        // `text-quoting-style`).
        let shown = u32::try_from(c)
            .ok()
            .and_then(char::from_u32)
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid FINAL-CHAR \u{2018}{shown}\u{2019}, it should be \u{2018}0\u{2019}..\u{2018}~\u{2019}"
            ))],
        ));
    }
    Ok((dimension, chars_96, final_char.unwrap_or(0)))
}

/// The DIMENSION and CHARS range checks of `check_iso_charset_parameter`;
/// returns whether CHARS is 96.
fn check_iso_dimension_and_chars(dimension: i64, chars: i64) -> Result<bool, Flow> {
    if !matches!(dimension, 1..=3) {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid DIMENSION {dimension}, it should be 1, 2, or 3"
            ))],
        ));
    }
    if !matches!(chars, 94 | 96) {
        return Err(signal(
            "error",
            vec![Value::string(format!(
                "Invalid CHARS {chars}, it should be 94 or 96"
            ))],
        ));
    }
    Ok(chars == 96)
}

/// `(iso-charset DIMENSION CHARS FINAL-CHAR)` -- the charset with that
/// ISO-2022 designation, or nil.  Mirrors GNU `Fiso_charset` (charset.c:2089),
/// which reads `iso_charset_table` (see `CharsetRegistry::iso_charset_table`),
/// so a later definition wins when two charsets share a designation (e.g.
/// `thai-tis620` over `thai-iso8859-11`).
#[doc(hidden)]
pub fn builtin_iso_charset(args: &[Value]) -> EvalResult {
    expect_args("iso-charset", &args, 3)?;
    let (dimension, chars_96, final_char) =
        check_iso_charset_parameter(&args[0], &args[1], Some(&args[2]))?;
    Ok(CHARSET_REGISTRY
        .with(|slot| {
            let registry = slot.borrow();
            let identity = *registry
                .iso_charset_table
                .get(&(dimension, chars_96, final_char))?;
            // The table stores the stable slot key. GNU `Fiso_charset`
            // returns `CHARSET_NAME` of that id, which a redefinition through
            // an alias replaces (`charset.c:2089-2103`).
            Some(registry.published_name(identity))
        })
        .map_or(Value::NIL, Value::from_sym_id))
}

/// `(declare-equiv-charset DIMENSION CHARS CH CHARSET)` -- declare an
/// equivalent charset mapping tuple.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_declare_equiv_charset(args: &[Value]) -> EvalResult {
    builtin_declare_equiv_charset_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_declare_equiv_charset_in_state<H: TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_declare_equiv_charset_with_symbols(args, eval.symbol_mode())
}

fn builtin_declare_equiv_charset_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("declare-equiv-charset", &args, 4)?;
    let charset = require_known_charset(&args[3], mode)?;
    let key = check_iso_charset_parameter(&args[0], &args[1], Some(&args[2]))?;
    CHARSET_REGISTRY.with(|slot| slot.borrow_mut().declare_iso_designation(key, charset));
    Ok(Value::NIL)
}

/// `(define-charset-alias ALIAS CHARSET)` -- add ALIAS for CHARSET.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_define_charset_alias(args: &[Value]) -> EvalResult {
    builtin_define_charset_alias_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_define_charset_alias_in_state<H: TextHost>(
    eval: &mut H,
    args: &[Value],
) -> EvalResult {
    builtin_define_charset_alias_with_symbols(args, eval.symbol_mode())
}

fn builtin_define_charset_alias_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("define-charset-alias", &args, 2)?;
    let target = require_known_charset(&args[1], mode)?;
    if let Some(id) = args[0].as_symbol_id(mode) {
        CHARSET_REGISTRY.with(|slot| slot.borrow_mut().define_alias(id, target));
    }
    Ok(Value::NIL)
}

/// `(find-charset-string STR &optional TABLE)` -- returns a list of charsets
/// present in STR.
#[doc(hidden)]
pub fn builtin_find_charset_string(args: &[Value]) -> EvalResult {
    expect_min_args("find-charset-string", &args, 1)?;
    expect_max_args("find-charset-string", &args, 2)?;
    if !args[0].is_string() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        ));
    }
    let string = args[0].as_lisp_string().ok_or_else(|| {
        signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("stringp"), args[0]],
        )
    })?;

    let charsets = classify_string_charsets(string);
    if charsets.is_empty() {
        Ok(Value::NIL)
    } else {
        Ok(Value::list(
            charsets.into_iter().map(Value::symbol).collect::<Vec<_>>(),
        ))
    }
}

/// `(decode-char CHARSET CODE-POINT)` -- decode code-point in CHARSET space.
///
/// Uses the charset's registered method (Offset, Map, etc.) to convert
/// a charset-specific code-point to an Emacs internal character code.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_decode_char(args: &[Value]) -> EvalResult {
    builtin_decode_char_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_decode_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_decode_char_with_symbols(args, eval.symbol_mode())
}

fn builtin_decode_char_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("decode-char", &args, 2)?;
    let name = require_known_charset(&args[0], mode)?;
    let code_point = decode_char_codepoint_arg(&args[1])?;

    let decoded = CHARSET_REGISTRY.with(|slot| slot.borrow().decode_char(name, code_point));

    Ok(decoded.map_or(Value::NIL, Value::fixnum))
}

/// `(encode-char CH CHARSET)` -- encode CH in CHARSET space.
///
/// Uses the charset's registered method to convert an Emacs internal
/// character code back to a charset-specific code-point.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_encode_char(args: &[Value]) -> EvalResult {
    builtin_encode_char_with_symbols(&args, SymbolMode::Bare)
}

#[doc(hidden)]
pub fn builtin_encode_char_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    builtin_encode_char_with_symbols(args, eval.symbol_mode())
}

fn builtin_encode_char_with_symbols(args: &[Value], mode: SymbolMode) -> EvalResult {
    expect_args("encode-char", &args, 2)?;
    // GNU `Fencode_char` (`src/charset.c:1866-1867`) validates CHARSET before CH.
    let name = require_known_charset(&args[1], mode)?;
    let ch = encode_char_input(&args[0])?;

    let encoded = CHARSET_REGISTRY.with(|slot| slot.borrow().encode_char(name, ch));

    Ok(encoded.map_or(Value::NIL, Value::fixnum))
}

/// `(unify-charset CHARSET &optional UNIFY-MAP DEUNIFY)` -- toggle Unicode
/// unification for an offset charset.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn builtin_unify_charset(args: &[Value]) -> EvalResult {
    builtin_unify_charset_with_symbols(args, SymbolMode::Bare, &|template, name| {
        signal("error", vec![Value::string(template.replace("%s", name))])
    })
}

#[doc(hidden)]
pub fn builtin_unify_charset_in_state<H: TextHost>(eval: &mut H, args: &[Value]) -> EvalResult {
    let mode = eval.symbol_mode();
    builtin_unify_charset_with_symbols(args, mode, &|template, name| {
        eval.signal_c_error(neovm_value::errors::CErrorMessage::with_string_arg(
            template, name,
        ))
    })
}

fn builtin_unify_charset_with_symbols(
    args: &[Value],
    mode: SymbolMode,
    signal_c_error: &dyn Fn(&'static str, &str) -> Flow,
) -> EvalResult {
    expect_min_args("unify-charset", args, 1)?;
    expect_max_args("unify-charset", args, 3)?;
    let name = require_known_charset(&args[0], mode)?;

    CHARSET_REGISTRY.with(|slot| {
        let mut reg = slot.borrow_mut();
        let name = reg.resolve_name(name);
        let info = reg.charsets.get_mut(&name).expect("known charset");

        if args.get(2).is_some_and(|value| value.is_truthy()) {
            info.unified_p = false;
            return Ok(Value::NIL);
        }

        // GNU `Funify_charset` (`src/charset.c:1351-1361`) checks whether the
        // charset is an offset charset with offset >= 0x110000 BEFORE
        // validating `unify-map`. Pass the charset name as a `%s` argument so
        // `CErrorMessage` requotes only the template and preserves apostrophes
        // inside custom charset names verbatim.
        match info.method {
            CharsetMethod::Offset(offset) if offset >= 0x110000 => {}
            _ => {
                return Err(signal_c_error("Can't unify charset: %s", resolve_sym(name)));
            }
        }

        if let Some(unify_map) = args.get(1).filter(|value| !value.is_nil()) {
            match unify_map.kind() {
                ValueKind::String | ValueKind::Veclike(VecLikeType::Vector) => {
                    info.unify_map = *unify_map;
                }
                _ => {
                    return Err(signal("error", vec![Value::string("Bad unify-map")]));
                }
            }
        }

        info.unified_p = true;
        Ok(Value::NIL)
    })
}

/// `(clear-charset-maps)` -- clear charset-related caches and return nil.
#[doc(hidden)]
pub fn builtin_clear_charset_maps(args: &[Value]) -> EvalResult {
    expect_max_args("clear-charset-maps", &args, 0)?;
    if let Ok(mut cache) = charset_map_cache().write() {
        cache.clear();
    }
    Ok(Value::NIL)
}

/// Context-aware variant of `(charset-after &optional POS)`.
///
/// Returns the charset of the character at POS (1-based), or the character
/// after point when POS is omitted or nil. Returns nil at end-of-buffer or for
/// out-of-range numeric positions.
#[doc(hidden)]
pub fn builtin_charset_after<H: TextHost>(h: &mut H, args: &[Value]) -> EvalResult {
    expect_max_args("charset-after", &args, 1)?;
    let buf = h
        .buffers()
        .current_buffer()
        .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;

    let Some(target_byte) = optional_charset_lisp_pos_to_byte(buf, args.first())? else {
        return Ok(Value::NIL);
    };

    let point_max_byte = buf.accessible_emacs_byte_region().end();
    if target_byte >= point_max_byte {
        return Ok(Value::NIL);
    }

    // Read the raw Emacs character codepoint (u32), not Rust `char`, so
    // raw-byte characters (`0x3FFF80..=0x3FFFFF`) in multibyte buffers report
    // `eight-bit` instead of `nil` (matching GNU `Fcharset_after`).
    let Some(cp) = buf.char_code_after_emacs_byte_pos(target_byte) else {
        return Ok(Value::NIL);
    };
    // GNU `Fcharset_after` returns `CHAR_CHARSET (ch)`, which canonicalizes
    // every Unicode char to the dimension-3 `unicode` charset and never
    // surfaces the internal `unicode-bmp` subset (see `char_charset_name`).
    let charset = if (RAW_BYTE_SENTINEL_MIN..=RAW_BYTE_SENTINEL_MAX).contains(&cp)
        || neovm_value::emacs_char::char_byte8_p(cp)
    {
        "eight-bit"
    } else if (UNIBYTE_BYTE_SENTINEL_MIN..=UNIBYTE_BYTE_SENTINEL_MAX).contains(&cp) {
        let byte = cp - UNIBYTE_BYTE_SENTINEL_MIN;
        if byte <= 0x7F { "ascii" } else { "eight-bit" }
    } else {
        char_charset_name(cp as i64)
    };
    Ok(Value::symbol(charset))
}

fn classify_string_charsets(ls: &neovm_value::heap_types::LispString) -> Vec<&'static str> {
    use neovm_value::emacs_char;
    let bytes = ls.as_bytes();
    if bytes.is_empty() {
        return Vec::new();
    }

    // GNU `find_charsets_in_text` (charset.c:1487) records, per character, the
    // charset that `CHAR_CHARSET` resolves it to, then `find-charset-string`
    // (charset.c:1577) returns those charsets ordered by ascending charset id
    // (it iterates `charset_table` high -> low, consing each set entry, which
    // reverses to low -> high). We mirror that: classify each character through
    // the live ordered list (so `unicode-bmp` appears under a UTF-8 priority),
    // collect the distinct charsets, and sort by registry id. Issue #131: an
    // eight-bit raw byte is a byte8 char; a multibyte char is decoded from its
    // extended encoding.
    CHARSET_REGISTRY.with(|slot| {
        let reg = slot.borrow();
        let mut per_char: Vec<SymId> = Vec::new();
        if ls.is_multibyte() {
            let mut pos = 0usize;
            while pos < bytes.len() {
                let (cp, len) = emacs_char::string_char(&bytes[pos..]);
                pos += len;
                per_char.push(if emacs_char::char_byte8_p(cp.code()) {
                    intern("eight-bit")
                } else {
                    reg.classify_char(cp.code() as i64)
                });
            }
        } else {
            for &b in bytes {
                per_char.push(if b <= 0x7F {
                    intern("ascii")
                } else {
                    intern("eight-bit")
                });
            }
        }

        // Distinct charsets, ordered by ascending registry id (GNU's
        // `charset_table` iteration order).
        let mut found: Vec<(i64, SymId)> = Vec::new();
        for sym in per_char {
            if !found.iter().any(|&(_, existing)| existing == sym) {
                found.push((reg.id(sym).unwrap_or(i64::MAX), sym));
            }
        }
        found.sort_by_key(|&(id, _)| id);
        found.into_iter().map(|(_, sym)| resolve_sym(sym)).collect()
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Carrier park: forget the installed registry handle (a plain store). The
/// World's registry stays alive through its Contexts; the idle carrier keeps
/// no heap-identified handle.
#[doc(hidden)]
pub fn park_carrier_tls() {
    CHARSET_REGISTRY.with(HeapRegistrySlot::park);
}

/// Deferred carrier reset: the charset map memo is native data with no heap
/// pointer, so clearing it may wait for the reused job's reset.
#[doc(hidden)]
pub fn reset_carrier_tls() {
    CHARSET_MAP_MEMO.with(|memo| memo.borrow_mut().clear());
}

/// Debug-only carrier TLS fingerprint for this module's classified records.
#[cfg(debug_assertions)]
#[doc(hidden)]
pub fn carrier_tls_fingerprint(h: &mut u64) {
    neovm_value::tls_fingerprint::mix(h, CHARSET_MAP_MEMO.with(|slot| slot.borrow().len() as u64));
    // The registry slot's own fingerprint is a constant: reading it would run
    // the lazy initializer, which in test builds allocates the canonical
    // plists through the fallback heap and perturbs every later module's
    // fingerprint. The park reset still empties the slot, and the
    // architecture test covers its classification.
    neovm_value::tls_fingerprint::mix(h, 0);
}

/// VIS read rows (lead #1052): copy/reference getters for the charset info
/// and registry fields that stay pub(crate) in this crate.
#[cfg(any(test, feature = "test-support"))]
impl CharsetInfo {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn dimension(&self) -> i64 {
        self.dimension
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn code_space(&self) -> [i64; 8] {
        self.code_space
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn min_code(&self) -> i64 {
        self.min_code
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn emacs_mule_id(&self) -> Option<i64> {
        self.emacs_mule_id
    }
}

#[cfg(any(test, feature = "test-support"))]
impl CharsetRegistry {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn charsets(&self) -> &rustc_hash::FxHashMap<SymId, CharsetInfo> {
        &self.charsets
    }
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn preferred_identities_for_test(&self) -> &[SymId] {
        &self.preferred_identities
    }
}
