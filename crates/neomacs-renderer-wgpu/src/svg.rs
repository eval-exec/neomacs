//! SVG measurement and rasterization through one cross-platform backend.
//!
//! Natural geometry and pixels must come from the same SVG implementation.
//! Otherwise a dimensionless document can be measured with one set of layout
//! rules and painted with another.

use resvg::{tiny_skia, usvg};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::io::Read;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use crate::image_cache::constrain_raster_extent;
use neomacs_display_protocol::{
    ImageColorContext, ImageFontContext, ImageIntrinsicExtent, ImageRealization, ImageRotation,
    ImageSizeSpec, ResolvedImageGeometry,
};

pub(crate) struct DecodedSvg {
    pub(crate) geometry: ResolvedImageGeometry,
    pub(crate) rgba: Vec<u8>,
}

/// Filesystem authority available while parsing an in-memory SVG.
///
/// The isolated variant deliberately has no ambient current-directory
/// fallback.  A base URI is an explicit capability originating in GNU's image
/// spec and is the only way relative raster references can reach the filesystem.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum SvgResourceContext {
    #[default]
    Isolated,
    /// Explicit filesystem path (e.g. a file-backed SVG or an `ENCODE_FILE`'d
    /// `:base-uri`), preserving non-UTF-8 OS path bytes on Unix.
    BasePath(PathBuf),
    BaseUri(String),
}

/// Whether an SVG is being inspected intrinsically or materialized for an
/// Emacs face.  The enum makes it impossible for the paint path to
/// accidentally use the dimension-query defaults, which resolve an unbound
/// SVG `currentColor` to black.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SvgColorMode {
    Intrinsic,
    Face(ImageColorContext),
}

struct LoadedSvg {
    tree: usvg::Tree,
    intrinsic: ImageIntrinsicExtent,
}

#[derive(Debug)]
struct RootGeometry {
    width: RootLength,
    height: RootLength,
    width_value_range: Option<Range<usize>>,
    height_value_range: Option<Range<usize>>,
    view_box: Option<(f64, f64)>,
    start_tag_insert_pos: usize,
    has_root_color: bool,
}

/// Keep font-relative dimensions distinct from unresolved viewport lengths.
/// An explicit `em` size establishes a viewport even for an empty document;
/// percentages still require the existing viewBox/content fallback policy.
#[derive(Clone, Copy, Debug)]
enum RootLength {
    Unspecified,
    Pixels(f64),
    FontRelative,
    Percentage,
}

impl RootLength {
    fn pixels(self) -> Option<f64> {
        match self {
            Self::Pixels(value) => Some(value),
            Self::Unspecified | Self::FontRelative | Self::Percentage => None,
        }
    }
}

const DEFAULT_DPI: f64 = 96.0;
pub(crate) const MAX_SVG_INPUT_SIZE: usize = 8 * 1024 * 1024;
const MAX_SVG_RASTER_BYTES: usize = 64 * 1024 * 1024;
const FALLBACK_VIEWPORT_SIZE: f32 = 0.001;

#[cfg(test)]
pub(crate) fn query_intrinsic_extent(data: &[u8]) -> Option<ImageIntrinsicExtent> {
    query_intrinsic_extent_with_font(data, &ImageFontContext::Standalone)
}

pub(crate) fn query_intrinsic_extent_with_font(
    data: &[u8],
    font: &ImageFontContext,
) -> Option<ImageIntrinsicExtent> {
    catch_unwind(AssertUnwindSafe(|| {
        load(
            data,
            &SvgResourceContext::Isolated,
            SvgColorMode::Intrinsic,
            font,
        )
        .map(|loaded| loaded.intrinsic)
    }))
    .ok()
    .flatten()
}

pub(crate) fn decode(
    data: &[u8],
    size: ImageSizeSpec,
    rotation: ImageRotation,
    realization: ImageRealization,
    colors: ImageColorContext,
    font: &ImageFontContext,
    resources: SvgResourceContext,
) -> Option<DecodedSvg> {
    catch_unwind(AssertUnwindSafe(|| {
        decode_inner(data, size, rotation, realization, colors, font, &resources)
    }))
    .ok()
    .flatten()
}

fn decode_inner(
    data: &[u8],
    size: ImageSizeSpec,
    rotation: ImageRotation,
    realization: ImageRealization,
    colors: ImageColorContext,
    font: &ImageFontContext,
    resources: &SvgResourceContext,
) -> Option<DecodedSvg> {
    let loaded = load(data, resources, SvgColorMode::Face(colors), font)?;
    // A vector document rasterizes straight to the requested size, so GNU's
    // `compute_image_size` is applied against its natural extent here rather
    // than by resampling afterwards.
    let geometry = realization.resolve_geometry(size, loaded.intrinsic, ImageRotation::None);
    // Match GNU `scale_image_size`: ceil so fractional device scales never
    // discard a partial SVG pixel. Constrain once more to the GPU limit.
    let geometry = geometry.with_raster(constrain_raster_extent(geometry.raster()));
    let (raster_width, raster_height) = geometry.raster().dimensions();
    let raster_bytes = (raster_width as usize)
        .checked_mul(raster_height as usize)?
        .checked_mul(4)?;
    if raster_bytes > MAX_SVG_RASTER_BYTES {
        return None;
    }

    let mut pixmap = tiny_skia::Pixmap::new(raster_width, raster_height)?;
    // Paint in output coordinates before applying the document's viewBox.
    // This matches GNU's outer SVG wrapper, including for negative origins.
    let [red, green, blue, alpha] = colors.background_rgba8();
    pixmap.fill(tiny_skia::Color::from_rgba8(red, green, blue, alpha));
    // Render in the document's measured coordinate space, then scale that
    // complete space into the constrained output. This keeps dimensionless
    // documents and GNU's generated outer-viewBox behavior coherent.
    let (natural_width, natural_height) = loaded.intrinsic.dimensions();
    let transform = tiny_skia::Transform::from_scale(
        raster_width as f32 / natural_width as f32,
        raster_height as f32 / natural_height as f32,
    );
    resvg::render(&loaded.tree, transform, &mut pixmap.as_mut());
    let rgba = pixmap.take_demultiplied();
    if rgba.len() != raster_bytes {
        return None;
    }

    // Rotate after painting, matching GNU's order (size, then turn).
    let rgba = match rotation {
        ImageRotation::None => rgba,
        turn => {
            let source = image::RgbaImage::from_raw(raster_width, raster_height, rgba)?;
            let turned = match turn {
                ImageRotation::Quarter => image::imageops::rotate90(&source),
                ImageRotation::Half => image::imageops::rotate180(&source),
                ImageRotation::ThreeQuarter => image::imageops::rotate270(&source),
                ImageRotation::None => unreachable!("handled above"),
            };
            turned.into_raw()
        }
    };
    Some(DecodedSvg {
        geometry: geometry.oriented(rotation),
        rgba,
    })
}

fn load(
    data: &[u8],
    resources: &SvgResourceContext,
    color_mode: SvgColorMode,
    font: &ImageFontContext,
) -> Option<LoadedSvg> {
    let data = bounded_svg_data(data)?;
    let mut geometry = root_geometry(data.as_ref())?;
    if matches!(geometry.width, RootLength::FontRelative)
        || matches!(geometry.height, RootLength::FontRelative)
    {
        // Let the SVG backend resolve the document's effective root font,
        // including author CSS, before a viewBox or ink fallback is selected.
        let options = svg_options(&geometry, resources, font);
        let tree = usvg::Tree::from_data(data.as_ref(), &options).ok()?;
        if matches!(geometry.width, RootLength::FontRelative) {
            geometry.width = RootLength::Pixels(f64::from(tree.size().width()));
        }
        if matches!(geometry.height, RootLength::FontRelative) {
            geometry.height = RootLength::Pixels(f64::from(tree.size().height()));
        }
    }
    if let Some(intrinsic) = geometry.view_box_dimensions() {
        return load_with_dimensions(data, geometry, intrinsic, resources, color_mode, font);
    }
    if let (Some(natural_width), Some(natural_height)) =
        (geometry.width.pixels(), geometry.height.pixels())
        && let Some(intrinsic) = ImageIntrinsicExtent::new(natural_width, natural_height)
    {
        return load_with_dimensions(data, geometry, intrinsic, resources, color_mode, font);
    }

    // A dimensionless SVG has no viewport in GNU/librsvg. Relative child
    // lengths therefore cannot establish its natural size. Measure absolute
    // content first, then give the original document that measured viewport
    // so percentages (typically a 100% background) paint correctly.
    let measurement_data = suppress_unresolved_percentages(data.as_ref())?;
    let options = svg_options(&geometry, resources, font);
    let measurement_tree = usvg::Tree::from_data(measurement_data.as_ref(), &options).ok()?;
    let intrinsic = fallback_dimensions(&measurement_tree)?;
    load_with_dimensions(data, geometry, intrinsic, resources, color_mode, font)
}

fn load_with_dimensions(
    data: Cow<'_, [u8]>,
    geometry: RootGeometry,
    intrinsic: ImageIntrinsicExtent,
    resources: &SvgResourceContext,
    color_mode: SvgColorMode,
    font: &ImageFontContext,
) -> Option<LoadedSvg> {
    let data = inject_root_foreground(data, &geometry, color_mode);
    let (natural_width, natural_height) = intrinsic.dimensions();
    let (data, geometry) = normalize_root_dimensions(data, geometry, natural_width, natural_height);
    let options = svg_options(&geometry, resources, font);
    let tree = usvg::Tree::from_data(data.as_ref(), &options).ok()?;
    Some(LoadedSvg { tree, intrinsic })
}

/// Supply a face foreground for currentColor without overriding an author color.
fn inject_root_foreground<'a>(
    data: Cow<'a, [u8]>,
    geometry: &RootGeometry,
    color_mode: SvgColorMode,
) -> Cow<'a, [u8]> {
    let SvgColorMode::Face(colors) = color_mode else {
        return data;
    };
    let mut painted = data.into_owned();
    if !geometry.has_root_color {
        let color = format!(" color=\"#{:06x}\"", colors.foreground().rgb24());
        painted.splice(
            geometry.start_tag_insert_pos..geometry.start_tag_insert_pos,
            color.bytes(),
        );
    }
    Cow::Owned(painted)
}

/// The document bytes a decode may see: UTF-8-bounded and size-bounded,
/// gunzipped when the source is compressed.
pub(crate) fn bounded_svg_data(data: &[u8]) -> Option<Cow<'_, [u8]>> {
    if data.len() > MAX_SVG_INPUT_SIZE {
        return None;
    }
    if !data.starts_with(&[0x1f, 0x8b]) {
        return Some(Cow::Borrowed(data));
    }

    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(data)
        .take((MAX_SVG_INPUT_SIZE + 1) as u64)
        .read_to_end(&mut decoded)
        .ok()?;
    (decoded.len() <= MAX_SVG_INPUT_SIZE).then_some(Cow::Owned(decoded))
}

fn normalize_root_dimensions(
    data: Cow<'_, [u8]>,
    mut geometry: RootGeometry,
    width: f64,
    height: f64,
) -> (Cow<'_, [u8]>, RootGeometry) {
    // Normalize both root dimensions so usvg constructs the same viewport that
    // NeoMacs exposes as the image's natural layout size. In particular, usvg
    // otherwise defaults a missing root dimension to 100% of the viewBox.
    let mut replacements = Vec::with_capacity(3);
    let mut missing = String::new();
    let width_text = format!("{width}px");
    let height_text = format!("{height}px");
    if let Some(range) = geometry.width_value_range.clone() {
        replacements.push((range, width_text));
    } else {
        missing.push_str(&format!(" width=\"{width_text}\""));
    }
    if let Some(range) = geometry.height_value_range.clone() {
        replacements.push((range, height_text));
    } else {
        missing.push_str(&format!(" height=\"{height_text}\""));
    }
    if !missing.is_empty() {
        replacements.push((
            geometry.start_tag_insert_pos..geometry.start_tag_insert_pos,
            missing,
        ));
    }

    let mut normalized = data.into_owned();
    replacements.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, replacement) in replacements {
        normalized.splice(range, replacement.bytes());
    }
    geometry.width = RootLength::Pixels(width);
    geometry.height = RootLength::Pixels(height);
    geometry.width_value_range = None;
    geometry.height_value_range = None;
    (Cow::Owned(normalized), geometry)
}

fn suppress_unresolved_percentages(data: &[u8]) -> Option<Cow<'_, [u8]>> {
    let text = std::str::from_utf8(data).ok()?;
    let document = usvg::roxmltree::Document::parse(text).ok()?;
    let root = document.root_element();
    let mut ranges = Vec::new();
    for node in root
        .descendants()
        .filter(|node| node.is_element() && *node != root)
    {
        for attribute in node.attributes() {
            // The temporary viewport is deliberately tiny. Remove only
            // percentages that resolve against it; objectBoundingBox values
            // and locally resolved viewports must remain intact.
            if attribute.name() == "style" {
                let range = attribute.range_value();
                collect_inline_css_percentage_ranges(
                    &text[range.clone()],
                    range.start,
                    node,
                    &mut ranges,
                );
            } else if percentage_reference(node, attribute.name())
                == Some(PercentageReference::UnresolvedViewport)
                && svgtypes::Length::from_str(attribute.value())
                    .is_ok_and(|length| length.unit == svgtypes::LengthUnit::Percent)
            {
                ranges.push(attribute.range_value());
            }
        }
        if node.is_element() && node.tag_name().name() == "style" {
            for child in node.children().filter(|child| child.is_text()) {
                let range = child.range();
                collect_stylesheet_percentage_ranges(
                    &text[range.clone()],
                    range.start,
                    root,
                    &mut ranges,
                );
            }
        }
    }
    if ranges.is_empty() {
        return Some(Cow::Borrowed(data));
    }

    ranges.sort_by_key(|range| std::cmp::Reverse(range.start));
    ranges.dedup();
    let mut measurement = data.to_vec();
    for range in ranges {
        measurement.splice(range, b"0".iter().copied());
    }
    Some(Cow::Owned(measurement))
}

fn collect_inline_css_percentage_ranges(
    css: &str,
    source_offset: usize,
    node: usvg::roxmltree::Node<'_, '_>,
    ranges: &mut Vec<Range<usize>>,
) {
    collect_css_declaration_ranges(
        css,
        source_offset,
        simplecss::DeclarationTokenizer::from(css),
        |name| percentage_reference(node, name) == Some(PercentageReference::UnresolvedViewport),
        ranges,
    );
}

fn collect_stylesheet_percentage_ranges(
    css: &str,
    source_offset: usize,
    root: usvg::roxmltree::Node<'_, '_>,
    ranges: &mut Vec<Range<usize>>,
) {
    for rule in simplecss::StyleSheet::parse(css).rules {
        let matching_nodes: Vec<_> = root
            .descendants()
            .filter(|node| node.is_element() && *node != root)
            .filter(|node| rule.selector.matches(&XmlNode(*node)))
            .collect();
        collect_css_declaration_ranges(
            css,
            source_offset,
            rule.declarations.into_iter(),
            |name| {
                let mut references = matching_nodes
                    .iter()
                    .filter_map(|node| percentage_reference(*node, name))
                    .peekable();
                references.peek().is_some()
                    && references
                        .all(|reference| reference == PercentageReference::UnresolvedViewport)
            },
            ranges,
        );
    }
}

fn collect_css_declaration_ranges<'a>(
    css: &'a str,
    source_offset: usize,
    declarations: impl Iterator<Item = simplecss::Declaration<'a>>,
    should_suppress: impl Fn(&str) -> bool,
    ranges: &mut Vec<Range<usize>>,
) {
    let css_start = css.as_ptr() as usize;
    for declaration in declarations {
        if !should_suppress(declaration.name)
            || !svgtypes::Length::from_str(declaration.value)
                .is_ok_and(|length| length.unit == svgtypes::LengthUnit::Percent)
        {
            continue;
        }
        let Some(relative_start) = (declaration.value.as_ptr() as usize).checked_sub(css_start)
        else {
            continue;
        };
        if relative_start + declaration.value.len() > css.len() {
            continue;
        }
        let start = source_offset + relative_start;
        ranges.push(start..start + declaration.value.len());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PercentageReference {
    UnresolvedViewport,
    ResolvedViewport,
    ObjectBoundingBox,
}

#[derive(Clone, Copy)]
enum ViewportBasis {
    Horizontal,
    Vertical,
    Both,
}

#[derive(Clone, Copy)]
enum CoordinateUnits {
    UserSpaceOnUse,
    ObjectBoundingBox,
}

fn percentage_reference(
    node: usvg::roxmltree::Node<'_, '_>,
    name: &str,
) -> Option<PercentageReference> {
    use CoordinateUnits::{ObjectBoundingBox as ObjectUnits, UserSpaceOnUse};
    use PercentageReference::ObjectBoundingBox;

    let element = node.tag_name().name();
    let property = name.to_ascii_lowercase();
    let basis = percentage_basis(property.as_str())?;
    let geometry_reference = || {
        if uses_object_bounding_box_coordinates(node) {
            ObjectBoundingBox
        } else {
            viewport_reference(node, basis)
        }
    };

    match (element, property.as_str()) {
        (_, "stroke-width" | "stroke-dashoffset") => Some(geometry_reference()),
        ("rect", "x" | "y" | "width" | "height" | "rx" | "ry")
        | ("image" | "use" | "svg" | "foreignObject", "x" | "y" | "width" | "height")
        | ("circle", "cx" | "cy" | "r")
        | ("ellipse", "cx" | "cy" | "rx" | "ry")
        | ("line", "x1" | "y1" | "x2" | "y2")
        | ("text" | "tspan", "x" | "y" | "dx" | "dy") => Some(geometry_reference()),
        ("filter", "x" | "y" | "width" | "height") => {
            Some(units_reference(node, "filterUnits", ObjectUnits, basis))
        }
        ("mask", "x" | "y" | "width" | "height") => {
            Some(units_reference(node, "maskUnits", ObjectUnits, basis))
        }
        ("pattern", "x" | "y" | "width" | "height") => {
            Some(units_reference(node, "patternUnits", ObjectUnits, basis))
        }
        ("linearGradient", "x1" | "y1" | "x2" | "y2")
        | ("radialGradient", "cx" | "cy" | "r" | "fx" | "fy" | "fr") => {
            Some(units_reference(node, "gradientUnits", ObjectUnits, basis))
        }
        (element, "x" | "y" | "width" | "height") if element.starts_with("fe") => {
            let filter = node
                .ancestors()
                .find(|ancestor| ancestor.has_tag_name("filter"));
            Some(filter.map_or_else(
                || viewport_reference(node, basis),
                |filter| units_reference(filter, "primitiveUnits", UserSpaceOnUse, basis),
            ))
        }
        _ => None,
    }
}

fn percentage_basis(name: &str) -> Option<ViewportBasis> {
    match name {
        "x" | "x1" | "x2" | "width" | "cx" | "rx" | "fx" | "dx" => Some(ViewportBasis::Horizontal),
        "y" | "y1" | "y2" | "height" | "cy" | "ry" | "fy" | "dy" => Some(ViewportBasis::Vertical),
        "r" | "fr" | "stroke-width" | "stroke-dashoffset" => Some(ViewportBasis::Both),
        _ => None,
    }
}

fn viewport_reference(
    node: usvg::roxmltree::Node<'_, '_>,
    basis: ViewportBasis,
) -> PercentageReference {
    let resolved = match basis {
        ViewportBasis::Horizontal => containing_viewport_axis_is_resolved(node, "width"),
        ViewportBasis::Vertical => containing_viewport_axis_is_resolved(node, "height"),
        ViewportBasis::Both => {
            containing_viewport_axis_is_resolved(node, "width")
                && containing_viewport_axis_is_resolved(node, "height")
        }
    };
    if resolved {
        PercentageReference::ResolvedViewport
    } else {
        PercentageReference::UnresolvedViewport
    }
}

fn containing_viewport_axis_is_resolved(
    node: usvg::roxmltree::Node<'_, '_>,
    dimension: &str,
) -> bool {
    let mut ancestor = node.parent_element();
    while let Some(candidate) = ancestor {
        match candidate.tag_name().name() {
            "svg" => return svg_viewport_axis_is_resolved(candidate, dimension),
            // A symbol establishes a local viewport when instantiated by use.
            // Marker and pattern intentionally do not establish viewports.
            "symbol" => return true,
            _ => ancestor = candidate.parent_element(),
        }
    }
    false
}

fn svg_viewport_axis_is_resolved(svg: usvg::roxmltree::Node<'_, '_>, dimension: &str) -> bool {
    match svg
        .attribute(dimension)
        .and_then(|value| svgtypes::Length::from_str(value).ok())
    {
        Some(length) if length.unit == svgtypes::LengthUnit::Percent => {
            containing_viewport_axis_is_resolved(svg, dimension)
        }
        Some(length) => length.number.is_finite() && length.number > 0.0,
        None if svg.parent_element().is_some() => {
            // A nested SVG defaults to 100% of its containing viewport.
            containing_viewport_axis_is_resolved(svg, dimension)
        }
        None => false,
    }
}

fn units_reference(
    node: usvg::roxmltree::Node<'_, '_>,
    attribute: &str,
    default: CoordinateUnits,
    basis: ViewportBasis,
) -> PercentageReference {
    let units = match node.attribute(attribute) {
        Some("userSpaceOnUse") => CoordinateUnits::UserSpaceOnUse,
        Some("objectBoundingBox") => CoordinateUnits::ObjectBoundingBox,
        _ => default,
    };
    match units {
        CoordinateUnits::UserSpaceOnUse => viewport_reference(node, basis),
        CoordinateUnits::ObjectBoundingBox => PercentageReference::ObjectBoundingBox,
    }
}

fn uses_object_bounding_box_coordinates(node: usvg::roxmltree::Node<'_, '_>) -> bool {
    node.ancestors().any(|ancestor| {
        (ancestor.has_tag_name("mask")
            && ancestor.attribute("maskContentUnits") == Some("objectBoundingBox"))
            || (ancestor.has_tag_name("pattern")
                && ancestor.attribute("patternContentUnits") == Some("objectBoundingBox"))
            || (ancestor.has_tag_name("clipPath")
                && ancestor.attribute("clipPathUnits") == Some("objectBoundingBox"))
    })
}

struct XmlNode<'a, 'input: 'a>(usvg::roxmltree::Node<'a, 'input>);

impl simplecss::Element for XmlNode<'_, '_> {
    fn parent_element(&self) -> Option<Self> {
        self.0.parent_element().map(XmlNode)
    }

    fn prev_sibling_element(&self) -> Option<Self> {
        self.0.prev_sibling_element().map(XmlNode)
    }

    fn has_local_name(&self, local_name: &str) -> bool {
        self.0.tag_name().name() == local_name
    }

    fn attribute_matches(
        &self,
        local_name: &str,
        operator: simplecss::AttributeOperator<'_>,
    ) -> bool {
        self.0
            .attribute(local_name)
            .is_some_and(|value| operator.matches(value))
    }

    fn pseudo_class_matches(&self, class: simplecss::PseudoClass<'_>) -> bool {
        matches!(class, simplecss::PseudoClass::FirstChild)
            && self.0.prev_sibling_element().is_none()
    }
}

fn root_geometry(data: &[u8]) -> Option<RootGeometry> {
    let text = std::str::from_utf8(data).ok()?;
    let document = usvg::roxmltree::Document::parse(text).ok()?;
    let root = document.root_element();
    if root.tag_name().name() != "svg" {
        return None;
    }

    let width_attribute = root.attribute_node("width");
    let height_attribute = root.attribute_node("height");
    let width = root_length(width_attribute.map(|attribute| attribute.value()))?;
    let height = root_length(height_attribute.map(|attribute| attribute.value()))?;
    let view_box = root
        .attribute("viewBox")
        .and_then(|value| svgtypes::ViewBox::from_str(value).ok())
        .map(|view_box| (view_box.w, view_box.h));
    let start_tag_insert_pos = find_start_tag_insert_pos(data, root.range().start)?;

    Some(RootGeometry {
        width,
        height,
        width_value_range: width_attribute.map(|attribute| attribute.range_value()),
        height_value_range: height_attribute.map(|attribute| attribute.range_value()),
        view_box,
        start_tag_insert_pos,
        has_root_color: root.attribute("color").is_some(),
    })
}

fn find_start_tag_insert_pos(data: &[u8], start: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, byte) in data.get(start..)?.iter().copied().enumerate() {
        match (quote, byte) {
            (Some(expected), actual) if actual == expected => quote = None,
            (None, b'\'' | b'"') => quote = Some(byte),
            (None, b'>') => {
                let close = start + offset;
                return Some(if data.get(close.wrapping_sub(1)) == Some(&b'/') {
                    close - 1
                } else {
                    close
                });
            }
            _ => {}
        }
    }
    None
}

impl RootGeometry {
    fn view_box_dimensions(&self) -> Option<ImageIntrinsicExtent> {
        let (view_width, view_height) = self.view_box?;
        let dimensions = match (self.width.pixels(), self.height.pixels()) {
            (Some(width), Some(height)) if ImageIntrinsicExtent::new(width, height).is_some() => {
                (width, height)
            }
            (Some(width), _) if width.is_finite() && width > 0.0 => {
                (width, width * view_height / view_width)
            }
            (_, Some(height)) if height.is_finite() && height > 0.0 => {
                (height * view_width / view_height, height)
            }
            _ => (view_width, view_height),
        };
        ImageIntrinsicExtent::new(dimensions.0, dimensions.1)
    }
}

fn svg_options(
    geometry: &RootGeometry,
    resources: &SvgResourceContext,
    font: &ImageFontContext,
) -> usvg::Options<'static> {
    let defaults = usvg::Options::default();
    let default_size = if geometry.view_box.is_none()
        && (geometry.width.pixels().is_none() || geometry.height.pixels().is_none())
    {
        usvg::Size::from_wh(FALLBACK_VIEWPORT_SIZE, FALLBACK_VIEWPORT_SIZE).unwrap()
    } else {
        defaults.default_size
    };
    let mut options = usvg::Options {
        dpi: DEFAULT_DPI as f32,
        image_href_resolver: restricted_image_href_resolver(resources),
        default_size,
        // GNU image.c installs this same face rule before both intrinsic
        // measurement and rasterization. A stylesheet also preserves inline
        // author font declarations, unlike writing a root font-size attribute.
        style_sheet: font.face().map(|(pixel_size, family)| {
            let mut escaped_family = String::with_capacity(family.len());
            for character in family.chars() {
                match character {
                    '\\' | '"' => {
                        escaped_family.push('\\');
                        escaped_family.push(character);
                    }
                    character if character.is_control() => {
                        let _ = write!(escaped_family, "\\{:x} ", u32::from(character));
                    }
                    character => escaped_family.push(character),
                }
            }
            format!("svg{{font-family:\"{escaped_family}\";font-size:{pixel_size}px;}}")
        }),
        ..defaults
    };
    // The current native catalog publication's database. A font installed
    // while Neomacs runs reaches SVG text on the next render after the
    // monitor publishes it.
    neomacs_font_materializer::share_system_font_database(&mut options.fontdb);
    options
}

fn restricted_image_href_resolver(
    resources: &SvgResourceContext,
) -> usvg::ImageHrefResolver<'static> {
    let base_directory = match resources {
        SvgResourceContext::Isolated => None,
        SvgResourceContext::BasePath(path) => explicit_base_path(path),
        SvgResourceContext::BaseUri(uri) => explicit_base_directory(uri),
    };
    usvg::ImageHrefResolver {
        resolve_data: Box::new(resolve_embedded_image),
        resolve_string: Box::new(move |href, _| {
            resolve_relative_raster(href, base_directory.as_deref())
        }),
    }
}

/// Whether `bytes` begins with an RFC 3986 URI scheme prefix (`scheme://`),
/// distinguishing network URIs like `http://...` from local Unix filesystem
/// paths that merely contain `://` (e.g. `/tmp/a://b/`).
#[cfg(any(unix, test))]
fn has_uri_scheme_prefix_bytes(bytes: &[u8]) -> bool {
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    let scheme_end = bytes
        .iter()
        .position(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')))
        .unwrap_or(bytes.len());
    bytes.get(scheme_end..scheme_end + 3) == Some(b"://")
}

/// Strip a `file://` (or Windows slash-converted `file:\\`) prefix from a
/// non-Unix base URI path and reject any other URI scheme prefix (`scheme://`
/// or `scheme:\\`).
#[cfg(any(not(unix), test))]
fn strip_and_validate_non_unix_base_uri(raw: &str) -> Option<(&str, bool)> {
    let stripped = raw
        .strip_prefix("file://")
        .or_else(|| raw.strip_prefix("file:\\\\"))
        .unwrap_or(raw);
    let bytes = stripped.as_bytes();
    if let Some(&first) = bytes.first()
        && first.is_ascii_alphabetic()
    {
        let scheme_end = bytes
            .iter()
            .position(|&b| !(b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')))
            .unwrap_or(bytes.len());
        if matches!(
            bytes.get(scheme_end..scheme_end + 3),
            Some(b"://" | b":\\\\")
        ) {
            return None;
        }
    }
    let trailing = stripped.ends_with(['/', '\\']);
    Some((stripped, trailing))
}

fn canonicalize_base_directory(path: PathBuf, trailing_sep: bool) -> Option<PathBuf> {
    let directory = if path.is_dir() || trailing_sep {
        path
    } else {
        path.parent()?.to_path_buf()
    };
    directory.canonicalize().ok()
}

fn explicit_base_path(raw: &Path) -> Option<PathBuf> {
    #[cfg(unix)]
    let (path, trailing_sep) = {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = raw.as_os_str().as_bytes();
        let bytes = bytes.strip_prefix(b"file://").unwrap_or(bytes);
        // Never fetch network URIs such as `http://...`, while preserving
        // ordinary local paths that happen to contain `://` (e.g. `/tmp/a://b/`).
        if has_uri_scheme_prefix_bytes(bytes) {
            return None;
        }
        let trailing = bytes.ends_with(b"/") || bytes.ends_with(b"\\");
        (
            PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec())),
            trailing,
        )
    };
    #[cfg(not(unix))]
    let (path, trailing_sep) = {
        let s = raw.to_string_lossy();
        let (stripped, trailing) = strip_and_validate_non_unix_base_uri(&s)?;
        (PathBuf::from(stripped), trailing)
    };
    canonicalize_base_directory(path, trailing_sep)
}

fn explicit_base_directory(uri: &str) -> Option<PathBuf> {
    // Network base URIs are never fetched. `file://` and ordinary local paths
    // are the filesystem forms GNU packages use here.
    let path = PathBuf::from(uri.strip_prefix("file://").unwrap_or(uri));
    canonicalize_base_directory(path, uri.ends_with(['/', '\\']))
}

fn resolve_relative_raster(href: &str, base_directory: Option<&Path>) -> Option<usvg::ImageKind> {
    let base_directory = base_directory?;
    let relative = Path::new(href);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let candidate = base_directory.join(relative).canonicalize().ok()?;
    if !candidate.starts_with(base_directory) {
        return None;
    }
    let mut data = Vec::new();
    std::fs::File::open(candidate)
        .ok()?
        .take((MAX_SVG_INPUT_SIZE + 1) as u64)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() > MAX_SVG_INPUT_SIZE {
        return None;
    }
    validate_embedded_raster(&data)?;
    raster_image_from_magic(Arc::new(data))
}

pub(crate) fn resolve_embedded_image(
    mime: &str,
    data: Arc<Vec<u8>>,
    options: &usvg::Options<'_>,
) -> Option<usvg::ImageKind> {
    if data.len() > MAX_SVG_INPUT_SIZE {
        return None;
    }

    let raster = match mime {
        "image/jpg" | "image/jpeg" => Some(usvg::ImageKind::JPEG(Arc::clone(&data))),
        "image/png" => Some(usvg::ImageKind::PNG(Arc::clone(&data))),
        "image/gif" => Some(usvg::ImageKind::GIF(Arc::clone(&data))),
        "image/webp" => Some(usvg::ImageKind::WEBP(Arc::clone(&data))),
        "text/plain" => raster_image_from_magic(Arc::clone(&data)),
        _ => None,
    };
    if let Some(raster) = raster {
        validate_embedded_raster(&data)?;
        return Some(raster);
    }

    let data = bounded_svg_data(&data)?;
    usvg::Tree::from_data_nested(data.as_ref(), options)
        .ok()
        .map(usvg::ImageKind::SVG)
}

fn raster_image_from_magic(data: Arc<Vec<u8>>) -> Option<usvg::ImageKind> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(usvg::ImageKind::PNG(data))
    } else if data.starts_with(&[0xff, 0xd8]) {
        Some(usvg::ImageKind::JPEG(data))
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some(usvg::ImageKind::GIF(data))
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some(usvg::ImageKind::WEBP(data))
    } else {
        None
    }
}

fn validate_embedded_raster(data: &[u8]) -> Option<()> {
    let size = imagesize::blob_size(data).ok()?;
    let bytes = size.width.checked_mul(size.height)?.checked_mul(4)?;
    (size.width <= 4096 && size.height <= 4096 && bytes <= MAX_SVG_RASTER_BYTES).then_some(())
}

fn fallback_dimensions(tree: &usvg::Tree) -> Option<ImageIntrinsicExtent> {
    if tree.root().children().is_empty() {
        return None;
    }

    // GNU's fallback is the visible layer geometry in a viewport with no
    // intrinsic dimensions. Include a positive origin offset by using the
    // layer box's right/bottom edges, as the librsvg implementation did.
    let ink = tree.root().abs_layer_bounding_box();
    let width = f64::from(ink.right());
    let height = f64::from(ink.bottom());
    ImageIntrinsicExtent::new(width, height)
}

fn absolute_length_in_pixels(value: &str) -> Option<f64> {
    let length = svgtypes::Length::from_str(value).ok()?;
    let pixels = match length.unit {
        svgtypes::LengthUnit::None | svgtypes::LengthUnit::Px => length.number,
        svgtypes::LengthUnit::In => length.number * DEFAULT_DPI,
        svgtypes::LengthUnit::Cm => length.number * DEFAULT_DPI / 2.54,
        svgtypes::LengthUnit::Mm => length.number * DEFAULT_DPI / 25.4,
        svgtypes::LengthUnit::Pt => length.number * DEFAULT_DPI / 72.0,
        svgtypes::LengthUnit::Pc => length.number * DEFAULT_DPI / 6.0,
        _ => return None,
    };
    pixels.is_finite().then_some(pixels)
}

fn root_length(value: Option<&str>) -> Option<RootLength> {
    let Some(value) = value else {
        return Some(RootLength::Unspecified);
    };
    let length = svgtypes::Length::from_str(value).ok()?;
    if !length.number.is_finite() || length.number <= 0.0 {
        return None;
    }
    match length.unit {
        svgtypes::LengthUnit::Em | svgtypes::LengthUnit::Ex => Some(RootLength::FontRelative),
        svgtypes::LengthUnit::Percent => Some(RootLength::Percentage),
        _ => absolute_length_in_pixels(value).map(RootLength::Pixels),
    }
}

#[cfg(test)]
#[path = "svg/tests/svg_test.rs"]
mod tests;
