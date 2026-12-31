use crate::display_item::{
    DisplayItemLayout, DisplayLength, DisplayMediaReplacement, DisplayStretch, DisplayStretchWidth,
    DisplaySurfaceItem, DisplayXwidgetItem,
};
use crate::display_spec::{
    DisplayFringeLayout, DisplayImageSliceSpec, DisplaySpaceKey, parse_display_fringe_layout,
    parse_display_image_slice, parse_display_surface_layout, parse_display_xwidget_layout,
};
use crate::display_when::{DisplayWhenConditions, DisplayWhenLookup};
use neovm_core::emacs_core::Value;
use neovm_core::emacs_core::display_spec::{
    DisplayEval, DisplayMarginLocation, DisplayMediaSpecKind, DisplayMinWidthSpec,
    DisplayPropertySpecs, DisplaySpecKind, display_margin_spec, display_min_width_spec,
    display_spec_kind, display_spec_when_parts,
};
use neovm_core::emacs_core::emacs_char::EmacsChar;
use neovm_core::emacs_core::value::list_to_vec;
use std::ops::ControlFlow;

/// The frame on which a display spec is interpreted, independent of whether
/// an image decoder or display host happens to be available. GNU gates image
/// replacements on FRAME_WINDOW_P before consuming any source text (xdisp.c,
/// handle_single_display_spec). Keep that decision at classification time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayPropertyTarget {
    Graphical,
    Terminal,
}

impl DisplayPropertyTarget {
    pub(crate) fn for_window_system(window_system: bool) -> Self {
        if window_system {
            Self::Graphical
        } else {
            Self::Terminal
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayPropertyClassification {
    replacement: Option<DisplayReplacementProperty>,
    /// The single spec that produced `replacement` — GNU's `spec` argument to
    /// `handle_single_display_spec`, NOT the whole `display` value.
    ///
    /// They differ whenever the property is a list or vector of specs, or a
    /// `(when FORM . SPEC)` wrapper. Consumers that need the Lisp payload (the
    /// string to display, the image spec to resolve) must read it from HERE: they
    /// used to re-derive it from the top-level value, so a list-wrapped
    /// `("REPLACEMENT")` classified as a string replacement and then tried to
    /// display the LIST as that string, rendering the original text instead.
    replacement_spec: Value,
    modifiers: DisplayTextPropertyModifiers,
    min_width: Option<DisplayMinWidthSpec>,
    image_slice: Option<DisplayImageSliceSpec>,
}

impl Default for DisplayPropertyClassification {
    fn default() -> Self {
        Self {
            replacement: None,
            replacement_spec: Value::NIL,
            modifiers: DisplayTextPropertyModifiers::default(),
            min_width: None,
            image_slice: None,
        }
    }
}

impl DisplayPropertyClassification {
    pub(crate) fn replacement(&self) -> Option<&DisplayReplacementProperty> {
        self.replacement.as_ref()
    }

    /// The spec that produced the replacement — see [`Self::replacement_spec`].
    pub(crate) fn replacement_spec(&self) -> Value {
        self.replacement_spec
    }

    pub(crate) fn modifiers(&self) -> DisplayTextPropertyModifiers {
        self.modifiers
    }

    pub(crate) fn min_width(&self) -> Option<DisplayMinWidthSpec> {
        self.min_width
    }

    pub(crate) fn image_slice(&self) -> Option<DisplayImageSliceSpec> {
        self.image_slice
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        replacement: Option<DisplayReplacementProperty>,
        replacement_spec: Value,
        modifiers: DisplayTextPropertyModifiers,
    ) -> Self {
        Self {
            replacement,
            replacement_spec,
            modifiers,
            min_width: None,
            image_slice: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DisplayReplacementProperty {
    String,
    Stretch(ParsedDisplaySpace),
    Media(DisplayMediaReplacementProperty),
    /// `(left-fringe BITMAP FACE)` / `(right-fringe BITMAP FACE)`: GNU renders
    /// the bitmap in the fringe and shows nothing inline for the covered text
    /// (the spec REPLACES the text in the text area). The parsed layout carries
    /// the bitmap symbol + side + optional face so the row-render path can
    /// record a fringe descriptor on the row; the inline text stays suppressed
    /// (zero inline width), matching GNU's text-area output.
    Fringe(DisplayFringeLayout),
    /// A parsed marginal-area replacement.  Side and content survive
    /// classification as typed data, so later exhaustive matches cannot silently
    /// turn a valid GNU margin spec into an empty inline replacement.
    Margin(DisplayMarginReplacement),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayMarginSide {
    Left,
    Right,
}

impl DisplayMarginSide {
    pub(crate) fn glyph_area(self) -> neomacs_display_protocol::glyph_matrix::GlyphArea {
        match self {
            Self::Left => neomacs_display_protocol::glyph_matrix::GlyphArea::LeftMargin,
            Self::Right => neomacs_display_protocol::glyph_matrix::GlyphArea::RightMargin,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DisplayMarginContent {
    String(Value),
    Stretch {
        spec: Value,
        layout: ParsedDisplaySpace,
    },
    Media {
        spec: Value,
        replacement: DisplayMediaReplacementProperty,
        image_slice: Option<DisplayImageSliceSpec>,
    },
}

/// A parsed `(space ...)` replacement before it is bound to the source text.
///
/// GNU's `:width` and `:relative-width` share surface syntax but not a basis:
/// the former uses the canonical frame width while the latter measures the
/// first covered character.  Keeping that distinction in a closed enum stops
/// classification from flattening both into an `em` length.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ParsedDisplaySpace {
    pub(crate) width: ParsedDisplaySpaceWidth,
    pub(crate) height: Option<DisplayLength>,
    pub(crate) ascent: Option<DisplayLength>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ParsedDisplaySpaceWidth {
    Length(DisplayLength),
    RelativeToSource { factor: f32 },
    AlignTo(Value),
}

impl ParsedDisplaySpace {
    pub(crate) fn bind_source(&self, source: EmacsChar) -> DisplayStretch {
        let width = match &self.width {
            ParsedDisplaySpaceWidth::Length(length) => DisplayStretchWidth::Length(length.clone()),
            ParsedDisplaySpaceWidth::RelativeToSource { factor } => {
                DisplayStretchWidth::RelativeToSource {
                    factor: *factor,
                    source,
                }
            }
            ParsedDisplaySpaceWidth::AlignTo(value) => DisplayStretchWidth::AlignTo(*value),
        };
        DisplayStretch {
            width,
            height: self.height.clone(),
            ascent: self.ascent.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DisplayMarginReplacement {
    side: DisplayMarginSide,
    content: DisplayMarginContent,
}

impl DisplayMarginReplacement {
    pub(crate) fn side(&self) -> DisplayMarginSide {
        self.side
    }

    pub(crate) fn content(&self) -> &DisplayMarginContent {
        &self.content
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DisplayMediaReplacementProperty {
    Image,
    Video,
    Xwidget(DisplayMediaReplacement),
    Webkit,
    /// Shader surface by id: like Xwidget, the spec is self-contained (the id
    /// was allocated by `neomacs-surface-create`), so layout resolves it
    /// without a display-host round-trip.
    Surface(DisplayMediaReplacement),
    /// Declarative shader surface (`:shader` source, no id): resolved through
    /// the display host like Video, memoized by spec content.
    SurfaceSource,
}

impl DisplayMediaReplacementProperty {
    pub(crate) fn direct_replacement(&self) -> Option<DisplayMediaReplacement> {
        match self {
            Self::Xwidget(media) | Self::Surface(media) => Some(media.clone()),
            Self::Image | Self::Video | Self::Webkit | Self::SurfaceSource => None,
        }
    }

    pub(crate) fn accepts_media_replacement(&self, media: &DisplayMediaReplacement) -> bool {
        matches!(
            (self, &media.kind),
            (
                Self::Image,
                crate::display_item::DisplayMediaReplacementKind::Image { .. }
                    | crate::display_item::DisplayMediaReplacementKind::EmptyImageSlice
            ) | (
                Self::Video,
                crate::display_item::DisplayMediaReplacementKind::Video { .. }
            ) | (
                Self::Webkit,
                crate::display_item::DisplayMediaReplacementKind::Xwidget { .. }
            ) | (
                Self::SurfaceSource,
                crate::display_item::DisplayMediaReplacementKind::Surface { .. }
            )
        )
    }

    pub(crate) fn uses_xwidget_cursor_extents(&self) -> bool {
        matches!(self, Self::Xwidget(_))
    }

    pub(crate) fn media_fallback_placeholder(&self) -> Option<&'static str> {
        match self {
            Self::Image => Some("[img]"),
            Self::Video | Self::Webkit | Self::SurfaceSource => Some("     "),
            Self::Xwidget(_) | Self::Surface(_) => None,
        }
    }
}

pub(crate) type DisplayTextPropertyModifiers = DisplayItemLayout;

/// The object a `display` property was found on.  GNU stops at the first
/// element that replaces text of a STRING -- `position` would no longer
/// point into `object`. Buffer lists continue processing later clauses, but
/// `display_replaced == 0` keeps the first ordinary replacement in charge
/// (src/xdisp.c:6034-6040, 6055-6061, 6517).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DisplayPropertyObject {
    Buffer,
    LispString,
}

/// Classify a `display` property value into a typed replacement + text-property
/// modifiers, with the walk's evaluated `when` conditions and the object the
/// property came from; readers without an evaluation behind them pass
/// `DisplayWhenConditions::structural()`.
///
/// The SHAPE of the value (single spec / list of specs / vector of specs, minus a
/// `(disable-eval …)` wrapper) is decoded by `neovm_core`'s
/// [`DisplayPropertySpecs`] — GNU `handle_display_spec` — so this crate and the
/// interpreter cannot disagree about it. They did: this classifier had no VECTOR
/// arm, so `(put-text-property … 'display ["REPLACEMENT"])` rendered nothing.
///
/// String objects stop at their first replacing element. Buffer lists continue
/// processing later elements without transferring replacement ownership, like
/// GNU's `display_replaced` guard (xdisp.c:6517).
#[inline]
fn observe_display_spec_value<T>(value: Value, project: impl FnOnce() -> T) -> T {
    crate::cursor_source_dependencies::observe_heap_projection(value, project)
}

pub(crate) fn classify_display_property_at(
    value: Value,
    conditions: &DisplayWhenConditions,
    object: DisplayPropertyObject,
    target: DisplayPropertyTarget,
    at: DisplayWhenLookup,
) -> DisplayPropertyClassification {
    observe_display_spec_value(value, || {
        let mut result = DisplayPropertyClassification::default();
        let specs = DisplayPropertySpecs::of(value);
        specs.for_each(|spec| {
            let element =
                classify_single_display_spec(spec, value, conditions, specs.eval, target, at);
            if result.replacement.is_none() && element.replacement.is_some() {
                result.replacement = element.replacement;
                result.replacement_spec = element.replacement_spec;
            }
            merge_modifiers(&mut result.modifiers, element.modifiers);
            if let Some(min_width) = element.min_width {
                result.min_width = Some(min_width);
            }
            if element.image_slice.is_some() {
                result.image_slice = element.image_slice;
            }
            if result.replacement.is_some() && object == DisplayPropertyObject::LispString {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        // GNU suppresses inline modifiers once a replacement claims the text.
        if result.replacement.is_some() {
            result.modifiers = DisplayTextPropertyModifiers::default();
            result.min_width = None;
        }
        result
    })
}

/// [`classify_display_property_at`] for a spec shape with no walk behind it:
/// a `when` FORM is answered by any evaluated occurrence.
#[cfg(test)]
pub(crate) fn classify_display_property(
    value: Value,
    conditions: &DisplayWhenConditions,
    object: DisplayPropertyObject,
    target: DisplayPropertyTarget,
) -> DisplayPropertyClassification {
    classify_display_property_at(
        value,
        conditions,
        object,
        target,
        DisplayWhenLookup::AnyOccurrence,
    )
}

/// Non-replacing display modifiers preserved inside display replacement strings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct DisplayPropertyModifiersOnly {
    pub(crate) layout: DisplayTextPropertyModifiers,
    pub(crate) min_width: Option<DisplayMinWidthSpec>,
}

/// GNU ignores replacing display specs inside strings that themselves came from
/// a display property, while still honoring non-replacing modifiers.
pub(crate) fn classify_display_property_modifiers_only(
    value: Value,
    conditions: &DisplayWhenConditions,
    target: DisplayPropertyTarget,
    at: DisplayWhenLookup,
) -> DisplayPropertyModifiersOnly {
    observe_display_spec_value(value, || {
        let mut result = DisplayPropertyModifiersOnly::default();
        let specs = DisplayPropertySpecs::of(value);
        specs.for_each(|spec| {
            let element =
                classify_single_display_spec(spec, value, conditions, specs.eval, target, at);
            merge_modifiers(&mut result.layout, element.modifiers);
            if let Some(min_width) = element.min_width {
                result.min_width = Some(min_width);
            }
            ControlFlow::Continue(())
        });
        result
    })
}

/// Classify ONE display spec, matching GNU `handle_single_display_spec`'s arms.
///
/// The head taxonomy is `neovm_core`'s [`display_spec_kind`], so the arms are
/// exhaustive: a spec kind this crate forgets to render is a compile error rather
/// than a display property that silently does nothing.
///
/// `property` is the whole `display` value VALUE belongs to: a clause the
/// walk takes by the structural rule is recorded with it, so the site can be
/// evaluated after the walk with every earlier clause in view. `eval` is that
/// value's policy (GNU's `enable_eval_p`).
pub(crate) fn classify_single_display_spec(
    value: Value,
    property: Value,
    conditions: &DisplayWhenConditions,
    eval: DisplayEval,
    target: DisplayPropertyTarget,
    at: DisplayWhenLookup,
) -> DisplayPropertyClassification {
    // GNU unwraps WHEN exactly once (xdisp.c:6130-6164), then proceeds
    // to the ordinary spec arms. A nested WHEN is not another clause.
    let value = if matches!(display_spec_kind(value, eval), DisplaySpecKind::When) {
        match display_spec_when_parts(value) {
            Some((form, spec))
                if (eval == DisplayEval::Enabled || form.is_t())
                    && conditions.holds(form, at, property) =>
            {
                spec
            }
            _ => return DisplayPropertyClassification::default(),
        }
    } else {
        value
    };
    classify_resolved_display_spec(value, eval, target)
}

/// Classify a spec after its optional WHEN has already been consumed.
/// The evaluator uses this entry point so it cannot unwrap a second WHEN.
///
/// `eval` decides whether the neomacs media heads are display specs at all
/// (see [`DisplayEval`]): every media replacement the resolver later opens
/// comes out of this classification, including a `((margin …) …)` content.
pub(crate) fn classify_resolved_display_spec(
    value: Value,
    eval: DisplayEval,
    target: DisplayPropertyTarget,
) -> DisplayPropertyClassification {
    let kind = display_spec_kind(value, eval);
    if matches!(kind, DisplaySpecKind::Margin) {
        return classify_margin_display_spec(value, eval, target);
    }

    // An unsupported graphical replacement is not a failed image load: it
    // must leave source characters (including newlines) available to the walk.
    // Do this for each spec, before choosing the first replacement in a list.
    match (target, kind) {
        (
            DisplayPropertyTarget::Terminal,
            DisplaySpecKind::Image | DisplaySpecKind::Xwidget | DisplaySpecKind::Media(_),
        ) => return DisplayPropertyClassification::default(),
        (DisplayPropertyTarget::Graphical, _) | (DisplayPropertyTarget::Terminal, _) => {}
    }
    let replacement = match kind {
        DisplaySpecKind::Text => Some(DisplayReplacementProperty::String),
        DisplaySpecKind::Space => {
            parse_display_space(value).map(DisplayReplacementProperty::Stretch)
        }
        DisplaySpecKind::Image => {
            if !neovm_core::emacs_core::image::is_image_spec(&value) {
                return DisplayPropertyClassification::default();
            }
            Some(DisplayReplacementProperty::Media(
                DisplayMediaReplacementProperty::Image,
            ))
        }
        DisplaySpecKind::Media(DisplayMediaSpecKind::Video) => Some(
            DisplayReplacementProperty::Media(DisplayMediaReplacementProperty::Video),
        ),
        DisplaySpecKind::Media(DisplayMediaSpecKind::Webkit) => Some(
            DisplayReplacementProperty::Media(DisplayMediaReplacementProperty::Webkit),
        ),
        DisplaySpecKind::Media(DisplayMediaSpecKind::Surface) => {
            // `:id` form resolves directly; the declarative `:shader` form is a
            // marker resolved through the display host (like Video).
            parse_display_surface_layout(&value)
                .map(|layout| {
                    DisplayReplacementProperty::Media(DisplayMediaReplacementProperty::Surface(
                        DisplayMediaReplacement::surface(DisplaySurfaceItem {
                            surface_id: layout.surface_id.min(i32::MAX as u32) as i32,
                            width: layout.width,
                            height: layout.height,
                        }),
                    ))
                })
                .or(Some(DisplayReplacementProperty::Media(
                    DisplayMediaReplacementProperty::SurfaceSource,
                )))
        }
        DisplaySpecKind::Xwidget => parse_display_xwidget_layout(&value).map(|layout| {
            DisplayReplacementProperty::Media(DisplayMediaReplacementProperty::Xwidget(
                DisplayMediaReplacement::xwidget(DisplayXwidgetItem {
                    xwidget_id: layout.xwidget_id,
                    webview_id: layout.webview_id,
                    width: layout.width,
                    height: layout.height,
                }),
            ))
        }),
        DisplaySpecKind::LeftFringe | DisplaySpecKind::RightFringe => {
            parse_display_fringe_layout(&value).map(DisplayReplacementProperty::Fringe)
        }
        // `((margin AREA) VALUE)`: the covered text is replaced only when VALUE is
        // itself something GNU can display (`valid_p` after stripping the margin
        // prefix). An AREA GNU rejects, or a VALUE that is neither string, image,
        // `(space …)` nor xwidget, leaves the text alone.
        // Handled above so the typed location and content cannot be discarded.
        DisplaySpecKind::Margin => None,
        // Modifiers and specs with no display effect: handled below.
        DisplaySpecKind::Height
        | DisplaySpecKind::SpaceWidth
        | DisplaySpecKind::MinWidth
        | DisplaySpecKind::Slice
        | DisplaySpecKind::Raise
        | DisplaySpecKind::KeywordPlist
        | DisplaySpecKind::Other => None,
        // A second WHEN has no effect, including no text modifiers.
        DisplaySpecKind::When => return DisplayPropertyClassification::default(),
    };

    let (modifiers, min_width, image_slice) = if replacement.is_some() {
        (DisplayTextPropertyModifiers::default(), None, None)
    } else {
        match kind {
            DisplaySpecKind::Raise => (
                DisplayTextPropertyModifiers {
                    raise: parse_display_head_number(value),
                    ..DisplayTextPropertyModifiers::default()
                },
                None,
                None,
            ),
            DisplaySpecKind::Height => (
                DisplayTextPropertyModifiers {
                    height: parse_display_head_number(value),
                    ..DisplayTextPropertyModifiers::default()
                },
                None,
                None,
            ),
            DisplaySpecKind::SpaceWidth => (
                DisplayTextPropertyModifiers {
                    space_width: parse_display_space_width_factor(value),
                    ..DisplayTextPropertyModifiers::default()
                },
                None,
                None,
            ),
            DisplaySpecKind::MinWidth => (
                DisplayTextPropertyModifiers::default(),
                display_min_width_spec(value),
                None,
            ),
            DisplaySpecKind::Slice => (
                DisplayTextPropertyModifiers::default(),
                None,
                parse_display_image_slice(value),
            ),
            DisplaySpecKind::KeywordPlist => {
                let (raise, height) = parse_display_plist_modifiers(value);
                (
                    DisplayTextPropertyModifiers {
                        raise,
                        height,
                        space_width: None,
                        break_after_row: false,
                    },
                    None,
                    None,
                )
            }
            // Unrecognized specs and unparsed replacement heads have no text-modifier effect.
            DisplaySpecKind::Other
            | DisplaySpecKind::Text
            | DisplaySpecKind::Space
            | DisplaySpecKind::Image
            | DisplaySpecKind::Media(_)
            | DisplaySpecKind::Xwidget
            | DisplaySpecKind::LeftFringe
            | DisplaySpecKind::RightFringe
            | DisplaySpecKind::Margin
            | DisplaySpecKind::When => (DisplayTextPropertyModifiers::default(), None, None),
        }
    };

    DisplayPropertyClassification {
        replacement,
        replacement_spec: value,
        modifiers,
        min_width,
        image_slice,
    }
}

fn classify_margin_display_spec(
    value: Value,
    eval: DisplayEval,
    target: DisplayPropertyTarget,
) -> DisplayPropertyClassification {
    let Some(spec) = display_margin_spec(value) else {
        return DisplayPropertyClassification::default();
    };
    // GNU strips one margin prefix, then only accepts ordinary replacement
    // content (xdisp.c:6473-6515). It does not re-enter WHEN or margin parsing.
    if !matches!(
        display_spec_kind(spec.content(), eval),
        DisplaySpecKind::Text
            | DisplaySpecKind::Space
            | DisplaySpecKind::Image
            | DisplaySpecKind::Media(_)
            | DisplaySpecKind::Xwidget
    ) {
        return DisplayPropertyClassification::default();
    }
    let inner = classify_resolved_display_spec(spec.content(), eval, target);

    // GNU's `((margin nil) CONTENT)` selects TEXT_AREA and is otherwise the
    // ordinary CONTENT replacement.  Preserve the inner classification rather
    // than manufacturing a marginal replacement that suppresses it.
    if spec.location() == DisplayMarginLocation::Text {
        return inner;
    }

    // GNU accepts only string/image/space/xwidget-class content after a margin
    // prefix.  Encoding that closed set here makes fringe/margin/modifier forms
    // unrepresentable as marginal content in later stages.
    let content = match inner.replacement {
        Some(DisplayReplacementProperty::String) => DisplayMarginContent::String(spec.content()),
        Some(DisplayReplacementProperty::Stretch(layout)) => DisplayMarginContent::Stretch {
            spec: spec.content(),
            layout,
        },
        Some(DisplayReplacementProperty::Media(replacement)) => DisplayMarginContent::Media {
            spec: spec.content(),
            replacement,
            image_slice: inner.image_slice,
        },
        Some(DisplayReplacementProperty::Fringe(_) | DisplayReplacementProperty::Margin(_))
        | None => return DisplayPropertyClassification::default(),
    };
    let side = match spec.location() {
        DisplayMarginLocation::Left => DisplayMarginSide::Left,
        DisplayMarginLocation::Right => DisplayMarginSide::Right,
        DisplayMarginLocation::Text => unreachable!("text location returned above"),
    };

    DisplayPropertyClassification {
        replacement: Some(DisplayReplacementProperty::Margin(
            DisplayMarginReplacement { side, content },
        )),
        replacement_spec: value,
        modifiers: DisplayTextPropertyModifiers::default(),
        min_width: None,
        image_slice: inner.image_slice,
    }
}

fn merge_modifiers(
    modifiers: &mut DisplayTextPropertyModifiers,
    element: DisplayTextPropertyModifiers,
) {
    if let Some(raise) = element.raise {
        modifiers.raise = Some(raise);
    }
    if let Some(height) = element.height {
        modifiers.height = Some(height);
    }
    if let Some(space_width) = element.space_width {
        modifiers.space_width = Some(space_width);
    }
}

fn parse_display_space(value: Value) -> Option<ParsedDisplaySpace> {
    let items = list_to_vec(&value)?;
    let mut width = None;
    let mut height = None;
    let mut ascent = None;
    let mut i = 1usize;
    while i + 1 < items.len() {
        let key = items[i];
        let val = items[i + 1];
        match DisplaySpaceKey::from_lisp_value(key) {
            Some(DisplaySpaceKey::Width) => {
                width = parse_display_length(val).map(ParsedDisplaySpaceWidth::Length);
            }
            Some(DisplaySpaceKey::RelativeWidth) => {
                width = lisp_number(val)
                    .filter(|factor| *factor > 0.0)
                    .map(|factor| ParsedDisplaySpaceWidth::RelativeToSource { factor });
            }
            Some(DisplaySpaceKey::AlignTo) => {
                // GNU only tests `!NILP (prop)` here (xdisp.c:32837); whether the
                // expression is computable is decided by
                // `calc_pixel_width_or_height` at resolve time, and an
                // uncomputable one falls back to the canonical char width
                // (xdisp.c:32879). Parsing it into a typed mirror here meant any
                // form the mirror could not model silently became a 1-column
                // space — issue #204's left-aligned image.
                if !val.is_nil() {
                    width = Some(ParsedDisplaySpaceWidth::AlignTo(val));
                }
            }
            Some(DisplaySpaceKey::Height | DisplaySpaceKey::RelativeHeight) => {
                height = parse_display_length(val);
            }
            Some(DisplaySpaceKey::Ascent) => {
                ascent = parse_display_length(val);
            }
            None => {}
        }
        i += 2;
    }

    Some(ParsedDisplaySpace {
        width: width.unwrap_or(ParsedDisplaySpaceWidth::Length(DisplayLength::Em(1.0))),
        height,
        ascent,
    })
}

fn parse_display_length(value: Value) -> Option<DisplayLength> {
    if let Some(number) = lisp_number(value) {
        return Some(DisplayLength::Em(number));
    }
    if value.is_nil() {
        return None;
    }
    // Keep the operand as Lisp for the single GNU-faithful evaluator.
    Some(DisplayLength::Expr(value))
}

fn parse_display_head_number(value: Value) -> Option<f32> {
    if !value.is_cons() {
        return None;
    }
    let cdr = value.cons_cdr();
    if cdr.is_cons() {
        cdr.cons_car().as_number_f64().map(|factor| factor as f32)
    } else {
        cdr.as_number_f64().map(|factor| factor as f32)
    }
}

fn parse_display_space_width_factor(value: Value) -> Option<f32> {
    let factor = parse_display_head_number(value)?;
    (factor.is_finite() && factor > 0.0).then_some(factor)
}

#[derive(Clone, Copy)]
enum PlistNumberState {
    Searching,
    ExpectingValue,
    Resolved(Option<f32>),
}

impl PlistNumberState {
    #[inline]
    fn step(&mut self, elem: Value, key_name: &str) {
        match *self {
            Self::Searching => {
                if elem.is_bare_symbol_named(key_name) {
                    *self = Self::ExpectingValue;
                }
            }
            Self::ExpectingValue => {
                *self = Self::Resolved(elem.as_number_f64().map(|factor| factor as f32));
            }
            Self::Resolved(_) => {}
        }
    }

    #[inline]
    fn finish(self) -> Option<f32> {
        match self {
            Self::Resolved(val) => val,
            Self::Searching | Self::ExpectingValue => None,
        }
    }
}

/// Extract `:raise` and `:height` numeric factors from a proper plist in a
/// single zero-allocation pass using [`neovm_value::value::list_iter`] and
/// pointer-identity cycle detection. Improper or cyclic lists yield `(None, None)`.
fn parse_display_plist_modifiers(value: Value) -> (Option<f32>, Option<f32>) {
    if !value.is_cons() {
        return (None, None);
    }
    let mut raise = PlistNumberState::Searching;
    let mut height = PlistNumberState::Searching;
    let mut iter = neovm_value::value::list_iter(value);
    for elem in iter.by_ref() {
        raise.step(elem, ":raise");
        height.step(elem, ":height");
    }
    if iter.finish_termination() != neovm_value::value::ListTermination::Proper {
        return (None, None);
    }
    (raise.finish(), height.finish())
}

fn lisp_number(value: Value) -> Option<f32> {
    value
        .as_float()
        .or_else(|| value.as_fixnum().map(|number| number as f64))
        .filter(|number| number.is_finite())
        .map(|number| number as f32)
}

#[cfg(test)]
#[path = "display_property/tests/display_property_test.rs"]
mod tests;
