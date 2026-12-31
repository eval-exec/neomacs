//! S3b.1 class 6: a Green worker's platform resource and macOS AppKit queries
//! and commands reach the display host. GNU runs `x-get-resource` (`frame.c`)
//! and the `ns-*` resource/hide/panel primitives (`nsfns.m`) on whichever
//! thread calls them (no thread check in either file); in Neomacs only main
//! holds the display host, so a worker's host call crosses to main as a typed
//! `PlatformHostRequest` over the C4b host-service hop.

use crate::emacs_core::display_host::GuiResourceQuery;
use crate::window::DisplayFrameManagerExt;
use neovm_eval::emacs_core::eval::{Context, DisplayHost, GuiFrameHostRequest};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;
use std::cell::RefCell;
#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::rc::Rc;

struct PlatformState {
    gui_queries: RefCell<Vec<GuiResourceQuery>>,
    pointer_pos: RefCell<Option<(i64, i64)>>,
    pointer_warps: RefCell<Vec<(neovm_value::display_vocab::FrameId, i64, i64)>>,
    #[cfg(target_os = "macos")]
    ns_resources: RefCell<BTreeMap<String, String>>,
    #[cfg(target_os = "macos")]
    ns_set_log: RefCell<Vec<(String, Option<String>)>>,
    #[cfg(target_os = "macos")]
    ns_hide_actions: RefCell<Vec<neomacs_display_protocol::NsApplicationHideAction>>,
    #[cfg(target_os = "macos")]
    ns_file_requests: RefCell<Vec<neomacs_display_protocol::NsFilePanelRequest>>,
    #[cfg(target_os = "macos")]
    ns_file_reply: RefCell<Result<Option<String>, String>>,
    #[cfg(target_os = "macos")]
    ns_panels: RefCell<Vec<neomacs_display_protocol::NsPanelKind>>,
    #[cfg(target_os = "macos")]
    ns_dock: RefCell<Vec<neomacs_display_protocol::NsDockRequest>>,
    #[cfg(target_os = "macos")]
    ns_scripts: RefCell<Vec<String>>,
    #[cfg(target_os = "macos")]
    ns_fonts: RefCell<Vec<neomacs_display_protocol::NsFontRequest>>,
    /// Answers for `ns_select_font`, last first.
    #[cfg(target_os = "macos")]
    ns_font_choices: RefCell<Vec<neomacs_display_protocol::NsFontChoice>>,
    frame_restacks: RefCell<Vec<(u64, u64, bool)>>,
    frame_restack_error: RefCell<Option<String>>,
    /// `raise-frame` and `lower-frame` requests, in order.
    frame_moves: RefCell<Vec<String>>,
    /// Top-level frames, topmost first (`None` models Wayland / unsupported).
    frame_stacking: RefCell<Result<Option<Vec<neovm_value::display_vocab::FrameId>>, String>>,
}

impl PlatformState {
    fn new() -> Self {
        Self {
            gui_queries: RefCell::new(Vec::new()),
            pointer_pos: RefCell::new(Some((753, 524))),
            pointer_warps: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_resources: RefCell::new(BTreeMap::new()),
            #[cfg(target_os = "macos")]
            ns_set_log: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_hide_actions: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_file_requests: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_file_reply: RefCell::new(Ok(Some("/tmp/picked.txt".to_owned()))),
            #[cfg(target_os = "macos")]
            ns_panels: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_dock: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_scripts: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_fonts: RefCell::new(Vec::new()),
            #[cfg(target_os = "macos")]
            ns_font_choices: RefCell::new(Vec::new()),
            frame_restacks: RefCell::new(Vec::new()),
            frame_restack_error: RefCell::new(None),
            frame_moves: RefCell::new(Vec::new()),
            frame_stacking: RefCell::new(Ok(Some(Vec::new()))),
        }
    }
}

struct PlatformRecordingHost {
    state: Rc<PlatformState>,
}

impl DisplayHost for PlatformRecordingHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn gui_resource(&self, query: &GuiResourceQuery) -> Option<String> {
        self.state.gui_queries.borrow_mut().push(query.clone());
        match (query.name.as_str(), query.class.as_str()) {
            ("emacs.geometry", "Emacs.Geometry") => Some("80x24".to_owned()),
            ("my_app.default.font", "Custom.Face.Font") if query.inhibit_native => {
                Some("Mono-13".to_owned())
            }
            ("emacs.empty", "Emacs.Empty") => Some(String::new()),
            _ => None,
        }
    }
    fn mouse_absolute_pixel_position(
        &mut self,
        _frame_id: neovm_value::display_vocab::FrameId,
    ) -> Option<(i64, i64)> {
        *self.state.pointer_pos.borrow()
    }
    fn set_mouse_absolute_pixel_position(
        &mut self,
        frame_id: neovm_value::display_vocab::FrameId,
        x: i64,
        y: i64,
    ) -> bool {
        self.state.pointer_warps.borrow_mut().push((frame_id, x, y));
        *self.state.pointer_pos.borrow_mut() = Some((x, y));
        true
    }
    #[cfg(target_os = "macos")]
    fn ns_resource(&self, name: &str) -> Option<String> {
        self.state.ns_resources.borrow().get(name).cloned()
    }
    #[cfg(target_os = "macos")]
    fn set_ns_resource(&mut self, name: &str, value: Option<&str>) {
        self.state
            .ns_set_log
            .borrow_mut()
            .push((name.to_owned(), value.map(str::to_owned)));
        let mut map = self.state.ns_resources.borrow_mut();
        match value {
            Some(v) => {
                map.insert(name.to_owned(), v.to_owned());
            }
            None => {
                map.remove(name);
            }
        }
    }
    #[cfg(target_os = "macos")]
    fn ns_hide_application(&mut self, action: neomacs_display_protocol::NsApplicationHideAction) {
        self.state.ns_hide_actions.borrow_mut().push(action);
    }
    #[cfg(target_os = "macos")]
    fn ns_read_file_name(
        &mut self,
        request: &neomacs_display_protocol::NsFilePanelRequest,
    ) -> Result<Option<String>, String> {
        self.state
            .ns_file_requests
            .borrow_mut()
            .push(request.clone());
        self.state.ns_file_reply.borrow().clone()
    }
    #[cfg(target_os = "macos")]
    fn ns_show_panel(&mut self, panel: neomacs_display_protocol::NsPanelKind) {
        self.state.ns_panels.borrow_mut().push(panel);
    }
    #[cfg(target_os = "macos")]
    fn ns_select_font(
        &mut self,
        font: neomacs_display_protocol::NsFontRequest,
    ) -> Result<Option<neomacs_display_protocol::NsFontChoice>, String> {
        self.state.ns_fonts.borrow_mut().push(font);
        Ok(self.state.ns_font_choices.borrow_mut().pop())
    }
    #[cfg(target_os = "macos")]
    fn ns_dock(&mut self, request: neomacs_display_protocol::NsDockRequest) {
        self.state.ns_dock.borrow_mut().push(request);
    }
    #[cfg(target_os = "macos")]
    fn ns_perform_service(
        &mut self,
        service: &str,
        text: Option<&str>,
    ) -> Result<neomacs_display_protocol::NsServiceResult, String> {
        use neomacs_display_protocol::NsServiceResult;
        Ok(match service {
            "echo" => NsServiceResult::Text(text.unwrap_or_default().to_owned()),
            "picture" => NsServiceResult::NoText,
            _ => NsServiceResult::Unavailable,
        })
    }
    #[cfg(target_os = "macos")]
    fn ns_run_applescript(
        &mut self,
        source: &str,
    ) -> Result<neomacs_display_protocol::NsAppleScriptValue, String> {
        use neomacs_display_protocol::NsAppleScriptValue;
        self.state.ns_scripts.borrow_mut().push(source.to_owned());
        match source {
            "nothing" => Ok(NsAppleScriptValue::Nothing),
            "text" => Ok(NsAppleScriptValue::Text("caf\u{e9}".to_owned())),
            "number" => Ok(NsAppleScriptValue::Number(-3)),
            "other" => Ok(NsAppleScriptValue::Other),
            _ => Err(neomacs_display_protocol::NS_APPLESCRIPT_ERROR.to_owned()),
        }
    }
    fn frame_stacking_order(
        &mut self,
    ) -> Result<Option<Vec<neovm_value::display_vocab::FrameId>>, String> {
        self.state.frame_stacking.borrow().clone()
    }
    fn restack_frame(
        &mut self,
        frame: neovm_value::display_vocab::FrameId,
        sibling: neovm_value::display_vocab::FrameId,
        above: bool,
    ) -> Result<(), String> {
        if let Some(err) = self.state.frame_restack_error.borrow().clone() {
            return Err(err);
        }
        self.state
            .frame_restacks
            .borrow_mut()
            .push((frame.0, sibling.0, above));
        Ok(())
    }
    fn raise_frame(
        &mut self,
        frame: neovm_value::display_vocab::FrameId,
        focus: bool,
    ) -> Result<(), String> {
        let request = format!("raise {} focus={focus}", frame.0);
        self.state.frame_moves.borrow_mut().push(request);
        Ok(())
    }
    fn lower_frame(&mut self, frame: neovm_value::display_vocab::FrameId) -> Result<(), String> {
        let request = format!("lower {}", frame.0);
        self.state.frame_moves.borrow_mut().push(request);
        Ok(())
    }
}

fn hosted() -> (Context, Rc<PlatformState>) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let state = Rc::new(PlatformState::new());
    ev.set_display_host(Box::new(PlatformRecordingHost {
        state: state.clone(),
    }));
    (ev, state)
}

fn eval_printed(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e {form} (error (list 'err (car (cdr e))))))))"
    )
}

const X_GET_RESOURCE_FORM: &str = r#"(list
  (x-get-resource "geometry" "Geometry")
  (let ((x-resource-name "my.app")
        (x-resource-class "Custom")
        (inhibit-x-resources t))
    (x-get-resource "font" "Face" "default" "Font"))
  (x-get-resource "empty" "Empty")
  (x-get-resource "missing" "Missing"))"#;

/// Gate row: a worker's `(x-get-resource "geometry" "Geometry")` (and dynamic
/// component/subclass/inhibit/empty/missing queries) equals main's on a fresh
/// hosted World, and main's host observes the exact same queries.
#[test]
fn a_workers_x_get_resource_matches_main() {
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, X_GET_RESOURCE_FORM);
    let main_queries = main_state.gui_queries.borrow().clone();
    drop(main_ev);
    assert_eq!(on_main, r#"("80x24" "Mono-13" nil nil)"#);
    assert_eq!(main_queries.len(), 4);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(X_GET_RESOURCE_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.gui_queries.borrow(), main_queries);
}

/// Unhosted owner keeps today's behaviour: `x-get-resource` returns nil when
/// no display host is attached and the session is not hosted.
#[test]
fn unhosted_x_get_resource_returns_nil_unchanged() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    assert_eq!(
        eval_printed(&mut ev, r#"(x-get-resource "geometry" "Geometry")"#),
        "nil"
    );
}

/// A quit while a worker's `x-get-resource` waits on main propagates as a
/// quit Flow instead of returning nil or answering.
#[test]
fn a_quit_during_a_workers_x_get_resource_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let form = r#"(thread-join (make-thread (lambda ()
                    (condition-case nil
                        (list 'answered (x-get-resource "geometry" "Geometry"))
                      (quit 'quit-delivered)))))"#;
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval_printed(&mut ev, form), "quit-delivered");
    assert_eq!(eval_printed(&mut ev, form), r#"(answered "80x24")"#);
}

#[cfg(target_os = "macos")]
const NS_RESOURCES_FORM: &str = r#"(progn
  (ns-set-resource nil "Font" "Menlo-12")
  (ns-set-resource nil "Empty" "")
  (let ((before (list (ns-get-resource nil "Font")
                      (ns-get-resource nil "Empty")
                      (ns-get-resource nil "Absent"))))
    (ns-set-resource nil "Font" nil)
    (list before (ns-get-resource nil "Font"))))"#;

#[cfg(target_os = "macos")]
#[test]
fn a_workers_ns_resources_match_main() {
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, NS_RESOURCES_FORM);
    let main_log = main_state.ns_set_log.borrow().clone();
    drop(main_ev);
    assert_eq!(on_main, r#"(("Menlo-12" "" nil) nil)"#);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(NS_RESOURCES_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.ns_set_log.borrow(), main_log);
}

#[cfg(target_os = "macos")]
const NS_HIDE_AND_PANELS_FORM: &str = r#"(list
  (ns-hide-others)
  (ns-hide-emacs t)
  (ns-hide-emacs nil)
  (ns-hide-emacs 'activate)
  (ns-hide-emacs 'activate-front)
  (ns-popup-color-panel)
  (ns-show-character-palette))"#;

#[cfg(target_os = "macos")]
#[test]
fn a_workers_ns_hide_and_panel_commands_reach_the_host_like_main() {
    use neomacs_display_protocol::{NsApplicationHideAction, NsPanelKind};
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, NS_HIDE_AND_PANELS_FORM);
    let main_hides = main_state.ns_hide_actions.borrow().clone();
    let main_panels = main_state.ns_panels.borrow().clone();
    drop(main_ev);
    assert_eq!(on_main, "(nil nil nil nil nil nil nil)");
    assert_eq!(
        main_hides,
        vec![
            NsApplicationHideAction::HideOthers,
            NsApplicationHideAction::Hide,
            NsApplicationHideAction::Unhide,
            NsApplicationHideAction::Activate,
            NsApplicationHideAction::ActivateFront,
        ]
    );
    assert_eq!(
        main_panels,
        vec![NsPanelKind::ColorPanel, NsPanelKind::CharacterPalette]
    );

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(NS_HIDE_AND_PANELS_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.ns_hide_actions.borrow(), main_hides);
    assert_eq!(*worker_state.ns_panels.borrow(), main_panels);
}

#[cfg(target_os = "macos")]
const NS_READ_FILE_FORM: &str = r#"(list
  (ns-read-file-name "Open: " "/tmp" t "demo.el" nil)
  (ns-read-file-name "Save: " "/tmp" nil "out.el" nil)
  (ns-read-file-name "Dir: " "/tmp" nil nil t))"#;

#[cfg(target_os = "macos")]
#[test]
fn a_workers_ns_read_file_name_matches_main_and_propagates_host_error() {
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, NS_READ_FILE_FORM);
    let main_requests = main_state.ns_file_requests.borrow().clone();
    *main_state.ns_file_reply.borrow_mut() = Ok(None);
    let main_cancel = eval_printed(&mut main_ev, r#"(ns-read-file-name "Cancel: ")"#);
    *main_state.ns_file_reply.borrow_mut() = Err("file panel unavailable".to_owned());
    let main_err = eval_printed(
        &mut main_ev,
        r#"(condition-case e (ns-read-file-name "Fail: ") (error (car (cdr e))))"#,
    );
    drop(main_ev);
    assert_eq!(
        on_main,
        r#"("/tmp/picked.txt" "/tmp/picked.txt" "/tmp/picked.txt")"#
    );
    assert_eq!(main_requests.len(), 3);
    assert_eq!(main_cancel, "nil");
    assert_eq!(main_err, r#""file panel unavailable""#);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(NS_READ_FILE_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.ns_file_requests.borrow(), main_requests);

    // Cancel (Ok(None)) returns nil on both.
    *worker_state.ns_file_reply.borrow_mut() = Ok(None);
    assert_eq!(
        eval_printed(
            &mut worker_ev,
            &on_worker(r#"(ns-read-file-name "Cancel: ")"#)
        ),
        main_cancel
    );

    // Host refusal crosses back as main's exact `(error MESSAGE)`.
    *worker_state.ns_file_reply.borrow_mut() = Err("file panel unavailable".to_owned());
    assert_eq!(
        eval_printed(
            &mut worker_ev,
            &on_worker(r#"(ns-read-file-name "Fail: ")"#)
        ),
        format!("(err {main_err})")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_quit_during_a_workers_ns_read_file_name_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, _state) = hosted();
    let form = r#"(thread-join (make-thread (lambda ()
                    (condition-case nil
                        (list 'answered (ns-read-file-name "Open: " "/tmp" t))
                      (quit 'quit-delivered)))))"#;
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval_printed(&mut ev, form), "quit-delivered");
    assert_eq!(
        eval_printed(&mut ev, form),
        r#"(answered "/tmp/picked.txt")"#
    );
}

/// Issue #1142: `neomacs-mouse-absolute-pixel-position` must query the live
/// display host even before any pointer-motion event reaches the frame, and
/// `neomacs-set-mouse-absolute-pixel-position` must forward the warp to the
/// host (both on main and from a Green worker thread). When the host returns
/// `None`, the builtin falls back to the frame-local snapshot + native origin.
#[test]
fn mouse_absolute_pixel_position_queries_and_warps_live_host_on_main_and_worker() {
    let form = r#"(let ((before (neomacs-mouse-absolute-pixel-position)))
                    (neomacs-set-mouse-absolute-pixel-position 910 420)
                    (list before (neomacs-mouse-absolute-pixel-position)))"#;

    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, form);
    assert_eq!(on_main, "((753 . 524) (910 . 420))");
    assert_eq!(main_state.pointer_warps.borrow().len(), 1);
    assert_eq!(main_state.pointer_warps.borrow()[0].1, 910);
    assert_eq!(main_state.pointer_warps.borrow()[0].2, 420);

    // When the host stops reporting a live position, the builtin falls back to
    // the frame-local snapshot updated by `neomacs-set-mouse-absolute-pixel-position`.
    *main_state.pointer_pos.borrow_mut() = None;
    assert_eq!(
        eval_printed(&mut main_ev, "(neomacs-mouse-absolute-pixel-position)"),
        "(910 . 420)"
    );
    drop(main_ev);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(form));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(worker_state.pointer_warps.borrow().len(), 1);
    assert_eq!(worker_state.pointer_warps.borrow()[0].1, 910);
    assert_eq!(worker_state.pointer_warps.borrow()[0].2, 420);
}

#[test]
fn x_mouse_absolute_pixel_position_queries_warps_and_validates_like_gnu_xfns() {
    use crate::emacs_core::display::{
        builtin_x_mouse_absolute_pixel_position, builtin_x_set_mouse_absolute_pixel_position,
    };
    use neovm_value::error::{FlowKind, FlowResultExt};

    let (mut ev, state) = hosted();
    // On a non-X (`neo`) frame, GNU `src/xfns.c:7217-7218, 7239-7240` returns
    // `nil` immediately (even before type-checking `x-set-mouse-absolute-pixel-position` args).
    assert!(
        builtin_x_mouse_absolute_pixel_position(&mut ev, &[])
            .unwrap()
            .is_nil()
    );
    assert!(
        builtin_x_set_mouse_absolute_pixel_position(&mut ev, &[Value::NIL, Value::NIL])
            .unwrap()
            .is_nil()
    );
    assert!(state.pointer_warps.borrow().is_empty());

    // Switch the selected live frame to window-system `x`, matching Linux X11 sessions.
    let fid = ev.frame_manager().selected_frame().unwrap().id;
    let frame = ev.frame_manager_mut().get_mut(fid).unwrap();
    frame.initial = false;
    frame.set_window_system(Some(Value::symbol("x")));

    let pos = builtin_x_mouse_absolute_pixel_position(&mut ev, &[]).unwrap();
    assert_eq!(
        pos,
        Value::cons(Value::fixnum(753), Value::fixnum(524)),
        "live X11 frame must query DisplayHost::mouse_absolute_pixel_position"
    );

    assert!(
        builtin_x_set_mouse_absolute_pixel_position(
            &mut ev,
            &[Value::fixnum(42), Value::fixnum(77)],
        )
        .unwrap()
        .is_nil()
    );
    assert_eq!(state.pointer_warps.borrow().as_slice(), &[(fid, 42, 77)]);
    assert_eq!(
        builtin_x_mouse_absolute_pixel_position(&mut ev, &[]).unwrap(),
        Value::cons(Value::fixnum(42), Value::fixnum(77))
    );

    // GNU `src/xfns.c:7242-7243` validates `check_integer_range (x, INT_MIN, INT_MAX)`.
    match builtin_x_set_mouse_absolute_pixel_position(&mut ev, &[Value::NIL, Value::fixnum(10)])
        .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
        }
        other => panic!("expected wrong-type-argument, got {other:?}"),
    }
    match builtin_x_set_mouse_absolute_pixel_position(
        &mut ev,
        &[Value::fixnum(i64::from(i32::MAX) + 1), Value::fixnum(10)],
    )
    .kinded()
    {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "args-out-of-range");
        }
        other => panic!("expected args-out-of-range, got {other:?}"),
    }
}
#[cfg(target_os = "macos")]
const NS_DOCK_FORM: &str = r#"(list
  (ns-badge "7") (ns-badge nil)
  (ns-request-user-attention 'informational)
  (ns-request-user-attention 'critical)
  (ns-request-user-attention 'unknown)
  (ns-progress-indicator 0.25)
  (ns-progress-indicator 1)
  (ns-progress-indicator 1.5))"#;

#[cfg(target_os = "macos")]
#[test]
fn a_workers_dock_calls_reach_the_host_like_main() {
    use neomacs_display_protocol::{NsAttentionUrgency, NsDockRequest};
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, NS_DOCK_FORM);
    drop(main_ev);
    assert_eq!(on_main, "(nil nil nil nil nil nil nil nil)");
    let expected_dock = vec![
        NsDockRequest::Badge(Some("7".to_owned())),
        NsDockRequest::Badge(None),
        NsDockRequest::Attention(Some(NsAttentionUrgency::Informational)),
        NsDockRequest::Attention(Some(NsAttentionUrgency::Critical)),
        NsDockRequest::Attention(None),
        NsDockRequest::Progress(Some(0.25)),
        NsDockRequest::Progress(None),
        NsDockRequest::Progress(None),
    ];
    assert_eq!(*main_state.ns_dock.borrow(), expected_dock);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(NS_DOCK_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.ns_dock.borrow(), expected_dock);
}

/// `x-select-font` gives the selected font as a font spec, as GNU
/// `ns_font_desc_to_font_spec` (`src/nsterm.m:6888`) writes it, and quits when
/// the user cancels.
#[cfg(target_os = "macos")]
#[test]
fn selecting_a_font_gives_its_spec_or_quits() {
    use neomacs_display_protocol::NsFontChoice;
    const FORM: &str = r#"(condition-case e
      (let ((font (x-select-font)))
        (mapcar (lambda (key) (font-get font key)) '(:family :size :weight :slant :width)))
      (quit e))"#;
    let choice = |weight, slant, width| NsFontChoice {
        family: Some("Menlo".to_owned()),
        size: 13.5,
        weight: Some(weight),
        slant: Some(slant),
        width: Some(width),
        ..NsFontChoice::default()
    };
    let (mut ev, state) = hosted();
    for (font, expected) in [
        (choice(0.0, 0.0, 0.0), "(Menlo 13.5 normal normal normal)"),
        (choice(0.4, 0.07, 0.2), "(Menlo 13.5 bold italic expanded)"),
        (
            choice(0.24, -0.07, -0.2),
            "(Menlo 13.5 medium reverse-italic condensed)",
        ),
        (
            choice(-0.24, 0.0, 0.0),
            "(Menlo 13.5 semi-light normal normal)",
        ),
        (choice(-0.4, 0.0, 0.0), "(Menlo 13.5 light normal normal)"),
        (
            NsFontChoice {
                bold: true,
                italic: true,
                condensed: true,
                size: 9.0,
                ..NsFontChoice::default()
            },
            "(nil 9.0 bold italic condensed)",
        ),
    ] {
        state.ns_font_choices.borrow_mut().push(font);
        assert_eq!(eval_printed(&mut ev, FORM), expected);
    }
    assert_eq!(eval_printed(&mut ev, FORM), "(quit)");
    assert!(state.ns_fonts.borrow().iter().all(|font| font.size > 0.0));

    // Verify full weight, slant, and width survive into `NsFontRequest` (not
    // collapsed to bold/italic booleans).
    assert_eq!(
        eval_printed(
            &mut ev,
            "(progn
               (internal-set-lisp-face-attribute 'default :weight 'light (selected-frame))
               (internal-set-lisp-face-attribute 'default :slant 'oblique (selected-frame))
               (internal-set-lisp-face-attribute 'default :width 'condensed (selected-frame))
               'ok)",
        ),
        "ok"
    );
    state.ns_fonts.borrow_mut().clear();
    assert_eq!(eval_printed(&mut ev, FORM), "(quit)");
    let recorded = state.ns_fonts.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0].weight,
        neomacs_display_protocol::NsFontWeight::Light
    );
    assert_eq!(
        recorded[0].slant,
        neomacs_display_protocol::NsFontSlant::Oblique
    );
    assert_eq!(
        recorded[0].width,
        neomacs_display_protocol::NsFontWidth::Condensed
    );
    drop(recorded);

    drop(ev);
    let (mut worker_ev, worker_state) = hosted();
    worker_state
        .ns_font_choices
        .borrow_mut()
        .push(choice(0.0, 0.0, 0.0));
    assert_eq!(
        eval_printed(&mut worker_ev, &on_worker(FORM)),
        "(Menlo 13.5 normal normal normal)"
    );
}

#[cfg(target_os = "macos")]
const NS_APPLESCRIPT_FORM: &str = r#"(list
  (mapcar #'ns-do-applescript '("nothing" "text" "number" "other"))
  (condition-case e (ns-do-applescript "broken") (error (car (cdr e)))))"#;

#[cfg(target_os = "macos")]
#[test]
fn a_workers_applescript_calls_reach_the_host_like_main() {
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, NS_APPLESCRIPT_FORM);
    drop(main_ev);
    assert_eq!(
        on_main,
        "((nil \"caf\u{e9}\" -3 t) \"AppleScript error 1\")"
    );
    assert_eq!(
        *main_state.ns_scripts.borrow(),
        ["nothing", "text", "number", "other", "broken"]
    );

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(NS_APPLESCRIPT_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(
        *worker_state.ns_scripts.borrow(),
        *main_state.ns_scripts.borrow()
    );
}

/// `ns-perform-service` gives the service's text, nil for a result that is not
/// text, and quits when the service is not available (`src/nsfns.m:2356`).
#[cfg(target_os = "macos")]
#[test]
fn a_workers_service_calls_reach_the_host_like_main() {
    const FORM: &str = r#"(list
      (ns-perform-service "echo" "caf\u00e9") (ns-perform-service "echo" nil)
      (ns-perform-service "picture" "x")
      (condition-case e (ns-perform-service "none" "x") (quit e))
      (condition-case e (ns-perform-service "echo" 1) (error e)))"#;
    let (mut main_ev, _) = hosted();
    let on_main = eval_printed(&mut main_ev, FORM);
    drop(main_ev);
    assert_eq!(
        on_main,
        "(\"caf\u{e9}\" \"\" nil (quit \"service not available\") (wrong-type-argument stringp 1))"
    );
    let (mut worker_ev, _) = hosted();
    assert_eq!(eval_printed(&mut worker_ev, &on_worker(FORM)), on_main);
}

/// The host orders top-level frames, and the frame manager their children.
#[test]
fn frame_stacking_combines_native_windows_and_child_frames() {
    let (mut ev, state) = hosted();
    let buffer = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let root = ev.frame_manager().selected_frame().expect("selected").id;
    let mut add = |name: &str, parent: Option<crate::window::FrameId>| {
        let frames = ev.frame_manager_mut();
        let id = frames.create_frame(name, 200, 100, buffer);
        let frame = frames.get_mut(id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        if let Some(parent) = parent {
            frame.parent_frame = Value::make_frame(parent.0);
        }
        id
    };
    let other = add("Other", None);
    let one = add("one", Some(root));
    let two = add("two", Some(root));
    let three = add("three", Some(root));
    let grandchild = add("grandchild", Some(one));
    *state.frame_stacking.borrow_mut() = Ok(Some(vec![other, root]));
    for (name, frame) in [
        ("f-root", root),
        ("f-other", other),
        ("f-1", one),
        ("f-2", two),
        ("f-3", three),
        ("f-g", grandchild),
    ] {
        ev.set_variable(name, Value::make_frame(frame.0));
    }
    let names = |ev: &mut Context, form: &str| {
        let form = format!(
            "(let ((r {form})) (if (listp r) (mapcar (lambda (f) (frame-parameter f 'name)) r) r))"
        );
        eval_printed(ev, &form)
    };

    assert_eq!(
        eval_printed(&mut ev, "(neomacs-frame-restack f-1 f-3 t)"),
        "t"
    );
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
            r#"("grandchild" "one" "three" "two")"#
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
            r#"("one" "three" "two")"#
        );
    }
    assert_eq!(
        eval_printed(&mut ev, "(neomacs-frame-restack f-3 f-2)"),
        "t"
    );
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
            r#"("grandchild" "one" "two" "three")"#
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
            r#"("one" "two" "three")"#
        );
    }
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order f-1)"),
        r#"("grandchild")"#
    );
    assert_eq!(names(&mut ev, "(neomacs-frame-list-z-order f-g)"), "nil");
    #[cfg(target_os = "macos")]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order)"),
            r#"("Other" "grandchild" "one" "two" "three" "Root")"#
        );
        assert_eq!(
            names(&mut ev, "(ns-frame-list-z-order)"),
            r#"("Other" "grandchild" "one" "two" "three" "Root")"#
        );
    }
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(
            names(&mut ev, "(neomacs-frame-list-z-order)"),
            r#"("Other" "Root")"#
        );
    }
    #[cfg(windows)]
    assert_eq!(
        names(&mut ev, "(w32-frame-list-z-order)"),
        r#"("Other" "Root")"#
    );

    // Wayland (unsupported global top-level Z-order) returns nil for top-level
    // queries while still ordering child frames via FrameManager.
    *state.frame_stacking.borrow_mut() = Ok(None);
    assert_eq!(names(&mut ev, "(neomacs-frame-list-z-order)"), "nil");
    #[cfg(target_os = "macos")]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
        r#"("grandchild" "one" "two" "three")"#
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order f-root)"),
        r#"("one" "two" "three")"#
    );
    *state.frame_stacking.borrow_mut() = Ok(Some(vec![other, root]));

    // On macOS (AppKit IncludeDescendants), hidden frames come last and a
    // hidden frame hides its children. On X11/Win32 (DirectChildrenOnly),
    // top-level queries only return top-level frames.
    ev.frame_manager_mut().get_mut(one).unwrap().visibility =
        neovm_value::display_vocab::FrameVisibility::Invisible;
    #[cfg(target_os = "macos")]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order)"),
        r#"("Other" "two" "three" "Root" "one" "grandchild")"#
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order)"),
        r#"("Other" "Root")"#
    );

    // Frames with different parents do not trigger native restacking: macOS
    // AppKit returns nil (`src/nsfns.m:1676-1679`), while X11 and Win32 return
    // t without changing Z-order (`src/xfns.c:7198-7201`, `src/w32fns.c:9685`).
    #[cfg(target_os = "macos")]
    assert_eq!(
        eval_printed(
            &mut ev,
            "(list (neomacs-frame-restack f-1 f-other) (neomacs-frame-restack f-g f-1 t))"
        ),
        "(nil nil)"
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        eval_printed(
            &mut ev,
            "(list (neomacs-frame-restack f-1 f-other) (neomacs-frame-restack f-g f-1 t))"
        ),
        "(t t)"
    );
    assert!(state.frame_restacks.borrow().is_empty());
    assert_eq!(
        eval_printed(
            &mut ev,
            "(list (neomacs-frame-restack f-root f-other) (neomacs-frame-restack f-root f-other t))"
        ),
        "(t t)"
    );
    assert_eq!(
        *state.frame_restacks.borrow(),
        vec![(root.0, other.0, false), (root.0, other.0, true)]
    );

    // Host errors from top-level restack propagate as Lisp errors instead of returning t.
    *state.frame_restack_error.borrow_mut() = Some("render thread disconnected".to_string());
    assert_eq!(
        names(
            &mut ev,
            "(condition-case err (neomacs-frame-restack f-root f-other t) (error (car (cdr err))))"
        ),
        r#""render thread disconnected""#
    );
    *state.frame_restack_error.borrow_mut() = None;

    // `other` is now a child and `gone` is deleted, and their native windows
    // are not closed yet.
    let gone = crate::window::FrameId(u64::MAX >> 8);
    *state.frame_stacking.borrow_mut() = Ok(Some(vec![gone, other, root]));
    ev.frame_manager_mut().get_mut(other).unwrap().parent_frame = Value::make_frame(root.0);
    let order = names(&mut ev, "(neomacs-frame-list-z-order)");
    #[cfg(target_os = "macos")]
    assert_eq!(order.matches("Other").count(), 1, "{order}");
    #[cfg(not(target_os = "macos"))]
    {
        assert_eq!(order, r#"("Root")"#);
        let root_children = names(&mut ev, "(neomacs-frame-list-z-order f-root)");
        assert_eq!(root_children.matches("Other").count(), 1, "{root_children}");
    }
    assert!(!order.contains("nil"), "{order}");

    // A promoted child frame (or top-level GUI frame omitted by the native host)
    // still appears after native-ordered roots (with its subtree on macOS).
    ev.frame_manager_mut().get_mut(one).unwrap().visibility =
        neovm_value::display_vocab::FrameVisibility::Visible;
    ev.frame_manager_mut().get_mut(one).unwrap().parent_frame = Value::NIL;
    *state.frame_stacking.borrow_mut() = Ok(Some(vec![root]));
    #[cfg(target_os = "macos")]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order)"),
        r#"("two" "three" "Other" "Root" "grandchild" "one")"#
    );
    #[cfg(not(target_os = "macos"))]
    assert_eq!(
        names(&mut ev, "(neomacs-frame-list-z-order)"),
        r#"("Root" "one")"#
    );

    *state.frame_stacking.borrow_mut() = Err("no reply".to_string());
    assert_eq!(
        names(
            &mut ev,
            "(condition-case err (neomacs-frame-list-z-order) (error (car (cdr err))))"
        ),
        r#""no reply""#
    );
}

#[test]
fn x_frame_stacking_routes_live_gui_frames_through_platform_host() {
    use crate::emacs_core::display::{
        builtin_x_frame_list_z_order_eval, builtin_x_frame_restack_eval,
    };
    use crate::window::DisplayFrameExt;

    let (mut ev, state) = hosted();
    let buffer = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let root = ev.frame_manager().selected_frame().expect("selected").id;
    let other = ev
        .frame_manager_mut()
        .create_frame("Other", 200, 100, buffer);
    let child_a = ev
        .frame_manager_mut()
        .create_frame("ChildA", 120, 80, buffer);
    let child_b = ev
        .frame_manager_mut()
        .create_frame("ChildB", 120, 80, buffer);
    let x_identity = crate::window::FrameDisplayIdentity::Graphical(
        neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::X11,
            ":99",
        )
        .expect("valid X11 display name"),
    );
    for id in [root, other, child_a, child_b] {
        let frame = ev.frame_manager_mut().get_mut(id).unwrap();
        frame.set_window_system(Some(Value::symbol("x")));
        frame.set_display_identity(x_identity.clone());
    }
    ev.frame_manager_mut()
        .get_mut(child_a)
        .unwrap()
        .parent_frame = Value::make_frame(root.0);
    ev.frame_manager_mut()
        .get_mut(child_b)
        .unwrap()
        .parent_frame = Value::make_frame(root.0);
    *state.frame_stacking.borrow_mut() = Ok(Some(vec![other, root]));

    let names = |ev: &mut Context, value: Value| {
        ev.set_variable("z-result", value);
        eval_printed(
            ev,
            "(if (listp z-result) (mapcar (lambda (f) (frame-parameter f 'name)) z-result) z-result)",
        )
    };

    let top = builtin_x_frame_list_z_order_eval(&mut ev, &[]).expect("top-level x z-order");
    assert_eq!(names(&mut ev, top), r#"("Other" "Root")"#);

    // An already-open display name string (from connection identity) resolves
    // to top-level frames instead of signaling "Display ... can't be opened".
    let by_display_name =
        builtin_x_frame_list_z_order_eval(&mut ev, &[Value::string(":99")]).expect("display name");
    assert_eq!(names(&mut ev, by_display_name), r#"("Other" "Root")"#);

    // An unknown display name still falls through to GNU's error path even if
    // the user-writable `'display` frame parameter is overwritten to match it.
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_parameter(Value::symbol("display"), Value::string(":404"));
    assert!(builtin_x_frame_list_z_order_eval(&mut ev, &[Value::string(":404")]).is_err());

    assert_eq!(
        builtin_x_frame_restack_eval(
            &mut ev,
            &[
                Value::make_frame(child_a.0),
                Value::make_frame(child_b.0),
                Value::T,
            ],
        )
        .expect("child x restack"),
        Value::T
    );
    let children = builtin_x_frame_list_z_order_eval(&mut ev, &[Value::make_frame(root.0)])
        .expect("child x z-order");
    assert_eq!(names(&mut ev, children), r#"("ChildA" "ChildB")"#);

    assert_eq!(
        builtin_x_frame_restack_eval(
            &mut ev,
            &[
                Value::make_frame(root.0),
                Value::make_frame(other.0),
                Value::T,
            ],
        )
        .expect("top-level x restack"),
        Value::T
    );
    assert_eq!(
        *state.frame_restacks.borrow(),
        vec![(root.0, other.0, true)]
    );
}

/// GNU `Fraise_frame` and `Flower_frame` (`src/frame.c:3667-3699`).
#[test]
fn raise_and_lower_frame_reach_the_window_or_reorder_children() {
    let (mut ev, state) = hosted();
    let buffer = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let root = ev.frame_manager().selected_frame().expect("selected").id;
    let mut add = |name: &str, parent: Option<crate::window::FrameId>, no_focus: bool| {
        let frames = ev.frame_manager_mut();
        let id = frames.create_frame(name, 200, 100, buffer);
        let frame = frames.get_mut(id).unwrap();
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.no_accept_focus = no_focus;
        if let Some(parent) = parent {
            frame.parent_frame = Value::make_frame(parent.0);
        }
        id
    };
    let quiet = add("quiet", None, true);
    let one = add("one", Some(root), true);
    let two = add("two", Some(root), true);
    let tty = add("tty", None, false);
    ev.frame_manager_mut()
        .get_mut(tty)
        .unwrap()
        .set_window_system(None);
    for (name, frame) in [("quiet", quiet), ("one", one), ("two", two), ("tty", tty)] {
        ev.set_variable(name, Value::make_frame(frame.0));
    }
    let top_child = |ev: &Context| {
        use crate::window::DisplayFrameManagerExt;
        ev.frame_manager().frame_tree_top_to_bottom(root)[0]
    };

    // `lower-frame` is registered in neovm-core, which these tests do not have.
    let lower = |ev: &mut Context, frame| {
        crate::emacs_core::window_cmds::lower_frame(ev, frame).expect("lower");
    };
    assert_eq!(eval_printed(&mut ev, "(raise-frame)"), "nil");
    lower(&mut ev, root);
    assert_eq!(eval_printed(&mut ev, "(raise-frame quiet)"), "nil");
    assert_eq!(
        *state.frame_moves.borrow(),
        [
            format!("raise {} focus=true", root.0),
            format!("lower {}", root.0),
            format!("raise {} focus=false", quiet.0),
        ]
    );
    state.frame_moves.borrow_mut().clear();

    // Child frames and frames without a window do not move a native window.
    assert_eq!(eval_printed(&mut ev, "(raise-frame one)"), "nil");
    assert_eq!(top_child(&ev), one);
    assert_eq!(eval_printed(&mut ev, "(raise-frame two)"), "nil");
    assert_eq!(top_child(&ev), two);
    lower(&mut ev, two);
    assert_eq!(top_child(&ev), one);
    assert_eq!(eval_printed(&mut ev, "(raise-frame tty)"), "nil");
    lower(&mut ev, tty);
    assert!(state.frame_moves.borrow().is_empty());

    // Raising shows a hidden frame. Lowering does not.
    let hidden = neovm_value::display_vocab::FrameVisibility::Invisible;
    ev.frame_manager_mut().get_mut(quiet).unwrap().visibility = hidden;
    lower(&mut ev, quiet);
    assert_eq!(ev.frame_manager().get(quiet).unwrap().visibility, hidden);
    assert_eq!(eval_printed(&mut ev, "(raise-frame quiet)"), "nil");
    let shown = ev.frame_manager().get(quiet).unwrap().visibility;
    assert!(shown.is_visible());

    // On macOS, showing a window raises it (`ns_make_frame_visible`).
    #[cfg(target_os = "macos")]
    for (parameters, focus) in [("nil", true), ("((no-focus-on-map . t))", false)] {
        eval_printed(
            &mut ev,
            &format!("(modify-frame-parameters nil '{parameters})"),
        );
        ev.frame_manager_mut().get_mut(root).unwrap().visibility = hidden;
        state.frame_moves.borrow_mut().clear();
        eval_printed(&mut ev, "(make-frame-visible)");
        assert_eq!(
            *state.frame_moves.borrow(),
            [format!("raise {} focus={focus}", root.0)]
        );
    }

    // On Windows, `w32-grab-focus-on-raise` suppresses activation when nil.
    assert!(crate::emacs_core::window_cmds::top_level_raise_requests_focus(true, None));
    assert!(crate::emacs_core::window_cmds::top_level_raise_requests_focus(true, Some(Value::T)));
    assert!(
        !crate::emacs_core::window_cmds::top_level_raise_requests_focus(true, Some(Value::NIL))
    );
    assert!(!crate::emacs_core::window_cmds::top_level_raise_requests_focus(false, Some(Value::T)));
    #[cfg(target_os = "windows")]
    {
        state.frame_moves.borrow_mut().clear();
        ev.set_variable("w32-grab-focus-on-raise", Value::NIL);
        assert_eq!(eval_printed(&mut ev, "(raise-frame)"), "nil");
        assert_eq!(
            *state.frame_moves.borrow(),
            [format!("raise {} focus=false", root.0)]
        );
        state.frame_moves.borrow_mut().clear();
        ev.set_variable("w32-grab-focus-on-raise", Value::T);
        assert_eq!(eval_printed(&mut ev, "(raise-frame)"), "nil");
        assert_eq!(
            *state.frame_moves.borrow(),
            [format!("raise {} focus=true", root.0)]
        );
    }

    let on_worker_result = eval_printed(&mut ev, &on_worker("(raise-frame quiet)"));
    assert_eq!(on_worker_result, "nil");
}
