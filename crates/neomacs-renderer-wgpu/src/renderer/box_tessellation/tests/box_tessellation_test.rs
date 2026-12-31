use super::*;
use neomacs_display_protocol::FaceId;

fn boxed_face(line_width: i32) -> Face {
    let mut face = Face::new(FaceId::new(7));
    face.box_type = BoxType::Line;
    face.box_line_width = line_width.into();
    face
}

#[test]
fn text_starts_behind_the_left_line_of_its_box() {
    let scale = DeviceScale::new(2.0).unwrap();
    let line = GnuPixelUnit::on_host(scale).to_logical_px(3);
    // GNU takes the absolute value of the width of a vertical line.
    for face in [boxed_face(3), boxed_face(-3)] {
        for (edges, expected) in [
            (BoxVerticalEdges::Left, line),
            (BoxVerticalEdges::Both, line),
            (BoxVerticalEdges::Right, 0.0),
            (BoxVerticalEdges::Neither, 0.0),
        ] {
            assert_eq!(
                boxed_text_inset(Some(&face), edges, scale),
                expected,
                "{edges:?}"
            );
        }
    }
}

#[test]
fn text_without_a_box_is_not_moved() {
    let scale = DeviceScale::new(1.0).unwrap();
    let mut plain = boxed_face(3);
    plain.box_type = BoxType::None;
    for face in [Some(&plain), None] {
        assert_eq!(boxed_text_inset(face, BoxVerticalEdges::Both, scale), 0.0);
    }
}
