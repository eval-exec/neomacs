use super::RenderApp;
use super::render_quality::RenderBackendProfile;
use super::state::GuiChromeInteractionState;
use crate::core::frame_glyphs::FrameGlyphBuffer;
use crate::core::types::DisplayWindowId;
use crate::thread_comm::{
    ClipboardCommand, ClipboardSelection, RenderCommand, ThreadComms, UiCommand, WindowCommand,
};
use crate::thread_comm::{FrameRef, FrameShaderAvailability};
use neomacs_display_protocol::glyph_matrix::FrameDisplayState;
use neomacs_display_protocol::{
    Color, CursorStyle, DisplaySlotId, EffectsConfig, FrameRate, PhysCursor, PopupMenuItem,
    SealedFramePresentation,
};
use neovm_core::window::GuiFrameGeometryHints;
use std::sync::{Arc, Mutex};
use winit::keyboard::{Key, NamedKey};

pub(super) fn make_test_app() -> RenderApp {
    let comms = ThreadComms::new();
    let (_emacs, render) = comms.split();
    RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    )
}

#[test]
fn pending_native_recreation_retains_last_usable_editor_size() {
    let mut content = super::startup::InitialWindowSize {
        width: 664,
        height: 574,
    };
    content.observe_content(901, 603);
    content.observe_content(0, 603);
    content.observe_content(901, 0);
    content.observe_content(0, 0);
    assert_eq!((content.width, content.height), (901, 603));

    let titlebar = neomacs_display_protocol::ContentInsets::new(0, 32, 0, 0);
    let surface = titlebar.surface_size(content.width, content.height);
    assert_eq!(surface, (901, 635));
    let observed = titlebar.content_size(surface.0, surface.1);
    content.observe_content(observed.0, observed.1);
    assert_eq!(
        titlebar.surface_size(content.width, content.height),
        surface
    );
}

#[test]
fn child_frames_start_with_square_corners() {
    let app = make_test_app();

    assert_eq!(app.child_frame_style.corner_radius, 0.0);
}

#[test]
fn entering_cpu_compatibility_mode_discards_retained_effect_demand() {
    let mut app = make_test_app();
    let renderer_effects = &mut app
        .frame_windows
        .primary_window_mut()
        .expect("test app has a primary window")
        .render
        .compositor
        .renderer_effects;
    renderer_effects.spawn_ripple(10.0, 20.0);
    assert!(renderer_effects.needs_redraw());

    app.install_backend_profile(RenderBackendProfile::software());

    assert!(
        !app.frame_windows
            .primary_window()
            .expect("test app has a primary window")
            .render
            .compositor
            .renderer_effects
            .needs_redraw(),
        "disabled effects must not retain max-rate scheduler demand"
    );
}

#[test]
fn backend_recovery_rederives_quality_from_the_unchanged_request() {
    let mut app = make_test_app();
    app.requested_visual_config.cursor_motion.enabled = true;
    let requested = app.requested_visual_config.clone();

    app.install_backend_profile(RenderBackendProfile::hardware());
    assert_eq!(app.render_policy.effective_visual_config(), &requested);
    assert_eq!(
        app.comms.capabilities.frame_shader_availability(),
        FrameShaderAvailability::Available
    );

    app.install_backend_profile(RenderBackendProfile::software());
    assert!(app.requested_visual_config.cursor_motion.enabled);
    assert!(
        !app.render_policy
            .effective_visual_config()
            .cursor_motion
            .enabled
    );
    assert_eq!(
        app.comms.capabilities.frame_shader_availability(),
        FrameShaderAvailability::SuppressedByQualityPolicy
    );

    app.install_backend_profile(RenderBackendProfile::hardware());
    assert_eq!(app.render_policy.effective_visual_config(), &requested);
    assert_eq!(
        app.comms.capabilities.frame_shader_availability(),
        FrameShaderAvailability::Available
    );
}

#[test]
fn suppressed_direct_frame_shader_command_reports_failure_to_evaluator() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_owned(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    app.install_backend_profile(RenderBackendProfile::software());
    let prepared = app.comms.capabilities.prepare_frame_shader_request(true);
    let request = prepared.id();
    prepared.commit();

    app.handle_asset(crate::thread_comm::AssetCommand::FrameShaderSet {
        request,
        composed: Some((
            "unused".to_owned(),
            crate::shader_surface::SurfaceShaderLanguage::Wgsl,
            Vec::new(),
        )),
    });

    match emacs.input_rx.recv().expect("failure event") {
        crate::thread_comm::InputEvent::FrameShaderFailed { error } => {
            assert!(error.contains("render-quality policy"), "{error}");
        }
        other => panic!("expected frame-shader failure, got {other:?}"),
    }

    app.handle_asset(crate::thread_comm::AssetCommand::FrameShaderSetUniform {
        request,
        name: "gain".to_owned(),
        value: [0.5, 0.0, 0.0, 0.0],
    });
    match emacs.input_rx.recv().expect("uniform failure event") {
        crate::thread_comm::InputEvent::FrameShaderFailed { error } => {
            assert!(error.contains("uniform updates"), "{error}");
        }
        other => panic!("expected frame-shader uniform failure, got {other:?}"),
    }
}

#[test]
fn removing_frame_shader_leaves_one_unshaded_repaint_demand() {
    let mut app = make_test_app();
    let primary = app
        .frame_windows
        .primary_window_mut()
        .expect("test app has a primary window");
    primary.render.set_dirty(false);
    assert!(!primary.render.compositor.dirty);
    let prepared = app.comms.capabilities.prepare_frame_shader_request(false);
    let request = prepared.id();
    prepared.commit();

    app.handle_asset(crate::thread_comm::AssetCommand::FrameShaderSet {
        request,
        composed: None,
    });

    assert!(
        app.frame_windows
            .primary_window()
            .expect("test app has a primary window")
            .render
            .compositor
            .dirty,
        "shader removal must repaint once after retracting its continuous demand"
    );
}

#[test]
fn cursor_color_cycle_rate_respects_effect_and_display_limits() {
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();

    assert_eq!(
        RenderApp::cursor_color_cycle_rate(FrameRate::new(24).unwrap(), display_60_hz),
        std::num::NonZeroU16::new(24).unwrap()
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_rate(FrameRate::new(144).unwrap(), display_60_hz),
        display_60_hz
    );
}

#[test]
fn reported_display_rate_is_a_hard_cap_even_below_30_hz() {
    assert_eq!(
        RenderApp::display_rate_limit(Some(24_000)),
        std::num::NonZeroU16::new(24).unwrap()
    );
    assert_eq!(
        RenderApp::display_rate_limit(Some(23_976)),
        std::num::NonZeroU16::new(23).unwrap(),
        "the integer scheduler must conservatively floor a fractional display rate"
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_rate(
            FrameRate::new(60).unwrap(),
            RenderApp::display_rate_limit(Some(24_000)),
        ),
        std::num::NonZeroU16::new(24).unwrap()
    );
}

fn frame_with_cursor_effects(
    effects: Option<EffectsConfig>,
    cursor_style: CursorStyle,
) -> FrameGlyphBuffer {
    let window_id = DisplayWindowId::new(7);
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.set_phys_cursor(PhysCursor {
        window_id,
        charpos: 0,
        row: 0,
        col: 0,
        slot_id: DisplaySlotId::ZERO,
        x: 0.0,
        y: 0.0,
        width: 8.0,
        height: 16.0,
        ascent: 12.0,
        style: cursor_style,
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        anchor: None,
    });
    if let Some(effects) = effects {
        frame.set_window_cursor_effects(window_id, effects);
    }
    frame
}

#[test]
fn cursor_color_cycle_cadence_follows_the_effective_frame_profile() {
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let mut global = EffectsConfig::default();
    global.cursor_color_cycle.enabled = false;
    let frame = frame_with_cursor_effects(None, CursorStyle::FilledBox);
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        None
    );

    let mut local = EffectsConfig::cursor_profile_baseline();
    local.cursor_color_cycle.enabled = true;
    local.cursor_color_cycle.fps = FrameRate::new(12).unwrap();
    let frame = frame_with_cursor_effects(Some(local), CursorStyle::FilledBox);
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        std::num::NonZeroU16::new(12)
    );

    global.cursor_color_cycle.enabled = true;
    let frame = frame_with_cursor_effects(
        Some(EffectsConfig::cursor_profile_baseline()),
        CursorStyle::FilledBox,
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        None
    );
}

#[test]
fn cursor_color_cycle_cadence_pauses_when_the_cycle_cannot_change_pixels() {
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let mut global = EffectsConfig::default();
    global.cursor_color_cycle.enabled = true;
    let filled = frame_with_cursor_effects(None, CursorStyle::FilledBox);
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&filled, &global, display_60_hz, true),
        std::num::NonZeroU16::new(24)
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&filled, &global, display_60_hz, false),
        None,
        "a blinked-off filled cursor has no visible cycle work"
    );

    let hollow = frame_with_cursor_effects(None, CursorStyle::Hollow);
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&hollow, &global, display_60_hz, true),
        None,
        "the renderer deliberately does not color-cycle hollow cursors"
    );
}

#[test]
fn cursor_color_cycle_cadence_covers_every_rendered_window_cursor() {
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let global = EffectsConfig::cursor_profile_baseline();

    let mut selected = EffectsConfig::cursor_profile_baseline();
    selected.cursor_color_cycle.enabled = true;
    selected.cursor_color_cycle.fps = FrameRate::new(12).unwrap();
    let mut frame = frame_with_cursor_effects(Some(selected), CursorStyle::FilledBox);

    let decorative_window = DisplayWindowId::new(8);
    frame.add_cursor(
        decorative_window,
        80.0,
        0.0,
        2.0,
        16.0,
        CursorStyle::Bar(2.0),
        Color::WHITE,
    );
    let mut decorative = EffectsConfig::cursor_profile_baseline();
    decorative.cursor_color_cycle.enabled = true;
    decorative.cursor_color_cycle.fps = FrameRate::new(24).unwrap();
    frame.set_window_cursor_effects(decorative_window, decorative);

    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        std::num::NonZeroU16::new(24),
        "demand must use the fastest visible cursor rendered in a split frame"
    );

    frame.active_cursor_mut().unwrap().style = CursorStyle::Hollow;
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        std::num::NonZeroU16::new(24),
        "a hollow selected cursor must not suppress a cycling decorative cursor"
    );
}

#[test]
fn cursor_color_cycle_state_translates_to_an_exact_scheduler_demand() {
    use super::frame_sched::{Cadence, DemandReason, FrameDemand, Invalidation, LayerMask};

    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let mut global = EffectsConfig::default();
    global.cursor_color_cycle.enabled = true;
    let frame = frame_with_cursor_effects(None, CursorStyle::FilledBox);
    let expected = FrameDemand {
        invalidation: Invalidation::CompositeOnly {
            layers: LayerMask::CURSOR_EFFECTS,
        },
        cadence: Cadence::MaxRate(std::num::NonZeroU16::new(24).unwrap()),
        reason: DemandReason::CursorColorCycle,
    };

    assert_eq!(
        RenderApp::cursor_color_cycle_demand(&frame, &global, display_60_hz, true, true),
        Some(expected)
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_demand(&frame, &global, display_60_hz, false, true),
        None,
        "blinked-off cursor state must retract standing demand"
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_demand(&frame, &global, display_60_hz, true, false),
        None,
        "unfocused windows must retract standing demand"
    );
}

#[test]
fn default_cursor_effects_cycle_a_focused_cursor_and_opt_out_sleeps() {
    use super::frame_sched::{FrameCoordinator, NativeWindowId, PacingAction};

    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let frame = frame_with_cursor_effects(None, CursorStyle::FilledBox);

    // Product default: a focused, visible filled cursor cycles at the
    // capped 24 Hz rate.
    let mut coordinator = FrameCoordinator::new();
    let id = NativeWindowId(7);
    let global = EffectsConfig::default();
    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now,
        ),
        PacingAction::RequestRedraw,
        "untouched defaults animate a focused, visible cursor"
    );
    assert_eq!(
        RenderApp::cursor_color_cycle_cadence(&frame, &global, display_60_hz, true),
        std::num::NonZeroU16::new(24)
    );

    // Opting out leaves an idle cursor with no standing demand.
    let mut coordinator = FrameCoordinator::new();
    let mut opted_out = EffectsConfig::default();
    opted_out.cursor_color_cycle.enabled = false;
    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &opted_out,
            display_60_hz,
            true,
            now,
        ),
        PacingAction::Sleep,
        "an opted-out configuration must not animate an idle cursor"
    );
    assert!(coordinator.active_reasons(id).is_empty());
    assert_eq!(coordinator.next_wake_deadline_unserviced(), None);
}

#[test]
fn cursor_color_cycle_reconciliation_drives_attributed_frames_and_retracts() {
    use super::frame_sched::{
        ClockSource, DemandReason, FrameCoordinator, FrameTick, NativeWindowId, PacingAction,
        RenderWork,
    };

    let mut coordinator = FrameCoordinator::new();
    let id = NativeWindowId(7);
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let display_60_hz = std::num::NonZeroU16::new(60).unwrap();
    let mut global = EffectsConfig::default();
    global.cursor_color_cycle.enabled = true;
    let frame = frame_with_cursor_effects(None, CursorStyle::FilledBox);
    let tick = |at| FrameTick {
        frame_time: at,
        target_presentation_time: at,
        estimated_interval: std::time::Duration::from_secs_f64(1.0 / 60.0),
        source: ClockSource::Synthetic,
    };

    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now,
        ),
        PacingAction::RequestRedraw
    );
    let plan = coordinator.begin_frame(id, tick(now));
    assert_eq!(
        plan.work,
        RenderWork::CompositeOnly {
            layers: super::frame_sched::LayerMask::CURSOR_EFFECTS,
        }
    );
    assert!(plan.reasons.contains(DemandReason::CursorColorCycle));
    assert!(!plan.reasons.contains(DemandReason::PlatformRedraw));

    assert!(matches!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now.plus(std::time::Duration::from_millis(1)),
        ),
        PacingAction::WakeAt(_)
    ));
    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            false,
            now.plus(std::time::Duration::from_millis(2)),
        ),
        PacingAction::Sleep,
        "a blinked-off cursor must withdraw its standing deadline"
    );
    assert!(coordinator.active_reasons(id).is_empty());
    assert_eq!(coordinator.next_wake_deadline_unserviced(), None);

    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now.plus(std::time::Duration::from_millis(3)),
        ),
        PacingAction::RequestRedraw
    );
    let _ = coordinator.begin_frame(id, tick(now.plus(std::time::Duration::from_millis(3))));
    assert!(matches!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now.plus(std::time::Duration::from_millis(4)),
        ),
        PacingAction::WakeAt(_)
    ));
    coordinator.set_focused(id, false);
    assert_eq!(
        RenderApp::reconcile_cursor_color_cycle_demand(
            &mut coordinator,
            id,
            Some(&frame),
            &global,
            display_60_hz,
            true,
            now.plus(std::time::Duration::from_millis(5)),
        ),
        PacingAction::Sleep,
        "an unfocused window must withdraw its standing deadline"
    );
    assert!(coordinator.active_reasons(id).is_empty());
    assert_eq!(coordinator.next_wake_deadline_unserviced(), None);
}

fn seal_state(mut state: FrameDisplayState) -> SealedFramePresentation {
    if state.presentation_id == neomacs_display_protocol::PresentationId::default() {
        state.presentation_id = neomacs_display_protocol::PresentationId::new(1);
        let placement = state.frame_placement;
        state.frame_placement = neomacs_display_protocol::PresentedFramePlacement::new(
            placement.frame(),
            state.presentation_id,
            placement.parent(),
            placement.outer_in_parent(),
            placement.z_order(),
        );
    }
    state.presented_hit_index = neomacs_display_protocol::PresentedHitIndex::from_parts(
        state.presentation_id,
        vec![],
        vec![],
    )
    .unwrap();
    SealedFramePresentation::seal(state).unwrap()
}

fn presentation_state(frame_id: u64, parent_id: u64, presentation: u64) -> SealedFramePresentation {
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.presentation_id = neomacs_display_protocol::PresentationId::new(presentation);
    frame.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(frame_id),
        neomacs_display_protocol::DisplayFrameId::new(parent_id),
        0.0,
        0.0,
        0,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    seal_state(FrameDisplayState::from_frame_glyph_buffer(&frame))
}

const TEST_DEVICE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub(super) fn make_bounded_test_device(label: &'static str) -> Option<wgpu::Device> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let device = (|| {
            let mut instance_descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            instance_descriptor.backends = wgpu::Backends::all();
            let instance = wgpu::Instance::new(instance_descriptor);
            let adapter =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                }))
                .ok()?;
            let (device, _queue) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some(label),
                    ..Default::default()
                }))
                .ok()?;
            Some(device)
        })();
        let _ = tx.send(device);
    });
    match rx.recv_timeout(TEST_DEVICE_REQUEST_TIMEOUT) {
        Ok(device) => device,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!(
                "GPU busy/unavailable: {label} wgpu adapter/device request timed out after \
                 {TEST_DEVICE_REQUEST_TIMEOUT:?} (on Linux with Mesa, ensure NODEVICE_SELECT=1 \
                 or a responsive DISPLAY/WAYLAND_DISPLAY)"
            );
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            panic!("GPU busy/unavailable: {label} device request worker panicked before replying");
        }
    }
}

fn make_test_device() -> Option<wgpu::Device> {
    make_bounded_test_device("render-thread test device")
}

#[test]
fn test_translate_key_named() {
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Escape)),
        0xff1b
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Enter)),
        0xff0d
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Tab)),
        0xff09
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Backspace)),
        0xff08
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Delete)),
        0xffff
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Home)),
        0xff50
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::End)),
        0xff57
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::PageUp)),
        0xff55
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::PageDown)),
        0xff56
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowLeft)),
        0xff51
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowUp)),
        0xff52
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowRight)),
        0xff53
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::ArrowDown)),
        0xff54
    );
    assert_eq!(
        RenderApp::translate_key_input(&Key::Character(" ".into())),
        Some(neovm_core::keyboard::FrontendKey::Character(' '))
    );
}

#[test]
fn test_translate_key_character() {
    assert_eq!(
        RenderApp::translate_key_input(&Key::Character("a".into())),
        Some(neovm_core::keyboard::FrontendKey::Character('a'))
    );
    assert_eq!(
        RenderApp::translate_key_input(&Key::Character("A".into())),
        Some(neovm_core::keyboard::FrontendKey::Character('A'))
    );
    assert_eq!(
        RenderApp::translate_key_input(&Key::Character("1".into())),
        Some(neovm_core::keyboard::FrontendKey::Character('1'))
    );
}

#[test]
fn test_translate_key_function_keys() {
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::F1)),
        0xffbe
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::F12)),
        0xffc9
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::Insert)),
        0xff63
    );
    assert_eq!(
        RenderApp::translate_keysym(&Key::Named(NamedKey::PrintScreen)),
        0xff61
    );
}

#[test]
fn test_translate_key_unknown() {
    assert_eq!(RenderApp::translate_keysym(&Key::Dead(None)), 0);
}

#[test]
fn test_render_thread_creation() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();

    assert!(emacs.input_rx.is_empty());
    assert!(render.cmd_rx.is_empty());
}

#[test]
fn clipboard_command_before_display_initialization_returns_an_explicit_error() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
    emacs
        .cmd_tx
        .send(RenderCommand::Clipboard(ClipboardCommand::GetSelection {
            selection: ClipboardSelection::Clipboard,
            request: neomacs_display_protocol::SelectionRequest::Targets,
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(5),
            reply: reply_tx,
        }))
        .unwrap();

    assert!(!app.process_commands_for_test());
    assert_eq!(
        reply_rx.recv().unwrap(),
        Err(neomacs_display_protocol::SelectionError::Transport {
            operation: neomacs_display_protocol::SelectionOperation::Targets,
            detail: "clipboard is unavailable before display initialization".to_owned(),
        })
    );

    let (owner_reply_tx, owner_reply_rx) = crossbeam_channel::bounded(1);
    emacs
        .cmd_tx
        .send(RenderCommand::Clipboard(ClipboardCommand::GetOwnership {
            selection: ClipboardSelection::Primary,
            expires_at: std::time::Instant::now() + std::time::Duration::from_secs(5),
            reply: owner_reply_tx,
        }))
        .unwrap();

    assert!(!app.process_commands_for_test());
    assert_eq!(
        owner_reply_rx.recv().unwrap(),
        Err(neomacs_display_protocol::SelectionError::Transport {
            operation: neomacs_display_protocol::SelectionOperation::Owner,
            detail: "clipboard is unavailable before display initialization".to_owned(),
        })
    );
}

#[test]
fn destroy_primary_window_command_prevents_lifecycle_recreate() {
    let mut app = make_test_app();
    app.frame_windows.adopt_primary_frame_id(0x1000);

    app.handle_window(WindowCommand::DestroyWindow {
        frame: FrameRef::Primary,
    });

    assert!(app.frame_windows.primary_window().is_none());
    assert!(
        app.frame_windows
            .primary_window()
            .map(|ws| &ws.render)
            .is_none()
    );
    assert!(
        app.frame_windows
            .primary_window()
            .and_then(|ws| ws.render.compositor.current_frame.as_ref())
            .is_none()
    );
    assert!(
        !app.frame_windows
            .primary_window()
            .is_some_and(|ws| ws.render.compositor.dirty)
    );
    assert!(app.frame_windows.primary_window().is_none());
    assert_eq!(app.frame_windows.primary_frame_id(), None);
}

#[test]
fn destroy_adopted_primary_window_by_real_frame_id_prevents_lifecycle_recreate() {
    let mut app = make_test_app();
    app.frame_windows.adopt_primary_frame_id(0x1000);

    app.handle_window(WindowCommand::DestroyWindow {
        frame: FrameRef::Frame(0x1000),
    });

    assert!(app.frame_windows.primary_window().is_none());
    assert!(
        app.frame_windows
            .primary_window()
            .map(|ws| &ws.render)
            .is_none()
    );
    assert!(
        !app.frame_windows
            .primary_window()
            .is_some_and(|ws| ws.render.compositor.dirty)
    );
    assert!(app.frame_windows.primary_window().is_none());
    assert_eq!(app.frame_windows.primary_frame_id(), None);
    assert!(app.frame_windows.pending_destroys.is_empty());
}

#[test]
fn request_destroy_preserving_create_keeps_pending_create_and_schedules_destroy() {
    let mut app = make_test_app();
    app.frame_windows.request_create(
        0x2000,
        640,
        480,
        "secondary".to_owned(),
        GuiFrameGeometryHints {
            base_width: 0,
            base_height: 0,
            min_width: 1,
            min_height: 1,
            width_inc: 8,
            height_inc: 16,
        },
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    app.frame_windows.request_destroy_preserving_create(0x2000);

    assert_eq!(app.frame_windows.pending_creates.len(), 1);
    assert_eq!(app.frame_windows.pending_creates[0].emacs_frame_id, 0x2000);
    assert!(app.frame_windows.destroy_pending(0x2000));

    // If `process_creates` was skipped (e.g. GPU unavailable during recovery),
    // `process_destroys` must still drop the preserved creation so a later
    // recovery cannot materialize a window for the deleted frame.
    let destroyed = app.frame_windows.process_destroys();
    assert!(destroyed.is_empty());
    assert!(app.frame_windows.pending_creates.is_empty());
    assert!(!app.frame_windows.destroy_pending(0x2000));
}

#[test]
fn process_destroys_tears_down_deferred_primary_window() {
    let mut app = make_test_app();
    app.frame_windows.adopt_primary_frame_id(0x1000);
    app.frame_windows.request_destroy(0x1000);

    assert!(app.frame_windows.primary_window().is_some());
    assert!(app.frame_windows.destroy_pending(0x1000));

    let destroyed = app.frame_windows.process_destroys();
    assert_eq!(destroyed, vec![0x1000]);
    assert!(app.frame_windows.primary_window().is_none());
    assert_eq!(app.frame_windows.primary_frame_id(), None);
}

#[test]
fn destroy_window_defers_when_referenced_by_queued_restack() {
    let mut app = make_test_app();
    app.frame_windows.adopt_primary_frame_id(0x1000);

    app.handle_window(WindowCommand::CreateWindow {
        frame: FrameRef::Frame(0x2000),
        width: 640,
        height: 480,
        title: "B".to_owned(),
        geometry_hints: GuiFrameGeometryHints {
            base_width: 0,
            base_height: 0,
            min_width: 1,
            min_height: 1,
            width_inc: 8,
            height_inc: 16,
        },
        override_redirect: false,
        visibility: crate::thread_comm::WindowVisibility::Visible,
        decorated: true,
        background: None,
    });
    app.handle_window(WindowCommand::FrameStacking(
        crate::thread_comm::FrameStackingRequest::Restack {
            frame: FrameRef::Frame(0x2000),
            sibling: FrameRef::Frame(0x1000),
            above: true,
        },
    ));
    // Destroying the secondary frame in the same batch must preserve its
    // pending create so `process_creates` -> `frame_stacking.drain` ->
    // `process_destroys` preserves create-before-restack-before-destroy.
    app.handle_window(WindowCommand::DestroyWindow {
        frame: FrameRef::Frame(0x2000),
    });
    assert_eq!(app.frame_windows.pending_creates.len(), 1);
    assert!(app.frame_windows.destroy_pending(0x2000));

    // Destroying the primary frame in the same batch must defer primary
    // removal to `process_destroys` rather than draining early before
    // `process_creates` has materialized frame 0x2000.
    app.handle_window(WindowCommand::DestroyWindow {
        frame: FrameRef::Frame(0x1000),
    });
    assert!(app.frame_windows.primary_window().is_some());
    assert!(app.frame_windows.destroy_pending(0x1000));
    assert!(app.frame_stacking.references_frame(0x1000));
    assert!(app.frame_stacking.references_frame(0x2000));
}

#[test]
fn focus_request_waits_for_the_raise_sent_before_it() {
    use crate::thread_comm::{FrameStackingRequest, WindowFocusActivation, WindowFocusTarget};
    let mut app = make_test_app();
    app.handle_window(WindowCommand::AdoptPrimaryFrame {
        frame: FrameRef::Frame(0x1000),
    });
    let focus = |frame| WindowCommand::FocusWindow {
        target: WindowFocusTarget::TopLevel {
            frame: FrameRef::Frame(frame),
        },
        activation: WindowFocusActivation::ActivateNative,
    };

    app.handle_window(focus(0x1000));
    assert!(!app.frame_stacking.references_frame(0x1000));

    app.handle_window(WindowCommand::FrameStacking(FrameStackingRequest::Raise {
        frame: FrameRef::Frame(0x2000),
        focus: true,
    }));
    app.handle_window(focus(0x1000));
    assert!(app.frame_stacking.references_frame(0x1000));
}

#[test]
fn remove_child_frame_cancels_deferred_child_focus() {
    use crate::render_thread::frame_windows::WindowInputFocus;
    use crate::thread_comm::{FrameStackingRequest, WindowFocusActivation, WindowFocusTarget};

    let mut app = make_test_app();
    app.handle_window(WindowCommand::AdoptPrimaryFrame {
        frame: FrameRef::Frame(0x1000),
    });
    app.handle_window(WindowCommand::FrameStacking(FrameStackingRequest::Raise {
        frame: FrameRef::Frame(0x1000),
        focus: true,
    }));
    app.handle_window(WindowCommand::FocusWindow {
        target: WindowFocusTarget::Child {
            root_frame: FrameRef::Frame(0x1000),
            child_frame: FrameRef::Frame(0x1001),
        },
        activation: WindowFocusActivation::ActivateNative,
    });
    assert!(app.frame_stacking.references_frame(0x1001));

    // Removing the child in the same command batch must cancel the deferred
    // focus so draining the queue does not steer keyboard input to a hidden
    // child frame.
    app.handle_window(WindowCommand::RemoveChildFrame {
        frame: FrameRef::Frame(0x1001),
    });
    assert!(!app.frame_stacking.references_frame(0x1001));

    let _ = app
        .frame_stacking
        .drain(&mut app.frame_windows, &mut app.monitor_tracker);
    assert_eq!(
        app.frame_windows.primary_window().unwrap().input_focus,
        WindowInputFocus::RootFrame
    );
}

#[test]
fn destroy_then_create_in_same_batch_keeps_replacement_window() {
    let mut app = make_test_app();
    app.handle_window(WindowCommand::AdoptPrimaryFrame {
        frame: FrameRef::Frame(0x1000),
    });
    let hints = GuiFrameGeometryHints {
        base_width: 0,
        base_height: 0,
        min_width: 1,
        min_height: 1,
        width_inc: 8,
        height_inc: 16,
    };
    app.handle_window(WindowCommand::CreateWindow {
        frame: FrameRef::Frame(0x2000),
        width: 640,
        height: 480,
        title: "First".to_string(),
        geometry_hints: hints,
        override_redirect: false,
        visibility: crate::thread_comm::WindowVisibility::Visible,
        decorated: true,
        background: None,
    });
    app.handle_window(WindowCommand::DestroyWindow {
        frame: FrameRef::Frame(0x2000),
    });
    app.handle_window(WindowCommand::CreateWindow {
        frame: FrameRef::Frame(0x2000),
        width: 720,
        height: 500,
        title: "Replacement".to_string(),
        geometry_hints: hints,
        override_redirect: true,
        visibility: crate::thread_comm::WindowVisibility::Visible,
        decorated: false,
        background: None,
    });

    assert!(!app.frame_windows.destroy_pending(0x2000));
    assert_eq!(app.frame_windows.pending_creates.len(), 1);
    let pending = &app.frame_windows.pending_creates[0];
    assert_eq!(pending.emacs_frame_id, 0x2000);
    assert_eq!(pending.title, "Replacement");
    assert!(pending.override_redirect);
    assert!(!pending.decorated);
    assert!(app.frame_windows.process_destroys().is_empty());
    assert_eq!(app.frame_windows.pending_creates.len(), 1);
}

#[test]
fn window_decorations_change_only_the_named_frame() {
    let mut app = make_test_app();
    app.handle_window(WindowCommand::AdoptPrimaryFrame {
        frame: FrameRef::Frame(0x1000),
    });
    for (frame, decorated) in [(0x2000, true), (0x3000, false)] {
        app.handle_window(WindowCommand::CreateWindow {
            frame: FrameRef::Frame(frame),
            width: 640,
            height: 480,
            title: "Later".to_string(),
            geometry_hints: GuiFrameGeometryHints {
                base_width: 0,
                base_height: 0,
                min_width: 1,
                min_height: 1,
                width_inc: 8,
                height_inc: 16,
            },
            override_redirect: false,
            visibility: crate::thread_comm::WindowVisibility::Visible,
            decorated,
            background: None,
        });
    }
    let decorated = |app: &RenderApp| {
        let primary = app.frame_windows.primary_window().expect("primary");
        let mut states = vec![primary.chrome().decorations_enabled];
        states.extend(
            app.frame_windows
                .pending_creates
                .iter()
                .map(|w| w.decorated),
        );
        states
    };
    assert_eq!(decorated(&app), [true, true, false]);

    app.handle_window(WindowCommand::SetWindowDecorations {
        frame: FrameRef::Frame(0x2000),
        decorated: false,
    });
    assert_eq!(decorated(&app), [true, false, false]);

    app.handle_window(WindowCommand::SetWindowDecorations {
        frame: FrameRef::Frame(0x1000),
        decorated: false,
    });
    app.handle_window(WindowCommand::SetWindowDecorations {
        frame: FrameRef::Frame(0x3000),
        decorated: true,
    });
    assert_eq!(decorated(&app), [false, false, true]);
}

#[test]
fn pending_dirty_primary_window_is_not_redrawable_active_work() {
    let mut app = make_test_app();
    let primary = app.frame_windows.primary_window_mut().unwrap();
    primary.render.compositor.dirty = true;

    assert!(
        app.frame_windows
            .primary_window()
            .unwrap()
            .render
            .compositor
            .dirty
    );
    assert!(
        !app.frame_windows
            .windows
            .values()
            .any(|window_state| window_state.has_presentable_dirty_content()),
        "a pending window has no native surface to receive RedrawRequested"
    );
}

#[test]
fn pre_bootstrap_primary_resize_updates_pending_size() {
    let mut app = make_test_app();
    let geometry_hints = GuiFrameGeometryHints {
        base_width: 24,
        base_height: 32,
        min_width: 48,
        min_height: 64,
        width_inc: 8,
        height_inc: 16,
    };

    app.handle_window(WindowCommand::ResizeWindow {
        frame: FrameRef::Primary,
        width: 1024,
        height: 768,
        geometry_hints,
        resize_request_id: None,
    });

    assert_eq!(
        app.frame_windows
            .primary_window()
            .map_or((0, 0), |ws| ws.native_size()),
        (1024, 768)
    );
    let primary = app.frame_windows.primary_window().unwrap();
    assert_eq!(primary.lifecycle.geometry_hints(), Some(geometry_hints));
}

#[test]
fn pre_bootstrap_resize_window_updates_native_fallback_size() {
    let mut app = make_test_app();

    app.handle_window(WindowCommand::ResizeWindow {
        frame: FrameRef::Primary,
        width: 900,
        height: 700,
        geometry_hints: GuiFrameGeometryHints {
            base_width: 0,
            base_height: 0,
            min_width: 0,
            min_height: 0,
            width_inc: 1,
            height_inc: 1,
        },
        resize_request_id: None,
    });

    assert_eq!(
        app.frame_windows
            .primary_window()
            .map_or((0, 0), |ws| ws.native_size()),
        (900, 700)
    );
}

#[test]
fn pre_bootstrap_window_decorations_update_native_fallback_chrome() {
    let mut app = make_test_app();

    app.handle_window(WindowCommand::SetWindowDecorations {
        frame: FrameRef::Primary,
        decorated: false,
    });

    assert!(
        !app.frame_windows
            .primary_window()
            .expect("primary window state")
            .chrome()
            .decorations_enabled
    );
}

#[test]
fn set_frame_appearance_and_transparent_titlebar_update_primary_and_pending_windows() {
    use neomacs_display_protocol::NativeWindowAppearance;

    let mut app = make_test_app();

    app.handle_window(WindowCommand::SetFrameAppearance {
        frame: FrameRef::Primary,
        appearance: NativeWindowAppearance::Dark,
    });
    app.handle_window(WindowCommand::SetFrameTransparentTitlebar {
        frame: FrameRef::Primary,
        transparent: false,
    });
    {
        let chrome = app
            .frame_windows
            .primary_window()
            .expect("primary window state")
            .chrome();
        assert_eq!(chrome.appearance, NativeWindowAppearance::Dark);
        assert_eq!(chrome.transparent_titlebar, Some(false));
    }

    app.handle_window(WindowCommand::CreateWindow {
        frame: FrameRef::Frame(0x42),
        width: 800,
        height: 600,
        title: String::from("secondary"),
        geometry_hints: GuiFrameGeometryHints {
            base_width: 0,
            base_height: 0,
            min_width: 1,
            min_height: 1,
            width_inc: 8,
            height_inc: 16,
        },
        visibility: crate::thread_comm::WindowVisibility::Visible,
        override_redirect: false,
        decorated: true,
        background: None,
    });
    app.handle_window(WindowCommand::SetFrameAppearance {
        frame: FrameRef::Frame(0x42),
        appearance: NativeWindowAppearance::Light,
    });
    app.handle_window(WindowCommand::SetFrameTransparentTitlebar {
        frame: FrameRef::Frame(0x42),
        transparent: true,
    });

    let pending = app
        .frame_windows
        .pending_creates
        .iter()
        .find(|p| p.emacs_frame_id == 0x42)
        .expect("pending secondary window");
    assert_eq!(pending.appearance, NativeWindowAppearance::Light);
    assert_eq!(pending.transparent_titlebar, Some(true));
}

#[test]
fn adopt_primary_window_command_updates_existing_primary_render_state_identity() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }

    app.handle_window(WindowCommand::AdoptPrimaryFrame {
        frame: FrameRef::Frame(0x1000),
    });

    assert_eq!(app.frame_windows.primary_frame_id(), Some(0x1000));
    assert_eq!(
        app.frame_windows
            .primary_window()
            .map(|ws| &ws.render)
            .map(|frame| frame.emacs_frame_id),
        Some(0x1000)
    );
}

#[test]
fn popup_without_native_owner_is_not_presented() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }
    app.frame_windows.adopt_primary_frame_id(0x1000);

    app.handle_ui(UiCommand::ShowPopupMenu {
        tooltips: None,
        request_id: None,
        token: neomacs_display_protocol::menu::MenuToken::fresh(),
        frame: FrameRef::Frame(0x1000),
        placement: neomacs_display_protocol::PopupPlacement::at(
            neomacs_display_protocol::Point::new(10.0, 20.0),
        ),
        items: vec![PopupMenuItem {
            kind: neomacs_display_protocol::menu::MenuItemKind::Command {
                availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                indicator: neomacs_display_protocol::menu::MenuIndicator::None,
            },
            help: None,
            label: "Open".to_string(),
            shortcut: String::new(),
            depth: 0,
        }],
        title: None,
        fg: None,
        bg: None,
    });

    assert_eq!(app.menus.owner(), None);
    assert!(
        !app.frame_windows
            .primary_window()
            .is_some_and(|ws| ws.render.compositor.dirty)
    );
}

#[test]
fn hide_popup_menu_marks_primary_chrome_dirty_without_popup() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }
    if let Some(ws) = app.frame_windows.primary_window_mut() {
        ws.render
            .with_chrome_interaction_mut(|chrome| chrome.menu_bar_active = Some(3))
    } else {
        false
    };
    if let Some(ws) = app.frame_windows.primary_window_mut() {
        ws.render.compositor.dirty = false
    };

    app.handle_ui(UiCommand::HidePopupMenu {
        token: neomacs_display_protocol::menu::MenuToken::fresh(),
    });

    assert_eq!(
        app.frame_windows
            .primary_window()
            .map_or(GuiChromeInteractionState::default(), |ws| ws
                .render
                .chrome
                .interaction)
            .menu_bar_active,
        None
    );
    assert!(
        app.frame_windows
            .primary_window()
            .is_some_and(|ws| ws.render.compositor.dirty)
    );
}

#[test]
fn old_popup_hide_must_not_erase_pending_heading_switch() {
    let mut app = make_test_app();
    let old = neomacs_display_protocol::menu::MenuToken::fresh();
    // The native hover path has selected Interactively and sent its request.
    // The evaluator then acknowledges closing the previous Help popup.
    let window = app
        .frame_windows
        .primary_window_mut()
        .expect("test primary");
    window.render.chrome.interaction.menu_bar_active = Some(5);
    app.menus.select_heading(
        crate::menus::MenuHeading {
            frame: window.render.emacs_frame_id,
            parent: winit::window::WindowId::from_raw(1),
            key: "lisp-interaction".into(),
            index: 5,
            compact: false,
        },
        false,
    );
    app.handle_ui(UiCommand::HidePopupMenu { token: old });
    assert_eq!(
        app.frame_windows
            .primary_window()
            .unwrap()
            .render
            .chrome
            .interaction
            .menu_bar_active,
        Some(5),
        "old popup cleanup erased the requested heading; the next hover reopens it"
    );
    let heading = app.menus.heading().unwrap().clone();
    for _ in 0..100 {
        assert_eq!(
            app.menus.select_heading(heading.clone(), false),
            crate::menus::HeadingAction::Keep
        );
    }
}

#[test]
fn keyboard_heading_switch_uses_controller_identity_and_wraps() {
    use neomacs_display_protocol::frame_chrome::*;
    let mut app = make_test_app();
    let items = ["help-menu", "lisp-interaction"]
        .iter()
        .enumerate()
        .map(|(index, key)| {
            neomacs_display_protocol::frame_chrome::PositionedMenuHeading::measure(
                neomacs_display_protocol::MenuBarItem {
                    index: index as u32,
                    key: (*key).into(),
                    label: (*key).into(),
                },
                index as f32 * 100.0,
                18.0,
                0.0,
                |_| neomacs_display_protocol::frame_chrome::MenuHeadingText::Cells { width: 100.0 },
            )
        })
        .collect();
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.frame_chrome = FrameChrome::layout(
        FrameSize::new(800.0, 600.0).unwrap(),
        vec![ChromeBandRequest::new(
            FrameChromeKind::MenuBar,
            18.0,
            FrameChromeContent::MenuBar(MenuBarContent::new(items, Color::WHITE, Color::BLACK)),
        )],
    )
    .unwrap();
    let window = app.frame_windows.primary_window_mut().unwrap();
    let owner = window.render.emacs_frame_id;
    window.render.compositor.current_frame = Some(frame);
    app.menus.select_heading(
        crate::menus::MenuHeading {
            frame: owner,
            parent: winit::window::WindowId::from_raw(1),
            key: "help-menu".into(),
            index: 0,
            compact: false,
        },
        false,
    );
    assert!(app.switch_native_menu_heading(-1));
    assert_eq!(app.menus.heading().unwrap().key, "lisp-interaction");
    assert!(app.switch_native_menu_heading(1));
    assert_eq!(app.menus.heading().unwrap().key, "help-menu");
    let heading = app.menus.heading().unwrap().clone();
    assert_eq!(
        app.menus.select_heading(heading, false),
        crate::menus::HeadingAction::Keep
    );
}

#[test]
fn popup_menu_for_unknown_secondary_does_not_fall_back_to_primary() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }

    app.handle_ui(UiCommand::ShowPopupMenu {
        tooltips: None,
        request_id: None,
        token: neomacs_display_protocol::menu::MenuToken::fresh(),
        frame: FrameRef::Frame(0x2000),
        placement: neomacs_display_protocol::PopupPlacement::at(
            neomacs_display_protocol::Point::new(10.0, 20.0),
        ),
        items: vec![PopupMenuItem {
            kind: neomacs_display_protocol::menu::MenuItemKind::Command {
                availability: neomacs_display_protocol::menu::MenuAvailability::Enabled,
                indicator: neomacs_display_protocol::menu::MenuIndicator::None,
            },
            help: None,
            label: "Open".to_string(),
            shortcut: String::new(),
            depth: 0,
        }],
        title: None,
        fg: None,
        bg: None,
    });

    assert_eq!(app.menus.owner(), None);
    assert!(
        !app.frame_windows
            .primary_window()
            .is_some_and(|ws| ws.render.compositor.dirty)
    );
}

#[test]
fn a_bell_for_the_adopted_primary_frame_runs_the_effects_of_a_bell() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }
    app.frame_windows.adopt_primary_frame_id(0x1000);

    app.effects.cursor_error_pulse.enabled = true;

    // Without a native window no window system can flash or beep.
    app.handle_window(WindowCommand::RingBell {
        frame: FrameRef::Frame(0x1000),
        style: neomacs_display_protocol::bell::BellStyle::Visible,
    });

    let render = &app
        .frame_windows
        .primary_window()
        .expect("primary window")
        .render;
    assert!(render.compositor.renderer_effects.has_transient_effects());
    assert!(render.compositor.dirty);
    assert!(!render.overlays.bell_flash.is_on());
}

#[test]
fn a_bell_starts_the_flash_and_the_effects_of_its_own_frame() {
    let mut render = make_test_device().map(|device| {
        super::frame_windows::GuiFrameRenderState::new(
            0x1000,
            &device,
            1.0,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        )
    });
    let Some(render) = render.as_mut() else {
        return;
    };
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.add_window_info(
        DisplayWindowId::new(7),
        1,
        1,
        50,
        50,
        neomacs_display_protocol::presentation_origin::BufferModiff::default(),
        0.0,
        0.0,
        400.0,
        300.0,
        20.0,
        0.0,
        0.0,
        true,
        false,
        17.0,
        String::new(),
        String::new(),
        false,
    );
    render.compositor.current_frame = Some(frame);

    let mut effects = EffectsConfig::default();
    effects.cursor_error_pulse.enabled = true;
    effects.edge_snap.enabled = true;
    render.show_bell(
        Some(crate::platform::bell::BellFlash::X11),
        &effects,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    assert!(render.overlays.bell_flash.is_on());
    assert!(render.compositor.renderer_effects.has_transient_effects());
    assert!(render.compositor.dirty);
}

#[test]
fn adopted_primary_pointer_target_uses_real_frame_id() {
    let mut app = make_test_app();
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }
    app.frame_windows.adopt_primary_frame_id(0x1000);
    if let Some(ws) = app.frame_windows.primary_window_mut() {
        ws.render.set_current_frame(
            Some(FrameGlyphBuffer::with_size(800.0, 600.0)),
            None,
            Default::default(),
            Default::default(),
        );
    };

    let (x, y, frame_id) = app.pointer_target_at(12.0, 34.0);

    assert_eq!((x, y), (12.0, 34.0));
    assert_eq!(frame_id, 0x1000);
}

#[test]
fn unknown_secondary_frame_snapshot_does_not_fall_back_to_primary() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let Some(device) = make_test_device() else {
        return;
    };
    let __render = super::frame_windows::GuiFrameRenderState::new(
        0,
        &device,
        app.frame_windows
            .primary_window()
            .map_or(1.0, |ws| ws.scale_factor()),
        app.frame_windows.fps_enabled,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    if let Some(window_state) = app.frame_windows.primary_window_mut() {
        window_state.render = __render;
    }
    if let Some(ws) = app.frame_windows.primary_window_mut() {
        ws.render.set_current_frame(
            Some(FrameGlyphBuffer::with_size(800.0, 600.0)),
            None,
            Default::default(),
            Default::default(),
        );
    };
    if let Some(ws) = app.frame_windows.primary_window_mut() {
        ws.render.compositor.dirty = false
    };

    let mut secondary = FrameGlyphBuffer::with_size(320.0, 240.0);
    secondary.set_frame_identity(
        neomacs_display_protocol::types::DisplayFrameId::new(0x2000),
        neomacs_display_protocol::types::DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        false,
        0.0,
        neomacs_display_protocol::types::Color::BLACK,
        false,
        1.0,
    );
    emacs
        .frame_tx
        .submit(seal_state(FrameDisplayState::from_frame_glyph_buffer(
            &secondary,
        )))
        .expect("queue secondary snapshot");

    app.poll_frame();

    assert_eq!(
        app.frame_windows
            .primary_window()
            .and_then(|ws| ws.render.compositor.current_frame.as_ref())
            .map(|frame| frame.width),
        Some(800.0)
    );
}

#[test]
fn installing_frame_emits_activation_before_replaced_presentation_retirement() {
    for asynchronous in [false, true] {
        let comms = ThreadComms::new();
        let (emacs, render) = comms.split();
        let mut app = RenderApp::new(
            render,
            800,
            600,
            "test".to_string(),
            Arc::new(crate::render_thread::ImageRenderState::default()),
            Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
            true,
            #[cfg(feature = "neo-term")]
            crate::terminal::new_shared_terminals(),
        );
        app.frame_windows.adopt_primary_frame_id(0x42);
        let (wake, wakes) = crossbeam_channel::unbounded();
        if asynchronous {
            app.frame_preparation = Some(
                super::frame_preparation::FramePreparation::spawn(
                    app.comms.frame_rx.clone(),
                    move || {
                        let _ = wake.send(());
                    },
                )
                .unwrap(),
            );
        }

        emacs
            .frame_tx
            .submit(presentation_state(0x42, 0, 41))
            .expect("queue initial presentation");
        if asynchronous {
            wakes
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        }
        app.poll_frame();
        let events = emacs.input_rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(
            events.as_slice(),
            [crate::thread_comm::InputEvent::PresentationActivated {
                presentation: 41,
                emacs_frame_id: 0x42,
            }]
        ));

        emacs
            .frame_tx
            .submit(presentation_state(0x42, 0, 42))
            .expect("queue replacement presentation");
        if asynchronous {
            wakes
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
        }
        app.poll_frame();
        let events = emacs.input_rx.try_iter().collect::<Vec<_>>();
        assert!(matches!(
            events.as_slice(),
            [
                crate::thread_comm::InputEvent::PresentationActivated {
                    presentation: 42,
                    emacs_frame_id: 0x42,
                },
                crate::thread_comm::InputEvent::PresentationRetired { presentation: 41 },
            ]
        ));
    }
}

#[test]
fn superseded_pending_frame_is_discarded_before_activation() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );

    emacs
        .frame_tx
        .submit(presentation_state(0x51, 0x50, 51))
        .expect("queue first deferred child");
    app.poll_frame();
    emacs
        .frame_tx
        .submit(presentation_state(0x51, 0x50, 52))
        .expect("queue replacement deferred child");
    app.poll_frame();

    assert_eq!(app.pending_child_frames.len(), 1);
    let events = emacs.input_rx.try_iter().collect::<Vec<_>>();
    assert!(matches!(
        events.as_slice(),
        [crate::thread_comm::InputEvent::PresentationDiscarded {
            presentation: 51,
            emacs_frame_id: 0x51,
        }]
    ));
}

#[test]
fn poll_frame_routes_nested_child_through_its_presented_ancestor_to_the_root_window() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    app.frame_windows.adopt_primary_frame_id(0x42);

    let mut root = FrameGlyphBuffer::with_size(800.0, 600.0);
    root.presentation_id = neomacs_display_protocol::PresentationId::new(40);
    root.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(0x42),
        neomacs_display_protocol::DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    let mut parent = FrameGlyphBuffer::with_size(300.0, 200.0);
    parent.presentation_id = neomacs_display_protocol::PresentationId::new(41);
    parent.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(0x50),
        neomacs_display_protocol::DisplayFrameId::new(0x42),
        100.0,
        80.0,
        1,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    let mut nested = FrameGlyphBuffer::with_size(120.0, 80.0);
    nested.presentation_id = neomacs_display_protocol::PresentationId::new(42);
    nested.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(0x51),
        neomacs_display_protocol::DisplayFrameId::new(0x50),
        15.0,
        12.0,
        2,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    emacs
        .frame_tx
        .submit(seal_state(FrameDisplayState::from_frame_glyph_buffer(
            &nested,
        )))
        .unwrap();
    app.poll_frame();
    assert_eq!(app.pending_child_frames.len(), 1);
    assert!(
        app.frame_windows
            .primary_window()
            .unwrap()
            .render
            .compositor
            .child_frames
            .frames
            .is_empty()
    );
    assert!(emacs.input_rx.is_empty());

    emacs
        .frame_tx
        .submit(seal_state(FrameDisplayState::from_frame_glyph_buffer(
            &parent,
        )))
        .unwrap();
    app.poll_frame();
    assert_eq!(app.pending_child_frames.len(), 2);
    assert!(emacs.input_rx.is_empty());

    emacs
        .frame_tx
        .submit(seal_state(FrameDisplayState::from_frame_glyph_buffer(
            &root,
        )))
        .unwrap();
    app.poll_frame();

    {
        let window = app.frame_windows.primary_window().unwrap();
        let nested = window
            .render
            .compositor
            .child_frames
            .frames
            .get(&0x51)
            .expect("nested child routed to root window");
        assert_eq!((nested.abs_x, nested.abs_y), (115.0, 92.0));
        assert_eq!(window.render.compositor.child_frames.frames.len(), 2);
    }
    assert!(app.pending_child_frames.is_empty());
    let events = emacs.input_rx.try_iter().collect::<Vec<_>>();
    assert!(matches!(
        events.as_slice(),
        [
            crate::thread_comm::InputEvent::PresentationActivated {
                presentation: 40,
                emacs_frame_id: 0x42,
            },
            crate::thread_comm::InputEvent::PresentationActivated {
                presentation: 41,
                emacs_frame_id: 0x50,
            },
            crate::thread_comm::InputEvent::PresentationActivated {
                presentation: 42,
                emacs_frame_id: 0x51,
            },
        ]
    ));

    let mut cyclic_parent = FrameGlyphBuffer::with_size(300.0, 200.0);
    cyclic_parent.presentation_id = neomacs_display_protocol::PresentationId::new(43);
    cyclic_parent.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(0x50),
        neomacs_display_protocol::DisplayFrameId::new(0x51),
        100.0,
        80.0,
        1,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    emacs
        .frame_tx
        .submit(seal_state(FrameDisplayState::from_frame_glyph_buffer(
            &cyclic_parent,
        )))
        .unwrap();
    app.poll_frame();
    assert_eq!(
        app.frame_windows
            .primary_window()
            .unwrap()
            .render
            .compositor
            .child_frames
            .frames[&0x50]
            .frame
            .presentation_id
            .get(),
        41,
        "invalid cycle must preserve the previously coherent scene"
    );
    let events = emacs.input_rx.try_iter().collect::<Vec<_>>();
    assert!(matches!(
        events.as_slice(),
        [crate::thread_comm::InputEvent::PresentationDiscarded {
            presentation: 43,
            emacs_frame_id: 0x50,
        }]
    ));

    app.handle_window(WindowCommand::RemoveChildFrame {
        frame: FrameRef::Frame(0x50),
    });
    let mut retired = emacs
        .input_rx
        .try_iter()
        .filter_map(|event| match event {
            crate::thread_comm::InputEvent::PresentationRetired { presentation } => {
                Some(presentation)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    retired.sort_unstable();
    assert_eq!(retired, vec![41, 42]);
    assert!(
        app.frame_windows
            .primary_window()
            .unwrap()
            .render
            .compositor
            .child_frames
            .frames
            .is_empty()
    );
}

#[test]
fn asynchronous_preparation_coalesces_bursts_and_preserves_frame_identity() {
    use super::frame_preparation::FramePreparation;
    let (emacs, render) = ThreadComms::new().split();
    let (incoming, receive) = (emacs.frame_tx, render.frame_rx);
    let (wake, wakes) = crossbeam_channel::unbounded();
    incoming.submit(presentation_state(1, 0, 10)).unwrap();
    incoming.submit(presentation_state(2, 1, 11)).unwrap();
    let mut latest = presentation_state(1, 0, 12).into_state();
    let mut matrix = neomacs_display_protocol::GlyphMatrix::new(1, 1);
    matrix.set_row_damage(0, neomacs_display_protocol::glyph_matrix::RowDamage::Reused);
    let bounds = neomacs_display_protocol::Rect::new(0.0, 0.0, 800.0, 600.0);
    latest
        .window_matrices
        .push(neomacs_display_protocol::glyph_matrix::WindowMatrixEntry {
            window_id: DisplayWindowId::new(1),
            matrix: matrix.seal(),
            pixel_bounds: bounds,
            text_pixel_bounds: bounds,
            text_clip_bounds: None,
            selected: true,
        });
    let superseded = incoming.submit(seal_state(latest)).unwrap().unwrap();
    assert_eq!(superseded.presentation().get(), 10);
    let worker = FramePreparation::spawn(receive, move || {
        let _ = wake.send(());
    })
    .unwrap();
    let timeout = std::time::Duration::from_secs(10);
    wakes.recv_timeout(timeout).unwrap();
    wakes.recv_timeout(timeout).unwrap();
    let prepared: Vec<_> = worker.ready().collect();
    assert_eq!(prepared.len(), 2);
    assert_eq!(prepared[0].frame.presentation_id.get(), 11);
    assert_eq!(prepared[0].frame.frame_placement.parent().unwrap().get(), 1);
    assert_eq!(prepared[1].frame.presentation_id.get(), 12);
    assert!(
        matches!(
            prepared[1].damage.windows[&1].rows[0].damage,
            neomacs_display_protocol::glyph_matrix::RowDamage::New
        ),
        "coalescing must invalidate damage relative to the skipped predecessor"
    );
    for item in &prepared {
        assert_eq!(item.frame.presentation_id, item.state.presentation());
        assert_eq!(item.frame.frame_placement, item.state.frame_placement);
        assert_eq!(
            item.frame.glyphs.len(),
            item.state.materialize().glyphs.len()
        );
    }
}

#[test]
fn asynchronous_preparation_stops_with_a_full_result_queue() {
    use super::frame_preparation::FramePreparation;
    let (emacs, render) = ThreadComms::new().split();
    let (incoming, receive) = (emacs.frame_tx, render.frame_rx);
    let (wake, wakes) = crossbeam_channel::unbounded();
    for id in 1..=4 {
        incoming.submit(presentation_state(id, 0, id)).unwrap();
    }
    let worker = FramePreparation::spawn(receive, move || {
        let _ = wake.send(());
    })
    .unwrap();
    let timeout = std::time::Duration::from_secs(10);
    wakes.recv_timeout(timeout).unwrap();
    wakes.recv_timeout(timeout).unwrap();
    // Leave the two-slot result queue full and the evaluator sender alive.
    // Dropping the worker must release its wake callback without any drain.
    drop(worker);
    assert!(matches!(
        wakes.recv_timeout(timeout),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected)
    ));
    drop(incoming);
}

#[test]
fn cursor_motion_mid_animation_stays_paced_without_unpaced_cursor_animation() {
    use super::cursor::CursorTarget;
    use super::frame_sched::{
        ClockSource, DemandReason, FrameCoordinator, FrameTick, NativeWindowId, PacingAction,
        RenderWork, SubmissionResult,
    };
    use super::frame_windows::GuiFrameRenderState;
    use neomacs_display_protocol::frame_time::observe_platform_now;
    use std::num::NonZeroU16;
    use std::time::Duration;

    let tick = |at| FrameTick {
        frame_time: at,
        target_presentation_time: at,
        estimated_interval: Duration::from_nanos(16_666_667),
        source: ClockSource::Synthetic,
    };
    let now = observe_platform_now();
    let id = NativeWindowId(0x42);
    let rate = NonZeroU16::new(60).unwrap();
    let mut coordinator = FrameCoordinator::new();
    let mut render = GuiFrameRenderState::new_without_device(0x42, false, now);
    render.set_current_frame(
        Some(FrameGlyphBuffer::with_size(800.0, 600.0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.cursor.anim_enabled = true;
    render.cursor.blink_enabled = true;
    render.cursor.blink_interval = Duration::from_millis(500);
    render.cursor.last_blink_toggle = now;
    let target = CursorTarget {
        window_id: 7,
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        style: CursorStyle::FilledBox,
        frame_id: 0x42,
    };
    render.cursor.set_target(target.clone(), now);
    render
        .cursor
        .set_target(CursorTarget { y: 100.0, ..target }, now);
    assert!(render.cursor.is_animating());

    // Initial paced motion frame at t0.
    let t0 = now.plus(Duration::from_millis(16));
    assert!(render.tick_cursor_animation(t0));
    assert!(render.cursor.is_animating());
    let motion_0 =
        RenderApp::reconcile_cursor_motion_demand(&mut coordinator, id, &render, true, rate, t0);
    let anim_0 = RenderApp::reconcile_cursor_animation_demand(&mut coordinator, id, &render, t0);
    assert_eq!(motion_0, PacingAction::RequestRedraw);
    assert_eq!(anim_0, PacingAction::Sleep);
    let plan0 = coordinator.begin_frame(id, tick(t0));
    assert!(matches!(plan0.work, RenderWork::CompositeOnly { .. }));
    assert!(plan0.reasons.contains(DemandReason::CursorMotion));
    assert!(
        !plan0.reasons.contains(DemandReason::CursorAnimation),
        "mid-animation cursor motion must be driven by paced CursorMotion, not unpaced CursorAnimation"
    );
    render.begin_presentable_render(plan0.work);
    coordinator.finish_frame(id, &plan0, SubmissionResult::Submitted, t0);

    // Immediate post-present about_to_wait 2 ms later while still animating:
    // tick_cursor_animation advances the spring, but MaxRate(60) has not
    // elapsed yet, so NO redraw may be requested immediately.
    let t1 = t0.plus(Duration::from_millis(2));
    assert!(render.tick_cursor_animation(t1));
    assert!(render.cursor.is_animating());
    let motion_1 =
        RenderApp::reconcile_cursor_motion_demand(&mut coordinator, id, &render, true, rate, t1);
    let anim_1 = RenderApp::reconcile_cursor_animation_demand(&mut coordinator, id, &render, t1);
    assert!(
        matches!(motion_1, PacingAction::WakeAt(_)),
        "MaxRate(60) should schedule a future wake, got {motion_1:?}"
    );
    assert_eq!(
        anim_1,
        PacingAction::Sleep,
        "mid-animation interpolation must NOT submit unpaced CursorAnimation(NextPresentation)"
    );

    // A discrete blink toggle WHILE animating must still request an immediate
    // CursorAnimation(NextPresentation) frame even if tick_cursor_animation
    // runs on the same pass.
    let t_blink = now.plus(Duration::from_millis(500));
    assert!(render.tick_cursor_blink(t_blink, false, None));
    render
        .cursor
        .set_target(CursorTarget { y: 180.0, ..target }, t_blink);
    let t_blink_pass = t_blink.plus(Duration::from_millis(2));
    let _ = render.tick_cursor_animation(t_blink_pass);
    let anim_blink =
        RenderApp::reconcile_cursor_animation_demand(&mut coordinator, id, &render, t_blink_pass);
    assert_eq!(
        anim_blink,
        PacingAction::RequestRedraw,
        "blink toggle must request an immediate NextPresentation frame"
    );
    let plan_blink = coordinator.begin_frame(id, tick(t_blink_pass));
    assert!(plan_blink.reasons.contains(DemandReason::CursorAnimation));
    render.begin_presentable_render(plan_blink.work);
    coordinator.finish_frame(id, &plan_blink, SubmissionResult::Submitted, t_blink_pass);

    // Final settling sample (cursor.is_animating() becomes false):
    // CursorMotion is retracted, so the final sample MUST submit an immediate
    // CursorAnimation(NextPresentation) so the settled cursor reaches screen.
    render.cursor.blink_enabled = false;
    let t_settle = t_blink.plus(Duration::from_secs(3));
    assert!(render.tick_cursor_animation(t_settle));
    assert!(!render.cursor.is_animating());
    let motion_settle = RenderApp::reconcile_cursor_motion_demand(
        &mut coordinator,
        id,
        &render,
        true,
        rate,
        t_settle,
    );
    let anim_settle =
        RenderApp::reconcile_cursor_animation_demand(&mut coordinator, id, &render, t_settle);
    assert_eq!(motion_settle, PacingAction::Sleep);
    assert_eq!(
        anim_settle,
        PacingAction::RequestRedraw,
        "final settled sample must still present via NextPresentation when CursorMotion retracts"
    );
    // Confirm the coordinator still consumes the Immediate CursorAnimation
    // demand on begin_frame even after retract(CursorAnimation) ran with
    // blink_enabled == false.
    let plan_settle = coordinator.begin_frame(id, tick(t_settle));
    assert!(matches!(plan_settle.work, RenderWork::CompositeOnly { .. }));
    assert!(
        plan_settle.reasons.contains(DemandReason::CursorAnimation),
        "final settled sample must survive blink-off retract and reach begin_frame"
    );
    assert!(!plan_settle.reasons.contains(DemandReason::CursorMotion));
}

#[test]
fn capture_display_debug_state_command_returns_last_presented_and_fallback_snapshots() {
    use crate::thread_comm::AssetCommand;
    use neomacs_display_protocol::{
        DisplayDebugRect, LastPresentedFrameSummary, PresentationId, PresentedRenderPath,
    };

    let mut app = make_test_app();
    let win_id = DisplayWindowId::new(17);
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.presentation_id = PresentationId::new(11);
    frame.set_phys_cursor(PhysCursor {
        window_id: win_id,
        charpos: 25,
        row: 2,
        col: 0,
        slot_id: DisplaySlotId {
            window_id: win_id,
            row: 2,
            col: 0,
        },
        x: 0.0,
        y: 40.0,
        width: 10.0,
        height: 20.0,
        ascent: 15.0,
        style: CursorStyle::FilledBox,
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        anchor: None,
    });

    {
        let primary = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        primary.render.compositor.current_frame = Some(frame);
        primary.render.last_presented_frame = None;
    }

    // Before any swapchain present, CaptureDisplayDebugState reports NotYetPresented.
    let (tx1, rx1) = crossbeam_channel::bounded(1);
    app.handle_asset(AssetCommand::CaptureDisplayDebugState { reply: tx1 });
    let before = rx1.recv().expect("debug reply before present");
    assert_eq!(before.len(), 1);
    assert!(before[0].is_primary);
    assert_eq!(before[0].render_path, PresentedRenderPath::NotYetPresented);
    assert_eq!(before[0].presentation_id, 11);
    assert!(before[0].has_active_cursor);

    // Once present.rs records LastPresentedFrameSummary, CaptureDisplayDebugState
    // returns the exact presented metrics and render_path.
    {
        let primary = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        primary.render.presented_frame_seq = 9;
        primary.render.last_presented_frame = Some(LastPresentedFrameSummary {
            presentation_id: PresentationId::new(11),
            frame_seq: 9,
            render_path: PresentedRenderPath::RetainedStatic,
            scale_factor: 2.0,
            surface_width: 1600,
            surface_height: 1200,
            logical_width: 800.0,
            logical_height: 600.0,
            has_active_cursor: true,
            cursor_visible: false,
            blink_enabled: true,
            inverse_video_active: false,
            is_animating: true,
            animated_cursor_rect: Some(DisplayDebugRect::from_array([0.0, 40.0, 10.0, 20.0])),
            input_scroll_active: false,
            input_scroll_offset: 0.0,
        });
    }

    let (tx2, rx2) = crossbeam_channel::bounded(1);
    app.handle_asset(AssetCommand::CaptureDisplayDebugState { reply: tx2 });
    let after = rx2.recv().expect("debug reply after present");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].frame_seq, 9);
    assert_eq!(after[0].render_path, PresentedRenderPath::RetainedStatic);
    assert_eq!(after[0].scale_factor, 2.0);
    assert_eq!(after[0].surface_px, [1600, 1200]);
    assert!(!after[0].cursor_visible);
    assert!(!after[0].inverse_video_active);
    assert!(after[0].is_animating);
}

#[test]
fn dump_frame_glyphs_mode_uses_oncelock_cache() {
    let first = super::frame_ingest::dump_frame_glyphs_mode();
    let second = super::frame_ingest::dump_frame_glyphs_mode();
    assert_eq!(first, second);
    // Both calls return the exact same cached &'static str pointer when set.
    if let (Some(a), Some(b)) = (first, second) {
        assert_eq!(a.as_ptr(), b.as_ptr());
    }
}

fn resize_presentation(width: f32, height: f32, presentation: u64) -> SealedFramePresentation {
    let mut frame = FrameGlyphBuffer::with_size(width, height);
    frame.presentation_id = neomacs_display_protocol::PresentationId::new(presentation);
    frame.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(1),
        neomacs_display_protocol::DisplayFrameId::new(0),
        0.0,
        0.0,
        0,
        false,
        0.0,
        neomacs_display_protocol::Color::BLACK,
        false,
        1.0,
    );
    seal_state(FrameDisplayState::from_frame_glyph_buffer(&frame))
}

/// Inside the typed size/move loop the evaluator wake installs a queued
/// presentation before `about_to_wait` runs again. An old extent stays
/// withheld, and the requested extent releases it. The wake does not present;
/// a cleared withhold asks the coordinator for one paint.
#[test]
fn modal_resize_wake_installs_the_matching_presentation() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    app.frame_windows.adopt_primary_frame_id(1);
    {
        let window = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        let mut retained = FrameGlyphBuffer::with_size(800.0, 600.0);
        retained.presentation_id = neomacs_display_protocol::PresentationId::new(1);
        window.render.set_current_frame(
            Some(retained),
            None,
            Default::default(),
            Default::default(),
        );
        window.render.note_native_resize(800, 1000);
        assert!(window.render.native_resize_withheld());
        window
            .render
            .native_size_move
            .force(super::native_size_move::NativeSizeMove::InLoop);
    }

    emacs
        .frame_tx
        .submit(resize_presentation(800.0, 600.0, 2))
        .expect("queue old-extent presentation");
    winit::application::ApplicationHandler::proxy_wake_up(&mut app, &PanicLoop);
    {
        let window = app.frame_windows.primary_window().expect("primary window");
        let frame = window
            .render
            .compositor
            .current_frame
            .as_ref()
            .expect("retained presentation");
        assert_eq!(
            frame.presentation_id.get(),
            2,
            "a wake during a withheld native resize must ingest the queued presentation"
        );
        assert_eq!(frame.height, 600.0);
        assert!(
            window.render.native_resize_withheld(),
            "a presentation of the old extent must not release the native resize"
        );
    }

    emacs
        .frame_tx
        .submit(resize_presentation(800.0, 1000.0, 3))
        .expect("queue matching presentation");
    winit::application::ApplicationHandler::proxy_wake_up(&mut app, &PanicLoop);
    {
        let window = app.frame_windows.primary_window().expect("primary window");
        let frame = window
            .render
            .compositor
            .current_frame
            .as_ref()
            .expect("matching presentation");
        assert_eq!(frame.presentation_id.get(), 3);
        assert_eq!(frame.height, 1000.0);
        assert!(
            !window.render.native_resize_withheld(),
            "a presentation of the requested extent releases the native resize"
        );
    }
}

/// A paint inside the typed size/move loop installs a queued presentation.
/// `about_to_wait` is not running, and the coordinator is what later draws.
/// Outside the loop a paint does not drain, so other platforms stay on the
/// frame-ready wake.
#[test]
fn modal_resize_paint_installs_the_matching_presentation() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = winit::window::WindowId::from_raw(7);
    app.frame_windows.adopt_primary_frame_id(1);
    app.frame_windows.primary_winit_id = Some(window_id);
    {
        let window = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        let mut retained = FrameGlyphBuffer::with_size(800.0, 600.0);
        retained.presentation_id = neomacs_display_protocol::PresentationId::new(1);
        window.render.set_current_frame(
            Some(retained),
            None,
            Default::default(),
            Default::default(),
        );
        window.render.note_native_resize(800, 1000);
        assert!(window.render.native_resize_withheld());
        window
            .render
            .native_size_move
            .force(super::native_size_move::NativeSizeMove::InLoop);
    }

    emacs
        .frame_tx
        .submit(resize_presentation(800.0, 1000.0, 2))
        .expect("queue matching presentation");
    winit::application::ApplicationHandler::window_event(
        &mut app,
        &PanicLoop,
        window_id,
        winit::event::WindowEvent::RedrawRequested,
    );
    {
        let window = app.frame_windows.primary_window().expect("primary window");
        let frame = window
            .render
            .compositor
            .current_frame
            .as_ref()
            .expect("matching presentation");
        assert_eq!(
            frame.presentation_id.get(),
            2,
            "a paint during a withheld native resize must ingest the queued presentation"
        );
        assert_eq!(frame.height, 1000.0);
        assert!(
            !window.render.native_resize_withheld(),
            "a paint of the requested extent releases the native resize"
        );
    }
}

/// A wake outside the size/move loop must not drain. That is the path X11,
/// Wayland, and macOS use: ingestion stays in `about_to_wait`.
#[test]
fn modal_resize_wake_outside_the_size_move_loop_leaves_the_queue() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    app.frame_windows.adopt_primary_frame_id(1);
    {
        let window = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        let mut retained = FrameGlyphBuffer::with_size(800.0, 600.0);
        retained.presentation_id = neomacs_display_protocol::PresentationId::new(1);
        window.render.set_current_frame(
            Some(retained),
            None,
            Default::default(),
            Default::default(),
        );
        window.render.note_native_resize(800, 1000);
        assert_eq!(
            window.render.native_size_move(),
            super::native_size_move::NativeSizeMove::Outside
        );
    }
    emacs
        .frame_tx
        .submit(resize_presentation(800.0, 1000.0, 2))
        .expect("queue matching presentation");
    winit::application::ApplicationHandler::proxy_wake_up(&mut app, &PanicLoop);
    let window = app.frame_windows.primary_window().expect("primary window");
    let frame = window
        .render
        .compositor
        .current_frame
        .as_ref()
        .expect("retained presentation");
    assert_eq!(
        frame.presentation_id.get(),
        1,
        "a wake outside the size/move loop must leave the queued presentation for about_to_wait"
    );
    assert!(window.render.native_resize_withheld());
}

/// A paint outside the size/move loop must not drain either.
#[test]
fn modal_resize_paint_outside_the_size_move_loop_leaves_the_queue() {
    let comms = ThreadComms::new();
    let (emacs, render) = comms.split();
    let mut app = RenderApp::new(
        render,
        800,
        600,
        "test".to_string(),
        Arc::new(crate::render_thread::ImageRenderState::default()),
        Arc::new((Mutex::new(Vec::new()), std::sync::Condvar::new())),
        true,
        #[cfg(feature = "neo-term")]
        crate::terminal::new_shared_terminals(),
    );
    let window_id = winit::window::WindowId::from_raw(7);
    app.frame_windows.adopt_primary_frame_id(1);
    app.frame_windows.primary_winit_id = Some(window_id);
    {
        let window = app
            .frame_windows
            .primary_window_mut()
            .expect("primary window");
        let mut retained = FrameGlyphBuffer::with_size(800.0, 600.0);
        retained.presentation_id = neomacs_display_protocol::PresentationId::new(1);
        window.render.set_current_frame(
            Some(retained),
            None,
            Default::default(),
            Default::default(),
        );
        window.render.note_native_resize(800, 1000);
    }
    emacs
        .frame_tx
        .submit(resize_presentation(800.0, 1000.0, 2))
        .expect("queue matching presentation");
    winit::application::ApplicationHandler::window_event(
        &mut app,
        &PanicLoop,
        window_id,
        winit::event::WindowEvent::RedrawRequested,
    );
    let window = app.frame_windows.primary_window().expect("primary window");
    let frame = window
        .render
        .compositor
        .current_frame
        .as_ref()
        .expect("retained presentation");
    assert_eq!(
        frame.presentation_id.get(),
        1,
        "a paint outside the size/move loop must leave the queued presentation for about_to_wait"
    );
    assert!(window.render.native_resize_withheld());
}

/// `ActiveEventLoop` values are not constructable outside winit. This wake
/// test never asks the loop to create a window or a display handle.
#[derive(Debug)]
struct PanicLoop;

impl winit::event_loop::ActiveEventLoop for PanicLoop {
    fn create_proxy(&self) -> winit::event_loop::EventLoopProxy {
        unimplemented!("modal resize wake test")
    }

    fn create_window(
        &self,
        _window_attributes: winit::window::WindowAttributes,
    ) -> Result<Box<dyn winit::window::Window>, winit::error::CreateWindowError> {
        unimplemented!("modal resize wake test")
    }

    fn create_custom_cursor(
        &self,
        _custom_cursor: winit::cursor::CustomCursorSource,
    ) -> Result<winit::cursor::CustomCursor, winit::error::CustomCursorError> {
        unimplemented!("modal resize wake test")
    }

    fn available_monitors(&self) -> Box<dyn Iterator<Item = winit::monitor::MonitorHandle>> {
        unimplemented!("modal resize wake test")
    }

    fn primary_monitor(&self) -> Option<winit::monitor::MonitorHandle> {
        unimplemented!("modal resize wake test")
    }

    fn listen_device_events(&self, _allowed: winit::event_loop::DeviceEvents) {
        unimplemented!("modal resize wake test")
    }

    fn system_theme(&self) -> Option<winit::window::Theme> {
        unimplemented!("modal resize wake test")
    }

    fn set_control_flow(&self, _control_flow: winit::event_loop::ControlFlow) {
        unimplemented!("modal resize wake test")
    }

    fn control_flow(&self) -> winit::event_loop::ControlFlow {
        unimplemented!("modal resize wake test")
    }

    fn exit(&self) {
        unimplemented!("modal resize wake test")
    }

    fn exiting(&self) -> bool {
        unimplemented!("modal resize wake test")
    }

    fn owned_display_handle(&self) -> winit::event_loop::OwnedDisplayHandle {
        unimplemented!("modal resize wake test")
    }

    fn rwh_06_handle(&self) -> &dyn winit::raw_window_handle::HasDisplayHandle {
        unimplemented!("modal resize wake test")
    }
}
