//! S3b.1 class 7: Neomacs-only host features on a Green worker signal an
//! explicit error (`"...: no GUI display host in this session"`) instead of
//! silently no-oping or diverging from main's display host, and `visual_config`
//! is shared World state rather than a per-Context copy.

use crate::window::DisplayFrameManagerExt;
#[cfg(feature = "xwidgets")]
use neomacs_display_protocol::WebViewId;
use neomacs_display_protocol::{ModifierPolicy, VisualConfig};
#[cfg(feature = "xwidgets")]
use neovm_eval::emacs_core::eval::XwidgetScriptRequestId;
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, ShaderSurfaceCreateRequest,
};
use neovm_eval::emacs_core::print::print_value;
#[cfg(feature = "xwidgets")]
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Default)]
struct NeoHostState {
    uniforms: RefCell<Vec<(u32, String)>>,
    destroys: RefCell<Vec<u32>>,
    scroll_indicators: RefCell<Vec<bool>>,
    extra_spacing: RefCell<Vec<(f32, f32)>>,
    modifier_policies: RefCell<Vec<ModifierPolicy>>,
    visual_configs: RefCell<Vec<VisualConfig>>,
    #[cfg(feature = "xwidgets")]
    xwidget_creates: RefCell<Vec<u32>>,
    #[cfg(feature = "xwidgets")]
    xwidget_resizes: RefCell<Vec<(u32, u32, u32)>>,
    #[cfg(feature = "xwidgets")]
    xwidget_uris: RefCell<Vec<(u32, String)>>,
    #[cfg(feature = "xwidgets")]
    xwidget_scripts: RefCell<Vec<(u32, u64, String)>>,
    #[cfg(feature = "xwidgets")]
    xwidget_destroys: RefCell<Vec<u32>>,
}

struct NeoRecordingHost {
    state: Rc<NeoHostState>,
}

impl DisplayHost for NeoRecordingHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn create_shader_surface(&self, _request: ShaderSurfaceCreateRequest) -> Result<u32, String> {
        Ok(42)
    }
    fn set_shader_surface_uniform(
        &self,
        id: u32,
        name: &str,
        _value: [f32; 4],
    ) -> Result<(), String> {
        self.state.uniforms.borrow_mut().push((id, name.to_owned()));
        Ok(())
    }
    fn destroy_shader_surface(&self, id: u32) -> Result<(), String> {
        self.state.destroys.borrow_mut().push(id);
        Ok(())
    }
    fn set_scroll_indicators(&mut self, enabled: bool) -> Result<(), String> {
        self.state.scroll_indicators.borrow_mut().push(enabled);
        Ok(())
    }
    fn set_extra_spacing(&mut self, line_spacing: f32, letter_spacing: f32) -> Result<(), String> {
        self.state
            .extra_spacing
            .borrow_mut()
            .push((line_spacing, letter_spacing));
        Ok(())
    }
    fn set_modifier_policy(&mut self, policy: ModifierPolicy) -> Result<(), String> {
        self.state.modifier_policies.borrow_mut().push(policy);
        Ok(())
    }
    fn set_visual_config(&mut self, config: VisualConfig) -> Result<(), String> {
        self.state.visual_configs.borrow_mut().push(config);
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn create_webkit_xwidget(
        &self,
        id: WebViewId,
        _width: u32,
        _height: u32,
    ) -> Result<(), String> {
        self.state.xwidget_creates.borrow_mut().push(id.get());
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn resize_webkit_xwidget(&self, id: WebViewId, width: u32, height: u32) -> Result<(), String> {
        self.state
            .xwidget_resizes
            .borrow_mut()
            .push((id.get(), width, height));
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn load_webkit_xwidget_uri(&self, id: WebViewId, uri: LispString) -> Result<(), String> {
        self.state.xwidget_uris.borrow_mut().push((
            id.get(),
            String::from_utf8_lossy(uri.as_bytes()).into_owned(),
        ));
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn execute_webkit_xwidget_script(
        &self,
        id: WebViewId,
        request: XwidgetScriptRequestId,
        script: LispString,
    ) -> Result<(), String> {
        self.state.xwidget_scripts.borrow_mut().push((
            id.get(),
            request.get(),
            String::from_utf8_lossy(script.as_bytes()).into_owned(),
        ));
        Ok(())
    }
    #[cfg(feature = "xwidgets")]
    fn destroy_webkit_xwidget(&self, id: WebViewId) -> Result<(), String> {
        self.state.xwidget_destroys.borrow_mut().push(id.get());
        Ok(())
    }
}

fn hosted() -> (Context, Rc<NeoHostState>) {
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
    let state = Rc::new(NeoHostState::default());
    ev.set_display_host(Box::new(NeoRecordingHost {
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

fn on_worker_capture(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e (list 'ok {form}) (error (list 'err (car (cdr e))))))))"
    )
}

/// Gate row: a worker's `neomacs-surface-set-uniform` (and
/// `neomacs-surface-destroy`) signals `"<fn>: no GUI display host in this
/// session"` instead of returning nil; main's direct path is unchanged.
#[test]
fn a_workers_shader_surface_mutations_signal_instead_of_returning_nil() {
    let (mut ev, state) = hosted();
    assert_eq!(eval_printed(&mut ev, "(neomacs-surface-available-p)"), "t");
    assert_eq!(
        eval_printed(
            &mut ev,
            r#"(progn
                 (setq neo-surface (neomacs-surface-create :width 8 :height 8 :shader "stub"))
                 (neomacs-surface-set-uniform neo-surface 'speed 1.0)
                 'ok)"#
        ),
        "ok"
    );
    assert_eq!(*state.uniforms.borrow(), vec![(42, "speed".to_owned())]);

    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-surface-set-uniform neo-surface 'speed 3.5)")
        ),
        r#"(err "neomacs-surface-set-uniform: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-surface-destroy neo-surface)")
        ),
        r#"(err "neomacs-surface-destroy: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(&mut ev, &on_worker_capture("(neomacs-surface-available-p)")),
        "(ok nil)"
    );
    // Neither worker call reached main's host.
    assert_eq!(state.uniforms.borrow().len(), 1);
    assert!(state.destroys.borrow().is_empty());

    // Main's destroy still works directly.
    assert_eq!(
        eval_printed(&mut ev, "(neomacs-surface-destroy neo-surface)"),
        "nil"
    );
    assert_eq!(*state.destroys.borrow(), vec![42]);
}

/// Chrome and modifier-policy controls signal on a hosted Green worker instead
/// of silently no-oping, while keeping main's direct path and unhosted
/// startup behaviour unchanged.
#[test]
fn a_workers_chrome_and_modifier_policy_calls_signal_instead_of_no_op() {
    let (mut ev, state) = hosted();
    assert_eq!(
        eval_printed(
            &mut ev,
            "(progn
               (neomacs-set-scroll-indicators t)
               (neomacs-set-extra-spacing 4 2)
               (neomacs-set-modifier-policy)
               'ok)"
        ),
        "ok"
    );
    assert_eq!(*state.scroll_indicators.borrow(), vec![true]);
    assert_eq!(*state.extra_spacing.borrow(), vec![(4.0, 2.0)]);
    assert_eq!(state.modifier_policies.borrow().len(), 1);

    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-set-scroll-indicators nil)")
        ),
        r#"(err "neomacs-set-scroll-indicators: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-set-extra-spacing 1 1)")
        ),
        r#"(err "neomacs-set-extra-spacing: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(&mut ev, &on_worker_capture("(neomacs-set-modifier-policy)")),
        r#"(err "neomacs-set-modifier-policy: no GUI display host in this session")"#
    );
    drop(ev);

    // Unhosted owner keeps today's behaviour (term/neo-win.el loads without a host).
    let mut unhosted = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval_printed(
            &mut unhosted,
            "(list (neomacs-set-scroll-indicators t)
                   (neomacs-set-extra-spacing 0 0)
                   (neomacs-set-modifier-policy))"
        ),
        "(nil nil nil)"
    );
}

/// `visual_config` is World state (not per-Context): main and workers observe
/// one snapshot; in a hosted session a worker's `neomacs--effect-set` /
/// `neomacs--effects-apply` signals instead of silently diverging from the
/// host, and in an unhosted session a worker's edit is visible on main.
#[test]
fn visual_config_is_world_state_and_hosted_worker_writes_signal() {
    let (mut ev, state) = hosted();
    state.visual_configs.borrow_mut().clear();

    assert_eq!(
        eval_printed(
            &mut ev,
            "(progn (neomacs--effect-set 'cursor-glow :enabled t :radius 48) 'ok)"
        ),
        "ok"
    );
    assert_eq!(state.visual_configs.borrow().len(), 1);

    // Worker reads main's visual_config through the shared World slot.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(
                "(let ((cfg (neomacs-effect-get 'cursor-glow)))
                   (list (plist-get cfg :enabled) (plist-get cfg :radius)))"
            )
        ),
        "(ok (t 48.0))"
    );

    // Hosted worker writes signal explicitly and leave World visual_config untouched.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs--effect-set 'cursor-glow :enabled nil)")
        ),
        r#"(err "neomacs--effect-set: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs--effects-apply '((rain-effect :enabled t)))")
        ),
        r#"(err "neomacs--effects-apply: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            "(let ((cfg (neomacs-effect-get 'cursor-glow)))
               (list (plist-get cfg :enabled) (plist-get cfg :radius)))"
        ),
        "(t 48.0)"
    );
    assert_eq!(state.visual_configs.borrow().len(), 1);
    drop(ev);

    // Unhosted Green World: worker's `neomacs--effect-set` writes the shared World copy
    // and main reads it back.
    let mut unhosted = Context::new(crate::test_utils::unit_runtime());
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut unhosted)
        .expect("green runtime starts");
    assert_eq!(
        eval_printed(
            &mut unhosted,
            &on_worker_capture("(neomacs--effect-set 'cursor-glow :enabled t :radius 36)")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(
            &mut unhosted,
            "(let ((cfg (neomacs-effect-get 'cursor-glow)))
               (list (plist-get cfg :enabled) (plist-get cfg :radius)))"
        ),
        "(t 36.0)"
    );
}

/// All five host-touching xwidget builtins signal explicitly on a hosted Green
/// worker without mutating xwidget model state or leaking a webview.
#[cfg(feature = "xwidgets")]
#[test]
fn a_workers_xwidget_host_calls_signal_without_mutating_model() {
    let (mut ev, state) = hosted();
    ev.provide_value(Value::symbol("xwidget"), None)
        .expect("provide xwidget");
    assert_eq!(
        eval_printed(
            &mut ev,
            r#"(progn (setq neo-xw (make-xwidget 'webkit "Title" 320 200)) 'ok)"#
        ),
        "ok"
    );
    assert_eq!(state.xwidget_creates.borrow().len(), 1);

    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(r#"(make-xwidget 'webkit "Worker" 100 100)"#)
        ),
        r#"(err "make-xwidget: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(xwidget-resize neo-xw 400 300)")
        ),
        r#"(err "xwidget-resize: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(r#"(xwidget-webkit-goto-uri neo-xw "https://example.com")"#)
        ),
        r#"(err "xwidget-webkit-goto-uri: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(r#"(xwidget-webkit-execute-script neo-xw "1+1" (lambda (_v) nil))"#)
        ),
        r#"(err "xwidget-webkit-execute-script: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(&mut ev, &on_worker_capture("(kill-xwidget neo-xw)")),
        r#"(err "kill-xwidget: no GUI display host in this session")"#
    );

    // None of the refused worker calls mutated the xwidget model or list.
    assert_eq!(
        eval_printed(
            &mut ev,
            "(list (length xwidget-list)
                   (xwidget-live-p neo-xw)
                   (xwidget-size-request neo-xw)
                   (xwidget-webkit-uri neo-xw))"
        ),
        r#"(1 t (320 200) "")"#
    );
    assert_eq!(state.xwidget_creates.borrow().len(), 1);
    assert!(state.xwidget_resizes.borrow().is_empty());
    assert!(state.xwidget_uris.borrow().is_empty());
    assert!(state.xwidget_scripts.borrow().is_empty());
    assert!(state.xwidget_destroys.borrow().is_empty());
}
