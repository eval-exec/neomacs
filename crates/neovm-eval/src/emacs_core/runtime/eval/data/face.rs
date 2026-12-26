//! Face vocabulary owned by the evaluator layer (stage-4 W1 E2).

use enum_map::EnumMap;
pub use neovm_value::display_vocab::{FontSlant, FontWeight, FontWidth, LFaceAttr};
use neovm_value::gc_trace::GcTrace;
use neovm_value::intern::intern;
use neovm_value::intern::{SymId, WellKnown, resolve_sym};
use neovm_value::tagged::transport::SharedRoot;
use neovm_value::value::Value;
use neovm_value::value::{ProducerSymbolName, ValueKind};
use rustc_hash::FxHashMap;
use std::collections::HashMap;
use std::sync::OnceLock;
use strum::EnumString;

/// GNU's forced basic face roles, in realization order. A role retains its
/// own result even when advised color resolution gives equal source attrs
/// different colors on successive calls (xfaces.c:5952-5983,6182-6219).
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    enum_map::Enum,
    strum::EnumIter,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "kebab-case")]
pub enum BasicFace {
    Default,
    ModeLineActive,
    ModeLineInactive,
    ToolBar,
    Fringe,
    HeaderLineActive,
    HeaderLineInactive,
    ScrollBar,
    Border,
    Cursor,
    Mouse,
    Menu,
    VerticalBorder,
    WindowDivider,
    WindowDividerFirstPixel,
    WindowDividerLastPixel,
    InternalBorder,
    ChildFrameBorder,
    TabBar,
    TabLineActive,
    TabLineInactive,
    Margin,
}

impl BasicFace {
    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn from_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }
}

/// A REALIZED face color: RGBA in sRGB space (0-255 per channel), the
/// render-layer output of realizing a [`SpecifiedColor`] under a stated
/// frame-class policy (`FaceColorResolver::realize` in xfaces) — GNU's
/// realized-face pixel, as opposed to the lface-vector spec.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RealizedColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
    /// What a TERMINAL frame's realized face carries for this colour: the
    /// INDEX `tty-color-desc` returned, which is the whole of GNU's
    /// `face->foreground` on a tty (`map_tty_color`, src/xfaces.c:6620-6694).
    ///
    /// It rides inside the colour rather than beside it because every merge,
    /// `:inherit` walk and face copy moves the colour as one value; a separate
    /// slot could be updated in one place and not the other, and the writer
    /// would then be back to guessing. `None` means "not realized for a
    /// terminal frame" -- GNU's `FACE_TTY_DEFAULT_COLOR`, which
    /// `face_tty_specified_color` (src/dispextern.h:1933-1936) rejects, so the
    /// writer emits no colour rather than one it invented.
    pub terminal: Option<neomacs_display_protocol::TerminalColor>,
}

/// Compatibility alias for [`RealizedColor`]: the pre-split name used
/// throughout the face-table path and external crates. New code on the
/// render side should say `RealizedColor`; spec-side code should carry
/// [`SpecifiedColor`] instead.
pub type Color = RealizedColor;

impl RealizedColor {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            r,
            g,
            b,
            a: 255,
            terminal: None,
        }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r,
            g,
            b,
            a,
            terminal: None,
        }
    }

    /// The same colour, realized for a terminal frame: GNU `map_tty_color`
    /// storing `tty-color-desc`'s INDEX in the realized face's colour slot.
    #[must_use]
    pub const fn with_terminal(self, terminal: neomacs_display_protocol::TerminalColor) -> Self {
        Self {
            terminal: Some(terminal),
            ..self
        }
    }

    /// Pack as an sRGB pixel (`0x00RRGGBB`) — the form face colors take
    /// everywhere they cross into display code and image cache keys.
    #[must_use]
    pub const fn to_pixel(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Parse a GNU/X11 hex color: `#` followed by 3, 6, 9, or 12 hex digits —
    /// i.e. 1..=4 hex digits PER CHANNEL (4/8/12/16 bits). Each channel is
    /// downscaled to 8 bits using its most-significant bits, so the wide forms
    /// parse correctly instead of being dropped. In particular `#RRRRGGGGBBBB`
    /// (16-bit channels) is what Emacs' `color-values`/blend math emits — e.g.
    /// indent-bars' computed bar colors like `#ffff33333333` — and dropping it
    /// left those faces with no foreground (rendered as the default black).
    ///
    /// The one implementation of that syntax lives in
    /// [`neomacs_display_protocol::x11_hex_color`], shared with the XPM decoder:
    /// a second copy here is how those two came to disagree (issue #545).
    pub fn from_hex(s: &str) -> Option<Self> {
        neomacs_display_protocol::x11_hex_color(s).map(|(r, g, b)| Color::rgb(r, g, b))
    }

    /// Convert to "#RRGGBB" hex string.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_hex(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    /// Named color lookup (the X11 `rgb.txt` database GNU resolves names from).
    ///
    /// [`neomacs_display_protocol::x11_color_lookup`] is the whole of the
    /// database, shared with the image decoders that resolve names (XPM `c`
    /// keys), so a face and an XPM carrying the same name cannot disagree.
    pub fn from_name(name: &str) -> Option<Self> {
        neomacs_display_protocol::x11_color_lookup(name).map(|(r, g, b)| Color::rgb(r, g, b))
    }

    /// Parse a color spec the way GNU's color hook does: a numeric form
    /// (`#`-hex, `rgb:`, `rgbi:`) or a database name.
    pub fn parse(spec: &str) -> Option<Self> {
        neomacs_display_protocol::x11_color_value(spec).map(|(r, g, b)| Color::rgb(r, g, b))
    }

    /// Parse a color spec through the active platform logical color map
    /// (numeric spec -> platform logical map -> X11 `rgb.txt`).
    pub fn parse_with_platform(
        spec: &str,
        platform: &neomacs_display_protocol::PlatformColorMap,
    ) -> Option<Self> {
        platform
            .resolve_rgb8(spec)
            .map(|(r, g, b)| Color::rgb(r, g, b))
    }
}

/// A face color SPECIFICATION, the form colors take inside lface vectors
/// before realization — GNU's lface slots store strings/`unspecified`, and
/// only `realize_gui_face`/`realize_tty_face` produce pixels (xfaces.c).
///
/// Deliberately NO `From<SpecifiedColor>` for a realized color and no
/// name-to-pixel shortcut here: `FaceColorResolver::realize` (xfaces) is the
/// only bridge, so every realization states its frame-class policy.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SpecifiedColor {
    /// A color string, e.g. `"white"` or `"#ff0000"` — meaning depends on
    /// the frame class. This covers HEX strings too: GNU routes every lface
    /// color string through realization (`map_tty_color` ->
    /// `tty-color-desc`), which approximates hex through the terminal
    /// palette on ttys without 24-bit color, so hex is not
    /// frame-independent and the exact spec string must survive to
    /// realization (the tty palette is keyed by it).
    Named(String),
    /// Frame-independent RGB, for programmatically constructed colors that
    /// never had a spec string. `parse` never produces this.
    Rgb(u8, u8, u8),
    /// The `unspecified` token: attribute carries no color.
    Unspecified,
    /// `"unspecified-fg"` — the frame's default foreground.
    FrameForeground,
    /// `"unspecified-bg"` — the frame's default background.
    FrameBackground,
}

impl SpecifiedColor {
    /// Classify a color spec string. Total: unknown names stay `Named` —
    /// realization is where lookup failure surfaces.
    pub fn parse(spec: &str) -> Self {
        match spec {
            "unspecified" => Self::Unspecified,
            "unspecified-fg" => Self::FrameForeground,
            "unspecified-bg" => Self::FrameBackground,
            _ => Self::Named(spec.to_owned()),
        }
    }

    /// The lface-vector string form of this spec, when it has one.
    pub fn spec_string(&self) -> Option<&str> {
        match self {
            Self::Named(s) => Some(s),
            Self::Rgb(..) => None,
            Self::Unspecified => Some("unspecified"),
            Self::FrameForeground => Some("unspecified-fg"),
            Self::FrameBackground => Some("unspecified-bg"),
        }
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    strum::EnumString,
    num_enum::IntoPrimitive,
    strum::IntoStaticStr,
    num_enum::TryFromPrimitive,
)]
#[repr(u8)]
#[strum(serialize_all = "kebab-case")]
pub enum UnderlineStyle {
    Line = 1,
    DoubleLine = 2,
    Wave = 3,
    Dots = 4,
    Dashes = 5,
}

impl UnderlineStyle {
    pub fn from_symbol(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    pub fn gnu_code(self) -> u8 {
        self.into()
    }

    pub fn from_gnu_code(code: u8) -> Option<Self> {
        Self::try_from(code).ok()
    }
}

/// Where an underline is placed vertically.
///
/// GNU distinguishes the font's recommended underline metric from the
/// `(:position POSITION)` face syntax.  Any non-nil POSITION selects the
/// glyph row's descent line; a non-negative integer additionally moves the
/// line that many pixels above it (`src/xfaces.c`, `src/xterm.c`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnderlinePosition {
    /// Use the concrete font's recommended offset below the baseline.
    #[default]
    FontMetric,
    /// Align to the bottom of the glyph row, optionally inset upward.
    DescentLine { pixels_above: u32 },
}

impl UnderlinePosition {
    pub fn from_lisp(value: &Value) -> Self {
        if value.is_nil() {
            return Self::FontMetric;
        }
        let pixels_above = value
            .as_fixnum()
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        Self::DescentLine { pixels_above }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Underline {
    pub style: UnderlineStyle,
    pub color: Option<Color>,
    pub position: UnderlinePosition,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BoxBorder {
    pub color: Option<Color>,
    /// GNU `box_horizontal_line_width` (top/bottom edges; signed, `> 0` expands row height).
    pub width: i32,
    /// GNU `box_vertical_line_width` (left/right edges; signed for `(V . H)`, `abs(n)` for integer `n`).
    pub vertical_width: i32,
    pub style: BoxStyle,
}

impl BoxBorder {
    pub const fn uniform(color: Option<Color>, width: i32, style: BoxStyle) -> Self {
        Self {
            color,
            width,
            vertical_width: width.saturating_abs(),
            style,
        }
    }

    pub const fn pair(
        color: Option<Color>,
        vertical_width: i32,
        horizontal_width: i32,
        style: BoxStyle,
    ) -> Self {
        Self {
            color,
            width: horizontal_width,
            vertical_width,
            style,
        }
    }
}

/// Logical box styles, before choosing the face-relative default color.
///
/// GNU draws both a plain box and `flat-button` as FACE_SIMPLE_BOX, but
/// defaults their colors to foreground and background respectively. Keep
/// that distinction until realization instead of storing the drawing code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum BoxStyle {
    #[strum(to_string = "nil")]
    Simple,
    #[strum(to_string = "flat-button")]
    Flat,
    #[strum(to_string = "released-button")]
    Raised,
    #[strum(to_string = "pressed-button")]
    Pressed,
}

impl BoxStyle {
    pub fn from_symbol(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    pub fn gnu_code(self) -> u8 {
        match self {
            Self::Simple | Self::Flat => 1,
            Self::Raised => 2,
            Self::Pressed => 3,
        }
    }

    /// Decode a drawing kind, which cannot recover an explicit `flat-button`.
    /// Lisp parsing and dump storage retain the logical style independently.
    pub fn from_gnu_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Simple),
            2 => Some(Self::Raised),
            3 => Some(Self::Pressed),
            _ => None,
        }
    }
}

/// A typed face attribute value for `FaceTable::set_attribute()`.
#[derive(Clone, Debug)]
pub enum FaceAttrValue {
    Color(Color),
    /// Preserve an lface color string together with its current realization.
    /// Failed realization retains the specification for a later retry.
    SpecifiedColor {
        specification: SpecifiedColor,
        realized: Option<Color>,
    },
    /// An underline whose original color specification must survive realization.
    SpecifiedUnderline {
        underline: Underline,
        color: Option<SpecifiedColor>,
    },
    Weight(FontWeight),
    Slant(FontSlant),
    Height(FaceHeight),
    Width(FontWidth),
    Underline(Underline),
    Box(BoxBorder),
    Bool(bool),
    Text(Value),
    /// Raw `:inherit` face_ref (symbol/list/plist). `None` means nil /
    /// effectively unspecified. Matches GNU's `LFACE_INHERIT_INDEX` slot.
    Inherit(Option<Value>),
    /// Raw `:stipple` spec (a `(WIDTH HEIGHT DATA)` cons, a bitmap file name
    /// string, or a symbol). `None` means nil / unspecified. Matches GNU's
    /// `LFACE_STIPPLE_INDEX` slot, which holds the spec until it is realized to
    /// a pixmap at draw time.
    Stipple(Option<Value>),
    /// Raw `:fontset` attribute value (a canonical fontset name string, or
    /// `'reset` to override an inherited fontset back to the frame's default).
    /// `None` means unspecified. Matches GNU's `LFACE_FONTSET_INDEX` slot.
    Fontset(Option<Value>),
    Unspecified,
}

/// Height specification.
#[derive(Clone, Debug, PartialEq)]
pub enum FaceHeight {
    /// Absolute height in 1/10 pt.
    Absolute(i32),
    /// Relative to default face (multiplier).
    Relative(f64),
}

// --- E5-FT face data family (stage-4 W2/E5, moved verbatim) ---

/// Identity of a GNU Lisp face in a frame's lface table.
///
/// This is deliberately distinct from `neomacs_display_protocol::FaceId`,
/// which identifies a realized render face.  Display-table glyph codes carry
/// this Lisp identity; redisplay merges that lface over the surrounding
/// realized face and only then allocates a render-face id.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LispFaceId(i64);

impl LispFaceId {
    pub const fn new(id: i64) -> Option<Self> {
        if id >= 0 { Some(Self(id)) } else { None }
    }

    /// A display-vector face id of zero means "keep the saved face" in GNU.
    pub const fn glyph_override(id: i64) -> Option<Self> {
        if id > 0 { Some(Self(id)) } else { None }
    }

    pub const fn get(self) -> i64 {
        self.0
    }
}

#[doc(hidden)]
pub const LFACE_VECTOR_SIZE: usize = 20;

#[doc(hidden)]
pub const LFACE_ATTRS: [LFaceAttr; LFACE_VECTOR_SIZE - 1] = [
    LFaceAttr::Family,
    LFaceAttr::Foundry,
    LFaceAttr::Width,
    LFaceAttr::Height,
    LFaceAttr::Weight,
    LFaceAttr::Slant,
    LFaceAttr::Underline,
    LFaceAttr::InverseVideo,
    LFaceAttr::Foreground,
    LFaceAttr::Background,
    LFaceAttr::Stipple,
    LFaceAttr::Overline,
    LFaceAttr::StrikeThrough,
    LFaceAttr::Box,
    LFaceAttr::Font,
    LFaceAttr::Inherit,
    LFaceAttr::Fontset,
    LFaceAttr::DistantForeground,
    LFaceAttr::Extend,
];

// ---------------------------------------------------------------------------
// Color
// ---------------------------------------------------------------------------

/// Realize one colour SPEC string the way GNU's `tty-color-desc` does
/// (lisp/term/tty-colors.el:975-987), or context-free when there is no palette.
///
/// The name match comes first, exactly as `map_tty_color` takes it
/// (src/xfaces.c:6640-6648): it is the half no RGB search can reproduce,
/// because `tty-color-define` can put a name at an index its own RGB would
/// never approximate to.
#[doc(hidden)]
pub fn realize_color_spec(
    spec: &str,
    palette: Option<&neomacs_display_protocol::TtyPalette>,
) -> Option<RealizedColor> {
    realize_color_spec_with_platform(
        spec,
        palette,
        &neomacs_display_protocol::PlatformColorMap::default(),
    )
}

#[doc(hidden)]
pub fn realize_color_spec_with_platform(
    spec: &str,
    palette: Option<&neomacs_display_protocol::TtyPalette>,
    platform: &neomacs_display_protocol::PlatformColorMap,
) -> Option<RealizedColor> {
    let Some(palette) = palette.filter(|palette| !palette.is_empty()) else {
        return RealizedColor::parse_with_platform(spec, platform);
    };
    if let Some((terminal, (r, g, b))) = palette.named(spec) {
        return Some(RealizedColor::rgb(r, g, b).with_terminal(terminal));
    }
    let parsed = RealizedColor::parse_with_platform(spec, platform)?;
    match palette.approximate(parsed.r, parsed.g, parsed.b) {
        Some((terminal, (r, g, b))) => Some(RealizedColor::rgb(r, g, b).with_terminal(terminal)),
        // Only an all-gray palette can answer nothing; GNU's callers treat that
        // as "not resolved" and keep no colour rather than substituting one.
        None => Some(parsed),
    }
}

// ---------------------------------------------------------------------------
// Specified vs realized colors (GNU xfaces staging)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Underline style
// ---------------------------------------------------------------------------

/// A decoration attribute in a partial Lisp face specification.
///
/// GNU face vectors distinguish `unspecified` (inherit the lower-priority
/// value) from nil (explicitly disable the decoration).  `Option<T>` cannot
/// represent both states, so decoration composition must retain this tri-state
/// until the face is fully realized.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum FaceDecoration<T> {
    #[default]
    Unspecified,
    Disabled,
    Enabled(T),
}

impl<T> FaceDecoration<T> {
    pub fn enabled(&self) -> Option<&T> {
        match self {
            Self::Enabled(value) => Some(value),
            Self::Unspecified | Self::Disabled => None,
        }
    }

    #[doc(hidden)]
    pub fn merge_over(&self, base: &Self) -> Self
    where
        T: Clone,
    {
        match self {
            Self::Unspecified => base.clone(),
            Self::Disabled => Self::Disabled,
            Self::Enabled(value) => Self::Enabled(value.clone()),
        }
    }
}

// ---------------------------------------------------------------------------
// Box border
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Font weight / slant / width
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Face attribute value (for set_attribute)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Face
// ---------------------------------------------------------------------------

/// One color operation in an underline attribute plist, in Lisp order.
///
/// GNU realizes every string-valued `:color` even when a later occurrence
/// replaces it; the `foreground-color` symbol resets the slot without lookup
/// (xfaces.c:6763-6780). Owned immutable data can cross mutator boundaries.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum UnderlineColorOperation {
    Lookup(SpecifiedColor),
    Foreground,
}

/// Original lface colors retained alongside their current renderable values.
///
/// Immutable specifications contain only owned Rust data and can be shared
/// across mutators through `Arc`. Each face owner mutates its own slots; there
/// is no thread-local or shared mutable Lisp state. Sharing makes cloning a
/// face retain its strings without allocating on the glyph-resolution path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FaceColorSpecifications {
    pub foreground: Option<std::sync::Arc<SpecifiedColor>>,
    pub background: Option<std::sync::Arc<SpecifiedColor>>,
    pub underline: Option<std::sync::Arc<SpecifiedColor>>,
    /// `Some` preserves an underline plist's ordered operations, including an
    /// empty plist. `None` denotes a non-plist underline value.
    pub underline_operations: Option<std::sync::Arc<[UnderlineColorOperation]>>,
    pub distant_foreground: Option<std::sync::Arc<SpecifiedColor>>,
}

static_assertions::assert_impl_all!(FaceColorSpecifications: Send, Sync);

impl FaceColorSpecifications {
    /// Digest the retained specifications by shared allocation identity.
    ///
    /// Merges clone specification `Arc`s from face-table entries, so one
    /// logical face carries the same pointers through every composition.
    /// Content-equal specifications that were parsed into distinct allocations
    /// digest differently; the caller's `PartialEq` check remains the
    /// authority.
    pub(crate) fn hash_shared_identity(&self, state: &mut impl std::hash::Hasher) {
        fn hash_arc<T: ?Sized>(
            state: &mut impl std::hash::Hasher,
            spec: &Option<std::sync::Arc<T>>,
        ) {
            match spec {
                Some(specification) => {
                    state.write_u8(1);
                    let pointer = std::sync::Arc::as_ptr(specification) as *const u8;
                    state.write_usize(pointer as usize);
                }
                None => state.write_u8(0),
            }
        }

        hash_arc(state, &self.foreground);
        hash_arc(state, &self.background);
        hash_arc(state, &self.underline);
        hash_arc(state, &self.underline_operations);
        hash_arc(state, &self.distant_foreground);
    }
}

#[doc(hidden)]
pub fn retained_color_specification(
    specification: SpecifiedColor,
) -> Option<std::sync::Arc<SpecifiedColor>> {
    match specification {
        SpecifiedColor::Unspecified => None,
        specification => Some(std::sync::Arc::new(specification)),
    }
}

#[doc(hidden)]
pub fn merged_color_specification(
    base: &Option<std::sync::Arc<SpecifiedColor>>,
    overlay: &Option<std::sync::Arc<SpecifiedColor>>,
    overlay_realized: Option<Color>,
) -> Option<std::sync::Arc<SpecifiedColor>> {
    if overlay.is_some() || overlay_realized.is_some() {
        overlay.clone()
    } else {
        base.clone()
    }
}

/// A face definition. Fields are `Option` to support partial specification
/// (inheriting unset attributes from the default face).
///
/// The face name is owned by the surrounding registry key, matching GNU
/// Emacs's frame-local face hash table design.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Face {
    /// The source specifications for colors that came from Lisp strings.
    /// A failed lookup must not erase the input needed after invalidation.
    pub color_specifications: FaceColorSpecifications,
    /// Foreground color.
    pub foreground: Option<Color>,
    /// Background color.
    pub background: Option<Color>,
    /// Font family name.
    pub family: Option<Value>,
    /// Font height in 1/10 pt (e.g. 120 = 12pt).
    /// Can also be a float relative to the default face (e.g. 1.5).
    pub height: Option<FaceHeight>,
    /// Font weight.
    pub weight: Option<FontWeight>,
    /// Font slant.
    pub slant: Option<FontSlant>,
    /// Underline specification, preserving explicit nil separately from
    /// `unspecified` until face composition is complete.
    pub underline: FaceDecoration<Underline>,
    /// Overline (true = draw overline).
    pub overline: Option<bool>,
    /// Overline color (None = use foreground).
    pub overline_color: Option<Color>,
    /// Strike-through.
    pub strike_through: Option<bool>,
    /// Strike-through color (None = use foreground).
    pub strike_through_color: Option<Color>,
    /// Box border, preserving explicit nil separately from `unspecified` so a
    /// higher-priority face can disable an inherited box.
    pub box_border: FaceDecoration<BoxBorder>,
    /// Inverse video.
    pub inverse_video: Option<bool>,
    /// Lisp stipple value, mirroring GNU face attribute ownership.
    pub stipple: Option<Value>,
    /// Whether to extend face background to end of line.
    pub extend: Option<bool>,
    /// `:inherit` face reference, stored raw matching GNU's
    /// `LFACE_INHERIT_INDEX` slot. `None` means unspecified. When set, the
    /// value is any valid face_ref: a symbol (named face), a list of
    /// face_refs (merged left-to-right by `merge_face_ref`), or a plist of
    /// face attributes. Resolution walks this recursively via
    /// `resolve_face_value_over`, mirroring GNU `xfaces.c:merge_face_ref`.
    pub inherit: Option<Value>,
    /// Whether bold is simulated via overstrike.
    pub overstrike: bool,
    /// Face documentation string or nil-equivalent absence.
    pub doc: Option<Value>,
    /// Distant foreground color (used when fg matches bg).
    pub distant_foreground: Option<Color>,
    /// Font foundry name.
    pub foundry: Option<Value>,
    /// Fontset specification (`LFACE_FONTSET_INDEX`): a canonical fontset name
    /// string, or `'reset` when overriding an inherited fontset back to the
    /// default fontset. `None` means unspecified.
    pub fontset: Option<Value>,
    /// Font width (condensed/expanded).
    pub width: Option<FontWidth>,
}

#[doc(hidden)]
pub fn merge_face_height(
    overlay: Option<&FaceHeight>,
    base: Option<&FaceHeight>,
) -> Option<FaceHeight> {
    match overlay {
        None => base.cloned(),
        Some(FaceHeight::Absolute(height)) => Some(FaceHeight::Absolute(*height)),
        Some(FaceHeight::Relative(scale)) => match base {
            Some(FaceHeight::Absolute(height)) => {
                Some(FaceHeight::Absolute((*scale * *height as f64) as i32))
            }
            Some(FaceHeight::Relative(other_scale)) => {
                Some(FaceHeight::Relative(*scale * *other_scale))
            }
            None => Some(FaceHeight::Relative(*scale)),
        },
    }
}

#[doc(hidden)]
pub fn face_symbol_value(name: &str) -> Value {
    // The symbol counter is charged by the registry per allocated symbol, so
    // the spelling path and the fixed WellKnown path agree without extra
    // accounting here: neither adds a counter when the id already exists.
    Value::from_sym_id(intern(name))
}

#[doc(hidden)]
pub fn normalized_face_name_value(value: &Value) -> Option<Value> {
    if let Some(name) = value.as_bare_symbol_name() {
        Some(face_symbol_value(name))
    } else if value.is_string() {
        value
            .as_lisp_string()
            .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
            .map(|name| face_symbol_value(&name))
    } else {
        None
    }
}

/// Fx-style hashing for the per-composition cache digests.
///
/// `DefaultHasher` (SipHash-1-3) pays a keyed round setup per digest, and
/// `content_hash` runs on every composition probe; digesting the same face
/// with fold-multiply rounds instead removes that setup without changing the
/// contract: the digest is only a bucket hint, `PartialEq` remains the
/// equality verdict.
#[doc(hidden)]
pub struct FastFaceHasher {
    hash: u64,
}

impl FastFaceHasher {
    #[inline]
    #[doc(hidden)]
    pub fn add(&mut self, bits: u64) {
        self.hash = (self.hash.rotate_left(5) ^ bits).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for FastFaceHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.add(byte as u64);
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

impl Face {
    /// Cheap digest for content-addressed caches of composed faces.
    ///
    /// GNU hashes eight lface slots and only then verifies a bucket with
    /// `lface_equal_p` (src/xfaces.c:4602-4612, 5064-5093); this is the same
    /// shape. The digest is a bucket hint, never an equality verdict: callers
    /// must confirm with `PartialEq`, the authority. Lisp references hash by
    /// object identity and retained specifications by `Arc` allocation
    /// identity, so the same logical face composed from shared table entries
    /// digests identically while content-equal-but-distinct inputs may fall
    /// into different buckets — that costs an extra cache entry, never a wrong
    /// sharing decision.
    pub fn content_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        use std::mem::discriminant;

        let mut state = FastFaceHasher { hash: 0 };
        self.color_specifications.hash_shared_identity(&mut state);
        self.foreground.hash(&mut state);
        self.background.hash(&mut state);
        self.distant_foreground.hash(&mut state);
        state.write_usize(self.family.map_or(0, Value::bits));
        state.write_usize(self.foundry.map_or(0, Value::bits));
        state.write_usize(self.fontset.map_or(0, Value::bits));
        state.write_usize(self.stipple.map_or(0, Value::bits));
        state.write_u16(self.weight.map_or(0, FontWeight::css_weight));
        state.write_u8(u8::from(self.slant.is_some_and(|slant| slant.is_italic())));
        discriminant(&self.height).hash(&mut state);
        discriminant(&self.underline).hash(&mut state);
        discriminant(&self.box_border).hash(&mut state);
        state.finish()
    }

    pub fn family_runtime_string_owned(&self) -> Option<String> {
        self.family.and_then(|value| {
            value
                .as_lisp_string()
                .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        })
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn foundry_runtime_string_owned(&self) -> Option<String> {
        self.foundry.and_then(|value| {
            value
                .as_lisp_string()
                .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
        })
    }

    /// Shared-payload form of [`Self::family_runtime_string_owned`], for
    /// realized faces that are copied per frame (see `FaceString`).
    pub fn family_runtime_string_shared(&self) -> Option<std::sync::Arc<str>> {
        self.family.and_then(|value| {
            value
                .as_lisp_string()
                .map(|ls| neovm_value::emacs_char::to_utf8_lossy_arc(ls.as_bytes()))
        })
    }

    /// Canonical `:fontset` name string, if this face specifies a string
    /// fontset (`None` when unspecified, `nil`, `'reset`, or empty).
    pub fn fontset_runtime_string_owned(&self) -> Option<String> {
        self.fontset
            .and_then(|value| {
                value
                    .as_lisp_string()
                    .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
            })
            .filter(|s| !s.is_empty())
    }

    /// Shared-payload form of [`Self::fontset_runtime_string_owned`].
    pub fn fontset_runtime_string_shared(&self) -> Option<std::sync::Arc<str>> {
        self.fontset
            .and_then(|value| {
                value
                    .as_lisp_string()
                    .map(|ls| neovm_value::emacs_char::to_utf8_lossy_arc(ls.as_bytes()))
            })
            .filter(|s| !s.is_empty())
    }

    /// Compatibility constructor for existing call sites. The name is owned
    /// by `FaceTable`, not by `Face` itself.
    pub fn new(_name: &str) -> Self {
        Self::default()
    }

    /// Apply one typed Lisp face attribute to this face.
    ///
    /// This is the shared mutation primitive for both the global runtime
    /// table and frame-local face realization. GNU keeps Lisp face vectors as
    /// the authoritative storage and realizes `struct face` values from those
    /// vectors; keeping this operation on `Face` lets callers derive runtime
    /// faces without routing through a separate table.
    pub fn set_attribute(&mut self, attr: LFaceAttr, value: FaceAttrValue) -> bool {
        macro_rules! set_option {
            ($field:expr, $variant:ident) => {
                match value {
                    FaceAttrValue::$variant(v) => $field = Some(v),
                    FaceAttrValue::Unspecified => $field = None,
                    _ => return false,
                }
            };
        }

        macro_rules! set_color {
            ($field:expr, $source:expr) => {
                match value {
                    FaceAttrValue::Color(color) => {
                        $field = Some(color);
                        $source = None;
                    }
                    FaceAttrValue::SpecifiedColor {
                        specification,
                        realized,
                    } => {
                        $field = realized;
                        $source = retained_color_specification(specification);
                    }
                    FaceAttrValue::Unspecified => {
                        $field = None;
                        $source = None;
                    }
                    _ => return false,
                }
            };
        }

        match attr {
            LFaceAttr::Foreground => {
                set_color!(self.foreground, self.color_specifications.foreground)
            }
            LFaceAttr::Background => {
                set_color!(self.background, self.color_specifications.background)
            }
            LFaceAttr::DistantForeground => set_color!(
                self.distant_foreground,
                self.color_specifications.distant_foreground
            ),
            LFaceAttr::Weight => set_option!(self.weight, Weight),
            LFaceAttr::Slant => set_option!(self.slant, Slant),
            LFaceAttr::Width => set_option!(self.width, Width),
            LFaceAttr::Height => set_option!(self.height, Height),
            LFaceAttr::Family => match value {
                FaceAttrValue::Text(text) => self.family = Some(text),
                FaceAttrValue::Unspecified => self.family = None,
                _ => return false,
            },
            LFaceAttr::Foundry => match value {
                FaceAttrValue::Text(text) => self.foundry = Some(text),
                FaceAttrValue::Unspecified => self.foundry = None,
                _ => return false,
            },
            LFaceAttr::Underline => {
                let (underline, specification) = match value {
                    FaceAttrValue::SpecifiedUnderline { underline, color } => (
                        FaceDecoration::Enabled(underline),
                        color.and_then(retained_color_specification),
                    ),
                    FaceAttrValue::Underline(underline) => {
                        (FaceDecoration::Enabled(underline), None)
                    }
                    FaceAttrValue::Bool(true) => (
                        FaceDecoration::Enabled(Underline {
                            style: UnderlineStyle::Line,
                            color: None,
                            position: UnderlinePosition::FontMetric,
                        }),
                        None,
                    ),
                    FaceAttrValue::Bool(false) => (FaceDecoration::Disabled, None),
                    FaceAttrValue::Unspecified => (FaceDecoration::Unspecified, None),
                    _ => return false,
                };
                self.underline = underline;
                self.color_specifications.underline = specification;
                self.color_specifications.underline_operations = None;
            }
            LFaceAttr::Overline => match value {
                FaceAttrValue::Bool(b) => self.overline = Some(b),
                FaceAttrValue::Color(c) => {
                    self.overline = Some(true);
                    self.overline_color = Some(c);
                }
                FaceAttrValue::Unspecified => {
                    self.overline = None;
                    self.overline_color = None;
                }
                _ => return false,
            },
            LFaceAttr::StrikeThrough => match value {
                FaceAttrValue::Bool(b) => self.strike_through = Some(b),
                FaceAttrValue::Color(c) => {
                    self.strike_through = Some(true);
                    self.strike_through_color = Some(c);
                }
                FaceAttrValue::Unspecified => {
                    self.strike_through = None;
                    self.strike_through_color = None;
                }
                _ => return false,
            },
            LFaceAttr::Box => match value {
                FaceAttrValue::Box(border) => self.box_border = FaceDecoration::Enabled(border),
                FaceAttrValue::Bool(false) => self.box_border = FaceDecoration::Disabled,
                FaceAttrValue::Unspecified => self.box_border = FaceDecoration::Unspecified,
                _ => return false,
            },
            LFaceAttr::InverseVideo => set_option!(self.inverse_video, Bool),
            LFaceAttr::Extend => set_option!(self.extend, Bool),
            LFaceAttr::Inherit => match value {
                FaceAttrValue::Inherit(v) => self.inherit = v,
                FaceAttrValue::Unspecified => self.inherit = None,
                _ => return false,
            },
            LFaceAttr::Stipple => match value {
                FaceAttrValue::Stipple(v) => self.stipple = v,
                FaceAttrValue::Unspecified => self.stipple = None,
                _ => return false,
            },
            LFaceAttr::Fontset => match value {
                FaceAttrValue::Fontset(v) => self.fontset = v,
                FaceAttrValue::Text(v) => self.fontset = Some(v),
                FaceAttrValue::Unspecified => self.fontset = None,
                _ => return false,
            },
            LFaceAttr::Font => return false,
        }
        true
    }

    /// Merge `overlay` on top of `self`.  Non-None fields in `overlay`
    /// override those in `self`.
    pub fn merge(&self, overlay: &Face) -> Face {
        Face {
            color_specifications: FaceColorSpecifications {
                foreground: merged_color_specification(
                    &self.color_specifications.foreground,
                    &overlay.color_specifications.foreground,
                    overlay.foreground,
                ),
                background: merged_color_specification(
                    &self.color_specifications.background,
                    &overlay.color_specifications.background,
                    overlay.background,
                ),
                distant_foreground: merged_color_specification(
                    &self.color_specifications.distant_foreground,
                    &overlay.color_specifications.distant_foreground,
                    overlay.distant_foreground,
                ),
                underline: match &overlay.underline {
                    FaceDecoration::Unspecified => self.color_specifications.underline.clone(),
                    FaceDecoration::Disabled | FaceDecoration::Enabled(_) => {
                        overlay.color_specifications.underline.clone()
                    }
                },
                underline_operations: match &overlay.underline {
                    FaceDecoration::Unspecified => {
                        self.color_specifications.underline_operations.clone()
                    }
                    FaceDecoration::Disabled | FaceDecoration::Enabled(_) => {
                        overlay.color_specifications.underline_operations.clone()
                    }
                },
            },
            foreground: overlay.foreground.or(self.foreground),
            background: overlay.background.or(self.background),
            family: overlay.family.or(self.family),
            height: merge_face_height(overlay.height.as_ref(), self.height.as_ref()),
            weight: overlay.weight.or(self.weight),
            slant: overlay.slant.or(self.slant),
            underline: overlay.underline.merge_over(&self.underline),
            overline: overlay.overline.or(self.overline),
            strike_through: overlay.strike_through.or(self.strike_through),
            box_border: overlay.box_border.merge_over(&self.box_border),
            inverse_video: overlay.inverse_video.or(self.inverse_video),
            stipple: overlay.stipple.or(self.stipple),
            extend: overlay.extend.or(self.extend),
            inherit: overlay.inherit.or(self.inherit),
            overstrike: overlay.overstrike || self.overstrike,
            doc: overlay.doc.or(self.doc),
            overline_color: overlay.overline_color.or(self.overline_color),
            strike_through_color: overlay.strike_through_color.or(self.strike_through_color),
            distant_foreground: overlay.distant_foreground.or(self.distant_foreground),
            foundry: overlay.foundry.or(self.foundry),
            fontset: overlay.fontset.or(self.fontset),
            width: overlay.width.or(self.width),
        }
    }

    /// Effective foreground, accounting for inverse video.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn effective_foreground(&self) -> Option<Color> {
        if self.inverse_video == Some(true) {
            self.background
        } else {
            self.foreground
        }
    }

    /// Effective background, accounting for inverse video.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn effective_background(&self) -> Option<Color> {
        if self.inverse_video == Some(true) {
            self.foreground
        } else {
            self.background
        }
    }

    /// Convert to a Lisp plist.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn to_plist(&self) -> Value {
        let mut items = Vec::new();

        if let Some(fg) = &self.foreground {
            items.push(Value::keyword("foreground-color"));
            items.push(Value::string(fg.to_hex()));
        }
        if let Some(bg) = &self.background {
            items.push(Value::keyword("background-color"));
            items.push(Value::string(bg.to_hex()));
        }
        if let Some(w) = &self.weight {
            items.push(Value::keyword("weight"));
            items.push(Value::symbol(w.symbol_name()));
        }
        if let Some(s) = &self.slant {
            items.push(Value::keyword("slant"));
            items.push(Value::symbol(s.symbol_name()));
        }
        if let Some(h) = &self.height {
            items.push(Value::keyword("height"));
            match h {
                FaceHeight::Absolute(n) => items.push(Value::fixnum(*n as i64)),
                FaceHeight::Relative(f) => items.push(Value::make_float(*f)),
            }
        }

        Value::list(items)
    }

    /// Parse face attributes from a Lisp plist.
    pub fn from_plist(name: &str, plist: &[Value]) -> Self {
        Self::from_plist_realized(name, plist, None)
    }

    /// Parse an anonymous attribute plist, realizing its colours against a
    /// terminal palette.
    ///
    /// GNU has no separate path for an anonymous plist: `merge_face_ref` folds
    /// it into the same lface vector, and the one realization that follows puts
    /// every colour string through `map_tty_color` -> `tty-color-desc`
    /// (src/xfaces.c:6620-6694).  Passing `Some(palette)` reproduces that for
    /// the callers that realize a plist outside the evaluator; `None` is a GUI
    /// frame, where the realized colour IS the pixel.
    pub fn from_plist_realized(
        name: &str,
        plist: &[Value],
        palette: Option<&neomacs_display_protocol::TtyPalette>,
    ) -> Self {
        Self::from_plist_realized_with_platform(
            name,
            plist,
            palette,
            &neomacs_display_protocol::PlatformColorMap::default(),
        )
    }

    pub fn from_plist_realized_with_platform(
        name: &str,
        plist: &[Value],
        palette: Option<&neomacs_display_protocol::TtyPalette>,
        platform: &neomacs_display_protocol::PlatformColorMap,
    ) -> Self {
        let mut face = Face::new(name);
        let mut i = 0;

        while i + 1 < plist.len() {
            let key = match plist[i].kind() {
                ValueKind::Symbol(id) => resolve_sym(id),
                _ => {
                    i += 2;
                    continue;
                }
            };
            let key = key.trim_start_matches(':');
            let val = &plist[i + 1];

            match key {
                "foreground" | "foreground-color" => {
                    if let Some(s) = val.as_utf8_str() {
                        face.foreground = realize_color_spec_with_platform(s, palette, platform);
                        face.color_specifications.foreground =
                            retained_color_specification(SpecifiedColor::parse(s));
                    }
                }
                "background" | "background-color" => {
                    if let Some(s) = val.as_utf8_str() {
                        face.background = realize_color_spec_with_platform(s, palette, platform);
                        face.color_specifications.background =
                            retained_color_specification(SpecifiedColor::parse(s));
                    }
                }
                "weight" => {
                    if let Some(s) = val.as_bare_symbol_name() {
                        face.weight = FontWeight::from_symbol(s);
                    }
                }
                "slant" => {
                    if let Some(s) = val.as_bare_symbol_name() {
                        face.slant = FontSlant::from_symbol(s);
                    }
                }
                "height" => match val.kind() {
                    ValueKind::Fixnum(n) => face.height = Some(FaceHeight::Absolute(n as i32)),
                    ValueKind::Float => face.height = Some(FaceHeight::Relative(val.xfloat())),
                    _ => {}
                },
                "family" => {
                    if val.is_string() {
                        face.family = Some(*val);
                    }
                }
                "underline" => {
                    face.underline = parse_underline_value_with_platform(val, palette, platform);
                    let operations = underline_color_operations(val);
                    face.color_specifications.underline =
                        underline_color_specification(val, operations.as_deref())
                            .and_then(retained_color_specification);
                    face.color_specifications.underline_operations = operations;
                }
                "overline" => {
                    if let Some(s) = val.as_utf8_str() {
                        face.overline = Some(true);
                        face.overline_color = Color::parse_with_platform(s, platform);
                    } else {
                        face.overline = Some(val.is_truthy());
                    }
                }
                "strike-through" => {
                    if let Some(s) = val.as_utf8_str() {
                        face.strike_through = Some(true);
                        face.strike_through_color = Color::parse_with_platform(s, platform);
                    } else {
                        face.strike_through = Some(val.is_truthy());
                    }
                }
                "inverse-video" => {
                    face.inverse_video = Some(val.is_truthy());
                }
                "extend" => {
                    face.extend = Some(val.is_truthy());
                }
                "inherit" => {
                    // Store the raw face_ref. Matches GNU's
                    // `merge_face_ref` (xfaces.c:2960-2980) which accepts
                    // any face_ref — symbol, list, or plist — and defers
                    // type dispatch to the recursive resolver.
                    face.inherit = if val.is_nil() || val.is_bare_symbol_named("nil") {
                        None
                    } else {
                        Some(*val)
                    };
                }
                "box" => {
                    // GNU `merge_face_ref` (`src/xfaces.c:2894-2905`) rejects
                    // invalid `:box` values (`0`, floats, unknown symbols) with
                    // `err = true` and leaves `to[LFACE_BOX_INDEX]` unchanged.
                    let parsed = parse_box_value_with_platform(val, platform);
                    if !matches!(parsed, FaceDecoration::Unspecified) {
                        face.box_border = parsed;
                    }
                }
                "distant-foreground" => {
                    if let Some(s) = val.as_utf8_str() {
                        face.distant_foreground =
                            realize_color_spec_with_platform(s, palette, platform);
                        face.color_specifications.distant_foreground =
                            retained_color_specification(SpecifiedColor::parse(s));
                    }
                }
                "foundry" => {
                    if val.is_string() {
                        face.foundry = Some(*val);
                    }
                }
                "width" => {
                    if let Some(s) = val.as_bare_symbol_name() {
                        face.width = FontWidth::from_symbol(s);
                    }
                }
                "stipple" => {
                    // Store the raw stipple spec — a `(WIDTH HEIGHT DATA)`
                    // cons, a bitmap file name, or a symbol. Realized to a
                    // `StipplePattern` in the layout bridge, mirroring GNU's
                    // `LFACE_STIPPLE_INDEX`.
                    //
                    // GNU `merge_face_ref`, QCstipple arm (src/xfaces.c:2934-2941),
                    // stores the value only when it is nil or `bitmap-spec-p`.
                    // Anything else sets `err`, which logs "Invalid face
                    // attribute" and leaves the attribute unspecified: an inline
                    // plist ignores a bad `:stipple`, and `signal_error` is
                    // reserved for `internal-set-lisp-face-attribute`.
                    if val.is_nil() || val.is_bare_symbol_named("nil") {
                        face.stipple = None;
                    } else if crate::emacs_core::builtins::bitmap_spec_p(*val) {
                        face.stipple = Some(*val);
                    }
                }
                _ => {}
            }

            i += 2;
        }

        face
    }
}

/// Shared property vocabulary for decoration parsing and dependency capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString)]
#[strum(serialize_all = "kebab-case")]
#[doc(hidden)]
pub enum DecorationProperty {
    Color,
    Style,
    Position,
    LineWidth,
}

impl DecorationProperty {
    #[doc(hidden)]
    pub fn from_value(value: Value) -> Option<Self> {
        value
            .as_bare_symbol_name()?
            .trim_start_matches(':')
            .parse()
            .ok()
    }

    #[doc(hidden)]
    pub fn applies_to(self, attribute: LFaceAttr) -> bool {
        match self {
            Self::Color | Self::Style => matches!(attribute, LFaceAttr::Box | LFaceAttr::Underline),
            Self::Position => attribute == LFaceAttr::Underline,
            Self::LineWidth => attribute == LFaceAttr::Box,
        }
    }
}

/// Capture the effectful portion of an underline plist without resolving any
/// colors. The sequence is shared by face clones and contains no Lisp Values.
#[doc(hidden)]
pub fn underline_color_operations(
    value: &Value,
) -> Option<std::sync::Arc<[UnderlineColorOperation]>> {
    if !value.is_cons() {
        return None;
    }
    let items = neovm_value::value::list_to_vec(value)?;
    Some(
        items
            .chunks_exact(2)
            .filter_map(|pair| {
                if DecorationProperty::from_value(pair[0]) != Some(DecorationProperty::Color) {
                    return None;
                }
                if pair[1].is_bare_symbol_named("foreground-color") {
                    Some(UnderlineColorOperation::Foreground)
                } else {
                    face_runtime_string(&pair[1])
                        .map(|text| UnderlineColorOperation::Lookup(SpecifiedColor::parse(&text)))
                }
            })
            .collect::<Vec<_>>()
            .into(),
    )
}

#[doc(hidden)]
pub fn underline_color_specification(
    value: &Value,
    operations: Option<&[UnderlineColorOperation]>,
) -> Option<SpecifiedColor> {
    if let Some(text) = face_runtime_string(value) {
        return Some(SpecifiedColor::parse(&text));
    }
    match operations?.last()? {
        UnderlineColorOperation::Lookup(specification) => Some(specification.clone()),
        UnderlineColorOperation::Foreground => None,
    }
}

/// Parse one `:underline` value from an anonymous attribute plist.
///
/// The colour is realized through the terminal palette, exactly as this
/// function's caller realizes `:foreground` and `:background`.  GNU realizes
/// all three through the same `map_tty_color` (src/xfaces.c:6748, :6777 for
/// the underline), and the writer emits the underline colour through
/// `TF_set_underline_color` (src/term.c:2119-2126); a `Color::parse` here
/// would produce a pixel with no terminal index, and the underline would
/// silently lose its colour on a terminal frame while keeping it in the GUI.
#[doc(hidden)]
pub fn parse_underline_value(
    value: &Value,
    palette: Option<&neomacs_display_protocol::TtyPalette>,
) -> FaceDecoration<Underline> {
    parse_underline_value_with_platform(
        value,
        palette,
        &neomacs_display_protocol::PlatformColorMap::default(),
    )
}

#[doc(hidden)]
pub fn parse_underline_value_with_platform(
    value: &Value,
    palette: Option<&neomacs_display_protocol::TtyPalette>,
    platform: &neomacs_display_protocol::PlatformColorMap,
) -> FaceDecoration<Underline> {
    match value.kind() {
        ValueKind::T => FaceDecoration::Enabled(Underline {
            style: UnderlineStyle::Line,
            color: None,
            position: UnderlinePosition::FontMetric,
        }),
        ValueKind::Nil => FaceDecoration::Disabled,
        _ if value.is_string() => {
            let Some(text) = face_runtime_string(value) else {
                return FaceDecoration::Unspecified;
            };
            FaceDecoration::Enabled(Underline {
                style: UnderlineStyle::Line,
                color: realize_color_spec_with_platform(&text, palette, platform),
                position: UnderlinePosition::FontMetric,
            })
        }
        ValueKind::Cons => {
            let Some(items) = neovm_value::value::list_to_vec(value) else {
                return FaceDecoration::Unspecified;
            };
            let mut style = UnderlineStyle::Line;
            let mut color = None;
            let mut position = UnderlinePosition::FontMetric;
            let mut i = 0;
            while i + 1 < items.len() {
                let key = DecorationProperty::from_value(items[i]);
                let item = &items[i + 1];
                match key {
                    Some(DecorationProperty::Color) => {
                        if item.is_bare_symbol_named("foreground-color") {
                            color = None;
                        } else if let Some(text) = face_runtime_string(item) {
                            color = realize_color_spec_with_platform(&text, palette, platform);
                        }
                    }
                    Some(DecorationProperty::Style) => {
                        if let Some(name) = item.as_bare_symbol_name() {
                            style =
                                UnderlineStyle::from_symbol(name).unwrap_or(UnderlineStyle::Line);
                        }
                    }
                    Some(DecorationProperty::Position) => {
                        position = UnderlinePosition::from_lisp(item);
                    }
                    _ => {}
                }
                i += 2;
            }
            FaceDecoration::Enabled(Underline {
                style,
                color,
                position,
            })
        }
        _ if value.is_truthy() => FaceDecoration::Enabled(Underline {
            style: UnderlineStyle::Line,
            color: None,
            position: UnderlinePosition::FontMetric,
        }),
        _ => FaceDecoration::Unspecified,
    }
}

#[inline]
fn box_sym_eq(value: Value, id: SymId) -> bool {
    neovm_value::value::eq_value(&value, &Value::from_sym_id(id))
}

#[inline]
fn box_style_from_sym_eq(value: Value) -> Option<BoxStyle> {
    if box_sym_eq(value, WellKnown::PressedButton.id()) {
        Some(BoxStyle::Pressed)
    } else if box_sym_eq(value, WellKnown::ReleasedButton.id()) {
        Some(BoxStyle::Raised)
    } else if box_sym_eq(value, WellKnown::FlatButton.id()) {
        Some(BoxStyle::Flat)
    } else {
        None
    }
}

/// Parse a Lisp `:box` attribute value into a tri-state [`FaceDecoration`].
///
/// Mirrors GNU Emacs 31.1 `merge_face_ref` (`src/xfaces.c:2894-2905`) and
/// `realize_gui_face` (`src/xfaces.c:6388-6478`):
/// - `nil` explicitly disables an inherited box (`FaceDecoration::Disabled`).
/// - `t` produces a 1 px simple box.
/// - Non-zero fixnum `N` produces a simple box with `vertical = abs(N)` and
///   `horizontal = N`; fixnum `0` is rejected (`FaceDecoration::Unspecified`).
/// - String `S` produces a 1 px simple box with color parsed from `S`.
/// - Direct `(VWIDTH . HWIDTH)` fixnum cons preserves both signed widths.
/// - Any other cons walks `while (CONSP (box))` (including improper plist
///   prefixes, stopping on non-cons tail or cycle), matching `:line-width`,
///   `:color` (strings only), and `:style` via `EQ`.
/// - Any other value (float, vector, unknown symbol) returns `Unspecified`.
#[doc(hidden)]
pub fn parse_box_value(value: &Value) -> FaceDecoration<BoxBorder> {
    parse_box_value_with_platform(
        value,
        &neomacs_display_protocol::PlatformColorMap::default(),
    )
}

#[doc(hidden)]
pub fn parse_box_value_with_platform(
    value: &Value,
    platform: &neomacs_display_protocol::PlatformColorMap,
) -> FaceDecoration<BoxBorder> {
    match value.kind() {
        ValueKind::T => FaceDecoration::Enabled(BoxBorder::uniform(None, 1, BoxStyle::Simple)),
        ValueKind::Nil => FaceDecoration::Disabled,
        ValueKind::Fixnum(n) if n != 0 => {
            FaceDecoration::Enabled(BoxBorder::uniform(None, n as i32, BoxStyle::Simple))
        }
        ValueKind::Fixnum(_) => FaceDecoration::Unspecified,
        _ if value.is_string() => {
            let Some(text) = face_runtime_string(value) else {
                return FaceDecoration::Unspecified;
            };
            FaceDecoration::Enabled(BoxBorder::uniform(
                Color::parse_with_platform(&text, platform),
                1,
                BoxStyle::Simple,
            ))
        }
        ValueKind::Cons => {
            // Direct `(VWIDTH . HWIDTH)` pair (xfaces.c:6410-6418):
            // `car` is `box_vertical_line_width`, `cdr` is `box_horizontal_line_width`.
            if let Some(v) = value.cons_car().as_fixnum()
                && let Some(h) = value.cons_cdr().as_fixnum()
            {
                return FaceDecoration::Enabled(BoxBorder::pair(
                    None,
                    v as i32,
                    h as i32,
                    BoxStyle::Simple,
                ));
            }
            let mut border = BoxBorder::uniform(None, 1, BoxStyle::Simple);
            let mut cur = *value;
            let mut slow = cur;
            let mut step = 0usize;
            while cur.is_cons() {
                let key = cur.cons_car();
                cur = cur.cons_cdr();
                if !cur.is_cons() {
                    break;
                }
                let item = cur.cons_car();
                cur = cur.cons_cdr();
                if box_sym_eq(key, WellKnown::KeywordLineWidth.id()) {
                    match item.kind() {
                        ValueKind::Fixnum(n) if n != 0 => {
                            let w = n as i32;
                            border.width = w;
                            border.vertical_width = w.saturating_abs();
                        }
                        ValueKind::Cons => {
                            let pair_car = item.cons_car();
                            let pair_cdr = item.cons_cdr();
                            // GNU xfaces.c:6444-6446: `XCAR` is `box_vertical_line_width`,
                            // `XCDR` is `box_horizontal_line_width`.
                            if let Some(v) = pair_car.as_fixnum()
                                && let Some(h) = pair_cdr.as_fixnum()
                            {
                                border.vertical_width = v as i32;
                                border.width = h as i32;
                            }
                        }
                        _ => {}
                    }
                } else if box_sym_eq(key, WellKnown::KeywordColor.id()) {
                    // GNU xfaces.c:6453-6461: `:color` is `STRINGP` only;
                    // non-strings (nil, symbols) leave any earlier color intact.
                    if item.is_string() {
                        border.color = parse_color_value_with_platform(&item, platform);
                    }
                } else if box_sym_eq(key, WellKnown::KeywordStyle.id())
                    && let Some(specified) = box_style_from_sym_eq(item)
                {
                    border.style = specified;
                }
                step += 1;
                if step % 2 == 0 && slow.is_cons() {
                    slow = slow.cons_cdr();
                    if slow.is_cons() {
                        slow = slow.cons_cdr();
                    }
                }
                if cur.is_cons() && neovm_value::value::eq_value(&cur, &slow) {
                    break;
                }
            }
            FaceDecoration::Enabled(border)
        }
        _ => FaceDecoration::Unspecified,
    }
}

#[doc(hidden)]
pub fn face_runtime_string(value: &Value) -> Option<String> {
    value
        .as_lisp_string()
        .map(|ls| neovm_value::emacs_char::to_utf8_lossy(ls.as_bytes()))
}

#[doc(hidden)]
pub fn parse_color_value(value: &Value) -> Option<Color> {
    face_runtime_string(value).as_deref().and_then(Color::parse)
}

#[doc(hidden)]
pub fn parse_color_value_with_platform(
    value: &Value,
    platform: &neomacs_display_protocol::PlatformColorMap,
) -> Option<Color> {
    face_runtime_string(value)
        .as_deref()
        .and_then(|spec| Color::parse_with_platform(spec, platform))
}

// ---------------------------------------------------------------------------
// FaceTable
// ---------------------------------------------------------------------------

/// Global face registry.
#[derive(Clone)]
pub struct FaceTable {
    /// Shared copy-on-write storage.
    ///
    /// `FaceResolver::new_with_font_sizing` clones the table ONCE PER
    /// REDISPLAY (twice, in fact -- the engine and the window-params paths
    /// each build a resolver), and with plain ownership that was a deep copy
    /// of every `Face`: 7.7% of a real typing session went to `Face::clone`,
    /// plus the memmove traffic to carry it. Behind `Rc` the same clone is a
    /// refcount bump, and the rare mutation paths (face materialization)
    /// pay a one-time copy via `Rc::make_mut`.
    ///
    /// GC safety is unchanged: the keys are `Value`s, rooted through
    /// `collect_gc_roots` on the CONTEXT's handle, and a resolver's shared
    /// handle aliases the same allocation for the duration of one redisplay
    /// -- exactly the lifetime the old bitwise deep copy had.
    pub faces: std::rc::Rc<FaceStorage>,
    /// Frame lface identity to the symbol naming that face.
    ///
    /// GNU display vectors carry the numeric lface index, not a name.  Keep
    /// that identity beside the derived runtime face table so redisplay never
    /// needs a global id -> String reverse cache or a mirror-module lookup.
    pub(crate) lisp_face_refs: std::rc::Rc<HashMap<LispFaceId, Value>>,
    /// The terminal's `tty-color-alist` at the moment this table was realized,
    /// empty on a GUI frame.
    ///
    /// It travels WITH the table because it is the thing the table was realized
    /// against: every consumer that clones the table to realize one more face
    /// -- an anonymous attribute plist from a text property, an overlay, or
    /// `face-remapping-alist` -- must realize it against the same palette the
    /// named faces used, and GNU guarantees that by realizing all of them
    /// through one `map_tty_color` (src/xfaces.c:6620-6694).
    pub(crate) tty_palette: std::rc::Rc<neomacs_display_protocol::TtyPalette>,
}

/// Native palette identity for an eligible Rows attempt.
///
/// Existing exact global face count and realization epoch cover definition
/// refreshes through the sealed recorded-writer seam. The palette additionally
/// rejects a reentrant full refresh captured after its count was recorded but
/// before its replacement table was installed. Its Weak control block prevents
/// address ABA without retaining Lisp-valued definitions. Unlike Weak handles
/// to those definitions, retaining this handle cannot make their Rc::make_mut
/// operations dissociate storage during later ordinary face mutations.
/// Palette replacement always assigns a fresh Rc, never Rc::make_mut.
#[cfg_attr(feature = "test-support", visibility::make(pub))]
#[derive(Debug)]
pub(crate) struct FaceTableIdentity {
    tty_palette: std::rc::Weak<neomacs_display_protocol::TtyPalette>,
}

static_assertions::assert_not_impl_any!(FaceTableIdentity: Send, Sync);

impl FaceTableIdentity {
    #[doc(hidden)]
    pub fn matches(&self, table: &FaceTable) -> bool {
        // The retained Weak pins this control block, so allocator address
        // reuse cannot make a replacement palette compare equal. No palette
        // or Lisp-object header is dereferenced here.
        std::ptr::eq(
            self.tty_palette.as_ptr(),
            std::rc::Rc::as_ptr(&table.tty_palette),
        )
    }
}

/// Copy-on-write definition storage: the map plus the traced-root memo for
/// exactly this snapshot. `update_faces` mutates through `Rc::make_mut`:
/// in place while unshared, one reallocation when a resolver still pins the
/// previous snapshot — so the memo beside a map can only ever be read
/// alongside the content it was derived from (an in-place edit resets the
/// cell first), and keeping it beside the map leaves `FaceTable`'s inline
/// footprint (and the Context layout after it) untouched. GNU pays no
/// equivalent walk — lface definitions live on symbol plists the obarray
/// already roots (`Finternal_set_lisp_face_plist`, src/xfaces.c:1262-1280).
#[derive(Clone)]
#[doc(hidden)]
pub struct FaceStorage {
    pub map: HashMap<Value, Face>,
    pub(crate) roots: std::cell::OnceCell<std::rc::Rc<[Value]>>,
    pub(crate) platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
}

/// Copied census of an `Rc` control block (test-support only): strong/weak
/// counts and the allocation address. It carries no handle to the pointee, so
/// an oracle can assert identity/ownership without exporting heap `Value`s.
#[cfg(feature = "test-support")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RcCensus {
    pub strong: usize,
    pub weak: usize,
    pub addr: usize,
}

#[cfg(feature = "test-support")]
impl RcCensus {
    fn of<T>(rc: &std::rc::Rc<T>) -> Self {
        Self {
            strong: std::rc::Rc::strong_count(rc),
            weak: std::rc::Rc::weak_count(rc),
            addr: std::rc::Rc::as_ptr(rc).addr(),
        }
    }
}

impl FaceTable {
    pub fn new() -> Self {
        let mut table = Self {
            faces: std::rc::Rc::new(FaceStorage {
                map: HashMap::new(),
                roots: std::cell::OnceCell::new(),
                platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            }),
            lisp_face_refs: std::rc::Rc::new(HashMap::new()),
            tty_palette: std::rc::Rc::new(neomacs_display_protocol::TtyPalette::default()),
        };
        table.register_standard_faces();
        table
    }

    /// Capture existing native palette identity for an eligible Rows attempt.
    /// The consumer must also retain exact face count and realization epoch.
    /// No definition-storage Weak, source contents, roots or new stamp is kept.
    ///
    /// LEAD 09:3xZ X2: the only cross-crate caller is the display face oracle,
    /// so the method shares FaceTableIdentity's test-support A-prime class; the
    /// production surface stays pub(crate), and eval's own rows observation
    /// stays in-crate.
    #[doc(hidden)]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn rows_snapshot_identity(&self) -> FaceTableIdentity {
        FaceTableIdentity {
            tty_palette: std::rc::Rc::downgrade(&self.tty_palette),
        }
    }

    /// Whether both immutable snapshots still refer to the same definitions.
    /// Used across Lisp callbacks to distinguish harmless changes in another
    /// frame from replacement of this frame's authoritative derived snapshot.
    #[doc(hidden)]
    pub fn shares_definitions_with(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.faces, &other.faces)
            && std::rc::Rc::ptr_eq(&self.lisp_face_refs, &other.lisp_face_refs)
    }

    /// Whether both tables alias the same immutable copy-on-write storage, so
    /// every pure fold of one (a named face's merged specification, a composed
    /// source) is valid for the other.
    ///
    /// Mutations replace storage through `Rc::make_mut`, which reallocates as
    /// soon as a resolver pins the previous snapshot, so identity equality
    /// implies content equality. GNU fills the same role with the `face_change`
    /// stamps: a frame's face cache is reused across redisplays and freed only
    /// when a definition changes (`bool face_change`, src/xfaces.c:349;
    /// `f->face_change`, src/xfaces.c:746; the invalidation comment,
    /// src/xfaces.c:3098-3105; the cache-empty rebuild in `init_iterator`,
    /// src/xfaces.c:6958-6962).
    pub fn same_snapshot(&self, other: &Self) -> bool {
        self.shares_definitions_with(other)
            && std::rc::Rc::ptr_eq(&self.tty_palette, &other.tty_palette)
    }

    /// The root list for the current immutable `faces` snapshot, derived on
    /// first trace and served from the storage's memo thereafter. A
    /// definition write can never change a shared allocation in place
    /// (`update_faces` reallocates as soon as the storage is shared, and an
    /// unshared edit resets the cell), so an entry beside the map it was
    /// derived from can never go stale.
    #[doc(hidden)]
    pub fn traced_roots(&self) -> std::rc::Rc<[Value]> {
        self.faces
            .roots
            .get_or_init(|| {
                let mut roots = Vec::new();
                roots.extend(self.faces.map.keys().copied());
                for face in self.faces.map.values() {
                    face.trace_roots(&mut roots);
                }
                roots.into()
            })
            .clone()
    }

    /// The palette this table's faces were realized against, or `None` on a
    /// GUI frame -- where a realized colour IS the pixel and no palette exists.
    #[must_use]
    pub fn tty_palette(&self) -> Option<&neomacs_display_protocol::TtyPalette> {
        (!self.tty_palette.is_empty()).then(|| &*self.tty_palette)
    }

    /// Record the terminal palette this table was realized against.
    pub fn set_tty_palette(&mut self, palette: neomacs_display_protocol::TtyPalette) {
        self.tty_palette = std::rc::Rc::new(palette);
    }

    /// The platform logical color table this table's faces were realized against.
    #[must_use]
    pub fn platform_colors(&self) -> &neomacs_display_protocol::PlatformColorMap {
        &self.faces.platform_colors
    }

    /// Cheap shared handle to the platform logical color table.
    #[must_use]
    pub fn platform_colors_arc(
        &self,
    ) -> std::sync::Arc<neomacs_display_protocol::PlatformColorMap> {
        std::sync::Arc::clone(&self.faces.platform_colors)
    }

    /// Record the platform logical color table this table was realized against.
    ///
    /// [`FrameManager::platform_colors`] is the sole World-owned authority;
    /// `FaceStorage::platform_colors` carries a derived `Arc`-shared snapshot
    /// for layout and face-resolver consumers that hold only `&FaceTable`.
    pub fn set_platform_colors(
        &mut self,
        platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    ) {
        if !std::sync::Arc::ptr_eq(&self.faces.platform_colors, &platform_colors) {
            std::rc::Rc::make_mut(&mut self.faces).platform_colors = platform_colors;
        }
    }

    /// Whether this table's derived platform color snapshot aliases `authority`.
    #[must_use]
    pub fn platform_colors_ptr_eq(
        &self,
        authority: &std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
    ) -> bool {
        std::sync::Arc::ptr_eq(&self.faces.platform_colors, authority)
    }

    /// Test-support copied census of the lisp-face-reference map's control
    /// block: strong/weak counts plus the allocation address. No handle to the
    /// map or its heap `Value`s leaves the table.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn lisp_face_refs_census_for_test(&self) -> RcCensus {
        RcCensus::of(&self.lisp_face_refs)
    }

    /// Test-support copied census of the realized terminal palette's control
    /// block. Carries no handle to the pointee.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub fn tty_palette_census_for_test(&self) -> RcCensus {
        RcCensus::of(&self.tty_palette)
    }

    /// Register the standard Emacs faces.
    #[doc(hidden)]
    pub fn register_standard_faces(&mut self) {
        // default face
        let mut default = Face::new("default");
        // GNU realizes the TTY default face with FACE_TTY_DEFAULT_FG_COLOR /
        // FACE_TTY_DEFAULT_BG_COLOR, exposed to Lisp as "unspecified-fg" /
        // "unspecified-bg".  Keep these colors unset here so the display
        // realization layer can preserve the terminal-default sentinel.
        default.weight = Some(FontWeight::NORMAL);
        default.slant = Some(FontSlant::Normal);
        self.define("default", default);

        // bold
        let mut bold = Face::new("bold");
        bold.weight = Some(FontWeight::BOLD);
        bold.inherit = Some(face_symbol_value("default"));
        self.define("bold", bold);

        // italic
        let mut italic = Face::new("italic");
        italic.slant = Some(FontSlant::Italic);
        italic.inherit = Some(face_symbol_value("default"));
        self.define("italic", italic);

        // bold-italic
        let mut bold_italic = Face::new("bold-italic");
        bold_italic.weight = Some(FontWeight::BOLD);
        bold_italic.slant = Some(FontSlant::Italic);
        bold_italic.inherit = Some(face_symbol_value("default"));
        self.define("bold-italic", bold_italic);

        // underline
        let mut underline = Face::new("underline");
        underline.underline = FaceDecoration::Enabled(Underline {
            style: UnderlineStyle::Line,
            color: None,
            position: UnderlinePosition::FontMetric,
        });
        underline.inherit = Some(face_symbol_value("default"));
        self.define("underline", underline);

        // fixed-pitch
        let mut fixed_pitch = Face::new("fixed-pitch");
        fixed_pitch.inherit = Some(face_symbol_value("default"));
        self.define("fixed-pitch", fixed_pitch);

        // variable-pitch
        let mut variable_pitch = Face::new("variable-pitch");
        variable_pitch.inherit = Some(face_symbol_value("default"));
        self.define("variable-pitch", variable_pitch);

        // mode-line
        let mut mode_line = Face::new("mode-line");
        mode_line.foreground = Some(Color::rgb(0, 0, 0));
        mode_line.background = Some(Color::rgb(192, 192, 192));
        mode_line.weight = Some(FontWeight::NORMAL);
        mode_line.box_border =
            FaceDecoration::Enabled(BoxBorder::uniform(None, 1, BoxStyle::Raised));
        self.define("mode-line", mode_line);

        // mode-line-active
        let mut mode_line_active = Face::new("mode-line-active");
        mode_line_active.inherit = Some(face_symbol_value("mode-line"));
        self.define("mode-line-active", mode_line_active);

        // mode-line-inactive
        let mut mode_line_inactive = Face::new("mode-line-inactive");
        mode_line_inactive.foreground = Some(Color::rgb(64, 64, 64));
        mode_line_inactive.background = Some(Color::rgb(224, 224, 224));
        mode_line_inactive.weight = Some(FontWeight::NORMAL);
        self.define("mode-line-inactive", mode_line_inactive);

        // mode-line-highlight
        let mut mode_line_highlight = Face::new("mode-line-highlight");
        mode_line_highlight.box_border = FaceDecoration::Enabled(BoxBorder::uniform(
            Some(Color::rgb(64, 64, 64)),
            2,
            BoxStyle::Raised,
        ));
        mode_line_highlight.inherit = Some(face_symbol_value("highlight"));
        self.define("mode-line-highlight", mode_line_highlight);

        // mode-line-emphasis
        let mut mode_line_emphasis = Face::new("mode-line-emphasis");
        mode_line_emphasis.weight = Some(FontWeight::BOLD);
        self.define("mode-line-emphasis", mode_line_emphasis);

        // mode-line-buffer-id
        let mut mode_line_buffer_id = Face::new("mode-line-buffer-id");
        mode_line_buffer_id.weight = Some(FontWeight::BOLD);
        self.define("mode-line-buffer-id", mode_line_buffer_id);

        // header-line
        let mut header = Face::new("header-line");
        header.inherit = Some(face_symbol_value("mode-line"));
        self.define("header-line", header);

        // header-line-highlight
        let mut header_line_highlight = Face::new("header-line-highlight");
        header_line_highlight.inherit = Some(face_symbol_value("mode-line-highlight"));
        self.define("header-line-highlight", header_line_highlight);

        // header-line-active
        let mut header_line_active = Face::new("header-line-active");
        header_line_active.inherit = Some(face_symbol_value("header-line"));
        self.define("header-line-active", header_line_active);

        // header-line-inactive
        let mut header_line_inactive = Face::new("header-line-inactive");
        header_line_inactive.inherit = Some(face_symbol_value("header-line"));
        self.define("header-line-inactive", header_line_inactive);

        // highlight
        let mut highlight = Face::new("highlight");
        highlight.background = Some(Color::rgb(180, 210, 240));
        self.define("highlight", highlight);

        // region
        let mut region = Face::new("region");
        region.background = Some(Color::rgb(100, 149, 237));
        region.extend = Some(true);
        self.define("region", region);

        // minibuffer-prompt
        let mut prompt = Face::new("minibuffer-prompt");
        prompt.foreground = Some(Color::rgb(0, 0, 128));
        prompt.weight = Some(FontWeight::BOLD);
        self.define("minibuffer-prompt", prompt);

        // cursor
        let mut cursor = Face::new("cursor");
        cursor.background = Some(Color::rgb(0, 0, 0));
        self.define("cursor", cursor);

        // fringe
        let mut fringe = Face::new("fringe");
        fringe.background = Some(Color::rgb(240, 240, 240));
        self.define("fringe", fringe);

        // vertical-border
        let mut vertical_border = Face::new("vertical-border");
        vertical_border.inherit = Some(face_symbol_value("mode-line-inactive"));
        self.define("vertical-border", vertical_border);

        // scroll-bar
        self.define("scroll-bar", Face::new("scroll-bar"));

        // border
        self.define("border", Face::new("border"));

        // internal-border
        self.define("internal-border", Face::new("internal-border"));

        // child-frame-border
        self.define("child-frame-border", Face::new("child-frame-border"));

        // line-number
        let mut line_num = Face::new("line-number");
        line_num.foreground = Some(Color::rgb(160, 160, 160));
        line_num.inherit = Some(face_symbol_value("default"));
        self.define("line-number", line_num);

        // line-number-current-line
        let mut line_num_cur = Face::new("line-number-current-line");
        line_num_cur.foreground = Some(Color::rgb(0, 0, 0));
        line_num_cur.weight = Some(FontWeight::BOLD);
        line_num_cur.inherit = Some(face_symbol_value("line-number"));
        self.define("line-number-current-line", line_num_cur);

        // shadow
        let mut shadow = Face::new("shadow");
        shadow.foreground = Some(Color::rgb(128, 128, 128));
        self.define("shadow", shadow);

        // mouse
        self.define("mouse", Face::new("mouse"));

        // tool-bar
        let mut tool_bar = Face::new("tool-bar");
        tool_bar.foreground = Some(Color::rgb(0, 0, 0));
        tool_bar.background = Some(Color::rgb(191, 191, 191));
        tool_bar.box_border =
            FaceDecoration::Enabled(BoxBorder::uniform(None, 1, BoxStyle::Raised));
        self.define("tool-bar", tool_bar);

        // tab-bar
        let mut tab_bar = Face::new("tab-bar");
        tab_bar.foreground = Some(Color::rgb(0, 0, 0));
        tab_bar.background = Some(Color::rgb(217, 217, 217));
        tab_bar.inherit = Some(face_symbol_value("variable-pitch"));
        self.define("tab-bar", tab_bar);

        // tab-line
        let mut tab_line = Face::new("tab-line");
        tab_line.foreground = Some(Color::rgb(0, 0, 0));
        tab_line.background = Some(Color::rgb(217, 217, 217));
        tab_line.inherit = Some(face_symbol_value("variable-pitch"));
        self.define("tab-line", tab_line);

        // error
        let mut error = Face::new("error");
        error.foreground = Some(Color::rgb(255, 0, 0));
        error.weight = Some(FontWeight::BOLD);
        self.define("error", error);

        // warning
        let mut warning = Face::new("warning");
        warning.foreground = Some(Color::rgb(255, 165, 0));
        warning.weight = Some(FontWeight::BOLD);
        self.define("warning", warning);

        // success
        let mut success = Face::new("success");
        success.foreground = Some(Color::rgb(0, 128, 0));
        success.weight = Some(FontWeight::BOLD);
        self.define("success", success);

        // font-lock faces
        self.define_font_lock(
            "font-lock-comment-face",
            Color::rgb(128, 128, 128),
            Some(FontSlant::Italic),
        );
        self.define_font_lock("font-lock-string-face", Color::rgb(0, 128, 0), None);
        self.define_font_lock("font-lock-keyword-face", Color::rgb(128, 0, 128), None);
        self.define_font_lock("font-lock-function-name-face", Color::rgb(0, 0, 255), None);
        self.define_font_lock(
            "font-lock-variable-name-face",
            Color::rgb(139, 69, 19),
            None,
        );
        self.define_font_lock("font-lock-type-face", Color::rgb(0, 128, 0), None);
        self.define_font_lock("font-lock-constant-face", Color::rgb(0, 128, 128), None);
        self.define_font_lock("font-lock-builtin-face", Color::rgb(128, 0, 128), None);
        self.define_font_lock("font-lock-preprocessor-face", Color::rgb(128, 128, 0), None);
        self.define_font_lock("font-lock-negation-char-face", Color::rgb(255, 0, 0), None);
        self.define_font_lock("font-lock-warning-face", Color::rgb(255, 165, 0), None);
        self.define_font_lock(
            "font-lock-doc-face",
            Color::rgb(128, 128, 0),
            Some(FontSlant::Italic),
        );

        // isearch
        let mut isearch = Face::new("isearch");
        isearch.foreground = Some(Color::rgb(255, 255, 255));
        isearch.background = Some(Color::rgb(205, 92, 92));
        self.define("isearch", isearch);

        // lazy-highlight
        let mut lazy = Face::new("lazy-highlight");
        lazy.background = Some(Color::rgb(175, 238, 238));
        self.define("lazy-highlight", lazy);

        // trailing-whitespace
        let mut tw = Face::new("trailing-whitespace");
        tw.background = Some(Color::rgb(255, 0, 0));
        self.define("trailing-whitespace", tw);

        // region (active selection)
        let mut region = Face::new("region");
        region.background = Some(Color::rgb(60, 100, 180));
        region.foreground = Some(Color::rgb(255, 255, 255));
        self.define("region", region);

        // isearch (current search match)
        let mut isearch = Face::new("isearch");
        isearch.background = Some(Color::rgb(255, 200, 50));
        isearch.foreground = Some(Color::rgb(0, 0, 0));
        self.define("isearch", isearch);

        // lazy-highlight (other search matches)
        let mut lazy = Face::new("lazy-highlight");
        lazy.background = Some(Color::rgb(150, 180, 220));
        self.define("lazy-highlight", lazy);

        // show-paren-match
        let mut spm = Face::new("show-paren-match");
        spm.background = Some(Color::rgb(180, 210, 255));
        spm.weight = Some(FontWeight::BOLD);
        self.define("show-paren-match", spm);

        // show-paren-mismatch
        let mut spmm = Face::new("show-paren-mismatch");
        spmm.foreground = Some(Color::rgb(255, 255, 255));
        spmm.background = Some(Color::rgb(160, 0, 0));
        self.define("show-paren-mismatch", spmm);

        // link
        let mut link = Face::new("link");
        link.foreground = Some(Color::rgb(0, 0, 238));
        link.underline = FaceDecoration::Enabled(Underline {
            style: UnderlineStyle::Line,
            color: None,
            position: UnderlinePosition::FontMetric,
        });
        self.define("link", link);
    }

    #[doc(hidden)]
    pub fn define_font_lock(&mut self, name: &str, fg: Color, slant: Option<FontSlant>) {
        let mut face = Face::new(name);
        face.foreground = Some(fg);
        if let Some(s) = slant {
            face.slant = Some(s);
        }
        face.inherit = Some(face_symbol_value("default"));
        self.define(name, face);
    }

    /// Apply `edit` to a private copy of the definitions and publish it as
    /// fresh immutable storage. Every write reallocates rather than mutating
    /// shared cells in place: holders of the previous snapshot keep their
    /// content, and storage identity (`same_snapshot`, the roots memo) stays
    /// a proof of content equality unconditionally, not only while a
    /// resolver pins the old table. Definition writes are one slot each,
    /// like GNU's per-attribute ASET (`Finternal_set_lisp_face_plist`,
    /// src/xfaces.c:1262-1280; the attribute write, xfaces.c:3767-3773):
    /// `Rc::make_mut` edits in place while the storage is unshared and
    /// reallocates only when a resolver still pins the previous snapshot,
    /// so a font-lock burst of sets stays O(1) per set instead of paying
    /// a full-map copy each time. Either way the memo restarts from the
    /// edited content.
    #[doc(hidden)]
    pub fn update_faces(&mut self, edit: impl FnOnce(&mut HashMap<Value, Face>)) {
        let storage = std::rc::Rc::make_mut(&mut self.faces);
        storage.roots = std::cell::OnceCell::new();
        edit(&mut storage.map);
    }

    /// Define or update a face.
    pub fn define(&mut self, name: &str, face: Face) {
        self.define_symbol(face_symbol_value(name), face);
    }

    /// Define or update a face keyed by its exact symbol identity (preserving
    /// uninterned face symbols without interning into `obarray`).
    pub fn define_symbol(&mut self, face_ref: Value, face: Face) {
        self.update_faces(|faces| {
            faces.insert(face_ref, face);
        });
    }

    /// Define a runtime face together with its frame-local GNU Lisp face id.
    pub fn define_lisp_face(&mut self, id: LispFaceId, name: &str, face: Face) {
        self.define_lisp_face_symbol(id, face_symbol_value(name), face);
    }

    /// Define a runtime face together with its frame-local GNU Lisp face id,
    /// preserving exact symbol identity (including uninterned face symbols).
    pub fn define_lisp_face_symbol(&mut self, id: LispFaceId, face_ref: Value, face: Face) {
        self.update_faces(|faces| {
            faces.insert(face_ref, face);
        });
        std::rc::Rc::make_mut(&mut self.lisp_face_refs).insert(id, face_ref);
    }

    /// Typed face reference for a frame-local GNU Lisp face id.
    pub fn lisp_face_ref(&self, id: LispFaceId) -> Option<Value> {
        self.lisp_face_refs.get(&id).copied()
    }

    /// Ensure a face exists (create empty if not present).
    pub fn ensure_face(&mut self, name: &str) {
        self.ensure_face_symbol(face_symbol_value(name), name);
    }

    /// Ensure a face exists keyed by its symbol identity (preserving
    /// uninterned face symbols without interning `name` into `obarray`).
    pub fn ensure_face_symbol(&mut self, symbol: Value, name: &str) {
        self.update_faces(|faces| {
            faces.entry(symbol).or_insert_with(|| Face::new(name));
        });
    }

    /// Update a single attribute on a face.
    /// Creates the face if it doesn't exist.
    /// Returns true if the face was actually modified.
    pub fn set_attribute(&mut self, name: &str, attr: LFaceAttr, value: FaceAttrValue) -> bool {
        self.ensure_face(name);
        let key = face_symbol_value(name);
        let mut modified = false;
        self.update_faces(|faces| {
            modified = faces.get_mut(&key).unwrap().set_attribute(attr, value);
        });
        modified
    }

    /// Look up a face by name.
    pub fn get(&self, name: &str) -> Option<&Face> {
        self.faces.map.get(&face_symbol_value(name))
    }

    /// [`Self::get`] for a fixed GNU face spelling.
    ///
    /// The per-redisplay chrome and frame parameter paths looked faces up by
    /// printed name and re-interned the spelling at each layout pass.
    pub fn get_fixed(&self, symbol: &neovm_value::intern::WellKnown) -> Option<&Face> {
        self.faces.map.get(&Value::symbol(symbol))
    }

    /// Resolve a face name, merging inherited faces.
    /// Returns a fully-specified face with all inherited attributes filled in.
    pub fn resolve(&self, name: &str) -> Face {
        self.resolve_depth(name, 0)
    }

    /// Foreground and background of the `default` face as sRGB pixels.
    ///
    /// GNU's `lookup_image` maps a negative face id to `DEFAULT_FACE_ID` and
    /// reads `face->foreground`/`face->background` (image.c), so this is the
    /// answer both the image cache key and the display-side default face need.
    /// It lived only in the layout engine, and the image builtins substituted
    /// zeros — giving one image spec two different cache keys, hence two
    /// decodes of the same file.
    ///
    /// The unset case keeps GNU's black-on-white default. Callers that must
    /// preserve the TTY `unspecified-fg`/`unspecified-bg` sentinel look at the
    /// `Face` itself; this returns the realized pixels only.
    #[must_use]
    pub fn default_face_colors(&self) -> (u32, u32) {
        // GNU reads `Vdefault_face`'s realized face; `default` is a DEFSYM
        // static. This helper runs on every layout pass, and the by-name
        // spelling re-interned the fixed name at each call.
        static DEFAULT_FACE: WellKnown = WellKnown::Default;
        let default = self.resolve_fixed_symbol(&DEFAULT_FACE);
        (
            default.foreground.map_or(0x000000, Color::to_pixel),
            default.background.map_or(0x00FF_FFFF, Color::to_pixel),
        )
    }

    /// Resolve an actual bare symbol producer with the same spelling fallback
    /// as `resolve`. Unsupported/non-UTF8 values remain the caller's fallback.
    pub fn resolve_producer(&self, value: Value) -> Option<Face> {
        let producer = ProducerSymbolName::from_value(value)?;
        Some(self.resolve_producer_depth(&producer, 0))
    }

    /// Resolve a module-owned fixed spelling by its DEFSYM id.
    /// The ordinary string constructor's tags/accounting are preserved once.
    pub fn resolve_fixed_symbol(&self, symbol: &neovm_value::intern::WellKnown) -> Face {
        let key = Value::symbol(symbol);
        self.resolve_key_depth(symbol.name(), key, 0)
    }

    #[doc(hidden)]
    pub fn resolve_depth(&self, name: &str, depth: usize) -> Face {
        if depth > 10 {
            return Face::new(name);
        }
        let key = face_symbol_value(name);
        self.resolve_key_depth(name, key, depth)
    }

    #[doc(hidden)]
    pub fn resolve_producer_depth(&self, producer: &ProducerSymbolName, depth: usize) -> Face {
        let name = producer.spelling();
        if depth > 10 {
            return Face::new(name);
        }
        let key = Value::symbol(producer);
        self.resolve_key_depth(name, key, depth)
    }

    // Keep the original pure clone/merge kernel in both entry bodies. Inlining
    // avoids a new shared out-of-line adapter on existing name-only callers.
    #[inline(always)]
    #[doc(hidden)]
    pub fn resolve_key_depth(&self, name: &str, key: Value, depth: usize) -> Face {
        let Some(face) = self.faces.map.get(&key) else {
            return Face::new(name);
        };

        let mut result = face.clone();

        // Apply inheritance. Mirrors GNU `merge_face_vectors` (xfaces.c:2310)
        // which calls `merge_face_ref(from[LFACE_INHERIT_INDEX], to, ...)` —
        // the raw face_ref value is resolved recursively by shape
        // (symbol / list of face_refs / plist of attributes).
        if let Some(inherit_ref) = face.inherit {
            let parent = self.resolve_face_ref(inherit_ref, depth + 1);
            // Parent provides defaults — face overrides.
            result = parent.merge(&result);
        }

        result
    }

    /// Recursively resolve a face_ref value into a `Face` by inheritance.
    ///
    /// Dispatches on the value shape, mirroring GNU `merge_face_ref`
    /// (xfaces.c:2700-3025):
    /// - `nil` / unset → empty face
    /// - symbol → named face lookup (`resolve_depth`)
    /// - list with keyword head → attribute plist (`Face::from_plist`),
    ///   plus recursive resolution of its own `:inherit`
    /// - list with non-keyword head → list of face_refs, merged left-to-right
    ///   (first takes precedence, matching xfaces.c:3005-3014)
    pub fn resolve_reference(&self, face_ref: Value) -> Face {
        self.resolve_face_ref(face_ref, 0)
    }

    #[doc(hidden)]
    pub fn resolve_face_ref(&self, face_ref: Value, depth: usize) -> Face {
        if depth > 40 {
            return Face::default();
        }
        if face_ref.is_nil() || face_ref.is_bare_symbol_named("nil") {
            return Face::default();
        }
        if let Some(producer) = ProducerSymbolName::from_value(face_ref) {
            return self.resolve_producer_depth(&producer, depth);
        }
        let Some(items) = neovm_value::value::list_to_vec(&face_ref) else {
            return Face::default();
        };
        if items.is_empty() {
            return Face::default();
        }
        let first_is_keyword = items[0]
            .as_bare_symbol_name()
            .is_some_and(|s| s.starts_with(':'));
        if first_is_keyword {
            // Attribute plist. Parse own attributes, then recursively
            // merge its :inherit chain as parent (parent provides
            // defaults; own attributes already take precedence).
            let own = Face::from_plist_realized_with_platform(
                "--inline--",
                &items,
                None,
                self.platform_colors(),
            );
            let parent = match own.inherit {
                Some(inherit_ref) => self.resolve_face_ref(inherit_ref, depth + 1),
                None => Face::default(),
            };
            parent.merge(&own)
        } else {
            // List of face_refs: merge right-to-left so the head
            // (left-most entry) takes precedence — matches GNU
            // xfaces.c:3005-3014 which merges XCDR first, then XCAR.
            let mut result = Face::default();
            for item in items.iter().rev() {
                let next = self.resolve_face_ref(*item, depth + 1);
                result = result.merge(&next);
            }
            result
        }
    }

    /// Resolve face for text: merge a list of face names in order.
    /// Uses raw (non-resolved) faces for overlaying, so only explicitly
    /// set attributes override — inherited attributes don't clobber.
    pub fn merge_faces(&self, face_names: &[&str]) -> Face {
        let default = self.resolve("default");
        let mut result = default;

        for name in face_names {
            // Use the raw face definition (not resolved), so inherited
            // attributes from the parent don't override prior merges.
            if let Some(face) = self.faces.map.get(&face_symbol_value(name)) {
                result = result.merge(face);
            }
        }

        result
    }

    /// List all defined face names.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn face_list(&self) -> Vec<String> {
        self.faces
            .map
            .keys()
            .filter_map(|value| value.as_bare_symbol_name().map(str::to_string))
            .collect()
    }

    /// Number of defined faces.
    pub fn len(&self) -> usize {
        self.faces.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.faces.map.is_empty()
    }

    // pdump accessors
    #[doc(hidden)]
    pub fn dump_faces_by_sym_id(&self) -> Vec<(SymId, Face)> {
        self.faces
            .map
            .iter()
            .filter_map(|(name, face)| name.as_bare_symbol_id().map(|id| (id, face.clone())))
            .collect()
    }

    #[doc(hidden)]
    pub fn from_dump(faces: HashMap<String, Face>) -> Self {
        Self {
            // A dump is written in batch, with no terminal and so no palette;
            // the first TTY frame's face sync installs one.
            tty_palette: std::rc::Rc::new(neomacs_display_protocol::TtyPalette::default()),
            lisp_face_refs: std::rc::Rc::new(HashMap::new()),
            faces: std::rc::Rc::new(FaceStorage {
                map: faces
                    .into_iter()
                    .map(|(name, face)| (face_symbol_value(&name), face))
                    .collect(),
                roots: std::cell::OnceCell::new(),
                platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            }),
        }
    }

    #[doc(hidden)]
    pub fn from_dump_sym_ids(faces: Vec<(SymId, Face)>) -> Self {
        Self {
            tty_palette: std::rc::Rc::new(neomacs_display_protocol::TtyPalette::default()),
            lisp_face_refs: std::rc::Rc::new(HashMap::new()),
            faces: std::rc::Rc::new(FaceStorage {
                map: faces
                    .into_iter()
                    .map(|(name, face)| (Value::from_sym_id(name), face))
                    .collect(),
                roots: std::cell::OnceCell::new(),
                platform_colors: neomacs_display_protocol::PlatformColorMap::empty_arc(),
            }),
        }
    }
}

impl Default for FaceTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Root all cells of a face_ref value so nested conses survive GC.
#[doc(hidden)]
pub fn trace_face_ref_roots(value: Value, roots: &mut Vec<Value>) {
    roots.push(value);
    if let Some(items) = neovm_value::value::list_to_vec(&value) {
        for item in items {
            if item.is_cons() {
                trace_face_ref_roots(item, roots);
            } else {
                roots.push(item);
            }
        }
    }
}

impl GcTrace for Face {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(
            [
                self.family,
                self.foundry,
                self.fontset,
                self.stipple,
                self.doc,
            ]
            .into_iter()
            .flatten(),
        );
        // `:inherit` can be an arbitrary face_ref — walk it so any
        // cons cells in list/plist forms stay rooted across GC.
        if let Some(inherit) = self.inherit {
            trace_face_ref_roots(inherit, roots);
        }
    }
}

impl GcTrace for FaceTable {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend_from_slice(&self.traced_roots());
    }

    /// Serve the collector directly from the memo; the derived default would
    /// materialize a throwaway vector for the same values every collection.
    fn trace_roots_with(&self, visit: &mut dyn FnMut(Value)) {
        for root in self.traced_roots().iter() {
            visit(*root);
        }
    }
}

// --- E5-FM-3a frame face realization cache (stage-4 W2/E5) ---

/// Generic face lookup classification read under the owning Context/frame
/// borrow. This copied native value contains no Lisp roots or shared state;
/// Unavailable carries no authority to infer a default slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CachedFaceSlot {
    Unavailable,
    Default,
    NonDefault,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum DefaultLookupPosition {
    #[default]
    Shadowed,
    Winner,
}

/// Identity of one realized-face lifetime. Definitions-only changes retain
/// the token; full cache retirement replaces it. The exclusive frame mutator
/// shares this immutable identity locally, never across mutator threads.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct RealizationEpoch(pub(crate) std::rc::Rc<()>);

/// Each frame's exclusive mutator owns this cache. Immutable FaceTable handles
/// remain copy-on-write; no cache entry or Lisp value is shared across mutators.
#[derive(Default)]
#[doc(hidden)]
pub struct FrameFaceRealizationCache {
    pub generation: Option<u64>,
    pub epoch: Option<RealizationEpoch>,
    pub table: Option<FaceTable>,
    /// One independently retained root bundle per immutable raw snapshot.
    /// Layout may keep Arc clones after this cache retires its source table.
    ///
    /// T1 safe-code proof (peer ruling 07:0xZ item 4): `GcTrace for
    /// FrameFaceRealizationCache` visits `entries`, `table`, `basics`,
    /// `default_lface` and `default_predecessor` directly, so every Value
    /// reachable from those fields is rooted independently of this lease.
    /// Setting the field to `None` or swapping it can only move or drop one
    /// `Arc` owner; a layout still using a retired snapshot holds its own
    /// clone, so the cache dropping its clone cannot unroot that snapshot.
    /// Safe code therefore cannot unroot a Value still reachable from
    /// `entries`/`table` by mutating this field.
    pub root_lease: Option<std::sync::Arc<[SharedRoot]>>,
    pub entries: FxHashMap<u64, Vec<(Face, Face)>>,
    /// Allocated only by the lifecycle path, owned by the same frame mutator.
    /// The enum owns the role count and indexing; no numeric role mirrors exist.
    pub basics: Option<Box<EnumMap<BasicFace, Option<(Face, Face)>>>>,
    /// GNU's cached DEFAULT_FACE_ID retains its complete Lisp source vector.
    /// The typed display projection omits font/fontset and original plist slots.
    pub default_lface: Option<Value>,
    pub default_predecessor: Option<(Face, Face)>,
    pub default_lookup_position: DefaultLookupPosition,
    /// Face names whose frame-local Lisp vectors changed after `table` was
    /// derived. GNU stores definitions as the frame's face vectors and never
    /// re-derives an untouched one: a set writes one slot (xfaces.c:3767-3773)
    /// and realization stays content-keyed (lookup_face, xfaces.c:5064-5093).
    /// An unknown writer (no face name) sets `definitions_all_dirty` instead.
    pub dirty_definitions: rustc_hash::FxHashSet<Box<str>>,
    pub definitions_all_dirty: bool,
    /// GC-rooted, generation-stamped cache of Lisp `font-object` values already
    /// opened on this frame, keyed by structured font identity, device scale,
    /// and height.
    ///
    /// Matches GNU Emacs's `font_open_entity` (`src/font.c:2935-2986`): opened
    /// font objects stay `eq` across face-attribute edits and across
    /// `font-at` / `internal-char-font` / composition interleavings, and retire
    /// cleanly whenever `clear-font-cache` or display-host rotation
    /// (`set_display_host` / `clear_display_host`) advances
    /// [`font_cache_generation`].
    pub opened_font_objects: OpenedFontObjectCache,
    /// Bounded, GC-rooted per-frame O(1) cache for `(face-font FACE FRAME CHAR)`
    /// and `(font-info NAME FRAME)` queries, invalidated automatically whenever
    /// [`FrameFontQueryStamp`] rotates or the frame realization clears.
    pub font_query_cache: FrameFontQueryCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RealizedFontHeightKeyRepr {
    Inherited,
    Absolute(i32),
    RelativeBits(u64),
}

/// Canonical, hashable height component of [`RealizedFontObjectKey`].
///
/// Mirrors [`FaceHeight`] exhaustively while encapsulating signed-zero and NaN
/// canonicalization so callers cannot construct non-canonical bit patterns.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RealizedFontHeightKey(RealizedFontHeightKeyRepr);

impl RealizedFontHeightKey {
    #[inline]
    pub fn from_face_height(height: Option<&FaceHeight>) -> Self {
        let repr = match height {
            None => RealizedFontHeightKeyRepr::Inherited,
            Some(FaceHeight::Absolute(tenths)) => RealizedFontHeightKeyRepr::Absolute(*tenths),
            Some(FaceHeight::Relative(scale)) => {
                let bits = if scale.is_nan() {
                    f64::NAN.to_bits()
                } else if *scale == 0.0 {
                    0.0_f64.to_bits()
                } else {
                    scale.to_bits()
                };
                RealizedFontHeightKeyRepr::RelativeBits(bits)
            }
        };
        Self(repr)
    }
}

/// Strongly-typed cache key for a per-frame opened Lisp `font-object` in
/// [`OpenedFontObjectCache`].
///
/// Keying on structured fields eliminates delimiter-collision hazards from
/// formatted string keys (e.g. family names or stable keys containing `@` or
/// `:`), isolates strikes across frame `device_scale_factor` changes, and pairs
/// with [`RealizedFontObjectKeyRef`] for zero-allocation hits.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealizedFontObjectKey {
    stable_key: Box<str>,
    pixel_size: u32,
    device_scale_bits: u32,
    family: Box<str>,
    height: RealizedFontHeightKey,
}

/// Borrowed lookup view of [`RealizedFontObjectKey`] enabling zero-allocation
/// lookups in [`OpenedFontObjectCache`] via `hashbrown::Equivalent`.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RealizedFontObjectKeyRef<'a> {
    pub stable_key: &'a str,
    pub pixel_size: u32,
    pub device_scale_bits: u32,
    pub family: &'a str,
    pub height: RealizedFontHeightKey,
}

impl RealizedFontObjectKeyRef<'_> {
    #[inline]
    pub fn to_owned_key(self) -> RealizedFontObjectKey {
        RealizedFontObjectKey {
            stable_key: Box::from(self.stable_key),
            pixel_size: self.pixel_size,
            device_scale_bits: self.device_scale_bits,
            family: Box::from(self.family),
            height: self.height,
        }
    }
}

// Keep `Hash` implementations explicitly identical between owned and borrowed
// keys so `hashbrown::Equivalent` lookups are always sound.
impl std::hash::Hash for RealizedFontObjectKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.stable_key.as_ref(), state);
        std::hash::Hash::hash(&self.pixel_size, state);
        std::hash::Hash::hash(&self.device_scale_bits, state);
        std::hash::Hash::hash(self.family.as_ref(), state);
        std::hash::Hash::hash(&self.height, state);
    }
}

impl std::hash::Hash for RealizedFontObjectKeyRef<'_> {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(self.stable_key, state);
        std::hash::Hash::hash(&self.pixel_size, state);
        std::hash::Hash::hash(&self.device_scale_bits, state);
        std::hash::Hash::hash(self.family, state);
        std::hash::Hash::hash(&self.height, state);
    }
}

impl hashbrown::Equivalent<RealizedFontObjectKey> for RealizedFontObjectKeyRef<'_> {
    #[inline]
    fn equivalent(&self, key: &RealizedFontObjectKey) -> bool {
        self.pixel_size == key.pixel_size
            && self.device_scale_bits == key.device_scale_bits
            && self.height == key.height
            && self.stable_key == key.stable_key.as_ref()
            && self.family == key.family.as_ref()
    }
}

/// Per-frame GC-rooted cache of opened Lisp `font-object` values, gated by
/// [`font_cache_generation`].
///
/// Cache hits via [`Self::get`] perform zero heap allocations. Any bump to
/// [`font_cache_generation`] (from `clear-font-cache`, `set_display_host`, or
/// `clear_display_host`) immediately retires prior entries so stale font
/// metadata can never leak across host rotations.
#[doc(hidden)]
#[derive(Default)]
pub struct OpenedFontObjectCache {
    generation: u64,
    entries: hashbrown::HashMap<RealizedFontObjectKey, Value, rustc_hash::FxBuildHasher>,
}

impl OpenedFontObjectCache {
    #[inline]
    pub fn clear(&mut self) {
        self.generation = 0;
        self.entries.clear();
    }

    #[inline]
    pub fn get(&self, key: RealizedFontObjectKeyRef<'_>) -> Option<Value> {
        if self.generation != font_cache_generation() {
            return None;
        }
        self.entries.get(&key).copied()
    }

    #[inline]
    pub fn get_owned(&self, key: &RealizedFontObjectKey) -> Option<Value> {
        if self.generation != font_cache_generation() {
            return None;
        }
        self.entries.get(key).copied()
    }

    #[inline]
    pub fn insert(&mut self, key: RealizedFontObjectKey, font_object: Value) {
        let current = font_cache_generation();
        if self.generation != current {
            self.entries.clear();
            self.generation = current;
        }
        self.entries.insert(key, font_object);
    }
}

impl GcTrace for OpenedFontObjectCache {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.entries.values().copied());
    }
}

static FONT_CACHE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Monotonic generation bumped whenever font caches or display hosts rotate
/// (`clear-font-cache`, `set_display_host`, or `clear_display_host`).
#[doc(hidden)]
#[inline]
pub fn font_cache_generation() -> u64 {
    FONT_CACHE_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

/// Advance [`font_cache_generation`] so per-frame font query caches retire.
#[doc(hidden)]
#[inline]
pub fn bump_font_cache_generation() -> u64 {
    FONT_CACHE_GENERATION
        .fetch_add(1, std::sync::atomic::Ordering::AcqRel)
        .wrapping_add(1)
}

/// Normalized value of GNU `current-iso639-language`, stored directly by value
/// so in-place cons mutations (`setcar`/`setcdr`) never alias stale cache hits
/// and common `nil` / single-symbol bindings allocate zero heap memory.
#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CurrentIso639Languages {
    #[default]
    Empty,
    Single(neovm_value::intern::SymId),
    Multiple(Box<[neovm_value::intern::SymId]>),
}

impl CurrentIso639Languages {
    pub fn from_lisp_value(value: Value) -> Self {
        if value.is_nil() {
            return Self::Empty;
        }
        if let Some(id) = value.as_bare_symbol_id() {
            return Self::Single(id);
        }
        if !value.is_cons() {
            return Self::Empty;
        }
        let mut langs = Vec::new();
        let mut cursor = value;
        while cursor.is_cons() {
            if let Some(id) = cursor.cons_car().as_bare_symbol_id() {
                langs.push(id);
            }
            cursor = cursor.cons_cdr();
        }
        match langs.as_slice() {
            [] => Self::Empty,
            [only] => Self::Single(*only),
            _ => Self::Multiple(langs.into_boxed_slice()),
        }
    }
}

/// Complete stamp gating per-frame `face-font` and `font-info(NAME)` O(1)
/// lookup caches. Any change to faces, fontsets, `char-script-table`, font
/// caches, display host, device scale, frame `fontsize`, `frame.font_drivers`,
/// `use-default-font-for-symbols`, `current-iso639-language`, or
/// `face-font-rescale-alist` rotates the stamp and retires stale entries.
///
/// `char_script_table` is stored as a live `Value` and traced by
/// [`FrameFontQueryCache::trace_roots`] to prevent GC free-list address ABA.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct FrameFontQueryStamp {
    pub face_change_count: u64,
    pub fontset_generation: u64,
    pub char_script_table_generation: u64,
    pub char_script_table: Option<Value>,
    pub font_cache_generation: u64,
    pub device_scale_bits: u32,
    pub frame_fontsize_bits: Option<u64>,
    pub font_drivers: neovm_value::font_driver::FrameFontDrivers,
    pub use_default_font_for_symbols: bool,
    pub current_iso639_languages: CurrentIso639Languages,
    pub rescale_rules: std::sync::Arc<super::font_rescale::FontRescaleRules>,
}

impl PartialEq for FrameFontQueryStamp {
    fn eq(&self, other: &Self) -> bool {
        self.face_change_count == other.face_change_count
            && self.fontset_generation == other.fontset_generation
            && self.char_script_table_generation == other.char_script_table_generation
            && self.char_script_table == other.char_script_table
            && self.font_cache_generation == other.font_cache_generation
            && self.device_scale_bits == other.device_scale_bits
            && self.frame_fontsize_bits == other.frame_fontsize_bits
            && self.font_drivers == other.font_drivers
            && self.use_default_font_for_symbols == other.use_default_font_for_symbols
            && self.current_iso639_languages == other.current_iso639_languages
            && (std::sync::Arc::ptr_eq(&self.rescale_rules, &other.rescale_rules)
                || self.rescale_rules.bit_eq(&other.rescale_rules))
    }
}

impl Eq for FrameFontQueryStamp {}

const FRAME_FACE_FONT_CACHE_CAP: usize = 256;
const FRAME_NAMED_FONT_INFO_CACHE_CAP: usize = 128;

/// Pure-Rust immutable snapshot of a resolved `(font-info NAME)` lookup.
///
/// Stores no GC-managed `Value`s: every cache hit materializes fresh Lisp
/// strings, a fresh vector, and a fresh OpenType capability cons tree, making
/// caller mutations (`aset`, `setcar`, `setcdr`) structurally unable to
/// corrupt cached state.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct CachedNamedFontInfo {
    pub opened_name: String,
    pub full_name: String,
    pub metrics: neovm_value::tagged::header::FontObjectMetrics,
    pub file: Option<neovm_value::heap_types::LispString>,
    pub capability: Option<std::sync::Arc<neomacs_display_protocol::font::FontOtfCapability>>,
}

/// Bounded, GC-rooted per-frame cache for `(face-font FACE FRAME CHAR)` and
/// `(font-info NAME FRAME)` lookups.
///
/// Invariants:
/// - Every cached `Value` (including `stamp.char_script_table`) is traced by
///   [`GcTrace::trace_roots`].
/// - Any mismatch against [`FrameFontQueryStamp`] retires both maps before
///   serving or inserting.
/// - `(font-info NAME)` stores pure-Rust [`CachedNamedFontInfo`] snapshots
///   (zero GC roots) and materializes fresh Lisp strings, vector, and
///   capability cons tree on every hit so caller mutation can never alias or
///   corrupt cached state.
#[doc(hidden)]
#[derive(Default)]
pub struct FrameFontQueryCache {
    stamp: Option<FrameFontQueryStamp>,
    face_fonts: FxHashMap<
        (
            neovm_value::intern::SymId,
            neovm_value::emacs_char::EmacsChar,
        ),
        Value,
    >,
    named_font_info: FxHashMap<String, CachedNamedFontInfo>,
}

impl FrameFontQueryCache {
    /// The `face-font-rescale-alist` capture the current stamp holds, if any.
    pub fn rescale_rules(&self) -> Option<&std::sync::Arc<super::font_rescale::FontRescaleRules>> {
        self.stamp.as_ref().map(|stamp| &stamp.rescale_rules)
    }

    pub fn clear(&mut self) {
        self.stamp = None;
        self.face_fonts.clear();
        self.named_font_info.clear();
    }

    fn ensure_stamp(&mut self, stamp: &FrameFontQueryStamp) {
        if self.stamp.as_ref() != Some(stamp) {
            self.face_fonts.clear();
            self.named_font_info.clear();
            self.stamp = Some(stamp.clone());
        }
    }

    pub fn get_face_font(
        &self,
        stamp: &FrameFontQueryStamp,
        face: neovm_value::intern::SymId,
        character: neovm_value::emacs_char::EmacsChar,
    ) -> Option<Value> {
        if self.stamp.as_ref() != Some(stamp) {
            return None;
        }
        self.face_fonts.get(&(face, character)).copied()
    }

    pub fn insert_face_font(
        &mut self,
        stamp: &FrameFontQueryStamp,
        face: neovm_value::intern::SymId,
        character: neovm_value::emacs_char::EmacsChar,
        font_name: Value,
    ) {
        self.ensure_stamp(stamp);
        if self.face_fonts.len() >= FRAME_FACE_FONT_CACHE_CAP {
            self.face_fonts.clear();
        }
        self.face_fonts.insert((face, character), font_name);
    }

    pub fn get_named_font_info(
        &self,
        stamp: &FrameFontQueryStamp,
        name: &str,
    ) -> Option<&CachedNamedFontInfo> {
        if self.stamp.as_ref() != Some(stamp) {
            return None;
        }
        self.named_font_info.get(name)
    }

    pub fn insert_named_font_info(
        &mut self,
        stamp: &FrameFontQueryStamp,
        name: String,
        info: CachedNamedFontInfo,
    ) {
        self.ensure_stamp(stamp);
        if self.named_font_info.len() >= FRAME_NAMED_FONT_INFO_CACHE_CAP {
            self.named_font_info.clear();
        }
        self.named_font_info.insert(name, info);
    }
}

impl GcTrace for FrameFontQueryCache {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        if let Some(stamp) = &self.stamp {
            roots.extend(stamp.char_script_table);
        }
        for (&(face, _), &font) in &self.face_fonts {
            // A face key names an uninterned symbol only when the symbol is
            // not canonical; keep it alive so its `SymId` cannot be reused
            // under a cached font.
            if !neovm_value::intern::is_canonical_id(face) {
                roots.push(Value::from_sym_id(face));
            }
            roots.push(font);
        }
    }
}

// --- K2: face realization lifecycle flag (stage-4) ---

/// Process-wide immutable campaign selector. No mutable Lisp state is shared.
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    // Unset is on. An explicit value other than "1", including "0", stays off
    // so a measurement can still select the previous path.
    *ENABLED.get_or_init(|| match std::env::var("NEOVM_FACE_REALIZATION_LIFECYCLE") {
        Ok(value) => value == "1",
        Err(_) => true,
    })
}

// --- Moved down from core's face layer (stage-4 W5/E13): these bind only
// evaluator/lower items; core keeps the behavior impls as an upper trait.

impl RealizationEpoch {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self(std::rc::Rc::new(()))
    }

    #[doc(hidden)]
    pub fn same_as(&self, other: &Self) -> bool {
        std::rc::Rc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for FrameFaceRealizationCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FrameFaceRealizationCache")
            .field("generation", &self.generation)
            .field("faces", &self.table.as_ref().map(FaceTable::len))
            .field("attribute_buckets", &self.entries.len())
            .finish()
    }
}

impl FrameFaceRealizationCache {
    /// The derived table for `generation`, unless a definition drifted.
    #[doc(hidden)]
    pub fn table(&self, generation: u64) -> Option<&FaceTable> {
        (self.generation == Some(generation)
            && self.dirty_definitions.is_empty()
            && !self.definitions_all_dirty)
            .then_some(self.table.as_ref())
            .flatten()
    }

    /// One realized basic role, if this cache holds it.
    #[doc(hidden)]
    pub fn basic(&self, role: BasicFace) -> Option<&(Face, Face)> {
        self.basics.as_ref()?[role].as_ref()
    }

    /// Identity of the realized-face lifetime, if one was published.
    #[doc(hidden)]
    pub fn realization_epoch(&self) -> Option<RealizationEpoch> {
        self.epoch.clone()
    }

    /// Clear face-derived query caches when a frame's face realization changes,
    /// while preserving opened `font-object` identity (GNU `font_open_entity`,
    /// `src/font.c:2935-2986`, retains opened font objects across face edits
    /// until `clear-font-cache` or host/font-cache rotation).
    #[doc(hidden)]
    pub fn clear_face_font_query_cache(&mut self) {
        self.font_query_cache.clear();
    }

    /// Clear all per-frame cached opened font objects and font query entries
    /// (e.g. on `(clear-font-cache)`).
    #[doc(hidden)]
    pub fn clear_font_caches(&mut self) {
        self.opened_font_objects.clear();
        self.font_query_cache.clear();
    }

    /// Whether `epoch` is still this cache's realized-face lifetime.
    #[doc(hidden)]
    pub fn retains_epoch(&self, epoch: &RealizationEpoch) -> bool {
        self.epoch
            .as_ref()
            .is_some_and(|current| current.same_as(epoch))
    }
}

impl GcTrace for FrameFaceRealizationCache {
    fn trace_roots(&self, roots: &mut Vec<Value>) {
        roots.extend(self.default_lface);
        if let Some((source, realized)) = &self.default_predecessor {
            source.trace_roots(roots);
            realized.trace_roots(roots);
        }
        if let Some(table) = &self.table {
            table.trace_roots(roots);
        }
        if let Some(basics) = &self.basics {
            for (source, realized) in basics.values().flatten() {
                source.trace_roots(roots);
                realized.trace_roots(roots);
            }
        }
        for entries in self.entries.values() {
            for (source, realized) in entries {
                source.trace_roots(roots);
                realized.trace_roots(roots);
            }
        }
        self.opened_font_objects.trace_roots(roots);
        self.font_query_cache.trace_roots(roots);
    }
}
