//! Bounded least-recently-used caches of compiled regexps.
//!
//! GNU's `compile_pattern` (`src/search.c`) walks its 20-entry `searchbufs`
//! list on every search and relinks a hit to the head. Neomacs keeps 128
//! entries per cache (see `SEARCH_PATTERN_CACHE_SIZE`), and at that size a
//! walk per lookup is no longer free: a caller that cycles through many
//! patterns, such as font-lock's keywords or `set-fontset-font`'s walk of
//! `font-encoding-alist`, compares against most of the list on every hit.
//!
//! [`PatternCache`] finds an entry by hash instead, so a hit costs one hash
//! and one key comparison. It keeps exact LRU eviction through a use stamp
//! per entry; only an insertion into a full cache visits every entry, and
//! that insertion follows a compilation that costs far more.

use std::hash::{BuildHasher, Hash};

use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;

use super::syntax_key_matches;
use crate::emacs_core::regex_emacs::SyntaxCacheKey;

/// The identity of a cache request on every axis except the syntax table.
///
/// An entry's hash and its equality with a request are both computed on the
/// borrowed [`Probe`](PatternKey::Probe) form, so a stored key and the
/// request that would find it always agree on both.
pub trait PatternKey {
    /// The form a lookup is made with, borrowing the request's bytes.
    type Probe<'a>: Hash
    where
        Self: 'a;

    fn probe(&self) -> Self::Probe<'_>;

    /// Whether this key is the identity `probe` asks for. Implementations
    /// compare `self.probe()` with `probe`.
    fn matches(&self, probe: &Self::Probe<'_>) -> bool;
}

/// A cached artifact with the identity and syntax table it was compiled for.
pub struct Slot<K, V> {
    hash: u64,
    last_use: UseStamp,
    key: K,
    /// `None` for a pattern whose artifacts do not depend on the syntax
    /// table (GNU's `Qt` in `cp->syntax_table`).
    syntax: Option<SyntaxCacheKey>,
    value: V,
}

impl<K, V> Slot<K, V> {
    #[cfg(test)]
    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn syntax_key(&self) -> Option<SyntaxCacheKey> {
        self.syntax
    }

    pub fn value(&self) -> &V {
        &self.value
    }
}

/// Position of a use in the cache's history; a later use has a larger stamp.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct UseStamp(u64);

/// At most `CAPACITY` compiled artifacts, evicting the least recently used.
pub struct PatternCache<K, V, const CAPACITY: usize> {
    slots: HashTable<Slot<K, V>>,
    clock: u64,
    /// Stored keys a lookup compared against the request.
    #[cfg(test)]
    comparisons: usize,
}

impl<K, V, const CAPACITY: usize> PatternCache<K, V, CAPACITY> {
    pub const fn new() -> Self {
        Self {
            slots: HashTable::new(),
            clock: 0,
            #[cfg(test)]
            comparisons: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }

    /// Every entry, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = &Slot<K, V>> {
        self.slots.iter()
    }

    #[inline(always)]
    fn next_stamp(&mut self) -> UseStamp {
        self.clock += 1;
        UseStamp(self.clock)
    }

    fn evict_least_recent(&mut self) {
        let Some((hash, oldest)) = self
            .slots
            .iter()
            .min_by_key(|slot| slot.last_use)
            .map(|slot| (slot.hash, slot.last_use))
        else {
            return;
        };
        // Stamps are unique, so the oldest stamp names exactly one entry.
        if let Ok(entry) = self.slots.find_entry(hash, |slot| slot.last_use == oldest) {
            entry.remove();
        }
    }
}

impl<K: PatternKey, V, const CAPACITY: usize> PatternCache<K, V, CAPACITY> {
    /// The artifact compiled for `probe` that serves a request running under
    /// the `syntax` table, marked as the most recently used.
    #[inline]
    pub fn get(&mut self, probe: &K::Probe<'_>, syntax: SyntaxCacheKey) -> Option<&V> {
        let hash = FxBuildHasher.hash_one(probe);
        let stamp = self.next_stamp();
        #[cfg(test)]
        let comparisons = &mut self.comparisons;
        let slot = self.slots.find_mut(hash, |slot| {
            #[cfg(test)]
            {
                *comparisons += 1;
            }
            slot.key.matches(probe) && syntax_key_matches(slot.syntax, syntax)
        })?;
        slot.last_use = stamp;
        Some(&slot.value)
    }

    /// Store `value` as the artifact for `key` under `syntax`, replacing an
    /// artifact already stored for exactly that pair. A full cache first
    /// drops its least recently used entry.
    pub fn insert(&mut self, key: K, syntax: Option<SyntaxCacheKey>, value: V) {
        let hash = FxBuildHasher.hash_one(key.probe());
        let stamp = self.next_stamp();
        // A probe may hold drop glue, so it must end before `key` moves.
        let existing = {
            let probe = key.probe();
            self.slots.find_mut(hash, |slot| {
                slot.syntax == syntax && slot.key.matches(&probe)
            })
        };
        if let Some(slot) = existing {
            slot.value = value;
            slot.last_use = stamp;
            return;
        }
        if self.len() >= CAPACITY {
            self.evict_least_recent();
        }
        self.slots.insert_unique(
            hash,
            Slot {
                hash,
                last_use: stamp,
                key,
                syntax,
                value,
            },
            |slot| slot.hash,
        );
    }
}

impl<K, V, const CAPACITY: usize> Default for PatternCache<K, V, CAPACITY> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct Name(String);

    impl PatternKey for Name {
        type Probe<'a> = &'a str;

        fn probe(&self) -> &str {
            &self.0
        }

        fn matches(&self, probe: &&str) -> bool {
            self.probe() == *probe
        }
    }

    fn name(text: &str) -> Name {
        Name(text.to_owned())
    }

    const TABLE: SyntaxCacheKey = SyntaxCacheKey::Table { id: 8, epoch: 1 };
    const OTHER_TABLE: SyntaxCacheKey = SyntaxCacheKey::Table { id: 16, epoch: 1 };

    fn keys<const N: usize>(cache: &PatternCache<Name, u32, N>) -> Vec<String> {
        let mut keys: Vec<_> = cache.iter().map(|slot| slot.key().0.clone()).collect();
        keys.sort();
        keys
    }

    #[test]
    fn a_hit_compares_the_request_with_its_own_entry_only() {
        let mut cache = PatternCache::<Name, u32, 128>::new();
        let names: Vec<String> = (0..128).map(|n| format!("\\`[a-z]+-{n}")).collect();
        for (value, text) in names.iter().enumerate() {
            cache.insert(name(text), None, value as u32);
        }
        // A cyclic walk over a full cache is the old list's worst case: each
        // hit compared against every entry ahead of it.
        for _ in 0..4 {
            for (value, text) in names.iter().enumerate() {
                assert_eq!(
                    cache.get(&text.as_str(), SyntaxCacheKey::Standard),
                    Some(&(value as u32))
                );
            }
        }
        let lookups = 4 * names.len();
        assert!(
            cache.comparisons <= lookups + lookups / 8,
            "{} key comparisons for {lookups} hits",
            cache.comparisons
        );
        assert_eq!(cache.len(), 128);
    }

    #[test]
    fn a_full_cache_drops_the_least_recently_used_entry() {
        let mut cache = PatternCache::<Name, u32, 3>::new();
        cache.insert(name("a"), None, 1);
        cache.insert(name("b"), None, 2);
        cache.insert(name("c"), None, 3);
        // A hit makes "a" the most recent, so "b" is now the oldest.
        assert_eq!(cache.get(&"a", SyntaxCacheKey::Standard), Some(&1));
        cache.insert(name("d"), None, 4);
        assert_eq!(keys(&cache), ["a", "c", "d"]);
        // A miss is not a use.
        assert_eq!(cache.get(&"b", SyntaxCacheKey::Standard), None);
        cache.insert(name("e"), None, 5);
        assert_eq!(keys(&cache), ["a", "d", "e"]);
    }

    #[test]
    fn a_table_independent_entry_serves_every_table_and_a_dependent_one_only_its_own() {
        let mut cache = PatternCache::<Name, u32, 8>::new();
        cache.insert(name("\\w+"), Some(TABLE), 1);
        cache.insert(name("x"), None, 2);
        assert_eq!(cache.get(&"\\w+", TABLE), Some(&1));
        assert_eq!(cache.get(&"\\w+", OTHER_TABLE), None);
        assert_eq!(cache.get(&"\\w+", SyntaxCacheKey::Standard), None);
        for syntax in [TABLE, OTHER_TABLE, SyntaxCacheKey::Standard] {
            assert_eq!(cache.get(&"x", syntax), Some(&2));
        }
        // The same identity compiled under another table is another entry.
        cache.insert(name("\\w+"), Some(OTHER_TABLE), 3);
        assert_eq!(cache.get(&"\\w+", TABLE), Some(&1));
        assert_eq!(cache.get(&"\\w+", OTHER_TABLE), Some(&3));
        assert_eq!(cache.len(), 3);
    }

    #[test]
    fn storing_an_existing_pair_replaces_its_artifact() {
        // Room to spare, so eviction cannot hide a duplicate entry.
        let mut cache = PatternCache::<Name, u32, 4>::new();
        cache.insert(name("a"), None, 1);
        cache.insert(name("b"), None, 2);
        cache.insert(name("a"), None, 3);
        assert_eq!(keys(&cache), ["a", "b"]);
        assert_eq!(cache.get(&"a", SyntaxCacheKey::Standard), Some(&3));
        // The replacement was a use: "b" is the oldest.
        cache.insert(name("c"), None, 4);
        cache.insert(name("d"), None, 5);
        cache.insert(name("e"), None, 6);
        assert_eq!(keys(&cache), ["a", "c", "d", "e"]);
    }

    #[test]
    fn clearing_drops_every_entry() {
        let mut cache = PatternCache::<Name, u32, 4>::new();
        cache.insert(name("a"), None, 1);
        cache.insert(name("b"), Some(TABLE), 2);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.get(&"a", SyntaxCacheKey::Standard), None);
    }
}
