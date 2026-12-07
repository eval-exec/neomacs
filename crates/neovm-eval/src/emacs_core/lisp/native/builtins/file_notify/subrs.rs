//! Native Lisp declarations owned by the file-notification subsystem.

use super::*;
use crate::emacs_core::subr::{FixedMin1, FixedMin3};
#[doc(hidden)]
pub use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

crate::emacs_core::subr::define_subrs! {
    #[cfg(target_os = "linux")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "inotify-add-watch",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            inotify_add_watch(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    #[cfg(target_os = "linux")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "inotify-rm-watch",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            inotify_rm_watch(args)
        },
        FixedMin1::One,
    )),
    #[cfg(target_os = "linux")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "inotify-valid-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            inotify_valid_p(args)
        },
        FixedMin1::One,
    )),
    #[cfg(target_os = "macos")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "kqueue-add-watch",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            kqueue_add_watch(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    #[cfg(target_os = "macos")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "kqueue-rm-watch",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            kqueue_rm_watch(args)
        },
        FixedMin1::One,
    )),
    #[cfg(target_os = "macos")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "kqueue-valid-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            kqueue_valid_p(args)
        },
        FixedMin1::One,
    )),
    #[cfg(target_os = "windows")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "w32notify-add-watch",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            w32notify_add_watch(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    #[cfg(target_os = "windows")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32notify-rm-watch",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            w32notify_rm_watch(args)
        },
        FixedMin1::One,
    )),
    #[cfg(target_os = "windows")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32notify-valid-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            w32notify_valid_p(args)
        },
        FixedMin1::One,
    )),
}
