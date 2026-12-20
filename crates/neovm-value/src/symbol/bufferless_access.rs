//! Compile-time guardrail for buffer-blind variable reads.
//!
//! In GNU Emacs (`src/data.c:2245-2315`, `Fmake_local_variable`), every
//! non-constant variable except `DEFVAR_KBOARD` terminal-local variables
//! (`KBOARD_OBJFWDP`) can hold a buffer-local binding. GNU Emacs's C
//! `set-buffer` eagerly swaps localized bindings into C globals (`Vfoo`), so
//! C code reading `Vfoo` always observes the current buffer's binding.
//!
//! To support multithreaded Elisp, Neomacs keeps buffer-local bindings on
//! `Buffer` and canonical/default storage on `Obarray`. A buffer-blind read
//! on `VariableView` or `EditVariableRead` therefore silently skips
//! `setq-local` bindings.
//!
//! All bufferless variable reads take a [`BufferlessAccess`] variant so the
//! compiler flags every buffer-blind read and requires each site to name why
//! omitting a buffer is semantically valid. Sites reading a `DEFVAR_LISP`,
//! `DEFVAR_BOOL`, `DEFVAR_INT`, or `DEFVAR_PER_BUFFER` control variable with
//! a buffer in scope should use `value_in_buffer` instead.
//!
//! There is deliberately no variant for `DEFVAR_KBOARD` variables: GNU C code
//! reads them as `KVAR (current_kboard, ...)`, the input keyboard, which is
//! not the selected frame's keyboard that a variable read resolves through.
//! Rust code reads them with `Context::kvar` on an explicit keyboard handle.

/// Why a variable read intentionally omits a [`Buffer`](crate::value::buffer_vocab::BufferLocalView).
///
/// Mirrors [`super::CanonicalAccess`]: every buffer-blind read names why
/// bypassing buffer-local bindings is right at its site, and the compiler
/// rejects unannotated bufferless reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BufferlessAccess {
    /// Caller intentionally wants the global/default binding (GNU
    /// `Fdefault_value`), or is falling back to the default after an already-
    /// checked buffer-local binding was absent.
    ExplicitDefault,
    /// Process-global, evaluator-internal, or frame-chrome state where no
    /// window buffer applies on this path (e.g. `overriding-plist-environment`
    /// dynamic overlay, `features`, `obarray` proxy identity, GC pacing, or
    /// frame-level layout metrics).
    ProcessOrFrameGlobal,
    /// Stateless read path with no active buffer in scope (e.g. bufferless
    /// Lisp reader / CCL execution / top-level state reset).
    NoBufferInScope,
    /// Unit tests inspecting default/owner storage directly without a buffer.
    #[cfg(any(test, feature = "test-support"))]
    Test,
}
