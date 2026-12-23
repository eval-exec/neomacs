//! Native Lisp declarations owned by GNU `src/sqlite.c`'s mirror.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, SubrSpec};
#[cfg(feature = "sqlite")]
use neovm_eval::emacs_core::subr::{FixedMin2, FixedMin3, FixedMin4};

// Keep declarations in GNU `syms_of_sqlite` order.  Item-level feature gates
// leave only GNU's two capability probes when the backend is omitted.
neovm_eval::emacs_core::subr::define_subrs! {
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("sqlite-open", |ctx, a0, a1, a2| open(ctx, &[a0, a1, a2]), FixedMin3::Zero)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-close", |_ctx, a0| { let args = &[a0][..]; close(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("sqlite-execute", |ctx, a0, a1, a2| execute(ctx, &[a0, a1, a2]), FixedMin3::Two)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4("sqlite-select", |ctx, a0, a1, a2, a3| select(ctx, &[a0, a1, a2, a3]), FixedMin4::Two)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("sqlite-execute-batch", |ctx, a0, a1| execute_batch(ctx, &[a0, a1]), FixedMin2::Two)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-transaction", |_ctx, a0| { let args = &[a0][..]; transaction(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-commit", |_ctx, a0| { let args = &[a0][..]; commit(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-rollback", |_ctx, a0| { let args = &[a0][..]; rollback(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("sqlite-pragma", |_ctx, a0, a1| { let args = &[a0, a1][..]; pragma(args) }, FixedMin2::Two)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("sqlite-load-extension", |ctx, a0, a1| load_extension(ctx, &[a0, a1]), FixedMin2::Two)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-next", |_ctx, a0| { let args = &[a0][..]; next(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-columns", |_ctx, a0| { let args = &[a0][..]; columns(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-more-p", |_ctx, a0| { let args = &[a0][..]; more_p(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlite-finalize", |_ctx, a0| { let args = &[a0][..]; finalize(args) }, FixedMin1::One)),
    #[cfg(feature = "sqlite")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("sqlite-version", |_ctx| { let args = &[][..]; version(args) })),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("sqlitep", |_ctx, a0| { let args = &[a0][..]; is_sqlite_object(args) }, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("sqlite-available-p", |_ctx| { let args = &[][..]; available_p(args) })),
}
