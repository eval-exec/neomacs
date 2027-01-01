use crate::emacs_core::xwidget::XwidgetContextExt;
use neomacs_display_protocol::WebViewId;
use neovm_eval::emacs_core::eval::keyboard::{
    FrontendLoadPhase, FrontendWebHistoryItem, FrontendWebHistorySnapshot,
    FrontendWebProcessFailure, FrontendWebValue, FrontendWebViewEvent,
};
use neovm_eval::emacs_core::eval::xwidget_host::{
    WebkitHistoryNav, XwidgetFindAction, XwidgetSyntheticKey, XwidgetZoomDelta,
};
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, XwidgetScriptRequestId,
};
use neovm_value::heap_types::LispString;
use neovm_value::intern::resolve_sym;
use neovm_value::value::{Value, eq_value, list_to_vec};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq)]
enum XwidgetHostEvent {
    Create {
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
    Resize {
        id: u32,
        width: u32,
        height: u32,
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

#[derive(Clone, Default)]
struct RecordingXwidgetDisplayHost {
    events: Arc<Mutex<Vec<XwidgetHostEvent>>>,
}

impl DisplayHost for RecordingXwidgetDisplayHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn create_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::Create {
                id: id.get(),
                width,
                height,
            });
        Ok(())
    }

    fn load_webkit_xwidget_uri(&self, id: WebViewId, uri: LispString) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::LoadUri {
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
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::LoadHtml {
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
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::GotoHistory { id: id.get(), nav });
        Ok(())
    }

    fn zoom_webkit_xwidget(&self, id: WebViewId, delta: XwidgetZoomDelta) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::Zoom {
                id: id.get(),
                delta,
            });
        Ok(())
    }

    fn stop_webkit_xwidget_loading(&self, id: WebViewId) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::StopLoading { id: id.get() });
        Ok(())
    }

    fn find_webkit_xwidget(&self, id: WebViewId, action: XwidgetFindAction) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::Find {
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
        self.events.lock().expect("xwidget host events").push(
            XwidgetHostEvent::SetCookieStorageFile {
                id: id.get(),
                file: String::from_utf8_lossy(file.as_bytes()).into_owned(),
            },
        );
        Ok(())
    }

    fn perform_xwidget_lispy_event(
        &self,
        id: WebViewId,
        key: XwidgetSyntheticKey,
    ) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::PerformLispyEvent { id: id.get(), key });
        Ok(())
    }

    fn resize_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::Resize {
                id: id.get(),
                width,
                height,
            });
        Ok(())
    }

    fn execute_webkit_xwidget_script(
        &self,
        id: WebViewId,
        request: XwidgetScriptRequestId,
        script: LispString,
    ) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::ExecuteScript {
                id: id.get(),
                request: request.get(),
                script: String::from_utf8_lossy(script.as_bytes()).into_owned(),
            });
        Ok(())
    }

    fn destroy_webkit_xwidget(&self, id: WebViewId) -> Result<(), String> {
        self.events
            .lock()
            .expect("xwidget host events")
            .push(XwidgetHostEvent::Destroy { id: id.get() });
        Ok(())
    }
}

fn eval(ctx: &mut Context, source: &str) -> Value {
    ctx.eval_str(source).expect("xwidget form should evaluate")
}

fn xwidget_context() -> Context {
    let mut ctx = crate::test_utils::new_context();
    ctx.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget in minimal test runtime");
    ctx
}

#[test]
fn stale_ready_event_cannot_replace_the_current_webview_generation() {
    let id = WebViewId::new(41);
    let mut ctx = xwidget_context();

    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready { id, generation: 2 })
            .expect("stale ready event")
    );
    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready { id, generation: 1 })
            .expect("stale ready event")
    );
    assert!(
        ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::TitleChanged {
            id,
            generation: 2,
            title: "current".to_owned(),
        })
        .expect("title change")
    );
}

#[test]
fn make_xwidget_builds_gnu_model_and_info_vector() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();

    let xwidget = eval(&mut ctx, r#"(make-xwidget 'webkit "Title" 320 200)"#);
    assert!(xwidget.is_xwidget());
    assert!(eval(&mut ctx, "(xwidget-live-p (car xwidget-list))").is_t());

    let info = eval(&mut ctx, "(xwidget-info (car xwidget-list))");
    let slots = info.as_vector_data().expect("xwidget-info vector");
    assert_eq!(slots.len(), 4);
    assert_eq!(slots.at(0), Value::symbol("webkit"));
    assert_eq!(
        slots.at(1).as_runtime_string_owned().as_deref(),
        Some("Title")
    );
    assert_eq!(slots.at(2), Value::fixnum(320));
    assert_eq!(slots.at(3), Value::fixnum(200));

    let listed = eval(&mut ctx, "(car (get-buffer-xwidgets (current-buffer)))");
    assert!(eq_value(&listed, &xwidget));
}

#[test]
fn make_xwidget_uses_sixth_arg_as_buffer_like_gnu() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();

    let result = eval(
        &mut ctx,
        r#"
(let ((current (current-buffer))
      (with-arguments (make-xwidget 'webkit "Args" 10 20 '(ignored args)))
      (with-buffer (make-xwidget 'webkit "Buffer" 10 20 nil "xwidget-target")))
  (list (eq (xwidget-buffer with-arguments) current)
        (buffer-name (xwidget-buffer with-buffer))))
"#,
    );
    let items = list_to_vec(&result).expect("result list");
    assert!(items[0].is_t());
    assert_eq!(items[1].as_utf8_str(), Some("xwidget-target"));
}

#[test]
fn xwidget_public_list_is_not_the_internal_owner_list() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();

    let xwidget = eval(&mut ctx, r#"(make-xwidget 'webkit "Title" 10 20)"#);
    eval(&mut ctx, "(setq xwidget-list nil)");
    let listed = eval(&mut ctx, "(get-buffer-xwidgets (current-buffer))");
    let items = list_to_vec(&listed).expect("proper xwidget list");
    assert_eq!(items.len(), 1);
    assert!(eq_value(&items[0], &xwidget));
}

#[test]
fn xwidget_view_lookup_defaults_an_omitted_or_nil_window_to_the_selected_window() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();

    let result = eval(
        &mut ctx,
        r#"
(let ((xw (make-xwidget 'webkit "Title" 10 20)))
  (list (xwidget-view-lookup xw)
        (xwidget-view-lookup xw nil)))
"#,
    );

    assert_eq!(
        list_to_vec(&result).expect("lookup results"),
        vec![Value::NIL; 2]
    );
}

#[test]
fn xwidget_plist_query_flag_resize_and_kill_follow_gnu_slots() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();

    eval(
        &mut ctx,
        r#"(setq xw-test (make-xwidget 'webkit "Title" 10 20))"#,
    );
    let result = eval(
        &mut ctx,
        r#"
(progn
  (set-xwidget-plist xw-test '(a 1 b 2))
  (set-xwidget-query-on-exit-flag xw-test nil)
  (xwidget-resize xw-test 30 40)
  (list (xwidget-plist xw-test)
        (xwidget-query-on-exit-flag xw-test)
        (xwidget-size-request xw-test)))
"#,
    );
    let items = list_to_vec(&result).expect("proper result list");
    assert_eq!(
        list_to_vec(&items[0]).expect("plist"),
        vec![
            Value::symbol("a"),
            Value::fixnum(1),
            Value::symbol("b"),
            Value::fixnum(2),
        ]
    );
    assert!(items[1].is_nil());
    assert_eq!(
        list_to_vec(&items[2]).expect("size"),
        vec![Value::fixnum(30), Value::fixnum(40)]
    );

    let killed = eval(
        &mut ctx,
        r#"
(progn
  (kill-xwidget xw-test)
  (list (xwidget-live-p xw-test)
        (xwidget-buffer xw-test)
        (get-buffer-xwidgets (current-buffer))))
"#,
    );
    assert_eq!(
        list_to_vec(&killed).expect("kill result"),
        vec![Value::NIL, Value::NIL, Value::NIL]
    );
}

#[test]
fn make_xwidget_accepts_only_gnu_webkit_type() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::new_context();

    let err = ctx
        .eval_str(r#"(make-xwidget 'video "Title" 10 20)"#)
        .expect_err("GNU make-xwidget accepts only webkit");
    let neovm_value::error::EvalError::Signal { symbol, data, .. } = err else {
        panic!("make-xwidget should signal error");
    };
    assert_eq!(resolve_sym(symbol), "error");
    assert_eq!(data, vec![Value::string("Bad xwidget type")]);
}

#[test]
fn make_xwidget_requires_interned_gnu_webkit_symbol() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::new_context();

    let err = ctx
        .eval_str(r#"(make-xwidget (make-symbol "webkit") "Title" 10 20)"#)
        .expect_err("GNU make-xwidget compares against Qwebkit by identity");
    let neovm_value::error::EvalError::Signal { symbol, data, .. } = err else {
        panic!("make-xwidget should signal error");
    };
    assert_eq!(resolve_sym(symbol), "error");
    assert_eq!(data, vec![Value::string("Bad xwidget type")]);
}

#[test]
fn xwidget_webkit_lifecycle_uses_gnu_model_id() {
    crate::test_utils::init_test_tracing();
    let host = RecordingXwidgetDisplayHost::default();
    let events = Arc::clone(&host.events);
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(host));

    let result = eval(
        &mut ctx,
        r#"
(progn
  (setq xw-test (make-xwidget 'webkit "Title" 10 20))
  (xwidget-webkit-goto-uri xw-test "https://example.com")
  (xwidget-resize xw-test 30 40)
  (prog1
      (list (xwidget-webkit-uri xw-test)
            (xwidget-webkit-title xw-test))
    (kill-xwidget xw-test)))
"#,
    );

    let values = list_to_vec(&result).expect("result list");
    assert_eq!(values[0].as_utf8_str(), Some("https://example.com"));
    assert_eq!(values[1].as_utf8_str(), Some(""));

    assert_eq!(
        *events.lock().expect("xwidget host events"),
        vec![
            XwidgetHostEvent::Create {
                id: 1,
                width: 10,
                height: 20,
            },
            XwidgetHostEvent::LoadUri {
                id: 1,
                uri: "https://example.com".to_owned(),
            },
            XwidgetHostEvent::Resize {
                id: 1,
                width: 30,
                height: 40,
            },
            XwidgetHostEvent::Destroy { id: 1 },
        ]
    );
}

/// GNU reads WebKitGTK's `estimated-load-progress' property, which a new
/// load resets; nothing is finished until the engine says so.  Dispatching a
/// navigation therefore resets the reported progress to 0.0, and only
/// generation-qualified measurements from the backend move it.
#[test]
fn xwidget_webkit_goto_uri_resets_progress_until_the_backend_measures_it() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));

    let result = eval(
        &mut ctx,
        r#"
(setq xw-progress-test (make-xwidget 'webkit "Title" 10 20))
(list (xwidget-webkit-estimated-load-progress xw-progress-test)
      (progn (xwidget-webkit-goto-uri xw-progress-test "https://example.com")
             (xwidget-webkit-estimated-load-progress xw-progress-test)))
"#,
    );
    let values = list_to_vec(&result).expect("result list");
    assert_eq!(values[0].as_float(), Some(0.0), "before any navigation");
    assert_eq!(
        values[1].as_float(),
        Some(0.0),
        "dispatch starts a load; it does not finish one"
    );

    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::LoadProgressChanged {
        id: WebViewId::new(1),
        generation: 1,
        progress: 0.35,
    })
    .unwrap();
    assert_eq!(
        eval(
            &mut ctx,
            "(xwidget-webkit-estimated-load-progress xw-progress-test)"
        )
        .as_float(),
        Some(0.35),
        "a measured value is what Lisp reads"
    );
    eval(&mut ctx, "(kill-xwidget xw-progress-test)");
}

/// GNU's `webkit_view_load_changed_cb' (src/xwidget.c:2427-2447) stores an
/// `(xwidget-event load-changed XWIDGET STRING)' input event for every load
/// phase, and `xwidget-webkit-callback' in lisp/xwidget.el depends on it: it
/// keys its progress timer on the first phase and renames the buffer on
/// "load-finished".  The event goes through `special-event-map' like any
/// other, so the test binds the handler the way xwidget.el does.
/// GNU `store_xwidget_download_callback_event` (src/xwidget.c:2297-2315),
/// handled by `xwidget-webkit-callback` in lisp/xwidget.el.
#[test]
fn download_requests_reach_lisp_as_gnu_xwidget_events() {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::runtime_startup_context();
    ctx.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget in the startup runtime");
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));
    eval(
        &mut ctx,
        r#"
(setq xw-download-test (make-xwidget 'webkit "Title" 10 20)
      xw-download-events nil)
(define-key special-event-map [xwidget-event]
  (lambda () (interactive) (push last-input-event xw-download-events)))
"#,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();
    // Generation 0 is a browser that was replaced: dropped.
    for generation in [0, 1] {
        ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::DownloadRequested {
            id: WebViewId::new(1),
            generation,
            uri: format!("http://localhost/{generation}"),
            mime_type: "application/octet-stream".to_owned(),
            file_name: "caf\u{e9}.bin".to_owned(),
        })
        .unwrap();
        eval(&mut ctx, "(read-event nil nil 0.1)");
    }

    let result = eval(
        &mut ctx,
        r#"
(mapcar (lambda (ev) (list (car ev) (nth 1 ev) (eq (nth 2 ev) xw-download-test) (nthcdr 3 ev)))
        xw-download-events)
"#,
    );
    let expected = eval(
        &mut ctx,
        r#"'((xwidget-event download-callback t
     ("http://localhost/1" "application/octet-stream" "caf\u00e9.bin")))"#,
    );
    assert!(
        neovm_value::value::equal_value(&result, &expected, 0),
        "GNU event shape: {}",
        neovm_eval::emacs_core::print::print_value(&result)
    );
    eval(&mut ctx, "(kill-xwidget xw-download-test)");
}

#[test]
fn load_changed_events_reach_lisp_as_gnu_xwidget_events() {
    crate::test_utils::init_test_tracing();
    // `special-event-map' dispatch runs `command-execute', so this needs the
    // startup runtime rather than the bare evaluator the other tests use.
    let mut ctx = crate::test_utils::runtime_startup_context();
    ctx.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget in the startup runtime");
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));
    eval(
        &mut ctx,
        r#"
(setq xw-load-test (make-xwidget 'webkit "Title" 10 20)
      xw-load-events nil)
(define-key special-event-map [xwidget-event]
  (lambda () (interactive) (push last-input-event xw-load-events)))
"#,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();

    // A stale generation is a callback for a replaced browser: dropped.
    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::LoadChanged {
            id: WebViewId::new(1),
            generation: 0,
            phase: FrontendLoadPhase::Finished,
        })
        .unwrap()
    );
    for phase in [FrontendLoadPhase::Started, FrontendLoadPhase::Finished] {
        ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::LoadChanged {
            id: WebViewId::new(1),
            generation: 1,
            phase,
        })
        .unwrap();
        eval(&mut ctx, "(read-event nil nil 1)");
    }

    let result = eval(
        &mut ctx,
        r#"
(mapcar (lambda (ev) (list (car ev) (nth 1 ev) (eq (nth 2 ev) xw-load-test) (nth 3 ev)))
        (reverse xw-load-events))
"#,
    );
    let expected = eval(
        &mut ctx,
        r#"'((xwidget-event load-changed t "load-started")
    (xwidget-event load-changed t "load-finished"))"#,
    );
    assert!(
        neovm_value::value::equal_value(&result, &expected, 0),
        "GNU event shape, in order: {}",
        neovm_eval::emacs_core::print::print_value(&result)
    );
    assert_eq!(
        eval(
            &mut ctx,
            "(xwidget-webkit-estimated-load-progress xw-load-test)"
        )
        .as_float(),
        Some(1.0),
        "load-finished pins the progress GNU would report"
    );
    eval(&mut ctx, "(kill-xwidget xw-load-test)");
}

/// GNU retains FUN until asynchronous JavaScript success, then invokes it on
/// the evaluator event loop with the converted result.
#[test]
fn xwidget_webkit_execute_script_accepts_fun_and_routes_both_forms() {
    crate::test_utils::init_test_tracing();
    let host = RecordingXwidgetDisplayHost::default();
    let events = Arc::clone(&host.events);
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(host));

    let result = eval(
        &mut ctx,
        r#"
(let ((xw (make-xwidget 'webkit "Title" 10 20)))
  (prog1
      (list (condition-case e
                (xwidget-webkit-execute-script xw "1 + 1" (lambda (_value) nil))
              (error (car e)))
            (xwidget-webkit-execute-script xw "window.scrollTo(0, 0)"))
    (kill-xwidget xw)))
"#,
    );
    let values = list_to_vec(&result).expect("result list");
    assert!(values[0].is_nil(), "GNU accepts FUN and returns nil");
    assert!(values[1].is_nil(), "without FUN the subr returns nil");

    let recorded = events.lock().expect("xwidget host events");
    let scripts: Vec<&XwidgetHostEvent> = recorded
        .iter()
        .filter(|e| matches!(e, XwidgetHostEvent::ExecuteScript { .. }))
        .collect();
    assert_eq!(
        scripts,
        vec![
            &XwidgetHostEvent::ExecuteScript {
                id: 1,
                request: 1,
                script: "1 + 1".to_owned(),
            },
            &XwidgetHostEvent::ExecuteScript {
                id: 1,
                request: 2,
                script: "window.scrollTo(0, 0)".to_owned(),
            },
        ],
        "both callback and fire-and-forget scripts reach the host"
    );
}

#[test]
fn xwidget_webkit_execute_script_invokes_fun_after_success() {
    crate::test_utils::init_test_tracing();
    let host = RecordingXwidgetDisplayHost::default();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(host));

    eval(
        &mut ctx,
        r##"
(setq xw-script-result 'pending
      xw-script-test (make-xwidget 'webkit "Title" 10 20))
"##,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();
    let result = eval(
        &mut ctx,
        r##"
(xwidget-webkit-execute-script
 xw-script-test
 "1 + 1"
 (lambda (value) (setq xw-script-result value)))
"##,
    );
    assert!(result.is_nil());

    assert!(
        ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::ScriptFinished {
            view: WebViewId::new(1),
            generation: 1,
            request: 1,
            result: Ok(FrontendWebValue::Number(2.0)),
        })
        .unwrap(),
        "callback execution can mutate displayed Lisp state"
    );
    assert_eq!(eval(&mut ctx, "xw-script-result").as_float(), Some(2.0));
    eval(&mut ctx, "(kill-xwidget xw-script-test)");
}

#[test]
fn web_process_failure_discards_pending_script_callbacks() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));
    eval(
        &mut ctx,
        r##"
(setq xw-script-result 'pending
      xw-script-test (make-xwidget 'webkit "Title" 10 20))
"##,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();
    eval(
        &mut ctx,
        r##"
(xwidget-webkit-execute-script
 xw-script-test
 "slowOperation()"
 (lambda (value) (setq xw-script-result value)))
"##,
    );

    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::ProcessFailed {
            id: WebViewId::new(1),
            generation: 1,
            failure: FrontendWebProcessFailure::Crashed,
        })
        .unwrap()
    );
    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::ScriptFinished {
            view: WebViewId::new(1),
            generation: 1,
            request: 1,
            result: Ok(FrontendWebValue::String("too late".to_owned())),
        })
        .unwrap()
    );
    assert!(eq_value(
        &eval(&mut ctx, "xw-script-result"),
        &Value::symbol("pending")
    ));
    eval(&mut ctx, "(kill-xwidget xw-script-test)");
}

#[test]
fn xwidget_webkit_frame_dropped_preserves_pending_script_callbacks() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));
    eval(
        &mut ctx,
        r##"
(setq xw-script-result 'pending
      xw-script-test (make-xwidget 'webkit "Title" 10 20))
"##,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();
    eval(
        &mut ctx,
        r##"
(xwidget-webkit-execute-script
 xw-script-test
 "document.title"
 (lambda (value) (setq xw-script-result value)))
"##,
    );

    assert!(
        !ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::FrameDropped {
            id: WebViewId::new(1),
            generation: 1,
            error: "software pixel import unavailable".to_owned(),
        })
        .unwrap()
    );
    assert!(
        ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::ScriptFinished {
            view: WebViewId::new(1),
            generation: 1,
            request: 1,
            result: Ok(FrontendWebValue::String("still alive".to_owned())),
        })
        .unwrap()
    );
    assert_eq!(
        eval(&mut ctx, "xw-script-result").as_utf8_str(),
        Some("still alive")
    );
    eval(&mut ctx, "(kill-xwidget xw-script-test)");
}

#[test]
fn all_eleven_gnu_xwidget_webkit_builtins_are_defined_and_validate_contracts() {
    crate::test_utils::init_test_tracing();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(RecordingXwidgetDisplayHost::default()));

    let missing = eval(
        &mut ctx,
        r##"
(let ((names '(xwidget-perform-lispy-event
               xwidget-webkit-goto-history
               xwidget-webkit-zoom
               xwidget-webkit-search
               xwidget-webkit-next-result
               xwidget-webkit-previous-result
               xwidget-webkit-finish-search
               xwidget-webkit-load-html
               xwidget-webkit-back-forward-list
               xwidget-webkit-set-cookie-storage-file
               xwidget-webkit-stop-loading))
      (missing nil))
  (while names
    (let ((name (car names)))
      (if (null (fboundp name))
          (setq missing (cons name missing))))
    (setq names (cdr names)))
  (nreverse missing))
"##,
    );
    assert!(
        missing.is_nil(),
        "expected all 11 GNU src/xwidget.c builtins to be fboundp, missing: {missing:?}"
    );
}

#[test]
fn xwidget_webkit_history_zoom_stop_html_search_cookies_and_lispy_events_match_gnu_contracts() {
    use std::num::NonZeroI32;

    crate::test_utils::init_test_tracing();
    let host = RecordingXwidgetDisplayHost::default();
    let mut ctx = xwidget_context();
    ctx.set_display_host(Box::new(host.clone()));

    eval(
        &mut ctx,
        r#"(setq xw (make-xwidget 'webkit "Title" 320 240))"#,
    );
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::Ready {
        id: WebViewId::new(1),
        generation: 1,
    })
    .unwrap();

    // 1. Empty history list -> (nil nil nil), and non-zero goto-history signals GNU error.
    let empty_hist = eval(
        &mut ctx,
        r#"(equal (xwidget-webkit-back-forward-list xw) '(nil nil nil))"#,
    );
    assert!(empty_hist.is_t());
    let missing_err = eval(
        &mut ctx,
        r#"(condition-case err (xwidget-webkit-goto-history xw -1) (error (car (cdr err))))"#,
    );
    assert_eq!(
        missing_err.as_utf8_str(),
        Some("There is no item at this index")
    );

    // 2. Populated history snapshot -> GNU ordering ((-1 ..) (-2 ..)), (0 ..), ((1 ..)),
    //    respecting optional LIMIT, and enabling relative goto-history.
    ctx.apply_xwidget_frontend_event(&FrontendWebViewEvent::HistoryChanged {
        id: WebViewId::new(1),
        generation: 1,
        history: FrontendWebHistorySnapshot {
            back: vec![
                FrontendWebHistoryItem {
                    title: "Prev".to_owned(),
                    uri: "https://prev.example/".to_owned(),
                },
                FrontendWebHistoryItem {
                    title: "Older".to_owned(),
                    uri: "https://older.example/".to_owned(),
                },
            ],
            current: Some(FrontendWebHistoryItem {
                title: "Current".to_owned(),
                uri: "https://cur.example/".to_owned(),
            }),
            forward: vec![FrontendWebHistoryItem {
                title: "Next".to_owned(),
                uri: "https://next.example/".to_owned(),
            }],
        },
    })
    .unwrap();
    let full_hist = eval(
        &mut ctx,
        r#"(equal (xwidget-webkit-back-forward-list xw)
                  '(((-1 "Prev" "https://prev.example/")
                     (-2 "Older" "https://older.example/"))
                    (0 "Current" "https://cur.example/")
                    ((1 "Next" "https://next.example/"))))"#,
    );
    assert!(full_hist.is_t());
    let limited_hist = eval(
        &mut ctx,
        r#"(equal (xwidget-webkit-back-forward-list xw 1)
                  '(((-1 "Prev" "https://prev.example/"))
                    (0 "Current" "https://cur.example/")
                    ((1 "Next" "https://next.example/"))))"#,
    );
    assert!(limited_hist.is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-goto-history xw 0))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-goto-history xw -2))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-goto-history xw 1))").is_t());
    let oob_err = eval(
        &mut ctx,
        r#"(condition-case err (xwidget-webkit-goto-history xw -3) (error (car (cdr err))))"#,
    );
    assert_eq!(
        oob_err.as_utf8_str(),
        Some("There is no item at this index")
    );

    // 3. Zoom: float dispatches, non-float is a silent no-op returning nil (GNU src/xwidget.c:3178).
    assert!(eval(&mut ctx, "(null (xwidget-webkit-zoom xw 0.1))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-zoom xw -0.1))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-zoom xw 1))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-zoom xw nil))").is_t());

    // 4. Stop loading, load-html (default and explicit base-uri), cookie storage file.
    assert!(eval(&mut ctx, "(null (xwidget-webkit-stop-loading xw))").is_t());
    assert!(
        eval(
            &mut ctx,
            r#"(null (xwidget-webkit-load-html xw "<p>hi</p>"))"#
        )
        .is_t()
    );
    assert!(
        eval(
            &mut ctx,
            r#"(null (xwidget-webkit-load-html xw "<p>hi</p>" "https://base.example/"))"#
        )
        .is_t()
    );
    assert!(
        eval(
            &mut ctx,
            r#"(let ((default-directory "/tmp/neomacs-cookie-dir/"))
                 (null (xwidget-webkit-set-cookie-storage-file xw "cookies.txt")))"#
        )
        .is_t()
    );
    // GNU validates XWIDGET before LIMIT in xwidget-webkit-back-forward-list.
    let bad_xw_before_limit = eval(
        &mut ctx,
        r#"(condition-case err (xwidget-webkit-back-forward-list 'not-a-widget -5) (wrong-type-argument (car (cdr err))))"#,
    );
    assert_eq!(bad_xw_before_limit, Value::symbol("xwidget-live-p"));

    // 5. Incremental search lifecycle + GNU "Widget has no ongoing search operation" guard.
    for fn_name in [
        "xwidget-webkit-next-result",
        "xwidget-webkit-previous-result",
        "xwidget-webkit-finish-search",
    ] {
        let err = eval(
            &mut ctx,
            &format!("(condition-case err ({fn_name} xw) (error (car (cdr err))))"),
        );
        assert_eq!(
            err.as_utf8_str(),
            Some("Widget has no ongoing search operation")
        );
    }
    assert!(
        eval(
            &mut ctx,
            r#"(null (xwidget-webkit-search "needle" xw t nil t))"#
        )
        .is_t()
    );
    assert!(eval(&mut ctx, "(null (xwidget-webkit-next-result xw))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-previous-result xw))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-webkit-finish-search xw))").is_t());
    let after_finish_err = eval(
        &mut ctx,
        r#"(condition-case err (xwidget-webkit-next-result xw) (error (car (cdr err))))"#,
    );
    assert_eq!(
        after_finish_err.as_utf8_str(),
        Some("Widget has no ongoing search operation")
    );

    // 6. xwidget-perform-lispy-event: omitted/nil frame still enforces window-system
    //    frame check (matching GNU decode_live_frame + FRAME_WINDOW_P).
    let tty_err = eval(
        &mut ctx,
        "(condition-case err (xwidget-perform-lispy-event xw ?a) (error (car (cdr err))))",
    );
    assert_eq!(
        tty_err.as_utf8_str(),
        Some("Window system frame should be used")
    );
    {
        use neovm_display::window::DisplayFrameManagerExt;
        let buf = ctx.edit.buffers.current_buffer().unwrap().id();
        let gui_frame = ctx.frame_manager_mut().create_frame("GUI", 800, 600, buf);
        ctx.frame_manager_mut()
            .get_mut(gui_frame)
            .unwrap()
            .set_window_system(Some(Value::symbol("neo")));
        ctx.frame_manager_mut().select_frame(gui_frame);
    }
    assert!(eval(&mut ctx, "(null (xwidget-perform-lispy-event xw ?a))").is_t());
    assert!(eval(&mut ctx, "(null (xwidget-perform-lispy-event xw ?\\C-a))").is_t());
    assert!(
        eval(
            &mut ctx,
            "(null (xwidget-perform-lispy-event xw 'C-M-left))"
        )
        .is_t()
    );
    assert!(
        eval(
            &mut ctx,
            "(null (xwidget-perform-lispy-event xw 'unknown-key))"
        )
        .is_t()
    );
    let bad_frame = eval(
        &mut ctx,
        "(condition-case err (xwidget-perform-lispy-event xw ?a 'not-a-frame) (wrong-type-argument (car (cdr err))))",
    );
    assert_eq!(bad_frame, Value::symbol("frame-live-p"));

    eval(&mut ctx, "(kill-xwidget xw)");

    let recorded = host.events.lock().expect("xwidget host events").clone();
    assert!(recorded.contains(&XwidgetHostEvent::GotoHistory {
        id: 1,
        nav: WebkitHistoryNav::Reload,
    }));
    assert!(recorded.contains(&XwidgetHostEvent::GotoHistory {
        id: 1,
        nav: WebkitHistoryNav::Relative(NonZeroI32::new(-2).unwrap()),
    }));
    assert!(recorded.contains(&XwidgetHostEvent::GotoHistory {
        id: 1,
        nav: WebkitHistoryNav::Relative(NonZeroI32::new(1).unwrap()),
    }));
    let zoom_events: Vec<_> = recorded
        .iter()
        .filter(|e| matches!(e, XwidgetHostEvent::Zoom { .. }))
        .collect();
    assert_eq!(
        zoom_events,
        vec![
            &XwidgetHostEvent::Zoom {
                id: 1,
                delta: XwidgetZoomDelta::new(0.1).unwrap(),
            },
            &XwidgetHostEvent::Zoom {
                id: 1,
                delta: XwidgetZoomDelta::new(-0.1).unwrap(),
            },
        ],
        "non-float zoom arguments must not dispatch"
    );
    assert!(recorded.contains(&XwidgetHostEvent::StopLoading { id: 1 }));
    assert!(recorded.contains(&XwidgetHostEvent::LoadHtml {
        id: 1,
        html: "<p>hi</p>".to_owned(),
        base_uri: "about:blank".to_owned(),
    }));
    assert!(recorded.contains(&XwidgetHostEvent::LoadHtml {
        id: 1,
        html: "<p>hi</p>".to_owned(),
        base_uri: "https://base.example/".to_owned(),
    }));
    assert!(recorded.contains(&XwidgetHostEvent::SetCookieStorageFile {
        id: 1,
        file: "/tmp/neomacs-cookie-dir/cookies.txt".to_owned(),
    }));
    assert!(recorded.contains(&XwidgetHostEvent::Find {
        id: 1,
        action: XwidgetFindAction::Search {
            query: "needle".to_owned(),
            case_insensitive: true,
            backwards: false,
            wrap_around: true,
        },
    }));
    assert!(recorded.contains(&XwidgetHostEvent::Find {
        id: 1,
        action: XwidgetFindAction::Next,
    }));
    assert!(recorded.contains(&XwidgetHostEvent::Find {
        id: 1,
        action: XwidgetFindAction::Previous,
    }));
    assert!(recorded.contains(&XwidgetHostEvent::Find {
        id: 1,
        action: XwidgetFindAction::Finish,
    }));
    assert!(recorded.contains(&XwidgetHostEvent::PerformLispyEvent {
        id: 1,
        key: XwidgetSyntheticKey {
            key_value: b'a' as u32,
            shift: false,
            control: false,
            alt: false,
            meta: false,
            super_key: false,
        },
    }));
    assert!(recorded.contains(&XwidgetHostEvent::PerformLispyEvent {
        id: 1,
        key: XwidgetSyntheticKey {
            key_value: b'a' as u32,
            shift: false,
            control: true,
            alt: false,
            meta: false,
            super_key: false,
        },
    }));
    assert!(recorded.contains(&XwidgetHostEvent::PerformLispyEvent {
        id: 1,
        key: XwidgetSyntheticKey {
            key_value: 0xff51,
            shift: false,
            control: true,
            alt: false,
            meta: true,
            super_key: false,
        },
    }));
}
