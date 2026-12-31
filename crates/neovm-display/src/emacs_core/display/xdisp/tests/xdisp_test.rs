#[cfg(test)]
#[path = "fontification_admission_test.rs"]
mod fontification_admission_test;

use super::*;
use crate::emacs_core::image_catalog::{
    ImageCatalog, ImageId, ImageLayoutExtent, ImageLoadAttempt, ImageLoadToken, ImageLookup,
    ImageMaskKind, ImageResolveRequest, ImageSizeLimit, ReadyImage, ResolvedImageMetadata,
};
use crate::window::DisplayFrameTestExt;
use malachite::Integer;
use neovm_edit::buffer::buffer::BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM;
use neovm_edit::buffer::{BufferTextBackendKind, CharPos0, LispCharPos1};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::DisplayHost;
use neovm_eval::emacs_core::eval::VariableView;
use neovm_eval::emacs_core::eval::data::display_spec::display_prop_replacing_p;
use neovm_value::error::FlowKind;
use neovm_value::intern::intern;
use neovm_value::value::{
    StringTextPropertyRun, ValueKind, get_string_text_properties_table_for_value,
    set_string_text_properties_for_value,
};

fn interactive_context() -> Context {
    crate::test_utils::xdisp_test_upper_layer_helpers::interactive_context(|| {
        neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime())
    })
}

fn pixel_size_tty_context() -> (Context, i64) {
    crate::test_utils::xdisp_test_upper_layer_helpers::pixel_size_tty_context(|| {
        neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime())
    })
}

#[path = "approx_window_text_test.rs"]
mod approx_window_text_test;

#[cfg(test)]
#[path = "mode_line_plain_field_test.rs"]
mod mode_line_plain_field_test;

#[cfg(test)]
#[path = "mode_line_numeric_padding_test.rs"]
mod mode_line_numeric_padding_test;

#[cfg(test)]
#[path = "mode_line_incremental_lifetimes_test.rs"]
mod mode_line_incremental_lifetimes;

#[cfg(test)]
#[path = "posn_extent_fixture_test.rs"]
mod posn_extent_fixture_test;

#[cfg(test)]
#[path = "posn_boundary_anchor_test.rs"]
mod posn_boundary_anchor_test;

#[cfg(test)]
#[path = "posn_frame_pool_test.rs"]
mod posn_frame_pool_test;
use crate::test_utils::xdisp_test_upper_layer_helpers::utf8_locale_terminal;
use crate::window::DisplayWindowExt;
use posn_extent_fixture_test::{PosnExtentFixtureGuard, install_accepted_tty_fixture_rows};

fn implemented_text_backends() -> impl Iterator<Item = BufferTextBackendKind> {
    BufferTextBackendKind::implemented_variants()
}

fn convert_current_buffer_text_backend(eval: &mut Context, kind: BufferTextBackendKind) {
    let implemented_kind = kind.implemented().expect("test backend is implemented");
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("current buffer")
        .convert_text_backend_kind(implemented_kind);
}

fn fragment_current_buffer(eval: &mut Context, text: &str) {
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let buffer = eval
        .edit
        .buffers
        .get_mut(buffer_id)
        .expect("current buffer");
    buffer.insert(text);

    let first_fragment = text.find('\n').unwrap_or(text.len()).min(text.len());
    buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(first_fragment));
    buffer.insert("tmp");
    buffer.delete_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
        first_fragment,
        first_fragment + "tmp".len(),
    ));

    let second_fragment = text.len().saturating_sub(1);
    buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(second_fragment));
    buffer.insert("xx");
    buffer.delete_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(
        second_fragment,
        second_fragment + "xx".len(),
    ));

    assert_eq!(buffer.buffer_string(), text);
}

#[test]
fn test_register_bootstrap_vars_include_tab_bar_display_vars() {
    crate::test_utils::init_test_tracing();
    let mut obarray = neovm_value::symbol::Obarray::new();
    neovm_eval::emacs_core::eval::register_xdisp_bootstrap_vars_for_test(&mut obarray);

    assert_eq!(
        obarray.symbol_value_copied("inhibit-redisplay"),
        Some(Value::NIL)
    );
    assert_eq!(
        obarray.symbol_value_copied("auto-resize-tab-bars"),
        Some(Value::T)
    );
    // `auto-raise-tab-bar-buttons' is a GNU `DEFVAR_BOOL' (`src/xdisp.c:38704'),
    // so it is declared by `defvar_bool::GNU_BOOL_VARIABLES' rather than here.
    assert_eq!(
        obarray.symbol_value_copied("tab-bar-border"),
        Some(Value::symbol("internal-border-width"))
    );
    assert_eq!(
        obarray.symbol_value_copied("tab-bar-button-margin"),
        Some(Value::fixnum(1))
    );
    assert_eq!(
        obarray.symbol_value_copied("fontification-functions"),
        Some(Value::NIL)
    );
    assert!(obarray.is_special("fontification-functions"));
    let fontification_functions = intern("fontification-functions");
    assert!(
        obarray
            .blv(fontification_functions)
            .is_some_and(|blv| blv.local_if_set)
    );
    for name in [
        "wrap-prefix",
        "line-prefix",
        "display-line-numbers",
        "display-line-numbers-width",
        "display-line-numbers-widen",
        "display-line-numbers-offset",
        "display-fill-column-indicator",
        "display-fill-column-indicator-column",
        "display-fill-column-indicator-character",
    ] {
        let id = intern(name);
        assert!(obarray.is_special(name), "{name} should be special");
        assert!(
            obarray.blv(id).is_some_and(|blv| blv.local_if_set),
            "{name} should be buffer-local-on-set"
        );
    }
    assert_eq!(
        obarray.default_value_id_copied(intern("display-line-numbers-offset")),
        Some(Value::fixnum(0))
    );
}

#[test]
fn display_line_numbers_assignment_is_buffer_local_on_set() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str("(setq display-line-numbers t)")
        .expect("setq display-line-numbers");
    let buffer = eval.edit.buffers.current_buffer().expect("current buffer");
    assert_eq!(
        buffer.get_buffer_local("display-line-numbers"),
        Some(Value::T)
    );
    assert_eq!(
        eval.obarray()
            .default_value_id_copied(intern("display-line-numbers")),
        Some(Value::NIL)
    );
}

#[test]
fn test_format_mode_line() {
    crate::test_utils::init_test_tracing();
    let result =
        builtin_format_mode_line(&[Value::string("test"), Value::symbol("default")]).unwrap();
    assert_eq!(result, Value::string(""));

    let result =
        builtin_format_mode_line(&[Value::string("test"), Value::symbol("default"), Value::NIL])
            .unwrap();
    assert_eq!(result, Value::string(""));

    let err = builtin_format_mode_line(&[
        Value::string("test"),
        Value::symbol("default"),
        Value::symbol("window"),
    ])
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err = builtin_format_mode_line(&[
        Value::string("test"),
        Value::symbol("default"),
        Value::NIL,
        Value::symbol("buffer"),
    ])
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    assert!(builtin_format_mode_line(&[]).is_err());
}

#[test]
fn test_format_mode_line_eval_optional_designators() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-format", 80, 24, buffer_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let ok = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%b"),
            Value::NIL,
            Value::fixnum(window_id),
            Value::make_buffer(buffer_id),
        ],
    )
    .unwrap();
    // %b expands to the current buffer name
    let buf_name = eval
        .edit
        .buffers
        .current_buffer()
        .map(|b| b.name_runtime_string_owned())
        .unwrap_or_default();
    assert_eq!(ok, Value::string(buf_name));

    let err = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::string("%b"), Value::NIL, Value::string("x")],
    )
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%b"),
            Value::NIL,
            Value::NIL,
            Value::string("x"),
        ],
    )
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_format_mode_line_noninteractive_returns_empty_after_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());

    let rendered = builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%b")]).unwrap();
    assert_eq!(rendered, Value::string(""));

    let err = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::string("%b"), Value::NIL, Value::string("x")],
    )
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_resolve_live_window_display_context_uses_selected_window_buffer_point() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let selected_buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-selected-point", 800, 600, selected_buffer_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buffer = eval
            .edit
            .buffers
            .get_mut(selected_buffer_id)
            .expect("selected window buffer");
        buffer.insert("abc\ndef\n");
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(5));
    }
    let other_id = eval.edit.buffers.create_buffer("*other*");
    eval.edit.buffers.set_current(other_id);

    let ctx = resolve_live_window_display_context(
        &eval.frame_manager(),
        &eval.edit.buffers,
        Some(&Value::make_window(selected_window.0)),
    )
    .expect("display context")
    .expect("selected window context");

    assert_eq!(ctx.window_point, LispCharPos1::from_one_based_usize(6));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(other_id));
}

#[test]
fn test_format_mode_line_eval_uses_explicit_buffer_instead_of_current_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let saved_current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let other_id = eval.edit.buffers.create_buffer("*other*");

    let ok = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%b"),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .unwrap();

    assert_eq!(ok, Value::string("*other*"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(saved_current));
}

#[test]
fn test_format_mode_line_eval_uses_window_buffer_instead_of_current_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let saved_current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-window", 80, 24, saved_current);
    let other_id = eval.edit.buffers.create_buffer("*window*");
    let window_id = {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let selected = frame.selected_window;
        let window = frame
            .find_window_mut(selected)
            .expect("selected window on frame");
        match window {
            crate::window::Window::Leaf { buffer_id, .. } => *buffer_id = other_id,
            other => panic!("expected leaf window, got {:?}", other),
        }
        selected.0 as i64
    };

    let ok = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%b"),
            Value::NIL,
            Value::make_window(window_id as u64),
            Value::NIL,
        ],
    )
    .unwrap();

    assert_eq!(ok, Value::string("*window*"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(saved_current));
}

#[test]
fn test_format_mode_line_omitted_buffer_uses_selected_window_buffer_and_point() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let selected_buf = eval.edit.buffers.create_buffer("*selected-win*");
    let other_buf = eval.edit.buffers.create_buffer("*other-current*");
    eval.edit
        .buffers
        .get_mut(selected_buf)
        .expect("selected buf")
        .insert("alpha\nbeta\ngamma\n");
    eval.edit
        .buffers
        .get_mut(selected_buf)
        .expect("selected buf")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(8));
    eval.edit
        .buffers
        .get_mut(other_buf)
        .expect("other buf")
        .insert("x");
    eval.edit
        .buffers
        .get_mut(other_buf)
        .expect("other buf")
        .goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    let _frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-default-win", 80, 24, selected_buf);
    eval.edit.buffers.set_current(other_buf);

    let implicit_name = builtin_format_mode_line_ctx(&mut eval, &[Value::string("%b")]).unwrap();
    assert_eq!(implicit_name, Value::string("*selected-win*"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(other_buf));

    let implicit_lc = builtin_format_mode_line_ctx(&mut eval, &[Value::string("%l:%c")]).unwrap();
    assert_eq!(implicit_lc, Value::string("2:2"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(other_buf));

    let explicit_current = builtin_format_mode_line_ctx(
        &mut eval,
        &[
            Value::string("%b %l:%c"),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_buf),
        ],
    )
    .unwrap();
    assert_eq!(explicit_current, Value::string("*other-current* 1:0"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(other_buf));
}

#[test]
fn test_format_mode_line_in_state_uses_buffer_local_symbols_and_restores_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let saved_current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let other_id = eval.edit.buffers.create_buffer("*mode-line*");
    eval.edit
        .buffers
        .set_buffer_local_property(other_id, "mode-name", Value::string("Neo"))
        .expect("mode-name local should set");

    let (ml_obarray, ml_owner, ml_frames, mut ml_buffers, ml_processes) =
        eval.mode_line_formatting_inputs_mut();
    let rendered = format_mode_line_from_state(
        VariableView::new(ml_obarray, ml_owner),
        &[],
        ml_frames,
        &mut ml_buffers,
        ml_processes,
        &[
            Value::list(vec![
                Value::string("%b "),
                Value::symbol("mode-name"),
                Value::string(" "),
                Value::symbol("mode-line-front-space"),
            ]),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .expect("format-mode-line shared state")
    .expect("non-:eval format should stay on shared state");

    // Expected shape:
    //   "%b "                 -> "*mode-line* "        (buffer name + literal space)
    //   'mode-name            -> "Neo"                 (buffer-local value via
    //                                                   set_buffer_local_property)
    //   " "                                             (literal)
    //   'mode-line-front-space-> ""                    (unbound in bare
    //                                                   Context::new(): bindings.el
    //                                                   hasn't run, so the symbol
    //                                                   resolves to nil and GNU
    //                                                   xdisp.c:28438-28468 emits
    //                                                   nothing)
    //
    // This used to be asserted as "*mode-line* Neo  " (with two trailing spaces)
    // because the walker hardcoded mode-line-front-space to a space. That
    // short-circuit diverged from GNU and silently dropped the real symbol
    // value (e.g. bindings.el's `(:eval (if (display-graphic-p) " " "-"))`),
    // so it was removed.
    assert_eq!(rendered, Value::string("*mode-line* Neo "));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(saved_current));
}

#[test]
fn test_format_mode_line_eval_keeps_shared_buffer_context_around_eval_forms() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let saved_current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let other_id = eval.edit.buffers.create_buffer("*mode-line-eval*");
    eval.edit
        .buffers
        .set_buffer_local_property(other_id, "mode-name", Value::string("Neo"))
        .expect("mode-name local should set");

    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::list(vec![
                Value::string("%b "),
                Value::list(vec![Value::symbol(":eval"), Value::symbol("mode-name")]),
            ]),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .expect("format-mode-line eval");

    assert_eq!(rendered, Value::string("*mode-line-eval* Neo"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(saved_current));
}

#[test]
fn test_format_mode_line_in_state_with_eval_keeps_shared_buffer_context_around_eval_forms() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let saved_current = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let other_id = eval.edit.buffers.create_buffer("*mode-line-shared-eval*");
    eval.edit
        .buffers
        .set_buffer_local_property(other_id, "mode-name", Value::string("Neo"))
        .expect("mode-name local should set");

    let (ml_obarray, ml_owner, ml_frames, mut ml_buffers, ml_processes) =
        eval.mode_line_formatting_inputs_mut();
    let rendered = finish_format_mode_line_in_state_with_eval(
        VariableView::new(ml_obarray, ml_owner),
        &[],
        ml_frames,
        &mut ml_buffers,
        ml_processes,
        &[
            Value::list(vec![
                Value::string("%b "),
                Value::list(vec![Value::symbol(":eval"), Value::symbol("mode-name")]),
            ]),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
        |form, buffers| {
            assert_eq!(*form, Value::symbol("mode-name"));
            let buffer = buffers.current_buffer().expect("mode-line buffer");
            Ok(buffer
                .get_buffer_local("mode-name")
                .expect("buffer-local mode-name"))
        },
    )
    .expect("format-mode-line shared eval");

    assert_eq!(rendered, Value::string("*mode-line-shared-eval* Neo"));
    assert_eq!(eval.edit.buffers.current_buffer_id(), Some(saved_current));
}

#[test]
fn test_format_mode_line_preserves_raw_unibyte_literal_segments() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let raw = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF,
    ]));

    let rendered = builtin_format_mode_line_ctx(&mut eval, &vec![Value::list(vec![raw])])
        .expect("format-mode-line raw literal");
    let text = rendered
        .as_lisp_string()
        .expect("format-mode-line should return a LispString");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF]);
}

#[test]
fn test_format_mode_line_symbol_conditional_uses_only_selected_branch() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    eval.obarray_mut()
        .set_symbol_value("mode-line-flag", Value::T);

    let then_rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::list(vec![
            Value::symbol("mode-line-flag"),
            Value::string("then"),
            Value::list(vec![
                Value::symbol(":eval"),
                Value::list(vec![Value::symbol("error"), Value::string("boom")]),
            ]),
        ])],
    )
    .expect("format-mode-line should use then branch");

    eval.obarray_mut()
        .set_symbol_value("mode-line-flag", Value::NIL);
    let else_rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::list(vec![
            Value::symbol("mode-line-flag"),
            Value::list(vec![
                Value::symbol(":eval"),
                Value::list(vec![Value::symbol("error"), Value::string("boom")]),
            ]),
            Value::string("else"),
        ])],
    )
    .expect("format-mode-line should use else branch");

    assert_eq!(then_rendered, Value::string("then"));
    assert_eq!(else_rendered, Value::string("else"));
}

#[test]
fn test_format_mode_line_string_valued_symbols_render_literally() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let other_id = eval.edit.buffers.create_buffer("*mode-line-literal*");
    eval.edit
        .buffers
        .set_buffer_local_property(other_id, "mode-name", Value::string("%b"))
        .expect("mode-name local should set");

    let (ml_obarray, ml_owner, ml_frames, mut ml_buffers, ml_processes) =
        eval.mode_line_formatting_inputs_mut();
    let rendered = format_mode_line_from_state(
        VariableView::new(ml_obarray, ml_owner),
        &[],
        ml_frames,
        &mut ml_buffers,
        ml_processes,
        &[
            Value::list(vec![Value::string("%b "), Value::symbol("mode-name")]),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .expect("format-mode-line shared state")
    .expect("string-valued symbols should not require eval");

    assert_eq!(rendered, Value::string("*mode-line-literal* %b"));
}

#[test]
fn test_format_mode_line_fixnum_elements_pad_and_truncate_tail() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let other_id = eval.edit.buffers.create_buffer("xy");

    let (ml_obarray, ml_owner, ml_frames, mut ml_buffers, ml_processes) =
        eval.mode_line_formatting_inputs_mut();
    let rendered = format_mode_line_from_state(
        VariableView::new(ml_obarray, ml_owner),
        &[],
        ml_frames,
        &mut ml_buffers,
        ml_processes,
        &[
            Value::list(vec![
                Value::list(vec![Value::fixnum(5), Value::string("%b")]),
                Value::string("!"),
                Value::list(vec![Value::fixnum(-1), Value::string("%b")]),
            ]),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .expect("format-mode-line shared state")
    .expect("fixnum elements should not require eval");

    assert_eq!(rendered, Value::string("xy   !x"));
}

#[test]
fn test_format_mode_line_percent_specs_keep_gnu_field_width_and_dash_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let other_id = eval.edit.buffers.create_buffer("xy");

    let (ml_obarray, ml_owner, ml_frames, mut ml_buffers, ml_processes) =
        eval.mode_line_formatting_inputs_mut();
    let rendered = format_mode_line_from_state(
        VariableView::new(ml_obarray, ml_owner),
        &[],
        ml_frames,
        &mut ml_buffers,
        ml_processes,
        &[
            Value::string("%5b|%-|%2*"),
            Value::NIL,
            Value::NIL,
            Value::make_buffer(other_id),
        ],
    )
    .expect("format-mode-line shared state")
    .expect("percent specs should not require eval");

    assert_eq!(rendered, Value::string("xy   |--|- "));
}

#[test]
fn test_format_mode_line_respects_risky_local_variable_for_eval_forms() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    eval.obarray_mut().set_symbol_value(
        "unsafe-mode-line",
        Value::list(vec![
            Value::symbol(":eval"),
            Value::list(vec![Value::symbol("error"), Value::string("boom")]),
        ]),
    );
    eval.obarray_mut().set_symbol_value(
        "trusted-mode-line",
        Value::list(vec![Value::symbol(":eval"), Value::string("ok")]),
    );
    eval.obarray_mut()
        .put_property("trusted-mode-line", "risky-local-variable", Value::T)
        .unwrap();

    let suppressed =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::symbol("unsafe-mode-line")])
            .expect("unsafe mode-line variable should be suppressed");
    let allowed =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::symbol("trusted-mode-line")])
            .expect("trusted mode-line variable should evaluate");

    assert_eq!(suppressed, Value::string(""));
    assert_eq!(allowed, Value::string("ok"));
}

#[test]
fn test_format_mode_line_propertize_preserves_text_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::list(vec![
            Value::symbol(":propertize"),
            Value::string("abc"),
            Value::symbol("face"),
            Value::symbol("bold"),
            Value::symbol("help-echo"),
            Value::string("h"),
        ])],
    )
    .expect("format-mode-line propertize");

    assert_eq!(rendered.as_utf8_str(), Some("abc"));
    assert!(rendered.is_string(), "expected string result");
    let props =
        get_string_text_properties_table_for_value(rendered).expect("mode-line text properties");
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("face")),
        Some(Value::symbol("bold"))
    );
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("help-echo")),
        Some(Value::string("h"))
    );
}

#[test]
fn test_format_mode_line_percent_specs_preserve_source_string_text_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("fmt-prop-buffer");
    eval.edit.buffers.set_current(buffer_id);

    let format = Value::string("%b!");
    assert!(format.is_string(), "expected string format");
    set_string_text_properties_for_value(
        format,
        vec![StringTextPropertyRun {
            start: 0,
            end: 3,
            plist: Value::list(vec![
                Value::symbol("face"),
                Value::symbol("bold"),
                Value::symbol("help-echo"),
                Value::string("h"),
            ]),
        }],
    );

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![format]).expect("format-mode-line props");

    assert_eq!(rendered.as_utf8_str(), Some("fmt-prop-buffer!"));
    if !rendered.is_string() {
        panic!("expected string result");
    };
    let props =
        get_string_text_properties_table_for_value(rendered).expect("mode-line text properties");
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("face")),
        Some(Value::symbol("bold"))
    );
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("help-echo")),
        Some(Value::string("h"))
    );
    let last_char = "fmt-prop-buffer".chars().count();
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::new(last_char), Value::symbol("face")),
        Some(Value::symbol("bold"))
    );
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::new(last_char), Value::symbol("help-echo")),
        Some(Value::string("h"))
    );
}

#[test]
fn mode_line_display_preserves_nested_literal_string_sources() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("mode-line-string-sources", 800, 600, buffer_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let first = Value::string(" first ");
    let second = Value::string(" second ");

    let output = format_mode_line_for_display_with_sources(
        &mut eval,
        Value::list(vec![first, second]),
        Value::make_window(window_id.0),
        Value::make_buffer(buffer_id),
        80,
    );

    assert_eq!(output.value(), Value::string(" first  second "));
    assert_eq!(
        output.source_spans(),
        &[
            ModeLineDisplaySourceSpan::new(0, 7, first, 0),
            ModeLineDisplaySourceSpan::new(7, 15, second, 0),
        ]
    );
    assert_eq!(output.source_spans()[1].source_position(10), Some(3));
}

#[test]
fn mode_line_percent_field_padding_inherits_the_format_string_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("xy");
    eval.edit.buffers.set_current(buffer_id);

    let format = Value::string("%12b");
    set_string_text_properties_for_value(
        format,
        vec![StringTextPropertyRun {
            start: 0,
            end: 4,
            plist: Value::list(vec![Value::symbol("face"), Value::symbol("bold")]),
        }],
    );

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![format]).expect("format padded %b field");
    assert_eq!(rendered.as_utf8_str(), Some("xy          "));
    let props =
        get_string_text_properties_table_for_value(rendered).expect("mode-line text properties");
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::new(11), Value::symbol("face")),
        Some(Value::symbol("bold")),
        "GNU applies the source format face to the complete padded %b field",
    );
}

#[test]
fn test_format_mode_line_status_specs_match_gnu_buffer_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("status-buffer");
    eval.edit.buffers.set_current(buffer_id);
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert("abc");
        buffer.set_modified(true);
        buffer.set_buffer_local("buffer-read-only", Value::T);
    }

    let status =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%*|%+|%&")]).expect("status");
    assert_eq!(status, Value::string("%|*|*"));

    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.set_buffer_local("buffer-read-only", Value::NIL);
        buffer.set_modified(false);
        buffer.narrow_to_emacs_byte_range(neovm_edit::buffer::EmacsByteRange::from_usize(1, 2));
    }

    let narrowed =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%n")]).expect("narrow");
    assert_eq!(narrowed, Value::string(" Narrow"));
}

#[test]
fn test_format_mode_line_face_argument_adds_default_face_and_merges_explicit_face() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::list(vec![
                Value::list(vec![
                    Value::symbol(":propertize"),
                    Value::string("a"),
                    Value::symbol("face"),
                    Value::symbol("italic"),
                ]),
                Value::string("b"),
            ]),
            Value::symbol("bold"),
        ],
    )
    .expect("format-mode-line face arg");

    assert_eq!(rendered.as_utf8_str(), Some("ab"));
    assert!(rendered.is_string(), "expected string result");
    let props =
        get_string_text_properties_table_for_value(rendered).expect("mode-line text properties");
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("face")),
        Some(Value::list(vec![
            Value::symbol("italic"),
            Value::symbol("bold")
        ]))
    );
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::new(1), Value::symbol("face")),
        Some(Value::symbol("bold"))
    );
}

#[test]
fn test_format_mode_line_integer_face_argument_discards_text_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::list(vec![
                Value::symbol(":propertize"),
                Value::string("abc"),
                Value::symbol("face"),
                Value::symbol("bold"),
                Value::symbol("help-echo"),
                Value::string("h"),
            ]),
            Value::fixnum(0),
        ],
    )
    .expect("format-mode-line face int");

    assert_eq!(rendered, Value::string("abc"));
    assert!(rendered.is_string(), "expected string result");
    assert!(
        get_string_text_properties_table_for_value(rendered).is_none(),
        "integer FACE arg should drop text properties"
    );
}

#[test]
fn test_format_mode_line_fixnum_padding_does_not_inherit_inner_properties() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::list(vec![
            Value::fixnum(5),
            Value::list(vec![
                Value::symbol(":propertize"),
                Value::string("x"),
                Value::symbol("face"),
                Value::symbol("bold"),
            ]),
        ])],
    )
    .expect("format-mode-line fixnum padding");

    assert_eq!(rendered.as_utf8_str(), Some("x    "));
    assert!(rendered.is_string(), "expected string result");
    let props =
        get_string_text_properties_table_for_value(rendered).expect("mode-line text properties");
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("face")),
        Some(Value::symbol("bold"))
    );
    assert_eq!(
        props.get_property_at_char_pos(CharPos0::new(1), Value::symbol("face")),
        None
    );
}

#[test]
fn test_format_mode_line_recursive_depth_specs_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();

    eval.command_loop_mut().recursive_depth = 4;
    let shallow =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%[|%]")]).expect("depth 3");
    assert_eq!(shallow, Value::string("[[[|]]]"));

    eval.command_loop_mut().recursive_depth = 7;
    let deep =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%[|%]")]).expect("depth 6");
    assert_eq!(deep, Value::string("[[[... | ...]]]"));
}

#[test]
fn test_format_mode_line_size_specs_count_characters_not_bytes() {
    // GNU xdisp.c:29511-29524 defines %i/%I as ZV - BEGV, a character count.
    // A buffer of multi-byte glyphs must report its character length: the
    // Spacemacs home banner's box-drawing art first exposed the byte-count
    // divergence ("4.1k" where GNU says "3.1k").
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("mode-line-multibyte-size");
    eval.edit.buffers.set_current(buffer_id);
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert(&"─".repeat(1536));
    }

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%i|%I")]).expect("specs");
    assert_eq!(rendered, Value::string("1536|1.5k"));
}

#[test]
fn test_format_mode_line_column_c_and_big_c_specs_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("col-test");
    eval.edit.buffers.set_current(buffer_id);
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert("abcdef");
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(3)); // point at column 3 (0-indexed)
    }

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%c|%C")]).expect("col specs");
    // %c = 0-indexed column (3), %C = 1-indexed column (4)
    assert_eq!(rendered, Value::string("3|4"));
}

#[test]
fn test_format_mode_line_line_and_column_at_deep_position() {
    // Exercises the zero-copy line/column derivation (prefix_line_and_column):
    // point several lines in, so the newline count is > 1 and the column span
    // starts after an interior newline.
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("line-col-deep");
    eval.edit.buffers.set_current(buffer_id);
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert("l1\nl2\nl3\nabcXdef");
        // point after "l1\nl2\nl3\nabc" -> line 4 (three preceding newlines),
        // column 3 (0-indexed) on that line.
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(
            "l1\nl2\nl3\nabc".len(),
        ));
    }
    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%l|%c")]).expect("specs");
    assert_eq!(rendered, Value::string("4|3"));
}

#[test]
fn format_mode_line_line_uses_the_target_windows_point_not_the_buffer_point() {
    // A buffer shown in two windows: `%l` for a NON-selected window must reflect
    // THAT window's own point (GNU displays each window's mode line with the
    // buffer point set to `w->pointm`), not the selected window's live buffer
    // point. Before the fix, `%l` always used the buffer point, so a second
    // window showing the same buffer reported the selected window's line.
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert("line1\nline2\nline3\nline4\n");
        // Selected window / live buffer point -> line 1.
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("mode-line-window-point", 800, 600, buffer_id);
    let selected = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let other = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            selected,
            crate::window::SplitDirection::Horizontal,
            buffer_id,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split produced a second window");
    // Put the second (non-selected) window's point on line 3 (char 13).
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        match frame.find_window_mut(other).expect("second window") {
            crate::window::Window::Leaf { point, .. } => {
                *point = LispCharPos1::from_one_based_usize(13)
            }
            leaf => panic!("expected leaf window, got {leaf:?}"),
        }
    }

    // The non-selected window's `%l` must be ITS point's line (3), not the
    // selected window's line (1).
    let other_l = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![Value::string("%l"), Value::NIL, Value::make_window(other.0)],
    )
    .expect("other window %l");
    assert_eq!(other_l, Value::string("3"));
}

fn format_mode_line_position_backend_trace(kind: BufferTextBackendKind) -> String {
    let mut eval = interactive_context();
    convert_current_buffer_text_backend(&mut eval, kind);
    fragment_current_buffer(&mut eval, "αβ\ncdé\nlast");
    {
        let buffer_id = eval
            .edit
            .buffers
            .current_buffer_id()
            .expect("current buffer");
        let buffer = eval
            .edit
            .buffers
            .get_mut(buffer_id)
            .expect("current buffer");
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new("αβ\ncd".len()));
        assert_eq!(buffer.text_backend_kind(), kind);
    }

    let rendered = builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%l|%c|%C|%i")])
        .expect("format-mode-line position specs");
    rendered
        .as_utf8_str()
        .expect("position mode-line should be UTF-8")
        .to_owned()
}

#[test]
fn implemented_text_backends_match_format_mode_line_position_specs() {
    crate::test_utils::init_test_tracing();
    // GNU xdisp.c:29511 %i is ZV - BEGV, a CHARACTER count, so the 11-char
    // fixture reports 11 even though its Emacs bytes number 14.  Verified
    // against GNU 31.1 on a PTY: "%i|%I" -> "11|11".
    let baseline = format_mode_line_position_backend_trace(BufferTextBackendKind::GapBuffer);
    assert_eq!(baseline, "2|2|3|11");

    for kind in implemented_text_backends() {
        assert_eq!(
            format_mode_line_position_backend_trace(kind),
            baseline,
            "{kind:?}"
        );
    }
}

#[test]
fn test_format_mode_line_major_mode_name_spec_matches_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("mode-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.edit
        .buffers
        .set_buffer_local_property(buffer_id, "mode-name", Value::string("Emacs-Lisp"))
        .expect("set mode-name");

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%m")]).expect("mode spec");
    assert_eq!(rendered, Value::string("Emacs-Lisp"));

    // Default mode-name is "Fundamental"
    let other_id = eval.edit.buffers.create_buffer("default-mode");
    eval.edit.buffers.set_current(other_id);
    let default =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%m")]).expect("default mode");
    assert_eq!(default, Value::string("Fundamental"));
}

#[test]
fn test_format_mode_line_major_mode_name_preserves_raw_unibyte_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("raw-mode-test");
    eval.edit.buffers.set_current(buffer_id);
    let raw_mode = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF, b'-', b'M',
    ]));
    eval.edit
        .buffers
        .set_buffer_local_property(buffer_id, "mode-name", raw_mode)
        .expect("set raw mode-name");

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%m")]).expect("mode spec");
    let text = rendered
        .as_lisp_string()
        .expect("format-mode-line should return a LispString");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF, b'-', b'M']);
}

#[test]
fn test_format_mode_line_frame_name_f_spec_prefers_title_and_preserves_raw_unibyte_value() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("frame-title-test");
    eval.edit.buffers.set_current(buffer_id);

    let frame_id = eval
        .frame_manager_mut()
        .create_frame("frame-name", 80, 24, buffer_id);
    let raw_title = Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
        0xFF, b'-', b'F',
    ]));
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.title = raw_title;
    }

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%F")]).expect("frame title");
    let text = rendered
        .as_lisp_string()
        .expect("format-mode-line should return a LispString");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[0xFF, b'-', b'F']);
}

#[test]
fn test_format_mode_line_frame_name_f_spec_defaults_to_emacs_without_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%F")]).expect("frame name");
    assert_eq!(rendered, Value::string("Emacs"));
}

#[test]
fn test_format_mode_line_frame_name_f_spec_uses_emacs_for_gui_frame_without_explicit_name() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("frame-name-default-test");
    eval.edit.buffers.set_current(buffer_id);

    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 80, 24, buffer_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("x")));
    }

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%F")]).expect("frame name");
    assert_eq!(rendered, Value::string("Emacs"));
}

#[test]
fn test_format_mode_line_remote_at_spec_matches_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("remote-test");
    eval.edit.buffers.set_current(buffer_id);

    // Local directory → "-"
    eval.edit
        .buffers
        .set_buffer_local_property(buffer_id, "default-directory", Value::string("/home/user"))
        .expect("set local default-directory");
    let local =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%@")]).expect("local @");
    assert_eq!(local, Value::string("-"));

    // Remote (Tramp-style) directory → "@"
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "default-directory",
            Value::string("/ssh:host:/home/user"),
        )
        .expect("set remote default-directory");
    let remote =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%@")]).expect("remote @");
    assert_eq!(remote, Value::string("@"));
}

#[test]
fn test_format_mode_line_remote_at_spec_accepts_raw_unibyte_default_directory() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("remote-raw-test");
    eval.edit.buffers.set_current(buffer_id);
    let mut remote_dir = b"/ssh:host:/home/user".to_vec();
    remote_dir.push(0xFF);
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "default-directory",
            Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(
                remote_dir,
            )),
        )
        .expect("set raw remote default-directory");

    let remote =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%@")]).expect("remote @");
    assert_eq!(remote, Value::string("@"));
}

#[test]
fn test_format_mode_line_coding_system_z_and_big_z_specs_match_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("coding-test");
    eval.edit.buffers.set_current(buffer_id);

    // utf-8-unix → mnemonic 'U', EOL ':'
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set coding");
    let z =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z|%Z")]).expect("coding z");
    assert_eq!(z, Value::string("U|U:"));

    // undecided-dos → mnemonic '-', EOL '\'
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("undecided-dos"),
        )
        .expect("set coding dos");
    let dos =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z|%Z")]).expect("coding dos");
    assert_eq!(dos, Value::string("-|-\\"));
}

#[test]
fn test_format_mode_line_blanks_coding_mnemonics_for_unibyte_buffer() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("unibyte-coding-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.edit
        .buffers
        .set_buffer_multibyte_flag(buffer_id, false)
        .expect("make test buffer unibyte");
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set coding");

    let window_system = builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z|%Z")])
        .expect("window-system coding");
    assert_eq!(window_system, Value::string(" | :"));

    eval.frame_manager_mut()
        .create_frame("unibyte-tty-coding-frame", 80, 24, buffer_id);
    let tty =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z|%Z")]).expect("TTY coding");
    assert_eq!(
        tty,
        Value::string("   |   :"),
        "GNU blanks keyboard, terminal, and buffer mnemonics for an unibyte buffer"
    );
}

#[test]
fn test_format_mode_line_big_z_preserves_raw_unibyte_eol_indicator() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("coding-raw-eol-test");
    eval.edit.buffers.set_current(buffer_id);

    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("undecided-dos"),
        )
        .expect("set coding");
    eval.obarray_mut().set_symbol_value(
        "eol-mnemonic-dos",
        Value::heap_string(neovm_value::heap_types::LispString::from_unibyte(vec![
            0xFF,
        ])),
    );

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%Z")]).expect("coding Z");
    let text = rendered
        .as_lisp_string()
        .expect("format-mode-line should return a LispString");
    assert!(!text.is_multibyte());
    assert_eq!(text.as_bytes(), &[b'-', 0xFF]);
}

#[test]
fn test_format_mode_line_tty_z_uses_live_coding_manager_state() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    utf8_locale_terminal(&mut eval);
    let buffer_id = eval.edit.buffers.create_buffer("tty-coding-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.frame_manager_mut()
        .create_frame("tty-coding-frame", 80, 24, buffer_id);

    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set coding");
    eval.obarray_mut()
        .set_symbol_value("terminal-coding-system", Value::NIL);
    eval.obarray_mut()
        .set_symbol_value("keyboard-coding-system", Value::NIL);

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z")]).expect("tty coding z");
    assert_eq!(rendered, Value::string("UUU"));
}

#[test]
fn test_format_mode_line_tty_z_uses_prefer_utf8_declared_mnemonic() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    utf8_locale_terminal(&mut eval);
    let buffer_id = eval
        .edit
        .buffers
        .create_buffer("tty-prefer-utf8-coding-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.frame_manager_mut()
        .create_frame("tty-coding-frame", 80, 24, buffer_id);

    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("prefer-utf-8-unix"),
        )
        .expect("set coding");

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z")]).expect("tty coding z");
    assert_eq!(rendered, Value::string("UU-"));
}

#[test]
fn test_format_mode_line_tty_z_orders_keyboard_before_terminal() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("tty-coding-order-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.frame_manager_mut()
        .create_frame("tty-coding-frame", 80, 24, buffer_id);

    neovm_text::emacs_core::coding::builtin_set_keyboard_coding_system(
        eval.coding_systems_mut(),
        &[Value::symbol("utf-8-unix")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("set keyboard coding");
    neovm_text::emacs_core::coding::builtin_set_terminal_coding_system(
        eval.coding_systems_mut(),
        &[Value::symbol("no-conversion")],
        neovm_value::tagged::value::SymbolMode::Bare,
    )
    .expect("set terminal coding");
    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set buffer coding");

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z")]).expect("tty coding z");
    assert_eq!(rendered, Value::string("U=U"));
}

#[test]
fn test_format_mode_line_tty_z_reads_visible_buffer_file_coding_value_without_local_flag() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    utf8_locale_terminal(&mut eval);
    let buffer_id = eval
        .edit
        .buffers
        .create_buffer("tty-coding-visible-slot-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.frame_manager_mut()
        .create_frame("tty-coding-frame", 80, 24, buffer_id);

    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set coding");
    eval.edit
        .buffers
        .get_mut(buffer_id)
        .expect("buffer")
        .set_slot_local_flag(BUFFER_SLOT_BUFFER_FILE_CODING_SYSTEM, false);
    eval.obarray_mut()
        .set_symbol_value("terminal-coding-system", Value::NIL);
    eval.obarray_mut()
        .set_symbol_value("keyboard-coding-system", Value::NIL);

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%z")]).expect("tty coding z");
    assert_eq!(rendered, Value::string("UUU"));
}

#[test]
fn test_format_mode_line_tty_big_z_uses_live_coding_manager_state_and_eol_indicator() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    utf8_locale_terminal(&mut eval);
    let buffer_id = eval.edit.buffers.create_buffer("tty-coding-big-z-test");
    eval.edit.buffers.set_current(buffer_id);
    eval.frame_manager_mut()
        .create_frame("tty-coding-frame", 80, 24, buffer_id);

    eval.edit
        .buffers
        .set_buffer_local_property(
            buffer_id,
            "buffer-file-coding-system",
            Value::symbol("utf-8-unix"),
        )
        .expect("set coding");
    eval.obarray_mut()
        .set_symbol_value("terminal-coding-system", Value::NIL);
    eval.obarray_mut()
        .set_symbol_value("keyboard-coding-system", Value::NIL);

    let rendered =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%Z")]).expect("tty coding Z");
    assert_eq!(rendered, Value::string("UUU:"));
}

#[test]
fn test_format_mode_line_string_keeps_min_width_property_without_display_padding() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let display = Value::list(vec![
        Value::symbol("min-width"),
        Value::list(vec![Value::make_float(6.0)]),
    ]);
    let format = Value::list(vec![
        Value::symbol(":propertize"),
        Value::string("All"),
        Value::symbol("display"),
        display,
    ]);

    eval.set_variable("cont30-min-width-format", format);
    // GNU31.1 CONT30 final-r1: STRING preserves this display property;
    // only the display iterator realizes its width. NOPROP drops it.
    let rendered = builtin_format_mode_line_ctx(&mut eval, &vec![format]).expect("mode-line");
    eval.set_variable("cont30-min-width-string", rendered);
    assert!(
        eval.eval_str(
            r#"(equal-including-properties cont30-min-width-string
        '#("All" 0 3 (display (min-width (6.0)) mode-line-elt-no 2)))"#
        )
        .unwrap()
        .is_t()
    );
    let plain = builtin_format_mode_line_ctx(&mut eval, &vec![format, Value::fixnum(0)])
        .expect("NOPROP mode-line");
    eval.set_variable("cont30-min-width-string", plain);
    assert!(
        eval.eval_str(r#"(equal-including-properties cont30-min-width-string "All")"#)
            .unwrap()
            .is_t()
    );
}

#[test]
fn mode_line_display_does_not_flush_a_terminal_min_width_run() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("mode-line-min-width", 800, 600, buffer_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let display = Value::list(vec![
        Value::symbol("min-width"),
        Value::list(vec![Value::make_float(5.0)]),
    ]);
    let format = Value::list(vec![
        Value::symbol(":propertize"),
        Value::string("All"),
        Value::symbol("display"),
        display,
    ]);

    let rendered = format_mode_line_for_display(
        &mut eval,
        format,
        Value::make_window(window_id.0),
        Value::make_buffer(buffer_id),
        80,
    );

    assert_eq!(rendered.as_utf8_str(), Some("All"));
    let properties =
        get_string_text_properties_table_for_value(rendered).expect("display property retained");
    assert_eq!(
        properties.get_property_at_char_pos(CharPos0::ZERO, Value::symbol("display")),
        Some(display)
    );
}

#[test]
fn mode_line_display_closes_a_min_width_run_when_another_one_starts() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval.frame_manager_mut().create_frame(
        "mode-line-min-width-transition",
        800,
        600,
        buffer_id,
    );
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let min_width = |columns: f64| {
        Value::list(vec![
            Value::symbol("min-width"),
            Value::list(vec![Value::make_float(columns)]),
        ])
    };
    let propertized = |text: &str, width: f64| {
        Value::list(vec![
            Value::symbol(":propertize"),
            Value::string(text),
            Value::symbol("display"),
            min_width(width),
        ])
    };
    let format = Value::list(vec![
        propertized("All", 5.0),
        propertized("Y", 4.0),
        Value::string("XX"),
    ]);

    let rendered = format_mode_line_for_display(
        &mut eval,
        format,
        Value::make_window(window_id.0),
        Value::make_buffer(buffer_id),
        80,
    );

    assert_eq!(rendered.as_utf8_str(), Some("All  Y   XX"));
}

#[test]
fn test_format_mode_line_position_o_and_q_specs() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer_id = eval.edit.buffers.create_buffer("pos-test");
    eval.edit.buffers.set_current(buffer_id);

    // Empty buffer → "All" for %o, "All   " (with trailing spaces) for %q (GNU compat)
    let empty =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%o|%q")]).expect("empty");
    assert_eq!(empty, Value::string("All|All   "));

    // With content and no window set, fallback covers full buffer → "All"
    {
        let buffer = eval.edit.buffers.get_mut(buffer_id).expect("buffer");
        buffer.insert(&"x".repeat(100));
    }
    let all_visible =
        builtin_format_mode_line_ctx(&mut eval, &vec![Value::string("%o|%p")]).expect("all");
    assert_eq!(all_visible, Value::string("All|All"));

    // Set up frame/window to test partial visibility.
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("pos-frame", 80, 24, buffer_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    // Window showing middle portion: start=20, simulated visible range [20..80].
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf { window_start, .. } => {
                *window_start = LispCharPos1::from_one_based_usize(20);
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
    }

    let mid = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%o|%p|%P"),
            Value::NIL,
            Value::make_window(selected_window.0),
        ],
    )
    .expect("mid pos");
    // %o: toppos=20 > begv=0 → not "Top"; botpos=100 >= zv=100 → "Bottom"
    // %p: botpos >= zv → pos(20) > begv(0) → "Bottom"
    // %P: botpos >= zv → toppos(20) > begv(0) → "Bottom"
    assert_eq!(mid, Value::string("Bottom|Bottom|Bottom"));

    // Window at the very start
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf { window_start, .. } => {
                *window_start = LispCharPos1::new(0);
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
    }
    let at_top = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%o|%p"),
            Value::NIL,
            Value::make_window(selected_window.0),
        ],
    )
    .expect("top pos");
    // window_start=0 and window_end(=zv)=100 >= zv → All
    assert_eq!(at_top, Value::string("All|All"));
}

#[test]
fn test_format_mode_line_percent_specs_use_window_buffer_and_completed_window_end() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let target_id = eval.edit.buffers.create_buffer("window-target");
    {
        let buffer = eval.edit.buffers.get_mut(target_id).expect("target buffer");
        buffer.insert(&"x".repeat(100));
    }
    let other_id = eval.edit.buffers.create_buffer("other-buffer");
    {
        let buffer = eval.edit.buffers.get_mut(other_id).expect("other buffer");
        buffer.insert(&"y".repeat(1000));
    }
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("pos-frame", 80, 24, target_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let (pf_frames, pf_buffers) = eval.frame_manager_and_buffer_view_mut();
        let target = pf_buffers.get(target_id).expect("target buffer");
        let frame = pf_frames.get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf { window_start, .. } => {
                *window_start = LispCharPos1::from_one_based_usize(20);
                window.set_window_end_from_positions(
                    LispCharPos1::from_one_based_usize(
                        target.point_max_char_pos().get().saturating_add(1),
                    ),
                    target.point_max_emacs_byte_pos(),
                    target.point_max_char_pos().to_lisp(),
                    target.point_max_emacs_byte_pos(),
                    0,
                );
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
    }
    eval.edit.buffers.set_current(other_id);

    let rendered = builtin_format_mode_line_ctx(
        &mut eval,
        &vec![
            Value::string("%o|%p|%P"),
            Value::NIL,
            Value::make_window(selected_window.0),
        ],
    )
    .expect("mode-line percent specs");

    assert_eq!(rendered, Value::string("Bottom|Bottom|Bottom"));
}

#[test]
fn test_invisible_p() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let err = builtin_invisible_p(&mut eval, &[Value::fixnum(0)]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "args-out-of-range"),
        other => panic!("expected args-out-of-range, got {:?}", other),
    }
    let result = builtin_invisible_p(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(result.is_nil());

    let result = builtin_invisible_p(&mut eval, &[Value::symbol("invisible")]).unwrap();
    assert!(result.is_truthy());

    let result = builtin_invisible_p(&mut eval, &[Value::fixnum(-1)]).unwrap();
    assert!(result.is_truthy());

    let result = builtin_invisible_p(&mut eval, &[Value::NIL]).unwrap();
    assert!(result.is_nil());

    let result = builtin_invisible_p(&mut eval, &[Value::string("x")]).unwrap();
    assert!(result.is_truthy());

    let result = builtin_invisible_p(&mut eval, &[Value::make_float(1.5)]).unwrap();
    assert!(result.is_truthy());
}

#[test]
fn test_line_pixel_height() {
    crate::test_utils::init_test_tracing();
    let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_line_pixel_height(&mut ev, &[]).unwrap();
    assert_eq!(result, Value::fixnum(1));
}

#[test]
fn line_pixel_height_on_a_gui_frame_is_the_line_height_not_one() {
    crate::test_utils::init_test_tracing();
    let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*lph*");
    ev.edit.buffers.set_current(buf);
    let fid = ev.frame_manager_mut().create_frame("GUI", 800, 600, buf);
    let frame = ev.frame_manager_mut().get_mut(fid).unwrap();
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.char_height = 14.0;
    assert!(ev.frame_manager_mut().select_frame(fid));
    let result = builtin_line_pixel_height(&mut ev, &[]).unwrap();
    assert_eq!(result, Value::fixnum(14));
}

#[test]
fn test_window_text_pixel_size() {
    crate::test_utils::init_test_tracing();
    let result = builtin_window_text_pixel_size(&[]).unwrap();
    if result.is_cons() {
        let pair_car = result.cons_car();
        let pair_cdr = result.cons_cdr();
        assert_eq!(pair_car, Value::fixnum(0));
        assert_eq!(pair_cdr, Value::fixnum(0));
    } else {
        panic!("expected cons");
    }
}

#[test]
fn test_window_text_pixel_size_arg_validation() {
    crate::test_utils::init_test_tracing();
    let err = builtin_window_text_pixel_size(&[Value::fixnum(1)]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err = builtin_window_text_pixel_size(&[Value::NIL, Value::symbol("x")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err =
        builtin_window_text_pixel_size(&[Value::NIL, Value::NIL, Value::symbol("x")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    assert!(builtin_window_text_pixel_size(&[Value::NIL, Value::T]).is_ok());
    assert!(
        builtin_window_text_pixel_size(&[
            Value::NIL,
            Value::cons(Value::fixnum(1), Value::fixnum(0)),
        ])
        .is_ok()
    );
    let positive_big = Value::bignum(Integer::from(1u64) << 100u32);
    assert!(builtin_window_text_pixel_size(&[Value::NIL, positive_big]).is_ok());
    assert!(
        builtin_window_text_pixel_size(&[Value::NIL, Value::cons(positive_big, Value::fixnum(0)),])
            .is_ok()
    );
    assert!(builtin_window_text_pixel_size(&[Value::NIL, Value::fixnum(1), positive_big]).is_ok());
    let err = builtin_window_text_pixel_size(&[
        Value::NIL,
        Value::cons(Value::fixnum(1), Value::symbol("bad-offset")),
    ])
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("fixnump"), Value::symbol("bad-offset")]
            );
        }
        other => panic!("expected wrong-type-argument integerp, got {:?}", other),
    }

    // X-LIMIT / Y-LIMIT / MODE / PIXELWISE are accepted without strict type checks.
    assert!(
        builtin_window_text_pixel_size(&[
            Value::NIL,
            Value::NIL,
            Value::NIL,
            Value::symbol("x"),
            Value::symbol("y"),
            Value::symbol("z"),
            Value::symbol("m"),
        ])
        .is_ok()
    );
}

#[test]
fn test_window_text_pixel_size_from_t_starts_at_first_non_empty_line() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    {
        let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buffer.insert("\n\n  abc\n");
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64), Value::T],
    )
    .unwrap();
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    assert_eq!(result.cons_car(), Value::fixnum(5));
    assert_eq!(result.cons_cdr(), Value::fixnum(1));
}

#[test]
fn test_window_text_pixel_size_eval_window_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let ok = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .unwrap();
    match ok.kind() {
        ValueKind::Cons => {}
        other => panic!("expected cons return, got {other:?}"),
    }

    let err = builtin_window_text_pixel_size_ctx(&mut eval, &[Value::fixnum(999_999)]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_window_text_pixel_size_tty_frame_uses_char_cell_metrics() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    {
        let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buffer.insert("tiny\n");
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::fixnum(24),
            Value::T,
        ],
    )
    .unwrap();
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    assert_eq!(result.cons_car(), Value::fixnum(4));
    assert_eq!(result.cons_cdr(), Value::fixnum(2));
}

#[test]
fn window_text_pixel_size_counts_tty_wrapped_screen_rows() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-wrap-test", 10, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("123456789012\nnext\n");
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::fixnum(24),
            Value::T,
        ],
    )
    .expect("measure wrapped TTY buffer text");

    assert_eq!(result.cons_cdr(), Value::fixnum(4));
}

/// GNU `window_text_pixel_size` starts the ordinary display iterator
/// (`src/xdisp.c:11712-12042`), so its height uses the iterator's typed
/// `line_wrap` policy.  With `truncate-lines` non-nil a long logical line is
/// one screen row; it must not be divided by the TTY body width.
#[test]
fn window_text_pixel_size_honors_tty_truncate_lines() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-truncate-test", 10, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    eval.edit
        .buffers
        .set_buffer_local_property(buf_id, "truncate-lines", Value::T)
        .expect("enable truncation in measured buffer");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("123456789012345678901234567890\nnext");
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::fixnum(24),
            Value::T,
        ],
    )
    .expect("measure truncated TTY buffer text");

    // Two logical text lines plus the requested mode line.
    assert_eq!(result.cons_cdr(), Value::fixnum(3));
}

#[test]
fn test_window_text_pixel_size_ctx_coerces_bignum_positions_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("abc\n");
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;
    let positive_big = Value::bignum(Integer::from(1u64) << 100u32);

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64), positive_big],
    )
    .expect("GNU clips bignum FROM with fix_position");
    assert!(result.is_cons());

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::fixnum(1),
            positive_big,
        ],
    )
    .expect("GNU clips bignum TO with fix_position");
    assert!(result.is_cons());
}

#[test]
fn test_window_text_pixel_size_matches_gnu_trailing_line_semantics() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    {
        let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buffer.insert("hello\nworld\n\n");
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .unwrap();
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    assert_eq!(result.cons_car(), Value::fixnum(5));
    assert_eq!(result.cons_cdr(), Value::fixnum(3));

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::NIL,
            Value::T,
            Value::NIL,
            Value::fixnum(24),
            Value::T,
        ],
    )
    .unwrap();
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    assert_eq!(result.cons_car(), Value::fixnum(5));
    assert_eq!(
        result.cons_cdr(),
        Value::fixnum(3),
        "TO=t trims trailing blank lines before adding the mode line"
    );
}

#[test]
fn test_window_text_pixel_size_uses_char_positions_for_multibyte_range() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    {
        let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buffer.insert("α\nwide");
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::fixnum(3),
            Value::fixnum(5),
        ],
    )
    .unwrap();
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    assert_eq!(result.cons_car(), Value::fixnum(2));
    assert_eq!(result.cons_cdr(), Value::fixnum(1));
}

// ---------------------------------------------------------------------------
// `display` properties that measure in PIXELS: images.
//
// GNU's `window_text_pixel_size` runs the ordinary display iterator
// (`start_display` + `move_it_to`, src/xdisp.c:11719-12037), so an image
// contributes `it.pixel_width` to the row's advance and its own
// ascent/descent to the row's height (`produce_image_glyph`,
// src/xdisp.c:32447-32513; `image_ascent`, src/image.c:1887-1924).  The
// reference values in these tests are GNU 31.1 running against a real X frame
// with a 9x20 cell whose font splits into (ascent, descent) = (15, 5); the
// recorded runs are in `tmp/textsize/gnu.txt`, `gnu2.txt` and `gnu5.txt`.
// `IMPLEMENTATION.md`-style probes and the observation log live under
// `tmp/textsize/`.
// ---------------------------------------------------------------------------

/// A window-system frame for the image tests: a 10x20 cell whose font splits
/// into (ascent, descent) = (15, 5), exactly the split GNU 31.1 reported for
/// its default font in the reference run (`tmp/textsize/gnu5.txt`).
fn pixel_size_image_context() -> (Context, i64) {
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-image-pixels", 200, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 10.0;
        frame.char_height = 20.0;
        frame.font_pixel_size = 16.0;
        frame.font_ascent = 15.0;
        frame.set_window_system(Some(Value::symbol("x")));
    }
    // `create_frame' sized the window in pixels from the frame's UNSCALED cell,
    // so it is 200 px wide however wide the cell is.  X-LIMIT nil means the
    // window's body width (GNU `init_iterator`: `it.last_visible_x =
    // it.first_visible_x + body_width`), so a 200 px window would truncate
    // every one of these rows; give it the real reference frame's 80 columns
    // instead, as the GNU runs in `tmp/textsize/` had.
    //
    // The bounds also have to carry the scroll bars, fringes, margins and
    // dividers that the BODY excludes, or the body would be 774 px -- 77.4
    // cells -- and a soft wrap would land in the middle of a character, which
    // is a frame geometry no window has.
    let chrome = {
        let frame = eval.frame_manager().get(frame_id).expect("frame");
        let bounds = *frame.root_window().bounds();
        (bounds.width - window_body_width(&eval.frame_manager(), frame_id)).max(0.0)
    };
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .root_window_mut()
        .set_bounds(crate::window::Rect::new(
            0.0,
            0.0,
            80.0 * 10.0 + chrome,
            24.0 * 20.0,
        ));
    eval.set_display_host(Box::new(DecodedImageHost));
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;
    (eval, selected_window)
}

/// An image catalog whose every lookup resolves immediately to the size the
/// spec asked for.  A real decoder decodes the bitmap and then applies GNU's
/// `compute_image_size`; pinning `:width`/`:height` makes the decoded size the
/// requested one, which is how the reported repro built its image.
#[derive(Default)]
struct DecodedImageHost;

impl DisplayHost for DecodedImageHost {
    fn realize_gui_frame(
        &mut self,
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(
        &mut self,
        _request: neovm_eval::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }

    fn image_catalog(&self) -> Option<&dyn ImageCatalog> {
        Some(self)
    }
}

impl ImageCatalog for DecodedImageHost {
    fn lookup(&self, request: ImageResolveRequest, _limit: ImageSizeLimit) -> ImageLookup {
        let extent = request.size.placeholder_extent().unwrap_or((40, 30));
        let (width, height) = request.size.desired(
            extent.0,
            extent.1,
            f64::from(request.realization.layout_scale()),
        );
        ImageLookup::Ready(ReadyImage {
            load: ImageLoadToken::new(
                ImageId::new(7),
                ImageLoadAttempt::new(1).expect("nonzero test attempt"),
            ),
            metadata: ResolvedImageMetadata::from_layout(
                ImageLayoutExtent::new(width.max(1), height.max(1)),
                0,
                true,
                ImageMaskKind::Clipping,
            ),
        })
    }
}

/// The root window's body width in pixels, after `char_width` has been scaled
/// to the fixture's 10-pixel cell.
fn window_body_width(frames: &crate::window::FrameManager, fid: crate::window::FrameId) -> f32 {
    let Some(frame) = frames.get(fid) else {
        return 0.0;
    };
    crate::emacs_core::window_cmds::window_body_width_pixels(frames, fid, frame.root_window())
        as f32
}

/// `(image :type png :file FILE :width W :height H ...)`, the spec
/// `insert-image` puts in a `display` property.
fn image_display_spec(width: u32, height: u32, extra: &[(&'static str, Value)]) -> Value {
    let mut items = vec![
        Value::symbol("image"),
        Value::keyword(":type"),
        Value::symbol("png"),
        Value::keyword(":file"),
        Value::string("neomacs-test-image.png"),
        Value::keyword(":width"),
        Value::fixnum(i64::from(width)),
        Value::keyword(":height"),
        Value::fixnum(i64::from(height)),
    ];
    for (key, value) in extra {
        items.push(Value::keyword(key));
        items.push(*value);
    }
    Value::list(items)
}

/// A probe buffer under construction: literal text plus `display` runs, with
/// buffer positions derived from the text as it is appended.
struct ImageProbe {
    text: String,
    display_runs: Vec<(i64, i64, Value)>,
}

impl ImageProbe {
    fn new() -> Self {
        Self {
            text: String::new(),
            display_runs: Vec::new(),
        }
    }

    fn text(mut self, text: &str) -> Self {
        self.text.push_str(text);
        self
    }

    /// The single space GNU's `insert-image` inserts, carrying `spec` in its
    /// `display` property.
    fn image(mut self, spec: Value) -> Self {
        let start = self.text.chars().count() as i64 + 1;
        self.text.push(' ');
        let end = self.text.chars().count() as i64 + 1;
        self.display_runs.push((start, end, spec));
        self
    }

    /// Measure the probe in a window-system frame with a 10x20 cell.
    fn measure(self, x_limit: Value, y_limit: Value) -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_image_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        {
            let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
            buffer.insert(&self.text);
        }
        // The reference runs (`tmp/textsize/probe.el`) set `truncate-lines' in
        // the measured buffer before every measurement, so the row edge a
        // straying element meets is GNU's TRUNCATE and not WINDOW_WRAP.
        eval.edit
            .buffers
            .set_buffer_local_property(buf_id, "truncate-lines", Value::T)
            .expect("enable truncation in measured buffer");
        for (start, end, spec) in self.display_runs {
            neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
                &mut eval,
                Value::fixnum(start),
                Value::fixnum(end),
                Value::symbol("display"),
                spec,
                Value::NIL,
            )
            .expect("put display property");
        }
        let size = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::NIL,
                Value::NIL,
                x_limit,
                y_limit,
            ],
        )
        .expect("window-text-pixel-size");
        (
            size.cons_car().as_int().expect("integer width"),
            size.cons_cdr().as_int().expect("integer height"),
        )
    }
}

/// The reported repro: `ab` + a 200x80 image + `cd`.
///
/// GNU 31.1, 9x20 cell: `(236 . 80)` — 2 text cells + 200 px + 2 text cells
/// wide, and the row is the image's 80 px tall.  Neomacs measured `(45 . 20)`,
/// counting the image as one 9 px column and one 20 px row.
#[test]
fn window_text_pixel_size_measures_an_image_display_property() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::NIL, Value::NIL),
        (240, 80),
        "2 cells + 200px image + 2 cells, row height = image height"
    );

    // An image at the very start of the measured range.
    assert_eq!(
        ImageProbe::new()
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::NIL, Value::NIL),
        (220, 80),
        "200px image + 2 cells"
    );

    // ... and one ending the range.
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .measure(Value::NIL, Value::NIL),
        (220, 80),
        "2 cells + 200px image"
    );
}

/// Two images on one line, with text between them: the advances add.
#[test]
fn window_text_pixel_size_sums_two_images_on_one_row() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        ImageProbe::new()
            .image(image_display_spec(60, 40, &[]))
            .text("x")
            .image(image_display_spec(200, 80, &[]))
            .text("\n")
            .measure(Value::NIL, Value::NIL),
        (270, 80),
        "60 + 10 + 200 px wide; the tallest element (80) sets the row height"
    );
}

/// The tallest row element sets the row height, and rows add up.
#[test]
fn window_text_pixel_size_uses_the_tallest_row_element_for_height() {
    crate::test_utils::init_test_tracing();
    // A text row over an image-only row.
    assert_eq!(
        ImageProbe::new()
            .text("ab\n")
            .image(image_display_spec(200, 80, &[]))
            .text("\n")
            .measure(Value::NIL, Value::NIL),
        (200, 100),
        "the widest row is the image's 200 px; the height is 20 + 80"
    );

    // An image taller than the frame's line height, on the same row as text.
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(40, 300, &[]))
            .text("cd\n")
            .measure(Value::NIL, Value::NIL),
        (80, 300),
        "2 cells + 40px image + 2 cells; a 300px-tall image grows the text row to 300"
    );
}

/// X-LIMIT is the maximum width the function can return, and an image is
/// cropped at that row edge — the remainder of the image is not displayed, so
/// it contributes nothing.
#[test]
fn window_text_pixel_size_crops_an_image_at_the_x_limit() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::fixnum(120), Value::NIL),
        (120, 80),
        "the image is cropped at the 120 px row edge; the row is still 80 px tall"
    );

    // The image starts exactly at the limit: the row is truncated before it is
    // produced, so it does not even contribute its height.
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::fixnum(20), Value::NIL),
        (20, 20),
        "an image that starts at the row edge is not displayed at all"
    );

    // A limit that the image fits inside leaves the measurement alone.
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::fixnum(400), Value::NIL),
        (240, 80),
        "x-limit above the row width does not clip it"
    );
}

/// Y-LIMIT is in pixels; a limit wide enough for the image row measures it in
/// full.
#[test]
fn window_text_pixel_size_measures_an_image_row_under_the_y_limit() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        ImageProbe::new()
            .text("ab\n")
            .image(image_display_spec(200, 80, &[]))
            .text("\n")
            .measure(Value::NIL, Value::fixnum(100)),
        (200, 100),
        "a 100 px y-limit covers both rows (20 + 80)"
    );
}

/// An image's `:ascent` decides how much of it rises above the text baseline.
///
/// A row is `max (ascent) + max (descent)` over the elements on it
/// (`move_it_in_display_line_to`, src/xdisp.c:11203-11207) -- NOT the tallest
/// element's height -- so an image that hangs below the baseline grows the row
/// even when it is shorter than the cell, and an image that sits on the
/// baseline never grows it past the text ascent.  The expected heights are
/// GNU 31.1's, from the height/ascent sweep in `tmp/textsize/gnu5.txt` against
/// a font cell that splits 15/5.
#[test]
fn window_text_pixel_size_honours_image_ascent() {
    crate::test_utils::init_test_tracing();
    let height = |spec: Value| {
        ImageProbe::new()
            .text("ab")
            .image(spec)
            .text("cd\n")
            .measure(Value::NIL, Value::NIL)
            .1
    };

    // 30px images at each ascent policy.  GNU: 30 / 45 / 35 / 30.
    assert_eq!(height(image_display_spec(40, 30, &[])), 30, "default 50%");
    assert_eq!(
        height(image_display_spec(40, 30, &[(":ascent", Value::fixnum(0))])),
        45,
        ":ascent 0 puts the whole image below the baseline: 15 + 30"
    );
    assert_eq!(
        height(image_display_spec(
            40,
            30,
            &[(":ascent", Value::fixnum(100))]
        )),
        35,
        ":ascent 100 lifts it clear of the baseline: 30 + 5"
    );
    assert_eq!(
        height(image_display_spec(
            40,
            30,
            &[(":ascent", Value::symbol("center"))]
        )),
        30,
        ":ascent center is biased upward by the font metrics: 20 + 10"
    );

    // Shorter than the cell: the row stays as tall as the image reaches.
    // GNU: 20 (default) / 23 (:ascent 0) / 20 (:ascent 100).
    assert_eq!(
        height(image_display_spec(40, 8, &[])),
        20,
        "a short centered image does not change the row"
    );
    assert_eq!(
        height(image_display_spec(40, 8, &[(":ascent", Value::fixnum(0))])),
        23,
        ":ascent 0 keeps the image's 8px below the baseline: 15 + 8"
    );
    assert_eq!(
        height(image_display_spec(
            40,
            8,
            &[(":ascent", Value::fixnum(100))]
        )),
        20,
        ":ascent 100 keeps it inside the cell: max (15, 8) + 5"
    );

    // Tied with, or under, the cell height.  GNU: 25 (:ascent 100 at 20px).
    assert_eq!(
        height(image_display_spec(
            40,
            20,
            &[(":ascent", Value::fixnum(100))]
        )),
        25,
        "an image exactly one cell tall, raised: 20 + 5"
    );
}

/// `:margin` / `:relief` pad the image's glyph on every side, in the glyph's
/// own arithmetic (`produce_image_glyph`, src/xdisp.c:32447-32470):
/// `:margin 10` on a 200x80 image is a 220x100 glyph, `:relief 5` a 210x90 one.
/// GNU 31.1 measured `(256 . 100)` and `(246 . 90)` on its 9px cell.
#[test]
fn window_text_pixel_size_pads_an_image_by_its_margin() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(
                200,
                80,
                &[(":margin", Value::fixnum(10))]
            ))
            .text("cd\n")
            .measure(Value::NIL, Value::NIL),
        (260, 100),
        "200 + 2*10 px wide, 80 + 2*10 px tall"
    );
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(
                200,
                80,
                &[(":relief", Value::fixnum(5))]
            ))
            .text("cd\n")
            .measure(Value::NIL, Value::NIL),
        (250, 90),
        "relief pads like a margin of its magnitude"
    );
}

/// A terminal frame displays no images (GNU `valid_image_p` is false without a
/// window system, src/xdisp.c `handle_single_display_spec`), so the covered
/// space is ordinary text there.  Measured on GNU 31.1 under a pty
/// (`tmp/textsize/gnu7-tty.txt`): `ab` + image + `cd` measures `(5 . 1)`.
#[test]
fn window_text_pixel_size_ignores_images_on_a_terminal_frame() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    {
        let buffer = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buffer.insert("ab cd\n");
    }
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(3),
        Value::fixnum(4),
        Value::symbol("display"),
        image_display_spec(200, 80, &[]),
        Value::NIL,
    )
    .expect("put display property");
    let size = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    assert_eq!(
        (size.cons_car(), size.cons_cdr()),
        (Value::fixnum(5), Value::fixnum(1)),
        "the covered space is measured as one column on a terminal"
    );
}

/// A space carrying `display (space :align-to 80)` must measure as if the text
/// after it starts at column 80 — not as a single character column.  Mirrors
/// marginalia's right-aligned annotation (which uses align-to to pad the line).
#[test]
fn test_window_text_pixel_size_honors_display_align_to_column() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    // "AB" + space + "XY": the space is at column 2; align-to 80 pushes "XY" to
    // columns 80,81 so the widest column reached is 82.
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("AB XY");
    // Put `display (space :align-to 80)` on the single space (1-based pos 3..4).
    let spec = Value::list(vec![
        Value::symbol("space"),
        Value::symbol(":align-to"),
        Value::fixnum(80),
    ]);
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(3),
        Value::fixnum(4),
        Value::symbol("display"),
        spec,
        Value::NIL,
    )
    .expect("put display align-to property");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    assert!(result.is_cons(), "expected cons, got {:?}", result.kind());
    // char_width == 1.0, so pixels == columns.  Without the fix this would be
    // ~5 (2 chars + 1 space + 2 chars); with align-to honored it is 82.
    assert_eq!(
        result.cons_car(),
        Value::fixnum(82),
        "align-to 80 should make the line ~82 columns wide, not ~5"
    );
}

/// `display (space :align-to (+ left N))` is the form marginalia actually emits
/// (default `marginalia-align` is `left`).  `left` resolves to text-area column
/// 0, so the target column is N.
#[test]
fn test_window_text_pixel_size_honors_display_align_to_plus_left() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("AB XY");
    let spec = Value::list(vec![
        Value::symbol("space"),
        Value::symbol(":align-to"),
        Value::list(vec![
            Value::symbol("+"),
            Value::symbol("left"),
            Value::fixnum(80),
        ]),
    ]);
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(3),
        Value::fixnum(4),
        Value::symbol("display"),
        spec,
        Value::NIL,
    )
    .expect("put display align-to (+ left N) property");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    assert_eq!(result.cons_car(), Value::fixnum(82));
}

/// `display (space :width 20)` advances the running column by 20.
#[test]
fn test_window_text_pixel_size_honors_display_space_width() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    // "AB" (cols 0,1) + width-20 space (cols 2..22) + "XY" (cols 22,23) => 24.
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("AB XY");
    let spec = Value::list(vec![
        Value::symbol("space"),
        Value::symbol(":width"),
        Value::fixnum(20),
    ]);
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(3),
        Value::fixnum(4),
        Value::symbol("display"),
        spec,
        Value::NIL,
    )
    .expect("put display :width property");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    assert_eq!(
        result.cons_car(),
        Value::fixnum(24),
        ":width 20 should add 20 columns (2 + 20 + 2), not 1 (2 + 1 + 2)"
    );
}

/// GUI `window-text-pixel-size` honors `(space :height ...)` / `:relative-height`
/// / `:ascent` forms per GNU `produce_stretch_glyph` & `calc_pixel_width_or_height`
/// (`src/xdisp.c:30390-30604, 32922-32956`) using `ImageProbe`'s 10x20 (ascent 15) cell.
#[test]
fn test_window_text_pixel_size_honors_display_space_height_class() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure = |prefix: &str, spec: Value| {
        let mut probe = ImageProbe::new();
        if !prefix.is_empty() {
            probe = probe.text(prefix);
        }
        probe
            .image(spec)
            .measure(Value::fixnum(10000), Value::fixnum(10000))
    };

    // (N) pixel height, default width (1 col = 10px)
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(1)])
            ])
        ),
        (10, 1)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(5)])
            ])
        ),
        (10, 5)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(30)])
            ])
        ),
        (10, 30)
    );
    // Explicit :height 0 -> zero height, width still 1 col
    assert_eq!(
        measure(
            "",
            Value::list(vec![sym("space"), sym(":height"), Value::fixnum(0)])
        ),
        (10, 0)
    );
    // Integer / float line-height factors (truncated to int pixels like GNU)
    assert_eq!(
        measure(
            "",
            Value::list(vec![sym("space"), sym(":height"), Value::fixnum(1)])
        ),
        (10, 20)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![sym("space"), sym(":height"), Value::fixnum(2)])
        ),
        (10, 40)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![sym("space"), sym(":height"), Value::make_float(0.5)])
        ),
        (10, 10)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![sym("space"), sym(":height"), Value::make_float(2.27)])
        ),
        (10, 45),
        "2.27 * 20 = 45.4 truncates to 45 like GNU (int)tem"
    );
    // :relative-height
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":relative-height"),
                Value::make_float(0.5)
            ])
        ),
        (10, 10)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":relative-height"),
                Value::fixnum(2)
            ])
        ),
        (10, 40)
    );
    // Arithmetic expression (+ (10) (5)) and scaled unit (2 . height)
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![
                    sym("+"),
                    Value::list(vec![Value::fixnum(10)]),
                    Value::list(vec![Value::fixnum(5)]),
                ]),
            ])
        ),
        (10, 15)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::cons(Value::fixnum(2), sym("height")),
            ])
        ),
        (10, 40)
    );
    // Combined :width 0 / :width 2 with :height
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":width"),
                Value::fixnum(0),
                sym(":height"),
                Value::list(vec![Value::fixnum(1)]),
            ])
        ),
        (0, 1)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":width"),
                Value::fixnum(0),
                sym(":height"),
                Value::list(vec![Value::fixnum(30)]),
            ])
        ),
        (0, 30)
    );
    assert_eq!(
        measure(
            "",
            Value::list(vec![
                sym("space"),
                sym(":width"),
                Value::fixnum(2),
                sym(":height"),
                Value::list(vec![Value::fixnum(1)]),
            ])
        ),
        (20, 1)
    );
    // :ascent baseline split against preceding 'a' (cell ascent 15, descent 5)
    assert_eq!(
        measure(
            "a",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(30)]),
                sym(":ascent"),
                Value::fixnum(0),
            ])
        ),
        (20, 45),
        ":ascent 0 puts 30px below baseline: max(15,0) + max(5,30) = 45"
    );
    assert_eq!(
        measure(
            "a",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(30)]),
                sym(":ascent"),
                Value::fixnum(100),
            ])
        ),
        (20, 35),
        ":ascent 100 puts 30px above baseline: max(15,30) + max(5,0) = 35"
    );
    assert_eq!(
        measure(
            "a",
            Value::list(vec![
                sym("space"),
                sym(":height"),
                Value::list(vec![Value::fixnum(30)]),
                sym(":ascent"),
                Value::list(vec![Value::fixnum(10)]),
            ])
        ),
        (20, 35),
        ":ascent (10) puts 10 above, 20 below: max(15,10) + max(5,20) = 35"
    );
}

/// Reproduces the live vertico-posframe width bug.  Vertico stores the
/// candidate list in the `before-string` of a zero-length overlay anchored at
/// `point-max` (see vertico.el `vertico--display-candidates`:
/// `(make-overlay (point-max) (point-max) ...)` + `overlay-put ... 'before-string`).
/// Each candidate line carries marginalia's `display (space :align-to (+ left N))`
/// to right-pad the annotation.  posframe's `fit-frame-to-buffer` measures this
/// minibuffer with `window-text-pixel-size`, so the measured width MUST include
/// the aligned annotation — otherwise the child frame is too narrow and the
/// marginalia description is pushed off-screen.
///
/// Before the fix, `region_text_metrics_with_display` never processes the
/// *before-string* of an overlay anchored at the scan end (`point-max`): the
/// scan loop only visits positions `scan < end`, and the end-of-scan handler
/// processes *after-strings* only.  So the wide candidate line is invisible to
/// the measurement and the width collapses to the bare minibuffer prompt width.
#[test]
fn test_window_text_pixel_size_measures_overlay_before_string_at_point_max() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    // The minibuffer text: a short prompt "M-x ".  point-max is right after it.
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("M-x ");
    let point_max = eval
        .edit
        .buffers
        .get(buf_id)
        .expect("buffer")
        .accessible_char_region()
        .end()
        .get() as i64
        + 1; // 1-based char pos of point-max

    // Build the candidate before-string exactly like vertico:
    //   "\ncand1<space>desc1\ncand2<space>desc2"
    // where each <space> carries `display (space :align-to (+ left 40))`, which
    // pushes the description to column 40 (the marginalia annotation alignment).
    let s = "\ndescribe-function desc-a\nfind-file          desc-b";
    let before_string = Value::string(s);
    // Positions of the two alignment spaces (0-based char offsets into the
    // string): right after "describe-function" and after "find-file".
    let align_pos1 = s.find("describe-function ").unwrap() + "describe-function".len();
    let align_pos2 = s.rfind("find-file").unwrap() + "find-file".len();
    let spec = || {
        Value::list(vec![
            Value::symbol("space"),
            Value::symbol(":align-to"),
            Value::list(vec![
                Value::symbol("+"),
                Value::symbol("left"),
                Value::fixnum(40),
            ]),
        ])
    };
    set_string_text_properties_for_value(
        before_string,
        vec![
            StringTextPropertyRun {
                start: align_pos1,
                end: align_pos1 + 1,
                plist: Value::list(vec![Value::symbol("display"), spec()]),
            },
            StringTextPropertyRun {
                start: align_pos2,
                end: align_pos2 + 1,
                plist: Value::list(vec![Value::symbol("display"), spec()]),
            },
        ],
    );

    // Zero-length overlay at point-max with the candidate `before-string`,
    // mirroring `(make-overlay (point-max) (point-max) nil t t)`.
    let overlay = neovm_edit::emacs_core::buffer::builtin_make_overlay(
        &mut eval.edit.buffers,
        &[
            Value::fixnum(point_max),
            Value::fixnum(point_max),
            Value::NIL,
            Value::T,
            Value::T,
        ],
    )
    .expect("make candidates overlay");
    neovm_edit::emacs_core::buffer::builtin_overlay_put(
        &mut eval,
        &[overlay, Value::symbol("before-string"), before_string],
    )
    .expect("set before-string");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    let width = result.cons_car().as_int().expect("width");
    // char_width == 1.0, so pixels == columns.  With align-to honored, each
    // candidate line reaches column 40 + len("desc-a") == 46.  Without the fix
    // the before-string at point-max is skipped entirely and width is ~4 (the
    // "M-x " prompt only).
    assert!(
        width >= 46,
        "candidate before-string at point-max must be measured (with its \
         align-to annotation): expected width >= 46, got {width}"
    );
}

/// Plain text with no width-affecting `display` property must be unchanged: a
/// `display` STRING/other spec we do not model falls through to per-char column
/// counting (the covered char still counts as one column).
#[test]
fn test_window_text_pixel_size_plain_text_unchanged_by_fix() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("hello\nworld!");
    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    // Widest line is "world!" => 6 columns.
    assert_eq!(result.cons_car(), Value::fixnum(6));
    assert_eq!(result.cons_cdr(), Value::fixnum(2));
}

#[test]
fn window_text_pixel_size_cons_from_reports_offset_start() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\nd\ne\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(11), Value::fixnum(-3)),
            Value::fixnum(11),
            Value::NIL,
            Value::NIL,
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(3), Value::fixnum(5),])
    );
}

#[test]
fn window_text_pixel_size_clips_to_before_applying_from_offset() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\nd\ne\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(11), Value::fixnum(-3)),
            Value::fixnum(1),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(3), Value::fixnum(5),])
    );
}

#[test]
fn window_text_pixel_size_keeps_row_height_when_offset_moves_past_to() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\nd\ne\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(3)),
            Value::fixnum(3),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(0), Value::fixnum(1), Value::fixnum(7),])
    );
}

#[test]
fn window_text_pixel_size_negative_offset_at_clipped_to_has_zero_height() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(-1)),
            Value::fixnum(1),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(0), Value::fixnum(0), Value::fixnum(1),])
    );
}

#[test]
fn window_text_pixel_size_offset_to_trailing_empty_row_has_zero_height() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(3)),
            Value::fixnum(1),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(0), Value::fixnum(0), Value::fixnum(7),])
    );
}

#[test]
fn window_text_pixel_size_offset_in_empty_buffer_has_zero_height() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(1)),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(0), Value::fixnum(0), Value::fixnum(1),])
    );
}

#[test]
fn window_text_pixel_size_zero_cons_offset_preserves_pair_shape() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(5), Value::fixnum(0)),
            Value::fixnum(5),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(result, Value::cons(Value::fixnum(0), Value::fixnum(0)));
}

#[test]
fn window_text_pixel_size_positive_cons_offset_moves_forward() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\nd\ne\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(3)),
            Value::fixnum(11),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(2), Value::fixnum(7),])
    );
}

#[test]
fn window_text_pixel_size_positive_subrow_offset_stays_on_current_row() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .char_height = 16.0;
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\n");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(1)),
            Value::fixnum(7),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(48), Value::fixnum(1),])
    );
}

#[test]
fn window_text_pixel_size_offset_uses_live_row_pixel_heights() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .char_height = 16.0;
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\n");

    let row = |row, y, height, start, end| crate::window::DisplayRowSnapshot {
        row,
        y,
        height,
        start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(start)),
        end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(end)),
        ..Default::default()
    };
    let window_id = crate::window::WindowId(selected_window as u64);
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            rows: vec![
                row(0, 0, 10, 1, 2),
                row(1, 10, 30, 3, 4),
                row(2, 40, 10, 5, 6),
            ],
            ..Default::default()
        }]);

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(15)),
            Value::fixnum(7),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(32), Value::fixnum(3),])
    );
}

#[test]
fn retained_display_rows_reject_window_system_changes() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\n");
    let window_id = crate::window::WindowId(selected_window as u64);
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let layout_freshness = eval
        .window_display_snapshot_freshness(frame_id, window_id, buf_id)
        .expect("freshness token");
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            layout_freshness: Some(layout_freshness),
            ..Default::default()
        }]);
    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_some()
    );

    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));

    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_none()
    );
}

#[test]
fn retained_display_rows_reject_window_margin_changes() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let window_id = crate::window::WindowId(selected_window as u64);
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let layout_freshness = eval
        .window_display_snapshot_freshness(frame_id, window_id, buf_id)
        .expect("freshness token");
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            layout_freshness: Some(layout_freshness),
            ..Default::default()
        }]);
    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_some()
    );

    eval.eval_str("(set-window-margins (selected-window) 2 1)")
        .expect("change window margins after snapshot");

    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_none()
    );
}

#[test]
fn retained_display_rows_reject_window_face_filter_parameter_changes() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let window_id = crate::window::WindowId(selected_window as u64);
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let layout_freshness = eval
        .window_display_snapshot_freshness(frame_id, window_id, buf_id)
        .expect("freshness token");
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            layout_freshness: Some(layout_freshness),
            ..Default::default()
        }]);
    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_some()
    );

    eval.eval_str("(set-window-parameter (selected-window) 'indent-bars-whr 'right)")
        .expect("change a :window face-filter parameter after snapshot");

    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_none()
    );
}

#[test]
fn retained_display_rows_reject_restored_window_parameter_state() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let window_id = crate::window::WindowId(selected_window as u64);
    let frame_id = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    let saved_window = eval
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .selected_window()
        .expect("selected window")
        .clone();

    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .selected_window_mut()
        .expect("selected window")
        .parameters_mut()
        .push((Value::symbol("indent-bars-whr"), Value::symbol("right")));
    let layout_freshness = eval
        .window_display_snapshot_freshness(frame_id, window_id, buf_id)
        .expect("freshness token");
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            layout_freshness: Some(layout_freshness),
            ..Default::default()
        }]);
    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_some()
    );

    let mut restored_window = saved_window;
    restored_window
        .parameters_mut()
        .push((Value::symbol("indent-bars-whr"), Value::symbol("left")));
    *eval
        .frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .root_window_mut() = restored_window;

    assert!(
        eval.fresh_window_display_snapshot(frame_id, window_id, buf_id)
            .is_none()
    );
}

#[test]
fn window_text_pixel_size_preserves_pixel_progress_beyond_live_rows() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .char_height = 16.0;
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("a\nb\nc\nd\n");

    let row = |row, y, start, end| crate::window::DisplayRowSnapshot {
        row,
        y,
        height: 5,
        start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(start)),
        end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(end)),
        ..Default::default()
    };
    let window_id = crate::window::WindowId(selected_window as u64);
    eval.frame_manager_mut()
        .selected_frame_mut()
        .expect("selected frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            rows: vec![row(0, 0, 1, 2), row(1, 5, 3, 4), row(2, 10, 5, 6)],
            ..Default::default()
        }]);

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(15)),
            Value::fixnum(9),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(1), Value::fixnum(16), Value::fixnum(7),])
    );
}

#[test]
fn window_text_pixel_size_forward_offset_stays_on_final_unterminated_row() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("abc");

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(1), Value::fixnum(1)),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(3), Value::fixnum(1), Value::fixnum(1),])
    );
}

#[test]
fn window_text_pixel_size_cons_offset_counts_wrapped_rows() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert(&format!("{}\nb\nc\n", "a".repeat(400)));

    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            Value::cons(Value::fixnum(406), Value::fixnum(-3)),
            Value::fixnum(406),
        ],
    )
    .expect("window-text-pixel-size");

    assert_eq!(
        result,
        Value::list(vec![Value::fixnum(2), Value::fixnum(3), Value::fixnum(399),])
    );
}

/// GNU's display iterator resolves every `face' property run while measuring
/// text for `window-text-pixel-size'.  A missing named face is therefore a
/// log-only diagnostic even when no redisplay callback is installed (the path
/// used by `fit-window-to-buffer' in batch mode).
#[test]
fn window_text_pixel_size_logs_invalid_named_face_property_runs() {
    crate::test_utils::init_test_tracing();
    let (mut eval, selected_window) = pixel_size_tty_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("prefix alpha attrs layered");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(8),
        Value::fixnum(13),
        Value::symbol("face"),
        Value::symbol("missing-face"),
        Value::NIL,
    )
    .expect("put missing face property");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(14),
        Value::fixnum(19),
        Value::symbol("face"),
        Value::list(vec![Value::keyword(":weight"), Value::symbol("bold")]),
        Value::NIL,
    )
    .expect("put valid face attribute plist");
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        &mut eval,
        Value::fixnum(20),
        Value::fixnum(27),
        Value::symbol("face"),
        Value::list(vec![
            Value::symbol("bold"),
            Value::symbol("other-missing-face"),
        ]),
        Value::NIL,
    )
    .expect("put layered face references");

    builtin_window_text_pixel_size_ctx(&mut eval, &[Value::make_window(selected_window as u64)])
        .expect("window-text-pixel-size");

    let messages_id = eval
        .edit
        .buffers
        .find_buffer_by_name("*Messages*")
        .expect("face diagnostic should create *Messages*");
    assert_eq!(
        eval.edit
            .buffers
            .get(messages_id)
            .expect("*Messages* live")
            .buffer_string(),
        "Invalid face reference: missing-face\nInvalid face reference: other-missing-face\n"
    );
}

fn window_text_pixel_size_backend_trace(kind: BufferTextBackendKind) -> (i64, i64) {
    let mut eval = interactive_context();
    convert_current_buffer_text_backend(&mut eval, kind);
    fragment_current_buffer(&mut eval, "αx\nb\tc\nlast\n\n");
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-backend-pixels", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 2.0;
        frame.char_height = 3.0;
        frame.font_pixel_size = 3.0;
        frame.set_window_system(None);
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;

    let size = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[Value::make_window(selected_window as u64)],
    )
    .expect("window-text-pixel-size");
    assert!(size.is_cons(), "expected cons, got {:?}", size.kind());
    (
        size.cons_car().as_int().expect("pixel width integer"),
        size.cons_cdr().as_int().expect("pixel height integer"),
    )
}

#[test]
fn implemented_text_backends_match_window_text_pixel_size_metrics() {
    crate::test_utils::init_test_tracing();
    let baseline = window_text_pixel_size_backend_trace(BufferTextBackendKind::GapBuffer);
    assert_eq!(baseline, (18, 12));

    for kind in implemented_text_backends() {
        assert_eq!(
            window_text_pixel_size_backend_trace(kind),
            baseline,
            "{kind:?}"
        );
    }
}

#[test]
fn test_pos_visible_in_window_p() {
    crate::test_utils::init_test_tracing();
    let result = builtin_pos_visible_in_window_p(&[Value::fixnum(1)]).unwrap();
    assert!(result.is_nil());

    let result = builtin_pos_visible_in_window_p(&[Value::fixnum(100), Value::symbol("window")])
        .unwrap_err();
    match result.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("window-live-p"));
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let result =
        builtin_pos_visible_in_window_p(&[Value::symbol("left"), Value::fixnum(1)]).unwrap_err();
    match result.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("window-live-p"));
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let result = builtin_pos_visible_in_window_p(&[Value::symbol("left")]).unwrap_err();
    match result.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("integer-or-marker-p"));
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let result =
        builtin_pos_visible_in_window_p(&[Value::fixnum(1), Value::NIL, Value::fixnum(1)]).unwrap();
    assert!(result.is_nil());
}

#[test]
fn test_pos_visible_in_window_p_eval_window_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let err = builtin_pos_visible_in_window_p_ctx(&mut eval, &[Value::NIL, Value::string("x")])
        .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err =
        builtin_pos_visible_in_window_p_ctx(&mut eval, &[Value::symbol("left"), Value::fixnum(1)])
            .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data[0], Value::symbol("window-live-p"));
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let ok = builtin_pos_visible_in_window_p_ctx(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(ok.is_nil());
}

#[test]
fn test_pos_visible_in_window_p_eval_returns_partial_geometry_for_live_window() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    eval.set_variable("noninteractive", Value::NIL);
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-pos", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abc\ndef\nghi\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(4));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf {
                window_start,
                point,
                ..
            } => {
                *window_start = LispCharPos1::ONE;
                *point = LispCharPos1::from_one_based_usize(5);
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
    }

    let result = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[
            Value::fixnum(5),
            Value::make_window(selected_window.0),
            Value::T,
        ],
    )
    .unwrap();
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(0 16)"
    );
}

#[test]
fn posn_at_point_queries_the_target_instead_of_completing_the_viewport() {
    use crate::window::{WindowLayoutQueryOutcome, WindowLayoutQueryScope};
    let mut eval = interactive_context();
    let buffer = eval.edit.buffers.current_buffer().unwrap().id();
    eval.edit
        .buffers
        .get_mut(buffer)
        .unwrap()
        .insert("first\nsecond\nthird\n");
    let frame = eval
        .frame_manager_mut()
        .create_frame("point-target-query", 160, 96, buffer);
    let window = eval.frame_manager().get(frame).unwrap().selected_window;
    let scopes = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = scopes.clone();
    eval.install_window_layout_query(move |_, _, _, scope| {
        observed.borrow_mut().push(scope);
        WindowLayoutQueryOutcome::Unavailable
    })
    .expect("install the layout-query handler");
    builtin_posn_at_point(&mut eval, &[Value::fixnum(3), Value::make_window(window.0)]).unwrap();
    assert_eq!(
        scopes.borrow().as_slice(),
        &[WindowLayoutQueryScope::Position {
            target: LispCharPos1::new(3),
        }]
    );
}

#[test]
fn line_numbers_point_independence_uses_defaults_and_local_overrides() {
    for (setup, expected) in [
        ("(set-default 'display-line-numbers 'relative)", false),
        ("(set-default 'display-line-numbers 'visual)", false),
        ("(set-default 'display-line-numbers nil)", true),
        ("(set-default 'display-line-numbers t)", true),
        ("(set-default 'display-line-numbers 'absolute)", true),
        (
            "(progn (set-default 'display-line-numbers 'relative) (set (make-local-variable 'display-line-numbers) nil))",
            true,
        ),
        (
            "(progn (set-default 'display-line-numbers 'relative) (set (make-local-variable 'display-line-numbers) t))",
            true,
        ),
        (
            "(progn (set-default 'display-line-numbers t) (set (make-local-variable 'display-line-numbers) nil))",
            true,
        ),
        (
            "(progn (set-default 'display-line-numbers nil) (set (make-local-variable 'display-line-numbers) 'absolute))",
            true,
        ),
    ] {
        let mut eval = interactive_context();
        let buffer = eval.edit.buffers.current_buffer().unwrap().id();
        let frame = eval.frame_manager_mut().create_frame(
            "line-number-point-independence",
            160,
            96,
            buffer,
        );
        eval.eval_str(setup).unwrap();
        assert_eq!(
            line_numbers_are_point_independent(&eval, frame, buffer),
            expected,
            "{setup}"
        );
    }
}

#[test]
fn line_number_faces_use_gnu_frame_local_inherit_equality() {
    use crate::emacs_core::xfaces::lisp_faces_equal_in_frame;

    let mut eval = interactive_context();
    let buffer = eval.edit.buffers.current_buffer().unwrap().id();
    let frame = eval
        .frame_manager_mut()
        .create_frame("line-number-face-equality", 160, 96, buffer);

    // GNU's default `line-number-current-line` is `(t :inherit line-number)`:
    // every other lface slot is unspecified, so `internal-lisp-face-equal-p`
    // with INHERIT=t considers the definitions equal (src/xfaces.c:4556-4594).
    // Bind this frame's table: `(frame--face-hash-table)` reads the selected
    // frame, which a test context need not have selected.
    let table = eval.frame_manager().get(frame).unwrap().face_hash_table();
    eval.set_variable("line-number-test-face-table", table);
    eval.eval_str(
        "(let ((vector (make-vector 20 'unspecified)))
           (aset vector 0 'face)
           (aset vector 16 'line-number)
           (puthash 'line-number-current-line vector line-number-test-face-table))",
    )
    .unwrap();
    assert!(
        lisp_faces_equal_in_frame(
            &eval,
            frame,
            "line-number",
            "line-number-current-line",
            true
        ),
        "direct :inherit must compare equal"
    );
    assert!(
        !lisp_faces_equal_in_frame(
            &eval,
            frame,
            "line-number",
            "line-number-current-line",
            false
        ),
        "without INHERIT the vectors differ"
    );
    eval.eval_str("(setq display-line-numbers t)").unwrap();
    assert!(
        line_numbers_are_point_independent(&eval, frame, buffer),
        "inherit-only current-line face keeps absolute numbering point-independent"
    );

    // Any additional geometry-affecting attribute defeats the inherit rule.
    eval.eval_str("(aset (gethash 'line-number-current-line line-number-test-face-table) 4 2)")
        .unwrap();
    assert!(
        !lisp_faces_equal_in_frame(
            &eval,
            frame,
            "line-number",
            "line-number-current-line",
            true
        ),
        "a :height attribute must decline reuse"
    );
    assert!(!line_numbers_are_point_independent(&eval, frame, buffer));
}

#[test]
fn pos_visible_in_new_live_window_falls_back_when_active_presentation_predates_it() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let original_buffer = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-new-window", 800, 600, original_buffer);
    let original_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: original_window,
                    ..Default::default()
                }],
            )
            .expect("initial presentation");
    }

    // Model the real Issue #249 ordering: help-mode creates a live window,
    // then asks whether its point is visible before the asynchronous GUI has
    // presented a frame containing that new window.
    let help_buffer = eval.edit.buffers.create_buffer("*Disabled Command*");
    let help_window = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            original_window,
            crate::window::SplitDirection::Horizontal,
            help_buffer,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("help window");

    let result = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[
            Value::fixnum(1),
            Value::make_window(help_window.0),
            Value::T,
        ],
    )
    .expect("a live window must not expose presentation-lag as a Lisp error");

    assert_eq!(neovm_eval::emacs_core::print::print_value(&result), "(0 0)");
}

#[test]
fn test_pos_visible_in_window_p_noninteractive_returns_nil_like_gnu_batch() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    eval.set_variable("noninteractive", Value::T);
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-batch-pos", 160, 64, buf_id);
    // GNU `pos_visible_p` answers nil because the --batch frame is the
    // INITIAL frame (`FRAME_INITIAL_P`), not because `noninteractive` is t:
    // model the batch condition the way GNU carries it.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .initial = true;
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abc\ndef\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(1));
    }

    let implicit = builtin_pos_visible_in_window_p_ctx(&mut eval, &[Value::fixnum(1)]).unwrap();
    assert!(implicit.is_nil());

    let explicit = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[Value::fixnum(1), Value::make_window(selected_window.0)],
    )
    .unwrap();
    assert!(explicit.is_nil());
}

#[test]
/// The snapshot arm answers with the rows the snapshot actually holds.
///
/// This test used to run the same scenario with NO committed redisplay cache
/// and pin `(16 1 16 0)` -- a geometry approximation, not a matrix. GNU
/// `Fwindow_line_height` returns nil there (src/window.c:2082-2089), so that
/// case now belongs to
/// `window_line_height_refuses_every_line_form_without_a_current_matrix_like_gnu`
/// and this one keeps what it was named for by publishing a real snapshot.
fn test_window_line_height_eval_returns_live_gui_row_metrics() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-line-height", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abc\ndef\nghi\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(4));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf {
                window_start,
                point,
                ..
            } => {
                *window_start = LispCharPos1::ONE;
                *point = LispCharPos1::from_one_based_usize(5);
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
    }
    {
        let row = |index: i64, start: usize, end: usize| crate::window::DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row: index,
            y: index * 16,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 48,
            end_col: 3,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::from_one_based_usize(
                start,
            )),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::from_one_based_usize(end)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        };
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            rows: vec![row(0, 1, 5), row(1, 5, 9), row(2, 9, 13), row(3, 13, 13)],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let first = builtin_window_line_height(
        &mut eval,
        &vec![Value::fixnum(0), Value::make_window(selected_window.0)],
    )
    .unwrap();
    let third = builtin_window_line_height(
        &mut eval,
        &vec![Value::fixnum(2), Value::make_window(selected_window.0)],
    )
    .unwrap();
    let last = builtin_window_line_height(
        &mut eval,
        &vec![Value::fixnum(-1), Value::make_window(selected_window.0)],
    )
    .unwrap();
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&first),
        "(16 0 0 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&third),
        "(16 2 32 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&last),
        "(16 3 48 0)"
    );
}

#[test]
fn test_window_line_height_eval_uses_exact_chrome_rows() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-line-height-chrome", 160, 80, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: selected_window,
                    tab_line_height: 5,
                    header_line_height: 7,
                    mode_line_height: 9,
                    rows: vec![
                        crate::window::DisplayRowSnapshot {
                            truncated_end_buffer_pos: None,
                            row: 0,
                            y: 0,
                            height: 5,
                            extra_line_spacing: 0,
                            start_x: 0,
                            start_col: 0,
                            end_x: 20,
                            end_col: 2,
                            start_buffer_pos: None,
                            end_buffer_pos: None,
                            end_source: Default::default(),
                            leading_skip: Default::default(),
                            scrolled_start: None,
                            fringe: Default::default(),
                        },
                        crate::window::DisplayRowSnapshot {
                            truncated_end_buffer_pos: None,
                            row: 1,
                            y: 5,
                            height: 7,
                            extra_line_spacing: 0,
                            start_x: 0,
                            start_col: 0,
                            end_x: 20,
                            end_col: 2,
                            start_buffer_pos: None,
                            end_buffer_pos: None,
                            end_source: Default::default(),
                            leading_skip: Default::default(),
                            scrolled_start: None,
                            fringe: Default::default(),
                        },
                        crate::window::DisplayRowSnapshot {
                            truncated_end_buffer_pos: None,
                            row: 2,
                            y: 12,
                            height: 11,
                            extra_line_spacing: 0,
                            start_x: 0,
                            start_col: 0,
                            end_x: 20,
                            end_col: 2,
                            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(3)),
                            end_source: Default::default(),
                            leading_skip: Default::default(),
                            scrolled_start: None,
                            fringe: Default::default(),
                        },
                        crate::window::DisplayRowSnapshot {
                            truncated_end_buffer_pos: None,
                            row: 3,
                            y: 23,
                            height: 9,
                            extra_line_spacing: 0,
                            start_x: 0,
                            start_col: 0,
                            end_x: 20,
                            end_col: 2,
                            start_buffer_pos: None,
                            end_buffer_pos: None,
                            end_source: Default::default(),
                            leading_skip: Default::default(),
                            scrolled_start: None,
                            fringe: Default::default(),
                        },
                    ],
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("presented geometry");
    }

    let tab = builtin_window_line_height(
        &mut eval,
        &vec![
            Value::symbol("tab-line"),
            Value::make_window(selected_window.0),
        ],
    )
    .unwrap();
    let header = builtin_window_line_height(
        &mut eval,
        &vec![
            Value::symbol("header-line"),
            Value::make_window(selected_window.0),
        ],
    )
    .unwrap();
    let mode = builtin_window_line_height(
        &mut eval,
        &vec![
            Value::symbol("mode-line"),
            Value::make_window(selected_window.0),
        ],
    )
    .unwrap();

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tab),
        "(5 0 0 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&header),
        "(7 0 0 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&mode),
        "(9 0 23 0)"
    );
}

/// GNU `Fwindow_line_height` returns `row->y` for YPOS (window.c:2153-2156),
/// and a current-matrix row's `y` counts from the window top, tab and header
/// lines included. Under a 17 px header line the pinned 31.1 oracle answers
/// `(window-line-height 0)` with `(17 0 17 0)` and `(window-line-height 1)`
/// with `(17 1 34 0)`: VPOS is the text-row index, YPOS is not shifted to the
/// text area.
#[test]
fn test_window_line_height_eval_reports_text_rows_from_the_window_top_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-line-height-text-origin", 160, 80, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            tab_line_height: 5,
            header_line_height: 7,
            rows: vec![
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 0,
                    y: 0,
                    height: 5,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 20,
                    end_col: 2,
                    start_buffer_pos: None,
                    end_buffer_pos: None,
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 1,
                    y: 5,
                    height: 7,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 20,
                    end_col: 2,
                    start_buffer_pos: None,
                    end_buffer_pos: None,
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 2,
                    y: 12,
                    height: 11,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 20,
                    end_col: 2,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(3)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 3,
                    y: 23,
                    height: 13,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 20,
                    end_col: 2,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(4)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(6)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
            ],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let first = builtin_window_line_height(
        &mut eval,
        &vec![Value::fixnum(0), Value::make_window(selected_window.0)],
    )
    .unwrap();
    let last = builtin_window_line_height(
        &mut eval,
        &vec![Value::fixnum(-1), Value::make_window(selected_window.0)],
    )
    .unwrap();

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&first),
        "(11 0 12 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&last),
        "(13 1 23 0)"
    );
}

#[test]
fn test_posn_at_point_eval_uses_exact_redisplay_snapshot() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abcdef\n");
        buf.insert(&"long off-screen tail 中文\n".repeat(100_000));
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(4));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        let window = frame
            .find_window_mut(selected_window)
            .expect("selected window");
        match window {
            crate::window::Window::Leaf {
                window_start,
                point,
                ..
            } => {
                *window_start = LispCharPos1::ONE;
                *point = LispCharPos1::from_one_based_usize(5);
            }
            other => panic!("expected leaf window, got {:?}", other),
        }
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: selected_window,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(
                            144.0, 24.0, 800.0, 600.0,
                        ),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            168.0, 41.0, 760.0, 560.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    text_area_left_offset: 999,
                    header_line_height: 88,
                    tab_line_height: 99,
                    points: vec![crate::window::DisplayPointSnapshot {
                        role: crate::window::DisplayPointRole::Glyph,
                        buffer_pos: neovm_edit::buffer::LispCharPos1::new(5),
                        x: 72,
                        y: 999,
                        width: 7,
                        height: 17,
                        row: 99,
                        col: 9,
                    }],
                    body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                        output_row: 99,
                        body_row: 2,
                        body_y: 34,
                    }],
                    rows: vec![crate::window::DisplayRowSnapshot {
                        truncated_end_buffer_pos: None,
                        row: 1,
                        y: 18,
                        height: 30,
                        extra_line_spacing: 0,
                        start_x: 0,
                        start_col: 0,
                        end_x: 0,
                        end_col: 0,
                        start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(5)),
                        end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(5)),
                        end_source: Default::default(),
                        leading_skip: Default::default(),
                        scrolled_start: None,
                        fringe: Default::default(),
                    }],
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("presented geometry");
    }

    APPROX_WINDOW_TEXT_COPIED_CHARS.with(|count| count.set(0));
    let result = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(5), Value::make_window(selected_window.0)],
    )
    .unwrap();
    assert_eq!(
        APPROX_WINDOW_TEXT_COPIED_CHARS.with(std::cell::Cell::get),
        0,
        "exact position queries must not copy an approximate buffer-text context"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(#<window 1> 5 (72 . 34) 0 nil 5 (9 . 2) nil (0 . 0) (7 . 17))"
    );

    // The original fixture has pixel dimensions but no terminal current
    // matrix. Preserve that legacy contract above; now supply raw row99,
    // including the deliberately different body-row mapping2.
    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 99, 10)]);
    let tty = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(5), Value::make_window(selected_window.0)],
    )
    .expect("TTY accepted extent");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 5 (72 . 34) 0 nil 5 (9 . 2) nil (0 . 0) (1 . 0))"
    );
}

#[test]
fn test_posn_at_point_reports_text_area_relative_y_below_window_chrome() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-chrome", 800, 600, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("completion");
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            header_line_height: 5,
            tab_line_height: 17,
            points: vec![crate::window::DisplayPointSnapshot {
                role: crate::window::DisplayPointRole::Glyph,
                buffer_pos: neovm_edit::buffer::LispCharPos1::new(1),
                x: 54,
                y: 313,
                width: 7,
                height: 17,
                row: 17,
                col: 0,
            }],
            rows: vec![crate::window::DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 17,
                y: 313,
                height: 17,
                extra_line_spacing: 0,
                start_x: 54,
                start_col: 0,
                end_x: 61,
                end_col: 1,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let result = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(1), Value::make_window(selected_window.0)],
    )
    .expect("posn-at-point");

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(#<window 1> 1 (54 . 291) 0 nil 1 (0 . 15) nil (0 . 0) (7 . 17))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 17, 1)]);
    let tty = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(1), Value::make_window(selected_window.0)],
    )
    .expect("TTY accepted extent below chrome");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 1 (54 . 291) 0 nil 1 (0 . 15) nil (0 . 0) (1 . 0))"
    );
}

#[test]
fn posn_at_point_recomputes_a_terminal_window_redisplay_has_not_drawn_yet() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    // Ledger 201, row 1.  GNU answers `posn-at-point` with no redisplay at all:
    // `Fposn_at_point` goes through `Fpos_visible_in_window_p` ->
    // `pos_visible_p`, which runs `start_display` from `w->start` and
    // `move_it_to` on every call (src/xdisp.c:1772-1774).  The only glyph-matrix
    // read on that whole path fills in the WIDTH/HEIGHT cell and is guarded,
    // `else { *width = *height = 0; }` (src/dispnew.c:6394-6420).  Measured on
    // GNU 31.0.90 over a pty, cold:
    //   pos=83 posn=(83 (20 . 0) 0 nil 83 (20 . 0) nil (0 . 0) (0 . 0))
    // and warm the same call answers `... (1 . 0)`.  The unpopulated matrix
    // costs GNU one cell of ten, and nothing else.
    //
    // This port answered nil for ALL 144 cold posn probes of ledger 201's sweep
    // because it read only the retained redisplay snapshot.  The frontend's
    // synchronous single-window layout seam -- the one `(window-end WINDOW t)`
    // already uses -- is this port's `start_display`, so ask it.
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-cold", 800, 600, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .initial = false;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("completion");
        buf.insert(&"long off-screen tail 中文\n".repeat(100_000));
    }
    // No `commit_redisplay_cache_for_test`: redisplay has never run for this
    // window, which is exactly the state a `-l` script sees before the command
    // loop's first redisplay.
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .redisplay_snapshot(window_id)
            .is_none(),
        "the fixture must start with no retained rows, or it measures the warm path"
    );

    let calls = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = std::rc::Rc::clone(&calls);
    eval.install_window_layout_query(move |_eval, queried_frame, queried_window, _scope| {
        assert_eq!(queried_frame, frame_id);
        assert_eq!(queried_window, window_id);
        observed.set(observed.get() + 1);
        crate::window::WindowLayoutQueryOutcome::Ready(crate::window::WindowLayoutQuery::new(
            neovm_edit::buffer::LispCharPos1::ONE,
            Some(crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id,
                points: vec![crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(1),
                    x: 54,
                    y: 17,
                    width: 7,
                    height: 17,
                    row: 1,
                    col: 0,
                }],
                rows: vec![crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 1,
                    y: 17,
                    height: 17,
                    extra_line_spacing: 0,
                    start_x: 54,
                    start_col: 0,
                    end_x: 61,
                    end_col: 1,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                }],
                ..crate::window::WindowDisplaySnapshot::default()
            }),
        ))
    })
    .expect("install the layout-query handler");

    APPROX_WINDOW_TEXT_COPIED_CHARS.with(|count| count.set(0));
    let result = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(1), Value::make_window(window_id.0)],
    )
    .expect("posn-at-point");

    assert_eq!(
        APPROX_WINDOW_TEXT_COPIED_CHARS.with(std::cell::Cell::get),
        0,
        "exact position queries must not copy an approximate buffer-text context"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(#<window 1> 1 (54 . 17) 0 nil 1 (0 . 1) nil (0 . 0) (7 . 17))",
        "a window redisplay has not drawn is recomputed, not reported as invisible"
    );
    assert_eq!(
        calls.get(),
        1,
        "one row walk answers the query, as GNU's single move_it_to does"
    );

    // A query-only row walk must not become an accepted current matrix.
    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    let tty = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(1), Value::make_window(window_id.0)],
    )
    .expect("cold TTY exact geometry");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 1 (54 . 17) 0 nil 1 (0 . 1) nil (0 . 0) (0 . 0))"
    );
    assert_eq!(
        calls.get(),
        2,
        "each query performs exactly one canonical row walk"
    );
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .redisplay_snapshot(window_id)
            .is_none(),
        "query geometry must not publish accepted TTY glyph extents"
    );
}

#[test]
fn gui_posn_at_point_uses_next_presented_glyph_only_within_the_same_body_row() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("posn-hidden", 800, 600, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert("abcdefghijklmnopqrstuvwxyz\n");
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 800.0, 600.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    points: vec![
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: neovm_edit::buffer::LispCharPos1::new(10),
                            x: 24,
                            y: 18,
                            width: 8,
                            height: 16,
                            row: 0,
                            col: 3,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: neovm_edit::buffer::LispCharPos1::new(14),
                            x: 56,
                            y: 18,
                            width: 8,
                            height: 16,
                            row: 0,
                            col: 7,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: neovm_edit::buffer::LispCharPos1::new(20),
                            x: 0,
                            y: 34,
                            width: 8,
                            height: 16,
                            row: 1,
                            col: 0,
                        },
                    ],
                    body_rows: vec![
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 0,
                            body_row: 0,
                            body_y: 18,
                        },
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 1,
                            body_row: 1,
                            body_y: 34,
                        },
                    ],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
    }

    let hidden_on_row = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(12), Value::make_window(window_id.0)],
    )
    .expect("hidden position query");
    let gap_between_rows = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(17), Value::make_window(window_id.0)],
    )
    .expect("between-row position query");

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&hidden_on_row),
        format!(
            "(#<window {}> 14 (56 . 18) 0 nil 14 (7 . 0) nil (0 . 0) (8 . 16))",
            window_id.0
        )
    );
    assert!(
        gap_between_rows.is_nil(),
        "a missing position between two presented rows must remain invisible"
    );
}

#[test]
fn tty_posn_at_x_y_uses_the_named_live_grid_approximation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-xy-chrome", 160, 80, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abcdef\n");
    }
    let result = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(30),
            Value::fixnum(40),
            Value::make_window(selected_window.0),
            Value::NIL,
        ],
    )
    .expect("posn-at-x-y");

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&result),
        "(#<window 1> 8 (30 . 40) 0 nil 8 (3 . 1) nil (30 . 24) (0 . 0))"
    );
}

#[test]
fn posn_at_x_y_uses_one_presented_transform_for_text_window_and_frame_coordinates() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("posn-presented", 800, 600, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(
                            144.0, 24.0, 800.0, 600.0,
                        ),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            168.0, 41.0, 760.0, 560.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    text_area_left_offset: 999,
                    points: vec![crate::window::DisplayPointSnapshot {
                        role: crate::window::DisplayPointRole::Glyph,
                        buffer_pos: neovm_edit::buffer::LispCharPos1::ONE,
                        x: 72,
                        y: 999,
                        width: 7,
                        height: 17,
                        row: 99,
                        col: 9,
                    }],
                    body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                        output_row: 99,
                        body_row: 2,
                        body_y: 34,
                    }],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
    }

    let cases = [
        vec![
            Value::fixnum(72),
            Value::fixnum(51),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
        vec![
            Value::fixnum(96),
            Value::fixnum(51),
            Value::make_window(window_id.0),
            Value::T,
        ],
        vec![
            Value::fixnum(240),
            Value::fixnum(75),
            Value::make_frame(frame_id.0),
            Value::NIL,
        ],
    ];
    for args in &cases {
        let result =
            builtin_posn_at_x_y(&mut eval, &args.clone()).expect("presented coordinate query");
        assert_eq!(
            neovm_eval::emacs_core::print::print_value(&result),
            format!(
                "(#<window {}> 1 (72 . 34) 0 nil 1 (9 . 2) nil (0 . 0) (7 . 17))",
                window_id.0
            )
        );
    }

    assert!(
        eval.frame_manager_mut()
            .get_mut(frame_id)
            .expect("frame")
            .retire_display_presentation(crate::window::geometry::PresentationId::new(1))
    );
    assert!(
        eval.frame_manager()
            .get(frame_id)
            .expect("frame")
            .active_presentation_geometry()
            .is_none()
    );
    // Renderer retirement releases native interaction geometry. Accepted Lisp
    // redisplay geometry still supplies the exact transform, including the
    // materialized body rows rather than the stale live compatibility offsets.
    for args in cases {
        let result = builtin_posn_at_x_y(&mut eval, &args)
            .expect("completed coordinate query after renderer retirement");
        assert_eq!(
            neovm_eval::emacs_core::print::print_value(&result),
            format!(
                "(#<window {}> 1 (72 . 34) 0 nil 1 (9 . 2) nil (0 . 0) (7 . 17))",
                window_id.0
            )
        );
    }
}

#[test]
fn frame_relative_posn_at_x_y_rejects_new_surface_area_outside_stale_presentation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buffer = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("posn-expose", 800, 600, buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 800.0, 600.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 800.0, 600.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    points: vec![crate::window::DisplayPointSnapshot {
                        role: crate::window::DisplayPointRole::Glyph,
                        buffer_pos: neovm_edit::buffer::LispCharPos1::ONE,
                        x: 790,
                        y: 10,
                        width: 8,
                        height: 16,
                        row: 0,
                        col: 99,
                    }],
                    body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                        output_row: 0,
                        body_row: 0,
                        body_y: 10,
                    }],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
        // The native surface clock advances before evaluator redisplay publishes
        // replacement geometry.  Presentation #1 remains 800x600.
        frame.resize_pixelwise(1975, 1214);
    }

    let inside = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(790),
            Value::fixnum(10),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("inside presentation query");
    let expose = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(1000),
            Value::fixnum(10),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("expose query");

    assert!(
        !inside.is_nil(),
        "old content remains authoritative inside its extent"
    );
    assert!(
        expose.is_nil(),
        "new surface area outside the active presentation is expose, not a glyph hit"
    );
}

#[test]
fn test_posn_at_x_y_eval_uses_exact_redisplay_snapshot() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-xy", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abcdef\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(4));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            text_area_left_offset: 8,
            points: vec![crate::window::DisplayPointSnapshot {
                role: crate::window::DisplayPointRole::Glyph,
                buffer_pos: neovm_edit::buffer::LispCharPos1::new(5),
                x: 24,
                y: 18,
                width: 21,
                height: 30,
                row: 1,
                col: 3,
            }],
            rows: vec![crate::window::DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 1,
                y: 18,
                height: 30,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 0,
                end_col: 0,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(5)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(5)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let text_relative = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(30),
            Value::fixnum(20),
            Value::make_window(selected_window.0),
            Value::NIL,
        ],
    )
    .unwrap();
    // Ledger 205: the `(X . Y)` cell is the CLICK, not the resolved glyph's
    // origin. `make_lispy_position` fills it before any position lookup runs --
    // `xret = mx - window_box_left (w, TEXT_AREA)`, `yret = wy -
    // WINDOW_TAB_LINE_HEIGHT (w) - WINDOW_HEADER_LINE_HEIGHT (w)`
    // (src/keyboard.c:5882-5883) -- and `posn-col-row` divides the frame's
    // character cell out of it (lisp/subr.el:2053-2090). This fixture asked
    // about (30, 20) and the glyph it lands on starts at (24, 18); GNU answers
    // the query, so the pin was 24/18 and is now 30/20. The `(COL . ROW)` cell
    // stays `(3 . 1)`: GNU's after-EOL column count adds
    // `(to_x - x1) / WINDOW_FRAME_COLUMN_WIDTH` (src/dispnew.c:6428-6430), and
    // 6 pixels short of a 21-pixel glyph is no extra column.
    // GNU `buffer_posn_from_coords` (`src/dispnew.c:6347-6348`) sets
    // `*dx = to_x - it.current_x` and `*dy = *y - it.current_y`, so clicking
    // `(30, 20)` inside a glyph rooted at `(24, 18)` reports `(6 . 2)`.
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&text_relative),
        "(#<window 1> 5 (30 . 20) 0 nil 5 (3 . 1) nil (6 . 2) (21 . 30))"
    );

    let whole_window = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(38),
            Value::fixnum(20),
            Value::make_window(selected_window.0),
            Value::T,
        ],
    )
    .unwrap();
    // The WHOLE-window form asks about x = 38, which is the same text-area
    // column 30 once the 8-pixel text-area offset is taken off -- GNU takes it
    // off in `Fposn_at_x_y` itself (`window_box_left_offset` is added only when
    // WHOLE is nil, src/keyboard.c:13041-13046) -- so both forms answer the
    // same click.
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&whole_window),
        "(#<window 1> 5 (30 . 20) 0 nil 5 (3 . 1) nil (6 . 2) (21 . 30))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 1, 4)]);
    for (x, whole) in [(30, Value::NIL), (38, Value::T)] {
        let tty = builtin_posn_at_x_y(
            &mut eval,
            &[
                Value::fixnum(x),
                Value::fixnum(20),
                Value::make_window(selected_window.0),
                whole,
            ],
        )
        .expect("TTY accepted click extent");
        assert_eq!(
            neovm_eval::emacs_core::print::print_value(&tty),
            "(#<window 1> 5 (30 . 20) 0 nil 5 (3 . 1) nil (6 . 2) (1 . 0))"
        );
    }
}

/// One terminal-shaped text row of a fixture snapshot: a single position at
/// the row's own start, which is all these tests need to tell "the text area
/// answered" from "nothing answered".
fn fixture_text_row(
    row: i64,
    y: i64,
    pos: i64,
) -> (
    crate::window::DisplayPointSnapshot,
    crate::window::DisplayRowSnapshot,
) {
    (
        crate::window::DisplayPointSnapshot {
            role: crate::window::DisplayPointRole::Glyph,
            buffer_pos: neovm_edit::buffer::LispCharPos1::new(pos),
            x: 0,
            y,
            width: 8,
            height: 16,
            row,
            col: 0,
        },
        crate::window::DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row,
            y,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 0,
            end_col: 0,
            start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(pos)),
            end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(pos)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe: Default::default(),
        },
    )
}

/// A chrome row: no buffer position, and an extent wide enough that a click
/// inside the window lands on one of its glyphs.
fn fixture_chrome_row(row: i64, y: i64, width: i64) -> crate::window::DisplayRowSnapshot {
    crate::window::DisplayRowSnapshot {
        truncated_end_buffer_pos: None,
        row,
        y,
        height: 16,
        extra_line_spacing: 0,
        start_x: 0,
        start_col: 0,
        end_x: width,
        end_col: width / 8,
        start_buffer_pos: None,
        end_buffer_pos: None,
        end_source: Default::default(),
        leading_skip: Default::default(),
        scrolled_start: None,
        fringe: Default::default(),
    }
}

#[test]
fn posn_at_x_y_on_the_mode_line_answers_the_mode_line() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    // Ledger 209, ledger 205's residual 2. GNU's `make_lispy_position` asks
    // `window_from_coordinates (f, mx, my, &part, ...)` FIRST
    // (src/keyboard.c:5793) and branches on ON_MODE_LINE before any buffer
    // position is looked up (src/keyboard.c:5888-5905), where this port went
    // straight to a row lookup and answered nothing.
    //
    // Measured, GNU Emacs 31.0.90, 80x24 pty, `scripts/below-content-audit.el`
    // warm, buffer "abcdef\nghijkl\n" in a window whose body is 21 rows:
    //
    //   two-line|past.x0   (nil (0 . 21) (0 . 21) mode-line)
    //   two-line|past.x5   (nil (5 . 21) (5 . 21) mode-line)
    //
    // `posn-point` is nil because GNU sets `textpos = -1` for this branch
    // (src/keyboard.c:5900), and `posn-actual-col-row`'s ROW is the mode-line
    // row's own index relative to the matrix's first TEXT row, which is the
    // number of text rows (src/dispnew.c:6460).
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-mode-line", 640, 384, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let (point, row) = fixture_text_row(0, 0, 1);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            mode_line_height: 16,
            points: vec![point],
            rows: vec![row, fixture_chrome_row(22, 352, 640)],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let on_mode_line = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(352),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    // The fixture is a terminal frame, whose glyphs have no height of their
    // own (`append_glyph`, src/term.c).
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&on_mode_line),
        "(#<window 1> mode-line (0 . 352) 0 nil nil (0 . 22) nil (0 . 0) (8 . 0))",
        "a mode-line coordinate answers the mode line, not nothing"
    );

    // Five columns in, on the same row: GNU's column is the index of the glyph
    // under X (src/dispnew.c:6465-6470), which grows with the click.
    let five_columns_in = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(40),
            Value::fixnum(352),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&five_columns_in),
        "(#<window 1> mode-line (40 . 352) 0 nil nil (5 . 22) nil (0 . 0) (8 . 0))"
    );

    // The row above it is still the text area, so the classification decides
    // WHERE the mode-line arm fires rather than swallowing the window.
    let above_it = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(0),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&above_it),
        "(#<window 1> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (8 . 16))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 0, 1)]);
    let tty = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(0),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("TTY body beside mode line");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (1 . 0))"
    );
    let chrome = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(40),
            Value::fixnum(352),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("named mode-line contract");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&chrome),
        "(#<window 1> mode-line (40 . 352) 0 nil nil (5 . 22) nil (0 . 0) (8 . 0))"
    );
}

#[test]
fn posn_at_x_y_at_y_zero_of_a_window_with_a_header_line_answers_row_minus_one() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    // Ledger 209. `posn-at-x-y`'s Y is WINDOW-relative and GNU's own doc string
    // says so -- "Note that the text area includes the header-line and the
    // tab-line of the window" (src/keyboard.c:13011-13013) -- so Y = 0 in a
    // window with a header line IS the header line.
    //
    // The ROW it reports is -1, and that is not arbitrary: `mode_line_string`
    // answers `row - MATRIX_FIRST_TEXT_ROW (w->current_matrix)`
    // (src/dispnew.c:6460) and the header-line row sits immediately above the
    // first text row. Measured, GNU Emacs 31.0.90, 80x24 pty, warm:
    //
    //   header-line|r0.x0    (nil (0 . 0)  (0 . -1) header-line)
    //   header-line|r0.x40   (nil (40 . 0) (40 . -1) header-line)
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-posn-header-line", 640, 384, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let (point, row) = fixture_text_row(1, 16, 1);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            header_line_height: 16,
            mode_line_height: 16,
            points: vec![point],
            rows: vec![
                fixture_chrome_row(0, 0, 640),
                row,
                fixture_chrome_row(22, 352, 640),
            ],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let on_header_line = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(0),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&on_header_line),
        "(#<window 1> header-line (0 . 0) 0 nil nil (0 . -1) nil (0 . 0) (8 . 0))"
    );

    // And the row below it is the first line of TEXT, on the same snapshot, so
    // the header-line arm states WHERE it fires rather than swallowing the
    // window. Both of its cells are text-area-relative and both are zero:
    // GNU's `yret = wy - WINDOW_TAB_LINE_HEIGHT (w) -
    // WINDOW_HEADER_LINE_HEIGHT (w)` (src/keyboard.c:5883) turns 16 into 0, and
    // `posn-actual-col-row`'s ROW is `it.vpos` (src/dispnew.c:6433), which
    // counts from the first TEXT row and so is 0 as well. Measured, GNU Emacs
    // 31.0.90, 80x24 pty, warm: `header-line|r1.x0` answers
    // `(1 (0 . 0) (0 . 0) nil)`.
    let first_text_row = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(16),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&first_text_row),
        "(#<window 1> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (8 . 16))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 1, 1)]);
    let tty = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(16),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("TTY first text row below header");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (1 . 0))"
    );
    let header = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(0),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("named header-line contract");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&header),
        "(#<window 1> header-line (0 . 0) 0 nil nil (0 . -1) nil (0 . 0) (8 . 0))"
    );
}

#[test]
fn posn_at_x_y_past_a_window_with_no_mode_line_resolves_the_window_below_it() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    // Ledger 209, ledger 205's residual 3. `Fposn_at_x_y` converts a WINDOW
    // argument into FRAME pixels and hands them to `make_lispy_position`
    // (src/keyboard.c:13036-13052); the window the caller named is an ORIGIN
    // for that conversion, not the answer. `window_from_coordinates` walks the
    // frame's windows -- the minibuffer window included, because it is the root
    // window's `next` sibling and `foreach_window` follows `w->next`
    // (src/window.c:8965-8992) -- and decides.
    //
    // Measured, GNU Emacs 31.0.90, 80x24 pty, warm: a window with
    // `mode-line-format` nil has a 22-row body, and `(posn-at-x-y 0 22 WIN)`
    // answers `(1 (0 . 0) (0 . 0) nil)` -- the MINIBUFFER window's only
    // position, with the minibuffer's own coordinates.
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-posn-no-mode-line", 640, 384, buf_id);
    let (selected_window, minibuffer_window) = {
        let frame = eval.frame_manager().get(frame_id).expect("frame");
        (
            frame.selected_window,
            frame
                .minibuffer_leaf
                .as_ref()
                .expect("a frame has a minibuffer window")
                .id(),
        )
    };
    {
        let (body_point, body_row) = fixture_text_row(0, 0, 1);
        let (mini_point, mini_row) = fixture_text_row(0, 0, 1);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![
            crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id: selected_window,
                points: vec![body_point],
                rows: vec![body_row],
                ..crate::window::WindowDisplaySnapshot::default()
            },
            crate::window::WindowDisplaySnapshot {
                point_rows: None,
                window_id: minibuffer_window,
                points: vec![mini_point],
                rows: vec![mini_row],
                ..crate::window::WindowDisplaySnapshot::default()
            },
        ]);
    }

    // The root window is 368 pixels tall (23 rows of 16) with no mode line, so
    // a Y of 368 is one row past its own body and belongs to the minibuffer.
    let past_the_body = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(368),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&past_the_body),
        "(#<window 2> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (8 . 16))",
        "the window the caller named is the origin of the conversion, not the answer"
    );

    // The falsifiable half: inside the named window's own body the answer is
    // still that window's, so the re-resolution states WHERE it fires.
    let inside_the_body = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(352),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    // GNU `buffer_posn_from_coords` (`src/dispnew.c:6347-6348`) reports
    // `*dy = *y - it.current_y`, so clicking `y = 352` below row 0 (`y = 0`)
    // reports `(0 . 352)`.
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&inside_the_body),
        "(#<window 1> 1 (0 . 352) 0 nil 1 (0 . 0) nil (0 . 352) (8 . 16))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(
        &mut eval,
        frame_id,
        &[(selected_window, 0, 1), (minibuffer_window, 0, 1)],
    );
    let tty = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(368),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("TTY re-resolved minibuffer extent");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 2> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (1 . 0))"
    );
    let inside = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(352),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("TTY origin window extent");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&inside),
        "(#<window 1> 1 (0 . 352) 0 nil 1 (0 . 0) nil (0 . 352) (1 . 0))"
    );
}

#[test]
fn posn_at_x_y_outside_every_window_answers_the_frame() {
    // Ledger 209. When no window of the frame owns the coordinate,
    // `window_from_coordinates` returns nil and `make_lispy_position` falls
    // into its frame branch (src/keyboard.c:6059-6075): the posn names the
    // FRAME, carries the click, and stops -- a four-element list, which is why
    // `posn-actual-col-row` (`(nth 6 ...)`, lisp/subr.el:2103-2116) is nil
    // while `posn-col-row`, derived from `posn-x-y`, still answers.
    //
    // Measured, GNU Emacs 31.0.90, 80x24 pty, warm, one row below the
    // minibuffer window: `minibuffer|past.x0` answers
    // `(nil (0 . 24) nil nil)` for (posn-point, posn-col-row,
    // posn-actual-col-row, posn-area).
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-off-frame", 640, 384, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let (point, row) = fixture_text_row(0, 0, 1);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            points: vec![point],
            rows: vec![row],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let below_the_frame = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(400),
            Value::make_window(selected_window.0),
        ],
    )
    .expect("posn-at-x-y");
    let elements =
        neovm_value::value::list_to_vec(&below_the_frame).expect("a posn is a proper list");
    assert_eq!(
        elements.len(),
        4,
        "the frame branch stops after the timestamp: {}",
        neovm_eval::emacs_core::print::print_value(&below_the_frame)
    );
    assert!(
        elements[0].as_frame_id().is_some(),
        "the posn names the frame: {}",
        neovm_eval::emacs_core::print::print_value(&below_the_frame)
    );
    assert!(elements[1].is_nil(), "no area, and no buffer position");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&elements[2]),
        "(0 . 400)",
        "the click reaches the posn in frame pixels"
    );
}

#[test]
fn posn_at_x_y_on_child_frame_internal_border_reports_frame_and_drag_part() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let parent_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-border-parent", 600, 400, buf_id);
    let child_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-border-child", 240, 108, buf_id);
    let child_win = eval
        .frame_manager()
        .get(child_id)
        .expect("child")
        .selected_window;
    {
        let parent = eval.frame_manager_mut().get_mut(parent_id).unwrap();
        parent.set_window_system(Some(Value::symbol("neo")));
    }
    {
        let child = eval.frame_manager_mut().get_mut(child_id).unwrap();
        child.set_window_system(Some(Value::symbol("neo")));
        child.char_width = 8.0;
        child.char_height = 17.0;
        child.parent_frame = Value::make_frame(parent_id.0);
        child.set_known_parameter(
            crate::window::FrameParam::InternalBorderWidth,
            Value::fixnum(4),
        );
        child.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(4));
        child.set_parameter(Value::symbol("drag-internal-border"), Value::NIL);
        child.sync_window_area_bounds();
        child
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id: child_win,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(4.0, 4.0, 232.0, 100.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            4.0, 4.0, 232.0, 100.0,
                        ),
                        ..crate::window::PresentedWindowRegions::default()
                    },
                    ..crate::window::WindowDisplaySnapshot::default()
                }],
            )
            .expect("child presentation");
    }

    let p_nodrag = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(120),
            Value::fixnum(0),
            Value::make_frame(child_id.0),
        ],
    )
    .expect("posn-at-x-y nodrag");
    let elems = neovm_value::value::list_to_vec(&p_nodrag).expect("list");
    assert_eq!(elems.len(), 4);
    assert_eq!(elems[0], Value::make_frame(child_id.0));
    assert!(elems[1].is_nil());
    assert_eq!(elems[2], Value::cons(Value::fixnum(120), Value::fixnum(0)));

    eval.frame_manager_mut()
        .get_mut(child_id)
        .unwrap()
        .set_parameter(Value::symbol("drag-internal-border"), Value::T);

    for (x, y, expected) in [
        (0, 0, "top-left-corner"),
        (120, 0, "top-edge"),
        (120, 3, "top-edge"),
        (239, 0, "top-right-corner"),
        (0, 54, "left-edge"),
        (239, 54, "right-edge"),
        (0, 107, "bottom-left-corner"),
        (120, 107, "bottom-edge"),
        (239, 107, "bottom-right-corner"),
    ] {
        let p = builtin_posn_at_x_y(
            &mut eval,
            &[
                Value::fixnum(x),
                Value::fixnum(y),
                Value::make_frame(child_id.0),
            ],
        )
        .expect("posn-at-x-y drag");
        let elems = neovm_value::value::list_to_vec(&p).expect("list");
        assert_eq!(elems.len(), 4);
        assert_eq!(elems[0], Value::make_frame(child_id.0));
        assert_eq!(
            elems[1].as_bare_symbol_name(),
            Some(expected),
            "({x}, {y}) expected {expected}"
        );
        assert_eq!(elems[2], Value::cons(Value::fixnum(x), Value::fixnum(y)));
    }
}

#[test]
fn pos_visible_reports_window_relative_y_and_posn_at_point_matches_posn_at_x_y_below_chrome() {
    // GNU `pos_visible_p` (`src/xdisp.c:1815-1816, 2063-2065`) reports Y
    // relative to the window's top edge (including tab-line and header-line),
    // while `Fposn_at_point` (`src/keyboard.c:13059-13102`) passes that Y
    // directly into `Fposn_at_x_y`, which subtracts chrome height in
    // `make_lispy_position` (`src/keyboard.c:5883`).
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-posn-chrome-chain", 640, 384, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("first\nsecond\n");
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 640.0, 384.0),
                        tab_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 640.0, 17.0,
                        )),
                        header_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 17.0, 640.0, 17.0,
                        )),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 34.0, 640.0, 333.0,
                        ),
                        mode_line: Some(neomacs_display_protocol::types::Rect::new(
                            0.0, 367.0, 640.0, 17.0,
                        )),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    tab_line_height: 17,
                    header_line_height: 17,
                    mode_line_height: 17,
                    points: vec![
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(1),
                            x: 0,
                            y: 34,
                            width: 8,
                            height: 17,
                            row: 2,
                            col: 0,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(7),
                            x: 0,
                            y: 51,
                            width: 8,
                            height: 17,
                            row: 3,
                            col: 0,
                        },
                    ],
                    body_rows: vec![
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 2,
                            body_row: 0,
                            body_y: 0,
                        },
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 3,
                            body_row: 1,
                            body_y: 17,
                        },
                    ],
                    rows: vec![
                        crate::window::DisplayRowSnapshot {
                            row: 2,
                            y: 34,
                            height: 17,
                            start_buffer_pos: Some(LispCharPos1::new(1)),
                            end_buffer_pos: Some(LispCharPos1::new(6)),
                            ..Default::default()
                        },
                        crate::window::DisplayRowSnapshot {
                            row: 3,
                            y: 51,
                            height: 17,
                            start_buffer_pos: Some(LispCharPos1::new(7)),
                            end_buffer_pos: Some(LispCharPos1::new(13)),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
    }

    let pv = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[Value::fixnum(7), Value::make_window(window_id.0), Value::T],
    )
    .expect("pos-visible-in-window-p");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&pv),
        "(0 51)",
        "pos-visible-in-window-p reports window-relative Y including tab + header lines"
    );

    let pap = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(7), Value::make_window(window_id.0)],
    )
    .expect("posn-at-point");
    let pxy = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(51),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("posn-at-x-y");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&pap),
        neovm_eval::emacs_core::print::print_value(&pxy),
        "posn-at-point must equal posn-at-x-y at pos-visible-in-window-p's coordinates"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&pap),
        format!(
            "(#<window {}> 7 (0 . 17) 0 nil 7 (0 . 1) nil (0 . 0) (8 . 17))",
            window_id.0
        )
    );

    let on_header = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(0),
            Value::fixnum(17),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("header-line posn-at-x-y");
    let header_elems =
        neovm_value::value::list_to_vec(&on_header).expect("header-line posn is a list");
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&header_elems[1]),
        "header-line",
        "GUI presented posn-at-x-y must classify header-line clicks like GNU"
    );
}

#[test]
fn posn_at_point_on_display_vector_rewalk_hits_previous_glyph_and_keeps_rewalk_x() {
    // GNU `Fposn_at_point` (`src/keyboard.c:13059-13102`) builds the posn by
    // calling `Fposn_at_x_y` with `pos_visible_p`'s gutter-less re-walk X.
    // On `"first\n{\r\nlast\n"` with `display-line-numbers` on (32px gutter),
    // `pos-visible-in-window-p` reports `(8 17)` for `\r` (pos 8). Hit-testing
    // `x=8` lands on `"{"` (pos 7, x=32, width=8) while reporting `(8 . 17)`.
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-rewalk", 640, 384, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("first\n{\r\nlast\n");
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .set_buffer_local("display-line-numbers", Value::T);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 8.0;
        frame.char_height = 17.0;
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 640.0, 384.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 640.0, 367.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    points: vec![
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(7),
                            x: 32,
                            y: 17,
                            width: 8,
                            height: 17,
                            row: 1,
                            col: 0,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(8),
                            x: 40,
                            y: 17,
                            width: 16,
                            height: 17,
                            row: 1,
                            col: 1,
                        },
                    ],
                    body_rows: vec![crate::window::PresentedBodyRowSnapshot {
                        output_row: 1,
                        body_row: 1,
                        body_y: 17,
                    }],
                    rows: vec![crate::window::DisplayRowSnapshot {
                        row: 1,
                        y: 17,
                        height: 17,
                        start_x: 32,
                        start_col: 0,
                        end_x: 56,
                        end_col: 3,
                        start_buffer_pos: Some(LispCharPos1::new(7)),
                        end_buffer_pos: Some(LispCharPos1::new(9)),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
    }

    let pap = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(8), Value::make_window(window_id.0)],
    )
    .expect("posn-at-point");
    let pxy = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(8),
            Value::fixnum(17),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("posn-at-x-y");
    let pap_str = neovm_eval::emacs_core::print::print_value(&pap);
    let pxy_str = neovm_eval::emacs_core::print::print_value(&pxy);
    assert_eq!(pap_str, pxy_str);
    let elems = neovm_value::value::list_to_vec(&pap).expect("posn list");
    assert_eq!(
        elems[1].as_int(),
        Some(7),
        "hit-test lands on '{{' at pos 7"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&elems[2]),
        "(8 . 17)",
        "posn-x-y preserves the re-walk coordinate verbatim"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&elems[8]),
        "(-24 . 0)",
        "dx = 8 - 32 = -24 matches GNU 31.1 buffer_posn_from_coords on gui-cr-lnum"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&elems[9]),
        "(8 . 17)",
        "object width/height comes from the hit glyph '{{' (width 8), not ^M (width 16)"
    );
}

#[test]
fn gui_posn_at_x_y_preserves_click_xy_after_eol_col_wide_glyph_col_and_below_eob() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-gui-click-semantics", 640, 384, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("\ta\n");
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 8.0;
        frame.char_height = 17.0;
        frame.set_window_system(Some(Value::symbol("neo")));
        frame
            .prepare_and_activate_display_presentation_for_test(
                crate::window::geometry::PresentationId::new(1),
                vec![crate::window::WindowDisplaySnapshot {
                    point_rows: None,
                    window_id,
                    regions: crate::window::PresentedWindowRegions {
                        outer: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 640.0, 384.0),
                        text_body: neomacs_display_protocol::types::Rect::new(
                            0.0, 0.0, 640.0, 367.0,
                        ),
                        ..Default::default()
                    },
                    regions_materialized: true,
                    points: vec![
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(1),
                            x: 0,
                            y: 0,
                            width: 64,
                            height: 17,
                            row: 0,
                            col: 0,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::Glyph,
                            buffer_pos: LispCharPos1::new(2),
                            x: 64,
                            y: 0,
                            width: 8,
                            height: 17,
                            row: 0,
                            col: 8,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::InsertionBoundary,
                            buffer_pos: LispCharPos1::new(3),
                            x: 72,
                            y: 0,
                            width: 8,
                            height: 17,
                            row: 0,
                            col: 9,
                        },
                        crate::window::DisplayPointSnapshot {
                            role: crate::window::DisplayPointRole::InsertionBoundary,
                            buffer_pos: LispCharPos1::new(4),
                            x: 0,
                            y: 17,
                            width: 8,
                            height: 17,
                            row: 1,
                            col: 0,
                        },
                    ],
                    body_rows: vec![
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 0,
                            body_row: 0,
                            body_y: 0,
                        },
                        crate::window::PresentedBodyRowSnapshot {
                            output_row: 1,
                            body_row: 1,
                            body_y: 17,
                        },
                    ],
                    rows: vec![
                        crate::window::DisplayRowSnapshot {
                            row: 0,
                            y: 0,
                            height: 17,
                            start_buffer_pos: Some(LispCharPos1::new(1)),
                            end_buffer_pos: Some(LispCharPos1::new(3)),
                            ..Default::default()
                        },
                        crate::window::DisplayRowSnapshot {
                            row: 1,
                            y: 17,
                            height: 17,
                            start_buffer_pos: Some(LispCharPos1::new(4)),
                            end_buffer_pos: Some(LispCharPos1::new(4)),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
            )
            .expect("presented geometry");
    }

    // Inside wide TAB glyph (x=32 in 0..64): preserves click (32 . 4), col stays 0.
    let in_tab = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(32),
            Value::fixnum(4),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("click inside TAB");
    let tab_elems = neovm_value::value::list_to_vec(&in_tab).expect("tab posn");
    assert_eq!(tab_elems[1].as_int(), Some(1));
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tab_elems[2]),
        "(32 . 4)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tab_elems[6]),
        "(0 . 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tab_elems[8]),
        "(32 . 4)"
    );

    // Past EOL newline (x=128 past newline at x=72, col=9 -> +7 cols = 16).
    let after_eol = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(128),
            Value::fixnum(0),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("click after EOL");
    let eol_elems = neovm_value::value::list_to_vec(&after_eol).expect("eol posn");
    assert_eq!(eol_elems[1].as_int(), Some(3));
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eol_elems[2]),
        "(128 . 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eol_elems[6]),
        "(16 . 0)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eol_elems[8]),
        "(56 . 0)"
    );

    // Below last text row (y=120): resolves to EOB (pos 4), col=2, row=1.
    let below_eob = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(16),
            Value::fixnum(120),
            Value::make_window(window_id.0),
            Value::NIL,
        ],
    )
    .expect("click below EOB");
    let eob_elems = neovm_value::value::list_to_vec(&below_eob).expect("eob posn");
    assert_eq!(eob_elems[1].as_int(), Some(4));
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eob_elems[2]),
        "(16 . 120)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eob_elems[6]),
        "(2 . 1)"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&eob_elems[8]),
        "(16 . 103)"
    );
}

#[test]
fn posn_at_point_accepts_t_and_returns_nil_on_initial_frame() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-t", 640, 384, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert("first\nsecond\n");
    {
        let (p0, r0) = fixture_text_row(0, 0, 1);
        let (p1, r1) = fixture_text_row(1, 16, 7);
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id,
            points: vec![p0, p1],
            rows: vec![r0, r1],
            ..Default::default()
        }]);
    }

    let last = builtin_posn_at_point(&mut eval, &[Value::T, Value::make_window(window_id.0)])
        .expect("(posn-at-point t) must not signal wrong-type-argument");
    let elems = neovm_value::value::list_to_vec(&last).expect("posn list");
    assert_eq!(elems[1].as_int(), Some(7));

    // Initial frame returns nil (GNU `FRAME_INITIAL_P`), while still validating
    // invalid POS arguments.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .initial = true;
    let init = builtin_posn_at_point(&mut eval, &[Value::T, Value::make_window(window_id.0)])
        .expect("initial frame posn-at-point");
    assert!(init.is_nil());
    assert!(
        builtin_posn_at_point(
            &mut eval,
            &[Value::symbol("foo"), Value::make_window(window_id.0)]
        )
        .is_err()
    );
}

#[test]
fn posn_at_x_y_falls_back_to_window_bounds_when_regions_are_zero_sized() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let scratch = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("scratch buffer");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F1", 960, 640, scratch);
    let w1 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .window_list()[0];
    let other_buffer = eval.edit.buffers.create_buffer("zero-region-target");
    let w2 = eval
        .frame_manager_mut()
        .split_window(
            frame_id,
            w1,
            crate::window::SplitDirection::Horizontal,
            other_buffer,
            None,
            crate::window::SplitPlacement::AfterTarget,
        )
        .expect("split window");
    let _ = eval
        .edit
        .buffers
        .replace_buffer_contents(other_buffer, &"x".repeat(96));
    let bounds = *eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .find_window(w2)
        .expect("w2")
        .bounds();
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("mutable frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            window_id: w2,
            regions: Default::default(),
            regions_materialized: true,
            text_area_left_offset: 5,
            points: vec![crate::window::DisplayPointSnapshot {
                role: crate::window::DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(77),
                x: 20,
                y: 0,
                width: 8,
                height: 16,
                row: 0,
                col: 2,
            }],
            rows: vec![crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 16,
                start_buffer_pos: Some(LispCharPos1::new(77)),
                end_buffer_pos: Some(LispCharPos1::new(77)),
                ..Default::default()
            }],
            ..Default::default()
        }]);

    let frame_click_x = (bounds.x + 25.0).round() as i64;
    let frame_click_y = (bounds.y + 10.0).round() as i64;
    let hit = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .coordinate_hit_with(frame_click_x, frame_click_y, None)
        .expect("click inside split window w2 must hit w2, not frame");
    assert_eq!(hit.window, w2);

    let posn = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(frame_click_x),
            Value::fixnum(frame_click_y),
            Value::make_frame(frame_id.0),
        ],
    )
    .expect("frame-relative posn-at-x-y");
    let slots = list_to_vec(&posn).expect("posn list");
    assert_eq!(slots[0], Value::make_window(w2.0));
    assert_eq!(slots[1], Value::fixnum(77));
    assert_eq!(slots[2], Value::cons(Value::fixnum(20), Value::fixnum(10)));
}

#[test]
fn hscrolled_line_numbered_row_posn_hit_test_matches_gnu_line_number_pending() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let scratch = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("scratch buffer");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("F-r5", 640, 200, scratch);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    let _ = eval
        .edit
        .buffers
        .replace_buffer_contents(scratch, "0123456789abcdefghij\n");

    // Single-glyph first visible char ('5', pos 6) on an hscrolled numbered row:
    // OverlaidMarker at x=0 (pos 6, w=8), '5' at x=32 (pos 6, w=8), '6' at x=40 (pos 7, w=8), '7' at x=48 (pos 8, w=8).
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            window_id,
            regions: Default::default(),
            regions_materialized: false,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::OverlaidMarker,
                    buffer_pos: LispCharPos1::new(6),
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(6),
                    x: 32,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(7),
                    x: 40,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 1,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(8),
                    x: 48,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 2,
                },
            ],
            rows: vec![crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(1)),
                end_buffer_pos: Some(LispCharPos1::new(21)),
                ..Default::default()
            }],
            ..Default::default()
        }]);

    let query = |eval: &mut Context, x: i64| {
        let posn = builtin_posn_at_x_y(
            eval,
            &[
                Value::fixnum(x),
                Value::fixnum(0),
                Value::make_window(window_id.0),
            ],
        )
        .expect("posn-at-x-y");
        let slots = list_to_vec(&posn).expect("posn list");
        let pt = slots[1].as_fixnum().expect("posn point");
        let dx = slots[8].cons_car().as_fixnum().expect("posn dx");
        (pt, dx)
    };
    assert_eq!(query(&mut eval, 0), (6, 0));
    assert_eq!(query(&mut eval, 4), (6, 4));
    assert_eq!(query(&mut eval, 7), (6, 7));
    assert_eq!(query(&mut eval, 8), (7, -32));
    assert_eq!(query(&mut eval, 24), (7, -16));
    assert_eq!(query(&mut eval, 32), (7, -8));
    assert_eq!(query(&mut eval, 40), (7, 0));
    assert_eq!(query(&mut eval, 48), (8, 0));

    // Multi-glyph first visible char (^M, pos 11, width 16) + 'Z' (pos 12, x=48):
    // [0, 8) hits pos 11 at x=0, [8, 48) hits pos 11 shifted to x=40, 48 hits pos 12.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            window_id,
            regions: Default::default(),
            regions_materialized: false,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::OverlaidMarker,
                    buffer_pos: LispCharPos1::new(11),
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(11),
                    x: 32,
                    y: 0,
                    width: 16,
                    height: 17,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(12),
                    x: 48,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 2,
                },
            ],
            rows: vec![crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(1)),
                end_buffer_pos: Some(LispCharPos1::new(13)),
                ..Default::default()
            }],
            ..Default::default()
        }]);
    assert_eq!(query(&mut eval, 0), (11, 0));
    assert_eq!(query(&mut eval, 4), (11, 4));
    assert_eq!(query(&mut eval, 8), (11, -32));
    assert_eq!(query(&mut eval, 32), (11, -8));
    assert_eq!(query(&mut eval, 40), (11, 0));
    assert_eq!(query(&mut eval, 48), (12, 0));

    // Row terminating right after hscroll (e.g. "01234\n" at hscroll=5):
    // no following glyph, so newline ends before line_number_pending fires.
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            window_id,
            regions: Default::default(),
            regions_materialized: false,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::OverlaidMarker,
                    buffer_pos: LispCharPos1::new(6),
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(6),
                    x: 32,
                    y: 0,
                    width: 8,
                    height: 17,
                    row: 0,
                    col: 0,
                },
            ],
            rows: vec![crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(1)),
                end_buffer_pos: Some(LispCharPos1::new(6)),
                ..Default::default()
            }],
            ..Default::default()
        }]);
    assert_eq!(query(&mut eval, 0), (6, 0));
    assert_eq!(query(&mut eval, 8), (6, 8));
    assert_eq!(query(&mut eval, 32), (6, 32));
}

#[test]
fn pos_visible_and_posn_at_point_t_match_gnu_eob_and_trailing_newline_rules() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval.edit.buffers.current_buffer().expect("buffer").id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-t-r6", 640, 384, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    // 1. Non-newline-terminated buffer ("first\nsecond\nthird"): EOB (pos 19) is
    //    on row 2 at x=40, so (pos-visible-in-window-p t nil t) returns (40 34)
    //    and (posn-at-point t) hits pos 19 (not row 2 start pos 14).
    let _ = eval
        .edit
        .buffers
        .replace_buffer_contents(buf_id, "first\nsecond\nthird");
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            window_id,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: LispCharPos1::new(14),
                    x: 0,
                    y: 34,
                    width: 8,
                    height: 17,
                    row: 2,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::InsertionBoundary,
                    buffer_pos: LispCharPos1::new(19),
                    x: 40,
                    y: 34,
                    width: 8,
                    height: 17,
                    row: 2,
                    col: 5,
                },
            ],
            rows: vec![
                crate::window::DisplayRowSnapshot {
                    row: 0,
                    y: 0,
                    height: 17,
                    start_buffer_pos: Some(LispCharPos1::new(1)),
                    end_buffer_pos: Some(LispCharPos1::new(6)),
                    ..Default::default()
                },
                crate::window::DisplayRowSnapshot {
                    row: 1,
                    y: 17,
                    height: 17,
                    start_buffer_pos: Some(LispCharPos1::new(7)),
                    end_buffer_pos: Some(LispCharPos1::new(13)),
                    ..Default::default()
                },
                crate::window::DisplayRowSnapshot {
                    row: 2,
                    y: 34,
                    height: 17,
                    start_buffer_pos: Some(LispCharPos1::new(14)),
                    end_buffer_pos: Some(LispCharPos1::new(19)),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }]);
    let pv_no_nl = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[Value::T, Value::make_window(window_id.0), Value::T],
    )
    .expect("pv(t) no-nl");
    assert_eq!(
        list_to_vec(&pv_no_nl).expect("pv list"),
        vec![Value::fixnum(40), Value::fixnum(34)]
    );
    let pap_no_nl = builtin_posn_at_point(&mut eval, &[Value::T, Value::make_window(window_id.0)])
        .expect("posn-at-point(t) no-nl");
    let slots = list_to_vec(&pap_no_nl).expect("posn list");
    assert_eq!(slots[1], Value::fixnum(19));
    assert_eq!(slots[2], Value::cons(Value::fixnum(40), Value::fixnum(34)));

    // 2. Trailing-newline buffer ("first\nsecond\nthird\n") with empty EOB row at y=51:
    //    - On TTY (window_system = None): ascent=0 -> (0 51).
    //    - On GUI with trailing_newline_ascent = Some(13): y = 51 - 13 = 38.
    let _ = eval
        .edit
        .buffers
        .replace_buffer_contents(buf_id, "first\nsecond\nthird\n");
    let trailing_snapshot = crate::window::WindowDisplaySnapshot {
        window_id,
        trailing_newline_ascent: Some(13),
        points: vec![
            crate::window::DisplayPointSnapshot {
                role: crate::window::DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(14),
                x: 0,
                y: 34,
                width: 8,
                height: 17,
                row: 2,
                col: 0,
            },
            crate::window::DisplayPointSnapshot {
                role: crate::window::DisplayPointRole::InsertionBoundary,
                buffer_pos: LispCharPos1::new(20),
                x: 0,
                y: 51,
                width: 8,
                height: 17,
                row: 3,
                col: 0,
            },
        ],
        rows: vec![
            crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(1)),
                end_buffer_pos: Some(LispCharPos1::new(6)),
                ..Default::default()
            },
            crate::window::DisplayRowSnapshot {
                row: 1,
                y: 17,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(7)),
                end_buffer_pos: Some(LispCharPos1::new(13)),
                ..Default::default()
            },
            crate::window::DisplayRowSnapshot {
                row: 2,
                y: 34,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(14)),
                end_buffer_pos: Some(LispCharPos1::new(19)),
                ..Default::default()
            },
            crate::window::DisplayRowSnapshot {
                row: 3,
                y: 51,
                height: 17,
                start_buffer_pos: Some(LispCharPos1::new(20)),
                end_buffer_pos: Some(LispCharPos1::new(20)),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .commit_redisplay_cache_for_test(vec![trailing_snapshot.clone()]);
    let pv_tty = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[Value::T, Value::make_window(window_id.0), Value::T],
    )
    .expect("pv(t) tty trailing-nl");
    assert_eq!(
        list_to_vec(&pv_tty).expect("pv list"),
        vec![Value::fixnum(0), Value::fixnum(51)]
    );

    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(Some(Value::symbol("x")));
    let pv_gui = builtin_pos_visible_in_window_p_ctx(
        &mut eval,
        &[Value::T, Value::make_window(window_id.0), Value::T],
    )
    .expect("pv(t) gui trailing-nl");
    assert_eq!(
        list_to_vec(&pv_gui).expect("pv list"),
        vec![Value::fixnum(0), Value::fixnum(38)]
    );
}

#[test]
fn test_posn_at_x_y_batch_uses_selected_window_without_snapshot() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("scratch buffer");
    eval.frame_manager_mut()
        .create_frame("xdisp-batch-posn", 80, 25, scratch);
    let temp = eval.edit.buffers.create_buffer(" *temp*");
    eval.set_current_buffer_unrecorded(temp)
        .expect("switch to temp buffer");
    {
        let buffer = eval.edit.buffers.current_buffer_mut().expect("temp buffer");
        buffer.insert("hello world\nsecond line");
    }

    let at_point = builtin_posn_at_point(&mut eval, &[Value::fixnum(3)]).unwrap();
    let at_xy = builtin_posn_at_x_y(&mut eval, &[Value::fixnum(0), Value::fixnum(0)]).unwrap();

    assert!(at_point.is_nil());
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&at_xy),
        "(#<window 1> 1 (0 . 0) 0 nil 1 (0 . 0) nil (0 . 0) (0 . 0))"
    );
}

#[test]
fn test_posn_at_x_y_batch_wraps_long_visual_lines_like_gnu_tty() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let scratch = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("scratch buffer");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-batch-wrap-posn", 80 * 8, 25 * 16, scratch);
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("scratch buffer");
        buffer.insert(&"x".repeat(500));
    }
    let (char_width, char_height) = {
        let frame = eval.frame_manager().get(frame_id).expect("frame");
        (frame.char_width as i64, frame.char_height as i64)
    };

    let at_xy = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(3 * char_width),
            Value::fixnum(2 * char_height),
        ],
    )
    .unwrap();

    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&at_xy),
        format!(
            "(#<window 1> 162 ({} . {}) 0 nil 162 (3 . 2) nil (0 . 0) (0 . 0))",
            3 * char_width,
            2 * char_height
        )
    );
}

#[test]
fn test_posn_at_point_eval_returns_nil_outside_visible_snapshot_span() {
    // This test's original bare snapshot intentionally models the legacy
    // physical-dimension contract. The paired ON assertions below supply
    // explicit current-matrix facts (or preserve cold Undrawn provenance).
    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-offscreen", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abcdefghijklmnopqrstuvwxyz\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            text_area_left_offset: 8,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(10),
                    x: 24,
                    y: 18,
                    width: 8,
                    height: 16,
                    row: 0,
                    col: 2,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(14),
                    x: 56,
                    y: 18,
                    width: 8,
                    height: 16,
                    row: 0,
                    col: 6,
                },
            ],
            rows: vec![crate::window::DisplayRowSnapshot {
                truncated_end_buffer_pos: None,
                row: 0,
                y: 18,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 0,
                end_col: 0,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(10)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(14)),
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let before = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(5), Value::make_window(selected_window.0)],
    )
    .unwrap();
    let after = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(20), Value::make_window(selected_window.0)],
    )
    .unwrap();
    let hidden_gap = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(12), Value::make_window(selected_window.0)],
    )
    .unwrap();

    assert!(
        before.is_nil(),
        "expected offscreen position before span to be nil, got {before:?}"
    );
    assert!(
        after.is_nil(),
        "expected offscreen position after span to be nil, got {after:?}"
    );
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&hidden_gap),
        "(#<window 1> 14 (56 . 18) 0 nil 14 (6 . 0) nil (0 . 0) (8 . 16))"
    );

    let _tty_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::On);
    install_accepted_tty_fixture_rows(&mut eval, frame_id, &[(selected_window, 0, 7)]);
    let before = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(5), Value::make_window(selected_window.0)],
    )
    .expect("TTY before span");
    let after = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(20), Value::make_window(selected_window.0)],
    )
    .expect("TTY after span");
    let tty = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(12), Value::make_window(selected_window.0)],
    )
    .expect("TTY hidden-gap lookup");
    assert!(before.is_nil());
    assert!(after.is_nil());
    assert_eq!(
        neovm_eval::emacs_core::print::print_value(&tty),
        "(#<window 1> 14 (56 . 18) 0 nil 14 (6 . 0) nil (0 . 0) (1 . 0))"
    );
}

#[test]
fn test_posn_at_point_eval_returns_nil_for_positions_missing_entire_visible_row() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-missing-row", 160, 96, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abcdef\n");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            text_area_left_offset: 8,
            points: vec![
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(1),
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 16,
                    row: 0,
                    col: 0,
                },
                crate::window::DisplayPointSnapshot {
                    role: crate::window::DisplayPointRole::Glyph,
                    buffer_pos: neovm_edit::buffer::LispCharPos1::new(4),
                    x: 0,
                    y: 18,
                    width: 8,
                    height: 16,
                    row: 1,
                    col: 0,
                },
            ],
            rows: vec![
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 0,
                    y: 0,
                    height: 16,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 0,
                    end_col: 0,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(1)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
                crate::window::DisplayRowSnapshot {
                    truncated_end_buffer_pos: None,
                    row: 1,
                    y: 18,
                    height: 16,
                    extra_line_spacing: 0,
                    start_x: 0,
                    start_col: 0,
                    end_x: 0,
                    end_col: 0,
                    start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(4)),
                    end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::new(4)),
                    end_source: Default::default(),
                    leading_skip: Default::default(),
                    scrolled_start: None,
                    fringe: Default::default(),
                },
            ],
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    let missing = builtin_posn_at_point(
        &mut eval,
        &[Value::fixnum(2), Value::make_window(selected_window.0)],
    )
    .unwrap();
    assert!(
        missing.is_nil(),
        "expected missing position between visible rows to be nil, got {missing:?}"
    );
}

#[test]
fn redisplay_point_relative_motion_reports_failure_without_inventing_a_start() {
    let mut eval = interactive_context();

    assert_eq!(
        eval.redisplay_start_before_point_by_display_rows(
            neovm_edit::buffer::BufferId(u64::MAX),
            crate::window::WindowId(u64::MAX),
            CharPos0::new(42),
            10,
        ),
        None,
        "a failed display-row motion must let redisplay preserve its semantic viewport"
    );
}

/// A goal column past everything a row draws lands on the row's END boundary,
/// not on its last glyph.
///
/// `end-of-visual-line` is `(vertical-motion (cons (window-width) 0))`
/// (lisp/simple.el:8558), and GNU reaches the goal column with
/// `move_it_in_display_line (&it, ZV, first_x + to_x, MOVE_TO_X)`
/// (src/indent.c:2540). `move_it_in_display_line_to` stops either at the first
/// glyph that reaches the goal x or, when the goal is past the whole row, where
/// the DISPLAY LINE ends: at the newline it refuses to consume. So on a
/// newline-terminated row the answer is the newline's own position, one column
/// past the last glyph -- verified under GNU on a 24-column `visual-line-mode`
/// window, where every screen line answers `next-screen-line-start - 1`.
///
/// The fixture mirrors what the layout engine really publishes for such a row:
/// `end_buffer_pos` is the terminating NEWLINE (see
/// `overlay_string_newline_leaves_row_bounds_on_the_anchor_boundary` in
/// neomacs-layout-engine, where "hello world\nsecond\n" yields bounds
/// `(1, 12)` and `(13, 19)`), while `points` carry only drawn glyphs -- the
/// newline draws none.

#[test]
fn test_move_point_visually() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("bidi-paragraph-direction", Value::symbol("left-to-right"));
    {
        let buf = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buf.insert("abc");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }

    assert_eq!(
        builtin_move_point_visually(&mut eval, &[Value::fixnum(1)]).unwrap(),
        Value::fixnum(2)
    );
    assert_eq!(
        builtin_move_point_visually(&mut eval, &[Value::fixnum(2)]).unwrap(),
        Value::fixnum(3)
    );
    assert_eq!(
        builtin_move_point_visually(&mut eval, &[Value::fixnum(1)]).unwrap(),
        Value::fixnum(4)
    );
    let err = builtin_move_point_visually(&mut eval, &[Value::fixnum(1)]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "end-of-buffer"),
        other => panic!("expected end-of-buffer, got {:?}", other),
    }

    // 0 and negative values move visually left (GNU `dir = direction > 0 ? 1 : -1`).
    assert_eq!(
        builtin_move_point_visually(&mut eval, &[Value::fixnum(0)]).unwrap(),
        Value::fixnum(3)
    );
    assert_eq!(
        builtin_move_point_visually(&mut eval, &[Value::fixnum(-1)]).unwrap(),
        Value::fixnum(2)
    );

    let err = builtin_move_point_visually(&mut eval, &[Value::symbol("left")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_move_point_visually_follows_rendered_bidi_visual_order() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    eval.set_variable("bidi-paragraph-direction", Value::symbol("left-to-right"));
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-move-visual-bidi", 160, 80, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        // Buffer logical order: 1='a', 2=' ', 3='א', 4='ב', 5='ג', 6='ד', 7=' ', 8='z'
        buf.insert("a אבגד z");
        buf.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(0));
    }
    // Visual order on row 0 in an LTR paragraph: a(1) ' '(2) ד(6) ג(5) ב(4) א(3) ' '(7) z(8) EOB(9)
    let visual_positions = [1usize, 2, 6, 5, 4, 3, 7, 8, 9];
    let mut points: Vec<crate::window::DisplayPointSnapshot> = visual_positions
        .iter()
        .enumerate()
        .map(|(col, &pos)| crate::window::DisplayPointSnapshot {
            buffer_pos: neovm_edit::buffer::LispCharPos1::from_one_based_usize(pos),
            role: crate::window::DisplayPointRole::Glyph,
            x: (col as i64) * 8,
            y: 0,
            width: 8,
            height: 16,
            row: 0,
            col: col as i64,
        })
        .collect();
    points.sort_by_key(|p| p.buffer_pos);
    let freshness = eval
        .window_display_snapshot_freshness_at_live_point(frame_id, selected_window, buf_id)
        .expect("snapshot freshness");
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
            point_rows: None,
            window_id: selected_window,
            layout_freshness: Some(freshness),
            rows: vec![crate::window::DisplayRowSnapshot {
                row: 0,
                y: 0,
                height: 16,
                extra_line_spacing: 0,
                start_x: 0,
                start_col: 0,
                end_x: 72,
                end_col: 9,
                start_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::from_one_based_usize(1)),
                end_buffer_pos: Some(neovm_edit::buffer::LispCharPos1::from_one_based_usize(9)),
                truncated_end_buffer_pos: None,
                end_source: Default::default(),
                leading_skip: Default::default(),
                scrolled_start: None,
                fringe: Default::default(),
            }],
            points,
            ..crate::window::WindowDisplaySnapshot::default()
        }]);
    }

    // Moving visually right walks strictly left-to-right across the RTL run:
    // 1 -> 2 -> 6 -> 5 -> 4 -> 3 -> 7 -> 8 -> 9.
    let mut right_walk = Vec::new();
    for _ in 0..8 {
        right_walk.push(
            builtin_move_point_visually(&mut eval, &[Value::fixnum(1)])
                .unwrap()
                .as_fixnum()
                .unwrap(),
        );
    }
    assert_eq!(right_walk, vec![2, 6, 5, 4, 3, 7, 8, 9]);

    // Moving visually left walks strictly right-to-left back to 1.
    let mut left_walk = Vec::new();
    for _ in 0..8 {
        left_walk.push(
            builtin_move_point_visually(&mut eval, &[Value::fixnum(-1)])
                .unwrap()
                .as_fixnum()
                .unwrap(),
        );
    }
    assert_eq!(left_walk, vec![8, 7, 3, 4, 5, 6, 2, 1]);
}

#[test]
fn test_lookup_image_map() {
    crate::test_utils::init_test_tracing();
    let result =
        builtin_lookup_image_map(&[Value::symbol("map"), Value::fixnum(10), Value::fixnum(20)])
            .unwrap();
    assert!(result.is_nil());

    let err = builtin_lookup_image_map(&[
        Value::symbol("image"),
        Value::string("x"),
        Value::symbol("y"),
    ])
    .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let err =
        builtin_lookup_image_map(&[Value::symbol("image"), Value::fixnum(1), Value::symbol("y")])
            .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let result =
        builtin_lookup_image_map(&[Value::NIL, Value::fixnum(1), Value::string("y")]).unwrap();
    assert!(result.is_nil());

    let err = builtin_lookup_image_map(&[]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-number-of-arguments"),
        other => panic!("expected wrong-number-of-arguments, got {:?}", other),
    }
}

#[test]
fn test_current_bidi_paragraph_direction() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    let result = builtin_current_bidi_paragraph_direction(&mut eval, &[]).unwrap();
    assert_eq!(result, Value::symbol("left-to-right"));

    let result = builtin_current_bidi_paragraph_direction(
        &mut eval,
        &[Value::make_buffer(neovm_edit::buffer::BufferId(1))],
    )
    .unwrap();
    assert_eq!(result, Value::symbol("left-to-right"));

    let err = builtin_current_bidi_paragraph_direction(&mut eval, &[Value::symbol("buffer")])
        .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_bidi_resolved_levels() {
    crate::test_utils::init_test_tracing();
    assert!(builtin_bidi_resolved_levels(&[]).unwrap().is_nil());
    assert!(
        builtin_bidi_resolved_levels(&[Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_bidi_resolved_levels(&[Value::fixnum(0)])
            .unwrap()
            .is_nil()
    );

    let err = builtin_bidi_resolved_levels(&[Value::T]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("fixnump"), Value::T]);
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_bidi_find_overridden_directionality() {
    crate::test_utils::init_test_tracing();
    assert!(
        builtin_bidi_find_overridden_directionality(&[
            Value::string("abc"),
            Value::fixnum(0),
            Value::string("x"),
        ])
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_bidi_find_overridden_directionality(&[
            Value::NIL,
            Value::fixnum(0),
            Value::string("x"),
        ])
        .unwrap()
        .is_nil()
    );
    assert!(
        builtin_bidi_find_overridden_directionality(&[
            Value::fixnum(1),
            Value::fixnum(2),
            Value::NIL,
        ])
        .unwrap()
        .is_nil()
    );

    let third_arg_err = builtin_bidi_find_overridden_directionality(&[
        Value::string("abc"),
        Value::fixnum(0),
        Value::fixnum(3),
    ])
    .unwrap_err();
    match third_arg_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("stringp"), Value::fixnum(3)]);
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }

    let region_arg_err =
        builtin_bidi_find_overridden_directionality(&[Value::NIL, Value::fixnum(2), Value::NIL])
            .unwrap_err();
    match region_arg_err.into_kind() {
        FlowKind::Signal(sig) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(
                sig.data,
                vec![Value::symbol("integer-or-marker-p"), Value::NIL]
            );
        }
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_move_to_window_line() {
    crate::test_utils::init_test_tracing();
    // Without a selected frame, move-to-window-line should signal an error.
    let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for arg in [Value::fixnum(1), Value::fixnum(0), Value::symbol("left")] {
        let err = builtin_move_to_window_line(&mut ev, &[arg]).unwrap_err();
        match err.into_kind() {
            FlowKind::Signal(sig) => {
                assert_eq!(sig.symbol_name(), "error");
            }
            other => panic!("expected error signal, got {:?}", other),
        }
    }
}

#[test]
fn test_tool_bar_height() {
    crate::test_utils::init_test_tracing();
    let result = builtin_tool_bar_height(&[]).unwrap();
    assert_eq!(result, Value::fixnum(0));

    let result = builtin_tool_bar_height(&[Value::symbol("frame")]).unwrap();
    assert_eq!(result, Value::fixnum(0));
}

#[test]
fn test_tool_bar_height_eval_frame_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);

    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("xdisp test frame should exist");
        frame.char_height = 17.0;
        frame.set_parameter(Value::symbol("tool-bar-lines"), Value::fixnum(2));
        frame.sync_tool_bar_height_from_parameters();
    }

    let result = builtin_tool_bar_height_ctx(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap();
    assert_eq!(result, Value::fixnum(2));

    let pixelwise =
        builtin_tool_bar_height_ctx(&mut eval, &[Value::make_frame(frame_id.0), Value::T]).unwrap();
    assert_eq!(pixelwise, Value::fixnum(34));

    let err = builtin_tool_bar_height_ctx(&mut eval, &[Value::string("x")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_tab_bar_height() {
    crate::test_utils::init_test_tracing();
    let result = builtin_tab_bar_height(&[]).unwrap();
    assert_eq!(result, Value::fixnum(0));

    let result = builtin_tab_bar_height(&[Value::symbol("frame")]).unwrap();
    assert_eq!(result, Value::fixnum(0));
}

#[test]
fn test_tab_bar_height_eval_frame_validation() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-test", 80, 24, buf_id);

    let result = builtin_tab_bar_height_ctx(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap();
    assert_eq!(result, Value::fixnum(0));

    let err = builtin_tab_bar_height_ctx(&mut eval, &[Value::string("x")]).unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "wrong-type-argument"),
        other => panic!("expected wrong-type-argument, got {:?}", other),
    }
}

#[test]
fn test_tab_bar_height_eval_reflects_tab_bar_lines_and_pixels() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let frame_id = super::super::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval
            .frame_manager_mut()
            .get_mut(frame_id)
            .expect("selected frame");
        frame.char_height = 20.0;
    }
    super::super::frame::builtin_modify_frame_parameters(
        &mut eval,
        &[
            Value::make_frame(frame_id.0),
            Value::list(vec![Value::cons(
                Value::symbol("tab-bar-lines"),
                Value::fixnum(1),
            )]),
        ],
    )
    .unwrap();

    let lines = builtin_tab_bar_height_ctx(&mut eval, &[Value::make_frame(frame_id.0)]).unwrap();
    assert_eq!(lines, Value::fixnum(1));

    let pixels =
        builtin_tab_bar_height_ctx(&mut eval, &[Value::make_frame(frame_id.0), Value::T]).unwrap();
    assert_eq!(pixels, Value::fixnum(20));

    let frame = eval.frame_manager().get(frame_id).expect("selected frame");
    assert_eq!(frame.tab_bar_height, 20);
}

#[test]
fn test_line_number_display_width() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();

    let result =
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &vec![]).unwrap();
    assert_eq!(result, Value::fixnum(0));
    let zero_columns = neovm_edit::emacs_core::indent::line_number_display_width(
        &mut eval,
        &[Value::symbol("columns")],
    )
    .unwrap();
    assert!(matches!(zero_columns.kind(), ValueKind::Float));
    assert_eq!(zero_columns.xfloat(), 0.0);

    let frame_id = super::super::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .char_width = 8.0;
    let disabled_columns = neovm_edit::emacs_core::indent::line_number_display_width(
        &mut eval,
        &[Value::symbol("columns")],
    )
    .unwrap();
    assert!(matches!(disabled_columns.kind(), ValueKind::Float));
    assert_eq!(disabled_columns.xfloat(), 0.0);
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.set_buffer_local("display-line-numbers", Value::T);
        for _ in 0..100 {
            buffer.insert("x\n");
        }
    }

    let result =
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &vec![]).unwrap();
    // GNU xdisp.c:25574-25605 sizes the first viewport, not all 101 lines.
    assert_eq!(result, Value::fixnum(2));

    let result =
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &vec![Value::T])
            .unwrap();
    assert_eq!(result, Value::fixnum(32));

    let result = neovm_edit::emacs_core::indent::line_number_display_width(
        &mut eval,
        &vec![Value::symbol("columns")],
    )
    .unwrap();
    match result.kind() {
        ValueKind::Float => assert_eq!(result.xfloat(), 4.0),
        other => panic!("expected float, got {other:?}"),
    }
}

#[test]
fn line_number_display_width_uses_default_current_absolute_for_visual_mode() {
    let mut eval = interactive_context();
    let frame_id = super::super::window_cmds::ensure_selected_frame_id(&mut eval);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        let selected = frame.selected_window;
        let window = frame.find_window_mut(selected).unwrap();
        window.set_bounds(crate::window::Rect::new(0.0, 0.0, 80.0, 24.0));
        match window {
            crate::window::Window::Leaf { window_start, .. } => {
                *window_start = LispCharPos1::ONE;
            }
            crate::window::Window::Internal { .. } => panic!("selected leaf window"),
        }
    }
    {
        let buffer = eval.edit.buffers.current_buffer_mut().unwrap();
        buffer.insert(&"x\n".repeat(120));
        buffer.set_buffer_local("display-line-numbers", Value::symbol("visual"));
        buffer.goto_emacs_byte_pos(neovm_edit::buffer::EmacsBytePos::new(200));
        assert!(
            buffer
                .buffer_local_value("display-line-numbers-current-absolute")
                .is_none()
        );
    }
    eval.eval_str("(set-default 'display-line-numbers-current-absolute nil)")
        .unwrap();
    // GNU xdisp.c:25595-25604 uses rows - 2 when the current line is
    // relative, even though point's absolute line number exceeds 100.
    assert_eq!(
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &[]).unwrap(),
        Value::fixnum(2)
    );
    eval.eval_str("(set-default 'display-line-numbers-current-absolute t)")
        .unwrap();
    assert_eq!(
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &[]).unwrap(),
        Value::fixnum(3)
    );
}

#[test]
fn line_number_display_width_uses_byte_newline_count_not_char_pos_scan() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();

    let frame_id = super::super::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .char_width = 8.0;
    {
        let buffer = eval
            .edit
            .buffers
            .current_buffer_mut()
            .expect("current buffer");
        buffer.set_buffer_local("display-line-numbers", Value::T);
        for _ in 0..2_000 {
            buffer.insert("é journal line\n");
        }
    }

    neovm_edit::test_support::authority::reset_char_pos_to_emacs_byte_pos_call_count();
    let result =
        neovm_edit::emacs_core::indent::line_number_display_width(&mut eval, &vec![]).unwrap();

    // Window-start is still BEGV: the distant multibyte tail must not widen
    // this viewport, and its cached boundary needs no character scan.
    assert_eq!(result, Value::fixnum(2));
    assert_eq!(
        neovm_edit::buffer::buffer_text::char_pos_to_emacs_byte_pos_call_count(),
        0,
        "line-number width must use byte-level newline counting, not per-character byte conversion"
    );
}

#[test]
fn test_long_line_optimizations_p() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.eval_str("(setq long-line-threshold 50000)")
        .expect("set the long-line threshold");
    // No redisplay has scanned this short buffer yet: GNU's flag starts nil.
    assert!(
        builtin_long_line_optimizations_p(&mut eval, &[])
            .unwrap()
            .is_nil()
    );
    let buffer = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(1_200_000));
    // The redisplay fontification entry runs GNU's long-line scan.
    ensure_fontified_for_redisplay(&mut eval, buffer, 0, 10).expect("fontify");
    assert_eq!(
        builtin_long_line_optimizations_p(&mut eval, &[]).unwrap(),
        Value::T
    );
}

/// GNU `handle_fontified_prop` (`src/xdisp.c:4702-4786`) calls
/// `fontification-functions` at the iterator's stop and moves on when the
/// text is still unfontified afterwards: "This avoids an endless loop if they
/// failed to fontify the text."  A hook that never sets `fontified` must
/// therefore bound the Lisp calls by the requested stop, not by the region's
/// character count.
#[test]
fn declining_fontification_function_is_not_retried_over_the_run() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(10_000));
    install_declining_fontification_hook(&mut eval, "p640-declining-calls");
    ensure_fontified_for_redisplay(&mut eval, buffer, 0, 10_000)
        .expect("a declining hook must terminate");
    assert_eq!(
        recorded_fontification_positions(&mut eval, "p640-declining-calls"),
        vec![1],
        "one request must enter the declining hook once, not once per character"
    );
}

/// Install a fontification function that declines (`fontified` stays nil)
/// and records every position it is entered at.
///
/// The display unit runtime has neither subr.el nor the upper-layer subrs
/// (`propertize`, `insert`, `reverse`, ...), so the hook value is built from
/// evaluator special forms and core subrs (`list`, `lambda`, `cons`) and the
/// variable is stored from Rust.  No `make-local-variable`/`set` needed.
fn install_declining_fontification_hook(eval: &mut Context, variable: &str) {
    eval.eval_str(&format!("(defvar {variable} nil)"))
        .expect("defvar the call log");
    eval.eval_str(&format!("(setq {variable} nil)"))
        .expect("reset the call log");
    let hook = eval
        .eval_str(&format!(
            "(list (lambda (pos) (setq {variable} (cons pos {variable})) nil))"
        ))
        .expect("build the declining hook");
    eval.store_variable_by_name("fontification-functions", hook);
}

/// The hook's recorded positions in entry order (the hook conses, so the
/// list reads newest-first; reverse it in Rust rather than with the
/// upper-layer `reverse` subr).
fn recorded_fontification_positions(eval: &mut Context, variable: &str) -> Vec<i64> {
    let value = eval.eval_str(variable).expect("read the call log");
    let mut positions: Vec<i64> = neovm_value::value::list_to_vec(&value)
        .expect("the call log is a list")
        .into_iter()
        .map(|entry| entry.as_int().expect("fixnum position"))
        .collect();
    positions.reverse();
    positions
}

/// With an interval tree present GNU's `compute_stop_pos`
/// (`src/xdisp.c:4371-4461`) advances the iterator to the automatic-composition
/// delimiter clamp: the first space, TAB, newline, or formfeed in
/// `[POS + 100, POS + 1000]`.  A declining hook is entered at each of those
/// stops, never twice at one position.  The properties are irrelevant to
/// `it_props`, so the newlines (not the property edges) are the stops.
#[test]
fn declining_fontification_hook_advances_by_gnu_property_stops() {
    crate::test_utils::init_test_tracing();
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    // `insert`/`propertize` are upper-layer subrs the display unit runtime
    // does not install, so build the text and its interval tree from Rust.
    let line = format!("{}\n", "a".repeat(150));
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&line.repeat(8));
    for index in 0..8i64 {
        let start = index * 151 + 1;
        let end = start + 150;
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(start),
            Value::fixnum(end),
            Value::symbol("p640"),
            Value::fixnum(index),
            Value::NIL,
        )
        .expect("put the p640 text property");
    }
    install_declining_fontification_hook(&mut eval, "p640-stop-calls");
    let total = eval
        .edit
        .buffers
        .get(buffer)
        .expect("buffer")
        .total_char_len()
        .get() as i64;
    ensure_fontified_for_redisplay(&mut eval, buffer, 0, total).expect("fontify");
    assert_eq!(
        recorded_fontification_positions(&mut eval, "p640-stop-calls"),
        vec![1, 151, 302, 453, 604, 755, 906, 1057, 1208],
        "the declining hook must follow GNU's newline stops, not every character"
    );
}

#[test]
fn ensure_fontified_for_redisplay_unwinds_immediately_on_throw_outside_transaction() {
    crate::test_utils::init_test_tracing();
    let mut eval = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.register_subr(neovm_eval::emacs_core::subr::SubrSpec::fixed0(
        "f1-run-ensure-fontified",
        |ctx| {
            let buffer = ctx
                .edit
                .buffers
                .current_buffer_id()
                .expect("current buffer");
            ensure_fontified_for_redisplay(ctx, buffer, 0, 2000)?;
            Ok(Value::symbol("no-throw"))
        },
    ));
    let buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.edit
        .buffers
        .get_mut(buffer)
        .expect("buffer")
        .insert(&"a".repeat(2000));
    eval.eval_str(
        r#"(progn
             (defvar f1-unit-calls 0)
             (setq f1-unit-calls 0)
             (setq fontification-functions
                   (list (lambda (pos)
                           (setq f1-unit-calls (1+ f1-unit-calls))
                           (put-text-property pos (+ pos 100) 'fontified t)
                           (throw 'f1-unit-tag f1-unit-calls)))))"#,
    )
    .expect("install throwing fontification hook");
    let caught = eval
        .eval_str("(catch 'f1-unit-tag (f1-run-ensure-fontified))")
        .expect("catch should receive throw");
    assert_eq!(
        caught,
        Value::fixnum(1),
        "throw from fontification-functions must unwind immediately to catch"
    );
    assert_eq!(
        eval.eval_str("f1-unit-calls").expect("count"),
        Value::fixnum(1),
        "fontification loop must stop after the first throw"
    );
}

// Test wrong arity errors
#[test]
fn test_wrong_arity() {
    crate::test_utils::init_test_tracing();
    {
        let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        assert!(builtin_line_pixel_height(&mut ev, &[Value::fixnum(1)]).is_err());
    }
    {
        let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        assert!(builtin_invisible_p(&mut ev, &[]).is_err());
    }
    {
        let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        assert!(builtin_move_point_visually(&mut ev, &[]).is_err());
    }
    assert!(builtin_lookup_image_map(&[Value::fixnum(1), Value::fixnum(2)]).is_err());
    {
        let mut ev = neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        assert!(builtin_move_to_window_line(&mut ev, &[]).is_err());
    }
}

// Test optional args
#[test]
fn test_optional_args() {
    crate::test_utils::init_test_tracing();
    // format-mode-line allows 1-4 args
    assert!(builtin_format_mode_line(&[]).is_err());
    assert!(builtin_format_mode_line(&[Value::string("fmt")]).is_ok());
    assert!(
        builtin_format_mode_line(&[
            Value::string("fmt"),
            Value::symbol("face"),
            Value::NIL,
            Value::NIL,
        ])
        .is_ok()
    );
    assert!(
        builtin_format_mode_line(&[
            Value::string("fmt"),
            Value::symbol("face"),
            Value::symbol("window"),
            Value::symbol("buffer"),
            Value::symbol("extra"),
        ])
        .is_err()
    );

    // window-text-pixel-size allows 0-7 args
    assert!(builtin_window_text_pixel_size(&[]).is_ok());
    assert!(
        builtin_window_text_pixel_size(&[
            Value::NIL,
            Value::fixnum(1),
            Value::fixnum(100),
            Value::fixnum(500),
            Value::fixnum(300),
            Value::symbol("mode"),
            Value::symbol("pixelwise"),
        ])
        .is_ok()
    );
    assert!(builtin_window_text_pixel_size(&[Value::fixnum(1); 8]).is_err());
}

/// `display_prop_replacing_p` must match GNU 31.0.50's `display_prop_intangible_p`
/// taxonomy (verified by driving the real binary's command loop): replacing
/// specs make text intangible; modifying-only specs do not; media specs replace
/// only on a window (GUI) frame. The classification args are irrelevant — only
/// the spec head/shape matters — so minimal forms are used.
#[test]
fn display_prop_replacing_p_matches_gnu_taxonomy() {
    crate::test_utils::init_test_tracing();
    fn head(name: &'static str) -> Value {
        Value::list(vec![Value::symbol(name)])
    }
    let sym = Value::symbol;

    // Replacing, frame-independent.
    assert!(display_prop_replacing_p(Value::string("=>"), false));
    assert!(display_prop_replacing_p(Value::string(""), false)); // empty string
    assert!(display_prop_replacing_p(head("space"), false));
    assert!(display_prop_replacing_p(head("left-fringe"), false));
    assert!(display_prop_replacing_p(head("right-fringe"), false));
    // ((margin LOCATION) "x")
    assert!(display_prop_replacing_p(
        Value::list(vec![
            Value::list(vec![sym("margin"), sym("left-margin")]),
            Value::string("x"),
        ]),
        false,
    ));
    // List of specs containing a string: ((raise 1) "=>")
    assert!(display_prop_replacing_p(
        Value::list(vec![
            Value::list(vec![sym("raise"), Value::fixnum(1)]),
            Value::string("=>"),
        ]),
        false,
    ));
    // Vector of specs.
    assert!(display_prop_replacing_p(
        Value::vector(vec![Value::string("=>")]),
        false
    ));
    // (disable-eval "=>")
    assert!(display_prop_replacing_p(
        Value::list(vec![sym("disable-eval"), Value::string("=>")]),
        false,
    ));

    // Modifying-only: never replacing.
    for name in ["height", "raise", "slice", "space-width", "min-width"] {
        assert!(
            !display_prop_replacing_p(head(name), false),
            "({name} …) must be modifying, not replacing"
        );
    }
    // List of only-modifying specs.
    assert!(!display_prop_replacing_p(
        Value::list(vec![head("raise"), head("height")]),
        false,
    ));
    // (when nil "=>") is disabled; (when t "=>") parses to the rest list and is
    // not itself a string, matching GNU (both non-replacing).
    assert!(!display_prop_replacing_p(
        Value::list(vec![sym("when"), Value::NIL, Value::string("=>")]),
        false,
    ));
    assert!(!display_prop_replacing_p(
        Value::list(vec![sym("when"), Value::T, Value::string("=>")]),
        false,
    ));

    // Media specs replace text only on a window (GUI) frame.
    for name in ["image", "xwidget", "video", "webkit"] {
        assert!(
            !display_prop_replacing_p(head(name), false),
            "({name} …) does not replace on a tty frame"
        );
        assert!(
            display_prop_replacing_p(head(name), true),
            "({name} …) replaces on a GUI frame"
        );
    }
}

/// Point adjustment must agree with redisplay on `(disable-eval …)` values:
/// inside that wrapper the neomacs media heads are not display specs (H1), so
/// a media spec that redisplay will not draw does not make its text
/// intangible either, while GNU's own replacing specs still do.
#[test]
fn display_prop_replacing_p_does_not_take_media_heads_under_disable_eval() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let disable_eval = |spec: Value| Value::list(vec![sym("disable-eval"), spec]);
    for name in ["video", "webkit", "surface"] {
        let margin_nil = Value::list(vec![
            Value::list(vec![sym("margin"), Value::NIL]),
            Value::list(vec![sym(name), Value::keyword("id"), Value::fixnum(1)]),
        ]);
        let when_t = Value::list(vec![sym("when"), Value::T, sym(name)]);
        for spec in [margin_nil, when_t] {
            assert!(
                display_prop_replacing_p(spec, true),
                "a plain {spec:?} replaces on a GUI frame"
            );
            assert!(
                !display_prop_replacing_p(disable_eval(spec), true),
                "({name} …) must not replace under disable-eval"
            );
        }
    }
    // GNU heads keep replacing under the wrapper.
    assert!(display_prop_replacing_p(
        disable_eval(Value::list(vec![sym("image"), Value::keyword("file")])),
        true,
    ));
    assert!(display_prop_replacing_p(
        disable_eval(Value::list(vec![sym("space"), Value::keyword("width")])),
        false,
    ));
}

/// GNU's `display_prop_intangible_p` runs `handle_display_spec` with IT NULL,
/// and under `(disable-eval …)` `handle_single_display_spec` takes any `when`
/// FORM but `t` as nil without evaluating it (src/xdisp.c): such a clause
/// replaces nothing, so it cannot make its text intangible either. A plain
/// value keeps the structural reading (a non-nil FORM holds).
#[test]
fn display_prop_replacing_p_takes_only_a_literal_t_when_form_under_disable_eval() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let disable_eval = |spec: Value| Value::list(vec![sym("disable-eval"), spec]);
    // `(when FORM . "x")`.
    let when_string = |form: Value| Value::cons(sym("when"), Value::cons(form, Value::string("x")));
    let form = Value::list(vec![sym("ignore")]);
    for frame_window_p in [false, true] {
        let shapes: [fn(Value) -> Value; 3] = [
            |spec| spec,
            |spec| Value::vector(vec![spec]),
            |spec| Value::list(vec![spec]),
        ];
        for shape in shapes {
            assert!(
                display_prop_replacing_p(shape(when_string(form)), frame_window_p),
                "a plain non-nil FORM holds structurally"
            );
            assert!(
                !display_prop_replacing_p(disable_eval(shape(when_string(form))), frame_window_p),
                "under disable-eval a FORM other than t is nil"
            );
            assert!(
                display_prop_replacing_p(
                    disable_eval(shape(when_string(Value::T))),
                    frame_window_p
                ),
                "under disable-eval a literal t still holds"
            );
            assert!(
                !display_prop_replacing_p(
                    disable_eval(shape(when_string(Value::from_sym_id(
                        neovm_value::intern::make_uninterned_symbol("t")
                    )))),
                    frame_window_p
                ),
                "under disable-eval an uninterned t is not t"
            );
            assert!(
                !display_prop_replacing_p(
                    disable_eval(shape(when_string(Value::NIL))),
                    frame_window_p
                ),
                "a nil FORM never holds"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// neomacs--frame-snapshot
// ---------------------------------------------------------------------------

#[test]
fn frame_snapshot_rejects_bad_format_and_dead_frame() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.frame_snapshot_fn = Some(Box::new(|_, _| Ok(String::new())));
    assert!(
        eval.eval_str("(neomacs--frame-snapshot nil 'bogus)")
            .is_err(),
        "unknown format symbol must signal"
    );
    assert!(
        eval.eval_str("(neomacs--frame-snapshot 999999)").is_err(),
        "dead frame id must signal"
    );
    assert!(
        eval.eval_str("(neomacs--frame-snapshot \"x\")").is_err(),
        "non-frame FRAME arg must signal wrong-type-argument"
    );
}

/// Build a frame whose single window has a committed redisplay snapshot with
/// three text rows, and register two fringe bitmaps so index->symbol resolves.
///
/// Expectations below are measured against GNU Emacs (src/fringe.c
/// `Ffringe_bitmaps_at_pos`): every row that redisplay laid out answers a
/// three-element list, and only a position on no row at all answers nil.
fn fringe_bitmaps_at_pos_fixture() -> (Context, crate::window::FrameId) {
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("current buffer")
        .insert("alpha\nbeta\ngamma\n");
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("xdisp-fringe-bitmaps-at-pos", 160, 80, buf_id);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    // Public Lisp-level entry (define-fringe-bitmap) plus the public index
    // reader; no registry accessor widening is needed for the fixture.
    eval.eval_str("(define-fringe-bitmap 'p39-left [255])")
        .expect("define left fringe bitmap");
    eval.eval_str("(define-fringe-bitmap 'p39-right [129])")
        .expect("define right fringe bitmap");
    let left = eval
        .fringe_bitmap_index_for_name("p39-left")
        .expect("left fringe bitmap index");
    let right = eval
        .fringe_bitmap_index_for_name("p39-right")
        .expect("right fringe bitmap index");

    let row = |row: i64, start: usize, end: usize, fringe: crate::window::RowFringeBitmaps| {
        crate::window::DisplayRowSnapshot {
            truncated_end_buffer_pos: None,
            row,
            y: row * 10,
            height: 10,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 20,
            end_col: 5,
            start_buffer_pos: Some(LispCharPos1::new(start as i64)),
            end_buffer_pos: Some(LispCharPos1::new(end as i64)),
            end_source: Default::default(),
            leading_skip: Default::default(),
            scrolled_start: None,
            fringe,
        }
    };
    let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame.commit_redisplay_cache_for_test(vec![crate::window::WindowDisplaySnapshot {
        point_rows: None,
        window_id,
        rows: vec![
            row(0, 1, 6, crate::window::RowFringeBitmaps::default()),
            row(
                1,
                7,
                11,
                crate::window::RowFringeBitmaps {
                    left: Some(crate::window::FringeBitmapIndex(left as u16)),
                    right: None,
                    overlay_arrow: crate::window::RowOverlayArrowBitmap::Absent,
                },
            ),
            row(
                2,
                12,
                17,
                crate::window::RowFringeBitmaps {
                    left: None,
                    right: Some(crate::window::FringeBitmapIndex(right as u16)),
                    overlay_arrow: crate::window::RowOverlayArrowBitmap::Bitmap(
                        crate::window::FringeBitmapIndex(left as u16),
                    ),
                },
            ),
        ],
        ..Default::default()
    }]);
    (eval, frame_id)
}

fn fringe_bitmaps_at_pos_call(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    builtin_fringe_bitmaps_at_pos(eval, &args)
}

/// The `(LEFT RIGHT OVERLAY)` triple as three values, asserting the shape GNU
/// documents (exactly three elements) along the way.
fn fringe_triple(value: Value) -> [Value; 3] {
    let mut rest = value;
    let mut out = [Value::NIL; 3];
    for slot in &mut out {
        assert!(
            !rest.is_nil(),
            "fringe-bitmaps-at-pos must return 3 elements"
        );
        *slot = rest.cons_car();
        rest = rest.cons_cdr();
    }
    assert!(rest.is_nil(), "fringe-bitmaps-at-pos must return exactly 3");
    out
}

#[test]
fn test_fringe_bitmaps_at_pos_reports_gnu_left_right_overlay_triple() {
    crate::test_utils::init_test_tracing();
    let (mut eval, _frame_id) = fringe_bitmaps_at_pos_fixture();

    // A laid-out row with no bitmaps is `(nil nil nil)`, never nil: GNU only
    // answers nil when no row contains POS.
    let bare = fringe_bitmaps_at_pos_call(&mut eval, vec![Value::fixnum(1)])
        .expect("bare row answers a triple");
    assert_eq!(fringe_triple(bare), [Value::NIL, Value::NIL, Value::NIL]);

    let left_sym = Value::from_sym_id(intern("p39-left"));
    let right_sym = Value::from_sym_id(intern("p39-right"));
    let left = fringe_bitmaps_at_pos_call(&mut eval, vec![Value::fixnum(7)])
        .expect("left-fringe row answers a triple");
    assert_eq!(fringe_triple(left), [left_sym, Value::NIL, Value::NIL]);

    // The overlay arrow occupies its own slot, so it is reported beside the
    // right-fringe bitmap rather than displacing it.
    let right_and_arrow = fringe_bitmaps_at_pos_call(&mut eval, vec![Value::fixnum(12)])
        .expect("right-fringe row answers a triple");
    assert_eq!(
        fringe_triple(right_and_arrow),
        [Value::NIL, right_sym, left_sym]
    );
}

#[test]
fn test_fringe_bitmaps_at_pos_defaults_pos_to_point_in_selected_window() {
    crate::test_utils::init_test_tracing();
    let (mut eval, _frame_id) = fringe_bitmaps_at_pos_fixture();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let buffer = eval.edit.buffers.get_mut(buf_id).expect("current buffer");
    // The fixture text is ASCII, so char and byte offsets coincide; Lisp
    // position 7 is the start of the second row.
    buffer.set_point_anchor(neovm_edit::buffer::TextPositionAnchor::new(
        CharPos0::new(6),
        neovm_edit::buffer::EmacsBytePos::new(6),
    ));

    let defaulted =
        fringe_bitmaps_at_pos_call(&mut eval, Vec::new()).expect("nil POS defaults to point");
    assert_eq!(
        fringe_triple(defaulted),
        [
            Value::from_sym_id(intern("p39-left")),
            Value::NIL,
            Value::NIL
        ]
    );
}

#[test]
fn test_fringe_bitmaps_at_pos_returns_nil_for_a_position_no_row_displays() {
    crate::test_utils::init_test_tracing();
    let (mut eval, _frame_id) = fringe_bitmaps_at_pos_fixture();
    // Position 18 is inside the buffer but past the last row of the snapshot,
    // which is GNU's `row_containing_pos` miss.
    let missing = fringe_bitmaps_at_pos_call(&mut eval, vec![Value::fixnum(18)])
        .expect("an undisplayed position answers nil, not an error");
    assert!(missing.is_nil(), "expected nil for an undisplayed position");
}

#[test]
fn test_fringe_bitmaps_at_pos_signals_args_out_of_range_beyond_accessible_portion() {
    crate::test_utils::init_test_tracing();
    let (mut eval, _frame_id) = fringe_bitmaps_at_pos_fixture();
    let error = fringe_bitmaps_at_pos_call(&mut eval, vec![Value::fixnum(9999)])
        .expect_err("POS past ZV signals like GNU's args_out_of_range");
    let rendered = format!("{error:?}");
    assert!(
        rendered.contains("args-out-of-range") || rendered.contains("ArgsOutOfRange"),
        "expected args-out-of-range, got {rendered}"
    );
}

/// `window-line-height` answers from a current matrix or not at all.
///
/// GNU `Fwindow_line_height` (src/window.c:2048) has exactly one source, the
/// window's current glyph matrix, and it refuses before reading anything else:
///
/// ```c
///   /* Fail if current matrix is not up-to-date.  */
///   if (!w->window_end_valid
///       || windows_or_buffers_changed
///       || b->clip_changed
///       || b->prevent_redisplay_optimizations_p
///       || window_outdated (w))
///     return Qnil;
/// ```
/// (src/window.c:2082-2089), and its docstring says what nil means: "Return nil
/// if window display is not up-to-date.  In that case, use
/// `pos-visible-in-window-p' to obtain the information."
///
/// This port had a second source: a geometry approximation
/// (`resolve_live_window_display_context`) that invented a row height, vpos and
/// ypos for a window with no redisplay snapshot. Measured against GNU Emacs
/// 31.0.90 under a pty at 80x24 (`scripts/l217-window-line-height-probe.el'),
/// that approximation answered `(1 0 0 0)` for the mini-window's LINE nil and
/// LINE 0 in five states where GNU returns nil -- ten probe lines, all of them
/// a number offered in place of GNU's "the display is not up to date".
///
/// `pos-visible-in-window-p` keeps the approximation, because GNU's own
/// `pos_visible_p` does not consult the matrix: it runs `move_it_to`. That
/// asymmetry is GNU's, and it is the one the docstring above points at.
#[test]
fn window_line_height_refuses_every_line_form_without_a_current_matrix_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("l217-no-current-matrix", 160, 64, buf_id);
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;
    {
        let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
        buf.insert("abc\ndef\nghi\n");
    }

    for line in [
        Value::NIL,
        Value::fixnum(0),
        Value::fixnum(1),
        Value::fixnum(-1),
        Value::symbol("tab-line"),
        Value::symbol("header-line"),
        Value::symbol("mode-line"),
    ] {
        let got = builtin_window_line_height(
            &mut eval,
            &vec![line, Value::make_window(selected_window.0)],
        )
        .unwrap();
        assert_eq!(
            neovm_eval::emacs_core::print::print_value(&got),
            "nil",
            "window-line-height must refuse LINE {} when the window has no \
             current matrix (GNU src/window.c:2082-2089)",
            neovm_eval::emacs_core::print::print_value(&line)
        );
    }
}

/// GNU runs the `recenter:` placement inside `redisplay_window`, after
/// `set_buffer_internal_1 (XBUFFER (w->contents))` (src/xdisp.c:20532-20535,
/// emacs-31.0.90), so the display iterator and every text-property probe it
/// makes read the window's buffer. This port's redisplay runs with whatever
/// buffer Lisp left current -- the active minibuffer while a completion UI
/// is up -- so the placement scan must select the window's buffer itself
/// and hand the caller's buffer back afterwards.
#[test]
fn redisplay_start_before_point_scans_the_window_buffer_not_the_current_one() {
    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let window_buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    let text: String = (0..600).map(|index| format!("line {index:03}\n")).collect();
    eval.edit
        .buffers
        .get_mut(window_buffer)
        .expect("window buffer")
        .insert(&text);
    let frame_id =
        eval.frame_manager_mut()
            .create_frame("recenter-window-buffer", 80, 24, window_buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    // A four-character buffer is current, as " *Minibuf-1*" is while `M-x`
    // completes; every position the scan probes lies beyond its end.
    let tiny = eval.edit.buffers.create_buffer(" *tiny*");
    eval.switch_current_buffer(tiny)
        .expect("select the tiny buffer");
    eval.edit
        .buffers
        .get_mut(tiny)
        .expect("tiny buffer")
        .insert("M-x ");

    let line = |index: usize| {
        text.find(&format!("line {index:03}\n"))
            .expect("line present")
    };
    let point = CharPos0::new(line(500) + 3);

    assert_eq!(
        eval.redisplay_start_before_point_by_display_rows(window_buffer, window_id, point, 0),
        Some(CharPos0::new(line(500))),
        "zero rows above point is the start of point's own screen line"
    );
    assert_eq!(
        eval.redisplay_start_before_point_by_display_rows(window_buffer, window_id, point, 2),
        Some(CharPos0::new(line(498))),
        "two rows above point on unwrapped lines is two source lines up"
    );
    assert_eq!(
        eval.edit.buffers.current_buffer_id(),
        Some(tiny),
        "the placement scan restores the buffer redisplay was entered with"
    );
}

#[test]
fn redisplay_display_rows_between_bounded_does_not_count_unterminated_buffer_end_step() {
    use neovm_edit::emacs_core::indent::DisplayRowDistance;

    crate::test_utils::init_test_tracing();
    let mut eval = interactive_context();
    let window_buffer = eval.edit.buffers.create_buffer("*unterminated*");
    eval.edit
        .buffers
        .get_mut(window_buffer)
        .expect("buffer")
        .insert("line0\nabc");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("unterminated", 80, 24, window_buffer);
    let window_id = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    let eob = CharPos0::new(9);
    // Unterminated final row `"abc"` (`6..9`) reaches EOB on the same row: 0 rows crossed.
    assert_eq!(
        eval.redisplay_display_rows_between_bounded(
            window_buffer,
            window_id,
            CharPos0::new(6),
            eob,
            1,
        ),
        Some(DisplayRowDistance::Within(0))
    );
    // From `"line0"` (`0`) to EOB (`9`) crosses exactly 1 newline row boundary.
    assert_eq!(
        eval.redisplay_display_rows_between_bounded(
            window_buffer,
            window_id,
            CharPos0::new(0),
            eob,
            1,
        ),
        Some(DisplayRowDistance::Within(1))
    );
}

// ---------------------------------------------------------------------------
// FROM, X-LIMIT nil and Y-LIMIT: the three `window-text-pixel-size` rules the
// image pass left unimplemented.
//
// Every expected value below is GNU 31.1's, recorded by driving the real
// binary on an X frame whose cell is 9x20 (`tmp/textsize2/gnu-fxy.txt`); the
// probes here use the same frame as the image tests -- an 80-column, 24-row
// window on a 10x20 cell -- so a pure-text number is GNU's scaled by 10/9.
// ---------------------------------------------------------------------------

/// Measure literal `text` on the reference frame with an explicit FROM/TO.
///
/// `from`/`to` are 1-based character positions, as Lisp passes them; `None`
/// means the default (point-min / point-max).  `truncate` selects the buffer's
/// `truncate-lines`, which decides whether the row edge truncates or wraps.
fn probe_text_region(
    text: &str,
    truncate: bool,
    from: Option<i64>,
    to: Option<i64>,
    x_limit: Value,
    y_limit: Value,
) -> (i64, i64) {
    let (mut eval, selected_window) = pixel_size_image_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    eval.edit
        .buffers
        .get_mut(buf_id)
        .expect("buffer")
        .insert(text);
    eval.edit
        .buffers
        .set_buffer_local_property(
            buf_id,
            "truncate-lines",
            if truncate { Value::T } else { Value::NIL },
        )
        .expect("set truncate-lines");
    let position = |value: Option<i64>| value.map(Value::fixnum).unwrap_or(Value::NIL);
    let size = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            position(from),
            position(to),
            x_limit,
            y_limit,
        ],
    )
    .expect("window-text-pixel-size");
    (
        size.cons_car().as_int().expect("integer width"),
        size.cons_cdr().as_int().expect("integer height"),
    )
}

/// The body width of the reference frame's selected window, in pixels.
///
/// GNU's X-LIMIT nil means exactly this (`it.last_visible_x =
/// it.first_visible_x + body_width`), so the expectations are expressed
/// against it rather than against a hard-coded number.
fn reference_frame_body_width() -> i64 {
    let (eval, selected_window) = pixel_size_image_context();
    let fid = eval
        .frame_manager()
        .find_window_frame_id(crate::window::WindowId(selected_window as u64))
        .expect("frame of the selected window");
    let frame = eval.frame_manager().get(fid).expect("frame");
    let window = frame
        .find_window(crate::window::WindowId(selected_window as u64))
        .expect("window");
    crate::emacs_core::window_cmds::window_body_width_pixels(&eval.frame_manager(), fid, window)
}

/// FROM does not clip the left side: GNU measures from the start of FROM's
/// DISPLAY LINE and subtracts only FROM's own x, so every start position on a
/// line reports the whole line.
///
/// `window_text_pixel_size` rewinds the iterator to the display line's start
/// (`move_it_by_lines (&it, 0)` then `it.current_x = it.hpos =
/// it.wrap_prefix_width = 0`, src/xdisp.c:11833-11899) before walking to FROM.
/// Neomacs started counting at FROM, giving `abcd\n` 36/27/18/9 for FROM 1..4
/// where GNU gives 36 four times.
#[test]
fn window_text_pixel_size_measures_from_the_start_of_froms_display_line() {
    crate::test_utils::init_test_tracing();
    for from in 1..=4 {
        assert_eq!(
            probe_text_region("abcd\n", true, Some(from), None, Value::NIL, Value::NIL),
            (40, 20),
            "GNU: (36 . 20) from every start position on the line (FROM {from})"
        );
    }
    // FROM on the newline: GNU treats it as the next line's origin, so the
    // walk crosses into the empty final row and reports nothing of the text.
    assert_eq!(
        probe_text_region("abcd\n", true, Some(5), None, Value::NIL, Value::NIL),
        (0, 20),
        "GNU: (0 . 20) -- the newline takes no place on display"
    );
    // FROM at point-max, on the empty row the trailing newline opens: the walk
    // never produces a glyph.
    assert_eq!(
        probe_text_region("abcd\n", true, Some(6), None, Value::NIL, Value::NIL),
        (0, 0),
        "GNU: (0 . 0) at point-max"
    );
}

/// The prefix is subtracted back off while the region stays on ONE display
/// line, and only then: GNU drops `start_x` once the walk crosses a
/// display-line boundary (`if (it.current_y > start_y) start_x = 0`,
/// src/xdisp.c:12004), so a region spanning two rows is as wide as its widest
/// row measured from that row's own left edge.
#[test]
fn window_text_pixel_size_subtracts_from_only_within_one_display_line() {
    crate::test_utils::init_test_tracing();
    // `abcdefgh\n`, FROM 2.  TO 5 stays on the row: GNU (27 . 20) = 3 cells.
    assert_eq!(
        probe_text_region("abcdefgh\n", true, Some(2), Some(5), Value::NIL, Value::NIL),
        (30, 20),
        "GNU: (27 . 20)"
    );
    // TO 9 is the newline, so the walk still stops on row 1.
    assert_eq!(
        probe_text_region("abcdefgh\n", true, Some(2), Some(9), Value::NIL, Value::NIL),
        (70, 20),
        "GNU: (63 . 20)"
    );
    // TO = point-max consumes the newline, the walk crosses, and the whole
    // row (8 cells) is reported: GNU (72 . 20).
    assert_eq!(
        probe_text_region("abcdefgh\n", true, Some(2), None, Value::NIL, Value::NIL),
        (80, 20),
        "GNU: (72 . 20)"
    );
    // FROM == TO: the row FROM sits on, with no width.
    assert_eq!(
        probe_text_region("abcdefgh\n", true, Some(2), Some(2), Value::NIL, Value::NIL),
        (0, 20),
        "GNU: (0 . 20)"
    );
    assert_eq!(
        probe_text_region("abcdefgh\n", true, Some(1), Some(1), Value::NIL, Value::NIL),
        (0, 0),
        "GNU: (0 . 0) -- FROM is the row's first position, so nothing was produced"
    );
    // The same empty range on a buffer whose only character is the newline.
    // GNU `window_text_pixel_size` produces no glyph, so max_ascent and
    // max_descent stay 0 (src/xdisp.c:12005).
    assert_eq!(
        probe_text_region("\n", true, Some(1), Some(1), Value::NIL, Value::NIL),
        (0, 0),
        "GNU: (0 . 0) for an empty range at the newline"
    );
    // Two rows, FROM mid-row-1, TO mid-row-2: the walk crosses and reports the
    // first row whole.
    assert_eq!(
        probe_text_region(
            "abcd\nefgh\n",
            true,
            Some(2),
            Some(7),
            Value::NIL,
            Value::NIL
        ),
        (40, 40),
        "GNU: (36 . 40)"
    );
    assert_eq!(
        probe_text_region(
            "abcd\nefgh\n",
            true,
            Some(2),
            Some(4),
            Value::NIL,
            Value::NIL
        ),
        (20, 20),
        "GNU: (18 . 20) -- same row, so FROM IS subtracted"
    );
}

/// Buffer `line-spacing` is added inside `gui_produce_glyphs`
/// (`src/xdisp.c:34348`), so a `window-text-pixel-size` that stops before the
/// newline already includes it. The reference frame's cell is 10x20, so
/// spacing 4 makes the partial glyph 24 tall, the same height as the line
/// that consumes the newline.
#[test]
fn window_text_pixel_size_includes_line_spacing_before_the_newline() {
    crate::test_utils::init_test_tracing();
    let measure = |to: i64| {
        let (mut eval, selected_window) = pixel_size_image_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert("A\n");
        eval.edit
            .buffers
            .set_buffer_local_property(buf_id, "truncate-lines", Value::T)
            .expect("truncate-lines");
        eval.edit
            .buffers
            .set_buffer_local_property(buf_id, "line-spacing", Value::fixnum(4))
            .expect("line-spacing");
        let size = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::fixnum(1),
                Value::fixnum(to),
                Value::NIL,
                Value::NIL,
            ],
        )
        .expect("window-text-pixel-size");
        (
            size.cons_car().as_int().expect("width"),
            size.cons_cdr().as_int().expect("height"),
        )
    };
    assert_eq!(
        measure(2),
        (10, 24),
        "GNU adds line-spacing to the produced glyph, before the newline"
    );
    assert_eq!(
        measure(3),
        (10, 24),
        "the newline must not add that same spacing a second time"
    );
}

/// X-LIMIT nil means the window's BODY width, exactly as it does for GNU:
/// `init_iterator` sets `it.last_visible_x = it.first_visible_x + body_width`
/// (src/xdisp.c:3507) and `window_text_pixel_size` only overrides it when the
/// caller passes a limit (src/xdisp.c:11924).
///
/// Neomacs applied that default to terminal frames only, in columns, so a GUI
/// frame's truncated long line measured 1800 px against GNU's 720.
#[test]
fn window_text_pixel_size_defaults_x_limit_to_the_window_body_width() {
    crate::test_utils::init_test_tracing();
    let body = reference_frame_body_width();
    assert!(body > 0, "the reference frame has a body");
    let long = format!("{}\n", "x".repeat(200));

    assert_eq!(
        probe_text_region(&long, true, None, None, Value::NIL, Value::NIL),
        (body, 20),
        "a truncated long line cannot measure wider than the window body"
    );
    // An explicit limit replaces the body edge whole, so `t` -- "the maximum
    // possible value" -- shows the whole line.
    assert_eq!(
        probe_text_region(&long, true, None, None, Value::T, Value::NIL),
        (2000, 20),
        "X-LIMIT t leaves the row unbounded: 200 cells"
    );
    assert_eq!(
        probe_text_region(&long, true, None, None, Value::fixnum(body), Value::NIL),
        (body, 20),
        "an explicit limit equal to the body width measures the same"
    );
    // A short line is unaffected by the default.
    assert_eq!(
        probe_text_region("abcd\n", true, None, None, Value::NIL, Value::NIL),
        (40, 20),
        "the default limit only bites when the row would exceed it"
    );
}

/// With `truncate-lines` nil the row edge is where the row CONTINUES, and
/// FROM's display line is the wrapped row, not the logical line.
///
/// GNU's `abcd` + 196 `x` + newline in an 80-column window is three rows of
/// 80, 80 and 40 characters; FROM 41 sits on the first of them, so the
/// measurement covers all three (GNU: (720 . 60)) and FROM 81 covers the last
/// two (GNU: (720 . 40)).
#[test]
fn window_text_pixel_size_rewinds_to_the_wrapped_display_line() {
    crate::test_utils::init_test_tracing();
    let long = format!("{}\n", "x".repeat(200));
    let body = reference_frame_body_width();
    // The wrap boundary is one whole cell past the body's last, so derive it
    // from the measured body rather than assuming an 80-column window.
    let columns = (body / 10).max(1);
    let second_row_start = columns + 1;
    assert_eq!(
        probe_text_region(&long, false, Some(41), None, Value::NIL, Value::NIL),
        (body, 60),
        "GNU: (720 . 60) -- FROM 41 is on the first wrapped row"
    );
    // FROM exactly at the second row's first position: the row break belongs
    // to the prefix GNU rewinds past, so the first row contributes neither
    // width nor height.
    assert_eq!(
        probe_text_region(
            &long,
            false,
            Some(second_row_start),
            None,
            Value::NIL,
            Value::NIL
        ),
        (body, 40),
        "GNU: (720 . 40) from 81, which starts the second wrapped row"
    );
}

/// An empty display line is a full row, and the row a newline ends is one cell
/// tall even when it holds nothing else.
///
/// GNU reads `it.max_ascent + it.max_descent`, which a row break resets to
/// zero; the newline is a produced element like any other, so it puts the
/// font's own split back.  `abcd\n\nefgh\n` therefore measures three rows
/// (GNU: (36 . 60)), not two, while a row the walk never entered stays zero
/// (`FROM == TO` at a row's first position is `(0 . 0)`).
#[test]
fn window_text_pixel_size_counts_empty_display_lines() {
    crate::test_utils::init_test_tracing();
    for (text, expected) in [
        ("abcd\n\nefgh\n", (40, 60)),
        ("abcd\n\n", (40, 40)),
        ("\nabcd\n", (40, 40)),
        ("\n", (0, 20)),
        ("abcd\n\n\nefgh\n", (40, 80)),
    ] {
        assert_eq!(
            probe_text_region(text, true, None, None, Value::NIL, Value::NIL),
            expected,
            "GNU's height for {text:?}: {expected:?} scaled to a 10x20 cell"
        );
    }
    // FROM 6 of `abcd\n\nefgh\n` is the empty row's own newline.
    assert_eq!(
        probe_text_region(
            "abcd\n\nefgh\n",
            true,
            Some(6),
            Some(7),
            Value::NIL,
            Value::NIL
        ),
        (0, 20),
        "GNU: (0 . 20)"
    );
}

/// Y-LIMIT both stops the walk and clamps the returned height, in pixels.
///
/// GNU's `move_it_to` stops at the first row whose pixel span CONTAINS the
/// limit, restores the iterator to that row's start -- so the row contributes
/// no width -- and clamps the height to the limit (`if (y > max_y) y = max_y`,
/// src/xdisp.c:12012).  A row that TO is reached inside is not retracted:
/// reaching TO breaks the walk before the y test runs.
///
/// Neomacs capped the number of scanned ROWS and never clamped, so `ab` + a
/// 200x80 image + `cd` with Y-LIMIT 40 reported the image row in full where
/// GNU reports `(0 . 40)`.
#[test]
fn window_text_pixel_size_clamps_its_height_to_the_y_limit() {
    crate::test_utils::init_test_tracing();
    // The image row is 80 px tall: a limit inside it retracts the row and
    // clamps the height.
    for limit in [1, 40, 79] {
        assert_eq!(
            ImageProbe::new()
                .text("ab")
                .image(image_display_spec(200, 80, &[]))
                .text("cd\n")
                .measure(Value::NIL, Value::fixnum(limit)),
            (0, limit),
            "GNU: (0 . {limit}) -- the row Y-LIMIT lands in is retracted"
        );
    }
    // A limit at or past the row's bottom leaves the measurement alone.
    assert_eq!(
        ImageProbe::new()
            .text("ab")
            .image(image_display_spec(200, 80, &[]))
            .text("cd\n")
            .measure(Value::NIL, Value::fixnum(80)),
        (240, 80),
        "GNU: (236 . 80) -- 80 is the row's bottom, so the row is produced"
    );
    // A pure text row: the limit inside it retracts the row, so the width is
    // zero and the height is the limit.
    assert_eq!(
        probe_text_region("abcd\n", true, None, None, Value::NIL, Value::fixnum(10)),
        (0, 10),
        "GNU: (0 . 10)"
    );
    assert_eq!(
        probe_text_region("abcd\n", true, None, None, Value::NIL, Value::fixnum(20)),
        (40, 20),
        "GNU: (36 . 20) -- the limit is the row's bottom"
    );
    // Two rows: a limit inside the SECOND row keeps the first row's width.
    assert_eq!(
        probe_text_region(
            "abcd\nefgh\n",
            true,
            None,
            None,
            Value::NIL,
            Value::fixnum(30)
        ),
        (40, 30),
        "GNU: (36 . 30)"
    );
    assert_eq!(
        probe_text_region(
            "abcd\nefgh\n",
            true,
            None,
            None,
            Value::NIL,
            Value::fixnum(40)
        ),
        (40, 40),
        "GNU: (36 . 40)"
    );
}

/// The y-limit retraction happens at FROM's row too, and GNU then reports
/// `x - start_x` with `x` restored to zero -- a NEGATIVE width.
///
/// This is GNU's own arithmetic, not a Neomacs invention: `move_it_to` restores
/// the iterator to the row start (so `max_current_x` is 0) and
/// `window_text_pixel_size` still subtracts `start_x`, which the rewind had set
/// to FROM's position in the row (`tmp/textsize2/gnu-fxy.txt`:
/// `A.ylimit-midrow` = (-18 . 19) for FROM 3 of `abcdefgh\n` with Y-LIMIT 19).
/// Reporting a simpler `0` here would be a divergence from GNU that a probe
/// script comparing the two would have to explain away.
#[test]
fn window_text_pixel_size_reports_gnus_negative_width_for_a_retracted_from_row() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        probe_text_region(
            "abcdefgh\n",
            true,
            Some(3),
            None,
            Value::NIL,
            Value::fixnum(19)
        ),
        (-20, 19),
        "GNU: (-18 . 19)"
    );
    assert_eq!(
        probe_text_region(
            "abcdefgh\n",
            true,
            Some(3),
            None,
            Value::NIL,
            Value::fixnum(20)
        ),
        (80, 20),
        "GNU: (72 . 20) -- the limit is the row's bottom, so nothing retracts"
    );
    // FROM on the newline with TO == FROM: GNU zeroes the walk's x there
    // without touching `start_x`, so the width is `-start_x`.
    assert_eq!(
        probe_text_region("abcd\n", true, Some(5), Some(5), Value::NIL, Value::NIL),
        (-40, 20),
        "GNU: (-36 . 20)"
    );
}

/// GNU `handle_single_display_spec` (`src/xdisp.c:6380-6475`) consumes the
/// text covered by `(left-fringe BITMAP [FACE])` and `(right-fringe BITMAP
/// [FACE])` even on non-window/batch/TTY frames (and when BITMAP is nil or
/// unknown), contributing zero inline width and zero baseline height
/// (`src/xdisp.c:32397-32405`).  Specs without a cons cdr such as
/// `(left-fringe)` or `(left-fringe . left-arrow)` fail `CONSP (XCDR (spec))`
/// and leave the covered text intact.
#[test]
fn test_window_text_pixel_size_consumes_fringe_display_specs() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure_text_prop = |text: &str, start: i64, end: i64, spec: Value| -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(start),
            Value::fixnum(end),
            sym("display"),
            spec,
            Value::NIL,
        )
        .expect("put-text-property");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    let left_arrow = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
    let right_arrow_bold = Value::list(vec![sym("right-fringe"), sym("right-arrow"), sym("bold")]);
    let list_wrapped = Value::list(vec![left_arrow]);
    let vector_wrapped = Value::vector(vec![
        Value::list(vec![sym("raise"), Value::make_float(0.5)]),
        left_arrow,
    ]);
    let fringe_nil = Value::list(vec![sym("left-fringe"), Value::NIL]);
    let fringe_unknown = Value::list(vec![sym("left-fringe"), sym("no-such-bitmap-xyz")]);
    let fringe_int = Value::list(vec![sym("left-fringe"), Value::fixnum(123)]);
    let fringe_no_cdr = Value::list(vec![sym("left-fringe")]);
    let fringe_dotted = Value::cons(sym("left-fringe"), sym("left-arrow"));
    let space3 = Value::list(vec![sym("space"), sym(":width"), Value::fixnum(3)]);
    let fringe_then_space = Value::list(vec![left_arrow, space3]);
    let space_then_fringe = Value::list(vec![space3, left_arrow]);
    let when_expr_t = Value::cons(
        sym("when"),
        Value::cons(
            Value::list(vec![sym("eq"), Value::fixnum(1), Value::fixnum(1)]),
            left_arrow,
        ),
    );
    let when_expr_nil = Value::cons(
        sym("when"),
        Value::cons(
            Value::list(vec![sym("eq"), Value::fixnum(1), Value::fixnum(2)]),
            left_arrow,
        ),
    );
    let when_t = Value::cons(sym("when"), Value::cons(Value::T, left_arrow));
    let disable_eval_fringe = Value::list(vec![sym("disable-eval"), left_arrow]);
    let disable_eval_when_t = Value::list(vec![sym("disable-eval"), when_t]);
    let disable_eval_when_expr = Value::list(vec![sym("disable-eval"), when_expr_t]);

    assert_eq!(measure_text_prop("hello", 1, 2, left_arrow), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, right_arrow_bold), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, list_wrapped), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, vector_wrapped), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 3, fringe_nil), (3, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_unknown), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_int), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_no_cdr), (5, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_dotted), (5, 1));
    assert_eq!(measure_text_prop("ab", 1, 3, left_arrow), (0, 0));
    assert_eq!(measure_text_prop("ab\n", 1, 3, left_arrow), (0, 1));
    assert_eq!(measure_text_prop("ab\ncd", 1, 4, left_arrow), (2, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_then_space), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, space_then_fringe), (7, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, when_expr_t), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, when_expr_nil), (5, 1));
    assert_eq!(
        measure_text_prop("hello", 1, 2, disable_eval_fringe),
        (4, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, disable_eval_when_t),
        (4, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, disable_eval_when_expr),
        (5, 1)
    );

    // Overlay `display` and overlay `before-string` carrying `((left-fringe ...))`
    // (diff-hl's exact shape).
    {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert("hello");
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(3)],
        )
        .expect("make-overlay");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[ov, sym("display"), left_arrow],
        )
        .expect("overlay-put");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            ),
            (3, 1)
        );
    }

    for (buf_text, expected) in [("hello", (5, 1)), ("", (0, 0))] {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        if !buf_text.is_empty() {
            eval.edit
                .buffers
                .get_mut(buf_id)
                .expect("buffer")
                .insert(buf_text);
        }
        let before = Value::string("XX");
        set_string_text_properties_for_value(
            before,
            vec![StringTextPropertyRun {
                start: 0,
                end: 2,
                plist: Value::list(vec![sym("display"), list_wrapped]),
            }],
        );
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(1)],
        )
        .expect("make-overlay");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[ov, sym("before-string"), before],
        )
        .expect("overlay-put");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            ),
            expected,
            "overlay before-string fringe spec with buf_text={buf_text:?}"
        );
    }
}

/// GNU `handle_display_spec` / `handle_single_display_spec`
/// (`src/xdisp.c:5999-6650`) models display strings in spec order: the first
/// valid replacing spec wins (`("XY" (left-fringe ...))` and
/// `("XY" (space :width 3))` both display `"XY"`, while
/// `((left-fringe ...) "XY")` consumes the text and `((space :width 3) "XY")`
/// displays the stretch).  Inside a display string, recursive replacing
/// `display` properties are ignored (`string_from_display_prop_p`,
/// `src/xdisp.c:6338`).
#[test]
fn test_window_text_pixel_size_models_display_strings() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure_text_prop = |text: &str, start: i64, end: i64, spec: Value| -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(start),
            Value::fixnum(end),
            sym("display"),
            spec,
            Value::NIL,
        )
        .expect("put-text-property");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    let xy = Value::string("XY");
    let empty = Value::string("");
    let left_arrow = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
    let fringe_no_cdr = Value::list(vec![sym("left-fringe")]);
    let space3 = Value::list(vec![sym("space"), sym(":width"), Value::fixnum(3)]);
    let raise_half = Value::list(vec![sym("raise"), Value::make_float(0.5)]);
    let img_tty_invalid = Value::list(vec![
        sym("image"),
        sym(":type"),
        sym("png"),
        sym(":data"),
        empty,
    ]);

    let xy_then_fringe = Value::list(vec![xy, left_arrow]);
    let xy_then_space = Value::list(vec![xy, space3]);
    let fringe_then_xy = Value::list(vec![left_arrow, xy]);
    let space_then_xy = Value::list(vec![space3, xy]);
    let xy_then_zzz = Value::list(vec![xy, Value::string("ZZZ")]);
    let empty_then_space = Value::list(vec![empty, space3]);
    let raise_then_xy = Value::list(vec![raise_half, xy]);
    let vec_raise_xy = Value::vector(vec![raise_half, xy]);
    let malformed_fringe_then_xy = Value::list(vec![fringe_no_cdr, xy]);
    let img_tty_then_xy = Value::list(vec![img_tty_invalid, xy]);
    let when_expr_t = Value::cons(
        sym("when"),
        Value::cons(
            Value::list(vec![sym("eq"), Value::fixnum(1), Value::fixnum(1)]),
            xy,
        ),
    );
    let when_expr_nil = Value::cons(
        sym("when"),
        Value::cons(
            Value::list(vec![sym("eq"), Value::fixnum(1), Value::fixnum(2)]),
            xy,
        ),
    );
    let when_list_xy = Value::list(vec![sym("when"), Value::T, xy]);
    let when_t_xy = Value::cons(sym("when"), Value::cons(Value::T, xy));
    let disable_eval_xy = Value::list(vec![sym("disable-eval"), xy]);
    let disable_eval_when_t = Value::list(vec![sym("disable-eval"), when_t_xy]);
    let disable_eval_when_expr = Value::list(vec![sym("disable-eval"), when_expr_t]);

    // Nested replacing `display` property inside a display string must be ignored.
    let nested_display = Value::string("XY");
    set_string_text_properties_for_value(
        nested_display,
        vec![StringTextPropertyRun {
            start: 0,
            end: 2,
            plist: Value::list(vec![sym("display"), Value::string("ZZZZZ")]),
        }],
    );
    let nested_fringe = Value::string("XY");
    set_string_text_properties_for_value(
        nested_fringe,
        vec![StringTextPropertyRun {
            start: 0,
            end: 2,
            plist: Value::list(vec![sym("display"), left_arrow]),
        }],
    );

    assert_eq!(measure_text_prop("hello", 1, 2, xy), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, empty), (4, 1));
    assert_eq!(measure_text_prop("ab", 1, 3, empty), (0, 0));
    assert_eq!(measure_text_prop("ab\n", 1, 3, empty), (0, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, xy_then_fringe), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, xy_then_space), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, fringe_then_xy), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, space_then_xy), (7, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, xy_then_zzz), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, empty_then_space), (4, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, raise_then_xy), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, vec_raise_xy), (6, 1));
    assert_eq!(
        measure_text_prop("hello", 1, 2, malformed_fringe_then_xy),
        (6, 1)
    );
    assert_eq!(measure_text_prop("hello", 1, 2, img_tty_then_xy), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, when_expr_t), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, when_expr_nil), (5, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, when_list_xy), (5, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, disable_eval_xy), (6, 1));
    assert_eq!(
        measure_text_prop("hello", 1, 2, disable_eval_when_t),
        (6, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, disable_eval_when_expr),
        (5, 1)
    );
    assert_eq!(
        measure_text_prop("xhello", 2, 3, Value::string("AB\nCD")),
        (6, 2)
    );
    assert_eq!(measure_text_prop("xh", 2, 3, Value::string("ab\n")), (3, 1));
    assert_eq!(
        measure_text_prop("xhello", 2, 3, Value::string("a\tb")),
        (13, 1)
    );
    assert_eq!(measure_text_prop("hello", 1, 2, nested_display), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, nested_fringe), (6, 1));

    // Overlay `display` and overlay `before-string` with display-string specs.
    {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert("hello");
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(3)],
        )
        .expect("make-overlay");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[ov, sym("display"), xy_then_fringe],
        )
        .expect("overlay-put");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            ),
            (5, 1)
        );
    }

    {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert("hello");
        let before = Value::string("a");
        set_string_text_properties_for_value(
            before,
            vec![StringTextPropertyRun {
                start: 0,
                end: 1,
                plist: Value::list(vec![sym("display"), xy_then_space]),
            }],
        );
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(1)],
        )
        .expect("make-overlay");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[ov, sym("before-string"), before],
        )
        .expect("overlay-put");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            ),
            (7, 1)
        );
    }
}

/// GNU `handle_single_display_spec` (`src/xdisp.c:6477-6562`) treats
/// `((margin left-margin|right-margin) VALUE)` with valid `VALUE` (string,
/// `(space ...)`, or GUI image/xwidget) as a replacing spec in the marginal
/// area: it consumes covered text in the text area with zero inline width
/// (folding baseline height when the margin content produces glyphs) and
/// blocks later replacing specs in the same list/vector.  `((margin nil) VALUE)`
/// and `((margin) VALUE)` render `VALUE` inline in `TEXT_AREA`; an invalid
/// area or invalid content does not replace and falls through to later specs.
#[test]
fn test_window_text_pixel_size_models_margin_display_specs() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure_text_prop = |text: &str, start: i64, end: i64, spec: Value| -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(start),
            Value::fixnum(end),
            sym("display"),
            spec,
            Value::NIL,
        )
        .expect("put-text-property");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    let lmargin = |v: Value| {
        Value::list(vec![
            Value::list(vec![sym("margin"), sym("left-margin")]),
            v,
        ])
    };
    let rmargin = |v: Value| {
        Value::list(vec![
            Value::list(vec![sym("margin"), sym("right-margin")]),
            v,
        ])
    };
    let margin_nil = |v: Value| Value::list(vec![Value::list(vec![sym("margin"), Value::NIL]), v]);
    let margin_short = |v: Value| Value::list(vec![Value::list(vec![sym("margin")]), v]);
    let margin_bogus =
        |v: Value| Value::list(vec![Value::list(vec![sym("margin"), sym("bogus")]), v]);

    let m_str = Value::string("M");
    let xy = Value::string("XY");
    let empty = Value::string("");
    let space3 = Value::list(vec![sym("space"), sym(":width"), Value::fixnum(3)]);
    let space5 = Value::list(vec![sym("space"), sym(":width"), Value::fixnum(5)]);
    let left_arrow = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
    let img_tty = Value::list(vec![
        sym("image"),
        sym(":type"),
        sym("png"),
        sym(":data"),
        empty,
    ]);
    let invis_m = Value::string("M");
    set_string_text_properties_for_value(
        invis_m,
        vec![StringTextPropertyRun {
            start: 0,
            end: 1,
            plist: Value::list(vec![sym("invisible"), Value::T]),
        }],
    );

    assert_eq!(measure_text_prop("hello", 1, 2, lmargin(m_str)), (4, 1));
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![lmargin(m_str), xy])),
        (4, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![rmargin(m_str), xy])),
        (4, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![lmargin(space5), xy])),
        (4, 1)
    );
    assert_eq!(measure_text_prop("hello", 1, 2, margin_nil(xy)), (6, 1));
    assert_eq!(measure_text_prop("hello", 1, 2, margin_nil(space3)), (7, 1));
    assert_eq!(
        measure_text_prop(
            "hello",
            1,
            2,
            Value::list(vec![margin_nil(xy), Value::string("ZZZZ")])
        ),
        (6, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![margin_bogus(m_str), xy])),
        (6, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![lmargin(left_arrow), xy])),
        (6, 1)
    );
    assert_eq!(
        measure_text_prop("hello", 1, 2, Value::list(vec![lmargin(img_tty), xy])),
        (6, 1)
    );
    assert_eq!(measure_text_prop("hello", 1, 2, margin_short(xy)), (6, 1));
    assert_eq!(measure_text_prop("ab", 1, 3, lmargin(m_str)), (0, 1));
    assert_eq!(measure_text_prop("ab", 1, 3, lmargin(empty)), (0, 0));
    assert_eq!(measure_text_prop("ab", 1, 3, lmargin(space5)), (0, 1));
    assert_eq!(measure_text_prop("ab", 1, 3, lmargin(invis_m)), (0, 0));
}

/// GNU `handle_invisible_prop` (`src/xdisp.c:5206-5234`) honors `invisible`
/// text properties inside both display strings and overlay strings under the
/// buffer's `buffer-invisibility-spec`, eliding hidden spans and rendering an
/// ellipsis (`...`) for `(PROP . t)` entries.
#[test]
fn test_window_text_pixel_size_honors_invisible_inside_display_strings() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure = |invis_spec: Option<Value>, text: &str, start: i64, end: i64, spec: Value| {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        if let Some(invis_spec) = invis_spec {
            let buf = eval.edit.buffers.get_mut(buf_id).expect("buffer");
            buf.set_buffer_local("buffer-invisibility-spec", invis_spec);
        }
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(start),
            Value::fixnum(end),
            sym("display"),
            spec,
            Value::NIL,
        )
        .expect("put-text-property");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    let invis_xyz = Value::string("XYZ");
    set_string_text_properties_for_value(
        invis_xyz,
        vec![StringTextPropertyRun {
            start: 0,
            end: 3,
            plist: Value::list(vec![sym("invisible"), Value::T]),
        }],
    );
    let partial_invis = Value::string("ABBBC");
    set_string_text_properties_for_value(
        partial_invis,
        vec![StringTextPropertyRun {
            start: 1,
            end: 4,
            plist: Value::list(vec![sym("invisible"), Value::T]),
        }],
    );
    let invis_foo = Value::string("XYZ");
    set_string_text_properties_for_value(
        invis_foo,
        vec![StringTextPropertyRun {
            start: 0,
            end: 3,
            plist: Value::list(vec![sym("invisible"), sym("foo")]),
        }],
    );

    assert_eq!(measure(None, "hello", 1, 2, invis_xyz), (4, 1));
    assert_eq!(measure(None, "hello", 1, 2, partial_invis), (6, 1));
    assert_eq!(
        measure(
            Some(Value::list(vec![sym("foo")])),
            "hello",
            1,
            2,
            invis_foo
        ),
        (4, 1)
    );
    assert_eq!(
        measure(
            Some(Value::list(vec![Value::cons(sym("foo"), Value::T)])),
            "hello",
            1,
            2,
            invis_foo
        ),
        (7, 1)
    );
    assert_eq!(
        measure(
            Some(Value::list(vec![sym("bar")])),
            "hello",
            1,
            2,
            invis_foo
        ),
        (7, 1)
    );
    assert_eq!(measure(Some(Value::NIL), "hello", 1, 2, invis_xyz), (7, 1));
    assert_eq!(measure(None, "ab", 1, 3, invis_xyz), (0, 0));
}

/// GNU `window_text_pixel_size` (`src/xdisp.c:11867-11912`) rewinds via
/// `move_it_by_lines (&it, 0)` -> `move_it_vertically_backward (&it, 0)`
/// (`src/xdisp.c:11268-11347, 11511-11528`).  When `FROM` is not immediately
/// preceded by a visible buffer newline (`FROM == BEGV` or mid-line) and
/// carries a display string containing a visible newline, that display string
/// is consumed as part of the rewound display-line prefix before `start_x` is
/// recorded, whereas a newline display string at the start of a subsequent
/// buffer line (after a buffer `\n`) starts at `start_x = 0` and opens rows.
#[test]
fn test_window_text_pixel_size_newline_display_string_at_from() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure = |text: &str,
                   prop_start: i64,
                   prop_end: i64,
                   disp: &str,
                   from: Option<i64>,
                   to: Option<i64>| {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert(text);
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            &mut eval,
            Value::fixnum(prop_start),
            Value::fixnum(prop_end),
            sym("display"),
            Value::string(disp),
            Value::NIL,
        )
        .expect("put-text-property");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                from.map(Value::fixnum).unwrap_or(Value::NIL),
                to.map(Value::fixnum).unwrap_or(Value::NIL),
            ],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    assert_eq!(measure("hello", 1, 2, "\n", None, None), (4, 1));
    assert_eq!(measure("hello", 1, 2, "AB\nCD", None, None), (4, 1));
    assert_eq!(measure("hello", 1, 2, "AB\n", None, None), (4, 1));
    assert_eq!(measure("hello", 1, 2, "\nCD", None, None), (4, 1));
    assert_eq!(measure("h", 1, 2, "AB\n", None, None), (0, 0));
    assert_eq!(measure("h", 1, 2, "AB\nCD", None, None), (0, 1));
    assert_eq!(measure("hello", 1, 2, "A\nB\nC", None, None), (4, 1));
    assert_eq!(measure("xhello", 2, 3, "AB\nCD", Some(2), None), (4, 1));
    assert_eq!(measure("xhello", 2, 3, "\n", Some(2), None), (4, 1));
    assert_eq!(measure("ab\nhello", 4, 5, "AB\nCD", Some(4), None), (6, 2));
    assert_eq!(measure("ab\nhello", 4, 5, "\n", Some(4), None), (4, 2));
    assert_eq!(measure("hello", 1, 3, "AB\nCD", None, None), (3, 1));
    assert_eq!(measure("hello", 1, 2, "AB\nCD", Some(1), Some(2)), (0, 1));
    assert_eq!(measure("hello", 1, 2, "AB\nCD", Some(1), Some(3)), (1, 1));
    assert_eq!(measure("hello", 1, 3, "AB\nCD", Some(2), None), (3, 1));
    assert_eq!(measure("h\ncd", 1, 2, "AB\nCD", None, None), (2, 2));
    assert_eq!(measure("h\nc", 1, 2, "ABCD\nEFG", None, None), (1, 2));
}

/// GNU `window_text_pixel_size` (`src/xdisp.c:11867-11912`) rewinds via
/// `move_it_by_lines (&it, 0)` across newline-bearing overlay strings
/// (`before-string` / `after-string`) anchored at `FROM` when `FROM` is at
/// `BEGV` or mid-line (not immediately preceded by a buffer `\n`), resetting
/// `it.current_x = 0` (`src/xdisp.c:11868`) while retaining any baseline height
/// produced after the newline.  When `FROM` is mid-line (`FROM > line_start`),
/// even a single-line overlay string at `FROM` is part of the `start_x` prefix
/// (`src/xdisp.c:11875`).  After a buffer `\n`, `move_it_by_lines` stops at
/// `FROM` before the overlay string so it opens rows normally.
#[test]
fn test_window_text_pixel_size_newline_overlay_string_at_from() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let measure_ov = |text: &str,
                      ov_start: i64,
                      ov_end: i64,
                      prop: &'static str,
                      ov_str: Value,
                      from: Option<i64>,
                      to: Option<i64>| {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        if !text.is_empty() {
            eval.edit
                .buffers
                .get_mut(buf_id)
                .expect("buffer")
                .insert(text);
        }
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(ov_start), Value::fixnum(ov_end)],
        )
        .expect("make-overlay");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(&mut eval, &[ov, sym(prop), ov_str])
            .expect("overlay-put");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                from.map(Value::fixnum).unwrap_or(Value::NIL),
                to.map(Value::fixnum).unwrap_or(Value::NIL),
            ],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };

    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("\n"),
            None,
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("AB\nCD"),
            None,
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("AB\n"),
            None,
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("\nCD"),
            None,
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("A\nB\nC"),
            None,
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "",
            1,
            1,
            "before-string",
            Value::string("AB\nCD"),
            None,
            None
        ),
        (0, 1)
    );
    assert_eq!(
        measure_ov("", 1, 1, "before-string", Value::string("AB\n"), None, None),
        (0, 0)
    );
    // No newline: the overlay glyphs are the whole measurement. GNU tty
    // `(2 . 1)` for before-string "XX"; the linux-gtk3 oracle was `(16 . 17)`.
    assert_eq!(
        measure_ov("", 1, 1, "before-string", Value::string("XX"), None, None),
        (2, 1)
    );
    // An after-string on the same zero-length overlay is the same glyph
    // stream. GNU tty `(0 . 1)` / `(0 . 0)`; the GUI oracle was `(0 . 17)` / `(0 . 0)`.
    assert_eq!(
        measure_ov(
            "",
            1,
            1,
            "after-string",
            Value::string("AB\nCD"),
            None,
            None
        ),
        (0, 1)
    );
    assert_eq!(
        measure_ov("", 1, 1, "after-string", Value::string("AB\n"), None, None),
        (0, 0)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("XX"),
            None,
            None
        ),
        (7, 1)
    );
    assert_eq!(
        measure_ov(
            "xhello",
            2,
            2,
            "before-string",
            Value::string("AB\nCD"),
            Some(2),
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "xhello",
            2,
            2,
            "before-string",
            Value::string("XX"),
            Some(2),
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "ab\nhello",
            4,
            4,
            "before-string",
            Value::string("AB\nCD"),
            Some(4),
            None
        ),
        (7, 2)
    );
    assert_eq!(
        measure_ov(
            "ab\nhello",
            4,
            4,
            "before-string",
            Value::string("\n"),
            Some(4),
            None
        ),
        (5, 2)
    );
    assert_eq!(
        measure_ov(
            "xhello",
            1,
            2,
            "after-string",
            Value::string("AB\nCD"),
            Some(2),
            None
        ),
        (5, 1)
    );
    assert_eq!(
        measure_ov(
            "ab\nhello",
            1,
            4,
            "after-string",
            Value::string("AB\nCD"),
            Some(4),
            None
        ),
        (7, 2)
    );
    assert_eq!(
        measure_ov(
            "h\ncd",
            1,
            1,
            "before-string",
            Value::string("AB\nCD"),
            None,
            None
        ),
        (2, 2)
    );
    assert_eq!(
        measure_ov(
            "h\nc",
            1,
            1,
            "before-string",
            Value::string("ABCD\nEFG"),
            None,
            None
        ),
        (1, 2)
    );
    assert_eq!(
        measure_ov(
            "hello",
            1,
            1,
            "before-string",
            Value::string("AB\nCD"),
            Some(1),
            Some(2)
        ),
        (1, 1)
    );
    assert_eq!(
        measure_ov(
            "hello",
            2,
            2,
            "before-string",
            Value::string("AB\nCD"),
            None,
            None
        ),
        (6, 2)
    );
    assert_eq!(
        measure_ov(
            "M-x ",
            5,
            5,
            "before-string",
            Value::string("\ncand1\ncand2"),
            None,
            None
        ),
        (5, 3)
    );

    // Invisible newline inside a before-string at FROM does not trigger rewind.
    let invis_nl = Value::string("A\nB");
    set_string_text_properties_for_value(
        invis_nl,
        vec![StringTextPropertyRun {
            start: 1,
            end: 2,
            plist: Value::list(vec![sym("invisible"), Value::T]),
        }],
    );
    assert_eq!(
        measure_ov("hello", 1, 1, "before-string", invis_nl, None, None),
        (7, 1)
    );

    // Two before-strings at FROM: priority 1 ("AB\n") is rewound, priority 2 ("ZZ") stays measured.
    {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit
            .buffers
            .get_mut(buf_id)
            .expect("buffer")
            .insert("hello");
        let o1 = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(1)],
        )
        .expect("o1");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[o1, sym("priority"), Value::fixnum(1)],
        )
        .expect("prio1");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[o1, sym("before-string"), Value::string("AB\n")],
        )
        .expect("bstr1");
        let o2 = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(1), Value::fixnum(1)],
        )
        .expect("o2");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[o2, sym("priority"), Value::fixnum(2)],
        )
        .expect("prio2");
        neovm_edit::emacs_core::buffer::builtin_overlay_put(
            &mut eval,
            &[o2, sym("before-string"), Value::string("ZZ")],
        )
        .expect("bstr2");
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64)],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            ),
            (7, 1)
        );
    }
}

#[test]
fn window_text_pixel_size_hotpath_textget_fallbacks_and_from_defer() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let run_case =
        |setup: &dyn Fn(&mut neovm_eval::emacs_core::eval::Context, BufferId)| -> (i64, i64) {
            let (mut eval, selected_window) = pixel_size_tty_context();
            eval.eval_str(
                "(progn \
               (put 'n5dcat 'invisible t) \
               (put 'n5dcatd 'display \"QQQQQQQQ\"))",
            )
            .expect("define category symbols");
            let buf_id = eval
                .edit
                .buffers
                .current_buffer()
                .expect("current buffer")
                .id();
            setup(&mut eval, buf_id);
            let res = builtin_window_text_pixel_size_ctx(
                &mut eval,
                &[Value::make_window(selected_window as u64)],
            )
            .expect("window-text-pixel-size");
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            )
        };
    let put_prop = |eval: &mut neovm_eval::emacs_core::eval::Context,
                    start: i64,
                    end: i64,
                    prop: &'static str,
                    val: Value| {
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            eval,
            Value::fixnum(start),
            Value::fixnum(end),
            Value::symbol(prop),
            val,
            Value::NIL,
        )
        .expect("put-text-property");
    };
    let add_before_string =
        |eval: &mut neovm_eval::emacs_core::eval::Context, start: i64, end: i64, s: Value| {
            let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
                &mut eval.edit.buffers,
                &[Value::fixnum(start), Value::fixnum(end)],
            )
            .expect("make-overlay");
            neovm_edit::emacs_core::buffer::builtin_overlay_put(
                eval,
                &[ov, Value::symbol("before-string"), s],
            )
            .expect("overlay-put");
        };

    // F1: `category` fallback in buffer intervals, overlay strings, and display strings (G1-G5).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 1, 3, "category", sym("n5dcat"));
        }),
        (3, 1),
        "G1: buffer category invisible t"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 1, 3, "category", sym("n5dcatd"));
        }),
        (11, 1),
        "G2: buffer category display string"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let s = Value::string("XABC");
            set_string_text_properties_for_value(
                s,
                vec![StringTextPropertyRun {
                    start: 1,
                    end: 4,
                    plist: Value::list(vec![sym("category"), sym("n5dcat")]),
                }],
            );
            add_before_string(eval, 1, 1, s);
        }),
        (6, 1),
        "G3: overlay before-string category invisible"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("xA");
            let disp = Value::string("ABCDE");
            set_string_text_properties_for_value(
                disp,
                vec![StringTextPropertyRun {
                    start: 2,
                    end: 4,
                    plist: Value::list(vec![sym("category"), sym("n5dcat")]),
                }],
            );
            put_prop(eval, 2, 3, "display", disp);
        }),
        (4, 1),
        "G4: display string category invisible"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let s = Value::string("XABC");
            set_string_text_properties_for_value(
                s,
                vec![StringTextPropertyRun {
                    start: 1,
                    end: 4,
                    plist: Value::list(vec![sym("category"), sym("n5dcatd")]),
                }],
            );
            add_before_string(eval, 1, 1, s);
        }),
        (14, 1),
        "G5: overlay before-string category display"
    );

    // F2: `default-text-properties` fallback on propertyless buffers and strings (D3, D4, D19).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            eval.eval_str("(setq default-text-properties '(invisible t))")
                .expect("setq default-text-properties");
        }),
        (0, 0),
        "D3: buffer default-text-properties invisible"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            eval.eval_str("(setq default-text-properties '(display \"Q\"))")
                .expect("setq default-text-properties");
        }),
        (1, 1),
        "D4: buffer default-text-properties display"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            eval.eval_str("(setq default-text-properties '(invisible t))")
                .expect("setq default-text-properties");
            add_before_string(eval, 1, 1, Value::string("ABC"));
        }),
        (0, 0),
        "D19: propertyless before-string honors default-text-properties invisible"
    );

    // F3: refresh cached property env even when `(when FORM . SPEC)` returns nil (E2, E4, overlay string).
    assert_eq!(
        run_case(&|eval, buf_id| {
            let buf = eval.edit.buffers.get_mut(buf_id).unwrap();
            buf.insert("abcdef");
            buf.set_buffer_local("buffer-invisibility-spec", Value::NIL);
            let when_spec = eval
                .eval_str("'(when (progn (setq buffer-invisibility-spec t) nil) . \"Q\")")
                .expect("when spec");
            put_prop(eval, 4, 5, "display", when_spec);
            put_prop(eval, 5, 6, "invisible", Value::T);
        }),
        (5, 1),
        "E2: when-nil enables buffer-invisibility-spec"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("abcdef");
            let when_spec = eval
                .eval_str(
                    "'(when (progn (setq char-property-alias-alist '((invisible myinv))) nil) . \"Q\")",
                )
                .expect("when spec");
            put_prop(eval, 4, 5, "display", when_spec);
            put_prop(eval, 5, 6, "myinv", Value::T);
        }),
        (5, 1),
        "E4: when-nil sets char-property-alias-alist"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            let buf = eval.edit.buffers.get_mut(buf_id).unwrap();
            buf.insert("abc");
            buf.set_buffer_local("buffer-invisibility-spec", Value::NIL);
            let when_spec = eval
                .eval_str("'(when (progn (setq buffer-invisibility-spec t) nil) . \"Q\")")
                .expect("when spec");
            let s = Value::string("XYW");
            set_string_text_properties_for_value(
                s,
                vec![
                    StringTextPropertyRun {
                        start: 1,
                        end: 2,
                        plist: Value::list(vec![sym("display"), when_spec]),
                    },
                    StringTextPropertyRun {
                        start: 2,
                        end: 3,
                        plist: Value::list(vec![sym("invisible"), Value::T]),
                    },
                ],
            );
            add_before_string(eval, 1, 1, s);
        }),
        (5, 1),
        "overlay string when-nil enables buffer-invisibility-spec for later string char"
    );

    // F4: `keep_before_origin_for_display` must follow resolved display element, not raw newline bytes (F1-F3).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let disp = Value::string("A\nB");
            set_string_text_properties_for_value(
                disp,
                vec![StringTextPropertyRun {
                    start: 1,
                    end: 2,
                    plist: Value::list(vec![sym("invisible"), Value::T]),
                }],
            );
            put_prop(eval, 1, 2, "display", disp);
            add_before_string(eval, 1, 1, Value::string("ZZ"));
        }),
        (8, 1),
        "F1: invisible newline in display string at FROM must not swallow before-string"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let when_nil = eval.eval_str("'(when nil . \"A\\nB\")").expect("when nil");
            put_prop(eval, 1, 2, "display", when_nil);
            add_before_string(eval, 1, 1, Value::string("ZZ"));
        }),
        (7, 1),
        "F2: false when display string at FROM must not swallow before-string"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let margin_nl = Value::list(vec![
                Value::list(vec![sym("margin"), sym("left-margin")]),
                Value::string("A\nB"),
            ]);
            put_prop(eval, 1, 2, "display", margin_nl);
            add_before_string(eval, 1, 1, Value::string("ZZ"));
        }),
        (6, 1),
        "F3: margin display string with newline at FROM must not swallow before-string"
    );
}

#[test]
fn window_text_pixel_size_from_rewind_f5_and_nits() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let run_case = |from: Option<i64>,
                    to: Option<i64>,
                    setup: &dyn Fn(&mut neovm_eval::emacs_core::eval::Context, BufferId)|
     -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        setup(&mut eval, buf_id);
        let res = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                from.map(Value::fixnum).unwrap_or(Value::NIL),
                to.map(Value::fixnum).unwrap_or(Value::NIL),
            ],
        )
        .expect("window-text-pixel-size");
        (
            res.cons_car().as_int().expect("width"),
            res.cons_cdr().as_int().expect("height"),
        )
    };
    let put_prop = |eval: &mut neovm_eval::emacs_core::eval::Context,
                    start: i64,
                    end: i64,
                    prop: &'static str,
                    val: Value| {
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            eval,
            Value::fixnum(start),
            Value::fixnum(end),
            Value::symbol(prop),
            val,
            Value::NIL,
        )
        .expect("put-text-property");
    };
    let add_ov = |eval: &mut neovm_eval::emacs_core::eval::Context,
                  start: i64,
                  end: i64,
                  props: &[(&'static str, Value)]| {
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(start), Value::fixnum(end)],
        )
        .expect("make-overlay");
        for &(k, v) in props {
            neovm_edit::emacs_core::buffer::builtin_overlay_put(eval, &[ov, Value::symbol(k), v])
                .expect("overlay-put");
        }
    };

    // F5 A1: mid-string newline in priority 1 before-string fails IT_POS_VALID_AFTER_MOVE_P,
    // so GNU move_it_to(FROM + 0) pops priority 2 "ZZ" too -> (5 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            add_ov(
                eval,
                1,
                1,
                &[
                    ("priority", Value::fixnum(1)),
                    ("before-string", Value::string("AB\nCD")),
                ],
            );
            add_ov(
                eval,
                1,
                1,
                &[
                    ("priority", Value::fixnum(2)),
                    ("before-string", Value::string("ZZ")),
                ],
            );
        }),
        (5, 1),
        "A1: mid-string newline pops subsequent overlay string"
    );

    // F5 A14: trailing newline in prio 1, mid-string newline in prio 2 pops prio 3 "ZZ" -> (5 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            add_ov(
                eval,
                1,
                1,
                &[
                    ("priority", Value::fixnum(1)),
                    ("before-string", Value::string("AB\n")),
                ],
            );
            add_ov(
                eval,
                1,
                1,
                &[
                    ("priority", Value::fixnum(2)),
                    ("before-string", Value::string("C\nDDDD")),
                ],
            );
            add_ov(
                eval,
                1,
                1,
                &[
                    ("priority", Value::fixnum(3)),
                    ("before-string", Value::string("ZZ")),
                ],
            );
        }),
        (5, 1),
        "A14: three-overlay mix pops trailing ZZ after mid-string newline"
    );

    // F5 A11: wrapping single-line before-string (>199 usable cols on 200-col TTY frame)
    // fails IT_POS_VALID_AFTER_MOVE_P -> popped before buffer text -> (5 . 1).
    for len in [200usize, 250usize] {
        assert_eq!(
            run_case(None, None, &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("a".repeat(len)))],
                );
            }),
            (5, 1),
            "A11: wrapping before-string (len={len}) at FROM"
        );
    }

    // F5 A9: display string with newline inside overlay before-string sets
    // string_from_display_prop_p = 1 -> move_it_to(FROM + 1) skips char 1 -> (4 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let q = Value::string("Q");
            set_string_text_properties_for_value(
                q,
                vec![StringTextPropertyRun {
                    start: 0,
                    end: 1,
                    plist: Value::list(vec![sym("display"), Value::string("AB\nCD")]),
                }],
            );
            add_ov(eval, 1, 1, &[("before-string", q)]);
        }),
        (4, 1),
        "A9: display-string newline inside before-string at FROM"
    );

    // F5 A17: mid-string newline in before-string at FROM + overlay display "Q" on 1..2 -> (4 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            add_ov(
                eval,
                1,
                2,
                &[
                    ("before-string", Value::string("AB\nCD")),
                    ("display", Value::string("Q")),
                ],
            );
        }),
        (4, 1),
        "A17: mid-string newline before-string + overlay display at FROM"
    );

    // F5 B8: mid-line FROM=2 with before-string "AB\nCD" + text-prop display "Q" -> (4 . 1).
    assert_eq!(
        run_case(Some(2), None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("xhello");
            put_prop(eval, 2, 3, "display", Value::string("Q"));
            add_ov(eval, 2, 2, &[("before-string", Value::string("AB\nCD"))]);
        }),
        (4, 1),
        "B8: mid-line FROM before-string newline + display Q"
    );

    // N1 H1: ((space :align-to 10) "A\nB") with before-string "ZZ" must see col 2 -> (14 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let spec = Value::list(vec![
                Value::list(vec![sym("space"), sym(":align-to"), Value::fixnum(10)]),
                Value::string("A\nB"),
            ]);
            put_prop(eval, 1, 2, "display", spec);
            add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
        }),
        (14, 1),
        "H1: space :align-to 10 after before-string ZZ"
    );

    // N2 J3/J4: 9 non-replacing (raise 0) specs before "A\nB" / "A\nBCDEFGH" + before-string "ZZ" -> (4 . 1).
    for disp_str in ["A\nB", "A\nBCDEFGH"] {
        assert_eq!(
            run_case(None, None, &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let mut items: Vec<Value> = (0..9)
                    .map(|_| Value::list(vec![sym("raise"), Value::fixnum(0)]))
                    .collect();
                items.push(Value::string(disp_str));
                put_prop(eval, 1, 2, "display", Value::list(items));
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            }),
            (4, 1),
            "J3/J4: long display list before newline string ({disp_str})"
        );
    }

    // N3 K1: overlay string runs BEFORE buffer display at FROM, so a side-effecting `when`
    // in the before-string that replaces pos 1's display with "Q" is observed -> (6 . 1).
    assert_eq!(
        run_case(None, None, &|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 1, 2, "display", Value::string("A\nB"));
            let when_spec = eval
                .eval_str("'(when (progn (setq buffer-invisibility-spec t) nil) . \"X\")")
                .expect("when spec");
            // Also verify direct `put-text-property` mutation in oracle test K1; here verify
            // overlay-first `when` ordering via `buffer-invisibility-spec` mutation:
            // before-string `when` enables invisibility for the `\n` in pos 1's display "A\nB",
            // so no rewind occurs: "Z" (1) + "AB" (2) + "ello" (4) = (7 . 1).
            let buf = eval.edit.buffers.get_mut(buf_id).unwrap();
            buf.set_buffer_local("buffer-invisibility-spec", Value::NIL);
            let disp = Value::string("A\nB");
            set_string_text_properties_for_value(
                disp,
                vec![StringTextPropertyRun {
                    start: 1,
                    end: 2,
                    plist: Value::list(vec![sym("invisible"), Value::T]),
                }],
            );
            put_prop(eval, 1, 2, "display", disp);
            let z = Value::string("Z");
            set_string_text_properties_for_value(
                z,
                vec![StringTextPropertyRun {
                    start: 0,
                    end: 1,
                    plist: Value::list(vec![sym("display"), when_spec]),
                }],
            );
            add_ov(eval, 1, 1, &[("before-string", z)]);
        }),
        (7, 1),
        "N3: overlay string when runs before buffer display at FROM"
    );
}

#[test]
fn window_text_pixel_size_display_before_invisible_and_tty_fringe() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let run_case =
        |setup: &dyn Fn(&mut neovm_eval::emacs_core::eval::Context, BufferId)| -> (i64, i64) {
            let (mut eval, selected_window) = pixel_size_tty_context();
            let buf_id = eval
                .edit
                .buffers
                .current_buffer()
                .expect("current buffer")
                .id();
            setup(&mut eval, buf_id);
            let res = builtin_window_text_pixel_size_ctx(
                &mut eval,
                &[Value::make_window(selected_window as u64)],
            )
            .expect("window-text-pixel-size");
            (
                res.cons_car().as_int().expect("width"),
                res.cons_cdr().as_int().expect("height"),
            )
        };
    let put_prop = |eval: &mut neovm_eval::emacs_core::eval::Context,
                    start: i64,
                    end: i64,
                    prop: &'static str,
                    val: Value| {
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            eval,
            Value::fixnum(start),
            Value::fixnum(end),
            Value::symbol(prop),
            val,
            Value::NIL,
        )
        .expect("put-text-property");
    };
    let add_ov = |eval: &mut neovm_eval::emacs_core::eval::Context,
                  start: i64,
                  end: i64,
                  props: &[(&'static str, Value)]| {
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(start), Value::fixnum(end)],
        )
        .expect("make-overlay");
        for &(k, v) in props {
            neovm_edit::emacs_core::buffer::builtin_overlay_put(eval, &[ov, Value::symbol(k), v])
                .expect("overlay-put");
        }
    };

    // E5: display runs before invisible (GNU it_props[], src/xdisp.c:1018-1019),
    // so a when-nil display spec that sets default-text-properties '(invisible t)
    // falls through to invisible at the SAME position -> hides "d", "e", "f" -> (3 . 1).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("abcdef");
            let when_spec = eval
                .eval_str(
                    "'(when (progn (setq default-text-properties '(invisible t)) nil) . \"Q\")",
                )
                .expect("when spec");
            put_prop(eval, 4, 5, "display", when_spec);
        }),
        (3, 1),
        "E5: when-nil display setting default-text-properties hides current char too"
    );

    // F5: replacing display beats invisible at the same position (including FROM rewind).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 1, 2, "invisible", Value::T);
            put_prop(eval, 1, 2, "display", Value::string("A\nB"));
            add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
        }),
        (4, 1),
        "F5: display A\\nB beats invisible t at FROM and rewinds ZZ"
    );

    // Replacing display beats invisible in mid-buffer (text-prop, overlay, partial overlap)
    // and in overlay strings.
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 2, 4, "invisible", Value::T);
            put_prop(eval, 2, 4, "display", Value::string("QQQQQ"));
        }),
        (8, 1),
        "display beats invisible (both text properties)"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            put_prop(eval, 2, 4, "display", Value::string("QQQ"));
            put_prop(eval, 2, 5, "invisible", Value::T);
        }),
        (5, 1),
        "display covers 2..4 while invisible hides 4..5"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("x");
            let s = Value::string("ab");
            set_string_text_properties_for_value(
                s,
                vec![StringTextPropertyRun {
                    start: 0,
                    end: 2,
                    plist: Value::list(vec![
                        sym("invisible"),
                        Value::T,
                        sym("display"),
                        Value::string("QQQQQ"),
                    ]),
                }],
            );
            add_ov(eval, 1, 1, &[("before-string", s)]);
        }),
        (6, 1),
        "overlay string display beats invisible at same char"
    );

    // F4: on a TTY frame, (left-fringe ...) / (right-fringe ...) advances directly
    // to run_end without pushing (GNU src/xdisp.c:6387-6402), skipping overlay strings
    // anchored at the start of the fringe run (while after-strings at run_end still show).
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let spec = Value::list(vec![
                Value::list(vec![sym("left-fringe"), sym("left-arrow")]),
                Value::string("A\nB"),
            ]);
            put_prop(eval, 1, 2, "display", spec);
            add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
        }),
        (4, 1),
        "F4: TTY fringe spec advances past pos 1 without showing before-string ZZ"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let spec = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
            put_prop(eval, 2, 3, "display", spec);
            add_ov(eval, 1, 2, &[("after-string", Value::string("ZZ"))]);
        }),
        (4, 1),
        "TTY fringe at pos 2 skips after-string anchored at pos 2"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let spec = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
            put_prop(eval, 2, 3, "display", spec);
            add_ov(eval, 2, 3, &[("after-string", Value::string("ZZ"))]);
        }),
        (6, 1),
        "TTY fringe at pos 2..3 still shows after-string anchored at pos 3"
    );
    assert_eq!(
        run_case(&|eval, buf_id| {
            eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
            let spec = Value::list(vec![
                Value::list(vec![sym("margin"), sym("left-margin")]),
                Value::string("M"),
            ]);
            put_prop(eval, 1, 2, "display", spec);
            add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
        }),
        (6, 1),
        "control: margin spec still shows before-string ZZ"
    );
}

#[test]
fn window_text_pixel_size_unified_tty_fringe_when_and_space_list() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let put_prop = |eval: &mut neovm_eval::emacs_core::eval::Context,
                    start: i64,
                    end: i64,
                    name: &'static str,
                    value: Value| {
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
            eval,
            Value::fixnum(start),
            Value::fixnum(end),
            sym(name),
            value,
            Value::NIL,
        )
        .expect("put-text-property");
    };
    let add_ov = |eval: &mut neovm_eval::emacs_core::eval::Context,
                  start: i64,
                  end: i64,
                  props: &[(&'static str, Value)]| {
        let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
            &mut eval.edit.buffers,
            &[Value::fixnum(start), Value::fixnum(end)],
        )
        .expect("make-overlay");
        for &(k, v) in props {
            neovm_edit::emacs_core::buffer::builtin_overlay_put(eval, &[ov, sym(k), v])
                .expect("overlay-put");
        }
    };
    let run_case = |setup: &dyn Fn(&mut neovm_eval::emacs_core::eval::Context, BufferId),
                    from: Value,
                    to: Value|
     -> (i64, i64) {
        let (mut eval, selected_window) = pixel_size_tty_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        setup(&mut eval, buf_id);
        let result = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[Value::make_window(selected_window as u64), from, to],
        )
        .expect("window-text-pixel-size");
        (
            result.cons_car().as_int().expect("width"),
            result.cons_cdr().as_int().expect("height"),
        )
    };

    let fboundp_car = Value::list(vec![
        sym("fboundp"),
        Value::list(vec![sym("quote"), sym("car")]),
    ]);
    let fboundp_missing = Value::list(vec![
        sym("fboundp"),
        Value::list(vec![sym("quote"), sym("no-such-fn-n5g-xyz")]),
    ]);
    let left_fringe = Value::list(vec![sym("left-fringe"), sym("left-arrow")]);
    let space_w2 = Value::list(vec![sym("space"), sym(":width"), Value::fixnum(2)]);
    let space_align5 = Value::list(vec![sym("space"), sym(":align-to"), Value::fixnum(5)]);

    // MEDIUM-1: Lisp-evaluated `when` before TTY fringe skips scan-anchored overlay strings.
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let spec = Value::list(vec![
                    sym("when"),
                    fboundp_car,
                    sym("left-fringe"),
                    sym("left-arrow"),
                ]);
                put_prop(eval, 1, 2, "display", spec);
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (4, 1),
        "MEDIUM-1: Lisp-evaluated when true -> TTY fringe skips before-string ZZ"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let spec = Value::list(vec![
                    sym("when"),
                    fboundp_missing,
                    sym("left-fringe"),
                    sym("left-arrow"),
                ]);
                put_prop(eval, 1, 2, "display", spec);
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (7, 1),
        "MEDIUM-1 control: Lisp-evaluated when nil keeps before-string ZZ and covered char"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let spec = Value::list(vec![
                    sym("disable-eval"),
                    Value::list(vec![
                        sym("when"),
                        fboundp_car,
                        sym("left-fringe"),
                        sym("left-arrow"),
                    ]),
                ]);
                put_prop(eval, 1, 2, "display", spec);
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (7, 1),
        "MEDIUM-1 control: disable-eval blocks non-t when form"
    );

    // MEDIUM-2: `(space ...)` (and margin space) does not set `string_from_display_prop_p`,
    // so a later TTY `(left-fringe ...)` in the same list/vector still advances `*position`,
    // skipping scan-anchored overlay strings while keeping the stretch element.
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (6, 1),
        "MEDIUM-2: ((space :width 2) (left-fringe left-arrow)) keeps space and skips ZZ at pos 1"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::vector(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (6, 1),
        "MEDIUM-2: vector [(space :width 2) (left-fringe left-arrow)] matches list"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::list(vec![left_fringe, space_w2]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (4, 1),
        "fringe before space: fringe replaces first and ignores later space"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::list(vec![Value::string("A"), left_fringe]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (7, 1),
        "Text before fringe sets string_from_display_prop_p so fringe does NOT run"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let margin_str = Value::list(vec![
                    Value::list(vec![sym("margin"), sym("left-margin")]),
                    Value::string("M"),
                ]);
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::list(vec![margin_str, left_fringe]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (6, 1),
        "margin string before fringe sets string_from_display_prop_p so ZZ stays"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                let margin_space = Value::list(vec![
                    Value::list(vec![sym("margin"), sym("left-margin")]),
                    space_w2,
                ]);
                put_prop(
                    eval,
                    1,
                    2,
                    "display",
                    Value::list(vec![margin_space, left_fringe]),
                );
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (4, 1),
        "margin space before fringe does not set string_from_display_prop_p so fringe skips ZZ"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(eval, 1, 2, "display", space_align5);
                add_ov(eval, 1, 1, &[("before-string", Value::string("ZZ"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (9, 1),
        "space :align-to 5 after before-string ZZ aligns from live column 2 -> total 9"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    2,
                    3,
                    "display",
                    Value::list(vec![space_align5, left_fringe]),
                );
                add_ov(eval, 3, 3, &[("before-string", Value::string("XX"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (8, 1),
        "((space :align-to 5) (left-fringe ...)) loads run_end overlay XX before stretch -> 8"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                put_prop(
                    eval,
                    2,
                    3,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 3, 3, &[("before-string", Value::string("A\nBB"))]);
            },
            Value::NIL,
            Value::NIL,
        ),
        (7, 2),
        "((space :width 2) (left-fringe ...)) loads multiline run_end overlay before stretch -> (7, 2)"
    );

    // Spanning-FROM and ending-at-FROM non-consumed tty_fringe_direct_advance runs
    // must keep `before_origin` active while `scan < FROM`, so neither the stretch
    // nor `run_end` overlay strings leak into the measured output.
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                put_prop(
                    eval,
                    2,
                    5,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
            },
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 1),
        "spanning-FROM 2..5 (FROM=3, no ov): pre-FROM stretch stays in prefix"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                put_prop(
                    eval,
                    2,
                    5,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 5, 5, &[("before-string", Value::string("ZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 1),
        "spanning-FROM 2..5 (FROM=3, ov5 ZZ): pre-FROM stretch + run_end ov stay in prefix"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                put_prop(
                    eval,
                    2,
                    5,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 5, 5, &[("before-string", Value::string("A\nBB"))]);
            },
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 1),
        "spanning-FROM 2..5 (FROM=3, multiline ov5): stays in prefix, height=1"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                put_prop(
                    eval,
                    2,
                    8,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 8, 8, &[("before-string", Value::string("ZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
        ),
        (0, 1),
        "spanning-FROM 2..8 to EOB (FROM=3, ov8 ZZ): stays in prefix -> (0, 1)"
    );
    assert_eq!(
        run_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                put_prop(
                    eval,
                    2,
                    3,
                    "display",
                    Value::list(vec![space_w2, left_fringe]),
                );
                add_ov(eval, 3, 3, &[("before-string", Value::string("ZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
        ),
        (5, 1),
        "ending-at-FROM 2..3 (FROM=3, ov3 ZZ): pre-FROM stretch + ov3 stay in prefix -> (5, 1)"
    );
}

fn pixel_size_tty_80_context() -> (Context, i64) {
    let mut eval = crate::test_utils::xdisp_test_upper_layer_helpers::interactive_context(|| {
        neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime())
    });
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("xdisp-xlimit-rewind-80", 80, 24, buf_id);
    {
        let frame = eval.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.char_width = 1.0;
        frame.char_height = 1.0;
        frame.font_pixel_size = 1.0;
        frame.set_window_system(None);
    }
    let selected_window = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window
        .0 as i64;
    (eval, selected_window)
}

fn run_x_limit_rewind_tty_case(
    setup: &dyn Fn(&mut neovm_eval::emacs_core::eval::Context, BufferId),
    from: Value,
    to: Value,
    x_limit: Value,
    y_limit: Value,
) -> (i64, i64) {
    let (mut eval, selected_window) = pixel_size_tty_80_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    setup(&mut eval, buf_id);
    let result = builtin_window_text_pixel_size_ctx(
        &mut eval,
        &[
            Value::make_window(selected_window as u64),
            from,
            to,
            x_limit,
            y_limit,
        ],
    )
    .expect("window-text-pixel-size");
    (
        result.cons_car().as_int().expect("width"),
        result.cons_cdr().as_int().expect("height"),
    )
}

fn x_limit_put_prop(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    start: i64,
    end: i64,
    name: &'static str,
    value: Value,
) {
    neovm_edit::emacs_core::textprop::builtin_put_text_property_5(
        eval,
        Value::fixnum(start),
        Value::fixnum(end),
        Value::symbol(name),
        value,
        Value::NIL,
    )
    .expect("put-text-property");
}

fn x_limit_add_ov(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    start: i64,
    end: i64,
    props: &[(&'static str, Value)],
) {
    let ov = neovm_edit::emacs_core::buffer::builtin_make_overlay(
        &mut eval.edit.buffers,
        &[Value::fixnum(start), Value::fixnum(end)],
    )
    .expect("make-overlay");
    for &(k, v) in props {
        neovm_edit::emacs_core::buffer::builtin_overlay_put(eval, &[ov, Value::symbol(k), v])
            .expect("overlay-put");
    }
}

#[test]
fn window_text_pixel_size_x_limit_overlay_at_from_rewinds_at_body_edge() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let space_fringe = Value::list(vec![
        Value::list(vec![sym("space"), sym(":width"), Value::fixnum(2)]),
        Value::list(vec![sym("left-fringe"), sym("left-arrow")]),
    ]);

    // N5-g LOW-1: 3..4 space+fringe, ov4 "ZZZZ", FROM=3, X-LIMIT=4 -> GNU (4 . 3).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", space_fringe);
                x_limit_add_ov(eval, 4, 4, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for 3..4 space+fringe ov4 ZZZZ FROM=3 X-LIMIT=4"
    );
    // TO=4 variant -> GNU (4 . 2).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", space_fringe);
                x_limit_add_ov(eval, 4, 4, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::fixnum(4),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for 3..4 space+fringe ov4 ZZZZ FROM=3 TO=4 X-LIMIT=4"
    );
    // BEGV space+fringe variant -> GNU (3 . 4).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_put_prop(eval, 1, 2, "display", space_fringe);
                x_limit_add_ov(eval, 2, 2, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 4),
        "GNU: (3 . 4) for 1..2 space+fringe ov2 ZZZZ FROM=1 X-LIMIT=3"
    );
    // Plain mid-line overlay at FROM=3 -> GNU (4 . 3) and TO=4 -> GNU (4 . 2).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(eval, 3, 3, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for plain ov3 ZZZZ FROM=3 X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(eval, 3, 3, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::fixnum(4),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for plain ov3 ZZZZ FROM=3 TO=4 X-LIMIT=4"
    );
    // Plain BEGV overlay at FROM=1 -> GNU (3 . 3).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_add_ov(eval, 1, 1, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 3),
        "GNU: (3 . 3) for plain ov1 ZZZZ FROM=1 X-LIMIT=3"
    );
    // Multi-overlay at mid-line FROM=3 (F1): earlier overlay ends in `\n`
    // (calling reset_after_from_rewind(false) and clearing before_origin()),
    // then next overlay "ZZZZZ" must run with RewindBreakProbe active so its
    // X-LIMIT=4 soft-wrap does not trigger a spurious MidOverlayString reset.
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(1)),
                        ("before-string", Value::string("A\n")),
                    ],
                );
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(2)),
                        ("before-string", Value::string("ZZZZZ")),
                    ],
                );
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for multi-overlay o1=A\\n + o2=ZZZZZ at FROM=3 X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(1)),
                        ("before-string", Value::string("A\n")),
                    ],
                );
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(2)),
                        ("before-string", Value::string("ZZZZZ")),
                    ],
                );
            },
            Value::fixnum(3),
            Value::fixnum(4),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for multi-overlay o1=A\\n + o2=ZZZZZ at FROM=3 TO=4 X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(eval, 1, 3, &[("after-string", Value::string("A\n"))]);
                x_limit_add_ov(eval, 3, 3, &[("before-string", Value::string("ZZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for after-string A\\n + before-string ZZZZZ at FROM=3 X-LIMIT=4"
    );
    // Multi-overlay control: o1="A\n" + o2=85*'Z' MUST still rewind at body_edge=79 -> GNU (4 . 2).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(1)),
                        ("before-string", Value::string("A\n")),
                    ],
                );
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[
                        ("priority", Value::fixnum(2)),
                        ("before-string", Value::string("Z".repeat(85))),
                    ],
                );
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) control — multi-overlay o1=A\\n + o2=85*Z at FROM=3 X-LIMIT=4 still rewinds"
    );
}

#[test]
fn window_text_pixel_size_x_limit_display_string_at_from_rewinds_at_body_edge() {
    crate::test_utils::init_test_tracing();
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", Value::string("ZZZZ"));
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for display string ZZZZ at FROM=3 X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_put_prop(eval, 1, 2, "display", Value::string("ZZZZ"));
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(3),
            Value::NIL,
        ),
        (3, 3),
        "GNU: (3 . 3) for display string ZZZZ at FROM=1 X-LIMIT=3"
    );
}

#[test]
fn window_text_pixel_size_x_limit_plain_prefix_switches_edge_at_origin() {
    crate::test_utils::init_test_tracing();
    // Prefix (5 cols) > X-LIMIT (4) stays on row 1 during rewind, then wraps at X-LIMIT=4.
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit
                    .buffers
                    .get_mut(buf_id)
                    .unwrap()
                    .insert("abcdefghij");
            },
            Value::fixnum(6),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for plain prefix > X-LIMIT (abcdefghij FROM=6 X-LIMIT=4)"
    );
    // TO=7 variant -> GNU (4 . 2).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit
                    .buffers
                    .get_mut(buf_id)
                    .unwrap()
                    .insert("abcdefghij");
            },
            Value::fixnum(6),
            Value::fixnum(7),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for plain prefix > X-LIMIT TO=7 (abcdefghij FROM=6 TO=7 X-LIMIT=4)"
    );
    // Exact origin switch proof on 80-col TTY (body_edge = 79):
    // 1. 82 'a's wraps against body_edge=79 before origin (landing at origin_x=3 on row 2),
    //    then switches to X-LIMIT=4 at origin for "bcdef":
    //    - TO=85 ("bc"): row 1 = 3 + 'b' (4), row 2 = 'c' (1) -> (4 . 2)
    //      (wrapping prefix at X-LIMIT=4 would give origin_x=2 -> (2 . 1)).
    //    - TO=nil ("bcdef"): row 1 = 3 + 'b' (4), row 2 = "cdef" (4) -> (4 . 2)
    //      (no pre-origin wrap would give origin_x=82 -> 3 rows (4 . 3)).
    // 2. 85 'a's wraps against body_edge=79 before origin (origin_x=6 > X-LIMIT=4),
    //    then switches to X-LIMIT=4 at origin for "bcdef" -> (4 . 3).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                let s = format!("{}bcdef", "a".repeat(82));
                eval.edit.buffers.get_mut(buf_id).unwrap().insert(&s);
            },
            Value::fixnum(83),
            Value::fixnum(85),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for wrap before origin (82 a's at body_edge=79 -> col 3) + TO=85 at X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                let s = format!("{}bcdef", "a".repeat(82));
                eval.edit.buffers.get_mut(buf_id).unwrap().insert(&s);
            },
            Value::fixnum(83),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) for wrap before origin (82 a's at body_edge=79 -> col 3) + wider-than-X-LIMIT bcdef"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                let s = format!("{}bcdef", "a".repeat(85));
                eval.edit.buffers.get_mut(buf_id).unwrap().insert(&s);
            },
            Value::fixnum(86),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 3),
        "GNU: (4 . 3) for wrap before origin (85 a's at body_edge=79 -> col 6) + wider-than-X-LIMIT run after origin"
    );
}

#[test]
fn window_text_pixel_size_x_limit_truncate_prefix_clamps_before_origin_sub() {
    crate::test_utils::init_test_tracing();
    // GNU clamps x <= max_x (4) before subtracting start_x (5) -> (-1 . 1).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit
                    .buffers
                    .get_mut(buf_id)
                    .unwrap()
                    .insert("abcdefghij");
                eval.set_variable("truncate-lines", Value::T);
            },
            Value::fixnum(6),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (-1, 1),
        "GNU: (-1 . 1) for truncate-lines prefix > X-LIMIT (abcdefghij FROM=6 X-LIMIT=4)"
    );
    // N3: FROM == TO with origin_x >= X-LIMIT: wrapping -> (4 . 1), truncating -> (-1 . 1).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit
                    .buffers
                    .get_mut(buf_id)
                    .unwrap()
                    .insert("abcdefghij");
            },
            Value::fixnum(6),
            Value::fixnum(6),
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 1),
        "GNU: (4 . 1) for N3 FROM==TO=6 wrapping X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit
                    .buffers
                    .get_mut(buf_id)
                    .unwrap()
                    .insert("abcdefghij");
                eval.set_variable("truncate-lines", Value::T);
            },
            Value::fixnum(6),
            Value::fixnum(6),
            Value::fixnum(4),
            Value::NIL,
        ),
        (-1, 1),
        "GNU: (-1 . 1) for N3 FROM==TO=6 truncating X-LIMIT=4"
    );
}

#[test]
fn window_text_pixel_size_x_limit_from_rewind_controls_and_single_pass() {
    crate::test_utils::init_test_tracing();
    let sym = Value::symbol;
    let space_fringe = Value::list(vec![
        Value::list(vec![sym("space"), sym(":width"), Value::fixnum(2)]),
        Value::list(vec![sym("left-fringe"), sym("left-arrow")]),
    ]);

    // Controls: 85 'Z's wraps past body_edge=79 and still triggers FROM-rewind under
    // X-LIMIT=4, X-LIMIT=100, and X-LIMIT=t.
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_add_ov(
                    eval,
                    3,
                    3,
                    &[("before-string", Value::string("Z".repeat(85)))],
                );
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 2),
        "GNU: (4 . 2) control — 85 Z's ov at FROM=3 wraps body_edge=79 and resets under X-LIMIT=4"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("Z".repeat(85)))],
                );
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(100),
            Value::NIL,
        ),
        (5, 1),
        "GNU: (5 . 1) control — 85 Z's ov at BEGV wraps body_edge=79 under X-LIMIT=100 (without rewind: (90 . 1))"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("Z".repeat(85)))],
                );
            },
            Value::fixnum(1),
            Value::NIL,
            Value::T,
            Value::NIL,
        ),
        (5, 1),
        "GNU: (5 . 1) control — 85 Z's ov at BEGV wraps body_edge=79 under X-LIMIT=t (without rewind: (90 . 1))"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", Value::string("Z".repeat(85)));
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 1),
        "GNU: (4 . 1) control — 85 Z's display string at FROM=3 wraps body_edge=79 and resets"
    );
    // Explicit newline in run_end overlay still triggers FROM-rewind.
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", space_fringe);
                x_limit_add_ov(eval, 4, 4, &[("before-string", Value::string("A\nZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::NIL,
        ),
        (4, 1),
        "GNU: (4 . 1) control — A\\nZZZZ run_end ov still triggers FROM-rewind"
    );
    // Y-LIMIT + X-LIMIT combinations (with and without rewind breaks).
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", space_fringe);
                x_limit_add_ov(eval, 4, 4, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::fixnum(1),
        ),
        (4, 1),
        "GNU: (4 . 1) control — LOW-1 with X-LIMIT=4 Y-LIMIT=1"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("abhello");
                x_limit_put_prop(eval, 3, 4, "display", space_fringe);
                x_limit_add_ov(eval, 4, 4, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
            Value::NIL,
            Value::fixnum(4),
            Value::fixnum(2),
        ),
        (4, 2),
        "GNU: (4 . 2) control — LOW-1 with X-LIMIT=4 Y-LIMIT=2"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("ab");
                x_limit_add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("Z".repeat(85)))],
                );
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(10),
            Value::fixnum(1),
        ),
        (2, 1),
        "GNU: (2 . 1) control — BEGV 85 Z's ov with X-LIMIT=10 Y-LIMIT=1 still rewinds"
    );
    assert_eq!(
        run_x_limit_rewind_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("ab");
                x_limit_add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("123456789012345\nBB"))],
                );
            },
            Value::fixnum(1),
            Value::NIL,
            Value::fixnum(10),
            Value::fixnum(1),
        ),
        (2, 1),
        "GNU: (2 . 1) control — BEGV multiline ov with X-LIMIT=10 Y-LIMIT=1 still rewinds"
    );

    // Single-pass proof: an overlay string carrying a Lisp-evaluated `(when ...)` display
    // spec at FROM under X-LIMIT=3 is evaluated exactly ONCE (RewindBreakProbe runs in
    // lockstep in the single walk rather than re-walking the overlay string).
    {
        let (mut eval, selected_window) = pixel_size_tty_80_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
        eval.eval_str(
            r#"(progn
                 (setq neomacs--xlimit-eval-count 0)
                 (let ((s (copy-sequence "x"))
                       (ov (make-overlay 1 1)))
                   (put-text-property
                    0 1 'display
                    '(when (progn (setq neomacs--xlimit-eval-count
                                        (1+ neomacs--xlimit-eval-count))
                                  t)
                       . "ZZZZ")
                    s)
                   (overlay-put ov 'before-string s)))"#,
        )
        .expect("install counting overlay");
        let result = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(3),
            ],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                result.cons_car().as_int().expect("width"),
                result.cons_cdr().as_int().expect("height"),
            ),
            (3, 3),
            "GNU: (3 . 3) for single-pass counting overlay at FROM=1 X-LIMIT=3"
        );
        let count = eval
            .eval_str("neomacs--xlimit-eval-count")
            .expect("read count")
            .as_int()
            .expect("fixnum count");
        assert_eq!(
            count, 1,
            "RewindBreakProbe must evaluate Lisp overlay display spec in a single pass (got {count})"
        );
    }

    // F4: Single-pass proof for a buffer `display` `(when ... . "ZZZZ")` at BEGV under X-LIMIT=3.
    {
        let (mut eval, selected_window) = pixel_size_tty_80_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
        eval.eval_str(
            r#"(progn
                 (setq neomacs--xlimit-buf-eval-count 0)
                 (put-text-property
                  1 2 'display
                  '(when (progn (setq neomacs--xlimit-buf-eval-count
                                      (1+ neomacs--xlimit-buf-eval-count))
                                t)
                     . "ZZZZ")))"#,
        )
        .expect("install counting buffer display");
        let result = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(3),
            ],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                result.cons_car().as_int().expect("width"),
                result.cons_cdr().as_int().expect("height"),
            ),
            (3, 3),
            "GNU: (3 . 3) for single-pass counting buffer display at FROM=1 X-LIMIT=3"
        );
        let count = eval
            .eval_str("neomacs--xlimit-buf-eval-count")
            .expect("read count")
            .as_int()
            .expect("fixnum count");
        assert_eq!(
            count, 1,
            "RewindBreakProbe must evaluate buffer display spec in a single pass (got {count})"
        );
    }

    // F4: Single-pass proof for a frozen `y_limit_stop` overlay walk where `RewindBreakProbe`
    // continues scanning a later `(when ... . "A\nBB")` span past column 10 under X-LIMIT=10, Y-LIMIT=1.
    {
        let (mut eval, selected_window) = pixel_size_tty_80_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit.buffers.get_mut(buf_id).unwrap().insert("ab");
        eval.eval_str(
            r#"(progn
                 (setq neomacs--xlimit-ylim-eval-count 0)
                 (let ((s (copy-sequence "123456789012x"))
                       (ov (make-overlay 1 1)))
                   (put-text-property
                    12 13 'display
                    '(when (progn (setq neomacs--xlimit-ylim-eval-count
                                        (1+ neomacs--xlimit-ylim-eval-count))
                                  t)
                       . "A\nBB")
                    s)
                   (overlay-put ov 'before-string s)))"#,
        )
        .expect("install counting frozen y_limit overlay");
        let result = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(10),
                Value::fixnum(1),
            ],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                result.cons_car().as_int().expect("width"),
                result.cons_cdr().as_int().expect("height"),
            ),
            (1, 1),
            "GNU: (1 . 1) for frozen y_limit_stop overlay with late nested display (when ... . \"A\\nBB\") (string_from_display_prop_p == 1)"
        );
        let count = eval
            .eval_str("neomacs--xlimit-ylim-eval-count")
            .expect("read count")
            .as_int()
            .expect("fixnum count");
        assert_eq!(
            count, 1,
            "Frozen y_limit_stop probe continuation must evaluate late (when ...) once (got {count})"
        );
    }
    // Companion F4 check where the `\n` lives in the overlay string itself after `(when ... . "A")`:
    // GNU returns `(2 . 1)` (`MidOverlayString`), and `RewindBreakProbe` evaluates `(when ...)` once.
    {
        let (mut eval, selected_window) = pixel_size_tty_80_context();
        let buf_id = eval
            .edit
            .buffers
            .current_buffer()
            .expect("current buffer")
            .id();
        eval.edit.buffers.get_mut(buf_id).unwrap().insert("ab");
        eval.eval_str(
            r#"(progn
                 (setq neomacs--xlimit-ylim2-eval-count 0)
                 (let ((s (copy-sequence "123456789012x\nBB"))
                       (ov (make-overlay 1 1)))
                   (put-text-property
                    12 13 'display
                    '(when (progn (setq neomacs--xlimit-ylim2-eval-count
                                        (1+ neomacs--xlimit-ylim2-eval-count))
                                  t)
                       . "A")
                    s)
                   (overlay-put ov 'before-string s)))"#,
        )
        .expect("install counting frozen y_limit overlay with outer newline");
        let result = builtin_window_text_pixel_size_ctx(
            &mut eval,
            &[
                Value::make_window(selected_window as u64),
                Value::fixnum(1),
                Value::NIL,
                Value::fixnum(10),
                Value::fixnum(1),
            ],
        )
        .expect("window-text-pixel-size");
        assert_eq!(
            (
                result.cons_car().as_int().expect("width"),
                result.cons_cdr().as_int().expect("height"),
            ),
            (2, 1),
            "GNU: (2 . 1) for frozen y_limit_stop overlay with outer \\n after (when ... . \"A\")"
        );
        let count = eval
            .eval_str("neomacs--xlimit-ylim2-eval-count")
            .expect("read count")
            .as_int()
            .expect("fixnum count");
        assert_eq!(
            count, 1,
            "Frozen y_limit_stop outer-newline probe must evaluate (when ...) once (got {count})"
        );
    }

    // F5: `buffer-text-pixel-size` forwards `rewind_edge: body_edge` (matching GNU `Fbuffer_text_pixel_size`).
    let run_buffer_pixel_size_tty_case =
        |setup: &dyn Fn(&mut Context, BufferId), x_limit: Value| -> (i64, i64) {
            let (mut eval, selected_window) = pixel_size_tty_80_context();
            let buf_id = eval
                .edit
                .buffers
                .current_buffer()
                .expect("current buffer")
                .id();
            setup(&mut eval, buf_id);
            let result = builtin_buffer_text_pixel_size(
                &mut eval,
                &[
                    Value::NIL,
                    Value::make_window(selected_window as u64),
                    x_limit,
                ],
            )
            .expect("buffer-text-pixel-size");
            (
                result.cons_car().as_int().expect("width"),
                result.cons_cdr().as_int().expect("height"),
            )
        };
    assert_eq!(
        run_buffer_pixel_size_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_add_ov(eval, 1, 1, &[("before-string", Value::string("ZZZZ"))]);
            },
            Value::fixnum(3),
        ),
        (3, 3),
        "GNU: (3 . 3) for buffer-text-pixel-size BEGV ov ZZZZ X-LIMIT=3"
    );
    assert_eq!(
        run_buffer_pixel_size_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_put_prop(eval, 1, 2, "display", Value::string("ZZZZ"));
            },
            Value::fixnum(3),
        ),
        (3, 3),
        "GNU: (3 . 3) for buffer-text-pixel-size BEGV display ZZZZ X-LIMIT=3"
    );
    assert_eq!(
        run_buffer_pixel_size_tty_case(
            &|eval, buf_id| {
                eval.edit.buffers.get_mut(buf_id).unwrap().insert("hello");
                x_limit_add_ov(
                    eval,
                    1,
                    1,
                    &[("before-string", Value::string("Z".repeat(85)))],
                );
            },
            Value::fixnum(4),
        ),
        (4, 2),
        "GNU: (4 . 2) control — buffer-text-pixel-size BEGV 85 Z's ov X-LIMIT=4 still rewinds"
    );
}

#[cfg(test)]
#[path = "mode_line_min_width_boundary_test.rs"]
mod mode_line_min_width_boundary_test;

#[path = "window_text_chrome_test.rs"]
mod window_text_chrome_test;

#[test]
fn frame_snapshot_display_debug_skips_forced_redisplay() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let mut eval = interactive_context();
    let redisplay_calls = Arc::new(AtomicUsize::new(0));
    let redisplay_calls_cb = Arc::clone(&redisplay_calls);
    eval.redisplay_fn = Some(neovm_eval::emacs_core::eval::redisplay_painting(
        move |_eval| {
            redisplay_calls_cb.fetch_add(1, Ordering::SeqCst);
        },
    ));
    eval.frame_snapshot_fn = Some(Box::new(|_eval, req| Ok(format!("{:?}", req.format))));

    // `'display-debug` must capture live state without forcing a fresh redisplay.
    let debug_val =
        builtin_neomacs_frame_snapshot(&mut eval, &[Value::NIL, Value::symbol("display-debug")])
            .expect("display-debug snapshot");
    assert_eq!(debug_val.as_utf8_str(), Some("DisplayDebug"));
    assert_eq!(
        redisplay_calls.load(Ordering::SeqCst),
        0,
        "'display-debug must not force redisplay before capturing state"
    );

    // Control: unknown formats are still rejected.
    let err =
        builtin_neomacs_frame_snapshot(&mut eval, &[Value::NIL, Value::symbol("not-a-format")])
            .unwrap_err();
    match err.into_kind() {
        FlowKind::Signal(sig) => assert_eq!(sig.symbol_name(), "error"),
        other => panic!("expected error signal, got {:?}", other),
    }
}

#[test]
fn posn_at_x_y_reports_display_string_object_and_charpos_only_in_text_area() {
    use crate::window::{
        DisplayPointRole, DisplayPointSnapshot, DisplayRowSnapshot, PresentedDisplayStringGlyph,
        PresentedWindowDisplayStrings, WindowDisplaySnapshot,
    };

    let _legacy_extent = PosnExtentFixtureGuard::set(crate::window::PosnObjectExtentMode::Off);
    let mut eval = interactive_context();
    let buf_id = eval
        .edit
        .buffers
        .current_buffer()
        .expect("current buffer")
        .id();
    let fid = eval
        .frame_manager_mut()
        .create_frame("xdisp-posn-display-str", 160, 64, buf_id);
    let wid = eval.frame_manager().get(fid).unwrap().selected_window;
    let orig = Value::string("WXYZ");
    let shared = unsafe { eval.share_values(&[orig]) }.expect("share display string");
    let display_strings = PresentedWindowDisplayStrings::new(
        shared,
        vec![
            PresentedDisplayStringGlyph {
                row: 0,
                x: 8,
                col: 1,
                buffer_pos: LispCharPos1::new(2),
                string_index: 0,
                charpos: 0,
            },
            PresentedDisplayStringGlyph {
                row: 0,
                x: 16,
                col: 2,
                buffer_pos: LispCharPos1::new(2),
                string_index: 0,
                charpos: 1,
            },
        ],
    );
    let mut snapshot = WindowDisplaySnapshot {
        window_id: wid,
        text_area_left_offset: 8,
        display_strings,
        rows: vec![DisplayRowSnapshot {
            row: 0,
            y: 0,
            height: 16,
            extra_line_spacing: 0,
            start_x: 0,
            start_col: 0,
            end_x: 32,
            end_col: 4,
            start_buffer_pos: Some(LispCharPos1::new(1)),
            end_buffer_pos: Some(LispCharPos1::new(4)),
            ..Default::default()
        }],
        points: vec![
            DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(1),
                x: 0,
                y: 0,
                width: 8,
                height: 16,
                row: 0,
                col: 0,
            },
            DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(2),
                x: 8,
                y: 0,
                width: 8,
                height: 16,
                row: 0,
                col: 1,
            },
            DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(2),
                x: 16,
                y: 0,
                width: 8,
                height: 16,
                row: 0,
                col: 2,
            },
            DisplayPointSnapshot {
                role: DisplayPointRole::Glyph,
                buffer_pos: LispCharPos1::new(4),
                x: 24,
                y: 0,
                width: 8,
                height: 16,
                row: 0,
                col: 3,
            },
        ],
        ..Default::default()
    };
    snapshot.window_id = wid;
    eval.frame_manager_mut()
        .get_mut(fid)
        .unwrap()
        .commit_redisplay_cache_for_test(vec![snapshot]);

    // Click on second glyph 'X' of "WXYZ": slot 4 must be `(orig . 1)` with `eq` identity.
    let posn_x = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(18),
            Value::fixnum(4),
            Value::make_window(wid.0),
        ],
    )
    .expect("posn-at-x-y on X");
    let parts = neovm_value::value::list_to_vec(&posn_x).expect("posn list");
    assert!(
        parts[4].is_cons(),
        "expected (STRING . CHARPOS), got {:?}",
        parts[4]
    );
    assert_eq!(
        parts[4].cons_car(),
        orig,
        "must preserve Lisp `eq` string object"
    );
    assert_eq!(parts[4].cons_cdr().as_fixnum(), Some(1));
    assert_eq!(parts[6].cons_car().as_fixnum(), Some(2));
    assert_eq!(parts[8].cons_car().as_fixnum(), Some(2));
    assert_eq!(parts[9].cons_car().as_fixnum(), Some(8));

    // Click on ordinary buffer character 'a': slot 4 must be nil.
    let posn_a = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(2),
            Value::fixnum(4),
            Value::make_window(wid.0),
        ],
    )
    .expect("posn-at-x-y on a");
    let parts_a = neovm_value::value::list_to_vec(&posn_a).expect("posn list");
    assert!(parts_a[4].is_nil());

    // Click in left fringe (WHOLE = t, x = 1): slot 4 must stay nil per GNU keyboard.c:6022.
    let posn_fringe = builtin_posn_at_x_y(
        &mut eval,
        &[
            Value::fixnum(1),
            Value::fixnum(4),
            Value::make_window(wid.0),
            Value::T,
        ],
    )
    .expect("posn-at-x-y on left-fringe");
    let parts_f = neovm_value::value::list_to_vec(&posn_fringe).expect("posn list");
    assert!(parts_f[4].is_nil());
}
