//! Native Lisp declarations for the Windows platform surface.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, FixedMin2, FixedMin3, FixedMin4, SubrSpec};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("w32-short-file-name", w32_short_file_name, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("w32-long-file-name", w32_long_file_name, FixedMin1::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("w32-get-valid-codepages", w32_get_valid_codepages)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0("w32-get-console-codepage", w32_get_console_codepage)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32-set-console-codepage",
        w32_set_console_codepage,
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "w32-get-console-output-codepage",
        w32_get_console_output_codepage,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32-set-console-output-codepage",
        w32_set_console_output_codepage,
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "w32-get-codepage-charset",
        w32_get_codepage_charset,
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4("w32-shell-execute", |ctx, a0, a1, a2, a3| w32_shell_execute_slice(ctx, &[a0, a1, a2, a3]), FixedMin4::Two)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("w32-set-clipboard-data", |ctx, a0, a1| w32_set_clipboard_data_slice(ctx, &[a0, a1]), FixedMin2::One)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1("w32-get-clipboard-data", |ctx, a0| w32_get_clipboard_data_slice(ctx, &[a0]), FixedMin1::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("w32-selection-exists-p", |ctx, a0, a1| w32_selection_exists_p_slice(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2("w32-selection-targets", |ctx, a0, a1| w32_selection_targets_slice(ctx, &[a0, a1]), FixedMin2::Zero)),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3("w32--get-clipboard-data-media", |ctx, a0, a1, a2| w32_get_clipboard_data_media_slice(ctx, &[a0, a1, a2]), FixedMin3::Three)),
}
