use super::*;
use neomacs_display_protocol::{Color, DisplayFrameId, DisplayWindowId, frame_glyphs::CursorStyle};

fn make_frame(id: u64, parent: u64, x: f32, y: f32) -> FrameGlyphBuffer {
    let mut frame = FrameGlyphBuffer::with_size(160.0, 100.0);
    frame.set_frame_identity(
        DisplayFrameId::new(id),
        DisplayFrameId::new(parent),
        x,
        y,
        0,
        false,
        0.0,
        Color::BLACK,
        false,
        1.0,
    );
    frame
}

#[test]
fn ime_preedit_translates_the_owning_child_frame_baseline() {
    let root = make_frame(1, 0, 0.0, 0.0);
    let mut child = make_frame(2, 1, 30.0, 40.0);
    let style = CursorStyle::FilledBox;
    let window = DisplayWindowId::new(7);
    let id = neomacs_display_protocol::FaceId::new(20);
    let mut face = neomacs_display_protocol::Face::new(id);
    face.font_size = 28.0;
    child.faces.insert(id, face);
    child.set_draw_context(
        window,
        neomacs_display_protocol::frame_glyphs::GlyphRowRole::Text,
        None,
    );
    child.add_stretch(8.0, 10.0, 9.0, 28.0, Color::BLACK, id, false);
    child.add_cursor(window, 8.0, 10.0, 9.0, 28.0, style, Color::WHITE);
    let cursor = child.window_cursors.last_mut().unwrap();
    cursor.active = true;
    cursor.ascent = 21.0;
    let mut children = ChildFrameManager::new();
    children.set_root_frame(Some(&root));
    assert!(children.update_frame(child));

    let preedit = ImePreedit {
        text: "nihao".into(),
        cursor_range: None,
    };
    let target = CursorTarget {
        frame_id: 2,
        window_id: 7,
        x: 8.0,
        y: 12.0,
        width: 9.0,
        height: 28.0,
        style,
    };

    let overlay = frame_ime_preedit_overlay(
        Some(&preedit),
        Some(target.clone()),
        1,
        Some(&root),
        &children,
    )
    .unwrap();
    assert_eq!((overlay.x, overlay.y, overlay.baseline), (38.0, 52.0, 71.0));
    assert_eq!(overlay.face.unwrap().font_size, 28.0);

    let stale = CursorTarget {
        window_id: 8,
        ..target.clone()
    };
    assert!(
        frame_ime_preedit_overlay(Some(&preedit), Some(stale), 1, Some(&root), &children).is_none()
    );

    // A retained child whose font catalog generation lags behind the root is
    // skipped by `scene.rs`; preedit must skip it too so it neither renders
    // over a skipped child nor triggers repeated atlas resets.
    let mut newer_root = root.clone();
    newer_root.font_catalog_generation = newer_root.font_catalog_generation.next();
    assert!(
        frame_ime_preedit_overlay(
            Some(&preedit),
            Some(target),
            1,
            Some(&newer_root),
            &children,
        )
        .is_none()
    );
}
