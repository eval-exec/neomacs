//! Typed declarations for the legacy built-in startup surface.
//!
//! This is a compatibility manifest, not an implementation module. As a GNU
//! subsystem gains its own `register_subrs`, move its declarations beside that
//! implementation and leave only the sequencing call here.

use super::*;
use crate::emacs_core::buffer_ops::{
    builtin_buffer_list_slice, builtin_other_buffer_slice, builtin_replace_region_contents_slice,
    builtin_set_buffer_multibyte_slice,
};
use crate::emacs_core::display_entries::{
    builtin_old_selected_frame_slice, builtin_query_fontset_slice,
    builtin_reconsider_frame_fonts_slice, builtin_tool_bar_pixel_width_slice,
    builtin_xw_display_color_p_ctx_slice,
};
use crate::emacs_core::gnutls_entries as gnutls;
use crate::emacs_core::kill_buffer::builtin_kill_buffer_slice;
// W-REG R1: short spelling for the stage-call grammar (the owner manifest
// is keyed by the registrar module path).
#[cfg(test)]
use crate::emacs_core::subr::SubrBatch;
use crate::emacs_core::subr::{FixedMin7, FixedMin8};
use neovm_system::emacs_core::stages::SubrSegment;

/// Localized declaration batches, in their current startup order.
///
/// Startup registrars and architecture checks consume the same compiled
/// `SubrBatch` values; this catalog records their reviewed relative order. The
/// legacy declarations below remain the explicit compatibility exception until
/// their owning subsystems adopt a batch.
///
/// W-REG R1: the SYSTEM stages are crate-private in `neovm-system`, so their
/// batches join this list through the crate's single test-support accessor.
/// The order below is the manifest's install order: the same legacy batch
/// calls as before with each SYSTEM stage inserted where its core stage call
/// sits.
#[cfg(test)]
pub(crate) fn localized_subr_catalog() -> Vec<SubrBatch> {
    use neovm_system::emacs_core::stages::{SubrSegment, startup_stages_for_test};
    let stage = |segment: SubrSegment| {
        startup_stages_for_test()
            .iter()
            .find(|(id, _, _)| *id == segment)
            .map(|(_, _, batch)| **batch)
            .expect("the SYSTEM stage table carries every segment")
    };
    let mut batches: Vec<SubrBatch> = Vec::new();
    #[cfg(windows)]
    batches.push(crate::emacs_core::w32::subrs::SUBRS);
    #[cfg(neomacs_have_lcms2)]
    batches.push(lcms::SUBRS);
    batches.push(crate::emacs_core::data::SUBRS);
    batches.push(crate::emacs_core::eval::SUBRS);
    batches.push(stage(SubrSegment::Stage01));
    batches.push(crate::emacs_core::neo::terminal::SUBRS);
    batches.push(crate::emacs_core::shader_surface::SUBRS);
    batches.push(crate::emacs_core::video::SUBRS);
    #[cfg(feature = "xwidgets")]
    batches.push(crate::emacs_core::xwidget::SUBRS);
    batches.push(stage(SubrSegment::Stage02));
    batches.push(stage(SubrSegment::Stage03));
    batches.push(stage(SubrSegment::Stage04));
    batches.push(stage(SubrSegment::Stage05));
    batches.push(stage(SubrSegment::Stage06));
    batches.push(stage(SubrSegment::Stage07));
    batches.push(stage(SubrSegment::Stage08));
    batches.push(stage(SubrSegment::Stage09));
    batches.push(stage(SubrSegment::Stage10));
    batches.push(stage(SubrSegment::Stage11));
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    batches.push(file_notify::SUBRS);
    #[cfg(neomacs_have_dbus)]
    batches.push(crate::emacs_core::dbusbind::SUBRS);
    batches.push(stage(SubrSegment::Stage12));
    batches.push(crate::emacs_core::sqlite::SUBRS);
    batches.push(crate::emacs_core::font::SUBRS);
    batches.push(crate::emacs_core::neo::effects::SUBRS);
    batches.push(crate::emacs_core::neo::modifiers::SUBRS);
    batches.push(crate::emacs_core::neo::chrome::SUBRS);
    batches.push(stage(SubrSegment::Stage13));
    batches.push(stage(SubrSegment::Stage14));
    batches.push(stage(SubrSegment::Stage15));
    batches.push(stage(SubrSegment::Stage16));
    batches.push(stage(SubrSegment::Stage17));
    batches
}

// These states encode the reviewed Neomacs compatibility order around the
// declarations localized from data/eval. They are deliberately not presented
// as GNU startup phases; the GNU source audit shows a different grouping.
struct NeedsData;
struct NeedsOrdinaryEval;
struct NeedsFboundp;
struct NeedsEventProperties;
struct NeedsPublicEval;
struct EvaluatorCompatibilityComplete;

#[must_use = "the evaluator compatibility sequence must be completed"]
struct EvaluatorCompatibility<State>(std::marker::PhantomData<State>);

impl EvaluatorCompatibility<NeedsData> {
    const fn begin() -> Self {
        Self(std::marker::PhantomData)
    }

    fn register_data(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> EvaluatorCompatibility<NeedsOrdinaryEval> {
        crate::emacs_core::data::register_subrs(ctx);
        EvaluatorCompatibility(std::marker::PhantomData)
    }
}

impl EvaluatorCompatibility<NeedsOrdinaryEval> {
    fn register_ordinary_eval(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> EvaluatorCompatibility<NeedsFboundp> {
        crate::emacs_core::eval::register_subrs(ctx);
        EvaluatorCompatibility(std::marker::PhantomData)
    }
}

impl EvaluatorCompatibility<NeedsFboundp> {
    fn register_fboundp(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> EvaluatorCompatibility<NeedsEventProperties> {
        ctx.register_subr(crate::emacs_core::eval::FBOUNDP_SUBR);
        EvaluatorCompatibility(std::marker::PhantomData)
    }
}

impl EvaluatorCompatibility<NeedsEventProperties> {
    fn initialize_event_properties(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> EvaluatorCompatibility<NeedsPublicEval> {
        // SAFETY: compatibility setup only initializes event symbol properties;
        // it does not call Lisp or mutate canonical function/debugger metadata.
        unsafe {
            ctx.obarray_view_mut()
                .with_legacy_value_write(symbols::init_event_symbol_properties);
        }
        EvaluatorCompatibility(std::marker::PhantomData)
    }
}

impl EvaluatorCompatibility<NeedsPublicEval> {
    fn register_public_eval(
        self,
        ctx: &mut crate::emacs_core::eval::Context,
    ) -> EvaluatorCompatibility<EvaluatorCompatibilityComplete> {
        crate::emacs_core::eval::register_public_subrs(ctx);
        EvaluatorCompatibility(std::marker::PhantomData)
    }
}

impl EvaluatorCompatibility<EvaluatorCompatibilityComplete> {
    const fn finish(self) {}
}

/// Register the Rust-backed Elisp startup surface.
///
/// Subsystem-owned registrars are called explicitly at their GNU-compatible
/// initialization point. The remaining declarations are typed compatibility
/// entries awaiting localization; every path installs a [`SubrSpec`] in the
/// same static registry.

pub fn register_subrs(ctx: &mut crate::emacs_core::eval::Context) {
    #[cfg(windows)]
    crate::emacs_core::w32::subrs::register_subrs(ctx);
    lcms::register_subrs(ctx);
    let evaluator_compatibility = EvaluatorCompatibility::begin()
        .register_data(ctx)
        .register_ordinary_eval(ctx)
        .register_fboundp(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage01);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "run-window-configuration-change-hook",
        |ctx, a0| {
            crate::emacs_core::window_hooks::builtin_run_window_configuration_change_hook_slice(
                ctx,
                &[a0],
            )
        },
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "run-window-scroll-functions",
        |ctx, a0| crate::emacs_core::window_hooks::builtin_run_window_scroll_functions(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get-buffer-create",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            builtin_get_buffer_create_slice(ctx, args)
        },
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-buffer",
        |ctx, a0| {
            let args = &[a0][..];
            builtin_get_buffer_slice(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_terminal_shader_video_xwidget(ctx);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::MAKE_INDIRECT_BUFFER_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-file-buffer",
        |ctx, a0| {
            let args = &[a0][..];
            builtin_get_file_buffer_slice(ctx, args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "kill-buffer",
            |ctx, a0| builtin_kill_buffer_slice(ctx, &[a0]),
            FixedMin1::Zero
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String("bKill buffer: "),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-buffer",
        |ctx, arg| builtin_set_buffer_1(ctx, arg),
        FixedMin1::One,
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "current-buffer",
        |ctx| builtin_current_buffer_0(&mut ctx.edit.buffers)
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::buffer_subrs::BUFFER_LINE_STATISTICS_SUBR);
    crate::emacs_core::display_subrs::register_buffer_text_pixel_size(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point",
        |ctx| builtin_point_0(&mut ctx.edit.buffers)
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point-min",
        |ctx| builtin_point_min_0(&mut ctx.edit.buffers)
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point-max",
        |ctx| builtin_point_max_0(&mut ctx.edit.buffers)
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "goto-char",
            |ctx, arg| builtin_goto_char_1(ctx, arg),
            FixedMin1::One
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                goto_char_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "insert",
        NativeFn::ContextSlice(|ctx, args| builtin_insert_slice(ctx, args)),
        SubrArity::new(0, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "insert-byte",
        |ctx, byte_arg, count_arg, inherit_arg| {
            builtin_insert_byte_3(ctx, byte_arg, count_arg, inherit_arg)
        },
        FixedMin3::Two,
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "replace-region-contents",
        |ctx, a0, a1, a2, a3, a4, a5| builtin_replace_region_contents_slice(
            ctx,
            &[a0, a1, a2, a3, a4, a5]
        ),
        FixedMin6::Three
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "set-buffer-multibyte",
            |ctx, a0| builtin_set_buffer_multibyte_slice(ctx, &[a0]),
            FixedMin1::One
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "kill-all-local-variables",
            |ctx, a0| {
                let args = &[a0][..];
                builtin_kill_all_local_variables_slice(ctx, args)
            },
            FixedMin1::Zero
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "delete-region",
            crate::emacs_core::editfns::builtin_delete_region_2,
            FixedMin2::Two,
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("r")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("erase-buffer", |ctx| {
            crate::emacs_core::editfns::builtin_erase_buffer_slice(ctx, &[])
        }))
        .disabled_command()
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("*")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "narrow-to-region",
            |ctx, start, end| builtin_narrow_to_region_2(ctx, start, end),
            FixedMin2::Two,
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("r")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("widen", |ctx| builtin_widen_0(ctx)))
            .interactive(
                neovm_eval::emacs_core::eval::interactive_registry::WIDEN_INTERACTIVE_SPEC,
            ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-list",
        |ctx, a0| builtin_buffer_list_slice(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "other-buffer",
        |ctx, a0, a1, a2| builtin_other_buffer_slice(ctx, &[a0, a1, a2]),
        FixedMin3::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-after",
        |ctx, arg| builtin_char_after_1(&mut ctx.edit.buffers, arg),
        FixedMin1::Zero
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COMMAND_MODES_SUBR);
    crate::emacs_core::display_subrs::register_format_mode_line(ctx);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "new-fontset",
            |ctx, a0, a1| crate::emacs_core::display_entries::builtin_new_fontset(ctx, &[a0, a1]),
            FixedMin2::Two
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
            "set-fontset-font",
            |ctx, a0, a1, a2, a3, a4| crate::emacs_core::display_entries::builtin_set_fontset_font(
                ctx,
                &[a0, a1, a2, a3, a4]
            ),
            FixedMin5::Three
        ))
        .requires_eval_state(),
    );
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage02);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "file-name-completion",
        |ctx, a0, a1, a2| crate::emacs_core::dired::builtin_file_name_completion_slice(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Two
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage03);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::SLEEP_FOR_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::SET_SYNTAX_TABLE_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "forward-comment",
        |ctx, a0| crate::emacs_core::syntax_entries::builtin_forward_comment_slice(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "backward-prefix-chars",
        |ctx| crate::emacs_core::syntax_entries::builtin_backward_prefix_chars(ctx, &[])
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "forward-word",
            |ctx, a0| crate::emacs_core::syntax_entries::builtin_forward_word(ctx, &[a0]),
            FixedMin1::Zero
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("^p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "start-kbd-macro",
            |ctx, a0, a1| crate::emacs_core::kmacro::builtin_start_kbd_macro_slice(ctx, &[a0, a1]),
            FixedMin2::One
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("P")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "end-kbd-macro",
            |ctx, a0, a1| crate::emacs_core::kmacro::builtin_end_kbd_macro_slice(ctx, &[a0, a1]),
            FixedMin2::Zero
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "call-last-kbd-macro",
            |ctx, a0, a1| crate::emacs_core::kmacro::builtin_call_last_kbd_macro_slice(
                ctx,
                &[a0, a1]
            ),
            FixedMin2::Zero
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "execute-kbd-macro",
        |ctx, a0, a1, a2| crate::emacs_core::kmacro::builtin_execute_kbd_macro_slice(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "store-kbd-macro-event",
        |ctx, a0| crate::emacs_core::kmacro::builtin_store_kbd_macro_event_slice(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::buffer_subrs::BOBP_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "bolp",
        |ctx: &mut crate::emacs_core::eval::Context| {
            crate::emacs_core::navigation::builtin_bolp_0(&ctx.edit.buffers)
        },
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "forward-char",
            crate::emacs_core::navigation::builtin_forward_char_1,
            FixedMin1::Zero,
        ))
        .interactive(
            neovm_eval::emacs_core::eval::interactive_registry::FORWARD_CHAR_INTERACTIVE_SPEC,
        ),
    );
    // `symbol-file' is not here: it is a `defun' at lisp/subr.el:3351 that
    // walks `load-history' (DIVERGENCES.md 152).
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "downcase-region",
            |ctx, a0, a1, a2| crate::emacs_core::casefiddle_entries::builtin_downcase_region(
                ctx,
                &[a0, a1, a2]
            ),
            FixedMin3::Two
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "upcase-region",
            |ctx, a0, a1, a2| crate::emacs_core::casefiddle_entries::builtin_upcase_region_slice(
                ctx,
                &[a0, a1, a2]
            ),
            FixedMin3::Two
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "capitalize-region",
            |ctx, a0, a1, a2| crate::emacs_core::casefiddle_entries::builtin_capitalize_region(
                ctx,
                &[a0, a1, a2]
            ),
            FixedMin3::Two
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "downcase-word",
            |ctx, a0| crate::emacs_core::casefiddle_entries::builtin_downcase_word(ctx, &[a0]),
            FixedMin1::One
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "upcase-word",
            |ctx, a0| crate::emacs_core::casefiddle_entries::builtin_upcase_word(ctx, &[a0]),
            FixedMin1::One
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "capitalize-word",
            |ctx, a0| crate::emacs_core::casefiddle_entries::builtin_capitalize_word_slice(
                ctx,
                &[a0]
            ),
            FixedMin1::One
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    crate::emacs_core::display_subrs::register_selected_window(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "current-window-configuration",
        |ctx, a0| crate::emacs_core::window_hooks::builtin_current_window_configuration_slice(
            ctx,
            &[a0]
        ),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-window-configuration",
        |ctx, a0, a1, a2| crate::emacs_core::window_hooks::builtin_set_window_configuration(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("old-selected-frame", |ctx| {
            builtin_old_selected_frame_slice(ctx, &[])
        }))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    crate::emacs_core::display_subrs::register_selected_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "mouse-pixel-position",
        |ctx| crate::emacs_core::display_entries::builtin_mouse_pixel_position_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "mouse-position",
        |ctx| crate::emacs_core::display_entries::builtin_mouse_position_slice(ctx, &[])
    )));
    crate::emacs_core::display_subrs::register_next_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-id",
        |ctx, a0| crate::emacs_core::display_entries::builtin_frame_id(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-root-frame",
        |ctx, a0| crate::emacs_core::display_entries::builtin_frame_root_frame(ctx, &[a0]),
        FixedMin1::Zero
    )));
    crate::emacs_core::display_subrs::register_x_open_connection(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "call-interactively",
        |ctx, a0, a1, a2| crate::emacs_core::interactive::builtin_call_interactively(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::One
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COMMANDP_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "command-remapping",
        |ctx, a0, a1, a2| crate::emacs_core::interactive::builtin_command_remapping(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "self-insert-command",
            crate::emacs_core::interactive::builtin_self_insert_command_2,
            FixedMin2::One,
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                self_insert_command_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "key-binding",
        |ctx, a0, a1, a2, a3| crate::emacs_core::interactive::builtin_key_binding_slice(
            ctx,
            &[a0, a1, a2, a3]
        ),
        FixedMin4::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "where-is-internal",
        |ctx, a0, a1, a2, a3, a4| crate::emacs_core::interactive::builtin_where_is_internal_slice(
            ctx,
            &[a0, a1, a2, a3, a4]
        ),
        FixedMin5::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "this-command-keys",
        |ctx| crate::emacs_core::interactive::builtin_this_command_keys_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "read",
        |ctx, a0| crate::emacs_core::minibuffer::builtin_read_slice(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "read-from-minibuffer",
        |ctx, a0, a1, a2, a3, a4, a5, a6| {
            crate::emacs_core::minibuffer::builtin_read_from_minibuffer_slice(
                ctx,
                &[a0, a1, a2, a3, a4, a5, a6],
            )
        },
        FixedMin7::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "read-string",
        |ctx, a0, a1, a2, a3, a4| crate::emacs_core::minibuffer::builtin_read_string_slice(
            ctx,
            &[a0, a1, a2, a3, a4]
        ),
        FixedMin5::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed8(
        "completing-read",
        |ctx, a0, a1, a2, a3, a4, a5, a6, a7| {
            crate::emacs_core::minibuffer::builtin_completing_read_slice(
                ctx,
                &[a0, a1, a2, a3, a4, a5, a6, a7],
            )
        },
        FixedMin8::Two
    )));
    // `read-number' is not here: it is a `defun' at lisp/subr.el:3725 over
    // `read-from-minibuffer', and GNU's "n" interactive code letter reaches
    // it through the function cell (src/callint.c:645) (DIVERGENCES.md 152).
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "read-buffer",
        |ctx, a0, a1, a2, a3| crate::emacs_core::minibuffer::builtin_read_buffer_slice(
            ctx,
            &[a0, a1, a2, a3]
        ),
        FixedMin4::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "read-command",
        |ctx, a0, a1| crate::emacs_core::minibuffer::builtin_read_command_slice(ctx, &[a0, a1]),
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "read-variable",
        |ctx, a0, a1| crate::emacs_core::minibuffer::builtin_read_variable_slice(ctx, &[a0, a1]),
        FixedMin2::One
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::TRY_COMPLETION_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::ALL_COMPLETIONS_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::TEST_COMPLETION_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "completion--flex-cost-gotoh",
        |ctx, a0, a1| crate::emacs_core::minibuffer::builtin_flex_cost_gotoh_slice(ctx, &[a0, a1]),
        FixedMin2::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "input-pending-p",
        |ctx, a0| crate::emacs_core::keyboard::builtin_input_pending_p_slice(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "discard-input",
        |ctx| crate::emacs_core::keyboard::builtin_discard_input_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "current-input-mode",
        |ctx| crate::emacs_core::keyboard::builtin_current_input_mode_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "set-input-mode",
        |ctx, a0, a1, a2, a3| crate::emacs_core::keyboard::builtin_set_input_mode_slice(
            ctx,
            &[a0, a1, a2, a3]
        ),
        FixedMin4::Three
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-input-interrupt-mode",
        |ctx, a0| crate::emacs_core::keyboard::builtin_set_input_interrupt_mode_slice(ctx, &[a0]),
        FixedMin1::One
    )));
    // Keyboard audit Finding 16: register insert-special-event
    // (mirrors GNU `Finsert_special_event` at
    // `src/keyboard.c:12060`). Routes to the same unread queue
    // helper as `unread-command-events`, since neomacs treats
    // every Lisp-side event push the same way.
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "insert-special-event",
        |ctx, a0| crate::emacs_core::keyboard::builtin_insert_special_event(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "read-key-sequence",
        |ctx, a0, a1, a2, a3, a4, a5| crate::emacs_core::keyboard::builtin_read_key_sequence_slice(
            ctx,
            &[a0, a1, a2, a3, a4, a5]
        ),
        FixedMin6::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "read-key-sequence-vector",
        |ctx, a0, a1, a2, a3, a4, a5| {
            crate::emacs_core::keyboard::builtin_read_key_sequence_vector_slice(
                ctx,
                &[a0, a1, a2, a3, a4, a5],
            )
        },
        FixedMin6::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "minibufferp",
        |ctx, a0, a1| crate::emacs_core::minibuffer::builtin_minibufferp_ctx_slice(ctx, &[a0, a1]),
        FixedMin2::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "minibuffer-contents",
        |ctx| crate::emacs_core::minibuffer::builtin_minibuffer_contents_ctx_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "minibuffer-contents-no-properties",
        |ctx| crate::emacs_core::minibuffer::builtin_minibuffer_contents_no_properties_ctx_slice(
            ctx,
            &[]
        )
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "minibuffer-depth",
        |ctx| crate::emacs_core::minibuffer::builtin_minibuffer_depth_ctx_slice(ctx, &[])
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("exit-recursive-edit", |ctx| {
            crate::emacs_core::minibuffer::builtin_exit_recursive_edit_slice(ctx, &[])
        }))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("abort-recursive-edit", |ctx| {
            crate::emacs_core::minibuffer::builtin_abort_recursive_edit_slice(ctx, &[])
        }))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COPY_MARKER_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "read-char-exclusive",
        |ctx, a0, a1, a2| crate::emacs_core::keyboard::builtin_read_char_exclusive_slice(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "following-char",
        crate::emacs_core::editfns::builtin_following_char_0,
    )));
    crate::emacs_core::display_subrs::register_face_font(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage04);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "file-attributes",
        |ctx, a0, a1| crate::emacs_core::dired::builtin_file_attributes_slice(ctx, &[a0, a1]),
        FixedMin2::One
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage05);
    crate::emacs_core::display_subrs::register_frame_parameter(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "read-char",
        |ctx, a0, a1, a2| crate::emacs_core::keyboard::builtin_read_char_slice(ctx, &[a0, a1, a2]),
        FixedMin3::Zero
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "minibuffer-innermost-command-loop-p",
            |ctx, a0| {
                crate::emacs_core::minibuffer::builtin_minibuffer_innermost_command_loop_p_ctx_slice(
                    ctx,
                    &[a0],
                )
            },
            FixedMin1::Zero
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("recursive-edit", |ctx| {
            crate::emacs_core::minibuffer::builtin_recursive_edit_slice(ctx, &[])
        }))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "read-event",
        |ctx, a0, a1, a2| crate::emacs_core::keyboard::builtin_read_event_slice(ctx, &[a0, a1, a2]),
        FixedMin3::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "expt",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            builtin_expt_slice(args)
        },
        FixedMin2::Two
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::IDENTITY_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "propertize",
        NativeFn::ContextSlice(|_ctx, args| builtin_propertize_slice(args)),
        SubrArity::new(1, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "capitalize",
        |ctx, a0| crate::emacs_core::casefiddle_entries::builtin_capitalize_in_state(ctx, &[a0]),
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_internal_lisp_face_p(ctx);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COPY_SYNTAX_TABLE_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::STANDARD_SYNTAX_TABLE_SUBR);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage06);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "group-gid",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::identity_commands::builtin_group_gid_slice(args)
        }
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "group-real-gid",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::identity_commands::builtin_group_real_gid_slice(args)
        }
    )));
    crate::emacs_core::display_subrs::register_set_frame_size_and_position_pixelwise(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "mouse-position-in-root-frame",
        |ctx| crate::emacs_core::display_entries::builtin_mouse_position_in_root_frame(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-load-color-file",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_x_load_color_file_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "display--update-for-mouse-movement",
        |ctx, a0, a1, a2| {
            crate::emacs_core::display_entries::builtin_display_update_for_mouse_movement_slice(
                ctx,
                &[a0, a1, a2],
            )
        },
        FixedMin3::Three
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage07);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "describe-buffer-bindings",
            |ctx, a0, a1, a2| crate::emacs_core::keymap::builtin_describe_buffer_bindings_slice(
                ctx,
                &[a0, a1, a2]
            ),
            FixedMin3::One
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "face-attributes-as-vector",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_face_attributes_as_vector_slice(args)
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_font_get_system_font(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "fontset-font",
        |ctx, a0, a1, a2| crate::emacs_core::display_entries::builtin_fontset_font(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "frame--set-was-invisible",
        |ctx, a0, a1| crate::emacs_core::display_entries::builtin_frame_set_was_invisible_slice(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "frame-after-make-frame",
        |ctx, a0, a1| crate::emacs_core::display_entries::builtin_frame_after_make_frame(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::Two
    )));
    crate::emacs_core::display_subrs::register_frame_ancestor_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-font-cache",
        |ctx, a0| crate::emacs_core::display_entries::builtin_frame_font_cache(ctx, &[a0]),
        FixedMin1::Zero
    )));
    crate::emacs_core::display_subrs::register_frame_internal_border_width(ctx);
    crate::emacs_core::display_subrs::register_frame_right_divider_width(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-scroll-bar-height",
        |ctx, a0| crate::emacs_core::display_entries::builtin_frame_scroll_bar_height(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-scroll-bar-width",
        |ctx, a0| crate::emacs_core::display_entries::builtin_frame_scroll_bar_width(ctx, &[a0]),
        FixedMin1::Zero
    )));
    crate::emacs_core::display_subrs::register_frame_window_state_change(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "gnutls-available-p",
        |_ctx| {
            let args = &[][..];
            gnutls::builtin_gnutls_available_p(args)
        }
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage08);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "gnutls-ciphers",
        |_ctx| {
            let args = &[][..];
            gnutls::builtin_gnutls_ciphers(args)
        }
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage09);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "gnutls-digests",
        |_ctx| {
            let args = &[][..];
            gnutls::builtin_gnutls_digests(args)
        }
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "gnutls-error-fatalp",
        |ctx, a0| gnutls::builtin_gnutls_error_fatalp_with_ctx(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "gnutls-error-string",
        |ctx, a0| gnutls::builtin_gnutls_error_string_with_ctx(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "gnutls-errorp",
        |ctx, a0| {
            let args = &[a0][..];
            gnutls::builtin_gnutls_errorp_slice(args, ctx.symbol_mode())
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "gnutls-format-certificate",
        |_ctx, a0| {
            let args = &[a0][..];
            gnutls::builtin_gnutls_format_certificate_slice(args)
        },
        FixedMin1::One
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage10);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "gnutls-hash-digest",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            gnutls::builtin_gnutls_hash_digest_slice(args, ctx.symbol_mode())
        },
        FixedMin2::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "gnutls-hash-mac",
        |ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            gnutls::builtin_gnutls_hash_mac_slice(args, ctx.symbol_mode())
        },
        FixedMin3::Three
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "gnutls-macs",
        |_ctx| {
            let args = &[][..];
            gnutls::builtin_gnutls_macs(args)
        }
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage11);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "gnutls-peer-status-warning-describe",
        |ctx, a0| {
            let args = &[a0][..];
            gnutls::builtin_gnutls_peer_status_warning_describe_slice(args, ctx.symbol_mode())
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "gnutls-symmetric-decrypt",
        |ctx, a0, a1, a2, a3, a4| {
            let args = &[a0, a1, a2, a3, a4][..];
            gnutls::builtin_gnutls_symmetric_decrypt(args, ctx.symbol_mode())
        },
        FixedMin5::Four
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "gnutls-symmetric-encrypt",
        |ctx, a0, a1, a2, a3, a4| {
            let args = &[a0, a1, a2, a3, a4][..];
            gnutls::builtin_gnutls_symmetric_encrypt_slice(args, ctx.symbol_mode())
        },
        FixedMin5::Four
    )));
    crate::emacs_core::display_subrs::register_handle_switch_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "help--describe-vector",
        |ctx, a0, a1, a2, a3, a4, a5, a6| {
            crate::emacs_core::keymap::builtin_help_describe_vector_slice(
                ctx,
                &[a0, a1, a2, a3, a4, a5, a6],
            )
        },
        FixedMin7::Seven
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "init-image-library",
        |ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display_entries::builtin_init_image_library(args, ctx.symbol_mode())
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4("internal-set-lisp-face-attribute-from-resource", |ctx, a0, a1, a2, a3| crate::emacs_core::display_entries::builtin_internal_set_lisp_face_attribute_from_resource(ctx, &[a0, a1, a2, a3]), FixedMin4::Three)));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "dump-emacs-portable",
        |ctx, a0, a1| crate::emacs_core::system_entries::builtin_dump_emacs_portable_slice(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "keymap--get-keyelt",
        |ctx, a0, a1| crate::emacs_core::keymap::builtin_keymap_get_keyelt(ctx, &[a0, a1]),
        FixedMin2::Two
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "lower-frame",
            |ctx, a0| crate::emacs_core::display_entries::builtin_lower_frame_slice(ctx, &[a0]),
            FixedMin1::Zero
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "make-byte-code",
        NativeFn::ContextSlice(|_ctx, args| builtin_make_byte_code_slice(args)),
        SubrArity::new(4, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "make-closure",
        NativeFn::ContextSlice(|_ctx, args| builtin_make_closure(args)),
        SubrArity::new(1, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "make-temp-file-internal",
        |ctx, a0, a1, a2, a3| {
            crate::emacs_core::system_entries::builtin_make_temp_file_internal_slice(
                ctx,
                &[a0, a1, a2, a3],
            )
        },
        FixedMin4::Four
    )));
    // `memory-limit' is not here: it is a `defun' at lisp/subr.el:3574 over
    // `process-attributes', which IS registered (src/process.c)
    // (DIVERGENCES.md 152).
    crate::emacs_core::display_subrs::register_make_frame_invisible(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "menu-bar-menu-at-x-y",
        |ctx, a0, a1, a2| crate::emacs_core::keymap::builtin_menu_bar_menu_at_x_y_slice(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "module-load",
        |ctx, a0| crate::emacs_core::system_entries::builtin_module_load(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "obarray-make",
        |_ctx, a0| {
            let args = &[a0][..];
            builtin_obarray_make_slice(args)
        },
        FixedMin1::Zero
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "open-dribble-file",
            |ctx, a0| crate::emacs_core::system_entries::builtin_open_dribble_file(ctx, &[a0]),
            FixedMin1::One
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String("FOpen dribble file: "),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "play-sound-internal",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::sound::builtin_play_sound_internal_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "query-fontset",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            builtin_query_fontset_slice(ctx, args)
        },
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "read-positioning-symbols",
        |ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::minibuffer::builtin_read_impl_slice(ctx, args, true)
        },
        FixedMin1::Zero
    )));
    crate::emacs_core::display_subrs::register_neomacs_frame_snapshot(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "record",
        NativeFn::ContextSlice(|_ctx, args| builtin_record_slice(args)),
        SubrArity::new(1, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "reconsider-frame-fonts",
        |ctx, a0| builtin_reconsider_frame_fonts_slice(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "redirect-debugging-output",
            |ctx, a0, a1| {
                crate::emacs_core::system_entries::builtin_redirect_debugging_output_slice(
                    ctx,
                    &[a0, a1],
                )
            },
            FixedMin2::One
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String(
                "FDebug output file: \nP",
            ),
        ),
    );
    crate::emacs_core::display_subrs::register_redirect_frame_focus(ctx);
    crate::emacs_core::display_subrs::register_resize_mini_window_internal(ctx);
    crate::emacs_core::display_subrs::register_set_frame_window_state_change(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-mouse-pixel-position",
        |ctx, a0, a1, a2| crate::emacs_core::display_entries::builtin_set_mouse_pixel_position(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Three
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-mouse-position",
        |ctx, a0, a1, a2| crate::emacs_core::display_entries::builtin_set_mouse_position(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Three
    )));
    crate::emacs_core::display_subrs::register_set_window_new_normal(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tool-bar-pixel-width",
        |ctx, a0| builtin_tool_bar_pixel_width_slice(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-display-pixel-height",
        |ctx, a0| crate::emacs_core::display_entries::builtin_tty_display_pixel_height(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-display-pixel-width",
        |ctx, a0| crate::emacs_core::display_entries::builtin_tty_display_pixel_width(ctx, &[a0]),
        FixedMin1::Zero
    )));
    crate::emacs_core::display_subrs::register_tty_frame_at(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "unicode-property-table-internal",
        |ctx, a0| {
            crate::emacs_core::chartable_entries::builtin_unicode_property_table_internal_slice(
                ctx,
                &[a0],
            )
        },
        FixedMin1::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "xw-color-defined-p",
            |ctx, a0, a1| {
                let args = &[a0, a1][..];
                crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx_slice(ctx, args)
            },
            FixedMin2::One
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    // `color-defined-p' is lisp/faces.el:1923, not a DEFUN (DIVERGENCES.md
    // 154).  Its body dispatches on `display-graphic-p' to `xw-color-defined-p'
    // -- registered immediately above, and a C DEFUN in GNU -- or to
    // `tty-color-translate'.  Registering the graphical arm under the generic
    // name skipped that dispatch.
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
            "xw-color-values",
            |ctx, a0, a1| {
                let args = &[a0, a1][..];
                crate::emacs_core::xfaces::builtin_xw_color_values_ctx_slice(ctx, args)
            },
            FixedMin2::One
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    // `color-values' is lisp/faces.el:1940, not a DEFUN (DIVERGENCES.md 154),
    // and dispatches the same way: `xw-color-values' (above, a C DEFUN) or
    // `tty-color-values'.
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "xw-display-color-p",
            |ctx, a0| {
                let args = &[a0][..];
                builtin_xw_display_color_p_ctx_slice(ctx, args)
            },
            FixedMin1::Zero
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    std::cfg_select! {
        any(target_os = "linux", target_os = "macos", target_os = "windows") => {
            file_notify::register_subrs(ctx);
        }
        _ => {}
    }
    crate::emacs_core::dbusbind::register_subrs(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage12);
    crate::emacs_core::display_subrs::register_window_bottom_divider_width(ctx);
    crate::emacs_core::sqlite::register_subrs(ctx);
    // GNU emacs.c sequences font.c immediately after sqlite.c.
    crate::emacs_core::display_subrs::register_font(ctx);
    crate::emacs_core::display_subrs::register_neomacs_frame_edges(ctx);
    crate::emacs_core::display_subrs::register_effects_modifiers_chrome(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-display-monitor-attributes-list",
        NativeFn::ContextSlice(
            crate::emacs_core::display::builtin_neomacs_display_monitor_attributes_list
        ),
        SubrArity::new(0, None),
    )));
    crate::emacs_core::display_subrs::register_window_discard_buffer_from_window(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "remember-mouse-glyph",
        |ctx, a0, a1, a2| crate::emacs_core::display_entries::builtin_remember_mouse_glyph(
            ctx,
            &[a0, a1, a2]
        ),
        FixedMin3::Three
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ntake",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            builtin_ntake_slice(args)
        },
        FixedMin2::Two
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage13);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-configuration-p",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::window_hooks::builtin_window_configuration_p(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "window-configuration-frame",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::window_hooks::builtin_window_configuration_frame(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "window-configuration-equal-p",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::window_hooks::builtin_window_configuration_equal_p(args)
        },
        FixedMin2::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-input-meta-mode",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::keyboard::builtin_set_input_meta_mode_slice(args)
        },
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-output-flow-control",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::keyboard::builtin_set_output_flow_control_slice(args)
        },
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-quit-char",
        |ctx, a0| crate::emacs_core::keyboard::builtin_set_quit_char_slice(ctx, &[a0]),
        FixedMin1::One
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("top-level", |ctx| {
            crate::emacs_core::minibuffer::builtin_top_level_slice(ctx, &[])
        }))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    crate::emacs_core::display_subrs::register_window_text_pixel_size(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage14);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "directory-files-and-attributes",
        |ctx, a0, a1, a2, a3, a4, a5| {
            crate::emacs_core::dired::builtin_directory_files_and_attributes_slice(
                ctx,
                &[a0, a1, a2, a3, a4, a5],
            )
        },
        FixedMin6::One
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage15);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "file-name-all-completions",
        |ctx, a0, a1| crate::emacs_core::dired::builtin_file_name_all_completions_slice(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::Two
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage16);
    crate::emacs_core::display_subrs::register_active_minibuffer_window(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "minor-mode-key-binding",
        |ctx, a0, a1| crate::emacs_core::interactive::builtin_minor_mode_key_binding_slice(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "this-command-keys-vector",
        |ctx| crate::emacs_core::interactive::builtin_this_command_keys_vector_slice(ctx, &[])
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("this-single-command-keys", |ctx| {
            crate::emacs_core::interactive::builtin_this_single_command_keys_slice(ctx, &[])
        }))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
            "this-single-command-raw-keys",
            |ctx| crate::emacs_core::interactive::builtin_this_single_command_raw_keys_slice(
                ctx,
                &[]
            )
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "clear-this-command-keys",
        |ctx, a0| crate::emacs_core::interactive::builtin_clear_this_command_keys_slice(ctx, &[a0]),
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "waiting-for-user-input-p",
        |ctx| crate::emacs_core::keyboard::builtin_waiting_for_user_input_p_ctx_slice(ctx, &[])
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "minibuffer-prompt",
        |ctx| crate::emacs_core::minibuffer::builtin_minibuffer_prompt_ctx_slice(ctx, &[])
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("minibuffer-prompt-end", |ctx| {
            crate::emacs_core::minibuffer::builtin_minibuffer_prompt_end_ctx_slice(ctx, &[])
        }))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "innermost-minibuffer-p",
            |ctx, a0| crate::emacs_core::minibuffer::builtin_innermost_minibuffer_p_ctx(ctx, &[a0]),
            FixedMin1::Zero
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("abort-minibuffers", |ctx| {
            crate::emacs_core::minibuffer::builtin_abort_minibuffers_ctx_slice(ctx, &[])
        }))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "upcase-initials-region",
            |ctx, a0, a1, a2| crate::emacs_core::casefiddle_entries::builtin_upcase_initials_region(
                ctx,
                &[a0, a1, a2]
            ),
            FixedMin3::Two
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );

    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::SUBRP_SUBR);

    // -----------------------------------------------------------------------
    // Additional native subr declarations.
    // -----------------------------------------------------------------------

    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "*",
        NativeFn::ContextSlice(|_ctx, args| builtin_mul(args)),
        SubrArity::new(0, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "/",
        NativeFn::ContextSlice(|_ctx, args| builtin_div(args)),
        SubrArity::new(1, None),
    )));

    // -- Logical / bitwise --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "logand",
        NativeFn::ContextSlice(|_ctx, args| builtin_logand_slice(args)),
        SubrArity::new(0, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ash",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            builtin_ash_slice(args)
        },
        FixedMin2::Two
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::types::BUFFERP_SUBR);

    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::REVERSE_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "make-list",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::misc::builtin_make_list_slice(args)
        },
        FixedMin2::Two
    )));

    ctx.register_subr(neovm_eval::emacs_core::builtins::strings::SUBSTRING_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "concat",
        NativeFn::ContextSlice(|_ctx, args| builtin_concat_slice(args)),
        SubrArity::new(0, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "unibyte-string",
        NativeFn::ContextSlice(|_ctx, args| builtin_unibyte_string_slice(args)),
        SubrArity::new(0, None),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::strings::NUMBER_TO_STRING_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::strings::STRING_TO_MULTIBYTE_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-to-unibyte",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::misc::builtin_string_to_unibyte_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::collections::HASH_TABLE_COUNT_SUBR);

    // -- Float / math / conversion --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "float",
        |_ctx, a0| {
            let args = &[a0][..];
            builtin_float(args)
        },
        FixedMin1::One
    )));

    // -- File I/O --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "file-attributes-lessp",
        |ctx, a0, a1| crate::emacs_core::dired::builtin_file_attributes_lessp_slice(ctx, &[a0, a1]),
        FixedMin2::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "system-users",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::dired::builtin_system_users_slice(args)
        }
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "system-groups",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::dired::builtin_system_groups_slice(args)
        }
    )));

    // -- User / editfns --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "user-uid",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::identity_commands::builtin_user_uid_slice(args)
        }
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "user-real-uid",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::identity_commands::builtin_user_real_uid_slice(args)
        }
    )));

    // -- Time/date --
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage17);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "format-time-string",
        |ctx, a0, a1, a2| {
            crate::emacs_core::format_time_entries::builtin_format_time_string_in_context_slice(
                ctx,
                &[a0, a1, a2],
            )
        },
        FixedMin3::One
    )));

    // -- Case/char --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "upcase-initials",
        |ctx, a0| crate::emacs_core::casefiddle_entries::builtin_upcase_initials_in_state(
            ctx,
            &[a0]
        ),
        FixedMin1::One
    )));

    // -- Font/face --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-lisp-face-attribute-values",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_internal_lisp_face_attribute_values_slice(args)
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_internal_lisp_face_equal_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "face-attribute-relative-p",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::xfaces::face_attribute_relative_p(&args, ctx.symbol_mode())
        },
        FixedMin2::Two
    )));
    crate::emacs_core::display_subrs::register_merge_face_attribute(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "color-supported-p",
        |ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::xfaces::builtin_color_supported_p_slice(ctx, args)
        },
        FixedMin3::One
    )));
    crate::emacs_core::display_subrs::register_color_distance(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "color-values-from-color-spec",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_color_values_from_color_spec_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "internal-face-x-get-resource",
        |ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::xfaces::builtin_internal_face_x_get_resource_slice(ctx, args)
        },
        FixedMin3::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-set-font-selection-order",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_internal_set_font_selection_order_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-set-alternative-font-family-alist",
        |ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_internal_set_alternative_font_family_alist_slice(
                ctx, args,
            )
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-set-alternative-font-registry-alist",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xfaces::builtin_internal_set_alternative_font_registry_alist_slice(
                args,
            )
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_internal_copy_lisp_face(ctx);

    // -- Char-table / bool-vector --
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::SET_CHAR_TABLE_RANGE_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::CHAR_TABLE_SUBTYPE_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::MAKE_CHAR_TABLE_SUBR);

    // -- Charset --
    // `set-buffer-file-coding-system' is not here: it is a `defun' at
    // lisp/international/mule.el:1302 that merges coding systems, sets
    // `buffer-file-coding-system-explicit' and marks the buffer modified
    // (DIVERGENCES.md 152).

    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "yes-or-no-p",
        |ctx, a0| crate::emacs_core::minibuffer::builtin_yes_or_no_p_slice(ctx, &[a0]),
        FixedMin1::One
    )));

    // -- Dispnew --
    crate::emacs_core::display_subrs::register_redraw_display(ctx);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "open-termscript",
            |_ctx, a0| {
                let args = &[a0][..];
                crate::emacs_core::dispnew::pure::builtin_open_termscript_slice(args)
            },
            FixedMin1::One
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String(
                "FOpen termscript file: ",
            ),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ding",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::dispnew::pure::builtin_ding_slice(args)
        },
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "frame--z-order-lessp",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::dispnew::pure::builtin_frame_z_order_lessp_slice(args)
        },
        FixedMin2::Two
    )));
    crate::emacs_core::display_subrs::register_force_window_update(ctx);

    // -- Display/terminal --
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-export-frames",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_export_frames_slice(args)
        },
        FixedMin2::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-backspace-delete-keys-p",
        |ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_backspace_delete_keys_p_eval_slice(ctx, args)
        },
        FixedMin1::Zero
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "x-change-window-property",
        |_ctx, a0, a1, a2, a3, a4, a5, a6| {
            let args = &[a0, a1, a2, a3, a4, a5, a6][..];
            crate::emacs_core::display::builtin_x_change_window_property_slice(args)
        },
        FixedMin7::Two
    )));
    crate::emacs_core::display_subrs::register_x_focus_frame(ctx);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-get-local-selection",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_get_local_selection_slice(args)
        },
        FixedMin2::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-get-modifier-masks",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_get_modifier_masks_slice(args)
        },
        FixedMin1::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "x-get-selection-internal",
        |_ctx, a0, a1, a2, a3| {
            let args = &[a0, a1, a2, a3][..];
            crate::emacs_core::display::builtin_x_get_selection_internal_slice(args)
        },
        FixedMin4::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "x-display-list",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::display::builtin_x_display_list_slice(args)
        }
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-disown-selection-internal",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::display::builtin_x_disown_selection_internal_slice(args)
        },
        FixedMin3::One
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-delete-window-property",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::display::builtin_x_delete_window_property_slice(args)
        },
        FixedMin3::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-frame-edges",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_frame_edges_slice(ctx, args)
        },
        FixedMin2::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-frame-geometry",
        |ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_frame_geometry_slice(ctx, args)
        },
        FixedMin1::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-frame-list-z-order",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_frame_list_z_order_slice(args)
        },
        FixedMin1::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-frame-restack",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::display::builtin_x_frame_restack_slice(args)
        },
        FixedMin3::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-family-fonts",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_family_fonts_slice(args)
        },
        FixedMin2::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-get-atom-name",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_get_atom_name_eval_slice(ctx, args)
        },
        FixedMin2::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "x-mouse-absolute-pixel-position",
        |ctx| {
            let args = &[][..];
            crate::emacs_core::display::builtin_x_mouse_absolute_pixel_position_slice(ctx, args)
        }
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-own-selection-internal",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::display::builtin_x_own_selection_internal_slice(args)
        },
        FixedMin3::Two
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-parse-geometry",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_parse_geometry_slice(args)
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_x_popup_dialog(ctx);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-register-dnd-atom",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_register_dnd_atom_slice(args)
        },
        FixedMin2::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-selection-exists-p",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_selection_exists_p_slice(args)
        },
        FixedMin2::Zero
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-selection-owner-p",
        |_ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_selection_owner_p_slice(args)
        },
        FixedMin2::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "x-hide-tip",
        |ctx| {
            let args = &[][..];
            crate::emacs_core::display::builtin_x_hide_tip_eval_slice(ctx, args)
        }
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-internal-focus-input-context",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_internal_focus_input_context_slice(args)
        },
        FixedMin1::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "x-send-client-message",
        |_ctx, a0, a1, a2, a3, a4, a5| {
            let args = &[a0, a1, a2, a3, a4, a5][..];
            crate::emacs_core::display::builtin_x_send_client_message_slice(args)
        },
        FixedMin6::Six
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "x-show-tip",
        |ctx, a0, a1, a2, a3, a4, a5| {
            let args = &[a0, a1, a2, a3, a4, a5][..];
            crate::emacs_core::display::builtin_x_show_tip_eval_slice(ctx, args)
        },
        FixedMin6::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-set-mouse-absolute-pixel-position",
        |ctx, a0, a1| {
            let args = &[a0, a1][..];
            crate::emacs_core::display::builtin_x_set_mouse_absolute_pixel_position_slice(ctx, args)
        },
        FixedMin2::Two
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "x-synchronize",
        |ctx, a0, a1| crate::emacs_core::display::builtin_x_synchronize_slice(ctx, &[a0, a1]),
        FixedMin2::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "x-translate-coordinates",
        |_ctx, a0, a1, a2, a3, a4, a5| {
            let args = &[a0, a1, a2, a3, a4, a5][..];
            crate::emacs_core::display::builtin_x_translate_coordinates_slice(args)
        },
        FixedMin6::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "x-uses-old-gtk-dialog",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::display::builtin_x_uses_old_gtk_dialog_slice(args)
        }
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "x-window-property",
        |_ctx, a0, a1, a2, a3, a4, a5| {
            let args = &[a0, a1, a2, a3, a4, a5][..];
            crate::emacs_core::display::builtin_x_window_property_slice(args)
        },
        FixedMin6::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "x-window-property-attributes",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::display::builtin_x_window_property_attributes_slice(args)
        },
        FixedMin3::One
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-wm-set-size-hint",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::display::builtin_x_wm_set_size_hint_slice(args)
        },
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "terminal-list",
        |_ctx| {
            let args = &[][..];
            crate::emacs_core::terminal::pure::builtin_terminal_list_slice(args)
        }
    )));
    crate::emacs_core::display_subrs::register_delete_terminal(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "imagep",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::image::builtin_imagep_slice(args)
        },
        FixedMin1::One
    )));
    crate::emacs_core::display_subrs::register_image_transforms_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "move-point-visually",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xdisp::builtin_move_point_visually_slice(args)
        },
        FixedMin1::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "lookup-image-map",
        |_ctx, a0, a1, a2| {
            let args = &[a0, a1, a2][..];
            crate::emacs_core::xdisp::builtin_lookup_image_map_slice(args)
        },
        FixedMin3::Three
    )));
    crate::emacs_core::display_subrs::register_current_bidi_paragraph_direction(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bidi-resolved-levels",
        |_ctx, a0| {
            let args = &[a0][..];
            crate::emacs_core::xdisp::builtin_bidi_resolved_levels_slice(args)
        },
        FixedMin1::Zero
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "bidi-find-overridden-directionality",
        |_ctx, a0, a1, a2, a3| {
            let args = &[a0, a1, a2, a3][..];
            crate::emacs_core::xdisp::builtin_bidi_find_overridden_directionality_slice(args)
        },
        FixedMin4::Three
    )));
    crate::emacs_core::display_subrs::register_move_to_window_line(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "long-line-optimizations-p",
        |ctx| {
            let args = &[][..];
            crate::emacs_core::xdisp::builtin_long_line_optimizations_p_slice(ctx, args)
        }
    )));

    // -- Native compilation compatibility --

    // -- DBus --
    //
    // Registered from `emacs_core::dbusbind` (GNU `syms_of_dbusbind`). The six
    // primitives exist only under `cfg(neomacs_have_dbus)`, matching
    // `#ifdef HAVE_DBUS`.

    // -- Lread --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "read-coding-system",
        |ctx, a0, a1| crate::emacs_core::minibuffer::builtin_read_coding_system_slice(
            ctx,
            &[a0, a1]
        ),
        FixedMin2::One
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "read-non-nil-coding-system",
        |ctx, a0| crate::emacs_core::minibuffer::builtin_read_non_nil_coding_system_slice(
            ctx,
            &[a0]
        ),
        FixedMin1::One
    )));

    // -- Base64/hash --
    ctx.register_subr(neovm_eval::emacs_core::builtins::strings::BASE64_ENCODE_STRING_SUBR);

    // -- Window builtins: `switch-to-buffer' (lisp/window.el:9558),
    // `display-buffer' (:8166) and `pop-to-buffer' (:9403) are Lisp and only
    // Lisp (DIVERGENCES.md 154).  The C primitives underneath them --
    // `set-window-buffer', `select-window', `set-buffer' -- stay registered.

    // -- Window tree / resize: `balance-windows' (lisp/window.el:6222),
    // `enlarge-window' (:3714), `shrink-window' (:3759) and `window-tree'
    // (:3999) are Lisp and only Lisp (DIVERGENCES.md 154).  They are written
    // over `window-resize-apply', `window-resize-apply-total' and
    // `frame-root-window', which are C DEFUNs and stay registered.

    evaluator_compatibility
        .initialize_event_properties(ctx)
        .register_public_eval(ctx)
        .finish();
}

#[cfg(test)]
mod zero_alloc_core_subr_ratchet_tests {
    #[test]
    fn core_subrs_registrar_uses_zero_alloc_dispatch() {
        let source = include_str!("subrs.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("production section of neovm-core builtins/subrs.rs");
        let vec_wrappers = production.matches("::std::vec![").count();
        let context_vec = production.matches("NativeFn::ContextVec").count();
        let no_context_vec = production.matches("NativeFn::NoContextVec").count();
        assert_eq!(
            vec_wrappers, 0,
            "neovm-core builtins/subrs.rs must not box fixed-arity arguments with ::std::vec!["
        );
        assert_eq!(
            context_vec, 0,
            "neovm-core builtins/subrs.rs must not register NativeFn::ContextVec descriptors; use NativeFn::ContextSlice or SubrSpec::fixed*"
        );
        assert_eq!(
            no_context_vec, 0,
            "neovm-core builtins/subrs.rs must not register NativeFn::NoContextVec descriptors; use NativeFn::ContextSlice or SubrSpec::fixed*"
        );
    }
}
