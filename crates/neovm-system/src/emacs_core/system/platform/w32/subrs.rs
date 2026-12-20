//! Native Lisp declarations for the Windows platform surface.

use super::*;
use neovm_eval::emacs_core::subr::{FixedMin1, NativeFn, SubrArity, SubrSpec};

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
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32-shell-execute",
        NativeFn::ContextSlice(w32_shell_execute_slice),
        SubrArity::new(2, Some(4)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32-set-clipboard-data",
        NativeFn::ContextSlice(w32_set_clipboard_data_slice),
        SubrArity::new(1, Some(2)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32-get-clipboard-data",
        NativeFn::ContextSlice(w32_get_clipboard_data_slice),
        SubrArity::new(0, Some(1)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32-selection-exists-p",
        NativeFn::ContextSlice(w32_selection_exists_p_slice),
        SubrArity::new(0, Some(2)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32-selection-targets",
        NativeFn::ContextSlice(w32_selection_targets_slice),
        SubrArity::new(0, Some(2)),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "w32--get-clipboard-data-media",
        NativeFn::ContextSlice(w32_get_clipboard_data_media_slice),
        SubrArity::new(3, Some(3)),
    )),
}
