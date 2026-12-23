use super::*;

fn parent_rect(x: f32, y: f32, width: f32, height: f32) -> ParentFrameRect {
    ParentFrameRect::new(x, y, width, height).unwrap()
}

fn root_rect(x: f32, y: f32, width: f32, height: f32) -> RootSurfaceRect {
    RootSurfaceRect::new(x, y, width, height).unwrap()
}

fn placement(
    id: u64,
    presentation: u64,
    parent: Option<u64>,
    rect: ParentFrameRect,
    z: i32,
) -> PresentedFramePlacement {
    PresentedFramePlacement::new(
        DisplayFrameId::new(id),
        PresentationId::new(presentation),
        parent.map(DisplayFrameId::new),
        rect,
        z,
    )
}

#[test]
fn parent_frame_rect_exposes_shared_typed_origin_and_size() {
    let rect = ParentFrameRect::new(-5.0, -7.0, 40.0, 30.0).unwrap();

    let origin: &crate::GeometryPoint<crate::ParentFrameSpace, crate::LogicalPixels> =
        rect.origin();
    let size: &crate::GeometrySize<crate::LogicalPixels> = rect.size();

    assert_eq!((origin.x(), origin.y()), (-5.0, -7.0));
    assert_eq!((size.width(), size.height()), (40.0, 30.0));
}

#[test]
fn place_child_preserves_immediate_parent_coordinates_and_composes_nested_ancestry_once() {
    let scene = PresentedFrameScene::from_placements([
        placement(1, 10, None, parent_rect(0.0, 0.0, 800.0, 600.0), 0),
        placement(2, 11, Some(1), parent_rect(120.0, 48.0, 300.0, 200.0), 2),
        placement(3, 12, Some(2), parent_rect(7.0, 9.0, 100.0, 80.0), 4),
    ])
    .unwrap();

    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(3),
            PresentationId::new(12),
        ))
        .unwrap();
    assert_eq!(placed.parent_relative(), parent_rect(7.0, 9.0, 100.0, 80.0));
    assert_eq!(placed.root(), DisplayFrameId::new(1));
    assert_eq!(placed.root_relative(), root_rect(127.0, 57.0, 100.0, 80.0));
    assert_eq!(
        placed.clip_in_root(),
        PresentedClip::Rect(root_rect(127.0, 57.0, 100.0, 80.0))
    );
    assert_eq!(placed.z_path(), &[0, 2, 4]);
}

#[test]
fn place_child_clips_to_each_ancestor_and_rejects_stale_missing_and_cycles() {
    let scene = PresentedFrameScene::from_placements([
        placement(1, 10, None, parent_rect(0.0, 0.0, 100.0, 100.0), 0),
        placement(2, 11, Some(1), parent_rect(80.0, 80.0, 50.0, 50.0), 1),
    ])
    .unwrap();
    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
        ))
        .unwrap();
    assert_eq!(placed.root_relative(), root_rect(80.0, 80.0, 50.0, 50.0));
    assert_eq!(
        placed.clip_in_root(),
        PresentedClip::Rect(root_rect(80.0, 80.0, 20.0, 20.0))
    );
    assert!(matches!(
        scene.place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(9)
        )),
        Err(PlaceChildError::StalePresentation { .. })
    ));
    assert_eq!(
        scene.place(PlaceChildQuery::new(
            DisplayFrameId::new(9),
            PresentationId::new(9)
        )),
        Err(PlaceChildError::MissingFrame(DisplayFrameId::new(9)))
    );
    assert!(matches!(
        PresentedFrameScene::from_placements([
            placement(1, 1, Some(2), parent_rect(0.0, 0.0, 10.0, 10.0), 0),
            placement(2, 2, Some(1), parent_rect(0.0, 0.0, 10.0, 10.0), 0),
        ]),
        Err(PlaceChildError::AncestryCycle(_))
    ));
}

#[test]
fn place_child_preserves_negative_parent_origin_and_clips_it_to_the_root() {
    let scene = PresentedFrameScene::from_placements([
        placement(1, 10, None, parent_rect(0.0, 0.0, 100.0, 100.0), 0),
        PresentedFramePlacement::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
            Some(DisplayFrameId::new(1)),
            ParentFrameRect::new(-5.0, -7.0, 40.0, 30.0).unwrap(),
            1,
        ),
    ])
    .unwrap();

    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
        ))
        .unwrap();

    assert_eq!(
        (placed.parent_relative().x(), placed.parent_relative().y()),
        (-5.0, -7.0)
    );
    assert_eq!(
        (placed.root_relative().x(), placed.root_relative().y()),
        (-5.0, -7.0)
    );
    assert_eq!(
        placed.clip_in_root(),
        PresentedClip::Rect(root_rect(0.0, 0.0, 35.0, 23.0))
    );
}

#[test]
fn scene_rejects_nonzero_root_origin() {
    let root = PresentedFramePlacement::new(
        DisplayFrameId::new(1),
        PresentationId::new(10),
        None,
        ParentFrameRect::new(-1.0, 0.0, 100.0, 100.0).unwrap(),
        0,
    );

    assert!(matches!(
        PresentedFrameScene::from_placements([root]),
        Err(PlaceChildError::InvalidRootOrigin(frame)) if frame == DisplayFrameId::new(1)
    ));
}

#[test]
fn parent_placement_deserialization_rejects_invalid_extents() {
    let invalid = r#"{"x":-1.0,"y":-2.0,"width":-3.0,"height":4.0}"#;

    assert!(serde_json::from_str::<ParentFrameRect>(invalid).is_err());
}

#[test]
fn place_child_reports_overflow_in_derived_root_coordinates() {
    let scene = PresentedFrameScene::from_placements([
        placement(1, 10, None, parent_rect(0.0, 0.0, 100.0, 100.0), 0),
        PresentedFramePlacement::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
            Some(DisplayFrameId::new(1)),
            ParentFrameRect::new(f32::MAX, 0.0, 10.0, 10.0).unwrap(),
            1,
        ),
        PresentedFramePlacement::new(
            DisplayFrameId::new(3),
            PresentationId::new(12),
            Some(DisplayFrameId::new(2)),
            ParentFrameRect::new(f32::MAX, 0.0, 10.0, 10.0).unwrap(),
            2,
        ),
    ])
    .unwrap();

    assert_eq!(
        scene.place(PlaceChildQuery::new(
            DisplayFrameId::new(3),
            PresentationId::new(12),
        )),
        Err(PlaceChildError::InvalidDerivedPlacement(
            DisplayFrameId::new(3)
        ))
    );
}

#[test]
fn fully_clipped_descendant_stays_empty_through_remaining_ancestry() {
    let scene = PresentedFrameScene::from_placements([
        placement(1, 10, None, parent_rect(0.0, 0.0, 100.0, 100.0), 0),
        placement(2, 11, Some(1), parent_rect(150.0, 0.0, 40.0, 40.0), 1),
        placement(3, 12, Some(2), parent_rect(0.0, 0.0, 20.0, 20.0), 2),
    ])
    .unwrap();

    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(3),
            PresentationId::new(12),
        ))
        .unwrap();
    assert_eq!(placed.clip_in_root(), PresentedClip::Empty);
}

#[test]
fn child_frame_origin_rejects_negative_and_non_finite_coordinates() {
    assert!(ChildFrameOrigin::new(0.0, 0.0).is_ok());
    assert!(ChildFrameOrigin::new(0.0, 34.0).is_ok());
    assert!(ChildFrameOrigin::new(-1.0, 0.0).is_err());
    assert!(ChildFrameOrigin::new(0.0, -0.5).is_err());
    assert!(ChildFrameOrigin::new(f32::NAN, 0.0).is_err());
    assert!(ChildFrameOrigin::new(0.0, f32::INFINITY).is_err());
    assert!(serde_json::from_str::<ChildFrameOrigin>(r#"{"x":0.0,"y":-1.0}"#).is_err());
    let valid: ChildFrameOrigin = serde_json::from_str(r#"{"x":0.0,"y":34.0}"#).unwrap();
    assert_eq!((valid.x(), valid.y()), (0.0, 34.0));
}

#[test]
fn place_child_translates_by_parent_child_origin_and_clips_below_external_bars() {
    let root = placement(1, 10, None, parent_rect(0.0, 0.0, 672.0, 646.0), 0)
        .with_child_origin(ChildFrameOrigin::new(0.0, 34.0).unwrap());
    let child = placement(2, 11, Some(1), parent_rect(236.0, 478.0, 200.0, 100.0), 1);
    let clipped_top = placement(3, 12, Some(1), parent_rect(20.0, -10.0, 100.0, 50.0), 2);
    let nested_parent = placement(4, 13, Some(1), parent_rect(10.0, 20.0, 300.0, 200.0), 3)
        .with_child_origin(ChildFrameOrigin::new(0.0, 12.0).unwrap());
    let grandchild = placement(5, 14, Some(4), parent_rect(5.0, 7.0, 80.0, 40.0), 4);

    let scene =
        PresentedFrameScene::from_placements([root, child, clipped_top, nested_parent, grandchild])
            .unwrap();

    // Root itself keeps its full surface clip (including its own external bars).
    let placed_root = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(1),
            PresentationId::new(10),
        ))
        .unwrap();
    assert_eq!(
        placed_root.root_relative(),
        root_rect(0.0, 0.0, 672.0, 646.0)
    );
    assert_eq!(
        placed_root.clip_in_root(),
        PresentedClip::Rect(root_rect(0.0, 0.0, 672.0, 646.0))
    );

    // Direct child at parent-native (236, 478) lands at root surface (236, 512).
    let placed_child = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
        ))
        .unwrap();
    assert_eq!(
        placed_child.parent_relative(),
        parent_rect(236.0, 478.0, 200.0, 100.0)
    );
    assert_eq!(
        placed_child.root_relative(),
        root_rect(236.0, 512.0, 200.0, 100.0)
    );
    assert_eq!(
        placed_child.clip_in_root(),
        PresentedClip::Rect(root_rect(236.0, 512.0, 200.0, 100.0))
    );

    // Negative child top (-10) shifts to y = 24 but clips to the parent's
    // native top (y = 34) so it cannot paint over parent external bars.
    let placed_clipped = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(3),
            PresentationId::new(12),
        ))
        .unwrap();
    assert_eq!(
        placed_clipped.root_relative(),
        root_rect(20.0, 24.0, 100.0, 50.0)
    );
    assert_eq!(
        placed_clipped.clip_in_root(),
        PresentedClip::Rect(root_rect(20.0, 34.0, 100.0, 40.0))
    );

    // Nested grandchild accumulates both root's (0, 34) and parent's (0, 12).
    let placed_grandchild = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(5),
            PresentationId::new(14),
        ))
        .unwrap();
    assert_eq!(
        placed_grandchild.root_relative(),
        root_rect(15.0, 73.0, 80.0, 40.0)
    );
    assert_eq!(
        placed_grandchild.clip_in_root(),
        PresentedClip::Rect(root_rect(15.0, 73.0, 80.0, 40.0))
    );
}

#[test]
fn place_child_yields_empty_clip_when_parent_external_bars_fill_surface() {
    let root = placement(1, 10, None, parent_rect(0.0, 0.0, 200.0, 34.0), 0)
        .with_child_origin(ChildFrameOrigin::new(0.0, 34.0).unwrap());
    let child = placement(2, 11, Some(1), parent_rect(0.0, 0.0, 100.0, 40.0), 1);
    let scene = PresentedFrameScene::from_placements([root, child]).unwrap();
    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
        ))
        .unwrap();
    assert_eq!(placed.root_relative(), root_rect(0.0, 34.0, 100.0, 40.0));
    assert_eq!(placed.clip_in_root(), PresentedClip::Empty);
}

#[test]
fn external_bar_insets_validate_all_four_edges_and_clip_descendants() {
    assert!(ExternalBarInsets::new(-1.0, 0.0, 0.0, 0.0).is_err());
    assert!(ExternalBarInsets::new(0.0, 0.0, -1.0, 0.0).is_err());
    assert!(ExternalBarInsets::new(0.0, 0.0, 0.0, f32::NAN).is_err());
    assert!(
        serde_json::from_str::<ExternalBarInsets>(
            r#"{"left":0.0,"top":34.0,"right":0.0,"bottom":-2.0}"#
        )
        .is_err()
    );

    let insets = ExternalBarInsets::new(24.0, 34.0, 16.0, 20.0).unwrap();
    let root = placement(1, 10, None, parent_rect(0.0, 0.0, 200.0, 150.0), 0)
        .with_external_bar_insets(insets);
    // Native box in root coords is x=[24..184] (w=160), y=[34..130] (h=96).
    let child = placement(2, 11, Some(1), parent_rect(-10.0, -5.0, 200.0, 120.0), 1);
    let scene = PresentedFrameScene::from_placements([root, child]).unwrap();
    let placed = scene
        .place(PlaceChildQuery::new(
            DisplayFrameId::new(2),
            PresentationId::new(11),
        ))
        .unwrap();
    assert_eq!(placed.root_relative(), root_rect(14.0, 29.0, 200.0, 120.0));
    assert_eq!(
        placed.clip_in_root(),
        PresentedClip::Rect(root_rect(24.0, 34.0, 160.0, 96.0))
    );
}
