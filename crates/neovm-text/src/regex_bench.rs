//! Narrow engine seam for `benches/regex_engine.rs`.
//!
//! The bench measures the production build of the engine: `test-support`
//! adds per-push and per-candidate probes to the matcher, so the bench gets
//! its own opt-in feature instead. Nothing here is reachable from a default
//! build, and no engine switch is exposed.

use crate::emacs_core::regex_emacs::{
    CompiledPattern, DefaultSyntaxLookup, MatchRegisters, re_match, re_search, re_search_segments,
    regex_compile,
};

/// Byte range of a whole match.
pub type Span = (usize, usize);

/// No search in the bench reads point (`\=`).
const NO_POINT: usize = usize::MAX;

/// A pattern compiled for multibyte text under the standard syntax table.
pub struct BenchPattern(CompiledPattern);

impl BenchPattern {
    /// Compile without the pattern cache.
    ///
    /// # Panics
    /// If `pattern` is not a valid Emacs regexp.
    pub fn compile(pattern: &str, case_fold: bool) -> Self {
        match regex_compile(pattern, false, case_fold) {
            Ok(mut compiled) => {
                compiled.target_multibyte = true;
                Self(compiled)
            }
            Err(error) => panic!("bench pattern {pattern:?} does not compile: {error}"),
        }
    }

    /// First match starting at or after `start`.
    #[inline]
    pub fn search_forward(&self, text: &[u8], start: usize) -> Option<Span> {
        let range = (text.len() - start) as isize;
        let found = re_search(&self.0, text, start, range, &DefaultSyntaxLookup, NO_POINT);
        found.map(whole_match)
    }

    /// Last match starting at or before `start` and ending by it.
    #[inline]
    pub fn search_backward(&self, text: &[u8], start: usize) -> Option<Span> {
        let range = -(start as isize);
        let found = re_search(&self.0, text, start, range, &DefaultSyntaxLookup, NO_POINT);
        found.map(whole_match)
    }

    /// [`Self::search_forward`] over the two halves around a buffer gap.
    #[inline]
    pub fn search_forward_split(
        &self,
        (left, right): (&[u8], &[u8]),
        start: usize,
    ) -> Option<Span> {
        let range = (left.len() + right.len() - start) as isize;
        re_search_segments(
            &self.0,
            left,
            right,
            start,
            range,
            &DefaultSyntaxLookup,
            NO_POINT,
        )
        .map(whole_match)
    }

    /// End of a match starting exactly at `at` and ending by `stop`.
    #[inline]
    pub fn match_at(&self, text: &[u8], at: usize, stop: usize) -> Option<usize> {
        re_match(&self.0, text, at, stop, &DefaultSyntaxLookup, NO_POINT).map(|(end, _)| end)
    }

    /// Clone this pattern with loop fusion disabled (`buffer_sealed = false`),
    /// for cross-checking fused matchers against the plain checked loop.
    pub fn unsealed(&self) -> Self {
        Self(self.0.unsealed())
    }
}

fn whole_match((_, registers): (usize, MatchRegisters)) -> Span {
    (registers.start[0] as usize, registers.end[0] as usize)
}
