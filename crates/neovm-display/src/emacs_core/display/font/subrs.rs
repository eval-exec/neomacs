//! Native Lisp declarations owned by GNU `src/font.c`'s mirror.

use super::*;
use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin4, NativeFn, SubrArity, SubrSpec,
};

neovm_eval::emacs_core::subr::define_subrs! {
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "fontp",
        |_ctx, fixed_arg_0, fixed_arg_1| fontp_slice(&[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::new(
        "font-spec",
        NativeFn::ContextSlice(|_ctx, args| font_spec_slice(args)),
        SubrArity::new(0, None),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-get",
        |_ctx, fixed_arg_0, fixed_arg_1| font_get_slice(&[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-face-attributes",
        |_ctx, fixed_arg_0, fixed_arg_1| font_face_attributes_slice(&[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "font-put",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| font_put_slice(&[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Three,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "list-fonts",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| list_fonts_slice(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3]),
        FixedMin4::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "font-family-list",
        |ctx, fixed_arg_0| font_family_list_slice(ctx, &[fixed_arg_0]),
        FixedMin1::Zero,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "find-font",
        |ctx, fixed_arg_0, fixed_arg_1| find_font_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "font-xlfd-name",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| font_xlfd_name_slice(&[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "clear-font-cache",
        |ctx| clear_font_cache_slice(ctx, &[]),
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-shape-gstring",
        |ctx, fixed_arg_0, fixed_arg_1| font_shape_gstring_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-variation-glyphs",
        |_ctx, fixed_arg_0, fixed_arg_1| font_variation_glyphs_slice(&[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal-char-font",
        |ctx, fixed_arg_0, fixed_arg_1| internal_char_font_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "close-font",
        |ctx, fixed_arg_0, fixed_arg_1| close_font_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "query-font",
        |ctx, fixed_arg_0| query_font_slice(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "font-get-glyphs",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| font_get_glyphs_slice(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3]),
        FixedMin4::Three,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "font-has-char-p",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| font_has_char_p_slice(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-match-p",
        |ctx, fixed_arg_0, fixed_arg_1| font_match_p_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "font-at",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| font_at_slice(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2]),
        FixedMin3::One,
    ))
    .requires_eval_state(),
    neovm_eval::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "font-info",
        |ctx, fixed_arg_0, fixed_arg_1| font_info_slice(ctx, &[fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
}
