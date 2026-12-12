//! S3b.1 class 7 / class 7b: Neomacs-only host features on a Green worker.
//!
//! - Class 7b (routed host setters/surfaces): `neomacs--effect-set`,
//!   `neomacs--effects-apply`, `neomacs-set-scroll-indicators`,
//!   `neomacs-set-extra-spacing`, `neomacs-set-modifier-policy`,
//!   `neomacs-surface-available-p`, `neomacs-surface-create`,
//!   `neomacs-surface-set-uniform`, and `neomacs-surface-destroy` can fire
//!   from timers, focus handlers, variable watchers, or buffer-local
//!   `kill-buffer-hook` running on a worker (e.g. `neo-win.el`'s
//!   `neomacs--sync-cursor-blink` on `focus-in` during a worker's `read-event`,
//!   `neomacs--sync-modifier-policy`, `neomacs-surface-attach`, and
//!   `neomacs-shader-playground-live-mode`). They route their display-host
//!   half over the typed C4b host-service hop so workers match main, preserve
//!   host-error propagation without mutating World state, and keep unhosted
//!   startup behaviour unchanged.
//! - Class 7 (explicit refusal): user-command-only `neomacs-frame-shader` and
//!   `neomacs-frame-shader-set-uniform` stay main-only and signal
//!   `"...: no GUI display host in this session"` on a hosted worker.

use crate::window::DisplayFrameManagerExt;
use neomacs_display_protocol::{ModifierPolicy, VisualConfig};
use neovm_eval::emacs_core::eval::{
    Context, DisplayHost, GuiFrameHostRequest, ShaderSurfaceCreateRequest, ShaderSurfaceLanguage,
    ShaderSurfaceUniformInit,
};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::value::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct NeoHostState {
    next_surface_id: Cell<u32>,
    creates: RefCell<Vec<(u32, ShaderSurfaceCreateRequest)>>,
    uniforms: RefCell<Vec<(u32, String, [f32; 4])>>,
    destroys: RefCell<Vec<u32>>,
    fail_surface_create: RefCell<Option<String>>,
    frame_shaders: RefCell<Vec<Option<String>>>,
    frame_shader_uniforms: RefCell<Vec<String>>,
    scroll_indicators: RefCell<Vec<bool>>,
    extra_spacing: RefCell<Vec<(f32, f32)>>,
    modifier_policies: RefCell<Vec<ModifierPolicy>>,
    visual_configs: RefCell<Vec<VisualConfig>>,
    fail_visual_config: RefCell<Option<String>>,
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
    fn create_shader_surface(&self, request: ShaderSurfaceCreateRequest) -> Result<u32, String> {
        if let Some(error) = self.state.fail_surface_create.borrow().clone() {
            return Err(error);
        }
        let next = self.state.next_surface_id.get().max(41) + 1;
        self.state.next_surface_id.set(next);
        self.state.creates.borrow_mut().push((next, request));
        Ok(next)
    }
    fn set_shader_surface_uniform(
        &self,
        id: u32,
        name: &str,
        value: [f32; 4],
    ) -> Result<(), String> {
        self.state
            .uniforms
            .borrow_mut()
            .push((id, name.to_owned(), value));
        Ok(())
    }
    fn destroy_shader_surface(&self, id: u32) -> Result<(), String> {
        self.state.destroys.borrow_mut().push(id);
        Ok(())
    }
    fn set_frame_shader(
        &self,
        source: Option<(String, ShaderSurfaceLanguage, Vec<ShaderSurfaceUniformInit>)>,
    ) -> Result<(), String> {
        self.state
            .frame_shaders
            .borrow_mut()
            .push(source.map(|(text, _, _)| text));
        Ok(())
    }
    fn set_frame_shader_uniform(&self, name: &str, _value: [f32; 4]) -> Result<(), String> {
        self.state
            .frame_shader_uniforms
            .borrow_mut()
            .push(name.to_owned());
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
        if let Some(error) = self.state.fail_visual_config.borrow().clone() {
            return Err(error);
        }
        self.state.visual_configs.borrow_mut().push(config);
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
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker_capture(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e (list 'ok {form}) (error (list 'err (car (cdr e))))))))"
    )
}

/// Class 7b: shader-surface lifecycle calls (`neomacs-surface-available-p`,
/// `neomacs-surface-create`, `neomacs-surface-set-uniform`,
/// `neomacs-surface-destroy`, including `kill-buffer-hook` cleanup) route from
/// a hosted Green worker to main's display host, propagate host errors
/// verbatim, and still refuse in an unhosted session.
#[test]
fn a_workers_shader_surface_calls_reach_display_host() {
    let (mut ev, state) = hosted();
    assert_eq!(eval_printed(&mut ev, "(neomacs-surface-available-p)"), "t");
    assert_eq!(
        eval_printed(&mut ev, &on_worker_capture("(neomacs-surface-available-p)")),
        "(ok t)"
    );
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
    assert_eq!(state.creates.borrow().len(), 1);
    assert_eq!(state.creates.borrow()[0].0, 42);
    assert_eq!(
        *state.uniforms.borrow(),
        vec![(42, "speed".to_owned(), [1.0, 0.0, 0.0, 0.0])]
    );

    // Worker creates a surface, updates a uniform on both main's surface and
    // its own, and destroys its surface — all reaching main's DisplayHost.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(
                r#"(progn
                     (setq worker-surface
                           (neomacs-surface-create :width 16 :height 12 :shader "worker-wgsl"
                                                   :uniforms '((gain . 2.0))))
                     (neomacs-surface-set-uniform neo-surface 'speed 3.5)
                     (neomacs-surface-set-uniform worker-surface 'gain 4.5)
                     (neomacs-surface-destroy worker-surface)
                     'ok)"#
            )
        ),
        "(ok ok)"
    );
    assert_eq!(state.creates.borrow().len(), 2);
    assert_eq!(state.creates.borrow()[1].0, 43);
    assert_eq!(state.creates.borrow()[1].1.width, 16);
    assert_eq!(state.creates.borrow()[1].1.height, 12);
    assert_eq!(
        *state.uniforms.borrow(),
        vec![
            (42, "speed".to_owned(), [1.0, 0.0, 0.0, 0.0]),
            (42, "speed".to_owned(), [3.5, 0.0, 0.0, 0.0]),
            (43, "gain".to_owned(), [4.5, 0.0, 0.0, 0.0]),
        ]
    );
    assert_eq!(*state.destroys.borrow(), vec![43]);

    // Worker also destroys main's surface without leaking it.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-surface-destroy neo-surface)")
        ),
        "(ok nil)"
    );
    assert_eq!(*state.destroys.borrow(), vec![43, 42]);

    // Host compile/create errors propagate verbatim from main's DisplayHost.
    *state.fail_surface_create.borrow_mut() = Some("surface.wgsl:1:1: syntax error".to_owned());
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(r#"(neomacs-surface-create :width 8 :height 8 :shader "broken")"#)
        ),
        r#"(err "surface.wgsl:1:1: syntax error")"#
    );
    *state.fail_surface_create.borrow_mut() = None;
    drop(ev);

    // Unhosted Green World: `neomacs-surface-available-p` is nil and surface
    // mutations still signal the explicit refusal.
    let mut unhosted = Context::new(crate::test_utils::unit_runtime());
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut unhosted)
        .expect("green runtime starts");
    assert_eq!(
        eval_printed(
            &mut unhosted,
            &on_worker_capture("(neomacs-surface-available-p)")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(
            &mut unhosted,
            &on_worker_capture("(neomacs-surface-destroy 42)")
        ),
        r#"(err "neomacs-surface-destroy: no GUI display host in this session")"#
    );
}

/// Gate row (class 7 explicit refusal): user-command-only `neomacs-frame-shader`
/// and `neomacs-frame-shader-set-uniform` signal `"<fn>: no GUI display host in
/// this session"` on a hosted worker; main's direct path is unchanged.
#[test]
fn a_workers_frame_shader_mutations_signal_instead_of_returning_nil() {
    let (mut ev, state) = hosted();
    assert_eq!(
        eval_printed(
            &mut ev,
            r#"(progn
                 (neomacs-frame-shader "stub" 'wgsl '((curvature . 0.25)))
                 (neomacs-frame-shader-set-uniform 'curvature 0.5)
                 'ok)"#
        ),
        "ok"
    );
    assert_eq!(*state.frame_shaders.borrow(), vec![Some("stub".to_owned())]);
    assert_eq!(
        *state.frame_shader_uniforms.borrow(),
        vec!["curvature".to_owned()]
    );

    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture(r#"(neomacs-frame-shader "worker")"#)
        ),
        r#"(err "neomacs-frame-shader: no GUI display host in this session")"#
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-frame-shader-set-uniform 'curvature 0.75)")
        ),
        r#"(err "neomacs-frame-shader-set-uniform: no GUI display host in this session")"#
    );
    assert_eq!(state.frame_shaders.borrow().len(), 1);
    assert_eq!(state.frame_shader_uniforms.borrow().len(), 1);
}

/// Class 7b: chrome and modifier-policy setters route from a hosted Green
/// worker to main's display host identically to main, while keeping unhosted
/// startup behaviour unchanged.
#[test]
fn a_workers_chrome_and_modifier_policy_calls_reach_display_host() {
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
    let main_policy = state.modifier_policies.borrow()[0];

    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-set-scroll-indicators nil)")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs-set-extra-spacing 1 1.5)")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(&mut ev, &on_worker_capture("(neomacs-set-modifier-policy)")),
        "(ok nil)"
    );
    assert_eq!(*state.scroll_indicators.borrow(), vec![true, false]);
    assert_eq!(*state.extra_spacing.borrow(), vec![(4.0, 2.0), (1.0, 1.5)]);
    assert_eq!(
        *state.modifier_policies.borrow(),
        vec![main_policy, main_policy]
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

/// Class 7b: `visual_config` is World state and a hosted Green worker's
/// `neomacs--effect-set` / `neomacs--effects-apply` updates the World
/// `VisualConfig` and reaches main's recording `DisplayHost::set_visual_config`
/// identically to main; a host refusal propagates as `(error "<fn>: <msg>")`
/// without mutating World state.
#[test]
fn visual_config_is_world_state_and_hosted_worker_writes_reach_host() {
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

    // Hosted worker writes reach main's DisplayHost and update World visual_config.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs--effect-set 'cursor-glow :enabled nil :radius 24)")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            "(let ((glow (neomacs-effect-get 'cursor-glow)))
               (list (plist-get glow :enabled) (plist-get glow :radius)))"
        ),
        "(nil 24.0)"
    );
    assert_eq!(state.visual_configs.borrow().len(), 2);
    assert_eq!(
        state.visual_configs.borrow().last().unwrap(),
        ev.visual_config(),
        "World visual_config must equal the last snapshot sent to DisplayHost"
    );

    // `neomacs--effects-apply` builds a fresh default config with the given alist
    // entries and routes it to main's DisplayHost as well.
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs--effects-apply '((rain-effect :enabled t)))")
        ),
        "(ok nil)"
    );
    assert_eq!(
        eval_printed(
            &mut ev,
            "(let ((rain (neomacs-effect-get 'rain-effect)))
               (plist-get rain :enabled))"
        ),
        "t"
    );
    assert_eq!(state.visual_configs.borrow().len(), 3);
    assert_eq!(
        state.visual_configs.borrow().last().unwrap(),
        ev.visual_config(),
        "World visual_config must equal the last snapshot sent to DisplayHost"
    );

    // Host refusal from main's DisplayHost propagates to the worker without
    // mutating World visual_config.
    *state.fail_visual_config.borrow_mut() = Some("host rejected visual config".to_owned());
    assert_eq!(
        eval_printed(
            &mut ev,
            &on_worker_capture("(neomacs--effect-set 'cursor-glow :enabled t :radius 99)")
        ),
        r#"(err "neomacs--effect-set: host rejected visual config")"#
    );
    *state.fail_visual_config.borrow_mut() = None;
    assert_eq!(
        eval_printed(
            &mut ev,
            "(let ((glow (neomacs-effect-get 'cursor-glow)))
               (list (plist-get glow :enabled) (plist-get glow :radius)))"
        ),
        "(nil 30.0)"
    );
    assert_eq!(state.visual_configs.borrow().len(), 3);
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
