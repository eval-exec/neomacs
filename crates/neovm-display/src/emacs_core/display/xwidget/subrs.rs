//! Native Lisp declarations for the xwidget runtime.

use super::*;
use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin5, FixedMin7, SubrSpec,
};

// GNU declares every xwidget subr only inside `#ifdef HAVE_XWIDGETS`
// (src/xwidget.c:4-10, `syms_of_xwidget` at :3598). With the feature off the
// whole catalog is absent, so the declaration block goes with it; an empty
// `define_subrs!` is a compile error by design.
#[cfg(feature = "xwidgets")]
neovm_eval::emacs_core::subr::define_subrs! {
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "make-xwidget",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5, fixed_arg_6| create(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5, fixed_arg_6]),
        FixedMin7::Four,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidgetp",
        |ctx, fixed_arg_0| is_xwidget(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-view-p",
        |ctx, fixed_arg_0| is_view(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-live-p",
        |ctx, fixed_arg_0| is_live(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-info",
        |ctx, fixed_arg_0| info(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-view-info",
        |ctx, fixed_arg_0| view_info(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-view-model",
        |ctx, fixed_arg_0| view_model(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-view-window",
        |ctx, fixed_arg_0| view_window(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-view-lookup",
        |ctx, fixed_arg_0, fixed_arg_1| lookup_view(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "delete-xwidget-view",
        |ctx, fixed_arg_0| delete_view(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-plist",
        |ctx, fixed_arg_0| plist(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-xwidget-plist",
        |ctx, fixed_arg_0, fixed_arg_1| set_plist(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-buffer",
        |ctx, fixed_arg_0| buffer(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-xwidget-buffer",
        |ctx, fixed_arg_0, fixed_arg_1| set_buffer(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-query-on-exit-flag",
        |ctx, fixed_arg_0| query_on_exit(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-xwidget-query-on-exit-flag",
        |ctx, fixed_arg_0, fixed_arg_1| set_query_on_exit(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-buffer-xwidgets",
        |ctx, fixed_arg_0| buffer_xwidgets(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "kill-xwidget",
        |ctx, fixed_arg_0| kill(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "xwidget-resize",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| resize(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Three,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-size-request",
        |ctx, fixed_arg_0| size_request(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-uri",
        |ctx, fixed_arg_0| webkit_uri(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-title",
        |ctx, fixed_arg_0| webkit_title(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-webkit-goto-uri",
        |ctx, fixed_arg_0, fixed_arg_1| navigate_webkit(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "xwidget-webkit-execute-script",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| execute_script(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-estimated-load-progress",
        |ctx, fixed_arg_0| estimated_load_progress(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "xwidget-perform-lispy-event",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            perform_lispy_event(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-webkit-goto-history",
        |ctx, fixed_arg_0, fixed_arg_1| goto_history(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-webkit-zoom",
        |ctx, fixed_arg_0, fixed_arg_1| zoom(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "xwidget-webkit-search",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            search(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-next-result",
        |ctx, fixed_arg_0| next_result(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-previous-result",
        |ctx, fixed_arg_0| previous_result(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-finish-search",
        |ctx, fixed_arg_0| finish_search(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "xwidget-webkit-load-html",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            load_html(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-webkit-back-forward-list",
        |ctx, fixed_arg_0, fixed_arg_1| back_forward_list(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "xwidget-webkit-set-cookie-storage-file",
        |ctx, fixed_arg_0, fixed_arg_1| {
            set_cookie_storage_file(ctx, &[fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    #[cfg(feature = "xwidgets")]
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "xwidget-webkit-stop-loading",
        |ctx, fixed_arg_0| stop_loading(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
}
