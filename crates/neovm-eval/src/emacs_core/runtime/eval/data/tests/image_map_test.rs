use super::*;
use crate::emacs_core::Context;
use neomacs_display_protocol::frame_glyphs::GlyphRowRole;
use neomacs_display_protocol::glyph_matrix::GlyphRow;
use neomacs_display_protocol::{ImageMargins, RowImage, ShownImage};

fn row_image(spec: Value) -> RowImage {
    let spec = ImageSpecRoot::of_displayed_image(spec).expect("the evaluator's heap is installed");
    RowImage {
        margins: ImageMargins::default(),
        shown: Some(ShownImage {
            spec: DisplayedObjectRef::new(spec),
            width: 24.0,
            height: 40.0,
        }),
    }
}

/// Images that draw the same pixels may differ in their hot spots, so a row
/// keeps apart what is not the same Lisp object.
#[test]
fn a_row_shares_an_image_only_with_the_same_specification() {
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let [first, second] = [(); 2].map(|()| Value::list(vec![Value::symbol("image")]));
    let mut row = GlyphRow::new(GlyphRowRole::Text);
    let id = row.intern_image(row_image(first));
    assert_eq!(row.intern_image(row_image(first)), id);
    assert_ne!(row.intern_image(row_image(second)), id);

    let shown = row.image(id.unwrap()).unwrap().shown.as_ref().unwrap();
    let spec = ImageSpecRoot::of_glyph(&shown.spec).unwrap();
    assert!(
        spec.root()
            .is_same_object(&ImageSpecRoot::of_displayed_image(first).unwrap().0)
    );
}

#[test]
fn the_id_of_a_hot_spot_replaces_the_area() {
    let _eval = Context::new(crate::test_utils::unit_runtime());
    let corner = |x, y| Value::cons(Value::fixnum(x), Value::fixnum(y));
    let rect = Value::cons(
        Value::symbol("rect"),
        Value::cons(corner(0, 0), corner(6, 9)),
    );
    let with_map = |entry: Value| {
        Value::list(vec![
            Value::symbol("image"),
            Value::symbol(":map"),
            Value::list(vec![entry]),
        ])
    };
    let area = Value::symbol("mode-line");
    let named = with_map(Value::list(vec![rect, Value::symbol("spot")]));
    let on_spot = PosnImage::at(named, ImagePixel::new(6, 9));
    assert_eq!(on_spot.object(), named);
    assert_eq!(on_spot.area_or(area), Value::symbol("spot"));
    assert_eq!(
        PosnImage::at(named, ImagePixel::new(7, 9)).area_or(area),
        area
    );
    let unnamed = with_map(Value::list(vec![rect]));
    assert_eq!(
        PosnImage::at(unnamed, ImagePixel::new(0, 0)).area_or(area),
        area
    );
    assert_eq!(PosnImage::default().object(), Value::NIL);
}
