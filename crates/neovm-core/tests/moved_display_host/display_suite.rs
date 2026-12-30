//! Shared display-crate prelude and fixtures for the re-homed host tests.
//!
//! The glob re-export mirrors the old `display::display` parent module, so a
//! moved file's `use super::*` and its `super::super::builtin_x_popup_menu`
//! spellings resolve exactly as they did in display.

pub use crate::window::FrameParam;
pub use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
pub use neovm_core::emacs_core::display::*;
pub use neovm_core::emacs_core::window_cmds::builtin_x_create_frame;
pub use neovm_core::emacs_core::xfaces::{
    builtin_xw_color_defined_p_ctx, builtin_xw_color_values_ctx,
};
pub use neovm_display::test_utils::window_cmds_host::{
    RecordingDisplayHost, due_gnu_timer, remapped_mono_font_metrics, resolved_frame_font,
};
pub use neovm_eval::emacs_core::eval::FontPxProbeResult;
pub use neovm_system::emacs_core::timer::TimerContextExt;

pub use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, PopupMenuRequest,
};
pub use neovm_value::error::{EvalResult, Flow, FlowKind, FlowResultExt as _};
pub use neovm_value::intern::intern;
pub use neovm_value::value::{Value, list_to_vec};
pub use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct RecordingPopupHost {
    shown: Arc<Mutex<Vec<PopupMenuRequest>>>,
    hidden: Arc<Mutex<usize>>,
}

impl DisplayHost for RecordingPopupHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn show_popup_menu(&mut self, menu: PopupMenuRequest) -> Result<(), String> {
        self.shown.lock().unwrap().push(menu);
        Ok(())
    }

    fn hide_popup_menu(
        &mut self,
        _token: neomacs_display_protocol::menu::MenuToken,
    ) -> Result<(), String> {
        *self.hidden.lock().unwrap() += 1;
        Ok(())
    }
}

/// Select a new frame of 100 columns on a terminal.
pub fn select_terminal_frame(eval: &mut Context) -> crate::window::FrameId {
    let scratch = eval.edit.buffers.create_buffer("*scratch*");
    let frame = eval
        .frame_manager_mut()
        .create_frame("terminal", 800, 600, scratch);
    eval.frame_manager_mut().select_frame(frame);
    frame
}

/// Select a new frame of a window system.
pub fn select_gui_frame(eval: &mut Context) -> crate::window::FrameId {
    let frame = select_terminal_frame(eval);
    eval.frame_manager_mut()
        .get_mut(frame)
        .expect("the new frame")
        .set_window_system(Some(Value::symbol(gui_window_system_symbol())));
    frame
}

/// The text a terminal menu draws: its rows, each with its cell.
pub fn terminal_rows(request: &PopupMenuRequest) -> Vec<(usize, usize, String)> {
    let neovm_eval::emacs_core::eval::MenuPresentation::Terminal(picture) = &request.presentation
    else {
        panic!("a terminal's menu, not {request:?}");
    };
    picture
        .rows
        .iter()
        .map(|row| {
            let text = row.glyphs.iter().map(|glyph| glyph.base).collect();
            (row.start.row, row.start.column, text)
        })
        .collect()
}

/// The keys and mouse events of GNU's `tty-menu-navigation-map` that these
/// tests use. The contexts here do not load menu-bar.el.
pub fn install_tty_menu_navigation_map(eval: &mut Context) {
    eval.eval_str(
        "(let ((map (make-sparse-keymap)))
           (define-key map [down] 'tty-menu-next-item)
           (define-key map [up] 'tty-menu-prev-item)
           (define-key map [right] 'tty-menu-next-menu)
           (define-key map [left] 'tty-menu-prev-menu)
           (define-key map [return] 'tty-menu-select)
           (define-key map [13] 'tty-menu-select)
           (define-key map [27 27 27] 'tty-menu-exit)
           (define-key map [mouse-movement] 'tty-menu-mouse-movement)
           (setq tty-menu-navigation-map map))",
    )
    .expect("install tty-menu-navigation-map");
}

/// The display fixture entry: the public x-popup-menu entry, which takes the
/// interactive dispatch when a display host and input receiver are installed
/// (the fixture always installs both and queues a MenuSelection).
pub fn builtin_x_popup_menu(eval: &mut Context, args: &[Value]) -> EvalResult {
    crate::emacs_core::display::builtin_x_popup_menu(eval, args)
}

#[path = "display_suite/inner.rs"]
pub mod inner;

#[path = "display_suite/parallel_host_route_test.rs"]
pub mod parallel_host_route_test;
