//! The native-stack guard of compiled Lisp: GNU `setup_frame`'s
//! `error ("Bytecode stack overflow")` (src/bytecode.c:514-515) for the stack
//! JIT leaves recurse on.
//!
//! GNU byte code keeps its frames on a bytecode stack of its own (512K words,
//! `BC_STACK_SIZE`, src/bytecode.c:337), so a deep byte-compiled recursion
//! under a raised `max-lisp-eval-depth` ends in that error. Compiled leaves
//! here recurse on the thread's native stack, while the Tier-0 interpreter
//! and the tree walker probe it and continue on a fresh stacker segment.
//! Nothing bounded a leaf-to-leaf recursion but `max-lisp-eval-depth`, so
//! past a few hundred thousand levels the process died of SIGSEGV.
//!
//! The guard is one field, [`Context::jit_stack_limit`]: the lowest address a
//! compiled leaf's caller-owned result slot may sit at when the leaf is
//! entered. A leaf whose body can re-enter Lisp compares its `out` pointer
//! against it in its entry block (`jit::compile::stack_guard`) -- one compare
//! with a memory operand and a branch, since `out` is a word of the calling
//! frame -- and below it calls `neovm_jit_stack_check`, which measures the
//! real stack ([`native_stack_exhausted`]).  Running out of native stack
//! answers `STATUS_STACK_FALLBACK`: the call is re-run on the Tier-0
//! interpreter, whose probes grow fresh stacker segments, so the
//! bytecode-stack accounting -- not the OS stack limit -- decides where
//! GNU's error is raised.  (GNU's frames live on `bc->stack`,
//! src/bytecode.c:337, and its native stack does not grow per Lisp level, so
//! a small hard `RLIMIT_STACK` must not shorten the recursion.)  A limit
//! naming another segment than the one running lets the leaf run (the code
//! runs on a stack segment below the one the limit names).
//!
//! The limit follows the stack segment the thread runs on:
//! [`Context::setup_thread_locals`] sets it for the thread's own stack, and
//! the stacker probes that switch segments ([`maybe_grow_tracking_jit_limit`])
//! point it at the new segment for the callback's duration and restore it
//! after, on unwinds too. A segment the limit does not know sits either below
//! it (every guarded entry takes the measuring slow path, which is exact) or
//! above it (no guard there: the state before this module, never a false
//! signal).
//!
//! Everything above trusts stacker's idea of where a segment ends, and for
//! the process's main thread (the batch and `-nw` evaluator) that is glibc's
//! `pthread_getattr_np`: the lower of the `RLIMIT_STACK` bound and the end of
//! the mapping below the stack. The kernel stops the stack `stack_guard_gap`
//! (1 MiB) short of that mapping, which glibc does not count, so the
//! editor's `RLIMIT_STACK` must never promise more stack than the address
//! space holds -- [`raise_main_stack_rlimit`] keeps that true.

use super::Context;

/// Native stack a compiled leaf that can re-enter Lisp must find below its
/// caller's frame; below it the entry guard hands the call back to the
/// Tier-0 interpreter (`STATUS_STACK_FALLBACK`). It covers the Rust frames
/// between one leaf entry and the next guard (the leaf's own frame, the call
/// shims, a builtin, the guard's stack measurement) and the Tier-0
/// interpreter's and tree walker's own red zone, whose probes switch
/// segments only below 128 KiB.
pub(crate) const JIT_STACK_RED_ZONE: usize = 1024 * 1024;

/// Per-Context adaptation of the sampled native-stack probes.
///
/// The probes run at sampled Lisp depths (every 16 levels today), so the
/// stack consumed between two probes is what the red zone must cover.
/// Debug frames are large enough that one interval can exceed a fixed
/// 128 KiB red zone: the sample sees too much room left, the next interval
/// crosses the kernel/Rust guard page, and the process dies of SIGSEGV or
/// SIGABRT with no Lisp error (ruling 1, 2026-11-08).  Each probe therefore
/// measures the remaining stack; the delta since the previous probe is the
/// interval's consumption.  Frame sizes do not change across stacker
/// segments, so a switch keeps the last measurement (the delta computed on
/// the fresh segment is zero).  The effective reserve is the larger of the
/// site's red zone and [`JIT_STACK_RED_ZONE`] -- a compiled leaf can be
/// entered between two samples and its own entry guard falls back below
/// that threshold, so the sampled probe must grow before it -- plus
/// twice the measured consumption.  The growth segment is sized to hold the
/// following interval and at least twice the reserve, so a probe on a fresh
/// segment always proceeds instead of growing on every sample.  State lives
/// on the Context: no new TLS.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct NativeStackProbe {
    /// Remaining stack measured at the previous probe; 0 before the first,
    /// so the first delta is zero.
    last_remaining: usize,
    /// Stack consumed by the most recent measured inter-probe interval.
    interval_consumption: usize,
}

/// Words of [`Context::jit_stack_scratch`]: an entry's parameters after the
/// vmctx, the memory ABI's three (`args`, `out`, `sidecar`) or the register
/// ABI's `aux` and up to six arguments.
pub(crate) const JIT_STACK_SCRATCH_WORDS: usize = 7;

/// The [`Context::jit_stack_limit`] for the stack segment the calling thread
/// runs on now: the segment's low end plus [`JIT_STACK_RED_ZONE`], or 0 when
/// stacker cannot tell the segment's bounds (no guard; never a false signal).
#[inline(never)]
pub(crate) fn jit_stack_limit_here() -> usize {
    let Some(remaining) = stacker::remaining_stack() else {
        return 0;
    };
    let marker = 0u8;
    // An address in this frame: `remaining` was measured a few words away.
    let sp = std::hint::black_box(core::ptr::addr_of!(marker)) as usize;
    sp.saturating_sub(remaining)
        .saturating_add(JIT_STACK_RED_ZONE)
}

/// Whether the native stack left on the current segment is below
/// [`JIT_STACK_RED_ZONE`]: the exact test behind a compiled leaf's entry
/// guard. Unknown bounds answer `false`.
pub(crate) fn native_stack_exhausted() -> bool {
    stacker::remaining_stack().is_some_and(|remaining| remaining < JIT_STACK_RED_ZONE)
}

/// `stacker::maybe_grow(red_zone, segment, ..)` over `owner`, keeping the
/// Context's `jit_stack_limit` (reached through `limit`) on the segment the
/// callback runs on, and adapting the effective reserve to the stack the
/// sampled probes actually consume between calls (see [`NativeStackProbe`]).
#[inline(always)]
pub(crate) fn maybe_grow_tracking_jit_limit<T: ?Sized, R>(
    owner: &mut T,
    limit: fn(&mut T) -> &mut usize,
    probe: fn(&mut T) -> &mut NativeStackProbe,
    red_zone: usize,
    segment: usize,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    match stacker::remaining_stack() {
        Some(remaining) => {
            let (reserve, grow_segment) = {
                let probe = probe(owner);
                let consumed = probe.last_remaining.saturating_sub(remaining);
                if consumed != 0 {
                    probe.interval_consumption = consumed;
                }
                probe.last_remaining = remaining;
                // The reserve must also stay above the *compiled leaf* entry
                // guard's threshold ([`JIT_STACK_RED_ZONE`]): a recursion
                // that enters compiled leaves between two samples would
                // otherwise meet that guard's error before this probe grows.
                // The growth segment must hold the interval that follows the
                // probe: size it from the measured consumption when that is
                // larger than the site's default (debug frames can consume
                // megabytes between samples), and keep it at least twice the
                // reserve so the body proceeds on a fresh segment.
                let base = red_zone.max(JIT_STACK_RED_ZONE);
                let reserve = base.saturating_add(probe.interval_consumption.saturating_mul(2));
                let grow_segment = segment
                    .max(probe.interval_consumption.saturating_mul(4))
                    .max(reserve.saturating_mul(2));
                (reserve, grow_segment)
            };
            if remaining >= reserve {
                f(owner)
            } else {
                grow_tracking_jit_limit(owner, limit, grow_segment, f)
            }
        }
        _ => grow_tracking_jit_limit(owner, limit, segment, f),
    }
}

/// The growing branch of [`maybe_grow_tracking_jit_limit`]: run `f` on a
/// fresh `segment`-byte stack with the limit naming it, then restore the
/// caller's limit -- after an unwind as well, since a limit left on a freed
/// segment below this stack would disable the guard here.
#[cold]
#[inline(never)]
pub(crate) fn grow_tracking_jit_limit<T: ?Sized, R>(
    owner: &mut T,
    limit: fn(&mut T) -> &mut usize,
    segment: usize,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    let saved = *limit(owner);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stacker::grow(segment, || {
            *limit(owner) = jit_stack_limit_here();
            f(owner)
        })
    }));
    *limit(owner) = saved;
    result.unwrap_or_else(|payload| std::panic::resume_unwind(payload))
}

/// Raise `RLIMIT_STACK` toward `target` bytes -- the room the main thread's
/// stack may grow into -- but never past what the address space below that
/// stack holds, and never lower it. Call it on the main thread before
/// anything asks stacker about the stack (its answer is cached per thread).
///
/// The kernel reserves room below the main stack for the `RLIMIT_STACK` in
/// force at exec (at least 128 MiB, guard gap included) and places the
/// mappings below that. With address-space randomization, the randomization
/// pad usually adds gigabytes to it; without (gdb, rr, `setarch -R`, a
/// shell under `ADDR_NO_RANDOMIZE`) it is exactly the reserve, so a limit
/// raised to 128 MiB after exec is 1 MiB more than the stack can ever get:
/// it stops `stack_guard_gap` above the mapping below (the kernel's
/// `expand_downwards`), while glibc's `pthread_getattr_np` -- stacker's
/// source -- bounds the main stack by that mapping's end. The native-stack
/// guard and stacker's probes then place their red zones in addresses that
/// are not stack, and a deep recursion dies of SIGSEGV instead of
/// signalling.
///
/// Capped by the room the kernel really leaves, the limit is the binding
/// bound, which glibc reads exactly: stacker, the guard and the kernel agree
/// on where the stack ends. Later mappings cannot shrink that room: the
/// kernel places them below its `mmap_base`, where the dynamic loader,
/// mapped first, already ends.
#[cfg(unix)]
pub fn raise_main_stack_rlimit(target: usize) {
    // SAFETY: plain libc calls with a valid out-pointer.
    unsafe {
        let mut rlim = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        if libc::getrlimit(libc::RLIMIT_STACK, rlim.as_mut_ptr()) != 0 {
            return;
        }
        let mut rlim = rlim.assume_init();
        let target = target as libc::rlim_t;
        if rlim.rlim_cur >= target {
            return;
        }
        let page = libc::sysconf(libc::_SC_PAGESIZE).max(1) as libc::rlim_t;
        let mut want = target.min(rlim.rlim_max);
        if let Some(room) = main_stack_room(page as usize) {
            want = want.min(room as libc::rlim_t);
        }
        want -= want % page;
        if want > rlim.rlim_cur {
            rlim.rlim_cur = want;
            let _ = libc::setrlimit(libc::RLIMIT_STACK, &rlim);
        }
    }
}

/// The most the main stack's mapping can span: see
/// [`main_stack_room_in`]. `None` where `/proc` cannot tell.
#[cfg(target_os = "linux")]
fn main_stack_room(page: usize) -> Option<usize> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    main_stack_room_in(&maps, stack_guard_gap_in(&cmdline, page))
}

#[cfg(all(unix, not(target_os = "linux")))]
fn main_stack_room(_page: usize) -> Option<usize> {
    None
}

/// The most the `[stack]` mapping of `maps` (`/proc/self/maps` text) can
/// span: from its end down to `guard_gap` above the highest mapping below
/// it, the lowest start the kernel lets the stack grow to. `None` without a
/// `[stack]` line.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn main_stack_room_in(maps: &str, guard_gap: usize) -> Option<usize> {
    let range = |line: &str| {
        let (lo, hi) = line.split_whitespace().next()?.split_once('-')?;
        Some((
            usize::from_str_radix(lo, 16).ok()?,
            usize::from_str_radix(hi, 16).ok()?,
        ))
    };
    let (stack_lo, stack_hi) = maps
        .lines()
        .filter(|line| line.trim_end().ends_with("[stack]"))
        .find_map(range)?;
    let below = maps
        .lines()
        .filter_map(range)
        .filter(|&(_, hi)| hi <= stack_lo)
        .map(|(_, hi)| hi)
        .max()
        .unwrap_or(0);
    stack_hi.checked_sub(below.checked_add(guard_gap)?)
}

/// The kernel's `stack_guard_gap` in bytes: the `stack_guard_gap=` boot
/// parameter (pages) of `cmdline` (`/proc/cmdline` text) when it is a plain
/// number, else the kernel's default of 256 pages.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn stack_guard_gap_in(cmdline: &str, page: usize) -> usize {
    let pages = cmdline
        .split_whitespace()
        .filter_map(|arg| arg.strip_prefix("stack_guard_gap="))
        .last()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(256);
    pages.saturating_mul(page)
}

impl Context {
    /// Point [`Self::jit_stack_limit`] at the stack segment the calling
    /// thread runs on now (see the module docs).
    #[doc(hidden)]
    pub fn refresh_jit_stack_limit(&mut self) {
        self.jit_stack_limit = jit_stack_limit_here();
    }

    /// The field [`maybe_grow_tracking_jit_limit`] keeps on the segment.
    #[doc(hidden)]
    pub fn jit_stack_limit_mut(&mut self) -> &mut usize {
        &mut self.jit_stack_limit
    }

    /// The adaptive probe state [`maybe_grow_tracking_jit_limit`] measures
    /// the inter-probe stack consumption into (see [`NativeStackProbe`]).
    #[doc(hidden)]
    pub(crate) fn native_stack_probe_mut(&mut self) -> &mut NativeStackProbe {
        &mut self.native_stack_probe
    }
}

#[cfg(test)]
#[path = "tests/native_stack_test.rs"]
mod tests;
