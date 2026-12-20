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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-window-configuration-change-hook",
        NativeFn::ContextSlice(
            crate::emacs_core::window_hooks::builtin_run_window_configuration_change_hook_slice
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-window-scroll-functions",
        NativeFn::ContextSlice(
            crate::emacs_core::window_hooks::builtin_run_window_scroll_functions
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "get-buffer-create",
        NativeFn::ContextSlice(|ctx, args| builtin_get_buffer_create_slice(ctx, args)),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "get-buffer",
        NativeFn::ContextSlice(|ctx, args| builtin_get_buffer_slice(&mut ctx.edit.buffers, args)),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_terminal_shader_video_xwidget(ctx);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::MAKE_INDIRECT_BUFFER_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "get-file-buffer",
        NativeFn::ContextSlice(|ctx, args| builtin_get_file_buffer_slice(ctx, args)),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "kill-buffer",
            NativeFn::ContextSlice(builtin_kill_buffer_slice),
            SubrArity::new(0, Some(1)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "replace-region-contents",
        NativeFn::ContextSlice(builtin_replace_region_contents_slice),
        SubrArity::new(3, Some(6)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "set-buffer-multibyte",
            NativeFn::ContextSlice(builtin_set_buffer_multibyte_slice),
            SubrArity::new(1, Some(1)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "kill-all-local-variables",
            NativeFn::ContextSlice(|ctx, args| builtin_kill_all_local_variables_slice(ctx, args)),
            SubrArity::new(0, Some(1)),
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
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "erase-buffer",
            NativeFn::ContextSlice(crate::emacs_core::editfns::builtin_erase_buffer_slice),
            SubrArity::new(0, Some(0)),
        ))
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "buffer-list",
        NativeFn::ContextSlice(builtin_buffer_list_slice),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "other-buffer",
        NativeFn::ContextSlice(builtin_other_buffer_slice),
        SubrArity::new(0, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-after",
        |ctx, arg| builtin_char_after_1(&mut ctx.edit.buffers, arg),
        FixedMin1::Zero
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COMMAND_MODES_SUBR);
    crate::emacs_core::display_subrs::register_format_mode_line(ctx);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "new-fontset",
            NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_new_fontset),
            SubrArity::new(2, Some(2)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "set-fontset-font",
            NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_set_fontset_font),
            SubrArity::new(3, Some(5)),
        ))
        .requires_eval_state(),
    );
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage02);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "file-name-completion",
        NativeFn::ContextSlice(crate::emacs_core::dired::builtin_file_name_completion_slice),
        SubrArity::new(2, Some(3)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage03);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::SLEEP_FOR_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::SET_SYNTAX_TABLE_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "forward-comment",
        NativeFn::ContextSlice(crate::emacs_core::syntax_entries::builtin_forward_comment_slice),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "backward-prefix-chars",
        NativeFn::ContextSlice(crate::emacs_core::syntax_entries::builtin_backward_prefix_chars),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "forward-word",
            NativeFn::ContextSlice(crate::emacs_core::syntax_entries::builtin_forward_word),
            SubrArity::new(0, Some(1)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("^p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "start-kbd-macro",
            NativeFn::ContextSlice(crate::emacs_core::kmacro::builtin_start_kbd_macro_slice),
            SubrArity::new(1, Some(2)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("P")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "end-kbd-macro",
            NativeFn::ContextSlice(crate::emacs_core::kmacro::builtin_end_kbd_macro_slice),
            SubrArity::new(0, Some(2)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "call-last-kbd-macro",
            NativeFn::ContextSlice(crate::emacs_core::kmacro::builtin_call_last_kbd_macro_slice),
            SubrArity::new(0, Some(2)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "execute-kbd-macro",
        NativeFn::ContextSlice(crate::emacs_core::kmacro::builtin_execute_kbd_macro_slice),
        SubrArity::new(1, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "store-kbd-macro-event",
        NativeFn::ContextSlice(crate::emacs_core::kmacro::builtin_store_kbd_macro_event_slice),
        SubrArity::new(1, Some(1)),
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
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "downcase-region",
            NativeFn::ContextSlice(crate::emacs_core::casefiddle_entries::builtin_downcase_region),
            SubrArity::new(2, Some(3)),
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "upcase-region",
            NativeFn::ContextSlice(
                crate::emacs_core::casefiddle_entries::builtin_upcase_region_slice
            ),
            SubrArity::new(2, Some(3)),
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "capitalize-region",
            NativeFn::ContextSlice(
                crate::emacs_core::casefiddle_entries::builtin_capitalize_region
            ),
            SubrArity::new(2, Some(3)),
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::Form(
                region_noncontiguous_interactive_spec,
            ),
        ),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "downcase-word",
            NativeFn::ContextSlice(crate::emacs_core::casefiddle_entries::builtin_downcase_word),
            SubrArity::new(1, Some(1)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "upcase-word",
            NativeFn::ContextSlice(crate::emacs_core::casefiddle_entries::builtin_upcase_word),
            SubrArity::new(1, Some(1)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "capitalize-word",
            NativeFn::ContextSlice(
                crate::emacs_core::casefiddle_entries::builtin_capitalize_word_slice
            ),
            SubrArity::new(1, Some(1)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("p")),
    );
    crate::emacs_core::display_subrs::register_selected_window(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "current-window-configuration",
        NativeFn::ContextSlice(
            crate::emacs_core::window_hooks::builtin_current_window_configuration_slice
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-window-configuration",
        NativeFn::ContextSlice(crate::emacs_core::window_hooks::builtin_set_window_configuration),
        SubrArity::new(1, Some(3)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "old-selected-frame",
            NativeFn::ContextSlice(builtin_old_selected_frame_slice),
            SubrArity::new(0, Some(0)),
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    crate::emacs_core::display_subrs::register_selected_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "mouse-pixel-position",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_mouse_pixel_position_slice
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "mouse-position",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_mouse_position_slice),
        SubrArity::new(0, Some(0)),
    )));
    crate::emacs_core::display_subrs::register_next_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-id",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_id),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-root-frame",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_root_frame),
        SubrArity::new(0, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_x_open_connection(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "call-interactively",
        NativeFn::ContextSlice(crate::emacs_core::interactive::builtin_call_interactively),
        SubrArity::new(1, Some(3)),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COMMANDP_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "command-remapping",
        NativeFn::ContextSlice(crate::emacs_core::interactive::builtin_command_remapping),
        SubrArity::new(1, Some(3)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "key-binding",
        NativeFn::ContextSlice(crate::emacs_core::interactive::builtin_key_binding_slice),
        SubrArity::new(1, Some(4)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "where-is-internal",
        NativeFn::ContextSlice(crate::emacs_core::interactive::builtin_where_is_internal_slice),
        SubrArity::new(1, Some(5)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "this-command-keys",
        NativeFn::ContextSlice(crate::emacs_core::interactive::builtin_this_command_keys_slice),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_slice),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-from-minibuffer",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_from_minibuffer_slice),
        SubrArity::new(1, Some(7)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-string",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_string_slice),
        SubrArity::new(1, Some(5)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "completing-read",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_completing_read_slice),
        SubrArity::new(2, Some(8)),
    )));
    // `read-number' is not here: it is a `defun' at lisp/subr.el:3725 over
    // `read-from-minibuffer', and GNU's "n" interactive code letter reaches
    // it through the function cell (src/callint.c:645) (DIVERGENCES.md 152).
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-buffer",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_buffer_slice),
        SubrArity::new(1, Some(4)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-command",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_command_slice),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-variable",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_variable_slice),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::TRY_COMPLETION_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::ALL_COMPLETIONS_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::TEST_COMPLETION_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "completion--flex-cost-gotoh",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_flex_cost_gotoh_slice),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "input-pending-p",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_input_pending_p_slice),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "discard-input",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_discard_input_slice),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "current-input-mode",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_current_input_mode_slice),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-input-mode",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_set_input_mode_slice),
        SubrArity::new(3, Some(4)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-input-interrupt-mode",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_set_input_interrupt_mode_slice),
        SubrArity::new(1, Some(1)),
    )));
    // Keyboard audit Finding 16: register insert-special-event
    // (mirrors GNU `Finsert_special_event` at
    // `src/keyboard.c:12060`). Routes to the same unread queue
    // helper as `unread-command-events`, since neomacs treats
    // every Lisp-side event push the same way.
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "insert-special-event",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_insert_special_event),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-key-sequence",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_read_key_sequence_slice),
        SubrArity::new(1, Some(6)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-key-sequence-vector",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_read_key_sequence_vector_slice),
        SubrArity::new(1, Some(6)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minibufferp",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_minibufferp_ctx_slice),
        SubrArity::new(0, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minibuffer-contents",
        NativeFn::ContextSlice(
            crate::emacs_core::minibuffer::builtin_minibuffer_contents_ctx_slice
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minibuffer-contents-no-properties",
        NativeFn::ContextSlice(
            crate::emacs_core::minibuffer::builtin_minibuffer_contents_no_properties_ctx_slice,
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minibuffer-depth",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_minibuffer_depth_ctx_slice),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "exit-recursive-edit",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_exit_recursive_edit_slice
            ),
            SubrArity::new(0, Some(0)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "abort-recursive-edit",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_abort_recursive_edit_slice
            ),
            SubrArity::new(0, Some(0)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COPY_MARKER_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-char-exclusive",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_read_char_exclusive_slice),
        SubrArity::new(0, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "following-char",
        crate::emacs_core::editfns::builtin_following_char_0,
    )));
    crate::emacs_core::display_subrs::register_face_font(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage04);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "file-attributes",
        NativeFn::ContextSlice(crate::emacs_core::dired::builtin_file_attributes_slice),
        SubrArity::new(1, Some(2)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage05);
    crate::emacs_core::display_subrs::register_frame_parameter(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-char",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_read_char_slice),
        SubrArity::new(0, Some(3)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "minibuffer-innermost-command-loop-p",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_minibuffer_innermost_command_loop_p_ctx_slice,
            ),
            SubrArity::new(0, Some(1)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "recursive-edit",
            NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_recursive_edit_slice),
            SubrArity::new(0, Some(0)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-event",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_read_event_slice),
        SubrArity::new(0, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "expt",
        NativeFn::ContextSlice(|_ctx, args| builtin_expt_slice(args)),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::IDENTITY_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "propertize",
        NativeFn::ContextSlice(|_ctx, args| builtin_propertize_slice(args)),
        SubrArity::new(1, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "capitalize",
        NativeFn::ContextSlice(crate::emacs_core::casefiddle_entries::builtin_capitalize_in_state),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_internal_lisp_face_p(ctx);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_eval::COPY_SYNTAX_TABLE_SUBR);
    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::STANDARD_SYNTAX_TABLE_SUBR);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage06);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "group-gid",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::identity_commands::builtin_group_gid_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "group-real-gid",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::identity_commands::builtin_group_real_gid_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    crate::emacs_core::display_subrs::register_set_frame_size_and_position_pixelwise(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "mouse-position-in-root-frame",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_mouse_position_in_root_frame
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-load-color-file",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_x_load_color_file_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "display--update-for-mouse-movement",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_display_update_for_mouse_movement_slice
        ),
        SubrArity::new(3, Some(3)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage07);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "describe-buffer-bindings",
            NativeFn::ContextSlice(
                crate::emacs_core::keymap::builtin_describe_buffer_bindings_slice
            ),
            SubrArity::new(1, Some(3)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "face-attributes-as-vector",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_face_attributes_as_vector_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_font_get_system_font(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "fontset-font",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_fontset_font),
        SubrArity::new(2, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame--set-was-invisible",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_frame_set_was_invisible_slice
        ),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-after-make-frame",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_after_make_frame),
        SubrArity::new(2, Some(2)),
    )));
    crate::emacs_core::display_subrs::register_frame_ancestor_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-font-cache",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_font_cache),
        SubrArity::new(0, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_frame_internal_border_width(ctx);
    crate::emacs_core::display_subrs::register_frame_right_divider_width(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-scroll-bar-height",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_scroll_bar_height),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame-scroll-bar-width",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_frame_scroll_bar_width),
        SubrArity::new(0, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_frame_window_state_change(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-available-p",
        NativeFn::ContextSlice(|_ctx, args| gnutls::builtin_gnutls_available_p(args)),
        SubrArity::new(0, Some(0)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage08);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-ciphers",
        NativeFn::ContextSlice(|_ctx, args| gnutls::builtin_gnutls_ciphers(args)),
        SubrArity::new(0, Some(0)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage09);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-digests",
        NativeFn::ContextSlice(|_ctx, args| gnutls::builtin_gnutls_digests(args)),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-error-fatalp",
        NativeFn::ContextSlice(gnutls::builtin_gnutls_error_fatalp_with_ctx),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-error-string",
        NativeFn::ContextSlice(gnutls::builtin_gnutls_error_string_with_ctx),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-errorp",
        NativeFn::ContextSlice(|ctx, args| gnutls::builtin_gnutls_errorp_slice(
            args,
            ctx.symbol_mode()
        )),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-format-certificate",
        NativeFn::ContextSlice(|_ctx, args| gnutls::builtin_gnutls_format_certificate_slice(args)),
        SubrArity::new(1, Some(1)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage10);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-hash-digest",
        NativeFn::ContextSlice(|ctx, args| {
            gnutls::builtin_gnutls_hash_digest_slice(args, ctx.symbol_mode())
        }),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-hash-mac",
        NativeFn::ContextSlice(|ctx, args| gnutls::builtin_gnutls_hash_mac_slice(
            args,
            ctx.symbol_mode()
        )),
        SubrArity::new(3, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-macs",
        NativeFn::ContextSlice(|_ctx, args| gnutls::builtin_gnutls_macs(args)),
        SubrArity::new(0, Some(0)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage11);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-peer-status-warning-describe",
        NativeFn::ContextSlice(|ctx, args| {
            gnutls::builtin_gnutls_peer_status_warning_describe_slice(args, ctx.symbol_mode())
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-symmetric-decrypt",
        NativeFn::ContextSlice(|ctx, args| {
            gnutls::builtin_gnutls_symmetric_decrypt(args, ctx.symbol_mode())
        }),
        SubrArity::new(4, Some(5)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "gnutls-symmetric-encrypt",
        NativeFn::ContextSlice(|ctx, args| {
            gnutls::builtin_gnutls_symmetric_encrypt_slice(args, ctx.symbol_mode())
        }),
        SubrArity::new(4, Some(5)),
    )));
    crate::emacs_core::display_subrs::register_handle_switch_frame(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "help--describe-vector",
        NativeFn::ContextSlice(crate::emacs_core::keymap::builtin_help_describe_vector_slice),
        SubrArity::new(7, Some(7)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "init-image-library",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display_entries::builtin_init_image_library(args, ctx.symbol_mode())
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-set-lisp-face-attribute-from-resource",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_internal_set_lisp_face_attribute_from_resource),
        SubrArity::new(3, Some(4)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "dump-emacs-portable",
        NativeFn::ContextSlice(
            crate::emacs_core::system_entries::builtin_dump_emacs_portable_slice
        ),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "keymap--get-keyelt",
        NativeFn::ContextSlice(crate::emacs_core::keymap::builtin_keymap_get_keyelt),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "lower-frame",
            NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_lower_frame_slice),
            SubrArity::new(0, Some(1)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "make-temp-file-internal",
        NativeFn::ContextSlice(
            crate::emacs_core::system_entries::builtin_make_temp_file_internal_slice
        ),
        SubrArity::new(4, Some(4)),
    )));
    // `memory-limit' is not here: it is a `defun' at lisp/subr.el:3574 over
    // `process-attributes', which IS registered (src/process.c)
    // (DIVERGENCES.md 152).
    crate::emacs_core::display_subrs::register_make_frame_invisible(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "menu-bar-menu-at-x-y",
        NativeFn::ContextSlice(crate::emacs_core::keymap::builtin_menu_bar_menu_at_x_y_slice),
        SubrArity::new(2, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "module-load",
        NativeFn::ContextSlice(crate::emacs_core::system_entries::builtin_module_load),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "obarray-make",
        NativeFn::ContextSlice(|_ctx, args| builtin_obarray_make_slice(args)),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "open-dribble-file",
            NativeFn::ContextSlice(crate::emacs_core::system_entries::builtin_open_dribble_file),
            SubrArity::new(1, Some(1)),
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String("FOpen dribble file: "),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "play-sound-internal",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::sound::builtin_play_sound_internal_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "query-fontset",
        NativeFn::ContextSlice(|ctx, args| builtin_query_fontset_slice(ctx, args)),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-positioning-symbols",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::minibuffer::builtin_read_impl_slice(ctx, args, true)
        }),
        SubrArity::new(0, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_neomacs_frame_snapshot(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "record",
        NativeFn::ContextSlice(|_ctx, args| builtin_record_slice(args)),
        SubrArity::new(1, None),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "reconsider-frame-fonts",
        NativeFn::ContextSlice(builtin_reconsider_frame_fonts_slice),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "redirect-debugging-output",
            NativeFn::ContextSlice(
                crate::emacs_core::system_entries::builtin_redirect_debugging_output_slice
            ),
            SubrArity::new(1, Some(2)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-mouse-pixel-position",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_set_mouse_pixel_position
        ),
        SubrArity::new(3, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-mouse-position",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_set_mouse_position),
        SubrArity::new(3, Some(3)),
    )));
    crate::emacs_core::display_subrs::register_set_window_new_normal(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "tool-bar-pixel-width",
        NativeFn::ContextSlice(builtin_tool_bar_pixel_width_slice),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "tty-display-pixel-height",
        NativeFn::ContextSlice(
            crate::emacs_core::display_entries::builtin_tty_display_pixel_height
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "tty-display-pixel-width",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_tty_display_pixel_width),
        SubrArity::new(0, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_tty_frame_at(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "unicode-property-table-internal",
        NativeFn::ContextSlice(
            crate::emacs_core::chartable_entries::builtin_unicode_property_table_internal_slice
        ),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "xw-color-defined-p",
            NativeFn::ContextSlice(|ctx, args| {
                crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx_slice(ctx, args)
            }),
            SubrArity::new(1, Some(2)),
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    // `color-defined-p' is lisp/faces.el:1923, not a DEFUN (DIVERGENCES.md
    // 154).  Its body dispatches on `display-graphic-p' to `xw-color-defined-p'
    // -- registered immediately above, and a C DEFUN in GNU -- or to
    // `tty-color-translate'.  Registering the graphical arm under the generic
    // name skipped that dispatch.
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "xw-color-values",
            NativeFn::ContextSlice(|ctx, args| {
                crate::emacs_core::xfaces::builtin_xw_color_values_ctx_slice(ctx, args)
            }),
            SubrArity::new(1, Some(2)),
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    // `color-values' is lisp/faces.el:1940, not a DEFUN (DIVERGENCES.md 154),
    // and dispatches the same way: `xw-color-values' (above, a C DEFUN) or
    // `tty-color-values'.
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "xw-display-color-p",
            NativeFn::ContextSlice(|ctx, args| builtin_xw_display_color_p_ctx_slice(ctx, args)),
            SubrArity::new(0, Some(1)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "remember-mouse-glyph",
        NativeFn::ContextSlice(crate::emacs_core::display_entries::builtin_remember_mouse_glyph),
        SubrArity::new(3, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "ntake",
        NativeFn::ContextSlice(|_ctx, args| builtin_ntake_slice(args)),
        SubrArity::new(2, Some(2)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage13);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "window-configuration-p",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::window_hooks::builtin_window_configuration_p(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "window-configuration-frame",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::window_hooks::builtin_window_configuration_frame(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "window-configuration-equal-p",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::window_hooks::builtin_window_configuration_equal_p(args)
        }),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-input-meta-mode",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::keyboard::builtin_set_input_meta_mode_slice(args)
        }),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-output-flow-control",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::keyboard::builtin_set_output_flow_control_slice(args)
        }),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-quit-char",
        NativeFn::ContextSlice(crate::emacs_core::keyboard::builtin_set_quit_char_slice),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "top-level",
            NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_top_level_slice),
            SubrArity::new(0, Some(0)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    crate::emacs_core::display_subrs::register_window_text_pixel_size(ctx);
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage14);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "directory-files-and-attributes",
        NativeFn::ContextSlice(
            crate::emacs_core::dired::builtin_directory_files_and_attributes_slice
        ),
        SubrArity::new(1, Some(6)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage15);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "file-name-all-completions",
        NativeFn::ContextSlice(crate::emacs_core::dired::builtin_file_name_all_completions_slice),
        SubrArity::new(2, Some(2)),
    )));
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage16);
    crate::emacs_core::display_subrs::register_active_minibuffer_window(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minor-mode-key-binding",
        NativeFn::ContextSlice(
            crate::emacs_core::interactive::builtin_minor_mode_key_binding_slice
        ),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "this-command-keys-vector",
        NativeFn::ContextSlice(
            crate::emacs_core::interactive::builtin_this_command_keys_vector_slice
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "this-single-command-keys",
            NativeFn::ContextSlice(
                crate::emacs_core::interactive::builtin_this_single_command_keys_slice
            ),
            SubrArity::new(0, Some(0)),
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "this-single-command-raw-keys",
            NativeFn::ContextSlice(
                crate::emacs_core::interactive::builtin_this_single_command_raw_keys_slice,
            ),
            SubrArity::new(0, Some(0)),
        ))
        .placeholder(NoEvalPlaceholder::Nil),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "clear-this-command-keys",
        NativeFn::ContextSlice(
            crate::emacs_core::interactive::builtin_clear_this_command_keys_slice
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "waiting-for-user-input-p",
        NativeFn::ContextSlice(
            crate::emacs_core::keyboard::builtin_waiting_for_user_input_p_ctx_slice
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "minibuffer-prompt",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_minibuffer_prompt_ctx_slice),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "minibuffer-prompt-end",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_minibuffer_prompt_end_ctx_slice
            ),
            SubrArity::new(0, Some(0)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "innermost-minibuffer-p",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_innermost_minibuffer_p_ctx
            ),
            SubrArity::new(0, Some(1)),
        ))
        .requires_eval_state(),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "abort-minibuffers",
            NativeFn::ContextSlice(
                crate::emacs_core::minibuffer::builtin_abort_minibuffers_ctx_slice
            ),
            SubrArity::new(0, Some(0)),
        ))
        .interactive(crate::emacs_core::interactive::BuiltinInteractiveSpec::String("")),
    );
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "upcase-initials-region",
            NativeFn::ContextSlice(
                crate::emacs_core::casefiddle_entries::builtin_upcase_initials_region
            ),
            SubrArity::new(2, Some(3)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "ash",
        NativeFn::ContextSlice(|_ctx, args| builtin_ash_slice(args)),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::types::BUFFERP_SUBR);

    ctx.register_subr(neovm_eval::emacs_core::builtins::misc_pure::REVERSE_SUBR);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "make-list",
        NativeFn::ContextSlice(|_ctx, args| crate::emacs_core::misc::builtin_make_list_slice(args)),
        SubrArity::new(2, Some(2)),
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
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "string-to-unibyte",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::misc::builtin_string_to_unibyte_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(neovm_eval::emacs_core::builtins::collections::HASH_TABLE_COUNT_SUBR);

    // -- Float / math / conversion --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "float",
        NativeFn::ContextSlice(|_ctx, args| builtin_float(args)),
        SubrArity::new(1, Some(1)),
    )));

    // -- File I/O --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "file-attributes-lessp",
        NativeFn::ContextSlice(crate::emacs_core::dired::builtin_file_attributes_lessp_slice),
        SubrArity::new(2, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "system-users",
        NativeFn::ContextSlice(
            |_ctx, args| crate::emacs_core::dired::builtin_system_users_slice(args)
        ),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "system-groups",
        NativeFn::ContextSlice(
            |_ctx, args| crate::emacs_core::dired::builtin_system_groups_slice(args)
        ),
        SubrArity::new(0, Some(0)),
    )));

    // -- User / editfns --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "user-uid",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::identity_commands::builtin_user_uid_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "user-real-uid",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::identity_commands::builtin_user_real_uid_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));

    // -- Time/date --
    neovm_system::emacs_core::stages::register_subrs(ctx, SubrSegment::Stage17);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "format-time-string",
        NativeFn::ContextSlice(
            crate::emacs_core::format_time_entries::builtin_format_time_string_in_context_slice,
        ),
        SubrArity::new(1, Some(3)),
    )));

    // -- Case/char --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "upcase-initials",
        NativeFn::ContextSlice(
            crate::emacs_core::casefiddle_entries::builtin_upcase_initials_in_state
        ),
        SubrArity::new(1, Some(1)),
    )));

    // -- Font/face --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-lisp-face-attribute-values",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_internal_lisp_face_attribute_values_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_internal_lisp_face_equal_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "face-attribute-relative-p",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::xfaces::face_attribute_relative_p(&args, ctx.symbol_mode())
        }),
        SubrArity::new(2, Some(2)),
    )));
    crate::emacs_core::display_subrs::register_merge_face_attribute(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "color-supported-p",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::xfaces::builtin_color_supported_p_slice(ctx, args)
        }),
        SubrArity::new(1, Some(3)),
    )));
    crate::emacs_core::display_subrs::register_color_distance(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "color-values-from-color-spec",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_color_values_from_color_spec_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-face-x-get-resource",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::xfaces::builtin_internal_face_x_get_resource_slice(ctx, args)
        }),
        SubrArity::new(2, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-set-font-selection-order",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_internal_set_font_selection_order_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-set-alternative-font-family-alist",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::xfaces::builtin_internal_set_alternative_font_family_alist_slice(
                ctx, args,
            )
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "internal-set-alternative-font-registry-alist",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xfaces::builtin_internal_set_alternative_font_registry_alist_slice(
                args,
            )
        }),
        SubrArity::new(1, Some(1)),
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

    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "yes-or-no-p",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_yes_or_no_p_slice),
        SubrArity::new(1, Some(1)),
    )));

    // -- Dispnew --
    crate::emacs_core::display_subrs::register_redraw_display(ctx);
    ctx.register_subr(
        crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "open-termscript",
            NativeFn::ContextSlice(|_ctx, args| {
                crate::emacs_core::dispnew::pure::builtin_open_termscript_slice(args)
            }),
            SubrArity::new(1, Some(1)),
        ))
        .interactive(
            crate::emacs_core::interactive::BuiltinInteractiveSpec::String(
                "FOpen termscript file: ",
            ),
        ),
    );
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "ding",
        NativeFn::ContextSlice(
            |_ctx, args| crate::emacs_core::dispnew::pure::builtin_ding_slice(args)
        ),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "frame--z-order-lessp",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::dispnew::pure::builtin_frame_z_order_lessp_slice(args)
        }),
        SubrArity::new(2, Some(2)),
    )));
    crate::emacs_core::display_subrs::register_force_window_update(ctx);

    // -- Display/terminal --
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-export-frames",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_export_frames_slice(args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-backspace-delete-keys-p",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_backspace_delete_keys_p_eval_slice(ctx, args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-change-window-property",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_change_window_property_slice(args)
        }),
        SubrArity::new(2, Some(7)),
    )));
    crate::emacs_core::display_subrs::register_x_focus_frame(ctx);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-get-local-selection",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_get_local_selection_slice(args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-get-modifier-masks",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_get_modifier_masks_slice(args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-get-selection-internal",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_get_selection_internal_slice(args)
        }),
        SubrArity::new(2, Some(4)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-display-list",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_display_list_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-disown-selection-internal",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_disown_selection_internal_slice(args)
        }),
        SubrArity::new(1, Some(3)),
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-delete-window-property",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_delete_window_property_slice(args)
        }),
        SubrArity::new(1, Some(3)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-frame-edges",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_frame_edges_slice(ctx, args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-frame-geometry",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_frame_geometry_slice(ctx, args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-frame-list-z-order",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_frame_list_z_order_slice(args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-frame-restack",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_frame_restack_slice(args)
        }),
        SubrArity::new(2, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-family-fonts",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_family_fonts_slice(args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-get-atom-name",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_get_atom_name_eval_slice(ctx, args)
        }),
        SubrArity::new(1, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-mouse-absolute-pixel-position",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_mouse_absolute_pixel_position_slice(ctx, args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-own-selection-internal",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_own_selection_internal_slice(args)
        }),
        SubrArity::new(2, Some(3)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-parse-geometry",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_parse_geometry_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_x_popup_dialog(ctx);
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-register-dnd-atom",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_register_dnd_atom_slice(args)
        }),
        SubrArity::new(1, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-selection-exists-p",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_selection_exists_p_slice(args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-selection-owner-p",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_selection_owner_p_slice(args)
        }),
        SubrArity::new(0, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-hide-tip",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_hide_tip_eval_slice(ctx, args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-internal-focus-input-context",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_internal_focus_input_context_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-send-client-message",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_send_client_message_slice(args)
        }),
        SubrArity::new(6, Some(6)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-show-tip",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_show_tip_eval_slice(ctx, args)
        }),
        SubrArity::new(1, Some(6)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-set-mouse-absolute-pixel-position",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::display::builtin_x_set_mouse_absolute_pixel_position_slice(ctx, args)
        }),
        SubrArity::new(2, Some(2)),
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-synchronize",
        NativeFn::ContextSlice(crate::emacs_core::display::builtin_x_synchronize_slice),
        SubrArity::new(1, Some(2)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-translate-coordinates",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_translate_coordinates_slice(args)
        }),
        SubrArity::new(1, Some(6)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-uses-old-gtk-dialog",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_uses_old_gtk_dialog_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    #[cfg(not(target_os = "macos"))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-window-property",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_window_property_slice(args)
        }),
        SubrArity::new(1, Some(6)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-window-property-attributes",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_window_property_attributes_slice(args)
        }),
        SubrArity::new(1, Some(3)),
    )));
    #[cfg(not(any(windows, target_os = "macos")))]
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "x-wm-set-size-hint",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::display::builtin_x_wm_set_size_hint_slice(args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "terminal-list",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::terminal::pure::builtin_terminal_list_slice(args)
        }),
        SubrArity::new(0, Some(0)),
    )));
    crate::emacs_core::display_subrs::register_delete_terminal(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "imagep",
        NativeFn::ContextSlice(|_ctx, args| crate::emacs_core::image::builtin_imagep_slice(args)),
        SubrArity::new(1, Some(1)),
    )));
    crate::emacs_core::display_subrs::register_image_transforms_p(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "move-point-visually",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xdisp::builtin_move_point_visually_slice(args)
        }),
        SubrArity::new(1, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "lookup-image-map",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xdisp::builtin_lookup_image_map_slice(args)
        }),
        SubrArity::new(3, Some(3)),
    )));
    crate::emacs_core::display_subrs::register_current_bidi_paragraph_direction(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "bidi-resolved-levels",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xdisp::builtin_bidi_resolved_levels_slice(args)
        }),
        SubrArity::new(0, Some(1)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "bidi-find-overridden-directionality",
        NativeFn::ContextSlice(|_ctx, args| {
            crate::emacs_core::xdisp::builtin_bidi_find_overridden_directionality_slice(args)
        }),
        SubrArity::new(3, Some(4)),
    )));
    crate::emacs_core::display_subrs::register_move_to_window_line(ctx);
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "long-line-optimizations-p",
        NativeFn::ContextSlice(|ctx, args| {
            crate::emacs_core::xdisp::builtin_long_line_optimizations_p_slice(ctx, args)
        }),
        SubrArity::new(0, Some(0)),
    )));

    // -- Native compilation compatibility --

    // -- DBus --
    //
    // Registered from `emacs_core::dbusbind` (GNU `syms_of_dbusbind`). The six
    // primitives exist only under `cfg(neomacs_have_dbus)`, matching
    // `#ifdef HAVE_DBUS`.

    // -- Lread --
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-coding-system",
        NativeFn::ContextSlice(crate::emacs_core::minibuffer::builtin_read_coding_system_slice),
        SubrArity::new(1, Some(2)),
    )));
    ctx.register_subr(crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "read-non-nil-coding-system",
        NativeFn::ContextSlice(
            crate::emacs_core::minibuffer::builtin_read_non_nil_coding_system_slice
        ),
        SubrArity::new(1, Some(1)),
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
