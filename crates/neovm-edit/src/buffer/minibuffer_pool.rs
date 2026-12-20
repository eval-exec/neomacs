//! GNU `minibuf.c`'s `Vminibuffer_list`: the buffer serving each
//! minibuffer depth.
//!
//! GNU decides "is this a minibuffer" by identity against this list
//! (`Fminibufferp`'s `Fmemq`, `minibuf.c:418-421`), never by name. A buffer
//! named ` *Minibuf-1*` that the pool has not adopted is an ordinary buffer,
//! and a pooled minibuffer stays one after `rename-buffer`. The pool records
//! [`BufferId`]s, which the buffer manager never reuses, so a killed slot is
//! recognised as dead rather than aliasing a later buffer.

use super::BufferId;

/// A minibuffer nesting depth: GNU `minibuf_level` and the index into
/// `Vminibuffer_list`. Depth 0 is the inactive minibuffer ` *Minibuf-0*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MinibufferDepth(usize);

impl MinibufferDepth {
    /// The inactive minibuffer, ` *Minibuf-0*` (GNU `get_minibuffer (0)`).
    pub const INACTIVE: Self = Self(0);

    #[inline]
    pub const fn new(depth: usize) -> Self {
        Self(depth)
    }

    #[inline]
    pub const fn get(self) -> usize {
        self.0
    }

    /// The name GNU `get_minibuffer` gives a new buffer at this depth
    /// (`" *Minibuf-%d*"`, `minibuf.c:1049`).
    pub fn buffer_name(self) -> String {
        format!(" *Minibuf-{}*", self.0)
    }
}

/// A buffer the pool holds at a depth. Only the buffer manager's pool
/// methods construct one, so holding it proves the buffer was a pool member
/// when it was handed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PooledMinibuffer {
    depth: MinibufferDepth,
    buffer: BufferId,
}

impl PooledMinibuffer {
    #[inline]
    pub(crate) const fn new(depth: MinibufferDepth, buffer: BufferId) -> Self {
        Self { depth, buffer }
    }

    /// A handle for minibuffer-stack tests that run without a buffer
    /// manager. It does not make BUFFER a pool member.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn for_test(depth: MinibufferDepth, buffer: BufferId) -> Self {
        Self::new(depth, buffer)
    }

    #[inline]
    pub const fn depth(self) -> MinibufferDepth {
        self.depth
    }

    #[inline]
    pub const fn buffer(self) -> BufferId {
        self.buffer
    }
}

/// How GNU `get_minibuffer` (`minibuf.c:1031-1066`) obtained its buffer.
/// The two arms differ in what the caller owes: GNU resets only a buffer it
/// reuses from the slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "a reused minibuffer must be reset before activation"]
pub enum MinibufferAcquisition {
    /// The slot already held this live buffer. GNU then runs
    /// `delete_all_overlays` and `reset_buffer` on it.
    Reused(PooledMinibuffer),
    /// The slot was empty or held a killed buffer. The buffer named for the
    /// depth was looked up or created (`Fget_buffer_create`) and installed.
    Installed(PooledMinibuffer),
}

impl MinibufferAcquisition {
    #[inline]
    pub const fn minibuffer(self) -> PooledMinibuffer {
        match self {
            Self::Reused(minibuffer) | Self::Installed(minibuffer) => minibuffer,
        }
    }
}

/// The slots of `Vminibuffer_list`, indexed by [`MinibufferDepth`].
///
/// A slot may name a killed buffer: GNU keeps such a buffer in the list
/// (so `minibufferp` still answers t for it) until `get_minibuffer` replaces
/// it.
#[derive(Clone, Debug, Default)]
pub(crate) struct MinibufferPool {
    slots: Vec<Option<BufferId>>,
}

impl MinibufferPool {
    /// `(nth DEPTH Vminibuffer_list)`, live or not.
    #[inline]
    pub(crate) fn slot(&self, depth: MinibufferDepth) -> Option<BufferId> {
        self.slots.get(depth.get()).copied().flatten()
    }

    /// Install BUFFER at DEPTH (GNU `XSETCAR (tail, buf)`), growing the list
    /// as `nconc2` does.
    pub(crate) fn install(&mut self, depth: MinibufferDepth, buffer: BufferId) -> PooledMinibuffer {
        let index = depth.get();
        if self.slots.len() <= index {
            self.slots.resize(index + 1, None);
        }
        self.slots[index] = Some(buffer);
        PooledMinibuffer::new(depth, buffer)
    }

    /// GNU `this_minibuffer_depth` (`src/minibuf.c:457-470`): the first depth
    /// in `1..=innermost` whose slot holds BUFFER. Slot 0 is never searched.
    pub(crate) fn active_depth_of(
        &self,
        buffer: BufferId,
        innermost: MinibufferDepth,
    ) -> Option<MinibufferDepth> {
        self.slots
            .iter()
            .enumerate()
            .take(innermost.get().saturating_add(1))
            .skip(1)
            .find(|(_, slot)| **slot == Some(buffer))
            .map(|(index, _)| MinibufferDepth::new(index))
    }

    /// The depth whose slot holds BUFFER (`Fmemq` on `Vminibuffer_list`).
    pub(crate) fn depth_of(&self, buffer: BufferId) -> Option<MinibufferDepth> {
        self.slots
            .iter()
            .position(|slot| *slot == Some(buffer))
            .map(MinibufferDepth::new)
    }
}

#[cfg(test)]
#[path = "minibuffer_pool/tests/minibuffer_pool_test.rs"]
mod tests;
