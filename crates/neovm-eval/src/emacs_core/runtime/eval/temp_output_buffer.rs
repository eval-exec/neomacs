//! The C half of the obsolete opcodes 0220 and 0221.
//!
//! GNU's `exec_byte_code` runs `Btemp_output_buffer_setup` and
//! `Btemp_output_buffer_show` (src/bytecode.c:1029-1042) through two C
//! functions, ported here: `temp_output_buffer_setup` (src/print.c:591) and
//! `temp_output_buffer_show` (src/window.c:4537).  Their Lisp successors,
//! `with-output-to-temp-buffer` and `internal-temp-output-buffer-show`
//! (lisp/subr.el), differ from them, and the opcodes do not call them.
//!
//! As in GNU, each step calls the primitive directly, never a function cell,
//! except where GNU calls Lisp: `temp-buffer-show-function`, `display-buffer`
//! (`display_buffer`, window.c:4489) and the two hooks.  Buffer and window
//! fields GNU assigns directly (`bset_*`, `w->...`) are assigned directly
//! here, so no variable watcher runs.

use neovm_edit::buffer::buffer::BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS;
use neovm_edit::buffer::{BufferId, BufferManagerMut, LispCharPos1};
use neovm_edit::emacs_core::buffer::{
    builtin_delete_all_overlays, builtin_get_buffer_create, builtin_kill_all_local_variables,
    builtin_set_buffer_1,
};
use neovm_edit::emacs_core::display_metrics::WindowId;
use neovm_edit::emacs_core::editfns::builtin_erase_buffer;

use super::data::window_markers::{
    set_window_old_point_with_marker, set_window_point_with_marker, set_window_start_with_marker,
};
use super::data::window_state::Window;
use super::subr_abi::SubrValueExt;
use super::*;
use crate::emacs_core::hook_runtime::run_named_hook;

/// A primitive the port calls that neovm-display registers, so this crate
/// cannot name its Rust function.  It is called through its subr object,
/// which is still a direct call of the primitive, as GNU's C calls the `F`
/// function: the symbol's function cell is never consulted.
#[derive(Clone, Copy, Debug, strum::IntoStaticStr)]
enum DisplayPrimitive {
    /// `Fmake_frame_visible`.
    #[strum(serialize = "make-frame-visible")]
    MakeFrameVisible,
    /// `Fselect_window`.
    #[strum(serialize = "select-window")]
    SelectWindow,
}

impl Context {
    /// Call PRIMITIVE's subr object with ARGS.
    fn call_display_primitive(
        &mut self,
        primitive: DisplayPrimitive,
        args: &[Value],
    ) -> EvalResult {
        let name: &'static str = primitive.into();
        let subr = <Value as SubrValueExt>::subr_from_sym_id(intern(name));
        self.apply_subr_object(subr, LispArgVec::from_slice(args), true)
    }

    /// GNU `select_window_norecord` (src/window.c:3767): reselect WINDOW
    /// without recording it, if it is still live.
    pub(crate) fn select_window_norecord(&mut self, window: Value) -> EvalResult {
        if self.live_window_id(window).is_none() {
            return Ok(Value::NIL);
        }
        self.call_display_primitive(DisplayPrimitive::SelectWindow, &[window, Value::T])
    }

    /// GNU `display_buffer (buffer, Qnil, Qnil)` (src/window.c:4489):
    /// `calln (Qdisplay_buffer, ...)`, through the function cell.
    fn display_buffer(&mut self, buffer: Value) -> EvalResult {
        self.funcall_general(
            Value::symbol("display-buffer"),
            LispArgVec::from_slice(&[buffer, Value::NIL, Value::NIL]),
        )
    }

    /// The live window WINDOW names, as GNU's `WINDOW_LIVE_P`.
    fn live_window_id(&self, window: Value) -> Option<WindowId> {
        let id = WindowId(window.as_window_id()?);
        self.frames.find_window_frame_id(id).map(|_| id)
    }

    /// GNU `temp_output_buffer_setup` (src/print.c:591), called with the
    /// buffer name on top of the stack by opcode 0220, which checks it is a
    /// string first (bytecode.c:1030).
    ///
    /// Prepare the buffer BUFNAME names with the current buffer kept, then
    /// bind `standard-output` to it.  That binding is the one specpdl entry
    /// it leaves; opcode 0221 unbinds it.  Return the buffer.
    pub(crate) fn temp_output_buffer_setup(&mut self, bufname: Value) -> EvalResult {
        if !bufname.is_string() {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), bufname],
            ));
        }
        let count = self.specpdl.len();
        let old = self.edit.buffers.current_buffer_id();
        // record_unwind_current_buffer ()
        if let Some(buffer_id) = old {
            self.specpdl
                .push(SpecBinding::SaveCurrentBuffer { buffer_id });
        }
        let prepared = self.prepare_temp_output_buffer(bufname, old);
        // unbind_to (count, Qnil): the current buffer and the two
        // `inhibit-*` bindings come back, on success and on error alike.
        let buffer = self.unbind_to_with_result(count, prepared)?;
        self.try_specbind(intern("standard-output"), buffer)?;
        Ok(buffer)
    }

    /// The body of `temp_output_buffer_setup` between its
    /// `record_unwind_current_buffer` and its `unbind_to`.
    fn prepare_temp_output_buffer(&mut self, bufname: Value, old: Option<BufferId>) -> EvalResult {
        let created = builtin_get_buffer_create(self, &[bufname, Value::NIL])?;
        builtin_set_buffer_1(self, created)?;
        // Fkill_all_local_variables runs `change-major-mode-hook`, which may
        // make another buffer current.  From here GNU works on
        // `current_buffer`, not on the buffer it created, and so does this.
        builtin_kill_all_local_variables(self, &[Value::NIL])?;
        builtin_delete_all_overlays(&mut self.edit.buffers, &[])?;
        let id = self.current_temp_output_buffer()?;
        let directory = old
            .and_then(|old| self.edit.buffers.get(old))
            .and_then(|old| old.buffer_local_value("default-directory"))
            .unwrap_or(Value::NIL);
        let multibyte = self.edit.buffers.buffer_defaults_mut()
            [BUFFER_SLOT_ENABLE_MULTIBYTE_CHARACTERS.index()]
        .is_truthy();
        let buffers = &mut self.edit.buffers;
        // bset_directory, bset_read_only, bset_filename, bset_undo_list and
        // bset_enable_multibyte_characters on current_buffer (print.c:603-610).
        buffers.set_buffer_local_property(id, "default-directory", directory);
        buffers.set_buffer_local_property(id, "buffer-read-only", Value::NIL);
        buffers.set_buffer_file_name(id, Value::NIL);
        if let Some(buf) = buffers.get_mut(id) {
            buf.set_undo_list(Value::T);
        }
        buffers.set_buffer_multibyte_flag(id, multibyte);
        self.try_specbind(intern("inhibit-read-only"), Value::T)?;
        self.try_specbind(intern("inhibit-modification-hooks"), Value::T)?;
        builtin_erase_buffer(self)?;
        // XSETBUFFER (buf, current_buffer), after Ferase_buffer.
        let buffer = Value::make_buffer(self.current_temp_output_buffer()?);
        run_named_hook(self, intern("temp-buffer-setup-hook"), &[])?;
        Ok(buffer)
    }

    /// GNU's `current_buffer`, which always exists there.
    fn current_temp_output_buffer(&self) -> Result<BufferId, Flow> {
        self.edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))
    }

    /// GNU `temp_output_buffer_show` (src/window.c:4537), called by opcode
    /// 0221 on the buffer opcode 0220 returned.
    ///
    /// Make the whole of BUFFER accessible, unmodified and with point at its
    /// start, then show it: through `temp-buffer-show-function` when that is
    /// non-nil, otherwise through `display-buffer`, running
    /// `temp-buffer-show-hook` with the chosen window selected.
    pub(crate) fn temp_output_buffer_show(&mut self, buffer: Value) -> Result<(), Flow> {
        // GNU takes XBUFFER of the value unchecked; a non-buffer here can
        // only come from hand-written bytecode, so signal instead.
        let Some(id) = buffer
            .as_buffer_id()
            .filter(|id| self.edit.buffers.get(*id).is_some())
        else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("bufferp"), buffer],
            ));
        };
        let old = self.edit.buffers.current_buffer_id();
        let directory = old
            .and_then(|old| self.edit.buffers.get(old))
            .and_then(|old| old.buffer_local_value("default-directory"))
            .unwrap_or(Value::NIL);
        let buffers = &mut self.edit.buffers;
        // bset_directory (XBUFFER (buf), BVAR (current_buffer, directory)),
        // then, with BUF current: BUF_SAVE_MODIFF = MODIFF; BEGV = BEG;
        // ZV = Z; SET_PT (BEG).  No Lisp runs between that Fset_buffer and
        // the set_buffer_internal back to OLD, so the fields are written
        // without making BUF current.
        buffers.set_buffer_local_property(id, "default-directory", directory);
        buffers.set_buffer_modified_flag(id, false);
        if let Some(buf) = buffers.get_mut(id) {
            buf.widen();
            let beg = buf.point_min_emacs_byte_pos();
            buf.goto_emacs_byte_pos(beg);
        }

        let show_function =
            self.visible_runtime_variable_value_by_id(intern("temp-buffer-show-function"))?;
        if let Some(show_function) = show_function.filter(|function| !function.is_nil()) {
            // calln (Vtemp_buffer_show_function, buf)
            self.funcall_general(show_function, LispArgVec::from_slice(&[buffer]))?;
            return Ok(());
        }
        // `WINDOW_LIVE_P (window = display_buffer (buf, Qnil, Qnil))`
        // (window.c:4554).  The macro expands its argument twice
        // (window.h:1197): `WINDOWP` runs the call, and when that returns a
        // window, `XWINDOW` runs it again and the second result is the one
        // shown.  So `display-buffer` is called twice whenever it returns a
        // window, and observably so.  GNU applies `XWINDOW` to the second
        // result unchecked; a non-window there is taken as not live.
        let window = self.display_buffer(buffer)?;
        if window.as_window_id().is_none() {
            return Ok(());
        }
        let window = self.display_buffer(buffer)?;
        let Some(window_id) = self.live_window_id(window) else {
            return Ok(());
        };
        let selected_frame = self.frames.selected_frame().map(|frame| frame.id);
        if let Some(frame_id) = self.frames.find_window_frame_id(window_id)
            && Some(frame_id) != selected_frame
        {
            self.call_display_primitive(
                DisplayPrimitive::MakeFrameVisible,
                &[Value::make_frame(frame_id.0)],
            )?;
        }
        // Vminibuf_scroll_window = window
        self.set_variable("minibuffer-scroll-window", window);
        let Some(frame_id) = self.frames.find_window_frame_id(window_id) else {
            return Ok(());
        };
        let mut window_buffer = None;
        if let Some(frame) = self.frames.get_mut(frame_id)
            && let Some(leaf) = frame.find_window_mut(window_id)
        {
            if let Window::Leaf {
                hscroll,
                min_hscroll,
                ..
            } = leaf
            {
                *hscroll = 0;
                *min_hscroll = 0;
            }
            leaf.set_suspend_auto_hscroll(false);
            // set_marker_restricted_both (w->start, buf, BEG, BEG), and the
            // same for w->pointm and w->old_pointm.
            let mut markers = BufferManagerMut::new(&mut self.edit.buffers);
            let beg = LispCharPos1::ONE;
            set_window_start_with_marker(&mut markers, leaf, beg);
            set_window_point_with_marker(&mut markers, leaf, beg);
            set_window_old_point_with_marker(&mut markers, leaf, beg);
            window_buffer = leaf.buffer_id();
        }

        // Run `temp-buffer-show-hook` with the chosen window selected and its
        // buffer current, restoring both after (window.c:4565-4582).
        let count = self.specpdl.len();
        if let Some(old) = old {
            self.record_native_unwind(NativeUnwindAction::RestoreBuffer {
                buffer: Value::make_buffer(old),
            });
        }
        if let Some(previous) = self
            .frames
            .selected_frame()
            .map(|frame| frame.selected_window)
        {
            self.record_native_unwind(NativeUnwindAction::SelectWindowNorecord {
                window: Value::make_window(previous.0),
            });
        }
        let shown = self.run_temp_buffer_show_hook(window, window_buffer);
        self.unbind_to_with_result(count, shown).map(|_| ())
    }

    /// The protected body of `temp_output_buffer_show`'s window branch:
    /// select WINDOW, make its buffer current and run `temp-buffer-show-hook`.
    fn run_temp_buffer_show_hook(
        &mut self,
        window: Value,
        window_buffer: Option<BufferId>,
    ) -> EvalResult {
        self.call_display_primitive(DisplayPrimitive::SelectWindow, &[window, Value::T])?;
        if let Some(contents) = window_buffer {
            builtin_set_buffer_1(self, Value::make_buffer(contents))?;
        }
        run_named_hook(self, intern("temp-buffer-show-hook"), &[])
    }
}
