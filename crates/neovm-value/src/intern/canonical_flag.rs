//! Canonical bit published beside the symbol registry for collector checks.
//!
//! `is_canonical_id_for_gc` used to take a recursive registry read on every
//! thread-local miss. The permanent-owner scan visits symbol children from a
//! thread whose cache is cold, so that miss was the common case
//! (`permanent_child_needs_trace`).
//!
//! A [`PublicationSection`] is a seqlock around the bit table. [`begin`] makes
//! the counter odd. The writer stores bits, then [`PublicationSection::finish`]
//! (or drop) makes it even. Chunks are never freed and the directory only
//! grows, so a reader is an Acquire load of the directory plus the sequence
//! check. It does not touch a lock word. An open or torn section returns
//! `None`, and the caller falls back to the recursive registry read.
//!
//! This module is a child of `canonical_index`. [`begin`] and
//! [`PublicationSection::store`] are visible only there, so another intern
//! module cannot open a section and publish a bit the name map does not own.

use super::super::SymId;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU64, Ordering};

const CHUNK_LEN: usize = 4096;
const PAGE_LEN: usize = 1024;
const DIR_LEN: usize = 1024;

/// Directory coverage must include every `SymId`. The bound is the width of
/// `SymId`'s integer field, so widening that field fails this assert.
const fn sym_id_last_index() -> u128 {
    let sample = SymId(0);
    // `as` is const. `From::from` is not a stable const trait on this toolchain.
    // Parentheses keep the complement on SymId's integer, then zero-extend.
    (!sample.0) as u128
}

const _: () =
    assert!((DIR_LEN as u128) * (PAGE_LEN as u128) * (CHUNK_LEN as u128) > sym_id_last_index());

/// Whether this registry publishes into the process-global bit table.
///
/// Test-local registries reuse the same low ids and must not write the table
/// the collector reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::intern::canonical_index) enum CanonicalPublication {
    Global,
    Local,
}

struct Chunk {
    flags: [AtomicU8; CHUNK_LEN],
}

impl Chunk {
    fn new() -> Self {
        Self {
            flags: std::array::from_fn(|_| AtomicU8::new(0)),
        }
    }
}

struct Page {
    chunks: [AtomicPtr<Chunk>; PAGE_LEN],
}

impl Page {
    fn new() -> Self {
        Self {
            chunks: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
        }
    }
}

/// Two-level directory. A null slot is unpublished. A published slot points at
/// a leaked page or chunk and is never cleared.
static DIRECTORY: [AtomicPtr<Page>; DIR_LEN] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; DIR_LEN];

/// Sequence word and the sticky poison flag, isolated from neighboring statics.
///
/// 128 bytes covers the adjacent-line prefetcher on x86. Readers already load
/// the sequence; poison sits on that same line.
#[repr(align(128))]
struct PublishControl {
    seq: AtomicU64,
    poisoned: AtomicBool,
}

/// Counts armed global sections in test builds, so the dump restore can
/// assert that it publishes its whole batch in one section.
#[cfg(test)]
static SECTIONS_OPENED: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
pub(in crate::intern) fn publication_sections_opened_for_test() -> u64 {
    SECTIONS_OPENED.load(Ordering::Relaxed)
}

fn publish_control() -> &'static PublishControl {
    static CONTROL: PublishControl = PublishControl {
        seq: AtomicU64::new(0),
        poisoned: AtomicBool::new(false),
    };
    &CONTROL
}

/// An open publication section.
///
/// Drop closes the section without storing a bit, so a missing [`Self::finish`]
/// cannot leave the counter odd. [`Self::finish`] stores nothing by itself:
/// [`Self::store`] writes the bits, then finish publishes them. A consumed
/// section does not close again.
///
/// [`Drop`] during a panic that STARTED inside the section sets a sticky
/// poison flag (std's `poison::Flag` rule: a pre-existing unwind on the thread
/// is not this section's fault). [`Self::finish`] never poisons: a normal
/// close inside an unrelated unwind is still a consistent publication. Later
/// [`published`] reads return `None` and fall back to the registry, including
/// after a later section closes the counter.
#[must_use = "close the canonical publication section; dropping it closes the counter without an extra bit store"]
pub(in crate::intern::canonical_index) struct PublicationSection {
    armed: bool,
    panicking_at_begin: bool,
}

impl PublicationSection {
    pub(in crate::intern::canonical_index) fn store(&self, id: SymId, canonical: bool) {
        if self.armed {
            write_bit(id, canonical);
        }
    }

    /// Publish one restore's slots: the appended span at the end of the spine
    /// plus the ids reused from the free list (normally none), with the
    /// current chunk cached so the page/chunk lookup happens once per run
    /// instead of once per bit.
    pub(in crate::intern::canonical_index) fn store_restored(
        &self,
        symbols: &[super::super::SymbolSlot],
        start: usize,
        reused: &[SymId],
    ) {
        if !self.armed {
            return;
        }
        let mut cached: Option<(usize, &'static Chunk)> = None;
        let mut store = |index: usize, canonical: bool| {
            let chunk_index = index / CHUNK_LEN;
            let chunk = match cached {
                Some((cached_index, chunk)) if cached_index == chunk_index => chunk,
                _ => {
                    let chunk = chunk_for(chunk_index);
                    cached = Some((chunk_index, chunk));
                    chunk
                }
            };
            chunk.flags[index % CHUNK_LEN].store(u8::from(canonical), Ordering::Release);
        };
        for (index, slot) in symbols.iter().enumerate().skip(start) {
            if slot.state == super::super::SymbolSlotState::Live {
                store(index, slot.canonical.get());
            }
        }
        for &id in reused {
            if let Some(slot) = symbols.get(id.0 as usize)
                && slot.state == super::super::SymbolSlotState::Live
            {
                store(id.0 as usize, slot.canonical.get());
            }
        }
    }

    /// Abandon a section that never published a complete set: set the sticky
    /// poison so every later read falls back to the registry answer, then
    /// close the counter. The registry is the correct (slower) answer.
    pub(in crate::intern::canonical_index) fn abandon_and_poison(mut self) {
        if !self.armed {
            return;
        }
        publish_control().poisoned.store(true, Ordering::Release);
        self.close(false);
    }

    pub(in crate::intern::canonical_index) fn finish(mut self) {
        self.close(false);
    }

    /// `poison_new_panic` is true only from [`Drop`]: poison when the thread
    /// started panicking inside this section, not when it already was.
    fn close(&mut self, poison_new_panic: bool) {
        if !self.armed {
            return;
        }
        if poison_new_panic && !self.panicking_at_begin && std::thread::panicking() {
            // Release before the closing sequence bump, so a reader that
            // observes the even counter also observes the poison flag.
            publish_control().poisoned.store(true, Ordering::Release);
        }
        std::sync::atomic::fence(Ordering::Release);
        let prev = publish_control().seq.fetch_add(1, Ordering::Release);
        debug_assert_eq!(prev & 1, 1, "canonical publication section was not open");
        self.armed = false;
    }
}

impl Drop for PublicationSection {
    fn drop(&mut self) {
        self.close(true);
    }
}

/// Open a publication section when `publication` is [`CanonicalPublication::Global`].
///
/// A local registry receives an unarmed token: it still has to finish the
/// token, and it does not touch the process-global counter. A poisoned
/// process also receives an unarmed token, so a later section cannot publish
/// a bit the failed section left inconsistent.
pub(in crate::intern::canonical_index) fn begin(
    publication: CanonicalPublication,
) -> PublicationSection {
    let panicking_at_begin = std::thread::panicking();
    if publish_control().poisoned.load(Ordering::Acquire) {
        return PublicationSection {
            armed: false,
            panicking_at_begin,
        };
    }
    match publication {
        CanonicalPublication::Local => PublicationSection {
            armed: false,
            panicking_at_begin,
        },
        CanonicalPublication::Global => {
            let prev = publish_control().seq.fetch_add(1, Ordering::Relaxed);
            debug_assert_eq!(prev & 1, 0, "canonical publication sections must not nest");
            #[cfg(test)]
            SECTIONS_OPENED.fetch_add(1, Ordering::Relaxed);
            std::sync::atomic::fence(Ordering::Release);
            PublicationSection {
                armed: true,
                panicking_at_begin,
            }
        }
    }
}

/// `Some` when `id` falls inside a published chunk and no section is open.
/// `None` when the caller must use the recursive registry read.
#[inline]
pub(in crate::intern) fn published(id: SymId) -> Option<bool> {
    let control = publish_control();
    if control.poisoned.load(Ordering::Acquire) {
        return None;
    }
    let start = control.seq.load(Ordering::Acquire);
    if start & 1 != 0 {
        return None;
    }
    let index = id.0 as usize;
    let chunk_index = index / CHUNK_LEN;
    let page_ptr = DIRECTORY[chunk_index / PAGE_LEN].load(Ordering::Acquire);
    // SAFETY: null yields None. A non-null slot was Release-stored from a
    // leaked, fully initialized `Page` and is never freed or mutated except
    // through its atomic chunk slots. Writers install a page only while a
    // section is open, under the registry write guard.
    let page = unsafe { page_ptr.as_ref() }?;
    let chunk_ptr = page.chunks[chunk_index % PAGE_LEN].load(Ordering::Acquire);
    // SAFETY: same publication rule as `page`. A non-null chunk is a leaked
    // `Chunk` of atomic bytes, never freed.
    let chunk = unsafe { chunk_ptr.as_ref() }?;
    let is_canonical = chunk.flags[index % CHUNK_LEN].load(Ordering::Acquire) != 0;
    let end = control.seq.load(Ordering::Acquire);
    if start != end || control.poisoned.load(Ordering::Acquire) {
        return None;
    }
    Some(is_canonical)
}

/// Seqlock-guarded batch reader for hot collector scans (e.g., first-partition
/// permanent-owner promotion).
///
/// Captures `seq` and `DIRECTORY[0]` once before scanning a veclike or mapped
/// cons range, reads `chunk.flags[idx & (CHUNK_LEN - 1)]` directly per symbol
/// without repeating the sequence/poison loads, and requires the caller to
/// verify [`Self::is_consistent`] after the scan (re-checking via
/// [`published`] if a concurrent publication ran during the batch).
pub(crate) struct CanonicalBatchSnapshot {
    start_seq: u64,
    page0: &'static Page,
}

impl CanonicalBatchSnapshot {
    #[inline]
    pub(crate) fn try_begin() -> Option<Self> {
        let control = publish_control();
        if control.poisoned.load(Ordering::Acquire) {
            return None;
        }
        let start_seq = control.seq.load(Ordering::Acquire);
        if start_seq & 1 != 0 {
            return None;
        }
        let page0_ptr = DIRECTORY[0].load(Ordering::Acquire);
        // SAFETY: non-null directory slots point to leaked, immutable `Page`s.
        let page0 = unsafe { page0_ptr.as_ref() }?;
        Some(Self { start_seq, page0 })
    }

    /// Read a symbol's published canonical bit using the cached `page0`.
    /// Callers MUST confirm [`Self::is_consistent`] before trusting `Some`.
    #[inline(always)]
    pub(crate) fn is_canonical_speculative(&self, id: SymId) -> Option<bool> {
        let index = id.0 as usize;
        let chunk_index = index / CHUNK_LEN;
        if chunk_index >= PAGE_LEN {
            return None;
        }
        let chunk_ptr = self.page0.chunks[chunk_index].load(Ordering::Acquire);
        // SAFETY: non-null chunk slots point to leaked `Chunk`s of atomic bytes.
        let chunk = unsafe { chunk_ptr.as_ref() }?;
        Some(chunk.flags[index % CHUNK_LEN].load(Ordering::Relaxed) != 0)
    }

    #[inline(always)]
    pub(crate) fn is_consistent(&self) -> bool {
        let control = publish_control();
        std::sync::atomic::fence(Ordering::Acquire);
        control.seq.load(Ordering::Acquire) == self.start_seq
            && !control.poisoned.load(Ordering::Acquire)
    }
}

/// Install the page and chunk on first use, then Release-store the bit.
///
/// Call only while a global section is open and the registry write guard is
/// held. Pages and chunks are leaked; the directory only grows.
fn write_bit(id: SymId, canonical: bool) {
    let index = id.0 as usize;
    chunk_for(index / CHUNK_LEN).flags[index % CHUNK_LEN]
        .store(u8::from(canonical), Ordering::Release);
}

/// Install the page/chunk for `chunk_index` on first use and return it.
///
/// Call only while a global section is open and the registry write guard is
/// held. Pages and chunks are leaked; the directory only grows.
fn chunk_for(chunk_index: usize) -> &'static Chunk {
    let page = page(chunk_index / PAGE_LEN);
    let slot = &page.chunks[chunk_index % PAGE_LEN];
    let existing = slot.load(Ordering::Acquire);
    // SAFETY: as in `published`. The writer is the sole installer.
    if let Some(chunk) = unsafe { existing.as_ref() } {
        chunk
    } else {
        let created: &'static Chunk = Box::leak(Box::new(Chunk::new()));
        slot.store(std::ptr::from_ref(created).cast_mut(), Ordering::Release);
        created
    }
}

fn page(page_index: usize) -> &'static Page {
    let slot = &DIRECTORY[page_index];
    let existing = slot.load(Ordering::Acquire);
    // SAFETY: as in `published`.
    if let Some(page) = unsafe { existing.as_ref() } {
        return page;
    }
    let created: &'static Page = Box::leak(Box::new(Page::new()));
    slot.store(std::ptr::from_ref(created).cast_mut(), Ordering::Release);
    created
}
