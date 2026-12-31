//! The image under a mouse position, and the `:map` of its hot spots.
//!
//! GNU puts the specification of the image under the mouse in a `posn`, and
//! replaces the area or the position in its second slot by the ID of the hot
//! spot that was hit (`make_lispy_position`, src/keyboard.c). `find_hot_spot`
//! and `on_hot_spot_p` (src/xdisp.c) search the map, for that and for
//! `lookup-image-map`.

use neomacs_display_protocol::displayed_object::{DisplayedObject, DisplayedObjectRef};
use neovm_value::symbol::plist_core;
use neovm_value::tagged::transport::SharedRoot;

use neovm_value::value::Value;

/// The specification of an image that a glyph row shows.
#[derive(Clone, Debug)]
pub struct ImageSpecRoot(SharedRoot);

impl DisplayedObject for ImageSpecRoot {
    fn is_same_object(&self, other: &dyn DisplayedObject) -> bool {
        let other: &dyn std::any::Any = other;
        other
            .downcast_ref::<Self>()
            .is_some_and(|other| self.0.is_same_object(&other.0))
    }
}

impl ImageSpecRoot {
    /// Root SPEC, the image that this thread's evaluator is displaying. `None`
    /// on a thread without a heap.
    pub fn of_displayed_image(spec: Value) -> Option<Self> {
        // SAFETY: the layout reads SPEC from a live text property, overlay or
        // mode line of the evaluator whose heap is installed on this thread,
        // and that owner keeps it reachable during this call.
        unsafe { SharedRoot::from_current_heap(spec) }
            .ok()
            .map(Self)
    }

    /// The specification that a row's glyph carries.
    pub fn of_glyph(object: &DisplayedObjectRef) -> Option<&Self> {
        object.downcast_ref()
    }

    pub(crate) fn root(&self) -> &SharedRoot {
        &self.0
    }
}

/// What the image under a mouse position adds to its `posn`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PosnImage {
    spec: Option<Value>,
    hot_spot: Option<Value>,
}

impl PosnImage {
    /// The image SPEC, with the mouse at PIXEL of it.
    pub(crate) fn at(spec: Value, pixel: ImagePixel) -> Self {
        let hot_spot = is_image(spec)
            .then(|| plist_core::plist_get(spec.cons_cdr(), &Value::symbol(":map")))
            .flatten()
            .and_then(|map| find_hot_spot(map, pixel))
            .map(|entry| entry.cons_cdr())
            .filter(|rest| rest.is_cons())
            .map(|rest| rest.cons_car());
        Self {
            spec: Some(spec),
            hot_spot,
        }
    }

    /// The eighth slot of the `posn`.
    pub fn object(self) -> Value {
        self.spec.unwrap_or(Value::NIL)
    }

    /// The second slot of the `posn`, which is AREA_OR_POSITION unless the
    /// mouse is on a hot spot.
    pub fn area_or(self, area_or_position: Value) -> Value {
        self.hot_spot.unwrap_or(area_or_position)
    }
}

/// `IMAGEP` (src/lisp.h).
fn is_image(object: Value) -> bool {
    object.is_cons() && object.cons_car().as_bare_symbol_name() == Some("image")
}

/// A pixel of an image, from its upper left corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImagePixel {
    x: i64,
    y: i64,
}

impl ImagePixel {
    /// GNU keeps the coordinates in a C `int` and clips them to its range.
    pub fn new(x: i64, y: i64) -> Self {
        let clip = |value: i64| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX));
        Self {
            x: clip(x),
            y: clip(y),
        }
    }

    fn of_cons(point: Value) -> Option<(i64, i64)> {
        if !point.is_cons() {
            return None;
        }
        Some((point.cons_car().as_fixnum()?, point.cons_cdr().as_fixnum()?))
    }
}

/// The first entry `(AREA ID PLIST)` of MAP with an area that PIXEL is in.
pub fn find_hot_spot(map: Value, pixel: ImagePixel) -> Option<Value> {
    let mut entries = map;
    let mut cycle = plist_core::SafeTailGuard::new(entries);
    while entries.is_cons() {
        let entry = entries.cons_car();
        if entry.is_cons()
            && HotSpotArea::parse(entry.cons_car()).is_some_and(|area| area.contains(pixel))
        {
            return Some(entry);
        }
        entries = entries.cons_cdr();
        if cycle.found_cycle_after_advance(entries) {
            return None;
        }
    }
    None
}

/// The shapes a hot spot may have.
#[derive(Clone, Copy, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
enum HotSpotShape {
    Rect,
    Circle,
    Poly,
}

/// The AREA of a hot spot.
enum HotSpotArea {
    /// `(rect . ((X0 . Y0) . (X1 . Y1)))`; both corners belong to it.
    Rect {
        upper_left: (i64, i64),
        lower_right: (i64, i64),
    },
    /// `(circle . ((X . Y) . RADIUS))`.
    Circle { center: (i64, i64), radius: f64 },
    /// `(poly . [X0 Y0 X1 Y1 ...])`, three corners or more.
    Polygon(Vec<(i64, i64)>),
}

impl HotSpotArea {
    fn parse(area: Value) -> Option<Self> {
        if !area.is_cons() {
            return None;
        }
        let (name, data) = (area.cons_car(), area.cons_cdr());
        let pair = || data.is_cons().then(|| (data.cons_car(), data.cons_cdr()));
        match name.as_bare_symbol_name()?.parse().ok()? {
            HotSpotShape::Rect => {
                let (upper_left, lower_right) = pair()?;
                Some(Self::Rect {
                    upper_left: ImagePixel::of_cons(upper_left)?,
                    lower_right: ImagePixel::of_cons(lower_right)?,
                })
            }
            HotSpotShape::Circle => {
                let (center, radius) = pair()?;
                Some(Self::Circle {
                    center: ImagePixel::of_cons(center)?,
                    radius: radius.as_number_f64()?,
                })
            }
            HotSpotShape::Poly => {
                let numbers = data.as_vector_data()?;
                if numbers.len() < 6 || numbers.len() % 2 != 0 {
                    return None;
                }
                // GNU stores each in a C `int`.
                let number = |index| Some(i64::from(numbers.at(index).as_fixnum()? as i32));
                (0..numbers.len())
                    .step_by(2)
                    .map(|index| Some((number(index)?, number(index + 1)?)))
                    .collect::<Option<_>>()
                    .map(Self::Polygon)
            }
        }
    }

    fn contains(&self, ImagePixel { x, y }: ImagePixel) -> bool {
        match self {
            Self::Rect {
                upper_left: (left, top),
                lower_right: (right, bottom),
            } => (*left..=*right).contains(&x) && (*top..=*bottom).contains(&y),
            Self::Circle { center, radius } => {
                let dx = center.0 as f64 - x as f64;
                let dy = center.1 as f64 - y as f64;
                dx * dx + dy * dy <= radius * radius
            }
            Self::Polygon(corners) => {
                // The sides that a line from the pixel down to infinity
                // crosses; an odd number of them means inside.
                let previous = corners.iter().cycle().skip(corners.len() - 1);
                let crossed = corners
                    .iter()
                    .zip(previous)
                    .filter(|&(&(x0, y0), &(x1, y1))| {
                        if (x0 >= x) == (x1 >= x) || (y > y0 && y > y1) {
                            return false;
                        }
                        let rise = i128::from(y1 - y0) * i128::from(x - x0);
                        i128::from(y) < i128::from(y0) + rise / i128::from(x1 - x0)
                    });
                crossed.count() % 2 == 1
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/image_map_test.rs"]
mod tests;
