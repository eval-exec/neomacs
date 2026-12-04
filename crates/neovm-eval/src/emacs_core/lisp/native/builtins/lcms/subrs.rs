//! Native Lisp declarations for Little CMS support.

std::cfg_select! {
    neomacs_have_lcms2 => {
        use super::*;
        #[doc(hidden)]
        pub use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
        use crate::emacs_core::subr::{FixedMin1, FixedMin3, FixedMin4, FixedMin5};

        crate::emacs_core::subr::define_subrs! {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
                "lcms-cie-de2000",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
                    lcms_cie_de2000(::std::vec![
                        fixed_arg_0,
                        fixed_arg_1,
                        fixed_arg_2,
                        fixed_arg_3,
                        fixed_arg_4
                    ])
                },
                FixedMin5::Two,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "lcms-xyz->jch",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
                    lcms_xyz_to_jch(::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
                },
                FixedMin3::One,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "lcms-jch->xyz",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
                    lcms_jch_to_xyz(::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
                },
                FixedMin3::One,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "lcms-jch->jab",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
                    lcms_jch_to_jab(::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
                },
                FixedMin3::One,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "lcms-jab->jch",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
                    lcms_jab_to_jch(::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
                },
                FixedMin3::One,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
                "lcms-cam02-ucs",
                |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
                    lcms_cam02_ucs(::std::vec![
                        fixed_arg_0,
                        fixed_arg_1,
                        fixed_arg_2,
                        fixed_arg_3
                    ])
                },
                FixedMin4::Two,
            )),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("lcms2-available-p", |_ctx| lcms2_available_p(::std::vec![]))),
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
                "lcms-temp->white-point",
                |_ctx, fixed_arg_0| lcms_temp_to_white_point(::std::vec![fixed_arg_0]),
                FixedMin1::One,
            )),
        }
    }
    _ => {
        #[doc(hidden)]
        pub fn register_subrs(ctx: &mut crate::emacs_core::eval::Context) {
            let _ = ctx;
        }
    }
}
