//! S3b.1 xwidget follow-up: a Green worker's xwidget lifecycle and webkit
//! host calls (`make-xwidget`, `kill-xwidget`, `xwidget-resize`,
//! `xwidget-webkit-goto-uri`, `xwidget-webkit-execute-script`) reach main's
//! display host over the C4b host-service hop (`XwidgetHostRequest`), matching
//! GNU `src/xwidget.c` (no thread check). `kill-xwidget` defers quit so a
//! concurrent quit never leaks a native webview, and `make-xwidget` roots its
//! newly allocated xwidget `Value` across the create hop.

use crate::window::DisplayFrameManagerExt;
use neomacs_display_protocol::WebViewId;
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, XwidgetScriptRequestId,
};
use neovm_eval::emacs_core::print::print_value;
use neovm_eval::host_effect::xwidget_host::{
    WebkitHistoryNav, XwidgetFindAction, XwidgetSyntheticKey, XwidgetZoomDelta,
};
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Clone, Debug, PartialEq, Eq)]
enum XwidgetEvent {
    Create {
        id: u32,
        width: u32,
        height: u32,
    },
    Resize {
        id: u32,
        width: u32,
        height: u32,
    },
    LoadUri {
        id: u32,
        uri: String,
    },
    LoadHtml {
        id: u32,
        html: String,
        base_uri: String,
    },
    GotoHistory {
        id: u32,
        nav: WebkitHistoryNav,
    },
    Zoom {
        id: u32,
        delta: XwidgetZoomDelta,
    },
    StopLoading {
        id: u32,
    },
    Find {
        id: u32,
        action: XwidgetFindAction,
    },
    SetCookieStorageFile {
        id: u32,
        file: String,
    },
    PerformLispyEvent {
        id: u32,
        key: XwidgetSyntheticKey,
    },
    ExecuteScript {
        id: u32,
        request: u64,
        script: String,
    },
    Destroy {
        id: u32,
    },
}

#[derive(Default)]
struct XwidgetHostState {
    events: RefCell<Vec<XwidgetEvent>>,
    fail_create: Cell<bool>,
    fail_script: Cell<bool>,
}

struct RecordingXwidgetHost {
    state: Rc<XwidgetHostState>,
}

impl DisplayHost for RecordingXwidgetHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn create_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        if self.state.fail_create.get() {
            return Err("webkit backend refused create".to_owned());
        }
        self.state.events.borrow_mut().push(XwidgetEvent::Create {
            id: id.get(),
            width,
            height,
        });
        Ok(())
    }
    fn resize_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.state.events.borrow_mut().push(XwidgetEvent::Resize {
            id: id.get(),
            width,
            height,
        });
        Ok(())
    }
    fn load_webkit_xwidget_uri(&self, id: WebViewId, uri: LispString) -> Result<(), String> {
        self.state.events.borrow_mut().push(XwidgetEvent::LoadUri {
            id: id.get(),
            uri: String::from_utf8_lossy(uri.as_bytes()).into_owned(),
        });
        Ok(())
    }
    fn load_webkit_xwidget_html(
        &self,
        id: WebViewId,
        html: LispString,
        base_uri: LispString,
    ) -> Result<(), String> {
        self.state.events.borrow_mut().push(XwidgetEvent::LoadHtml {
            id: id.get(),
            html: String::from_utf8_lossy(html.as_bytes()).into_owned(),
            base_uri: String::from_utf8_lossy(base_uri.as_bytes()).into_owned(),
        });
        Ok(())
    }
    fn goto_webkit_xwidget_history(
        &self,
        id: WebViewId,
        nav: WebkitHistoryNav,
    ) -> Result<(), String> {
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::GotoHistory { id: id.get(), nav });
        Ok(())
    }
    fn zoom_webkit_xwidget(&self, id: WebViewId, delta: XwidgetZoomDelta) -> Result<(), String> {
        self.state.events.borrow_mut().push(XwidgetEvent::Zoom {
            id: id.get(),
            delta,
        });
        Ok(())
    }
    fn stop_webkit_xwidget_loading(&self, id: WebViewId) -> Result<(), String> {
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::StopLoading { id: id.get() });
        Ok(())
    }
    fn find_webkit_xwidget(&self, id: WebViewId, action: XwidgetFindAction) -> Result<(), String> {
        self.state.events.borrow_mut().push(XwidgetEvent::Find {
            id: id.get(),
            action,
        });
        Ok(())
    }
    fn set_webkit_xwidget_cookie_storage_file(
        &self,
        id: WebViewId,
        file: LispString,
    ) -> Result<(), String> {
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::SetCookieStorageFile {
                id: id.get(),
                file: String::from_utf8_lossy(file.as_bytes()).into_owned(),
            });
        Ok(())
    }
    fn perform_xwidget_lispy_event(
        &self,
        id: WebViewId,
        key: XwidgetSyntheticKey,
    ) -> Result<(), String> {
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::PerformLispyEvent { id: id.get(), key });
        Ok(())
    }
    fn execute_webkit_xwidget_script(
        &self,
        id: WebViewId,
        request: XwidgetScriptRequestId,
        script: LispString,
    ) -> Result<(), String> {
        if self.state.fail_script.get() {
            return Err("webkit backend refused script".to_owned());
        }
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::ExecuteScript {
                id: id.get(),
                request: request.get(),
                script: String::from_utf8_lossy(script.as_bytes()).into_owned(),
            });
        Ok(())
    }
    fn destroy_webkit_xwidget(&self, id: WebViewId) -> Result<(), String> {
        self.state
            .events
            .borrow_mut()
            .push(XwidgetEvent::Destroy { id: id.get() });
        Ok(())
    }
}

fn hosted() -> (Context, Rc<XwidgetHostState>) {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    ev.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget");
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let state = Rc::new(XwidgetHostState::default());
    ev.set_display_host(Box::new(RecordingXwidgetHost {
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

const LIFECYCLE_FORM: &str = r#"(let ((xw (make-xwidget 'webkit "Title" 320 200)))
  (xwidget-resize xw 640 480)
  (xwidget-webkit-goto-uri xw "https://example.com/café")
  (xwidget-webkit-execute-script xw "document.title" (lambda (_v) nil))
  (let ((before (list (xwidget-live-p xw)
                      (xwidget-size-request xw)
                      (xwidget-webkit-uri xw)
                      (length xwidget-list))))
    (kill-xwidget xw)
    (list before (xwidget-live-p xw) (length xwidget-list))))"#;

/// Fresh-World parity: all five host-touching xwidget builtins run from a
/// worker produce the exact same Lisp results and recorded host events as main.
#[test]
fn a_workers_xwidget_lifecycle_matches_main() {
    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, LIFECYCLE_FORM);
    let main_events = main_state.events.borrow().clone();
    drop(main_ev);
    assert_eq!(
        on_main,
        r#"((t (640 480) "https://example.com/café" 1) nil 0)"#
    );
    assert_eq!(main_events.len(), 5);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(LIFECYCLE_FORM));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.events.borrow(), main_events);
}

/// Host refusals on `make-xwidget` and `xwidget-webkit-execute-script` cross
/// back as main's exact `(error MESSAGE)` and clean up pending script callbacks.
#[test]
fn a_worker_sees_xwidget_host_errors_like_main() {
    let (mut main_ev, main_state) = hosted();
    main_state.fail_create.set(true);
    let main_create_err = eval_printed(
        &mut main_ev,
        r#"(condition-case e (make-xwidget 'webkit "T" 10 10) (error (car (cdr e))))"#,
    );
    main_state.fail_create.set(false);
    eval_printed(
        &mut main_ev,
        r#"(setq xw (make-xwidget 'webkit "T" 10 10))"#,
    );
    main_state.fail_script.set(true);
    let main_script_err = eval_printed(
        &mut main_ev,
        r#"(condition-case e
               (xwidget-webkit-execute-script xw "1+1" (lambda (_v) nil))
             (error (car (cdr e))))"#,
    );
    drop(main_ev);
    assert_eq!(main_create_err, r#""webkit backend refused create""#);
    assert_eq!(main_script_err, r#""webkit backend refused script""#);

    let (mut worker_ev, worker_state) = hosted();
    worker_state.fail_create.set(true);
    assert_eq!(
        eval_printed(
            &mut worker_ev,
            &on_worker(r#"(make-xwidget 'webkit "T" 10 10)"#)
        ),
        format!("(err {main_create_err})")
    );
    assert_eq!(eval_printed(&mut worker_ev, "(length xwidget-list)"), "0");

    worker_state.fail_create.set(false);
    eval_printed(
        &mut worker_ev,
        r#"(setq xw (make-xwidget 'webkit "T" 10 10))"#,
    );
    worker_state.fail_script.set(true);
    assert_eq!(
        eval_printed(
            &mut worker_ev,
            &on_worker(r#"(xwidget-webkit-execute-script xw "1+1" (lambda (_v) nil))"#)
        ),
        format!("(err {main_script_err})")
    );
}

/// A quit while a worker's `make-xwidget` waits on main delivers `quit` and
/// leaves `xwidget-list` untouched (no orphan xwidget).
#[test]
fn a_quit_during_a_workers_make_xwidget_hop_is_delivered() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, state) = hosted();
    let form = r#"(thread-join (make-thread (lambda ()
                    (condition-case nil
                        (list 'created (xwidget-live-p (make-xwidget 'webkit "T" 10 10)))
                      (quit 'quit-delivered)))))"#;
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval_printed(&mut ev, form), "quit-delivered");
    assert!(state.events.borrow().is_empty());
    assert_eq!(eval_printed(&mut ev, "(length xwidget-list)"), "0");
    assert_eq!(eval_printed(&mut ev, form), "(created t)");
    assert_eq!(state.events.borrow().len(), 1);
}

/// GNU `Fkill_xwidget` runs `kill_xwidget` under `block_input ()` with no QUIT.
/// A quit arriving while a worker's `kill-xwidget` is queued defers quit so the
/// native webview is destroyed once and `quit-flag` is set afterwards.
#[test]
fn a_quit_during_a_workers_kill_xwidget_defers_quit_and_destroys_webview() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };
    let (mut ev, state) = hosted();
    eval_printed(&mut ev, r#"(setq xw (make-xwidget 'webkit "T" 10 10))"#);
    state.events.borrow_mut().clear();

    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    let form = "(thread-join (make-thread (lambda () \
                  (let ((inhibit-quit t)) \
                    (kill-xwidget xw) \
                    (list (xwidget-live-p xw) quit-flag)))))";
    assert_eq!(eval_printed(&mut ev, form), "(nil t)");
    assert_eq!(
        *state.events.borrow(),
        vec![XwidgetEvent::Destroy { id: 1 }],
        "native webview destroyed once despite queued quit"
    );
}

/// Hop-roots: `make-xwidget` allocates the `xwidget` Value before its create
/// hop and publishes/returns it after the hop. Collection + cell reuse while
/// the worker is parked at the create hop must keep that xwidget alive.
#[test]
fn a_workers_make_xwidget_keeps_new_xwidget_rooted_across_its_create_hop() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;
    let (mut ev, state) = hosted();
    park_worker_at_next_host_call_return_for_test(
        &mut ev,
        "xwidget-worker",
        r#"(let ((xw (make-xwidget 'webkit "Rooted" 240 120)))
             (list (xwidgetp xw)
                   (xwidget-live-p xw)
                   (aref (xwidget-info xw) 1)
                   (xwidget-size-request xw)))"#,
    );
    assert_eq!(
        state.events.borrow().len(),
        1,
        "worker parked right after main served CreateWebkit"
    );
    ev.gc_collect_exact();
    eval_printed(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (cons 999 999) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    assert_eq!(
        eval_printed(&mut ev, "(thread-join xwidget-worker)"),
        r#"(t t "Rooted" (240 120))"#
    );
}

/// Unhosted owner keeps today's behaviour (no error without a display host).
#[test]
fn unhosted_xwidget_keeps_todays_behaviour() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    ev.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget");
    assert_eq!(
        eval_printed(&mut ev, LIFECYCLE_FORM),
        r#"((t (640 480) "https://example.com/café" 1) nil 0)"#
    );
}

/// Extended webkit builtins (zoom, stop-loading, load-html, goto-history,
/// incremental search, cookie storage, and synthetic lispy events) cross the
/// C4b host-service hop from a Green worker identically to main.
#[test]
fn a_workers_extended_webkit_builtins_match_main() {
    let form = r#"(let ((xw (make-xwidget 'webkit "Title" 320 200)))
      (xwidget-webkit-load-html xw "<p>hi</p>" "https://base.example/")
      (xwidget-webkit-goto-history xw 0)
      (xwidget-webkit-zoom xw 0.25)
      (xwidget-webkit-stop-loading xw)
      (xwidget-webkit-search "hi" xw t nil t)
      (xwidget-webkit-next-result xw)
      (xwidget-webkit-previous-result xw)
      (xwidget-webkit-finish-search xw)
      (xwidget-webkit-set-cookie-storage-file xw "/tmp/cookies.txt")
      (xwidget-perform-lispy-event xw 'C-left)
      (let ((hist (xwidget-webkit-back-forward-list xw)))
        (kill-xwidget xw)
        hist))"#;

    let (mut main_ev, main_state) = hosted();
    let on_main = eval_printed(&mut main_ev, form);
    let main_events = main_state.events.borrow().clone();
    drop(main_ev);
    assert_eq!(on_main, "(nil nil nil)");
    assert_eq!(main_events.len(), 12);

    let (mut worker_ev, worker_state) = hosted();
    let on_worker_result = eval_printed(&mut worker_ev, &on_worker(form));
    assert_eq!(on_worker_result, on_main);
    assert_eq!(*worker_state.events.borrow(), main_events);
}
