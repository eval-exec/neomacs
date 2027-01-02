use super::*;
use crate::core::frame_glyphs::{
    BufferTransitionTarget, ContentTransitionHint, CursorStyle, DisplaySlotId, FrameGlyph,
    FrameGlyphBuffer, PresentedWindowRegions, WindowCursor,
};
use crate::render_thread::cursor::CursorTarget;
#[cfg(feature = "neo-term")]
use crate::render_thread::terminal_expansion::TerminalExpansionUpdate;
use neomacs_display_protocol::FrameFaceMap;
use neomacs_display_protocol::types::Color;
use neovm_core::window::GuiFrameGeometryHints;

// =======================================================================
// Helper: create a FrameGlyphBuffer with specified identity fields
// =======================================================================

fn default_geometry_hints() -> GuiFrameGeometryHints {
    GuiFrameGeometryHints {
        base_width: 24,
        base_height: 16,
        min_width: 24,
        min_height: 16,
        width_inc: 8,
        height_inc: 16,
    }
}

#[cfg(target_os = "linux")]
fn pending_raster_window(frame_id: u64) -> GuiFrameWindowState {
    GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            frame_id,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    }
}

#[cfg(target_os = "linux")]
#[test]
fn display_raster_policy_survives_device_teardown_and_primary_readoption() {
    use crate::display_raster::DisplayRasterOptions;
    use neomacs_font_materializer::fontconfig::{
        SurfaceFontOptions, SurfaceSubpixelOrder, XftResources,
    };
    let options = DisplayRasterOptions::X11(SurfaceFontOptions::from_xlib_resources(
        XftResources::default(),
        SurfaceSubpixelOrder::Unknown,
    ));
    let mut manager = GuiFrameWindowManager::new();
    manager.set_font_raster_options(options);
    manager.set_primary_pending(pending_raster_window(42));
    manager.adopt_primary_frame_id(42);
    assert_eq!(manager.get(42).unwrap().render.font_raster_options, options);
    manager.clear_gpu_resident_state();
    assert_eq!(manager.get(42).unwrap().render.font_raster_options, options);

    let detached = manager.take_primary_window().unwrap();
    manager.clear_primary_mapping();
    manager.set_font_raster_options(DisplayRasterOptions::Wayland(SurfaceFontOptions::default()));
    manager.set_primary_pending(detached);
    manager.adopt_primary_frame_id(42);
    assert_eq!(
        manager.get(42).unwrap().render.font_raster_options,
        DisplayRasterOptions::Wayland(SurfaceFontOptions::default())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_preferences_reach_current_future_and_recreated_frame_atlases() {
    use crate::display_raster::DisplayRasterOptions;
    use neomacs_display_protocol::{
        DesktopFontAntialias, DesktopFontHinting, DesktopFontRenderOptions,
    };
    use neomacs_font_materializer::fontconfig::SurfaceFontOptions;
    let device =
        make_test_device().expect("Wayland font-policy regression requires a real GPU adapter");
    let preferences = |hinting| DesktopFontRenderOptions {
        antialias: DesktopFontAntialias::Grayscale,
        hinting,
        ..Default::default()
    };
    let full = preferences(DesktopFontHinting::Full);
    let slight = preferences(DesktopFontHinting::Slight);
    let wayland = DisplayRasterOptions::Wayland(SurfaceFontOptions::default());
    let mut manager = GuiFrameWindowManager::new();
    manager.set_primary_pending(pending_raster_window(42));
    manager.adopt_primary_frame_id(42);
    manager.set_font_raster_options(wayland.with_desktop_options(full));
    let assert_applied = |render: &mut GuiFrameRenderState, expected| {
        render.populate_glyph_atlas(&device, 1.0);
        let atlas = render.compositor.glyph_atlas.as_mut().unwrap();
        let generation = atlas.eviction_generation();
        atlas.set_font_surface_options(SurfaceFontOptions::from_desktop_options(expected));
        assert_eq!(
            atlas.eviction_generation(),
            generation,
            "installing the expected policy again must preserve existing atlas entries"
        );
        generation
    };
    let before = assert_applied(&mut manager.get_mut(42).unwrap().render, full);
    let live = wayland.with_desktop_options(slight);
    manager.set_font_raster_options(live);
    let after = assert_applied(&mut manager.get_mut(42).unwrap().render, slight);
    assert!(
        after > before,
        "a changed live policy invalidates old glyph masks"
    );
    manager.set_font_raster_options(live);
    assert_eq!(
        assert_applied(&mut manager.get_mut(42).unwrap().render, slight),
        after
    );

    manager.clear_gpu_resident_state();
    assert_applied(&mut manager.get_mut(42).unwrap().render, slight);
    let _old_window = manager.take_primary_window().unwrap();
    manager.clear_primary_mapping();
    manager.set_primary_pending(pending_raster_window(43));
    manager.adopt_primary_frame_id(43);
    assert_eq!(manager.get(43).unwrap().render.font_raster_options, live);
    assert_applied(&mut manager.get_mut(43).unwrap().render, slight);

    let x11 = DisplayRasterOptions::X11(SurfaceFontOptions::default());
    assert_eq!(
        x11.with_desktop_options(full),
        x11,
        "desktop PGTK preferences must not change an X11 surface"
    );
}

#[test]
fn gui_text_input_policy_enables_native_ime_on_window_creation() {
    let policy = NativeTextInputPolicy::for_gui_frame();

    assert_eq!(
        policy.initial_cursor_area,
        ImeCursorArea {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        }
    );
    let enable = policy.enable_request();
    assert!(enable.capabilities().cursor_area());
    assert!(enable.capabilities().hint_and_purpose());
    assert_eq!(
        policy.request_for(None),
        Some(ImeRequest::Enable(enable)),
        "a window created with the IME disabled is enabled after creation"
    );
}

/// Windows creates the window with the enable request, so the request sent
/// after creation would attach the input context a second time.
#[test]
fn a_window_created_with_the_policy_ime_gets_no_second_enable_request() {
    let policy = NativeTextInputPolicy::for_gui_frame();
    let enabled = *policy.enable_request().capabilities();

    assert_eq!(policy.request_for(Some(enabled)), None);
}

/// GNU's compiled-in `ns-alternate-modifier' default is meta
/// (`src/nsterm.m:11576`), so the compiled default policy's Option shape
/// must be the full rewrite: an Option chord reaches Emacs as the layout's
/// shifted base key (M-<), never as the character macOS composes from it
/// (M-¯).
#[test]
fn gnu_default_policy_makes_the_option_key_a_command_modifier() {
    let policy = neomacs_display_protocol::ModifierPolicy::gnu_ns_default();

    assert_eq!(
        policy.option_as_alt_shape(),
        neomacs_display_protocol::OptionAsAltShape::Both,
        "GNU's ns-alternate-modifier defaults to meta, so an Option chord must \
         reach Emacs as the layout's shifted base key (M-<), never as the \
         character macOS composes from it (M-¯)"
    );
}

/// `mac-option-modifier nil' (GNU `none') must leave Option composing
/// characters.
#[test]
fn option_none_policy_leaves_option_composing_characters() {
    let policy = ModifierPolicy::gnu_ns_default().with_option_none();

    assert_eq!(
        policy.option_as_alt_shape(),
        neomacs_display_protocol::OptionAsAltShape::None,
    );
}

use neomacs_display_protocol::ModifierPolicy;

#[test]
fn child_focus_opacity_invalidates_retained_scene_without_new_payload() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let root = make_frame(0x42, 0);
    render.set_current_frame(Some(root), None, Default::default(), Default::default());
    let mut child = FrameGlyphBuffer::with_size(96.0, 64.0);
    child.set_frame_identity(
        neomacs_display_protocol::DisplayFrameId::new(0x43),
        neomacs_display_protocol::DisplayFrameId::new(0x42),
        0.0,
        0.0,
        1,
        false,
        0.0,
        Color::BLACK,
        false,
        1.0,
    );
    child.frame_alpha = [0.8, 0.4];
    let mut controls = crate::thread_comm::FrameOpacityState::default();
    controls.accept(0x42, [-1.0; 2], 0.2);
    controls.accept(0x43, [0.8, 0.4], 0.2);
    controls.set_redirects(vec![(0x42, Some(0x43))]);
    assert!(render.compositor.child_frames.update_frame(child));
    controls.focus(0x42, true);
    render.apply_frame_opacity(&controls);
    assert_eq!(
        render.compositor.child_frames.frames[&0x43].applied_frame_alpha,
        0.8
    );
    let cached_active_generation = render.compositor.current_scene_generation;
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    assert_eq!(
        render.compositor.child_frames.frames[&0x43].applied_frame_alpha,
        0.4
    );
    assert_ne!(
        render.compositor.current_scene_generation,
        cached_active_generation
    );
    let inactive_generation = render.compositor.current_scene_generation;
    // The first full repaint and the following compositor-only repaint call
    // the same selector, without replacing the evaluator payload. Neither can
    // validate a retained texture carrying the old active generation.
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    assert_eq!(
        render.compositor.current_scene_generation,
        inactive_generation
    );
    assert_ne!(
        render.compositor.current_scene_generation,
        cached_active_generation
    );
    controls.focus(0x42, true);
    render.apply_frame_opacity(&controls);
    assert_eq!(
        render.compositor.child_frames.frames[&0x43].applied_frame_alpha,
        0.8
    );
    assert_ne!(
        render.compositor.current_scene_generation,
        inactive_generation
    );
    controls.accept(0x43, [-1.0; 2], 0.2);
    let last = render.compositor.current_scene_generation;
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    controls.focus(0x42, true);
    render.apply_frame_opacity(&controls);
    assert_eq!(
        render.compositor.child_frames.frames[&0x43].applied_frame_alpha,
        0.8
    );
    assert_eq!(render.compositor.current_scene_generation, last);
}

#[test]
fn gnu_frame_alpha_focus_and_nil_retains_last_native_opacity() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut controls = crate::thread_comm::FrameOpacityState::default();
    controls.accept(0x42, [0.8, 0.4], 0.2);
    controls.focus(0x42, true);
    render.apply_frame_opacity(&controls);
    assert_eq!(render.applied_frame_alpha, 0.8);
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    assert_eq!(render.applied_frame_alpha, 0.4);
    controls.accept(0x42, [-1.0; 2], 0.2);
    controls.focus(0x42, true);
    render.apply_frame_opacity(&controls);
    assert_eq!(render.applied_frame_alpha, 0.4);
    controls.accept(0x42, [1.0; 2], 0.2);
    controls.focus(0x42, false);
    render.apply_frame_opacity(&controls);
    assert_eq!(render.applied_frame_alpha, 1.0);
}

#[cfg(feature = "neo-term")]
#[test]
fn terminal_expansion_replacement_is_atomic_and_invalidates_the_scene() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut editor_frame = make_frame(0x42, 0);
    let editor_glyph = FrameGlyph::Border {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
        row_role: neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
        clip_rect: None,
        x: 0.0,
        y: 0.0,
        width: 8.0,
        height: 19.0,
        color: Color::WHITE,
    };
    editor_frame.glyphs.push(editor_glyph.clone());
    render.set_current_frame(
        Some(editor_frame),
        None,
        Default::default(),
        Default::default(),
    );
    let face_id = neomacs_display_protocol::types::FaceId::new(0xffff_fff0);
    let generated_glyph = FrameGlyph::Border {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(1),
        row_role: neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
        clip_rect: None,
        x: 8.0,
        y: 0.0,
        width: 9.0,
        height: 19.0,
        color: Color::WHITE,
    };
    let generated_faces =
        FrameFaceMap::from_iter([(face_id, neomacs_display_protocol::face::Face::new(face_id))]);
    let expansion = TerminalExpansion::new(vec![generated_glyph], generated_faces);
    let initial_generation = render.compositor.current_scene_generation;

    assert_eq!(
        render.replace_terminal_expansion(expansion.clone()),
        TerminalExpansionUpdate::Replaced
    );
    assert!(render.compositor.dirty);
    assert_ne!(
        render.compositor.current_scene_generation,
        initial_generation
    );
    // The editor snapshot remains immutable; terminal state is composed only
    // into the frame exposed for rendering.
    assert_eq!(
        render
            .compositor
            .current_frame
            .as_ref()
            .unwrap()
            .glyphs
            .len(),
        1
    );
    let composed = render.current_frame_clone().expect("composed frame");
    assert_eq!(
        composed.glyphs,
        vec![editor_glyph.clone(), expansion.glyphs()[0].clone()]
    );
    assert!(composed.faces.contains_key(&face_id));

    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    let installed_generation = render.compositor.current_scene_generation;
    assert_eq!(
        render.replace_terminal_expansion(expansion),
        TerminalExpansionUpdate::Unchanged
    );
    assert!(!render.compositor.dirty);
    assert_eq!(
        render.compositor.current_scene_generation,
        installed_generation
    );

    assert_eq!(
        render.replace_terminal_expansion(TerminalExpansion::default()),
        TerminalExpansionUpdate::Replaced
    );
    assert!(render.compositor.dirty);
    assert_ne!(
        render.compositor.current_scene_generation,
        installed_generation
    );
    let composed = render.current_frame_clone().expect("editor-only frame");
    assert_eq!(composed.glyphs, vec![editor_glyph]);
    assert!(!composed.faces.contains_key(&face_id));
}

#[cfg(feature = "neo-term")]
#[test]
fn terminal_expansion_rejects_editor_face_collisions_without_partial_installation() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let editor_face_id = neomacs_display_protocol::types::FaceId::new(0xffff_fff0);
    let retained_face_id = neomacs_display_protocol::types::FaceId::new(0xffff_fff1);
    let mut editor_frame = make_frame(0x42, 0);
    editor_frame.faces.insert(
        editor_face_id,
        neomacs_display_protocol::face::Face::new(editor_face_id),
    );
    render.set_current_frame(
        Some(editor_frame),
        None,
        Default::default(),
        Default::default(),
    );
    let retained = TerminalExpansion::new(
        Vec::new(),
        FrameFaceMap::from_iter([(
            retained_face_id,
            neomacs_display_protocol::face::Face::new(retained_face_id),
        )]),
    );
    assert_eq!(
        render.replace_terminal_expansion(retained),
        TerminalExpansionUpdate::Replaced
    );
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    let installed_generation = render.compositor.current_scene_generation;

    let collision = TerminalExpansion::new(
        Vec::new(),
        FrameFaceMap::from_iter([(
            editor_face_id,
            neomacs_display_protocol::face::Face::new(editor_face_id),
        )]),
    );
    assert_eq!(
        render.replace_terminal_expansion(collision),
        TerminalExpansionUpdate::FaceIdCollision(editor_face_id)
    );
    assert!(!render.compositor.dirty);
    assert_eq!(
        render.compositor.current_scene_generation,
        installed_generation
    );
    let composed = render.current_frame_clone().expect("composed frame");
    assert!(composed.faces.contains_key(&editor_face_id));
    assert!(composed.faces.contains_key(&retained_face_id));
}

fn make_frame(frame_id: u64, parent_id: u64) -> FrameGlyphBuffer {
    let mut buf = FrameGlyphBuffer::with_size(800.0, 600.0);
    buf.set_frame_identity(
        neomacs_display_protocol::types::DisplayFrameId::new(frame_id),
        neomacs_display_protocol::types::DisplayFrameId::new(parent_id),
        0.0,
        0.0,
        0,
        false,
        0.0,
        Color::BLACK,
        false,
        1.0,
    );
    buf
}

#[cfg(feature = "video")]
fn make_video_frame(frame_id: u64, parent_id: u64, video_id: u32) -> FrameGlyphBuffer {
    let mut frame = make_frame(frame_id, parent_id);
    frame.add_video(
        neomacs_display_protocol::types::VideoId::new(video_id),
        0.0,
        0.0,
        16.0,
        16.0,
    );
    frame
}

#[cfg(feature = "video")]
#[test]
fn accepted_root_and_child_presentations_own_the_video_visibility_index() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let first = neomacs_display_protocol::types::VideoId::new(7);
    let child_video = neomacs_display_protocol::types::VideoId::new(8);

    render.set_current_frame(
        Some(make_video_frame(0x42, 0, first.get())),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(render.presents_video(first));
    assert!(!render.presents_video(child_video));

    render.update_child_frame(make_video_frame(0x99, 0x42, child_video.get()));
    assert!(render.presents_video(first));
    assert!(render.presents_video(child_video));

    render.remove_child_frame(0x99);
    assert!(render.presents_video(first));
    assert!(!render.presents_video(child_video));

    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(!render.presents_video(first));
}

#[test]
fn root_present_mapping_refreshes_on_surface_and_presentation_edges() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let initial_surface =
        SurfaceState::from_device_size(1162, 1194, DeviceScale::new(1.75).unwrap()).unwrap();
    render.set_surface_state(initial_surface);
    assert!(render.present_mapping().is_none());

    let mut stale = FrameGlyphBuffer::with_size(664.0, 682.0);
    stale.presentation_id = PresentationId::new(5);
    render.set_current_frame(Some(stale), None, Default::default(), Default::default());
    let initial = render.present_mapping().unwrap();
    assert_eq!(initial.presentation(), PresentationId::new(5));
    assert_eq!(initial.surface_logical_size().width(), 664.0);

    let maximized =
        SurfaceState::from_device_size(3456, 2125, DeviceScale::new(1.75).unwrap()).unwrap();
    render.set_surface_state(maximized);
    let stale_on_maximized = render.present_mapping().unwrap();
    assert_eq!(stale_on_maximized.presentation(), PresentationId::new(5));
    assert!((stale_on_maximized.surface_logical_size().width() - 1974.8572).abs() < 0.001);
    assert_eq!(
        stale_on_maximized.visible_content_rect().unwrap().width(),
        664.0
    );

    let mut fresh = FrameGlyphBuffer::with_size(1974.8572, 1214.2858);
    fresh.presentation_id = PresentationId::new(6);
    render.set_current_frame(Some(fresh), None, Default::default(), Default::default());
    let fresh_on_maximized = render.present_mapping().unwrap();
    assert_eq!(fresh_on_maximized.presentation(), PresentationId::new(6));
    assert!((fresh_on_maximized.visible_content_rect().unwrap().width() - 1974.8572).abs() < 0.001);
}

#[test]
fn suspended_surface_cannot_retain_a_drawable_present_mapping() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    frame.presentation_id = PresentationId::new(7);
    render.set_current_frame(Some(frame), None, Default::default(), Default::default());
    render.set_surface_state(
        SurfaceState::from_device_size(800, 600, DeviceScale::new(1.0).unwrap()).unwrap(),
    );
    assert!(render.present_mapping().is_some());

    render.set_surface_state(
        SurfaceState::from_device_size(0, 600, DeviceScale::new(1.0).unwrap()).unwrap(),
    );
    assert!(render.present_mapping().is_none());
}

#[test]
fn zero_size_observation_stays_suspended_after_scale_refresh() {
    let mut window = GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            42,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    };
    window.render.set_current_frame(
        Some(FrameGlyphBuffer::with_size(800.0, 600.0)),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(matches!(
        window.observe_surface_size(800, 600),
        SurfaceState::Drawable(_)
    ));
    assert_eq!(window.observe_surface_size(0, 600), SurfaceState::Suspended);
    assert_eq!(window.lifecycle.native_size(), (0, 600));
    window.set_scale_factor(2.0);
    assert!(window.render.present_mapping().is_none());
    assert!(matches!(
        window.observe_surface_size(800, 600),
        SurfaceState::Drawable(_)
    ));
    assert!(window.render.present_mapping().is_some());
}

fn set_parent_offset(frame: &mut FrameGlyphBuffer, x: f32, y: f32) {
    let placement = frame.frame_placement;
    frame.frame_placement = neomacs_display_protocol::PresentedFramePlacement::new(
        placement.frame(),
        placement.presentation(),
        placement.parent(),
        neomacs_display_protocol::ParentFrameRect::new(x, y, frame.width, frame.height).unwrap(),
        placement.z_order(),
    );
}

fn install_pointer_region(
    frame: &mut FrameGlyphBuffer,
    interaction: Option<neomacs_display_protocol::InteractionId>,
    visual: bool,
) {
    use neomacs_display_protocol::{
        FaceId, FrameRect, PointerAppearanceId, PointerDrawMode, PresentedPaintSpan,
        PresentedPointerAppearance, PresentedPointerRegion, PresentedPrimitiveKind,
        PresentedRegionId, PresentedRegionKind,
    };

    let appearance = visual.then(|| {
        let face = FaceId::new(7);
        frame.set_face(
            face,
            Color::WHITE,
            None,
            400,
            false,
            0,
            None,
            0,
            None,
            0,
            None,
        );
        frame.add_char('x', 0.0, 0.0, 10.0, 10.0, 8.0, false);
        PresentedPointerAppearance::new(
            vec![PresentedPaintSpan::new(
                PresentedPrimitiveKind::Glyph,
                0,
                1,
                FrameRect::new(0.0, 0.0, 20.0, 20.0).unwrap(),
            )],
            PointerDrawMode::Face(face),
            PointerDrawMode::Face(face),
        )
    });
    frame
        .install_presented_pointer(
            vec![PresentedPointerRegion::new_owned(
                PresentedRegionId::new(None, PresentedRegionKind::TabBar),
                FrameRect::new(0.0, 0.0, 20.0, 20.0).unwrap(),
                interaction,
                appearance
                    .as_ref()
                    .map(|_| PointerAppearanceId::try_from(0usize).unwrap()),
            )],
            appearance.into_iter().collect(),
        )
        .unwrap();
    frame
        .install_presented_hit_index(
            neomacs_display_protocol::PresentedHitIndex::from_parts(
                frame.presentation_id,
                vec![neomacs_display_protocol::PresentedHitRegion::new(
                    None,
                    neomacs_display_protocol::PresentedRegionKind::TabBar,
                    neomacs_display_protocol::FrameRect::new(0.0, 0.0, 20.0, 20.0).unwrap(),
                    0,
                )],
                vec![],
            )
            .unwrap(),
        )
        .unwrap();
}

fn make_test_device() -> Option<wgpu::Device> {
    crate::render_thread::tests::make_bounded_test_device("frame windows test device")
}

#[test]
fn secondary_frame_cursor_target_uses_top_level_frame_identity() {
    let mut frame = make_frame(0x42, 0);
    frame.set_phys_cursor(crate::core::frame_glyphs::PhysCursor {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(7),
        charpos: 0,
        row: 0,
        col: 0,
        slot_id: crate::core::frame_glyphs::DisplaySlotId {
            window_id: neomacs_display_protocol::types::DisplayWindowId::new(7),
            row: 0,
            col: 0,
        },
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        ascent: 12.0,
        style: CursorStyle::Bar(2.0),
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        anchor: None,
    });

    let target = GuiFrameWindowManager::cursor_target_for_frame(0x42, &frame).expect("cursor");

    assert_eq!(target.frame_id, 0x42);
    assert_eq!(target.window_id, 7);
    assert_eq!(target.x, 10.0);
}

#[test]
fn secondary_frame_cursor_state_clears_when_no_target_remains() {
    let mut state = crate::render_thread::cursor::CursorState::new(
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    state.set_target(
        crate::render_thread::cursor::CursorTarget {
            window_id: 7,
            x: 10.0,
            y: 20.0,
            width: 8.0,
            height: 16.0,
            style: CursorStyle::Bar(2.0),
            frame_id: 0x42,
        },
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    state.clear_target();

    assert!(state.target_cloned().is_none());
    assert!(!state.is_animating());
}

#[test]
fn frame_render_state_syncs_visual_cursor_config_from_defaults() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.compositor.visual_cursors.insert(7, {
        let mut cursor = crate::render_thread::cursor::CursorState::new(
            neomacs_display_protocol::frame_time::observe_platform_now(),
        );
        cursor.set_target(
            CursorTarget {
                window_id: 7,
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
                style: CursorStyle::Bar(1.0),
                frame_id: 0x42,
            },
            neomacs_display_protocol::frame_time::observe_platform_now(),
        );
        cursor
    });
    let mut defaults = crate::render_thread::cursor::CursorState::new(
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    defaults.anim_enabled = false;
    defaults.trail_size = 17.0;
    defaults.size_transition_enabled = false;

    render.sync_cursor_config(&defaults, true);

    let visual = render
        .compositor
        .visual_cursors
        .get(&7)
        .expect("visual cursor");
    assert!(!render.cursor.anim_enabled);
    assert!(!visual.anim_enabled);
    assert_eq!(visual.trail_size, 17.0);
    assert!(!visual.size_transition_enabled);
    assert!(render.compositor.dirty);
}

#[test]
fn dirty_render_state_without_current_frame_is_not_presentable() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    render.mark_dirty();

    assert!(render.compositor.dirty);
    assert!(
        !render.has_presentable_dirty_content(),
        "redraw scheduling must wait until a glyph frame exists"
    );
}

#[test]
fn dirty_render_state_with_current_frame_is_presentable() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    assert!(render.has_presentable_dirty_content());
}

/// A native size report for an extent the retained presentation already has
/// is not a change: GNU skips an unchanged native size (gtkutil.c:1146-1150)
/// and the evaluator publishes a frame only when the root bounds move, so
/// withholding here would have no presentation able to release it.
#[test]
fn unchanged_native_resize_does_not_withhold_the_retained_presentation() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let frame = make_frame(0x42, 0); // 800x600
    render.set_current_frame(Some(frame), None, Default::default(), Default::default());
    render.mark_dirty();
    assert!(render.has_presentable_dirty_content());

    render.note_native_resize(800, 600);

    assert!(!render.native_resize_withheld());
    assert!(
        render.has_presentable_dirty_content(),
        "an unchanged native size must not withhold the retained presentation"
    );

    // A later report of the retained extent also cancels an outstanding wait
    // for a different one.
    render.note_native_resize(900, 650);
    assert!(render.native_resize_withheld());
    render.note_native_resize(800, 600);
    assert!(!render.native_resize_withheld());
}

/// A native resize runs before the evaluator can return a presentation laid
/// out for it. GNU queues the native size in the GTK resize handler
/// (gtkutil.c:1159, delay=true), and `change_frame_size_1` applies it at the
/// next redisplay before drawing (dispnew.c:6694-6742), so Emacs never draws
/// the pre-resize layout on the resized surface.
#[test]
fn native_resize_withholds_until_a_presentation_of_the_requested_extent() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();
    render.compositor.cursor_dirty = crate::render_thread::frame_compositor::CursorDirty::Immediate;
    assert!(render.has_presentable_dirty_content());
    assert!(render.has_presentable_cursor_change());

    render.note_native_resize(900, 650);

    assert!(render.native_resize_withheld());
    assert!(
        !render.has_presentable_dirty_content(),
        "the retained scene is still laid out for the old extent; it must \
         not reach the resized surface"
    );
    assert!(
        !render.has_presentable_cursor_change(),
        "a cursor-only composite also paints the retained (old-extent) scene"
    );

    // A frame already in flight when the resize was sent still carries the
    // old extent, however recently it is installed.
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(render.native_resize_withheld());
    assert!(!render.has_presentable_dirty_content());

    // Nor does any other mismatched extent answer the report (the busy
    // evaluator can deliver a layout for an intermediate size).
    let mut intermediate = make_frame(0x42, 0);
    intermediate.width = 850.0;
    intermediate.height = 620.0;
    render.set_current_frame(
        Some(intermediate),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(render.native_resize_withheld());
    assert!(!render.has_presentable_dirty_content());

    let mut relaid = make_frame(0x42, 0);
    relaid.width = 900.0;
    relaid.height = 650.0;
    render.set_current_frame(Some(relaid), None, Default::default(), Default::default());

    assert!(!render.native_resize_withheld());
    assert!(render.has_presentable_dirty_content());
    assert!(render.has_presentable_cursor_change());
}

/// A size the evaluator cannot reproduce (a minimum-size clamp, or a
/// rounding policy) must not leave the window blank forever; the wait is
/// bounded and the retained presentation is drawn after it.
#[test]
fn native_resize_withholding_is_bounded() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();
    render.note_native_resize(1200, 900);

    assert!(render.native_resize_withheld());
    assert!(!render.has_presentable_dirty_content());
    let later = neomacs_display_protocol::frame_time::observe_platform_now()
        .plus(NATIVE_RESIZE_WITHHOLD_LIMIT + Duration::from_secs(1));
    assert!(
        !render.native_resize_withheld_at(later),
        "a native extent the evaluator never reproduces must not freeze the window"
    );
}

/// The frame-window timer is armed only while the modal loop is waiting for
/// the awaited size. At the deadline the paint stops it. `WM_EXITSIZEMOVE`
/// stops it even if a withhold is still recorded.
#[test]
fn native_size_move_timer_stops_at_the_withhold_deadline() {
    use super::super::native_size_move::NativeSizeMove;

    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.native_size_move.force(NativeSizeMove::InLoop);
    let first = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(900, 650, first);
    assert!(render.native_resize_withheld_at(first));
    assert!(
        render.native_size_move.timer_is_armed(),
        "a withheld resize inside the loop arms the timer"
    );

    let expired = first.plus(NATIVE_RESIZE_WITHHOLD_LIMIT);
    assert!(
        !render.native_resize_withheld_at(expired),
        "the withhold ends at its deadline"
    );
    render
        .native_size_move
        .sync_withheld_timer(render.native_resize_withheld_at(expired));
    assert!(
        !render.native_size_move.timer_is_armed(),
        "the deadline stops the timer"
    );

    render.native_size_move.force(NativeSizeMove::Outside);
    render.native_size_move.sync_withheld_timer(true);
    assert!(
        !render.native_size_move.timer_is_armed(),
        "WM_EXITSIZEMOVE stops the timer"
    );
}

/// The wait is anchored to the first unanswered report. Later reports of a
/// changed extent update the target but must not push the deadline forward:
/// a continuous drag, or a stream of state-only reports while the evaluator
/// lags, would otherwise withhold indefinitely.
#[test]
fn repeated_native_resize_reports_do_not_extend_the_withhold_deadline() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    let first = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(900, 650, first);
    let deadline = render
        .native_resize_awaiting
        .expect("outstanding native-resize wait")
        .deadline;

    render.note_native_resize_at(950, 700, first.plus(Duration::from_millis(600)));

    let awaiting = render
        .native_resize_awaiting
        .expect("the wait is still outstanding");
    assert_eq!(
        awaiting.deadline, deadline,
        "a later report must keep the first deadline instead of sliding it"
    );
    assert_eq!(
        (awaiting.width, awaiting.height),
        (950, 700),
        "a later report still retargets the requested extent"
    );
    assert!(
        render.native_resize_withheld_at(
            first.plus(NATIVE_RESIZE_WITHHOLD_LIMIT - Duration::from_millis(1))
        ),
        "the retargeted wait is still withheld before the first deadline"
    );
    assert!(
        !render.native_resize_withheld_at(first.plus(NATIVE_RESIZE_WITHHOLD_LIMIT)),
        "two reports 0.6 s apart must not be withheld at the first report + 1 s"
    );
}

/// An expired wait is the clamped-extent failsafe, not a reusable wait: the
/// evaluator never reproduced the requested extent, so `set_current_frame`
/// never cleared it. Reusing that expired record would keep its past deadline
/// and leave every later resize unwithheld, reinstating the #178 staleness.
#[test]
fn an_expired_native_resize_wait_does_not_disable_later_resizes() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    let first = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(1200, 900, first);
    let expired = first.plus(NATIVE_RESIZE_WITHHOLD_LIMIT + Duration::from_millis(1));

    // The evaluator never produced 1200x900; after the bound the wait is inert.
    assert!(!render.native_resize_withheld_at(expired));
    assert_eq!(render.native_resize_withhold_deadline_at(expired), None);

    // A genuinely new extent must be withheld again, anchored at its own
    // report rather than at the expired record's past deadline.
    render.note_native_resize_at(1000, 700, expired);
    assert!(
        render.native_resize_withheld_at(expired),
        "a later resize must be withheld again after an expired wait"
    );
    assert!(render.native_resize_withheld_at(
        expired.plus(NATIVE_RESIZE_WITHHOLD_LIMIT - Duration::from_millis(1))
    ));
    assert_eq!(
        render
            .native_resize_awaiting
            .expect("the later report starts a fresh wait")
            .deadline,
        expired.plus(NATIVE_RESIZE_WITHHOLD_LIMIT),
        "the later report gets its own deadline, not the expired one"
    );
    assert!(!render.native_resize_withheld_at(expired.plus(NATIVE_RESIZE_WITHHOLD_LIMIT)));
}

/// The failsafe deadline is visible exactly while the wait is live and
/// vanishes as soon as a presentation of the requested extent is installed.
#[test]
fn native_resize_withhold_deadline_tracks_the_wait_and_a_match() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(900, 650, now);
    let probe = now.plus(Duration::from_millis(1));
    let deadline = render
        .native_resize_withhold_deadline_at(probe)
        .expect("the wait is live");
    assert_eq!(
        deadline,
        render
            .native_resize_awaiting
            .expect("outstanding wait")
            .deadline
    );

    let mut relaid = make_frame(0x42, 0);
    relaid.width = 900.0;
    relaid.height = 650.0;
    render.set_current_frame(Some(relaid), None, Default::default(), Default::default());

    assert_eq!(render.native_resize_withhold_deadline_at(probe), None);
    assert!(!render.native_resize_withheld_at(probe));
}

/// The coordinator decides from one pass instant: while the wait is live the
/// ordinary Redisplay reason is retracted and the failsafe deadline must be
/// re-armed with the *same* `now`; at the deadline both flip together. Two
/// independent clock reads straddling the deadline would remove the scheduled
/// wake and leave the window stalled.
#[test]
fn withheld_demand_and_failsafe_deadline_agree_at_the_pass_instant() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    let pass = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(900, 650, pass);

    let before = pass.plus(NATIVE_RESIZE_WITHHOLD_LIMIT - Duration::from_millis(1));
    assert!(
        !render.has_presentable_dirty_content_at(before),
        "before the deadline the retained extent is withheld and Redisplay retracted"
    );
    let deadline = render
        .native_resize_withhold_deadline_at(before)
        .expect("the same pass instant must re-arm the failsafe");

    let at = pass.plus(NATIVE_RESIZE_WITHHOLD_LIMIT);
    assert!(
        render.has_presentable_dirty_content_at(at),
        "at the deadline the ordinary Redisplay demand fires"
    );
    assert_eq!(
        render.native_resize_withhold_deadline_at(at),
        None,
        "and the failsafe submits nothing for the same instant"
    );
    assert_eq!(deadline, pass.plus(NATIVE_RESIZE_WITHHOLD_LIMIT));
}

/// Issue #1317 regression: during a continuous drag, when the evaluator
/// delivers freshly relaid intermediate extents while the compositor keeps
/// advancing the target size, the render thread must release after the short
/// `INTERACTIVE_RESIZE_SETTLE_GRACE` (~32 ms) instead of stalling for the full
/// 1-second failsafe (`NATIVE_RESIZE_WITHHOLD_LIMIT`).
#[test]
fn continuous_drag_releases_fresh_relaid_intermediate_frames_after_short_grace() {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)), // baseline 800x600
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    let t0 = neomacs_display_protocol::frame_time::observe_platform_now();
    render.note_native_resize_at(820, 600, t0);
    render.note_native_resize_at(840, 600, t0.plus(Duration::from_millis(8)));

    // Stale pre-resize extent (800x600) stays withheld for the full 1s limit.
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(render.native_resize_withheld_at(t0.plus(INTERACTIVE_RESIZE_SETTLE_GRACE)));

    // Freshly relaid intermediate extent (820x600 != baseline 800x600) is still
    // withheld during the 32ms settle window, then becomes presentable at 32ms
    // (NOT 1000ms).
    let mut relaid_820 = make_frame(0x42, 0);
    relaid_820.width = 820.0;
    relaid_820.height = 600.0;
    render.set_current_frame(
        Some(relaid_820),
        None,
        Default::default(),
        Default::default(),
    );
    let just_before_grace = t0.plus(INTERACTIVE_RESIZE_SETTLE_GRACE - Duration::from_millis(1));
    let at_grace = t0.plus(INTERACTIVE_RESIZE_SETTLE_GRACE);
    assert!(render.native_resize_withheld_at(just_before_grace));
    assert_eq!(
        render.native_resize_withhold_deadline_at(just_before_grace),
        Some(at_grace)
    );
    assert!(
        !render.native_resize_withheld_at(at_grace),
        "fresh relaid drag frame must present after INTERACTIVE_RESIZE_SETTLE_GRACE, not 1s"
    );
    assert!(render.has_presentable_dirty_content_at(at_grace));

    // Another compositor resize after grace elapsed (within the outer 1s bound)
    // must not re-arm a 1s freeze before this fresh frame renders.
    render.note_native_resize_at(860, 600, at_grace.plus(Duration::from_millis(4)));
    assert!(
        !render.native_resize_withheld_at(at_grace.plus(Duration::from_millis(4))),
        "retargeting after interactive grace elapsed must not re-arm a 1s freeze"
    );

    // Once the intermediate drag frame actually paints, the wait clears so a
    // clamped/rounded window never freezes subsequent edits, and a later resize
    // starts a fresh wait anchored to the newly presented 820x600 baseline.
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(render.native_resize_awaiting.is_none());
    let t1 = at_grace.plus(Duration::from_millis(10));
    render.note_native_resize_at(880, 600, t1);
    assert!(render.native_resize_withheld_at(t1));
    let mut relaid_860 = make_frame(0x42, 0);
    relaid_860.width = 860.0;
    relaid_860.height = 600.0;
    render.set_current_frame(
        Some(relaid_860),
        None,
        Default::default(),
        Default::default(),
    );
    assert!(
        !render.native_resize_withheld_at(t1.plus(INTERACTIVE_RESIZE_SETTLE_GRACE)),
        "second intermediate drag frame also releases after INTERACTIVE_RESIZE_SETTLE_GRACE"
    );

    // If a ChasingIntermediate wait outlives its outer 1s deadline without
    // presenting (e.g. window was hidden/occluded), a later resize must start a
    // fresh wait instead of staying permanently unwithheld (#178).
    let after_outer = t1.plus(NATIVE_RESIZE_WITHHOLD_LIMIT + Duration::from_millis(5));
    render.note_native_resize_at(920, 600, after_outer);
    assert!(
        render.native_resize_withheld_at(after_outer),
        "expired ChasingIntermediate must re-arm a fresh wait on a later resize"
    );
}

#[test]
fn beginning_presentable_render_consumes_dirty_content() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.mark_dirty();

    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);

    assert!(!render.compositor.dirty);
    assert!(!render.has_presentable_dirty_content());

    render.mark_dirty();

    assert!(render.has_presentable_dirty_content());
}

#[test]
fn frame_render_state_applies_visual_cursor_animation_rects() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut frame = make_frame(0x42, 0);
    frame.window_cursors.push(WindowCursor {
        window_id: neomacs_display_protocol::types::DisplayWindowId::new(-7),
        slot_id: DisplaySlotId::ZERO,
        x: 1.0,
        y: 2.0,
        width: 3.0,
        height: 4.0,
        style: CursorStyle::Hollow,
        color: Color::WHITE,
        cursor_fg: Color::BLACK,
        ascent: 0.0,
        active: false,
        clip_window_id: None,
        placement: None,
    });
    render.compositor.current_frame = Some(frame);
    let mut visual = crate::render_thread::cursor::CursorState::new(
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    visual.set_target(
        CursorTarget {
            window_id: -7,
            x: 11.0,
            y: 12.0,
            width: 13.0,
            height: 14.0,
            style: CursorStyle::Hollow,
            frame_id: 0x42,
        },
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.compositor.visual_cursors.insert(-7, visual);

    render.apply_visual_cursor_animations();

    let cursor = &render
        .compositor
        .current_frame
        .as_ref()
        .unwrap()
        .window_cursors[0];
    assert_eq!(cursor.x, 11.0);
    assert_eq!(cursor.y, 12.0);
    assert_eq!(cursor.width, 13.0);
    assert_eq!(cursor.height, 14.0);
}

#[test]
fn frame_render_state_drains_transition_hints_once_for_render_clone() {
    let mut frame = make_frame(0x42, 0);
    let region = PresentedWindowRegions {
        text_body: neomacs_display_protocol::types::Rect::new(0.0, 0.0, 80.0, 80.0),
        ..PresentedWindowRegions::default()
    }
    .buffer_viewport()
    .unwrap();
    frame.add_transition_hint(ContentTransitionHint::BufferReplaced {
        target: BufferTransitionTarget::Window {
            window_id: neomacs_display_protocol::types::DisplayWindowId::new(7),
            region,
        },
        intent: neomacs_display_protocol::ContentTransitionIntent::Replace,
    });

    let first = GuiFrameRenderState::take_frame_for_render(&mut frame);
    assert_eq!(first.transition_hints.len(), 1);

    let second = GuiFrameRenderState::take_frame_for_render(&mut frame);
    assert!(second.transition_hints.is_empty());
    assert!(frame.transition_hints.is_empty());
}

#[test]
fn frame_render_state_remove_child_frame_marks_dirty_when_removed() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    let mut child = make_frame(0x99, 0x42);
    set_parent_offset(&mut child, 10.0, 20.0);
    render.compositor.child_frames.update_frame(child);

    assert!(render.remove_child_frame(0x99));

    assert!(render.compositor.child_frames.frames.is_empty());
    assert!(render.compositor.dirty);
}

#[test]
fn displayed_presentations_include_root_and_children_for_atomic_retirement() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut root = make_frame(0x42, 0);
    root.presentation_id = neomacs_display_protocol::frame_chrome::PresentationId::new(7);
    render.set_current_frame(Some(root), None, Default::default(), Default::default());
    let mut child = make_frame(0x99, 0x42);
    child.presentation_id = neomacs_display_protocol::frame_chrome::PresentationId::new(8);
    render.compositor.child_frames.update_frame(child);

    assert_eq!(
        render.displayed_presentations(),
        std::collections::HashSet::from([7, 8])
    );
    assert_eq!(render.child_presentation(0x99), Some(8));
}

#[test]
fn presented_pointer_hit_selects_the_displayed_root_or_child_map_in_local_coordinates() {
    use neomacs_display_protocol::{
        InteractionId, PointerAppearanceId, frame_chrome::PresentationId,
    };

    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut root = make_frame(0x42, 0);
    root.presentation_id = PresentationId::new(21);
    install_pointer_region(&mut root, None, true);
    render.set_current_frame(Some(root), None, Default::default(), Default::default());

    let mut child = make_frame(0x99, 0x42);
    child.presentation_id = PresentationId::new(22);
    set_parent_offset(&mut child, 100.0, 80.0);
    install_pointer_region(&mut child, Some(InteractionId::new(5)), false);
    assert!(render.update_child_frame(child));

    let root_hit = render
        .presented_pointer_hit(0x42, 5.0, 5.0)
        .unwrap()
        .expect("root visual-only hit");
    assert_eq!(root_hit.presentation(), PresentationId::new(21));
    assert_eq!(root_hit.interaction(), None);
    assert_eq!(
        root_hit.appearance_key().map(|key| key.appearance()),
        Some(PointerAppearanceId::try_from(0usize).unwrap())
    );

    let child_hit = render
        .presented_pointer_hit(0x99, 5.0, 5.0)
        .unwrap()
        .expect("child click-only local hit");
    assert_eq!(child_hit.presentation(), PresentationId::new(22));
    assert_eq!(child_hit.interaction(), Some(InteractionId::new(5)));
    assert_eq!(child_hit.appearance_key(), None);
    assert!(
        render
            .presented_pointer_hit(0x99, 105.0, 85.0)
            .unwrap()
            .is_none()
    );
}

#[test]
fn replacing_a_frame_clears_pointer_appearance_from_the_retired_presentation() {
    use crate::render_thread::state::{
        PresentedAppearanceKey, PresentedInteractionKey, PresentedPressCapture,
    };
    use neomacs_display_protocol::{
        InteractionId, PointerAppearanceId, frame_chrome::PresentationId,
    };

    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut old = make_frame(0x42, 0);
    old.presentation_id = PresentationId::new(7);
    render.set_current_frame(Some(old), None, Default::default(), Default::default());
    render
        .pointer_appearance
        .hover(Some(PresentedAppearanceKey::new(
            PresentationId::new(7),
            PointerAppearanceId::try_from(2usize).unwrap(),
        )));
    render.pointer_appearance.press();
    let captured = PresentedInteractionKey::new(PresentationId::new(7), InteractionId::new(42));
    render.capture_presented(Some(captured));

    let mut replacement = make_frame(0x42, 0);
    replacement.presentation_id = PresentationId::new(8);
    render.set_current_frame(
        Some(replacement),
        None,
        Default::default(),
        Default::default(),
    );

    assert_eq!(render.pointer_appearance.active(), None);
    assert_eq!(render.pointer_appearance.pressed(), None);
    assert_eq!(
        render.presented_capture(),
        Some(PresentedPressCapture::new(Some(captured))),
        "frame replacement retires visual state but keeps input capture until release"
    );
}

#[test]
fn replacing_or_removing_a_child_clears_only_its_pointer_appearance() {
    use crate::render_thread::state::PresentedAppearanceKey;
    use neomacs_display_protocol::{PointerAppearanceId, frame_chrome::PresentationId};

    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let mut root = make_frame(0x42, 0);
    root.presentation_id = PresentationId::new(7);
    render.set_current_frame(Some(root), None, Default::default(), Default::default());
    let mut child = make_frame(0x99, 0x42);
    child.presentation_id = PresentationId::new(17);
    assert!(render.update_child_frame(child));
    render
        .pointer_appearance
        .hover(Some(PresentedAppearanceKey::new(
            PresentationId::new(17),
            PointerAppearanceId::try_from(1usize).unwrap(),
        )));

    let mut root_replacement = make_frame(0x42, 0);
    root_replacement.presentation_id = PresentationId::new(8);
    render.set_current_frame(
        Some(root_replacement),
        None,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        render.pointer_appearance.active().unwrap().presentation(),
        PresentationId::new(17),
        "retiring the root must not clear a child presentation's appearance"
    );

    let mut replacement = make_frame(0x99, 0x42);
    replacement.presentation_id = PresentationId::new(18);
    assert!(render.update_child_frame(replacement));
    assert_eq!(render.pointer_appearance.active(), None);

    render
        .pointer_appearance
        .hover(Some(PresentedAppearanceKey::new(
            PresentationId::new(18),
            PointerAppearanceId::try_from(1usize).unwrap(),
        )));
    assert!(render.remove_child_frame(0x99));
    assert_eq!(render.pointer_appearance.active(), None);
}

#[test]
fn runtime_semantic_hit_query_uses_target_frame_presentation_and_rejects_stale_ids() {
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentedHitError, PresentedHitIndex, PresentedHitRegion,
        PresentedRegionKind, PresentedTextPosition, frame_chrome::PresentationId,
    };

    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let presentation = PresentationId::new(7);
    let window = DisplayWindowId::new(9);
    let mut root = make_frame(0x42, 0);
    root.presentation_id = presentation;
    root.install_presented_hit_index(
        PresentedHitIndex::from_parts(
            presentation,
            vec![PresentedHitRegion::new(
                Some(window),
                PresentedRegionKind::TextBody,
                FrameRect::new(10.0, 20.0, 80.0, 40.0).unwrap(),
                0,
            )],
            vec![PresentedTextPosition::new(
                window,
                FrameRect::new(10.0, 20.0, 8.0, 16.0).unwrap(),
                55,
                0,
                0,
            )],
        )
        .unwrap(),
    )
    .unwrap();
    render.set_current_frame(Some(root), None, Default::default(), Default::default());

    let hit = render
        .presented_region_hit(0x42, presentation, 12.0, 22.0)
        .unwrap()
        .unwrap();
    assert_eq!(hit.region().kind(), PresentedRegionKind::TextBody);
    assert_eq!(hit.text_position().unwrap().buffer_position(), 55);
    assert_eq!(
        render.presented_region_hit(0x42, PresentationId::new(6), 12.0, 22.0),
        Err(PresentedHitError::StalePresentation {
            expected: presentation,
            requested: PresentationId::new(6),
        })
    );
}

#[test]
fn frame_render_state_remove_child_frame_ignores_late_stale_update() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    let mut child = make_frame(0x99, 0x42);
    set_parent_offset(&mut child, 10.0, 20.0);

    render.update_child_frame(child.clone());
    assert!(render.compositor.child_frames.frames.contains_key(&0x99));

    assert!(render.remove_child_frame(0x99));
    assert!(render.compositor.child_frames.frames.is_empty());

    render.update_child_frame(child);

    assert!(
        render.compositor.child_frames.frames.is_empty(),
        "a child frame buffer queued before explicit removal must not re-add the hidden overlay"
    );
}

#[test]
fn frame_render_state_show_child_frame_allows_fresh_update_after_removal() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    let mut child = make_frame(0x99, 0x42);
    set_parent_offset(&mut child, 10.0, 20.0);

    render.update_child_frame(child.clone());
    assert!(render.remove_child_frame(0x99));
    render.show_child_frame(0x99);
    render.update_child_frame(child);

    assert!(
        render.compositor.child_frames.frames.contains_key(&0x99),
        "a fresh child frame update after explicit visibility restore must be accepted"
    );
}

#[test]
fn frame_render_state_ignores_identical_child_frame_update() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    let mut child = make_frame(0x99, 0x42);
    set_parent_offset(&mut child, 10.0, 20.0);

    assert!(render.update_child_frame(child.clone()));
    render.set_dirty(false);

    assert!(
        !render.update_child_frame(child),
        "an identical child frame packet should not dirty the compositor"
    );
    assert!(!render.compositor.dirty);
}

#[test]
fn frame_render_state_remove_child_cursor_clears_preedit() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.cursor.set_target(
        CursorTarget {
            window_id: 7,
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
            style: CursorStyle::Bar(1.0),
            frame_id: 0x99,
        },
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_ime_preedit("preedit".to_string(), Some((7, 7)));

    assert!(render.remove_child_frame(0x99));

    assert!(render.cursor.target_cloned().is_none());
    assert!(render.input_method.preedit().is_none());
    assert!(render.compositor.dirty);
}

#[test]
fn frame_render_state_preedit_update_replaces_composition_and_preserves_cursor() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );

    render.set_ime_preedit("ni".to_string(), Some((2, 2)));
    render.set_ime_preedit("你".to_string(), Some((3, 3)));

    let preedit = render
        .input_method
        .preedit()
        .expect("a non-empty preedit update must be active");
    assert_eq!(preedit.text, "你");
    assert_eq!(preedit.cursor_range, Some((3, 3)));

    render.set_ime_preedit(String::new(), None);
    assert!(
        render.input_method.preedit().is_none(),
        "winit defines an empty preedit update as clearing the composition"
    );
}

// =======================================================================
// GuiFrameWindowManager::new() — initial state
// =======================================================================

#[test]
fn new_manager_is_empty() {
    let mgr = GuiFrameWindowManager::new();
    assert!(mgr.windows.is_empty());
    assert!(mgr.winit_to_emacs.is_empty());
    assert!(mgr.pending_creates.is_empty());
    assert!(mgr.pending_destroys.is_empty());
}

#[test]
fn new_manager_count_is_zero() {
    let mgr = GuiFrameWindowManager::new();
    assert_eq!(mgr.count(), 0);
}

#[test]
fn clear_primary_mapping_removes_adopted_primary_identity() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.adopt_primary_frame_id(0x1000);
    mgr.clear_primary_mapping();

    assert_eq!(mgr.primary_frame_id(), None);
    assert_eq!(mgr.primary_event_frame_id(), 0);
    assert_eq!(mgr.primary_winit_id, None);
    assert!(mgr.winit_to_emacs.is_empty());
}

// =======================================================================
// request_create() — pending create queue
// =======================================================================

/// GNU's `x-focus-frame` needs a native window. A request that arrives while
/// creation is still queued must be kept and applied by `process_creates`,
/// not dropped on the assumption that creation itself activates the window.
#[test]
fn focus_before_native_creation_is_kept_for_the_new_window() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        7,
        320,
        240,
        "focus".into(),
        default_geometry_hints(),
        false,
        WindowVisibility::Visible,
    );
    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(7),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert!(mgr.pending_creates.iter().any(|pending| {
        pending.emacs_frame_id == 7
            && pending.pending_focus == Some(DeferredWindowFocus::ActivateNative)
    }));
    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(8),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Unknown,
        "unknown frame ids are not focusable"
    );
}

#[test]
fn latest_focus_request_is_the_only_deferred_target() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.pending_primary_focus = Some(DeferredWindowFocus::ActivateNative);
    for (id, title) in [(7, "first"), (9, "second")] {
        mgr.request_create(
            id,
            320,
            240,
            title.into(),
            default_geometry_hints(),
            false,
            WindowVisibility::Visible,
        );
    }
    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(7),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(mgr.pending_primary_focus, None);
    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(9),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    let deferred: Vec<u64> = mgr
        .pending_creates
        .iter()
        .filter(|pending| pending.pending_focus.is_some())
        .map(|pending| pending.emacs_frame_id)
        .collect();
    assert_eq!(deferred, vec![9], "the latest request must win");

    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(8),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Unknown
    );
    let unchanged: Vec<u64> = mgr
        .pending_creates
        .iter()
        .filter(|pending| pending.pending_focus.is_some())
        .map(|pending| pending.emacs_frame_id)
        .collect();
    assert_eq!(
        unchanged,
        vec![9],
        "an unknown frame must not disturb a deferred request"
    );
}

#[test]
fn key_window_only_clears_older_deferred_focus_and_preserves_activation_kind() {
    use crate::thread_comm::{FrameRef, WindowFocusActivation, WindowFocusTarget};

    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(test_window_state_with_focus(42, false));
    mgr.adopt_primary_frame_id(42);
    for (id, title) in [(7, "older"), (9, "replacement")] {
        mgr.request_create(
            id,
            320,
            240,
            title.into(),
            default_geometry_hints(),
            false,
            WindowVisibility::Visible,
        );
    }

    // Frame 7 requested normal native activation first.
    assert_eq!(
        mgr.focus(
            WindowFocusTarget::TopLevel {
                frame: FrameRef::Frame(7),
            },
            WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(
        mgr.pending_creates[0].pending_focus,
        Some(DeferredWindowFocus::ActivateNative)
    );

    // A later `KeyWindowOnly` for the primary replacement must clear frame 7's
    // stale deferred activation and preserve `KeyWindowOnly` for primary.
    assert_eq!(
        mgr.focus(
            WindowFocusTarget::TopLevel {
                frame: FrameRef::Frame(42),
            },
            WindowFocusActivation::KeyWindowOnly,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(
        mgr.pending_primary_focus,
        Some(DeferredWindowFocus::KeyWindowOnly)
    );
    assert_eq!(mgr.pending_creates[0].pending_focus, None);
    assert_eq!(mgr.pending_creates[1].pending_focus, None);

    // A later `KeyWindowOnly` for pending frame 9 supersedes primary and keeps
    // `KeyWindowOnly` on frame 9's pending creation.
    assert_eq!(
        mgr.focus(
            WindowFocusTarget::TopLevel {
                frame: FrameRef::Frame(9),
            },
            WindowFocusActivation::KeyWindowOnly,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(mgr.pending_primary_focus, None);
    assert_eq!(mgr.pending_creates[0].pending_focus, None);
    assert_eq!(
        mgr.pending_creates[1].pending_focus,
        Some(DeferredWindowFocus::KeyWindowOnly)
    );
}

#[test]
fn request_create_retires_queued_destroy_for_same_frame() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(test_window_state_with_focus(0x1000, false));
    mgr.adopt_primary_frame_id(0x1000);

    // Queue a destroy for the primary frame (e.g. deferred behind restack), then
    // queue a replacement creation in the same batch.
    mgr.request_destroy(0x1000);
    assert!(mgr.destroy_pending(0x1000));

    let retired = mgr.request_create_with_background(
        0x1000,
        640,
        480,
        "recreated".into(),
        default_geometry_hints(),
        true,
        WindowVisibility::Visible,
        false,
        None,
    );
    assert!(retired);
    assert!(!mgr.destroy_pending(0x1000));
    assert_eq!(mgr.pending_creates.len(), 1);
    assert_eq!(mgr.pending_creates[0].emacs_frame_id, 0x1000);
    assert!(mgr.pending_creates[0].override_redirect);
    assert!(!mgr.pending_creates[0].decorated);

    // Running `process_destroys` afterwards must not wipe the replacement.
    let destroyed = mgr.process_destroys();
    assert!(destroyed.is_empty());
    assert_eq!(mgr.pending_creates.len(), 1);
}

/// The primary window is installed under `FrameKey::Pending` before
/// `populate_primary_native`, not in `pending_creates`. A focus request for it
/// must be retained for realization instead of reporting success without a
/// native activation.
#[test]
fn focus_of_the_pending_primary_window_is_retained_until_realization() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            42,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    });
    mgr.adopt_primary_frame_id(42);

    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(42),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(
        mgr.pending_primary_focus,
        Some(DeferredWindowFocus::ActivateNative)
    );

    // A newer request for a queued secondary frame supersedes it.
    mgr.request_create(
        7,
        320,
        240,
        "later".into(),
        default_geometry_hints(),
        false,
        WindowVisibility::Visible,
    );
    assert_eq!(
        mgr.focus(
            crate::thread_comm::WindowFocusTarget::TopLevel {
                frame: crate::thread_comm::FrameRef::Frame(7),
            },
            crate::thread_comm::WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied { transition: None }
    );
    assert_eq!(mgr.pending_primary_focus, None);
}

#[test]
fn primary_visibility_survives_pending_identity_adoption_and_detachment() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            42,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    });
    mgr.adopt_primary_frame_id(42);

    // A visibility command can arrive before a native window exists. Its
    // intent belongs to the logical frame, independently of native ownership.
    assert_eq!(
        mgr.set_visibility(42, WindowVisibility::Invisible),
        SetVisibilityOutcome::Applied {
            target_fid: 42,
            sched_id: 42,
            effects: NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        }
    );
    // A `FrameRef::Primary` (`0`) visibility command resolves to the adopted
    // primary frame's `target_fid` and `sched_id` rather than leaking raw `0`.
    assert_eq!(
        mgr.set_visibility(0, WindowVisibility::Visible),
        SetVisibilityOutcome::Applied {
            target_fid: 42,
            sched_id: 42,
            effects: NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(true),
                restore_refresh: RestoreRefresh::SurfaceFullscreenAndPosition,
            },
        }
    );
    assert_eq!(
        mgr.set_visibility(42, WindowVisibility::Invisible),
        SetVisibilityOutcome::Applied {
            target_fid: 42,
            sched_id: 42,
            effects: NativeVisibilityEffects {
                iconify_transition: None,
                scheduler_visible: Some(false),
                restore_refresh: RestoreRefresh::None,
            },
        }
    );
    let mut detached = mgr.take_primary_window().expect("adopted primary state");
    assert_eq!(
        detached.visibility.as_window_visibility(),
        WindowVisibility::Invisible
    );
    assert!(detached.window().is_none());

    detached.set_visibility(WindowVisibility::Iconified);
    mgr.clear_primary_mapping();
    mgr.set_primary_pending(detached);
    mgr.adopt_primary_frame_id(42);

    let primary = mgr.get(42).expect("restored primary state");
    assert_eq!(
        primary.visibility.as_window_visibility(),
        WindowVisibility::Iconified
    );
    assert_eq!(primary.content_size(), (800, 600));
    assert!(primary.window().is_none());
}

#[test]
fn request_create_adds_to_pending() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        800,
        600,
        "Test Window".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    assert_eq!(mgr.pending_creates.len(), 1);
    assert_eq!(mgr.pending_creates[0].emacs_frame_id, 1);
    assert_eq!(mgr.pending_creates[0].width, 800);
    assert_eq!(mgr.pending_creates[0].height, 600);
    assert_eq!(mgr.pending_creates[0].title, "Test Window");
}

#[test]
fn request_create_multiple_preserves_order() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        800,
        600,
        "Window 1".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );
    mgr.request_create(
        2,
        1024,
        768,
        "Window 2".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );
    mgr.request_create(
        3,
        1920,
        1080,
        "Window 3".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    assert_eq!(mgr.pending_creates.len(), 3);
    assert_eq!(mgr.pending_creates[0].emacs_frame_id, 1);
    assert_eq!(mgr.pending_creates[1].emacs_frame_id, 2);
    assert_eq!(mgr.pending_creates[2].emacs_frame_id, 3);
}

#[test]
fn request_create_does_not_modify_windows_map() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        800,
        600,
        "Test".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    // The window should NOT be in the windows map yet —
    // only in the pending queue until process_creates runs
    assert!(mgr.windows.is_empty());
    assert_eq!(mgr.count(), 0);
}

#[test]
fn request_create_allows_duplicate_frame_ids() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        800,
        600,
        "First".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );
    mgr.request_create(
        1,
        1024,
        768,
        "Duplicate".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    // Both are queued (process_creates will skip duplicates)
    assert_eq!(mgr.pending_creates.len(), 2);
}

#[test]
fn request_create_zero_dimensions() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        0,
        0,
        "Zero".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    assert_eq!(mgr.pending_creates.len(), 1);
    assert_eq!(mgr.pending_creates[0].width, 0);
    assert_eq!(mgr.pending_creates[0].height, 0);
}

#[test]
fn request_create_empty_title() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        1,
        800,
        600,
        String::new(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    assert_eq!(mgr.pending_creates[0].title, "");
}

#[test]
fn request_create_large_frame_id() {
    let mut mgr = GuiFrameWindowManager::new();
    let large_id = u64::MAX;
    mgr.request_create(
        large_id,
        800,
        600,
        "Max ID".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );

    assert_eq!(mgr.pending_creates[0].emacs_frame_id, large_id);
}

// =======================================================================
// request_destroy() — pending destroy queue
// =======================================================================

#[test]
fn request_destroy_adds_to_pending() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(42);

    assert_eq!(mgr.pending_destroys.len(), 1);
    assert_eq!(mgr.pending_destroys[0], 42);
}

#[test]
fn request_destroy_multiple_preserves_order() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(1);
    mgr.request_destroy(2);
    mgr.request_destroy(3);

    assert_eq!(mgr.pending_destroys.len(), 3);
    assert_eq!(mgr.pending_destroys, vec![1, 2, 3]);
}

#[test]
fn request_destroy_does_not_modify_windows_map() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(99);

    // Nothing should change in the actual windows map
    assert!(mgr.windows.is_empty());
    assert_eq!(mgr.count(), 0);
}

#[test]
fn request_destroy_nonexistent_frame_id_is_accepted() {
    let mut mgr = GuiFrameWindowManager::new();
    // No windows exist, but we can still queue a destroy
    mgr.request_destroy(999);
    assert_eq!(mgr.pending_destroys.len(), 1);
}

#[test]
fn request_destroy_duplicate_frame_ids_are_queued() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(1);
    mgr.request_destroy(1);

    assert_eq!(mgr.pending_destroys.len(), 2);
    assert_eq!(mgr.pending_destroys[0], 1);
    assert_eq!(mgr.pending_destroys[1], 1);
}

// =======================================================================
// process_destroys() — drain pending destroy queue
// =======================================================================

#[test]
fn process_destroys_drains_pending_queue() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(1);
    mgr.request_destroy(2);

    mgr.process_destroys();

    assert!(mgr.pending_destroys.is_empty());
}

#[test]
fn process_destroys_on_empty_queue_is_noop() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());
    assert!(mgr.windows.is_empty());
}

#[test]
fn process_destroys_nonexistent_frame_ids_does_not_panic() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(999);
    mgr.request_destroy(1000);

    // Should not panic even though these frame IDs don't exist in windows
    mgr.process_destroys();

    assert!(mgr.pending_destroys.is_empty());
}

// =======================================================================
// get() / get_mut() — lookup by emacs frame_id (empty manager)
// =======================================================================

#[test]
fn get_returns_none_for_empty_manager() {
    let mgr = GuiFrameWindowManager::new();
    assert!(mgr.get(1).is_none());
    assert!(mgr.get(0).is_none());
    assert!(mgr.get(u64::MAX).is_none());
}

#[test]
fn get_mut_returns_none_for_empty_manager() {
    let mut mgr = GuiFrameWindowManager::new();
    assert!(mgr.get_mut(1).is_none());
}

// =======================================================================
// emacs_frame_for_winit() — reverse lookup (empty manager)
// =======================================================================

// Note: We cannot construct winit::window::WindowId in tests
// (it's opaque), so we can only test the empty-map case indirectly
// by verifying the map is empty.

#[test]
fn winit_to_emacs_map_is_empty_initially() {
    let mgr = GuiFrameWindowManager::new();
    assert!(mgr.winit_to_emacs.is_empty());
}

#[test]
fn a_position_for_a_pending_primary_window_is_kept_until_it_goes_active() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            42,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    });
    mgr.adopt_primary_frame_id(42);

    // `set-frame-position` in early-init reaches the primary frame before it
    // has a native window; both its id and the bootstrap id 0 route to it.
    assert!(mgr.set_outer_position(42, neomacs_display_protocol::WindowPlacement::at(200, 300)));
    assert!(matches!(
        mgr.get(42).expect("primary").lifecycle,
        FrameLifecycle::Pending {
            pending_position: Some(PendingWindowPlacement::Unapplied(position)),
            ..
        } if position == neomacs_display_protocol::WindowPlacement::at(200, 300)
    ));
    assert!(mgr.set_outer_position(0, neomacs_display_protocol::WindowPlacement::at(10, 20)));
    assert!(matches!(
        mgr.get(42).expect("primary").lifecycle,
        FrameLifecycle::Pending {
            pending_position: Some(PendingWindowPlacement::Unapplied(position)),
            ..
        } if position == neomacs_display_protocol::WindowPlacement::at(10, 20)
    ));
}

#[test]
fn a_position_for_a_window_still_being_created_is_kept_for_creation() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        7,
        800,
        600,
        "Win".to_string(),
        default_geometry_hints(),
        false,
        WindowVisibility::Visible,
    );
    assert_eq!(mgr.pending_creates[0].position, None);

    // `(set-frame-position (make-frame) 120 80)` arrives before the event
    // loop creates the native window.
    assert!(mgr.set_outer_position(7, neomacs_display_protocol::WindowPlacement::at(120, 80)));
    assert_eq!(
        mgr.pending_creates[0].position,
        Some(neomacs_display_protocol::WindowPlacement::at(120, 80))
    );
    assert!(
        !mgr.set_outer_position(8, neomacs_display_protocol::WindowPlacement::at(1, 2)),
        "an unknown frame reports the miss"
    );
}

#[test]
fn a_far_edge_position_waits_for_the_active_window() {
    let far = neomacs_display_protocol::WindowPlacement {
        left: neomacs_display_protocol::WindowEdgeOffset::Far(-10),
        top: neomacs_display_protocol::WindowEdgeOffset::Near(60),
    };
    let mut window = test_window_state_with_focus(7, false);
    window.set_outer_position(far);
    // The creation attributes hold only coordinates, so creating the window
    // does not consume the offset.
    assert_eq!(window.take_pending_position(), None);
    assert_eq!(window.pending_position(), Some(far));

    // Recording startup far-edge placement marks it AppliedAtStartup so
    // activation can preserve a user drag while GPU startup was in flight.
    window.mark_pending_position_applied_at_startup(
        EmacsPosition::new(900, 60),
        EmacsSize::new(317, 176),
        Some(EmacsPosition::new(900, 60)),
    );
    assert!(matches!(
        window.lifecycle,
        FrameLifecycle::Pending {
            pending_position: Some(PendingWindowPlacement::AppliedAtStartup(applied)),
            ..
        } if applied.placement == far
            && applied.requested_emacs_position == EmacsPosition::new(900, 60)
            && applied.placed_outer_size == EmacsSize::new(317, 176)
            && applied.placed_emacs_position == Some(EmacsPosition::new(900, 60))
    ));

    // A partial-axis (`Keep`) Lisp move while still Pending merges onto the
    // existing far-edge axis and marks the merged placement Unapplied.
    let partial = neomacs_display_protocol::WindowPlacement {
        left: neomacs_display_protocol::WindowEdgeOffset::Keep,
        top: neomacs_display_protocol::WindowEdgeOffset::Near(80),
    };
    window.set_outer_position(partial);
    assert!(matches!(
        window.lifecycle,
        FrameLifecycle::Pending {
            pending_position: Some(PendingWindowPlacement::Unapplied(placement)),
            ..
        } if placement == neomacs_display_protocol::WindowPlacement {
            left: neomacs_display_protocol::WindowEdgeOffset::Far(-10),
            top: neomacs_display_protocol::WindowEdgeOffset::Near(80),
        }
    ));

    // A full Lisp move while still Pending overrides both axes as Unapplied.
    let updated = neomacs_display_protocol::WindowPlacement::at(120, 80);
    window.set_outer_position(updated);
    assert!(matches!(
        window.lifecycle,
        FrameLifecycle::Pending {
            pending_position: Some(PendingWindowPlacement::Unapplied(placement)),
            ..
        } if placement == updated
    ));
}

#[test]
fn pending_outer_position_targets_retire_earlier_reports_without_dropping_newer_keep_targets() {
    let mut pending = PendingOuterPositionTargets::default();
    pending.push(EmacsPosition::new(100, 200));
    pending.push(EmacsPosition::new(300, 400));
    assert_eq!(pending.latest(), Some(EmacsPosition::new(300, 400)));

    // Reporting the earlier target A retires A while keeping B as the active
    // `Keep` target until B itself settles.
    pending.observe_reported(EmacsPosition::new(100, 200));
    assert_eq!(pending.latest(), Some(EmacsPosition::new(300, 400)));

    // Reporting B retires B.
    pending.observe_reported(EmacsPosition::new(300, 400));
    assert_eq!(pending.latest(), None);

    // An unrelated external/user move clears any stale in-flight target.
    pending.push(EmacsPosition::new(500, 600));
    pending.observe_reported(EmacsPosition::new(700, 800));
    assert_eq!(pending.latest(), None);
}

#[test]
fn set_title_updates_pending_create_before_realization() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_create(
        7,
        800,
        600,
        "Neomacs".to_string(),
        default_geometry_hints(),
        false,
        WindowVisibility::Visible,
    );
    assert_eq!(mgr.pending_creates[0].title, "Neomacs");

    // `(modify-frame-parameters frame '((title . ...)))` inside
    // `after-make-frame-functions` arrives before `process_creates`
    // materializes the native window.
    assert!(mgr.set_title(7, "NEOMACS-FOCUS-SECONDARY".to_string()));
    assert_eq!(mgr.pending_creates[0].title, "NEOMACS-FOCUS-SECONDARY");
    assert!(
        !mgr.set_title(8, "Unknown".to_string()),
        "an unknown frame reports the miss"
    );
}

#[test]
fn destroying_a_frame_drops_its_queued_creation() {
    let mut mgr = GuiFrameWindowManager::new();
    for frame in [7, 8] {
        mgr.request_create(
            frame,
            800,
            600,
            "Win".to_string(),
            default_geometry_hints(),
            false,
            WindowVisibility::Visible,
        );
    }

    mgr.request_destroy(7);

    let queued: Vec<u64> = mgr
        .pending_creates
        .iter()
        .map(|p| p.emacs_frame_id)
        .collect();
    assert_eq!(
        queued,
        vec![8],
        "only the deleted frame's creation is dropped"
    );
    assert!(mgr.destroy_pending(7));
}

fn hidden_window_state(frame: u64) -> GuiFrameWindowState {
    let mut state = test_window_state_with_focus(frame, false);
    state.visibility = NativeWindowVisibility::Invisible;
    let FrameLifecycle::Pending { absence, .. } = &mut state.lifecycle else {
        panic!("a test state has no window");
    };
    *absence = WindowAbsence::Hidden {
        shown: ShowOrder::default(),
        focus: None,
        fullscreen: None,
    };
    state
}

fn request_plain_create(mgr: &mut GuiFrameWindowManager, frame: u64, visibility: WindowVisibility) {
    mgr.request_create(
        frame,
        640,
        480,
        format!("frame {frame}"),
        default_geometry_hints(),
        false,
        visibility,
    );
}

/// EWM pairs its frames with the surfaces it sees in this order.
#[test]
fn windows_open_in_the_order_in_which_their_frames_were_shown() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.hidden_windows = HiddenWindowPolicy::Closed;
    mgr.windows
        .insert(FrameKey::Adopted(1), hidden_window_state(1));
    mgr.windows
        .insert(FrameKey::Adopted(2), hidden_window_state(2));
    request_plain_create(&mut mgr, 3, WindowVisibility::Invisible);
    request_plain_create(&mut mgr, 4, WindowVisibility::Visible);
    for shown in [2, 3, 1] {
        mgr.set_visibility(shown, WindowVisibility::Visible);
    }
    let open: Vec<u64> = mgr
        .take_windows_to_open()
        .iter()
        .map(|window| window.emacs_frame_id)
        .collect();
    assert_eq!(open, [4, 2, 3, 1]);
}

#[test]
fn a_frame_hidden_without_a_window_keeps_what_its_next_window_needs() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.hidden_windows = HiddenWindowPolicy::Closed;
    mgr.windows
        .insert(FrameKey::Adopted(7), hidden_window_state(7));
    assert!(mgr.take_windows_to_open().is_empty(), "it is hidden");

    assert!(mgr.set_title(7, "renamed".into()));
    mgr.get_mut(7)
        .expect("the state of the frame")
        .apply_geometry_hints(default_geometry_hints());
    mgr.set_visibility(7, WindowVisibility::Visible);
    mgr.focus_or_warn(
        crate::thread_comm::WindowFocusTarget::TopLevel {
            frame: crate::thread_comm::FrameRef::Frame(7),
        },
        crate::thread_comm::WindowFocusActivation::ActivateNative,
    );

    let open = mgr.take_windows_to_open();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].title, "renamed");
    assert_eq!(open[0].geometry_hints, Some(default_geometry_hints()));
    assert_eq!(
        open[0].pending_focus,
        Some(DeferredWindowFocus::ActivateNative)
    );

    mgr.set_visibility(7, WindowVisibility::Invisible);
    assert!(mgr.take_windows_to_open().is_empty(), "hidden once more");
}

/// A resize stores Emacs pixels, and a closed window left its own scale.
#[test]
fn a_hidden_frame_resized_at_scale_two_opens_at_the_size_lisp_asked_for() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.hidden_windows = HiddenWindowPolicy::Closed;
    let mut state = hidden_window_state(7);
    if let FrameLifecycle::Pending { scale_factor, .. } = &mut state.lifecycle {
        *scale_factor = 2.0;
    }
    mgr.windows.insert(FrameKey::Adopted(7), state);
    let outcome = mgr
        .get_mut(7)
        .expect("the state of the frame")
        .request_inner_size(800, 600, None);
    // Lisp hears of the new size at once, in its own pixels.
    assert!(matches!(
        outcome,
        crate::render_thread::surface_resize::ResizeRequestOutcome::AppliedWithoutWindow {
            emacs_frame_id: 7,
            emacs_size: (800, 600),
            resize_request_id: None,
            ..
        }
    ));
    mgr.set_visibility(7, WindowVisibility::Visible);
    let open = mgr.take_windows_to_open();
    assert_eq!((open[0].width, open[0].height), (800, 600));
}

#[test]
fn a_pointer_hidden_by_typing_stays_hidden_in_the_next_window() {
    for hidden in [false, true] {
        let mut mgr = GuiFrameWindowManager::new();
        mgr.hidden_windows = HiddenWindowPolicy::Closed;
        mgr.windows
            .insert(FrameKey::Adopted(7), hidden_window_state(7));
        mgr.get_mut(7)
            .expect("the state of the frame")
            .set_mouse_hidden_for_typing(hidden);
        mgr.set_visibility(7, WindowVisibility::Visible);
        assert_eq!(
            mgr.take_windows_to_open()[0].mouse_hidden_for_typing,
            hidden
        );
    }
}

#[test]
fn a_fullscreen_state_waits_for_the_window() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.hidden_windows = HiddenWindowPolicy::Closed;
    mgr.windows
        .insert(FrameKey::Adopted(7), hidden_window_state(7));
    request_plain_create(&mut mgr, 8, WindowVisibility::Visible);
    mgr.set_visibility(7, WindowVisibility::Visible);
    for (mode, kept) in [
        (WindowFullscreenMode::Maximized, true),
        (WindowFullscreenMode::Fullboth, true),
        (WindowFullscreenMode::None, false),
    ] {
        for frame in [7, 8] {
            mgr.set_fullscreen_mode(frame, mode, FullscreenStyle::Native);
        }
        let open = mgr.take_windows_to_open();
        assert_eq!(open.len(), 2);
        for window in &open {
            assert_eq!(
                window.fullscreen.map(|wanted| wanted.mode),
                kept.then_some(mode)
            );
        }
        mgr.pending_creates = open
            .into_iter()
            .filter(|window| window.emacs_frame_id == 8)
            .collect();
    }
}

/// EWM pairs surfaces by order, so a later window must not overtake one that
/// failed. It must not wait forever either.
#[test]
fn a_window_that_cannot_be_made_keeps_its_turn_for_some_tries() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.hidden_windows = HiddenWindowPolicy::Closed;
    mgr.windows
        .insert(FrameKey::Adopted(1), hidden_window_state(1));
    mgr.set_visibility(1, WindowVisibility::Visible);
    for frame in [2, 3] {
        request_plain_create(&mut mgr, frame, WindowVisibility::Visible);
    }
    let fail_first = |mgr: &mut GuiFrameWindowManager| {
        let mut open = mgr.take_windows_to_open().into_iter();
        let order: Vec<u64> = open
            .as_slice()
            .iter()
            .map(|window| window.emacs_frame_id)
            .collect();
        let first = open.next().expect("a window to open");
        mgr.keep_for_next_try(first, open);
        order
    };
    for _ in 0..WINDOW_OPEN_ATTEMPTS {
        assert_eq!(fail_first(&mut mgr), [1, 2, 3]);
    }
    // The first frame lost its turn, and the next one has all its tries.
    for _ in 0..WINDOW_OPEN_ATTEMPTS {
        assert_eq!(fail_first(&mut mgr), [2, 3]);
    }
    assert_eq!(fail_first(&mut mgr), [3]);
    // Lisp can hide the frame and show it again.
    mgr.set_visibility(1, WindowVisibility::Invisible);
    mgr.set_visibility(1, WindowVisibility::Visible);
    assert_eq!(fail_first(&mut mgr), [3, 1]);
}

/// A frame that is deleted at once is counted by its surface all the same,
/// also when it waits behind a window that could not be made.
#[test]
fn a_deleted_frame_waits_for_its_turn_behind_a_failed_window() {
    for (policy, deleted_now) in [
        (HiddenWindowPolicy::Closed, false),
        (HiddenWindowPolicy::Unmapped, true),
    ] {
        let mut mgr = GuiFrameWindowManager::new();
        mgr.hidden_windows = policy;
        for frame in [1, 2] {
            request_plain_create(&mut mgr, frame, WindowVisibility::Visible);
        }
        mgr.request_destroy(2);
        let mut open = mgr.take_windows_to_open().into_iter();
        let first = open.next().expect("a window to open");
        mgr.keep_for_next_try(first, open);
        assert_eq!(mgr.take_due_destroys() == [2], deleted_now, "{policy:?}");
        assert_eq!(mgr.destroy_pending(2), !deleted_now, "{policy:?}");
        let waiting = mgr.take_windows_to_open();
        let left = if deleted_now { 1 } else { 2 };
        assert_eq!(waiting.len(), left, "{policy:?}");
        // With the failed window made, nothing holds the deletion back.
        mgr.failed_open = None;
        mgr.process_destroys();
        assert!(!mgr.destroy_pending(2), "{policy:?}");
    }
}

#[test]
fn a_surface_the_renderer_cannot_draw_on_is_an_error_and_not_a_panic() {
    use wgpu::{CompositeAlphaMode, TextureFormat};
    let size = PhysicalSize::new(640, 480);
    let caps = |formats: &[TextureFormat]| wgpu::SurfaceCapabilities {
        formats: formats.to_vec(),
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![CompositeAlphaMode::Opaque],
        ..Default::default()
    };
    let wanted = TextureFormat::Bgra8UnormSrgb;
    let config = surface_configuration(
        &caps(&[TextureFormat::Rgba8UnormSrgb, wanted]),
        wanted,
        size,
    )
    .expect("the format is supported");
    assert_eq!(config.format, wanted, "the renderer decides, not the order");
    assert_eq!((config.width, config.height), (640, 480));
    assert_eq!(
        surface_configuration(&caps(&[TextureFormat::Rgba8UnormSrgb]), wanted, size).unwrap_err(),
        SurfaceMismatch::Format(wanted)
    );
    assert_eq!(
        surface_configuration(&wgpu::SurfaceCapabilities::default(), wanted, size).unwrap_err(),
        SurfaceMismatch::NotPresentable
    );
}

/// Startup holds commands for the window it makes. A hidden frame has none
/// to wait for, so a lost device must not hold them.
#[test]
fn only_a_frame_without_its_first_window_awaits_startup() {
    let starting = test_window_state_with_focus(1, false);
    assert!(starting.lifecycle.awaits_startup_window());
    assert!(!hidden_window_state(1).lifecycle.awaits_startup_window());
}

/// GNU's pgtk build has made the toplevel when `make-frame` returns.
#[test]
fn a_frame_deleted_at_once_still_gets_its_window_where_lisp_counts_them() {
    for (policy, made) in [
        (HiddenWindowPolicy::Unmapped, 0),
        (HiddenWindowPolicy::Closed, 1),
    ] {
        let mut mgr = GuiFrameWindowManager::new();
        mgr.hidden_windows = policy;
        request_plain_create(&mut mgr, 9, WindowVisibility::Visible);
        mgr.request_destroy(9);
        assert!(mgr.destroy_pending(9));
        assert_eq!(mgr.take_windows_to_open().len(), made, "{policy:?}");
    }
}

// =======================================================================
// PendingWindow struct
// =======================================================================

#[test]
fn pending_window_stores_all_fields() {
    let pw = PendingWindow {
        emacs_frame_id: 123,
        width: 1920,
        height: 1080,
        title: "My Emacs Frame".to_string(),
        geometry_hints: Some(default_geometry_hints()),
        override_redirect: false,
        visibility: WindowVisibility::Visible,
        position: None,
        pending_focus: None,
        input_focus: WindowInputFocus::RootFrame,
        appearance: neomacs_display_protocol::NativeWindowAppearance::System,
        transparent_titlebar: None,
        decorated: true,
        background: None,
        shown: ShowOrder::default(),
        mouse_hidden_for_typing: false,
        fullscreen: None,
    };

    assert_eq!(pw.emacs_frame_id, 123);
    assert_eq!(pw.width, 1920);
    assert_eq!(pw.height, 1080);
    assert_eq!(pw.title, "My Emacs Frame");
}

#[test]
fn pending_window_unicode_title() {
    let pw = PendingWindow {
        emacs_frame_id: 1,
        width: 800,
        height: 600,
        title: "Emacs \u{2014} \u{1F680} Neomacs".to_string(),
        geometry_hints: Some(default_geometry_hints()),
        override_redirect: false,
        visibility: WindowVisibility::Visible,
        position: None,
        pending_focus: None,
        input_focus: WindowInputFocus::RootFrame,
        appearance: neomacs_display_protocol::NativeWindowAppearance::System,
        transparent_titlebar: None,
        decorated: true,
        background: None,
        shown: ShowOrder::default(),
        mouse_hidden_for_typing: false,
        fullscreen: None,
    };

    assert!(pw.title.contains('\u{2014}')); // em dash
    assert!(pw.title.contains('\u{1F680}')); // rocket emoji
}

// =======================================================================
// Mixed create/destroy queue operations
// =======================================================================

#[test]
fn create_and_destroy_queues_are_independent() {
    let mut mgr = GuiFrameWindowManager::new();

    mgr.request_create(
        1,
        800,
        600,
        "Win1".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );
    mgr.request_create(
        2,
        1024,
        768,
        "Win2".to_string(),
        default_geometry_hints(),
        false,
        crate::thread_comm::WindowVisibility::Visible,
    );
    mgr.request_destroy(3);
    mgr.request_destroy(4);

    assert_eq!(mgr.pending_creates.len(), 2);
    assert_eq!(mgr.pending_destroys.len(), 2);

    // Processing destroys should not affect creates
    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());
    assert_eq!(mgr.pending_creates.len(), 2);
}

#[test]
fn process_destroys_called_twice_is_safe() {
    let mut mgr = GuiFrameWindowManager::new();
    mgr.request_destroy(1);

    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());

    // Second call should be a no-op
    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());
}

// =======================================================================
// count() — empty manager
// =======================================================================

#[test]
fn count_on_empty_manager() {
    let mgr = GuiFrameWindowManager::new();
    assert_eq!(mgr.count(), 0);
}

// =======================================================================
// Queue draining semantics: request + process + request again
// =======================================================================

#[test]
fn destroy_queue_refill_after_process() {
    let mut mgr = GuiFrameWindowManager::new();

    mgr.request_destroy(1);
    mgr.request_destroy(2);
    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());

    // Queue new destroys after processing
    mgr.request_destroy(3);
    mgr.request_destroy(4);
    assert_eq!(mgr.pending_destroys.len(), 2);
    assert_eq!(mgr.pending_destroys[0], 3);
    assert_eq!(mgr.pending_destroys[1], 4);
}

// =======================================================================
// WindowState struct fields (verify field existence/types)
// =======================================================================

// Note: WindowState cannot be constructed in tests because it requires
// Arc<dyn Window>, wgpu::Surface, and wgpu::SurfaceConfiguration.
// The following test just verifies the struct's field count and layout
// by testing that the manager maps are properly typed.

#[test]
fn windows_map_key_is_frame_key() {
    let mgr = GuiFrameWindowManager::new();
    assert!(!mgr.windows.contains_key(&FrameKey::Pending));
    assert!(!mgr.windows.contains_key(&FrameKey::Adopted(0x1000)));
}

// =======================================================================
// Stress: many pending operations
// =======================================================================

#[test]
fn many_pending_creates() {
    let mut mgr = GuiFrameWindowManager::new();
    for i in 0..1000 {
        mgr.request_create(
            i,
            800,
            600,
            format!("Window {}", i),
            default_geometry_hints(),
            false,
            crate::thread_comm::WindowVisibility::Visible,
        );
    }
    assert_eq!(mgr.pending_creates.len(), 1000);
    assert_eq!(mgr.pending_creates[0].emacs_frame_id, 0);
    assert_eq!(mgr.pending_creates[999].emacs_frame_id, 999);
}

#[test]
fn many_pending_destroys_processed() {
    let mut mgr = GuiFrameWindowManager::new();
    for i in 0..1000 {
        mgr.request_destroy(i);
    }
    assert_eq!(mgr.pending_destroys.len(), 1000);

    mgr.process_destroys();
    assert!(mgr.pending_destroys.is_empty());
}

#[test]
fn cursor_blink_toggle_asks_for_a_cursor_frame_not_a_repaint() {
    // A blink changes only the cursor layer, so it must not raise the content
    // dirty flag: that would demand a full repaint every half second and keep
    // the composite fast path from ever engaging in an idle session.
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.cursor.set_target(
        crate::render_thread::cursor::CursorTarget {
            window_id: 7,
            x: 10.0,
            y: 20.0,
            width: 8.0,
            height: 16.0,
            style: CursorStyle::Bar(2.0),
            frame_id: 0x42,
        },
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.cursor.blink_enabled = true;
    render.cursor.blink_interval = std::time::Duration::from_millis(1);
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(!render.has_presentable_dirty_content());

    let toggled = render.tick_cursor_blink(
        neomacs_display_protocol::frame_time::observe_platform_now()
            .plus(std::time::Duration::from_millis(500)),
        false,
        None,
    );

    assert!(toggled, "the blink interval elapsed, so the cursor toggled");
    assert!(
        render.has_presentable_cursor_change(),
        "a blink toggle owes a cursor frame"
    );
    assert!(
        !render.has_presentable_dirty_content(),
        "a blink toggle must not demand a content repaint"
    );

    // Starting any frame satisfies both channels: every render path draws the
    // cursor at its current blink state.
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(!render.has_presentable_cursor_change());
}

#[test]
fn content_change_outranks_a_pending_cursor_change() {
    let Some(device) = make_test_device() else {
        return;
    };
    let mut render = GuiFrameRenderState::new(
        0x42,
        &device,
        1.0,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.compositor.cursor_dirty = crate::render_thread::frame_compositor::CursorDirty::Immediate;
    render.mark_dirty();

    assert!(render.has_presentable_dirty_content());
    assert!(render.has_presentable_cursor_change());
    // The demand model merges strongest-invalidation-wins, so the repaint the
    // content owes covers the cursor layer too.
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(!render.has_presentable_dirty_content());
    assert!(!render.has_presentable_cursor_change());
}

// =======================================================================
// Observation state: creation is not an event that already happened
// =======================================================================

#[test]
fn a_new_window_counts_its_creation_as_activity_so_it_does_not_dim_at_once() {
    // IdleDimState deliberately has no Default: there is no honest zero value
    // for "when was this window last active", and treating None as "idle
    // forever" would dim a freshly-opened window immediately.
    let created = neomacs_display_protocol::frame_time::observe_platform_now();
    let idle = crate::render_thread::state::IdleDimState::new(created);
    assert_eq!(idle.last_activity_time, created);
    assert_eq!(idle.current_alpha, 0.0);
    assert!(!idle.active);
    // No time has passed as of creation, so nothing is idle yet.
    assert_eq!(
        created.saturating_since(idle.last_activity_time),
        std::time::Duration::ZERO
    );
}

#[test]
fn a_hit_test_goes_through_the_projection_rather_than_the_raw_surface_point() {
    use neomacs_display_protocol::{
        DisplayWindowId, FrameRect, PresentedHitIndex, PresentedHitRegion, PresentedRegionKind,
        PresentedTextPosition, frame_chrome::PresentationId,
    };

    // The guard for the whole reason `inverse_map` exists. If a future change
    // resolved hits straight from the surface coordinates again, every other
    // test would still pass — they all run against a settled frame, where the
    // projection is the identity — and only a click landing mid-`split-window`
    // would show it, by selecting the wrong position.
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    let presentation = PresentationId::new(11);
    let window = DisplayWindowId::new(4);
    let mut root = make_frame(0x42, 0);
    root.presentation_id = presentation;
    root.install_presented_hit_index(
        PresentedHitIndex::from_parts(
            presentation,
            vec![PresentedHitRegion::new(
                Some(window),
                PresentedRegionKind::TextBody,
                FrameRect::new(0.0, 0.0, 400.0, 600.0).unwrap(),
                0,
            )],
            vec![PresentedTextPosition::new(
                window,
                FrameRect::new(60.0, 30.0, 8.0, 16.0).unwrap(),
                <PhantomBufferPosition>::POSITION,
                0,
                0,
            )],
        )
        .unwrap(),
    )
    .unwrap();
    render.set_current_frame(Some(root), None, Default::default(), Default::default());

    // The pane is drawn 200px right of where its content belongs: mid-morph of
    // a horizontal split. A click at surface x=260 is 60px into the content.
    let pane = neomacs_display_protocol::PaneProjection::new(
        neomacs_display_protocol::LiveDisplayWindowId::try_from(window).unwrap(),
        neomacs_display_protocol::GeometryRect::<
            neomacs_display_protocol::RootSurfaceSpace,
            neomacs_display_protocol::LogicalPixels,
        >::new(200.0, 0.0, 400.0, 600.0)
        .unwrap(),
        neomacs_display_protocol::GeometryPoint::<
            neomacs_display_protocol::PresentationFrameSpace,
            neomacs_display_protocol::LogicalPixels,
        >::from_px(0.0, 0.0)
        .unwrap(),
    )
    .unwrap();
    render.compositor.interaction = Some(neomacs_display_protocol::InteractionProjection::new(
        presentation,
        vec![pane],
    ));

    let hit = render
        .presented_region_hit(0x42, presentation, 260.0, 30.0)
        .unwrap()
        .expect("the moving pane still covers the point");
    assert_eq!(
        hit.text_position().unwrap().buffer_position(),
        <PhantomBufferPosition>::POSITION,
        "the raw surface x would have missed the glyph at content x=60 entirely"
    );
}

/// The buffer position the projection test's single glyph carries.
struct PhantomBufferPosition;
impl PhantomBufferPosition {
    const POSITION: i64 = 77;
}

// =======================================================================
// Scroll-bar hover: which bar the pointer is over during a pane morph
// =======================================================================

/// The window whose scroll bar is drawn under the pointer.
const SCROLL_BAR_POINTED_AT: i64 = 1;
/// The window whose scroll bar sits at the pointer's *unprojected* position.
const SCROLL_BAR_AT_RAW_COORDINATES: i64 = 2;

/// A frame with one vertical scroll bar per window, far enough apart that no
/// point is inside both.
fn frame_with_two_scroll_bars(
    presentation: neomacs_display_protocol::PresentationId,
) -> FrameGlyphBuffer {
    use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
    use neomacs_display_protocol::types::DisplayWindowId;

    let mut frame = make_frame(0x42, 0);
    frame.presentation_id = presentation;
    for (window, x, width) in [
        (SCROLL_BAR_POINTED_AT, 40.0, 20.0),
        (SCROLL_BAR_AT_RAW_COORDINATES, 240.0, 80.0),
    ] {
        frame.set_draw_context(DisplayWindowId::new(window), GlyphRowRole::Text, None);
        frame.add_scroll_bar(
            neomacs_display_protocol::ScrollBarAxis::Vertical,
            x,
            20.0,
            width,
            400.0,
            neomacs_display_protocol::ScrollBarThumb {
                start: 0.0,
                size: 40.0,
                scale: neomacs_display_protocol::ScrollBarScale::Pixels { range: 380.0 },
            },
            Color::BLACK,
            Color::WHITE,
        );
    }
    frame
}

/// A pane drawn 200px right of where its content belongs, as one is partway
/// through a horizontal `split-window`.
fn scroll_bar_pane_displaced_by_200px(
    presentation: neomacs_display_protocol::PresentationId,
) -> neomacs_display_protocol::InteractionProjection {
    use neomacs_display_protocol::{
        GeometryPoint, GeometryRect, InteractionProjection, LiveDisplayWindowId, LogicalPixels,
        PaneProjection, PresentationFrameSpace, RootSurfaceSpace,
    };

    let pane = PaneProjection::new(
        LiveDisplayWindowId::try_from(neomacs_display_protocol::types::DisplayWindowId::new(4))
            .expect("a non-zero window id is live"),
        GeometryRect::<RootSurfaceSpace, LogicalPixels>::new(200.0, 0.0, 400.0, 600.0)
            .expect("a fixture's pane rect is valid geometry"),
        GeometryPoint::<PresentationFrameSpace, LogicalPixels>::from_px(0.0, 0.0)
            .expect("the frame origin is a valid content origin"),
    )
    .expect("a 200px translation is representable");
    InteractionProjection::new(presentation, vec![pane])
}

fn render_at_pointer(frame: &FrameGlyphBuffer, x: f32, y: f32) -> GuiFrameRenderState {
    let mut render = GuiFrameRenderState::new_without_device(
        0x42,
        false,
        neomacs_display_protocol::frame_time::observe_platform_now(),
    );
    render.set_mouse_pos((x, y));
    render.set_surface_state(
        SurfaceState::from_device_size(800, 600, DeviceScale::new(1.0).unwrap()).unwrap(),
    );
    render.set_current_frame(
        Some(frame.clone()),
        None,
        Default::default(),
        Default::default(),
    );
    render
}

#[test]
fn the_scroll_bar_a_pointer_highlights_is_the_one_drawn_under_it_while_its_pane_moves() {
    // If `hovered_scroll_bar` stopped projecting the pointer, a hover
    // mid-`split-window` would brighten the thumb of whichever bar sits at the
    // pointer's raw coordinates instead of the one under the pointer — and
    // every other hover test would still pass, because they run against
    // settled frames where the projection is the identity.
    let presentation = neomacs_display_protocol::PresentationId::new(11);
    let frame = frame_with_two_scroll_bars(presentation);
    let mut render = render_at_pointer(&frame, 250.0, 40.0);
    render.compositor.interaction = Some(scroll_bar_pane_displaced_by_200px(presentation));

    assert_eq!(
        render.hovered_scroll_bar(&frame),
        Some(neomacs_display_protocol::ScrollBarIdentity::new(
            neomacs_display_protocol::types::DisplayWindowId::new(SCROLL_BAR_POINTED_AT),
            neomacs_display_protocol::ScrollBarAxis::Vertical,
        )),
        "surface x=250 is 50px into the destination, inside the first window's bar"
    );
}

#[test]
fn a_settled_frame_highlights_the_scroll_bar_at_the_pointers_own_coordinates() {
    // The other half of the claim: projecting must displace nothing while
    // nothing is moving, which is every frame outside a layout morph.
    let presentation = neomacs_display_protocol::PresentationId::new(11);
    let frame = frame_with_two_scroll_bars(presentation);
    let render = render_at_pointer(&frame, 250.0, 40.0);

    assert_eq!(
        render.hovered_scroll_bar(&frame),
        Some(neomacs_display_protocol::ScrollBarIdentity::new(
            neomacs_display_protocol::types::DisplayWindowId::new(SCROLL_BAR_AT_RAW_COORDINATES),
            neomacs_display_protocol::ScrollBarAxis::Vertical,
        )),
        "with no pane in motion the pointer is over the bar its own coordinates name"
    );
}

#[test]
fn a_pointer_outside_every_scroll_bar_highlights_none_of_them() {
    // Guards the `None` the draw site needs: without it every thumb in the
    // frame would match a "no bar" answer and light up at once.
    let presentation = neomacs_display_protocol::PresentationId::new(11);
    let frame = frame_with_two_scroll_bars(presentation);
    let render = render_at_pointer(&frame, 150.0, 40.0);

    assert_eq!(render.hovered_scroll_bar(&frame), None);
}

#[test]
fn cursor_motion_tick_does_not_damage_editor_content() {
    let Some(device) = make_test_device() else {
        return;
    };
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let mut render = GuiFrameRenderState::new(0x42, &device, 1.0, false, now);
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.cursor.anim_enabled = true;
    let target = crate::render_thread::cursor::CursorTarget {
        window_id: 7,
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        style: CursorStyle::FilledBox,
        frame_id: 0x42,
    };
    render.cursor.set_target(target.clone(), now);
    render.cursor.set_target(
        crate::render_thread::cursor::CursorTarget { y: 36.0, ..target },
        now,
    );
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(render.tick_cursor_animation(now.plus(std::time::Duration::from_millis(16))));
    assert!(
        !render.has_presentable_dirty_content(),
        "cursor motion must not repaint the editor scene (#607)"
    );
    assert!(render.has_presentable_cursor_change());
}

#[test]
fn cursor_size_tick_does_not_damage_editor_content() {
    let Some(device) = make_test_device() else {
        return;
    };
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let mut render = GuiFrameRenderState::new(0x42, &device, 1.0, false, now);
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.cursor.anim_enabled = false;
    render.cursor.size_transition_enabled = true;
    let target = crate::render_thread::cursor::CursorTarget {
        window_id: 7,
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        style: CursorStyle::FilledBox,
        frame_id: 0x42,
    };
    render.cursor.set_target(target.clone(), now);
    render.cursor.set_target(
        crate::render_thread::cursor::CursorTarget {
            width: 16.0,
            ..target
        },
        now,
    );
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(render.tick_cursor_size_animation(now.plus(std::time::Duration::from_millis(16))));
    assert!(!render.has_presentable_dirty_content());
    assert!(render.has_presentable_cursor_change());
    assert!(
        !render.has_immediate_cursor_change_at(now.plus(std::time::Duration::from_millis(16))),
        "intermediate size animation sample stays paced by CursorMotion"
    );
    // The final sample still owes a cursor frame when continuous demand ends.
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    assert!(render.tick_cursor_size_animation(now.plus(std::time::Duration::from_secs(2))));
    assert!(render.has_presentable_cursor_change());
    assert!(
        render.has_immediate_cursor_change_at(now.plus(std::time::Duration::from_secs(2))),
        "final settled size sample must escalate to Immediate when CursorMotion retracts"
    );
    assert!(!render.has_presentable_dirty_content());
}

/// A popup cursor is drawn inside the retained child scene, so interpolation
/// must repaint that scene even though the primary cursor also changed.
fn assert_child_cursor_interpolation_repaints(
    tick: impl Fn(&mut GuiFrameRenderState, neomacs_display_protocol::frame_time::EventTime) -> bool,
) {
    let Some(device) = make_test_device() else {
        return;
    };
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let mut render = GuiFrameRenderState::new(0x42, &device, 1.0, false, now);
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.cursor.anim_enabled = true;
    render.cursor.size_transition_enabled = true;
    let target = CursorTarget {
        window_id: 7,
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        style: CursorStyle::FilledBox,
        frame_id: 0x43,
    };
    render.cursor.set_target(target.clone(), now);
    render.cursor.set_target(
        CursorTarget {
            y: 36.0,
            width: 16.0,
            ..target
        },
        now,
    );
    for elapsed in [
        std::time::Duration::from_millis(16),
        std::time::Duration::from_secs(2),
    ] {
        render
            .begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
        assert!(tick(&mut render, now.plus(elapsed)));
        assert!(render.has_presentable_cursor_change());
        assert!(
            render.has_presentable_dirty_content(),
            "child-frame cursor interpolation must repaint the child scene, including its final sample"
        );
    }
}

/// Child position samples must invalidate the scene that contains their pixels.
#[test]
fn child_frame_cursor_motion_tick_repaints_child_scene() {
    assert_child_cursor_interpolation_repaints(|render, at| render.tick_cursor_animation(at));
}

/// Child size samples, including completion, must invalidate their scene.
#[test]
fn child_frame_cursor_size_tick_repaints_child_scene() {
    assert_child_cursor_interpolation_repaints(|render, at| render.tick_cursor_size_animation(at));
}

/// A cursor deadline can precede a scheduled scene repaint. In particular,
/// the final child cursor sample must survive that earlier composite frame.
#[test]
fn composite_frame_preserves_final_child_cursor_scene_damage() {
    use crate::render_thread::frame_sched::{
        Cadence, ClockSource, Damage, DemandReason, FrameCoordinator, FrameDemand, FrameTick,
        Invalidation, LayerMask, NativeWindowId, RenderWork,
    };
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let rate = std::num::NonZeroU16::new(60).unwrap();
    let id = NativeWindowId(0x42);
    let mut coordinator = FrameCoordinator::new();
    let redisplay = FrameDemand {
        invalidation: Invalidation::RepaintLayers {
            layers: LayerMask::all(),
            damage: Damage::FullLayer,
        },
        cadence: Cadence::MaxRate(rate),
        reason: DemandReason::Redisplay,
    };
    let tick = |at| FrameTick {
        frame_time: at,
        target_presentation_time: at,
        estimated_interval: std::time::Duration::from_millis(16),
        source: ClockSource::Synthetic,
    };
    coordinator.submit_demand(id, redisplay, now);
    coordinator.begin_frame(id, tick(now));

    let mut render = GuiFrameRenderState::new_without_device(0x42, false, now);
    render.set_current_frame(
        Some(make_frame(0x42, 0)),
        None,
        Default::default(),
        Default::default(),
    );
    render.begin_presentable_render(crate::render_thread::frame_sched::RenderWork::RebuildScene);
    render.cursor.anim_enabled = false;
    render.cursor.size_transition_enabled = true;
    render.cursor.size_transition_duration = 0.001;
    let target = CursorTarget {
        window_id: 7,
        x: 10.0,
        y: 20.0,
        width: 8.0,
        height: 16.0,
        style: CursorStyle::FilledBox,
        frame_id: 0x43,
    };
    render.cursor.set_target(target.clone(), now);
    render.cursor.set_target(
        CursorTarget {
            width: 16.0,
            ..target
        },
        now,
    );
    let at = now.plus(std::time::Duration::from_millis(2));
    assert!(render.tick_cursor_size_animation(at));
    assert!(
        !render.cursor.is_animating(),
        "this is the final size sample"
    );
    assert!(render.has_presentable_dirty_content());
    coordinator.submit_demand(id, redisplay, at);
    coordinator.submit_demand(
        id,
        FrameDemand {
            invalidation: Invalidation::CompositeOnly {
                layers: LayerMask::CURSOR_EFFECTS,
            },
            cadence: Cadence::NextPresentation,
            reason: DemandReason::CursorAnimation,
        },
        at,
    );
    let plan = coordinator.begin_frame(id, tick(at));
    assert!(matches!(plan.work, RenderWork::CompositeOnly { .. }));
    render.begin_presentable_render(plan.work);
    assert!(!render.has_presentable_cursor_change());
    assert!(
        render.has_presentable_dirty_content(),
        "a cursor-only frame must preserve the final child cursor scene sample"
    );
    let repaint = coordinator.begin_frame(id, tick(now.plus(std::time::Duration::from_millis(20))));
    assert!(matches!(repaint.work, RenderWork::RepaintLayers { .. }));
    render.begin_presentable_render(repaint.work);
    assert!(
        !render.has_presentable_dirty_content(),
        "a full repaint satisfies pending scene damage"
    );
}

#[test]
fn apply_geometry_hints_deduplicates_unchanged_hints_on_window_state() {
    let now = neomacs_display_protocol::frame_time::observe_platform_now();
    let mut state = GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused: false,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(0x42, false, now),
    };
    let hints_a = neovm_core::window::GuiFrameGeometryHints {
        base_width: 42,
        base_height: 83,
        min_width: 42,
        min_height: 83,
        width_inc: 10,
        height_inc: 21,
    };
    let hints_b = neovm_core::window::GuiFrameGeometryHints {
        min_height: 104,
        ..hints_a
    };

    assert!(state.apply_geometry_hints(hints_a));
    assert!(
        !state.apply_geometry_hints(hints_a),
        "identical geometry hints must short-circuit without re-applying"
    );
    assert!(
        state.apply_geometry_hints(hints_b),
        "changed geometry hints must apply"
    );
    assert!(!state.apply_geometry_hints(hints_b));

    let mut active_slot = Some(hints_a);
    assert!(!GuiFrameWindowState::update_geometry_hints_cache(
        &mut active_slot,
        hints_a
    ));
    assert!(GuiFrameWindowState::update_geometry_hints_cache(
        &mut active_slot,
        hints_b
    ));
    assert_eq!(active_slot, Some(hints_b));
}

#[test]
fn programmatic_move_gate_suppresses_programmatic_macos_moves_and_preserves_user_drags() {
    use crate::thread_comm::{WindowFullscreenMode, WindowMoveNotify};

    let t0 = std::time::Instant::now();
    let mut mac = ProgrammaticMoveGate::new(NativeMovePolicy::SuppressProgrammatic);
    assert_eq!(
        mac.initial_position_notify(),
        WindowMoveNotify::PositionOnly
    );
    assert_eq!(
        mac.programmatic_sync_notify(),
        WindowMoveNotify::PositionOnly
    );
    // Idle external / user drag fires move-frame-functions.
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(200, 120), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );
    assert_eq!(
        mac.notify_for_surface_resize_at(false, t0),
        WindowMoveNotify::DispatchMoveFrame
    );
    // Programmatic resize suppresses move-frame-functions.
    assert_eq!(
        mac.notify_for_surface_resize_at(true, t0),
        WindowMoveNotify::PositionOnly
    );

    // Programmatic maximize suppresses intermediate Moved and SurfaceResized
    // until observed fullscreen reaches Maximized, then restores DispatchMoveFrame.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert_eq!(
        mac.notify_for_surface_resize_at(false, t0),
        WindowMoveNotify::PositionOnly
    );
    // Immediate post-command check before deferred AppKit closure runs stays armed.
    assert!(!mac.on_observed_fullscreen_at(
        WindowFullscreenMode::None,
        FullscreenObservationContext::AfterCommand,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert!(mac.on_observed_fullscreen_at(
        WindowFullscreenMode::Maximized,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // Programmatic Fullscreen normalizes to observed Fullboth so it clears cleanly,
    // while intermediate Spaces animation resizes still at from_mode stay gated.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Fullscreen,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 0), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert!(!mac.on_observed_fullscreen_at(
        WindowFullscreenMode::None,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 0), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert!(mac.on_observed_fullscreen_at(
        WindowFullscreenMode::Fullboth,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // Programmatic unmaximize (None) suppresses until observed None.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::None,
        WindowFullscreenMode::Fullboth,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert!(mac.on_observed_fullscreen_at(
        WindowFullscreenMode::None,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // No-op request (already in target state) does not suppress subsequent user drags.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::None,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // X11 / non-AppKit policy always dispatches move-frame-functions.
    let mut x11 = ProgrammaticMoveGate::new(NativeMovePolicy::AlwaysDispatch);
    assert_eq!(
        x11.initial_position_notify(),
        WindowMoveNotify::DispatchMoveFrame
    );
    assert_eq!(
        x11.programmatic_sync_notify(),
        WindowMoveNotify::DispatchMoveFrame
    );
    x11.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    x11.on_programmatic_position_request_at(
        EmacsPosition::new(180, 0),
        Some(EmacsPosition::new(180, 31)),
        t0,
    );
    assert_eq!(
        x11.action_for_moved_event_at(EmacsPosition::new(180, 0), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );
    assert_eq!(
        x11.notify_for_surface_resize_at(true, t0),
        WindowMoveNotify::DispatchMoveFrame
    );
}

#[test]
fn programmatic_move_gate_drops_stale_clamped_position_and_preserves_user_drags() {
    use crate::thread_comm::WindowMoveNotify;

    let t0 = std::time::Instant::now();
    let mut mac = ProgrammaticMoveGate::new(NativeMovePolicy::SuppressProgrammatic);

    // 1. Clamped macOS move (`set-frame-position nil 180 0` -> AppKit clamps
    //    to `(180, 31)` while queueing both `Moved(180, 0)` and `Moved(180, 31)`).
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 0),
        Some(EmacsPosition::new(180, 31)),
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 0), t0),
        MovedEventAction::DropStaleIntermediate
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    // Gate cleared after settled position -> subsequent user drag dispatches.
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(300, 200), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 2. Unclamped programmatic move suppresses its own echo, then clears.
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 140),
        Some(EmacsPosition::new(180, 140)),
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 3. Immediate external user drag to a different coordinate clears the gate
    //    and dispatches immediately without waiting for timeout.
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 140),
        Some(EmacsPosition::new(180, 140)),
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(420, 260), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 4. Stale pending position expires after the settle budget.
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 0),
        Some(EmacsPosition::new(180, 31)),
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(
            EmacsPosition::new(180, 0),
            t0 + PROGRAMMATIC_MOVE_SETTLE_TIMEOUT,
        ),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 5. Back-to-back programmatic moves queued before AppKit drains events
    //    consume in FIFO order, including clamped moves and skipped no-ops.
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(120, 120),
        Some(EmacsPosition::new(120, 120)),
        t0,
    ); // skipped no-op
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 140),
        Some(EmacsPosition::new(180, 140)),
        t0,
    );
    mac.on_programmatic_position_request_at(
        EmacsPosition::new(180, 0),
        Some(EmacsPosition::new(180, 31)),
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 0), t0),
        MovedEventAction::DropStaleIntermediate
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(180, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    // Queue is now empty -> subsequent user drag dispatches.
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(500, 300), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 6. A burst of more than 16 clamped programmatic moves drained in one
    //    command batch must keep all in-flight entries until their queued
    //    AppKit `Moved` events arrive (no premature front eviction).
    for i in 0..24 {
        let x = 100 + i * 10;
        mac.on_programmatic_position_request_at(
            EmacsPosition::new(x, 0),
            Some(EmacsPosition::new(x, 31)),
            t0,
        );
    }
    for i in 0..24 {
        let x = 100 + i * 10;
        assert_eq!(
            mac.action_for_moved_event_at(EmacsPosition::new(x, 0), t0),
            MovedEventAction::DropStaleIntermediate
        );
        assert_eq!(
            mac.action_for_moved_event_at(EmacsPosition::new(x, 31), t0),
            MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
        );
    }
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(640, 360), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );
}

#[test]
fn programmatic_move_gate_clears_on_refused_interrupted_or_superseded_fullscreen() {
    use crate::thread_comm::{WindowFullscreenMode, WindowMoveNotify};

    let t0 = std::time::Instant::now();
    let mut mac = ProgrammaticMoveGate::new(NativeMovePolicy::SuppressProgrammatic);

    // 1. Interrupted fullscreen: requested Fullboth from None, native state
    //    settled in Maximized instead -> gate clears and later user drag dispatches.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Fullboth,
        WindowFullscreenMode::None,
        t0,
    );
    assert!(mac.on_observed_fullscreen_at(
        WindowFullscreenMode::Maximized,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 2. Refused maximize with a native resize that remains in None -> gate clears
    //    and a subsequent external move dispatches.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    assert!(!mac.on_observed_fullscreen_at(
        WindowFullscreenMode::None,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 3. Silently refused maximize/fullscreen (AppKit emits zero events) -> gate
    //    expires after the settle budget so later user drags still dispatch.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 31), t0),
        MovedEventAction::Publish(WindowMoveNotify::PositionOnly)
    );
    let after_timeout = t0 + PROGRAMMATIC_FULLSCREEN_SETTLE_TIMEOUT;
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(0, 31), after_timeout),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 4. Superseded request back to the current observed state before the first
    //    request settles -> gate clears instead of sticking on the old target.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::None,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 5. Superseded request to a different target (Maximized -> Fullboth while
    //    still None) clears as soon as native state settles in any new mode.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Fullboth,
        WindowFullscreenMode::None,
        t0,
    );
    assert!(mac.on_observed_fullscreen_at(
        WindowFullscreenMode::Maximized,
        FullscreenObservationContext::AfterNativeResize,
        t0,
    ));
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );

    // 6. Unsupported partial fullscreen request never leaves a prior transition armed.
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Maximized,
        WindowFullscreenMode::None,
        t0,
    );
    mac.on_programmatic_fullscreen_request_at(
        WindowFullscreenMode::Fullwidth,
        WindowFullscreenMode::None,
        t0,
    );
    assert_eq!(
        mac.action_for_moved_event_at(EmacsPosition::new(240, 140), t0),
        MovedEventAction::Publish(WindowMoveNotify::DispatchMoveFrame)
    );
}

// =======================================================================
// Child-frame keyboard focus state machine (issue #1123)
// =======================================================================

fn test_window_state_with_focus(frame_id: u64, os_focused: bool) -> GuiFrameWindowState {
    GuiFrameWindowState {
        visibility: NativeWindowVisibility::Visible,
        pending_scale_factor: None,
        input_focus: WindowInputFocus::RootFrame,
        os_focused,
        lifecycle: FrameLifecycle::Pending {
            width: 800,
            height: 600,
            scale_factor: 1.0,
            mouse_hidden_for_typing: false,
            ime: ImeSessionState::Disabled,
            chrome: Default::default(),
            geometry_hints: None,
            pending_position: None,
            absence: crate::render_thread::frame_windows::WindowAbsence::Startup,
        },
        render: GuiFrameRenderState::new_without_device(
            frame_id,
            false,
            neomacs_display_protocol::frame_time::observe_platform_now(),
        ),
    }
}

#[test]
fn focus_child_frame_updates_input_focus_and_emits_intra_window_transition() {
    use crate::thread_comm::{FrameRef, WindowFocusActivation, WindowFocusTarget};

    let mut mgr = GuiFrameWindowManager::new();
    mgr.set_primary_pending(test_window_state_with_focus(42, true));
    mgr.adopt_primary_frame_id(42);

    // Explicit child focus works even before the child's first frame payload
    // is presented (`child_frames.frames` is empty).
    assert_eq!(
        mgr.focus(
            WindowFocusTarget::Child {
                root_frame: FrameRef::Frame(42),
                child_frame: FrameRef::Frame(99),
            },
            WindowFocusActivation::ActivateNative,
        ),
        FocusWindowOutcome::Applied {
            transition: Some(IntraWindowFocusTransition {
                previous_frame_id: 42,
                next_frame_id: 99,
            }),
        }
    );
    assert_eq!(
        mgr.primary_window().unwrap().input_focus,
        WindowInputFocus::ChildFrame(99)
    );
    assert_eq!(mgr.primary_window().unwrap().input_focus_frame_id(), 99);
    assert_eq!(
        mgr.pending_primary_focus,
        Some(DeferredWindowFocus::ActivateNative)
    );

    // Focusing back to the parent restores RootFrame and emits the reverse
    // intra-window transition. `LogicalOnly` must not set native activation.
    mgr.pending_primary_focus = None;
    assert_eq!(
        mgr.focus(
            WindowFocusTarget::TopLevel {
                frame: FrameRef::Frame(42),
            },
            WindowFocusActivation::LogicalOnly,
        ),
        FocusWindowOutcome::Applied {
            transition: Some(IntraWindowFocusTransition {
                previous_frame_id: 99,
                next_frame_id: 42,
            }),
        }
    );
    assert_eq!(
        mgr.primary_window().unwrap().input_focus,
        WindowInputFocus::RootFrame
    );
    assert_eq!(mgr.pending_primary_focus, None);
}

#[test]
fn remove_child_frame_reverts_focus_to_living_focusable_ancestor_or_root() {
    let mut window = test_window_state_with_focus(42, true);
    window.render.set_current_frame(
        Some(make_frame(42, 0)),
        None,
        Default::default(),
        Default::default(),
    );

    // root(42) -> child(100) -> grandchild(101), plus sibling(300)
    let mut child = make_frame(100, 42);
    set_parent_offset(&mut child, 10.0, 10.0);
    let mut grandchild = make_frame(101, 100);
    set_parent_offset(&mut grandchild, 20.0, 20.0);
    let mut sibling = make_frame(300, 42);
    set_parent_offset(&mut sibling, 100.0, 10.0);

    // root(42) -> no_accept_parent(200) -> grandchild2(201)
    let mut no_accept_parent = make_frame(200, 42);
    no_accept_parent.no_accept_focus = true;
    set_parent_offset(&mut no_accept_parent, 200.0, 10.0);
    let mut grandchild2 = make_frame(201, 200);
    set_parent_offset(&mut grandchild2, 210.0, 20.0);

    for frame in [child, grandchild, sibling, no_accept_parent, grandchild2] {
        window.render.compositor.child_frames.update_frame(frame);
    }

    // Removing an unrelated sibling leaves focus untouched.
    assert!(
        window
            .set_input_focus(WindowInputFocus::ChildFrame(101))
            .is_some()
    );
    let (removed, _, transition) = window.remove_child_frame(300);
    assert!(removed);
    assert_eq!(transition, None);
    assert_eq!(window.input_focus, WindowInputFocus::ChildFrame(101));

    // Removing grandchild reverts focus to its focusable parent child(100).
    let (removed, _, transition) = window.remove_child_frame(101);
    assert!(removed);
    assert_eq!(
        transition,
        Some(IntraWindowFocusTransition {
            previous_frame_id: 101,
            next_frame_id: 100,
        })
    );
    assert_eq!(window.input_focus, WindowInputFocus::ChildFrame(100));

    // Removing child(100) reverts focus to root(42).
    let (removed, _, transition) = window.remove_child_frame(100);
    assert!(removed);
    assert_eq!(
        transition,
        Some(IntraWindowFocusTransition {
            previous_frame_id: 100,
            next_frame_id: 42,
        })
    );
    assert_eq!(window.input_focus, WindowInputFocus::RootFrame);

    // Removing grandchild2(201) whose parent(200) has `no_accept_focus = true`
    // skips 200 and reverts directly to root(42).
    assert!(
        window
            .set_input_focus(WindowInputFocus::ChildFrame(201))
            .is_some()
    );
    let (removed, _, transition) = window.remove_child_frame(201);
    assert!(removed);
    assert_eq!(
        transition,
        Some(IntraWindowFocusTransition {
            previous_frame_id: 201,
            next_frame_id: 42,
        })
    );
    assert_eq!(window.input_focus, WindowInputFocus::RootFrame);
}

#[test]
fn pointer_press_respects_no_accept_focus_for_child_frames() {
    let mut window = test_window_state_with_focus(42, true);
    window.render.set_current_frame(
        Some(make_frame(42, 0)),
        None,
        Default::default(),
        Default::default(),
    );

    let mut focusable = make_frame(100, 42);
    set_parent_offset(&mut focusable, 10.0, 10.0);
    let mut no_accept = make_frame(200, 42);
    no_accept.no_accept_focus = true;
    set_parent_offset(&mut no_accept, 120.0, 10.0);
    window
        .render
        .compositor
        .child_frames
        .update_frame(focusable);
    window
        .render
        .compositor
        .child_frames
        .update_frame(no_accept);

    // Clicking a `no-accept-focus` child leaves focus on the root frame.
    assert_eq!(window.focus_from_pointer_press(200), None);
    assert_eq!(window.input_focus, WindowInputFocus::RootFrame);

    // Clicking a focusable child moves focus to it.
    assert_eq!(
        window.focus_from_pointer_press(100),
        Some(IntraWindowFocusTransition {
            previous_frame_id: 42,
            next_frame_id: 100,
        })
    );
    assert_eq!(window.input_focus, WindowInputFocus::ChildFrame(100));

    // Clicking a `no-accept-focus` child while another child is focused
    // leaves focus on the focused child.
    assert_eq!(window.focus_from_pointer_press(200), None);
    assert_eq!(window.input_focus, WindowInputFocus::ChildFrame(100));

    // Clicking the root frame returns focus to the root frame.
    assert_eq!(
        window.focus_from_pointer_press(42),
        Some(IntraWindowFocusTransition {
            previous_frame_id: 100,
            next_frame_id: 42,
        })
    );
    assert_eq!(window.input_focus, WindowInputFocus::RootFrame);
}

#[test]
fn ime_session_state_deduplicates_updates_and_resets() {
    let mut ime = ImeSessionState::Disabled;
    let area_a = ImeCursorArea {
        x: 100,
        y: 200,
        width: 12,
        height: 24,
    };
    let area_b = ImeCursorArea {
        x: 120,
        y: 200,
        width: 12,
        height: 24,
    };

    // Disabled session must never emit platform IPC on reset, disable, or idle updates.
    assert!(!ime.is_enabled());
    assert_eq!(ime.reset_cursor_area(), ImeCursorAreaAction::NoOp);
    assert_eq!(ime.disable(), ImeCursorAreaAction::NoOp);
    assert_eq!(
        ime.update_cursor_area(area_a, false),
        ImeCursorAreaAction::NoOp
    );
    assert!(!ime.is_enabled());

    // Enabling does not emit a premature reset before the caller supplies the cursor area.
    ime.enable();
    assert!(ime.is_enabled());
    assert_eq!(ime.reset_cursor_area(), ImeCursorAreaAction::NoOp);

    // Updating emits once per distinct rectangle and deduplicates identical updates.
    assert_eq!(
        ime.update_cursor_area(area_a, false),
        ImeCursorAreaAction::Update(area_a)
    );
    assert_eq!(
        ime.update_cursor_area(area_a, false),
        ImeCursorAreaAction::NoOp
    );
    assert_eq!(
        ime.update_cursor_area(area_b, false),
        ImeCursorAreaAction::Update(area_b)
    );

    // Reset emits ResetToOrigin once and then becomes a no-op across repeated polls.
    assert_eq!(ime.reset_cursor_area(), ImeCursorAreaAction::ResetToOrigin);
    assert_eq!(ime.reset_cursor_area(), ImeCursorAreaAction::NoOp);
    assert!(ime.is_enabled());

    // Re-enabling clears cached area without emitting a redundant reset.
    assert_eq!(
        ime.update_cursor_area(area_a, false),
        ImeCursorAreaAction::Update(area_a)
    );
    ime.enable();
    assert_eq!(
        ime.update_cursor_area(area_a, false),
        ImeCursorAreaAction::Update(area_a)
    );

    // Disabling emits ResetToOrigin only when an area was published.
    assert_eq!(ime.disable(), ImeCursorAreaAction::ResetToOrigin);
    assert!(!ime.is_enabled());
    assert_eq!(ime.disable(), ImeCursorAreaAction::NoOp);

    // Active preedit arriving while Disabled promotes the session so candidate boxes follow point.
    assert_eq!(
        ime.update_cursor_area(area_b, true),
        ImeCursorAreaAction::Update(area_b)
    );
    assert!(ime.is_enabled());

    // Activating a fresh native window preserves Enabled but clears the cached area.
    assert_eq!(
        ime.on_window_activated(),
        ImeSessionState::Enabled {
            last_cursor_area: None
        }
    );
    assert_eq!(
        ImeSessionState::Disabled.on_window_activated(),
        ImeSessionState::Disabled
    );
    assert_eq!(ime.disable(), ImeCursorAreaAction::ResetToOrigin);
}

#[test]
fn render_ime_preedit_mutations_only_dirty_on_actual_change() {
    let mut window = test_window_state_with_focus(42, true);
    window.render.compositor.dirty = false;

    // Empty preedit when inactive is a no-op (winit sends Preedit("", None) before Commit).
    assert!(!window.render.set_ime_preedit(String::new(), None));
    assert!(!window.render.compositor.dirty);
    assert!(!window.render.clear_ime_preedit());
    assert!(!window.render.compositor.dirty);

    // Non-empty preedit dirties once; identical updates are no-ops.
    assert!(
        window
            .render
            .set_ime_preedit("ni".to_string(), Some((2, 2)))
    );
    assert!(window.render.has_ime_preedit());
    assert!(window.render.compositor.dirty);
    window.render.compositor.dirty = false;
    assert!(
        !window
            .render
            .set_ime_preedit("ni".to_string(), Some((2, 2)))
    );
    assert!(!window.render.compositor.dirty);

    // Clearing active preedit marks dirty once and becomes a no-op thereafter.
    assert!(window.render.clear_ime_preedit());
    assert!(!window.render.has_ime_preedit());
    assert!(window.render.compositor.dirty);
    window.render.compositor.dirty = false;
    assert!(!window.render.clear_ime_preedit());
    assert!(!window.render.compositor.dirty);
}

#[test]
fn inline_ime_preedit_presentation_suppresses_transient_overlay_while_tracking_session() {
    let mut window = test_window_state_with_focus(42, true);
    assert_eq!(
        window.render.input_method.presentation(),
        ImePreeditPresentation::InlineLayout
    );

    assert!(
        window
            .render
            .set_ime_preedit("ben".to_string(), Some((3, 3)))
    );
    // Active composition still suppresses raw keystrokes and anchors the OS
    // candidate panel via `has_ime_preedit()`, while inline layout prevents
    // double-rendering a floating renderer overlay.
    assert!(window.render.has_ime_preedit());
    assert!(!window.render.draws_transient_preedit_overlay());
    assert!(
        window
            .render
            .input_method
            .transient_overlay_preedit()
            .is_none()
    );

    // Explicit fallback presentation re-enables transient overlay rendering.
    window
        .render
        .input_method
        .set_presentation(ImePreeditPresentation::TransientOverlay);
    assert!(window.render.draws_transient_preedit_overlay());
    assert_eq!(
        window
            .render
            .input_method
            .transient_overlay_preedit()
            .map(|p| p.text.as_str()),
        Some("ben")
    );

    assert!(window.render.clear_ime_preedit());
    assert!(!window.render.has_ime_preedit());
    assert!(!window.render.draws_transient_preedit_overlay());
}

#[test]
fn evaluator_ime_preedit_clear_survives_render_cursor_hide_and_stays_change_only() {
    let mut window = test_window_state_with_focus(42, true);

    // Repeated empty updates/clears before any composition emit nothing.
    assert!(
        !window
            .render
            .update_ime_preedit_for_evaluator(42, String::new(), None)
    );
    assert!(!window.render.clear_ime_preedit_for_evaluator());

    // Start composition on both render and evaluator tracks.
    assert!(
        window
            .render
            .set_ime_preedit("ni".to_string(), Some((2, 2)))
    );
    assert!(
        window
            .render
            .update_ime_preedit_for_evaluator(42, "ni".to_string(), Some((2, 2)))
    );
    // Identical update for the same frame is a no-op.
    assert!(
        !window
            .render
            .update_ime_preedit_for_evaluator(42, "ni".to_string(), Some((2, 2)))
    );
    // Same text/cursor after an intra-window focus change to a child frame
    // MUST still notify the evaluator for the new target frame.
    assert!(
        window
            .render
            .update_ime_preedit_for_evaluator(99, "ni".to_string(), Some((2, 2)))
    );

    // Simulate `sync_render_cursor` clearing render-side preedit when the
    // window temporarily hides its cursor.
    assert!(window.render.clear_ime_preedit());
    assert!(!window.render.has_ime_preedit());

    // Final empty Preedit("", None) must STILL notify the evaluator to remove
    // the inline overlay, and subsequent empty updates/clears stay no-ops.
    assert!(
        window
            .render
            .update_ime_preedit_for_evaluator(99, String::new(), None)
    );
    assert!(
        !window
            .render
            .update_ime_preedit_for_evaluator(99, String::new(), None)
    );
    assert!(!window.render.clear_ime_preedit_for_evaluator());

    // Same guarantee for Disabled / Commit / Focus-loss clear path.
    assert!(
        window
            .render
            .set_ime_preedit("hao".to_string(), Some((3, 3)))
    );
    assert!(
        window
            .render
            .update_ime_preedit_for_evaluator(42, "hao".to_string(), Some((3, 3)))
    );
    assert!(window.render.clear_ime_preedit());
    assert!(window.render.clear_ime_preedit_for_evaluator());
    assert!(!window.render.clear_ime_preedit_for_evaluator());
}

#[test]
fn initial_window_presentation_policy_decisions_cover_all_visibilities() {
    // MapAtCreate (Linux/Windows): passes requested visibility at create time,
    // and only miniaturizes post-create when iconified.
    let map = InitialWindowPresentationPolicy::MapAtCreate;
    assert!(map.create_visible(WindowVisibility::Visible));
    assert!(map.create_visible(WindowVisibility::Iconified));
    assert!(!map.create_visible(WindowVisibility::Invisible));
    assert_eq!(
        map.post_configure_reveal(WindowVisibility::Visible),
        InitialRevealAction::AlreadyMapped { iconify: false }
    );
    assert_eq!(
        map.post_configure_reveal(WindowVisibility::Iconified),
        InitialRevealAction::AlreadyMapped { iconify: true }
    );
    assert_eq!(
        map.post_configure_reveal(WindowVisibility::Invisible),
        InitialRevealAction::AlreadyMapped { iconify: false }
    );

    // ConfigureHiddenThenReveal (macOS): always creates hidden, then reveals
    // only after initial size, chrome, appearance, and background are applied.
    let deferred = InitialWindowPresentationPolicy::ConfigureHiddenThenReveal;
    assert!(!deferred.create_visible(WindowVisibility::Visible));
    assert!(!deferred.create_visible(WindowVisibility::Iconified));
    assert!(!deferred.create_visible(WindowVisibility::Invisible));
    assert_eq!(
        deferred.post_configure_reveal(WindowVisibility::Visible),
        InitialRevealAction::ShowVisible
    );
    assert_eq!(
        deferred.post_configure_reveal(WindowVisibility::Iconified),
        InitialRevealAction::ShowIconified
    );
    assert_eq!(
        deferred.post_configure_reveal(WindowVisibility::Invisible),
        InitialRevealAction::KeepHidden
    );
}

#[test]
fn apply_initial_preparation_seeds_pending_chrome_hints_position_and_background() {
    let mut window = test_window_state_with_focus(0, false);
    let hints = GuiFrameGeometryHints {
        base_width: 16,
        base_height: 12,
        min_width: 160,
        min_height: 120,
        width_inc: 8,
        height_inc: 16,
    };
    let bg = Color::new(0.1, 0.2, 0.3, 1.0);
    let prep = crate::render_thread::startup::InitialWindowPreparation {
        size: crate::render_thread::startup::InitialWindowSize {
            width: 800,
            height: 600,
        },
        visibility: WindowVisibility::Iconified,
        decorated: false,
        override_redirect: false,
        window_identity: crate::window_identity::WindowIdentity::default(),
        title: Some("Startup Title".to_string()),
        position: Some(neomacs_display_protocol::WindowPlacement::at(120, 80)),
        geometry_hints: Some(hints),
        appearance: neomacs_display_protocol::NativeWindowAppearance::Dark,
        transparent_titlebar: Some(false),
        background: Some(bg),
    };

    window.apply_initial_preparation(&prep);

    assert_eq!(
        window.visibility.as_window_visibility(),
        WindowVisibility::Iconified
    );
    assert!(!window.chrome().decorations_enabled);
    assert_eq!(window.chrome().title, "Startup Title");
    assert_eq!(
        window.chrome().appearance,
        neomacs_display_protocol::NativeWindowAppearance::Dark
    );
    assert_eq!(window.chrome().transparent_titlebar, Some(false));
    assert_eq!(window.chrome().initial_background, Some(bg));
    assert_eq!(window.lifecycle.geometry_hints(), Some(hints));
    assert_eq!(
        window.pending_position(),
        Some(neomacs_display_protocol::WindowPlacement::at(120, 80))
    );
    assert_eq!(window.take_pending_position(), Some((120, 80)));
    assert_eq!(window.take_pending_position(), None);
}

#[test]
fn effective_chrome_background_folds_live_background_alpha_and_whole_frame_alpha() {
    let opaque = Color::new(0.2, 0.3, 0.4, 1.0);
    let initial = Color::new(0.1, 0.1, 0.1, 1.0);
    let mut live_frame = FrameGlyphBuffer::with_size(800.0, 600.0);
    live_frame.background = opaque;
    live_frame.background_alpha = 1.0;

    // Opaque live frame with default frame alpha remains fully opaque.
    assert_eq!(
        GuiFrameWindowState::effective_chrome_background(Some(&live_frame), Some(initial), 1.0),
        Some(opaque)
    );

    // Live frame with `alpha-background < 100` (`background.a == 1.0`,
    // `background_alpha == 0.85`), whole-frame `alpha == 100`, and blur off:
    // transitioning from translucent `initial_background` to the first live
    // frame must stay translucent (not snap to opaque `a == 1.0`).
    let initial_translucent = Color::new(0.2, 0.3, 0.4, 0.85);
    let pre_frame =
        GuiFrameWindowState::effective_chrome_background(None, Some(initial_translucent), 1.0)
            .unwrap();
    assert!((pre_frame.a - 0.85).abs() < 1e-6);

    live_frame.background_alpha = 0.85;
    let first_live = GuiFrameWindowState::effective_chrome_background(
        Some(&live_frame),
        Some(initial_translucent),
        1.0,
    )
    .unwrap();
    assert_eq!((first_live.r, first_live.g, first_live.b), (0.2, 0.3, 0.4));
    assert!((first_live.a - 0.85).abs() < 1e-6);

    // Combining both `alpha-background < 100` and whole-frame `alpha < 100`
    // multiplies their opacities.
    live_frame.background_alpha = 0.8;
    let combined =
        GuiFrameWindowState::effective_chrome_background(Some(&live_frame), None, 0.5).unwrap();
    assert!((combined.a - 0.4).abs() < 1e-6);

    // Whole-frame `alpha < 1.0` scales an opaque live frame below 1.0 so macOS
    // marks the NSWindow non-opaque.
    live_frame.background_alpha = 1.0;
    let scaled =
        GuiFrameWindowState::effective_chrome_background(Some(&live_frame), None, 0.8).unwrap();
    assert!((scaled.a - 0.8).abs() < 1e-6);

    // Before a frame arrives, `initial_background` is used and scaled by frame alpha.
    let initial_scaled =
        GuiFrameWindowState::effective_chrome_background(None, Some(initial), 0.75).unwrap();
    assert_eq!(
        (initial_scaled.r, initial_scaled.g, initial_scaled.b),
        (0.1, 0.1, 0.1)
    );
    assert!((initial_scaled.a - 0.75).abs() < 1e-6);

    // Whole-frame translucency with no background color still reports alpha < 1.0.
    let fallback = GuiFrameWindowState::effective_chrome_background(None, None, 0.5).unwrap();
    assert!((fallback.a - 0.5).abs() < 1e-6);

    // No background color and opaque frame alpha stays None (unchanged).
    assert_eq!(
        GuiFrameWindowState::effective_chrome_background(None, None, 1.0),
        None
    );
}

#[test]
fn set_visibility_returns_typed_outcomes_for_live_pending_and_unknown_frames() {
    let mut mgr = GuiFrameWindowManager::new();
    assert_eq!(
        mgr.set_visibility(999, WindowVisibility::Iconified),
        SetVisibilityOutcome::Unknown
    );

    mgr.request_create(
        77,
        800,
        600,
        "pending".to_string(),
        default_geometry_hints(),
        false,
        WindowVisibility::Visible,
    );
    assert_eq!(
        mgr.set_visibility(77, WindowVisibility::Iconified),
        SetVisibilityOutcome::PendingCreateUpdated
    );
    assert_eq!(
        mgr.pending_creates[0].visibility,
        WindowVisibility::Iconified
    );
}

/// A tool bar that comes or goes changes the size of the window before the
/// resize event tells. A frame drawn in between must find a surface of that
/// size: the renderer aborts on a target that its texture does not match.
#[test]
fn a_frame_is_drawn_on_a_surface_of_the_size_the_window_has() {
    let old = PhysicalSize::new(1200, 672);
    let new = PhysicalSize::new(1200, 632);
    let empty = PhysicalSize::new(1200, 0);
    for (sync, window, expected) in [
        (SurfaceConfigSync::Configured, old, None),
        (SurfaceConfigSync::Configured, new, Some(new)),
        (SurfaceConfigSync::NeedsConfigure, old, Some(old)),
        (SurfaceConfigSync::NeedsConfigure, new, Some(new)),
        (SurfaceConfigSync::Configured, empty, None),
        (SurfaceConfigSync::NeedsConfigure, empty, Some(old)),
    ] {
        assert_eq!(
            sync.size_before_draw(old, window),
            expected,
            "{sync:?} {window:?}"
        );
    }
}

/// GNU `note_mouse_highlight` asks `popup_activated`, whichever frame the
/// menu belongs to.
#[test]
fn an_open_menu_pauses_the_hover_of_every_frame() {
    let mut manager = GuiFrameWindowManager::new();
    for frame_id in [0x42, 0x43] {
        let mut window = test_window_state_with_focus(frame_id, false);
        window.render.set_mouse_pos((10.0, 10.0));
        manager.windows.insert(FrameKey::Adopted(frame_id), window);
    }
    let may_hover = |manager: &GuiFrameWindowManager| {
        [0x42, 0x43].map(|frame_id| {
            manager.windows[&FrameKey::Adopted(frame_id)]
                .render
                .pointer
                .may_hover()
        })
    };
    assert_eq!(may_hover(&manager), [true, true]);
    let menu = manager.pause_hover();
    assert_eq!(may_hover(&manager), [false, false]);
    drop(menu);
    assert_eq!(may_hover(&manager), [true, true]);
}
