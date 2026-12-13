//! GNU's two load-nesting lists, `Vloads_in_progress` (lread.c:237) and
//! `require_nesting_list` (fns.c:3768), as World-wide state (r7 B9 Part 1).
//!
//! Both are process-wide C statics in GNU, so every Lisp thread counts the
//! same entries, and the "Recursive load" / "Recursive `require'" limits fire
//! across threads. Both are cons lists. `Fload` and `Frequire` record the
//! list they saw on entry with `record_unwind_protect` and cons their own
//! entry on top (lread.c:1315, fns.c:3854-3855); unwinding RESTORES that
//! saved list (`record_load_unwind`, lread.c:931; `require_unwind`,
//! fns.c:3771) instead of popping its own entry. When threads interleave,
//! one thread's unwind can therefore drop another thread's live entry, or
//! bring back one that already finished. GNU behaves that way, and
//! [`ConsStack`] keeps it: the stack is immutable and shared, a push conses
//! a new head, and the specpdl saves the old head and restores it.

use std::sync::Arc;

/// An immutable cons list, newest entry first.
///
/// Cloning shares the cells (one reference count), so a specpdl entry can
/// keep the head it saw and restore it later. `Arc`, not `Rc`: the stacks
/// live in the World, and an `Arc` adds no non-`Send` leaf of its own (the
/// `SymId` stack is `Send + Sync`; the `LispString` one is exactly as
/// `Send` as its strings). The count moves only on a load or require.
#[derive(Debug)]
#[doc(hidden)]
pub struct ConsStack<T>(Option<Arc<StackLink<T>>>);

#[derive(Debug)]
struct StackLink<T> {
    car: T,
    cdr: ConsStack<T>,
}

impl<T> Clone for ConsStack<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Default for ConsStack<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> ConsStack<T> {
    /// `Fcons (ENTRY, self)`.
    pub(crate) fn push(&mut self, entry: T) {
        let cdr = std::mem::take(self);
        *self = Self(Some(Arc::new(StackLink { car: entry, cdr })));
    }

    /// The entries, newest first (GNU's list order).
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        let mut next = self.0.as_deref();
        std::iter::from_fn(move || {
            let cell = next?;
            next = cell.cdr.0.as_deref();
            Some(&cell.car)
        })
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Empty the list (GNU's `Vloads_in_progress = Qnil`, lread.c:5528).
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether SELF and OTHER are the same list (the same head cell).
    #[cfg(test)]
    pub(crate) fn same_list(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl<T: Clone> ConsStack<T> {
    /// The entries oldest first: the order the dump image and the older
    /// `Vec` accessors used.
    pub(crate) fn to_oldest_first(&self) -> Vec<T> {
        let mut entries: Vec<T> = self.iter().cloned().collect();
        entries.reverse();
        entries
    }

    /// The list whose entries, oldest first, are ENTRIES.
    pub(crate) fn from_oldest_first(entries: impl IntoIterator<Item = T>) -> Self {
        let mut stack = Self::default();
        for entry in entries {
            stack.push(entry);
        }
        stack
    }
}

impl<T> Drop for ConsStack<T> {
    // Unlink iteratively so a long list cannot overflow the stack on drop.
    fn drop(&mut self) {
        let mut next = self.0.take();
        while let Some(cell) = next {
            match Arc::try_unwrap(cell) {
                Ok(mut cell) => next = cell.cdr.0.take(),
                Err(_) => break,
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/load_nesting_test.rs"]
mod tests;
