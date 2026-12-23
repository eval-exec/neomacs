//! Find the next byte that a 256-entry first-byte table accepts.
//!
//! The table alone answers every search. A small set (`[0-9]`) also gets a
//! Teddy searcher, SIMD over one-byte needles, which is several times faster
//! across long stretches without a candidate. Teddy loses on common bytes,
//! where each hit restarts it, and on large sets, where unrelated bytes share
//! its buckets; hence the size limit and the table-only opening of each scan.

use std::cell::{Cell, OnceCell};

use regex_automata::util::prefilter::Prefilter;
use regex_automata::{MatchKind, Span};

/// Bytes tested singly before the table is read in blocks. Under `[a-z]+`
/// the next candidate is usually this close, and a block would be wasted.
const SINGLE_BYTES: usize = 8;

/// Bytes left to the table at the start of each scan that may use Teddy.
const TABLE_BYTES: usize = 32;

/// Largest set given a Teddy searcher: a decimal digit.
const SMALL_SET_LIMIT: usize = 10;

/// Bytes a pattern's table scans cover before Teddy is built. Building costs
/// about what Teddy saves over this distance, several times what compiling a
/// short regexp costs, so patterns used on short strings never pay it.
const BUILD_AFTER_BYTES: usize = 64 * 1024;

/// A 256-entry first-byte accept table paired with the lazy searcher derived
/// from it.
///
/// Pairing the accept bitmap and its [`SmallSetSearcher`] in one type makes it
/// impossible to mutate or replace the accept table without also resetting its
/// lazily built Teddy searcher.
///
/// Threading assumption: part of one evaluator's `CompiledPattern`, like its
/// other lazily derived searchers. The cells are deliberately not `Sync`.
#[derive(Clone, Debug)]
pub struct ByteSetTable {
    accept: [bool; 256],
    searcher: SmallSetSearcher,
}

impl Default for ByteSetTable {
    fn default() -> Self {
        Self::new([false; 256])
    }
}

impl ByteSetTable {
    /// Wrap a frozen 256-entry accept table with a fresh lazy searcher.
    #[inline]
    pub const fn new(accept: [bool; 256]) -> Self {
        Self {
            accept,
            searcher: SmallSetSearcher::new(),
        }
    }

    /// First byte of `hay` that this table admits.
    #[inline(always)]
    pub(super) fn find(&self, hay: &[u8]) -> Option<usize> {
        self.searcher.find(hay, &self.accept)
    }

    #[cfg(test)]
    pub(super) fn uses_teddy(&self) -> bool {
        self.searcher.uses_teddy()
    }
}

impl std::ops::Deref for ByteSetTable {
    type Target = [bool; 256];

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.accept
    }
}

/// The searcher that belongs to one accept table, built by use.
///
/// Always owned inside [`ByteSetTable`] so replacing the table replaces this
/// searcher as well.
///
/// Threading assumption: part of one evaluator's `CompiledPattern`, like its
/// other lazily derived searchers. The cells are deliberately not `Sync`.
#[derive(Clone, Debug, Default)]
struct SmallSetSearcher {
    /// Bytes scanned with the table so far, up to `BUILD_AFTER_BYTES`.
    scanned: Cell<usize>,
    /// `Some(None)`: the set is unsuitable, stay with the table.
    teddy: OnceCell<Option<Prefilter>>,
}

impl SmallSetSearcher {
    const fn new() -> Self {
        Self {
            scanned: Cell::new(0),
            teddy: OnceCell::new(),
        }
    }

    /// First byte of HAY that ACCEPT, this searcher's table, admits.
    #[inline(always)]
    fn find(&self, hay: &[u8], accept: &[bool; 256]) -> Option<usize> {
        // Only this loop is worth inlining into a search: it finds most
        // candidates of a pattern whose first bytes are common.
        for (at, &byte) in hay.iter().take(SINGLE_BYTES).enumerate() {
            if accept[usize::from(byte)] {
                return Some(at);
            }
        }
        let rest = hay.get(SINGLE_BYTES..)?;
        self.find_past_near(rest, accept)
            .map(|at| SINGLE_BYTES + at)
    }

    #[inline(never)]
    fn find_past_near(&self, hay: &[u8], accept: &[bool; 256]) -> Option<usize> {
        let near = hay.len().min(TABLE_BYTES - SINGLE_BYTES);
        if let Some(at) = position_in_blocks(&hay[..near], accept) {
            return Some(at);
        }
        if near == hay.len() {
            return None;
        }
        self.find_far(&hay[near..], accept).map(|at| near + at)
    }

    fn find_far(&self, hay: &[u8], accept: &[bool; 256]) -> Option<usize> {
        let mut from = 0;
        if self.teddy.get().is_none() {
            let scanned = self.scanned.get();
            from = hay.len().min(BUILD_AFTER_BYTES - scanned);
            let found = position_in_blocks(&hay[..from], accept);
            self.scanned.set(scanned + found.unwrap_or(from));
            if found.is_some() || from == hay.len() {
                return found;
            }
        }
        let rest = &hay[from..];
        let found = match self.teddy.get_or_init(|| build(accept)) {
            Some(teddy) => teddy
                .find(rest, Span::from(0..rest.len()))
                .map(|span| span.start),
            None => position_in_blocks(rest, accept),
        };
        found.map(|at| from + at)
    }

    #[cfg(test)]
    fn uses_teddy(&self) -> bool {
        matches!(self.teddy.get(), Some(Some(_)))
    }
}

#[cold]
#[inline(never)]
fn build(accept: &[bool; 256]) -> Option<Prefilter> {
    let needles: Vec<[u8; 1]> = (0..=u8::MAX)
        .filter(|&byte| accept[usize::from(byte)])
        .map(|byte| [byte])
        .collect();
    if needles.is_empty() || needles.len() > SMALL_SET_LIMIT || !teddy_supported() {
        return None;
    }
    let prefilter = Prefilter::new(MatchKind::LeftmostFirst, &needles)?;
    tracing::debug!(
        target: "neovm::regex",
        accepted_bytes = needles.len(),
        "small first-byte set: Teddy"
    );
    Some(prefilter)
}

/// Without these instructions `Prefilter` would fall back to testing a table
/// one byte at a time, which is slower than [`position_in_blocks`].
pub(super) fn teddy_supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    let supported = std::arch::is_x86_feature_detected!("ssse3");
    #[cfg(not(target_arch = "x86_64"))]
    let supported = cfg!(all(target_arch = "aarch64", target_feature = "neon"));
    supported
}

/// First byte of HAY that ACCEPT admits, by table alone. Candidates are far
/// apart where this runs, so eight bytes share one branch.
#[inline]
fn position_in_blocks(hay: &[u8], accept: &[bool; 256]) -> Option<usize> {
    let accepted = |&byte: &u8| accept[usize::from(byte)];
    let (chunks, tail) = hay.as_chunks::<8>();
    for (index, chunk) in chunks.iter().enumerate() {
        if chunk.iter().fold(false, |any, byte| any | accepted(byte)) {
            return Some(index * 8 + chunk.iter().position(accepted)?);
        }
    }
    Some(chunks.len() * 8 + tail.iter().position(accepted)?)
}
