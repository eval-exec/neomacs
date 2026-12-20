//! Native Lisp declarations owned by GNU `src/sqlite.c`'s mirror.

use super::*;
use neovm_eval::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

// Keep declarations in GNU `syms_of_sqlite` order.  Item-level feature gates
// leave only GNU's two capability probes when the backend is omitted.
neovm_eval::emacs_core::subr::define_subrs! {
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-open",
        NativeFn::ContextSlice(open_slice),
        SubrArity::new(0, Some(3)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-close",
        NativeFn::ContextSlice(|_ctx, args| close_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-execute",
        NativeFn::ContextSlice(execute_slice),
        SubrArity::new(2, Some(3)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-select",
        NativeFn::ContextSlice(select_slice),
        SubrArity::new(2, Some(4)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-execute-batch",
        NativeFn::ContextSlice(execute_batch_slice),
        SubrArity::new(2, Some(2)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-transaction",
        NativeFn::ContextSlice(|_ctx, args| transaction_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-commit",
        NativeFn::ContextSlice(|_ctx, args| commit_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-rollback",
        NativeFn::ContextSlice(|_ctx, args| rollback_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-pragma",
        NativeFn::ContextSlice(|_ctx, args| pragma_slice(args)),
        SubrArity::new(2, Some(2)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-load-extension",
        NativeFn::ContextSlice(load_extension_slice),
        SubrArity::new(2, Some(2)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-next",
        NativeFn::ContextSlice(|_ctx, args| next_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-columns",
        NativeFn::ContextSlice(|_ctx, args| columns_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-more-p",
        NativeFn::ContextSlice(|_ctx, args| more_p_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-finalize",
        NativeFn::ContextSlice(|_ctx, args| finalize_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-version",
        NativeFn::ContextSlice(|_ctx, args| version_slice(args)),
        SubrArity::new(0, Some(0)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlitep",
        NativeFn::ContextSlice(|_ctx, args| is_sqlite_object_slice(args)),
        SubrArity::new(1, Some(1)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "sqlite-available-p",
        NativeFn::ContextSlice(|_ctx, args| available_p_slice(args)),
        SubrArity::new(0, Some(0)),
    )),
}
