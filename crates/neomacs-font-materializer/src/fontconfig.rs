//! GNU-compatible Fontconfig rendering policy shared by metrics and masks.
//!
//! Semantic font selection and font-byte ownership stay with the caller.
//! GNU ftcrfont.c:156-163 prepares a pattern and ftfont.c:1203-1255 preserves
//! its rendering-only properties before Cairo opens the selected face.

use fontconfig_sys as fc;
use freetype::{LcdFilter, RenderMode, face::LoadFlag};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{self, NonNull},
};

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub(crate) enum FontCatalogError {
    #[error("native Fontconfig is unavailable")]
    Unavailable,
    #[error("native Fontconfig catalog enumeration failed")]
    Query,
}

// Fontconfig exposes this since 2.11.91; the raw binding omits it.
unsafe extern "C" {
    fn FcWeightFromOpenType(weight: i32) -> i32;
    fn strtol(
        value: *const std::ffi::c_char,
        end: *mut *mut std::ffi::c_char,
        base: std::ffi::c_int,
    ) -> std::ffi::c_long;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontRenderMode {
    Alpha,
    Subpixel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hinting {
    None,
    Slight,
    Medium,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    None,
    Default,
    Light,
    Legacy,
}

/// Borrowed XGetDefault("Xft", ...) values for one Xlib screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct XftResources<'a> {
    pub antialias: Option<&'a str>,
    pub hinting: Option<&'a str>,
    pub hintstyle: Option<&'a str>,
    pub rgba: Option<&'a str>,
    pub lcdfilter: Option<&'a str>,
}

/// One borrowed GSettings result. A missing key or a value of the wrong type
/// leaves GNU PGTK's current option untouched.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GSettingsValue<'a> {
    #[default]
    Missing,
    Invalid,
    String(&'a str),
}

/// Font rendering keys read by GNU PGTK's xsettings.c. This value performs no
/// settings access and borrows strings only for the duration of conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PgtkFontSettings<'a> {
    pub antialias: GSettingsValue<'a>,
    pub hinting: GSettingsValue<'a>,
    pub rgba: GSettingsValue<'a>,
}

/// Physical color-component order reported by XRender or Xft.rgba.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SurfaceSubpixelOrder {
    #[default]
    Unknown,
    Rgb,
    Bgr,
    VRgb,
    VBgr,
    None,
}

impl SurfaceSubpixelOrder {
    pub fn from_xrender(value: i32) -> Self {
        match value {
            1 => Self::Rgb,
            2 => Self::Bgr,
            3 => Self::VRgb,
            4 => Self::VBgr,
            5 => Self::None,
            _ => Self::Unknown,
        }
    }

    fn from_fontconfig(value: i32) -> Self {
        // Fontconfig and XRender use the same order constants.
        Self::from_xrender(value)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SurfaceAntialias {
    #[default]
    Default,
    None,
    Gray,
    Subpixel,
}

/// Cairo font options supplied by a display backend. Xlib merges these only
/// for masks; PGTK also supplies them when opening its metric-bearing font.
/// Default leaves the font pattern in charge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceFontOptions {
    antialias: SurfaceAntialias,
    // GNU retains the order independently while AA is gray or disabled.
    subpixel_order: SurfaceSubpixelOrder,
    hinting: Option<Hinting>,
    // None is Cairo DEFAULT/inherit, distinct from explicit FC_LCD_DEFAULT.
    lcd_filter: Option<Filter>,
}

impl SurfaceFontOptions {
    /// Mirror cairo-xlib-screen.c's screen defaults and Xft precedence.
    pub fn from_xlib_resources(
        resources: XftResources<'_>,
        server_order: SurfaceSubpixelOrder,
    ) -> Self {
        let hinting = if !resources.hinting.and_then(xft_boolean).unwrap_or(true) {
            Some(Hinting::None)
        } else {
            match resources.hintstyle.and_then(xft_integer).unwrap_or(3) {
                0 => Some(Hinting::None),
                1 => Some(Hinting::Slight),
                2 => Some(Hinting::Medium),
                3 => Some(Hinting::Full),
                _ => None,
            }
        };
        let order = resources
            .rgba
            .and_then(xft_integer)
            .map(SurfaceSubpixelOrder::from_fontconfig)
            .unwrap_or(server_order);
        let antialias = if !resources.antialias.and_then(xft_boolean).unwrap_or(true) {
            SurfaceAntialias::None
        } else {
            match order {
                SurfaceSubpixelOrder::Unknown | SurfaceSubpixelOrder::None => {
                    SurfaceAntialias::Gray
                }
                _ => SurfaceAntialias::Subpixel,
            }
        };
        let lcd_filter = match resources.lcdfilter.and_then(xft_integer) {
            Some(0) => Some(Filter::None),
            Some(1) => Some(Filter::Default),
            Some(2) => Some(Filter::Light),
            Some(3) => Some(Filter::Legacy),
            _ => None,
        };
        Self {
            antialias,
            subpixel_order: order,
            hinting,
            lcd_filter,
        }
    }

    /// Start with Cairo DEFAULT values, then apply the exact PGTK strings.
    pub fn from_pgtk_settings(settings: PgtkFontSettings<'_>) -> Self {
        Self::default().with_pgtk_settings(settings)
    }

    /// Mirror GNU xsettings.c's independent setters. Unknown strings, missing
    /// keys and non-string values retain the last valid option, including its
    /// initial Cairo DEFAULT. GSettings has no LCD-filter key here.
    pub fn with_pgtk_settings(mut self, settings: PgtkFontSettings<'_>) -> Self {
        if let GSettingsValue::String(value) = settings.antialias {
            self.antialias = match value {
                "none" => SurfaceAntialias::None,
                "grayscale" => SurfaceAntialias::Gray,
                "rgba" => SurfaceAntialias::Subpixel,
                _ => self.antialias,
            };
        }
        if let GSettingsValue::String(value) = settings.hinting {
            self.hinting = match value {
                "none" => Some(Hinting::None),
                "slight" => Some(Hinting::Slight),
                "medium" => Some(Hinting::Medium),
                "full" => Some(Hinting::Full),
                _ => self.hinting,
            };
        }
        if let GSettingsValue::String(value) = settings.rgba {
            self.subpixel_order = match value {
                "rgb" => SurfaceSubpixelOrder::Rgb,
                "bgr" => SurfaceSubpixelOrder::Bgr,
                "vrgb" => SurfaceSubpixelOrder::VRgb,
                "vbgr" => SurfaceSubpixelOrder::VBgr,
                _ => self.subpixel_order,
            };
        }
        self
    }

    /// Restore the owned connection snapshot without interpreting DEFAULT as
    /// an explicit disabled option. PGTK does not configure the LCD filter.
    pub fn from_desktop_options(
        options: neomacs_display_protocol::DesktopFontRenderOptions,
    ) -> Self {
        use neomacs_display_protocol::{
            DesktopFontAntialias as Aa, DesktopFontHinting as Hint,
            DesktopFontSubpixelOrder as Order,
        };
        Self {
            antialias: match options.antialias {
                Aa::Default => SurfaceAntialias::Default,
                Aa::None => SurfaceAntialias::None,
                Aa::Grayscale => SurfaceAntialias::Gray,
                Aa::Subpixel => SurfaceAntialias::Subpixel,
            },
            hinting: match options.hinting {
                Hint::Default => None,
                Hint::None => Some(Hinting::None),
                Hint::Slight => Some(Hinting::Slight),
                Hint::Medium => Some(Hinting::Medium),
                Hint::Full => Some(Hinting::Full),
            },
            subpixel_order: match options.subpixel_order {
                Order::Default => SurfaceSubpixelOrder::Unknown,
                Order::Rgb => SurfaceSubpixelOrder::Rgb,
                Order::Bgr => SurfaceSubpixelOrder::Bgr,
                Order::VRgb => SurfaceSubpixelOrder::VRgb,
                Order::VBgr => SurfaceSubpixelOrder::VBgr,
            },
            lcd_filter: None,
        }
    }

    /// Publish PGTK's three independent options, retaining inactive/default
    /// values for subsequent edits. Xlib-only LCD filtering is not transported.
    pub fn desktop_options(self) -> neomacs_display_protocol::DesktopFontRenderOptions {
        use neomacs_display_protocol::{
            DesktopFontAntialias as Aa, DesktopFontHinting as Hint, DesktopFontRenderOptions,
            DesktopFontSubpixelOrder as Order,
        };
        DesktopFontRenderOptions {
            antialias: match self.antialias {
                SurfaceAntialias::Default => Aa::Default,
                SurfaceAntialias::None => Aa::None,
                SurfaceAntialias::Gray => Aa::Grayscale,
                SurfaceAntialias::Subpixel => Aa::Subpixel,
            },
            hinting: match self.hinting {
                None => Hint::Default,
                Some(Hinting::None) => Hint::None,
                Some(Hinting::Slight) => Hint::Slight,
                Some(Hinting::Medium) => Hint::Medium,
                Some(Hinting::Full) => Hint::Full,
            },
            subpixel_order: match self.subpixel_order {
                SurfaceSubpixelOrder::Unknown | SurfaceSubpixelOrder::None => Order::Default,
                SurfaceSubpixelOrder::Rgb => Order::Rgb,
                SurfaceSubpixelOrder::Bgr => Order::Bgr,
                SurfaceSubpixelOrder::VRgb => Order::VRgb,
                SurfaceSubpixelOrder::VBgr => Order::VBgr,
            },
        }
    }

    /// None inherits the atlas's pattern order. Explicit gray/mono surfaces
    /// disable LCD even when the font pattern requests RGB antialiasing.
    pub fn raster_subpixel_order(self) -> Option<SurfaceSubpixelOrder> {
        match self.antialias {
            SurfaceAntialias::Default => None,
            SurfaceAntialias::None | SurfaceAntialias::Gray => Some(SurfaceSubpixelOrder::None),
            // Cairo's explicit SUBPIXEL + DEFAULT order selects horizontal RGB;
            // it does not inherit the pattern's BGR/vertical order.
            SurfaceAntialias::Subpixel => Some(match self.subpixel_order {
                SurfaceSubpixelOrder::Unknown => SurfaceSubpixelOrder::Rgb,
                order => order,
            }),
        }
    }
}

fn xft_boolean(value: &str) -> Option<bool> {
    match value.as_bytes() {
        [b't' | b'T' | b'y' | b'Y' | b'1', ..] => Some(true),
        [b'f' | b'F' | b'n' | b'N' | b'0', ..] => Some(false),
        [b'o', b'n' | b'N', ..] => Some(true),
        [b'o', b'f' | b'F', ..] => Some(false),
        _ => None,
    }
}

fn xft_integer(value: &str) -> Option<i32> {
    let value = CString::new(value).ok()?;
    let mut constant = 0;
    // SAFETY: terminated input remains live and Fontconfig writes one integer;
    // FcNameConstant borrows its input and does not retain or mutate it.
    if unsafe { fc::FcNameConstant(value.as_ptr().cast_mut().cast(), &mut constant) } != 0 {
        return Some(constant);
    }
    let mut end = ptr::null_mut();
    // SAFETY: terminated input and writable end pointer. Base zero and accepting
    // any consumed prefix match Cairo's get_integer_default, including hex/octal.
    let parsed = unsafe { strtol(value.as_ptr(), &mut end, 0) };
    (end != value.as_ptr().cast_mut()).then_some(parsed as i32)
}

impl Filter {
    fn native(self) -> LcdFilter {
        match self {
            Self::None => LcdFilter::LcdFilterNone,
            Self::Default => LcdFilter::LcdFilterDefault,
            Self::Light => LcdFilter::LcdFilterLight,
            Self::Legacy => LcdFilter::LcdFilterLegacy,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FontRenderOptions {
    hinting: Hinting,
    antialias: bool,
    autohint: bool,
    horizontal_lcd: bool,
    metrics_mode: MetricPolicy,
    lcd_filter: Filter,
}

/// Policy supplied by one Fontconfig authority. Only an unavailable query is
/// eligible for a caller's alternative authority; a refusal must be retained.
#[derive(Clone, Copy, Debug)]
pub enum PolicyLookup {
    Provided(FontRenderOptions),
    Unavailable,
    Refused(PolicyRefusal),
}

impl PolicyLookup {
    /// Preserve the success-only API for callers that do not retry elsewhere.
    pub fn into_options(self) -> Option<FontRenderOptions> {
        match self {
            Self::Provided(options) => Some(options),
            Self::Unavailable | Self::Refused(_) => None,
        }
    }
}

/// An exact request or native realization that this materializer cannot replay.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyRefusal {
    #[error("font path contains a NUL byte")]
    InvalidPath,
    #[error("font selector cannot be represented by Fontconfig")]
    InvalidSelector,
    #[error("font weight must be finite and between 1 and 1000")]
    InvalidWeight,
    #[error("synthetic bold rendering cannot be replayed")]
    SyntheticBold,
    #[error("font matrix transformation cannot be replayed")]
    Transform,
    #[error("unsupported Fontconfig hintstyle {0}")]
    UnsupportedHintstyle(i32),
    #[error("unsupported Fontconfig rgba {0}")]
    UnsupportedRgba(i32),
    #[error("unsupported Fontconfig lcdfilter {0}")]
    UnsupportedLcdFilter(i32),
}

#[derive(Clone, Copy, Debug)]
enum FontMetricMode {
    Alpha,
    HorizontalSubpixel,
    VerticalSubpixel,
}

#[derive(Clone, Copy, Debug)]
enum MetricPolicy {
    Pattern(FontMetricMode),
    Pgtk(LoadFlag),
}

/// Merged raster-only policy. It deliberately exposes no metric probe API.
#[derive(Clone, Copy, Debug)]
pub struct RasterFontOptions(FontRenderOptions);

impl RasterFontOptions {
    pub fn load_flags(self, disable_hinting: bool, requested: FontRenderMode) -> LoadFlag {
        let flags = self.0.load_flags(disable_hinting, requested);
        if self.0.antialias {
            flags
        } else {
            flags | LoadFlag::MONOCHROME
        }
    }

    pub fn render_mode(self, requested: FontRenderMode) -> RenderMode {
        self.0.render_mode(requested)
    }

    pub fn lcd_filter(self) -> LcdFilter {
        self.0.lcd_filter()
    }
}

/// Fontconfig authority borrowed for one policy query. No context is globalized.
#[derive(Clone, Copy)]
pub struct FontconfigContext<'a> {
    raw: *mut fc::FcConfig,
    owner: std::marker::PhantomData<&'a fc::FcConfig>,
}

impl FontconfigContext<'static> {
    /// Deliberately use the process configuration, as GNU's GUI backend does.
    pub fn system() -> Option<Self> {
        // SAFETY: Fontconfig owns the process configuration; never call FcFini.
        (unsafe { fc::FcInit() } != 0).then_some(Self {
            raw: ptr::null_mut(),
            owner: std::marker::PhantomData,
        })
    }
}

impl<'a> FontconfigContext<'a> {
    /// Materialize only sources admitted by the native configuration. A
    /// successful empty catalog remains empty; it never triggers discovery.
    pub(crate) fn font_database(&self) -> Result<fontdb::Database, FontCatalogError> {
        self.font_database_with_count()
            .map(|(database, _)| database)
    }

    fn font_database_with_count(&self) -> Result<(fontdb::Database, usize), FontCatalogError> {
        let catalog = self.font_catalog()?;
        Ok(crate::fontdb::database_from_native_catalog(catalog))
    }

    fn font_catalog(&self) -> Result<crate::fontdb::NativeFontCatalog, FontCatalogError> {
        let pattern = Pattern::new().ok_or(FontCatalogError::Query)?;
        // SAFETY: create an independently owned query projection.
        let objects = CatalogObjects(
            NonNull::new(unsafe { fc::FcObjectSetCreate() }).ok_or(FontCatalogError::Query)?,
        );
        for property in [c"file", c"index"] {
            // SAFETY: owned object set and terminated property; Fontconfig copies it.
            if unsafe { fc::FcObjectSetAdd(objects.0.as_ptr(), property.as_ptr()) } == 0 {
                return Err(FontCatalogError::Query);
            }
        }
        // SAFETY: this borrowed configuration is live and immutable, both
        // query objects remain owned, and the returned font set is independent.
        let font_set = CatalogFonts(
            NonNull::new(unsafe { fc::FcFontList(self.raw, pattern.raw(), objects.0.as_ptr()) })
                .ok_or(FontCatalogError::Query)?,
        );
        // SAFETY: Fontconfig returned this non-null owned font set. Its owner
        // remains live until every filename/selector has been copied below.
        let fonts = unsafe { font_set.0.as_ref() };
        if fonts.nfont < 0 || (fonts.nfont > 0 && fonts.fonts.is_null()) {
            return Err(FontCatalogError::Query);
        }
        let mut files: BTreeMap<PathBuf, BTreeSet<u32>> = BTreeMap::new();
        for i in 0..fonts.nfont as usize {
            // SAFETY: the font set owns nfont entries, all live through this loop.
            let pattern = unsafe { *fonts.fonts.add(i) };
            // SAFETY: the font set owns this pattern and remains live and
            // immutable until the projection has copied its filename/index.
            if let Some((file, index)) = unsafe { catalog_file_face(pattern) } {
                files.entry(file).or_default().insert(index);
            }
        }
        let mut generics = Vec::new();
        if !files.is_empty() {
            use crate::fontdb::GenericFamily::*;
            for family in [Serif, SansSerif, Monospace, Cursive, Fantasy] {
                if let Some(face) = self.generic_catalog_face(family.name()) {
                    generics.push((family, face));
                }
            }
        }
        Ok(crate::fontdb::NativeFontCatalog { files, generics })
    }

    fn generic_catalog_face(&self, family: &str) -> Option<(PathBuf, u32)> {
        let pattern = Pattern::new()?;
        pattern.string(c"family", &CString::new(family).ok()?)?;
        self.substitute(&pattern)?;
        let mut result = fc::FcResultNoMatch;
        // SAFETY: live borrowed configuration and owned substituted pattern;
        // the returned match has its own owner, retained through projection.
        let matched = Pattern(NonNull::new(unsafe {
            fc::FcFontMatch(self.raw, pattern.raw(), &mut result)
        })?);
        (result == fc::FcResultMatch)
            .then(|| {
                // SAFETY: matched owns the live, immutable pattern through
                // the projection, which copies rather than borrows its data.
                unsafe { catalog_file_face(matched.raw()) }
            })
            .flatten()
    }

    /// Borrow an explicit configuration without replacing process defaults.
    ///
    /// # Safety
    /// `config` must remain live and protected against concurrent mutation for
    /// `'a`, including every query performed through this context.
    pub unsafe fn from_raw(config: NonNull<fc::FcConfig>) -> Self {
        Self {
            raw: config.as_ptr(),
            owner: std::marker::PhantomData,
        }
    }

    /// Borrow a reference-counted configuration owned for at least `'a`.
    fn from_referenced(config: &'a crate::native_catalog::ReferencedConfig) -> Self {
        Self {
            raw: config.as_ptr(),
            owner: std::marker::PhantomData,
        }
    }

    /// GNU's `FcConfigSubstitute` + `FcDefaultSubstitute` step before a match
    /// (`src/ftcrfont.c:157-158`), in this configuration (null: current).
    fn substitute(&self, pattern: &Pattern) -> Option<()> {
        // SAFETY: pattern is live and owned; `self.raw` is either null (current
        // process configuration) or live for `'a` by `FontconfigContext` invariant.
        // Defaults/substitution do not open our font.
        unsafe {
            if fc::FcConfigSubstitute(self.raw, pattern.raw(), fc::FcMatchPattern) == 0 {
                return None;
            }
            fc::FcDefaultSubstitute(pattern.raw());
        }
        Some(())
    }

    pub fn options_for_face(
        &self,
        info: &fontdb::FaceInfo,
        size: f32,
    ) -> Option<FontRenderOptions> {
        let pattern = Pattern::new()?;
        for (family, _) in &info.families {
            pattern.string(c"family", &CString::new(family.as_str()).ok()?)?;
        }
        if !info.post_script_name.is_empty() {
            pattern.string(
                c"postscriptname",
                &CString::new(info.post_script_name.as_str()).ok()?,
            )?;
        }
        match &info.source {
            fontdb::Source::File(path) | fontdb::Source::SharedFile(path, _) => {
                pattern.string(c"file", &CString::new(path.as_os_str().as_bytes()).ok()?)?;
            }
            fontdb::Source::Binary(_) => {}
        }
        pattern.integer(c"index", i32::try_from(info.index).ok()?)?;
        pattern.double(c"pixelsize", size.into())?;
        // SAFETY: conversion is a pure Fontconfig numeric operation.
        let weight = unsafe { FcWeightFromOpenType(i32::from(info.weight.0)) };
        pattern.integer(c"weight", weight)?;
        pattern.integer(
            c"width",
            match info.stretch.to_number() {
                1 => 50,
                2 => 63,
                3 => 75,
                4 => 87,
                5 => 100,
                6 => 113,
                7 => 125,
                8 => 150,
                9 => 200,
                _ => return None,
            },
        )?;
        pattern.integer(
            c"slant",
            match info.style {
                fontdb::Style::Normal => 0,
                fontdb::Style::Italic => 100,
                fontdb::Style::Oblique => 110,
            },
        )?;
        self.prepare_options(pattern).into_options()
    }

    /// Read attributes of the exact selected file/selector; the returned match
    /// supplies policy only and never substitutes the bytes opened by callers.
    pub fn options_for_file(
        &self,
        file: &Path,
        selector: u32,
        size: f32,
    ) -> Option<FontRenderOptions> {
        self.options_for_file_with_weight(file, selector, size, None)
    }

    /// An explicit replayed weight can affect weight-conditioned rendering rules.
    pub fn options_for_file_with_weight(
        &self,
        file: &Path,
        selector: u32,
        size: f32,
        weight: Option<f32>,
    ) -> Option<FontRenderOptions> {
        self.policy_for_file_with_weight(file, selector, size, weight)
            .into_options()
    }

    /// Resolve policy without erasing a deliberate refusal into absence.
    /// The matched pattern supplies rendering options, never a replacement file.
    ///
    /// A face the configuration lists is asked about as GNU's `ftcrfont_open`
    /// asks about its entity (`src/ftcrfont.c:156-159`): the pattern
    /// `ftfont_entity_pattern` builds, matched once. A file or selector the
    /// configuration does not list is described by `FcFreeTypeQuery` instead.
    pub fn policy_for_file_with_weight(
        &self,
        file: &Path,
        selector: u32,
        size: f32,
        weight: Option<f32>,
    ) -> PolicyLookup {
        let Ok(file) = CString::new(file.as_os_str().as_bytes()) else {
            return PolicyLookup::Refused(PolicyRefusal::InvalidPath);
        };
        let Ok(selector) = i32::try_from(selector) else {
            return PolicyLookup::Refused(PolicyRefusal::InvalidSelector);
        };
        if let Some(listed) = self.listed_file(&file)
            && let Some(entity) = listed.entity(selector)
        {
            return match replayed_weight(weight) {
                Ok(weight) => listed.policy(entity, size, weight, MatchScope::SameFile),
                Err(refusal) => PolicyLookup::Refused(refusal),
            };
        }
        self.policy_for_queried_file(&file, selector, size, weight)
    }

    /// The faces this configuration lists for FILE, or `None` when it lists
    /// none under that exact spelling.
    fn listed_file(&self, file: &CStr) -> Option<ListedFile> {
        // SAFETY: `raw` is null (the current configuration) or the live
        // configuration this context borrows (`from_raw`'s contract).
        let config = unsafe { crate::native_catalog::ReferencedConfig::of(self.raw) }?;
        ListedFile::of(config, file)
    }

    /// Policy for a face described by `FcFreeTypeQuery` rather than by the
    /// configuration's listing.
    fn policy_for_queried_file(
        &self,
        file: &CStr,
        selector: i32,
        size: f32,
        weight: Option<f32>,
    ) -> PolicyLookup {
        let mut count = 0;
        // SAFETY: terminated filename and writable count; a successful query
        // returns a new pattern uniquely owned by its RAII guard.
        let Some(pattern) = NonNull::new(unsafe {
            fc::FcFreeTypeQuery(file.as_ptr().cast(), selector, ptr::null_mut(), &mut count)
        }) else {
            return PolicyLookup::Unavailable;
        };
        let pattern = Pattern(pattern);
        if pattern.double(c"pixelsize", size.into()).is_none() {
            return PolicyLookup::Unavailable;
        }
        let weight = match replayed_weight(weight) {
            Ok(weight) => weight,
            Err(refusal) => return PolicyLookup::Refused(refusal),
        };
        if let Some(weight) = weight {
            // FcFreeTypeQuery describes the file's default/named instance,
            // while the caller replays this explicit weight. Keeping Regular's
            // names or namedinstance=false can force a Regular match and invent
            // synthetic bold for a real variable-font weight. GNU's fresh
            // ftfont_entity_pattern (ftfont.c:1310-1358) carries the numeric
            // selection and file/index, not these descriptive constraints.
            for property in [
                c"style",
                c"stylelang",
                c"fullname",
                c"fullnamelang",
                c"postscriptname",
                c"namedinstance",
            ] {
                // SAFETY: the pattern is uniquely owned and property is a
                // terminated name. Rendering extras and file/index stay intact.
                unsafe { fc::FcPatternDel(pattern.raw(), property.as_ptr()) };
            }
            // SAFETY: the pattern is owned and the property name terminated.
            unsafe { fc::FcPatternDel(pattern.raw(), c"weight".as_ptr()) };
            if pattern.integer(c"weight", weight).is_none() {
                return PolicyLookup::Unavailable;
            }
        }

        self.prepare_options(pattern)
    }

    fn prepare_options(&self, pattern: Pattern) -> PolicyLookup {
        if self.substitute(&pattern).is_none() {
            return PolicyLookup::Unavailable;
        }
        #[cfg(test)]
        WHOLE_CONFIG_MATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut result = fc::FcResultNoMatch;
        // SAFETY: a successful match returns a separately owned pattern. It
        // supplies rendering options only: font bytes/index above remain exact.
        let matched = unsafe { fc::FcFontMatch(self.raw, pattern.raw(), &mut result) };
        policy_from_match(&pattern, matched, result)
    }
}

/// The Fontconfig weight a replayed OpenType WEIGHT asks for.
fn replayed_weight(weight: Option<f32>) -> Result<Option<i32>, PolicyRefusal> {
    weight
        .map(|weight| {
            if !weight.is_finite() || !(1.0..=1000.0).contains(&weight) {
                return Err(PolicyRefusal::InvalidWeight);
            }
            // SAFETY: conversion is a pure Fontconfig numeric operation.
            Ok(unsafe { FcWeightFromOpenType(weight.round() as i32) })
        })
        .transpose()
}

/// `FcFontMatch` calls that score the whole configuration. A face the
/// configuration lists must not increment this.
#[cfg(test)]
static WHOLE_CONFIG_MATCHES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Which fonts a policy match scores.
#[derive(Clone, Copy, Debug)]
enum MatchScope {
    /// The listed faces of the pattern's own file: `FcFontMatch`'s answer,
    /// without scoring the rest of the configuration (see [`ListedFile`]).
    SameFile,
    /// Every font of the configuration, as `FcFontMatch` scores them. Tests
    /// compare [`MatchScope::SameFile`] against it.
    #[cfg(test)]
    WholeConfig,
}

/// The faces a configuration lists for one exact file, in the order
/// `FcFontMatch` scores them: the system set, then the application set.
///
/// Fontconfig scores `FC_FILE` first, above every other property, and an
/// exact spelling scores 0 against at least 1 for any other file (fontconfig
/// 2.18.3 `src/fcmatch.c:311-323`, `:360`). Fonts are compared one priority
/// at a time, and a later font wins only with a strictly better score
/// (`FcFontSetMatchInternal`, `:848-905`). So for a pattern that names a
/// listed file, the best font of the whole configuration is one of these
/// faces, and scoring only them, in their order, picks the same font,
/// ties included. `FcFontSetMatch` then prepares it exactly as `FcFontMatch`
/// does (`:995-1049`).
struct ListedFile {
    config: crate::native_catalog::ReferencedConfig,
    /// Owns one reference to each face.
    faces: CatalogFonts,
}

impl ListedFile {
    fn of(config: crate::native_catalog::ReferencedConfig, file: &CStr) -> Option<Self> {
        // SAFETY: the new, empty set is owned by its RAII guard.
        let faces = CatalogFonts(NonNull::new(unsafe { fc::FcFontSetCreate() })?);
        for set in [fc::FcSetSystem, fc::FcSetApplication] {
            // SAFETY: `config` holds a reference, so the set it owns stays
            // live, and built sets are not changed while it is in use.
            let Some(fonts) = NonNull::new(unsafe { fc::FcConfigGetFonts(config.as_ptr(), set) })
            else {
                continue;
            };
            // SAFETY: as above, for the duration of this loop.
            for &pattern in unsafe { font_set_patterns(fonts) } {
                // SAFETY: a pattern of a live set; the string is borrowed only
                // for this comparison.
                if unsafe { pattern_string(pattern, c"file") } != Some(file) {
                    continue;
                }
                // SAFETY: the set takes over the reference taken here, and
                // releases it in `FcFontSetDestroy`.
                unsafe { fc::FcPatternReference(pattern) };
                if unsafe { fc::FcFontSetAdd(faces.0.as_ptr(), pattern) } == 0 {
                    // SAFETY: the set refused the reference; release it.
                    unsafe { fc::FcPatternDestroy(pattern) };
                    return None;
                }
            }
        }
        // SAFETY: the set is owned and live.
        (unsafe { faces.0.as_ref() }.nfont > 0).then_some(Self { config, faces })
    }

    /// The listed face SELECTOR names, as a GNU entity, or `None` when the
    /// file lists no such face. A variable font's meta pattern, which shares
    /// index 0 with the default instance, is never an entity:
    /// `ftfont_pattern_entity` skips it (`src/ftfont.c:204-221`).
    fn entity(&self, selector: i32) -> Option<ListedFace<'_>> {
        // SAFETY: `faces` is owned and holds a reference to each pattern.
        unsafe { font_set_patterns(self.faces.0) }
            .iter()
            .map(|&pattern| ListedFace {
                pattern,
                owner: std::marker::PhantomData,
            })
            .filter(|face| !face.is_variable_meta())
            .find(|face| face.integer(c"index") == Some(selector))
    }

    fn policy(
        &self,
        entity: ListedFace<'_>,
        size: f32,
        weight: Option<i32>,
        scope: MatchScope,
    ) -> PolicyLookup {
        let Some(pattern) = entity.gnu_pattern(size, weight) else {
            return PolicyLookup::Unavailable;
        };
        let config = self.config.as_ptr();
        if FontconfigContext::from_referenced(&self.config)
            .substitute(&pattern)
            .is_none()
        {
            return PolicyLookup::Unavailable;
        }
        let mut result = fc::FcResultNoMatch;
        let matched = match scope {
            MatchScope::SameFile => {
                let mut sets = [self.faces.0.as_ptr()];
                // SAFETY: the referenced config, the owned set and the owned
                // pattern are live; a match returns a separately owned pattern.
                unsafe {
                    fc::FcFontSetMatch(config, sets.as_mut_ptr(), 1, pattern.raw(), &mut result)
                }
            }
            #[cfg(test)]
            MatchScope::WholeConfig => {
                // SAFETY: as above, over the configuration's own sets.
                unsafe { fc::FcFontMatch(config, pattern.raw(), &mut result) }
            }
        };
        policy_from_match(&pattern, matched, result)
    }
}

/// One face of a [`ListedFile`], as `ftfont_pattern_entity` reads it.
#[derive(Clone, Copy)]
struct ListedFace<'a> {
    pattern: *mut fc::FcPattern,
    owner: std::marker::PhantomData<&'a ListedFile>,
}

impl ListedFace<'_> {
    fn integer(self, name: &CStr) -> Option<i32> {
        let mut value = 0;
        // SAFETY: the owning ListedFile keeps the pattern live; output is
        // writable. A range or other non-number answers a type mismatch.
        (unsafe { fc::FcPatternGetInteger(self.pattern, name.as_ptr(), 0, &mut value) }
            == fc::FcResultMatch)
            .then_some(value)
    }

    fn double(self, name: &CStr) -> Option<f64> {
        let mut value = 0.0;
        // SAFETY: as in `integer`.
        (unsafe { fc::FcPatternGetDouble(self.pattern, name.as_ptr(), 0, &mut value) }
            == fc::FcResultMatch)
            .then_some(value)
    }

    fn boolean(self, name: &CStr) -> Option<bool> {
        let mut value = 0;
        // SAFETY: as in `integer`.
        (unsafe { fc::FcPatternGetBool(self.pattern, name.as_ptr(), 0, &mut value) }
            == fc::FcResultMatch)
            .then_some(value != 0)
    }

    /// GNU skips a variable font's meta pattern, whose weight is a range.
    fn is_variable_meta(self) -> bool {
        self.boolean(c"variable") == Some(true) && self.integer(c"weight").is_none()
    }

    /// GNU `ftfont_entity_pattern` (`src/ftfont.c:1306-1355`) for this entity
    /// at SIZE pixels. The entity's fields are the ones
    /// `ftfont_pattern_entity` keeps from this same listing
    /// (`src/ftfont.c:246-284`), and its charset is the listing's
    /// (`ftfont_lookup_cache`, `:432-449`). A replayed WEIGHT stands in for
    /// the listed one.
    fn gnu_pattern(self, size: f32, weight: Option<i32>) -> Option<Pattern> {
        let pattern = Pattern::new()?;
        if let Some(weight) = weight.or_else(|| self.integer(c"weight")) {
            pattern.integer(c"weight", weight)?;
        }
        for name in [c"slant", c"width"] {
            if let Some(value) = self.integer(name) {
                pattern.integer(name, value)?;
            }
        }
        pattern.double(c"pixelsize", size.into())?;
        for name in [c"family", c"foundry"] {
            // SAFETY: the owning ListedFile keeps the string live; the
            // pattern copies it.
            if let Some(value) = unsafe { pattern_string(self.pattern, name) } {
                pattern.string(name, value)?;
            }
        }
        if let Some(spacing) = self.integer(c"spacing") {
            pattern.integer(c"spacing", spacing)?;
        }
        if let Some(dpi) = self.double(c"dpi") {
            // The entity keeps the DPI as an integer.
            pattern.double(c"dpi", dpi.trunc())?;
        }
        if self.boolean(c"scalable") == Some(true) {
            // SAFETY: live, owned pattern and terminated name.
            (unsafe { fc::FcPatternAddBool(pattern.raw(), c"scalable".as_ptr(), 1) } != 0)
                .then_some(())?;
        }
        let mut charset = ptr::null_mut();
        // SAFETY: the charset is borrowed from the live listed pattern, and
        // `FcPatternAddCharSet` copies it into the new pattern.
        unsafe {
            if fc::FcPatternGetCharSet(self.pattern, c"charset".as_ptr(), 0, &mut charset)
                == fc::FcResultMatch
                && fc::FcPatternAddCharSet(pattern.raw(), c"charset".as_ptr(), charset) == 0
            {
                return None;
            }
        }
        // SAFETY: as for family and foundry.
        pattern.string(c"file", unsafe { pattern_string(self.pattern, c"file") }?)?;
        pattern.integer(c"index", self.integer(c"index")?)?;
        Some(pattern)
    }
}

/// The patterns of SET.
///
/// # Safety
/// SET must stay live and unchanged for `'a`.
unsafe fn font_set_patterns<'a>(set: NonNull<fc::FcFontSet>) -> &'a [*mut fc::FcPattern] {
    // SAFETY: SET is live (caller).
    let set = unsafe { set.as_ref() };
    match usize::try_from(set.nfont) {
        Ok(count) if count > 0 && !set.fonts.is_null() => {
            // SAFETY: a font set holds `nfont` live patterns at `fonts`.
            unsafe { std::slice::from_raw_parts(set.fonts, count) }
        }
        _ => &[],
    }
}

/// PATTERN's first string value of NAME.
///
/// # Safety
/// PATTERN must be live, and stay live and unchanged for `'a`.
unsafe fn pattern_string<'a>(pattern: *mut fc::FcPattern, name: &CStr) -> Option<&'a CStr> {
    let mut value = ptr::null_mut();
    // SAFETY: PATTERN is live (caller); the string is owned by it.
    unsafe {
        (fc::FcPatternGetString(pattern, name.as_ptr(), 0, &mut value) == fc::FcResultMatch
            && !value.is_null())
        .then(|| CStr::from_ptr(value.cast()))
    }
}

/// The policy a prepared MATCHED pattern gives the query PATTERN: GNU
/// `ftfont_fix_match` (`src/ftfont.c:1205-1256`).
fn policy_from_match(
    pattern: &Pattern,
    matched: *mut fc::FcPattern,
    result: fc::FcResult,
) -> PolicyLookup {
    let Some(matched) = NonNull::new(matched) else {
        return PolicyLookup::Unavailable;
    };
    let matched = Pattern(matched);
    if result != fc::FcResultMatch {
        return PolicyLookup::Unavailable;
    }
    // Reproduce ftfont_fix_match's rendering-only overrides. In particular,
    // the query's false hinting/antialias and explicit hintstyle survive a
    // matched font whose intrinsic properties have different defaults.
    let flag = |name, default| {
        if pattern.boolean(name) == Some(false) {
            false
        } else {
            matched.boolean(name).unwrap_or(default)
        }
    };
    let integer = |name| {
        pattern
            .get_integer(name)
            .or_else(|| matched.get_integer(name))
    };
    // Matrix synthesis and emboldening require another replay contract.
    if pattern.boolean(c"embolden") == Some(true) || matched.boolean(c"embolden") == Some(true) {
        return PolicyLookup::Refused(PolicyRefusal::SyntheticBold);
    }
    if pattern.has_transform() || matched.has_transform() {
        return PolicyLookup::Refused(PolicyRefusal::Transform);
    }
    let hinting = if !flag(c"hinting", true) {
        Hinting::None
    } else {
        match integer(c"hintstyle").unwrap_or(3) {
            0 => Hinting::None,
            1 => Hinting::Slight,
            2 => Hinting::Medium,
            3 => Hinting::Full,
            value => {
                return PolicyLookup::Refused(PolicyRefusal::UnsupportedHintstyle(value));
            }
        }
    };
    let rgba = integer(c"rgba").unwrap_or(0);
    let horizontal_lcd = match rgba {
        0..=2 => true,
        3..=5 => false,
        value => return PolicyLookup::Refused(PolicyRefusal::UnsupportedRgba(value)),
    };
    let lcd_filter = match integer(c"lcdfilter").unwrap_or(1) {
        0 => Filter::None,
        1 => Filter::Default,
        2 => Filter::Light,
        3 => Filter::Legacy,
        value => return PolicyLookup::Refused(PolicyRefusal::UnsupportedLcdFilter(value)),
    };
    PolicyLookup::Provided(FontRenderOptions {
        hinting,
        antialias: flag(c"antialias", true),
        // Unlike hinting/hintstyle, ftfont_fix_match does not override
        // the prepared font's autohint value with the query's value.
        autohint: matched.boolean(c"autohint").unwrap_or(false),
        horizontal_lcd,
        metrics_mode: MetricPolicy::Pattern(match rgba {
            1 | 2 => FontMetricMode::HorizontalSubpixel,
            3 | 4 => FontMetricMode::VerticalSubpixel,
            _ => FontMetricMode::Alpha,
        }),
        lcd_filter,
    })
}

struct CatalogObjects(NonNull<fc::FcObjectSet>);
impl Drop for CatalogObjects {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the object set.
        unsafe { fc::FcObjectSetDestroy(self.0.as_ptr()) };
    }
}

/// An owned font set, holding one reference to each of its patterns.
struct CatalogFonts(NonNull<fc::FcFontSet>);
impl Drop for CatalogFonts {
    fn drop(&mut self) {
        // SAFETY: this wrapper uniquely owns the set and its pattern references.
        unsafe { fc::FcFontSetDestroy(self.0.as_ptr()) };
    }
}

/// Copy one native pattern's file and collection selector.
///
/// # Safety
/// A non-null `pattern` must point to a live Fontconfig pattern protected
/// against concurrent mutation for this call. Its owning pattern or font set
/// must retain the filename storage until this function finishes copying it.
unsafe fn catalog_file_face(pattern: *mut fc::FcPattern) -> Option<(PathBuf, u32)> {
    if pattern.is_null() {
        return None;
    }
    let mut file = ptr::null_mut();
    let mut index = 0;
    // SAFETY: callers retain the owning pattern/font set; output storage is
    // writable. Copy the filename bytes before the owner is dropped.
    unsafe {
        if fc::FcPatternGetString(pattern, c"file".as_ptr(), 0, &mut file) != fc::FcResultMatch
            || file.is_null()
            || fc::FcPatternGetInteger(pattern, c"index".as_ptr(), 0, &mut index)
                != fc::FcResultMatch
        {
            return None;
        }
        Some((
            PathBuf::from(std::ffi::OsStr::from_bytes(
                CStr::from_ptr(file.cast()).to_bytes(),
            )),
            u32::try_from(index).ok()?,
        ))
    }
}

/// The display protocol carries one face's pattern policy from layout to the
/// renderer ([`neomacs_display_protocol::FaceRasterPolicy`]); these convert it
/// to and from the policy [`FontconfigContext`] prepares.
impl FontRenderOptions {
    /// This face's pattern policy in the display protocol's terms. Only a
    /// prepared pattern policy has one: a PGTK-merged policy already carries
    /// a surface and must not reach a renderer that merges its own.
    pub fn pattern_policy(self) -> Option<neomacs_display_protocol::FontconfigPatternPolicy> {
        use neomacs_display_protocol::{PatternHintStyle, PatternLcdFilter, PatternLcdLayout};
        let MetricPolicy::Pattern(mode) = self.metrics_mode else {
            return None;
        };
        // `prepare_options` derives both from one `rgba` value.
        let lcd_layout = match (mode, self.horizontal_lcd) {
            (FontMetricMode::Alpha, true) => PatternLcdLayout::Unknown,
            (FontMetricMode::Alpha, false) => PatternLcdLayout::None,
            (FontMetricMode::HorizontalSubpixel, _) => PatternLcdLayout::Horizontal,
            (FontMetricMode::VerticalSubpixel, _) => PatternLcdLayout::Vertical,
        };
        Some(neomacs_display_protocol::FontconfigPatternPolicy {
            hint_style: match self.hinting {
                Hinting::None => PatternHintStyle::None,
                Hinting::Slight => PatternHintStyle::Slight,
                Hinting::Medium => PatternHintStyle::Medium,
                Hinting::Full => PatternHintStyle::Full,
            },
            antialias: self.antialias,
            autohint: self.autohint,
            lcd_layout,
            lcd_filter: match self.lcd_filter {
                Filter::None => PatternLcdFilter::None,
                Filter::Default => PatternLcdFilter::Default,
                Filter::Light => PatternLcdFilter::Light,
                Filter::Legacy => PatternLcdFilter::Legacy,
            },
        })
    }

    /// The prepared policy POLICY describes.
    pub fn from_pattern_policy(policy: neomacs_display_protocol::FontconfigPatternPolicy) -> Self {
        use neomacs_display_protocol::{PatternHintStyle, PatternLcdFilter, PatternLcdLayout};
        let (horizontal_lcd, mode) = match policy.lcd_layout {
            PatternLcdLayout::Unknown => (true, FontMetricMode::Alpha),
            PatternLcdLayout::None => (false, FontMetricMode::Alpha),
            PatternLcdLayout::Horizontal => (true, FontMetricMode::HorizontalSubpixel),
            PatternLcdLayout::Vertical => (false, FontMetricMode::VerticalSubpixel),
        };
        Self {
            hinting: match policy.hint_style {
                PatternHintStyle::None => Hinting::None,
                PatternHintStyle::Slight => Hinting::Slight,
                PatternHintStyle::Medium => Hinting::Medium,
                PatternHintStyle::Full => Hinting::Full,
            },
            antialias: policy.antialias,
            autohint: policy.autohint,
            horizontal_lcd,
            metrics_mode: MetricPolicy::Pattern(mode),
            lcd_filter: match policy.lcd_filter {
                PatternLcdFilter::None => Filter::None,
                PatternLcdFilter::Default => Filter::Default,
                PatternLcdFilter::Light => Filter::Light,
                PatternLcdFilter::Legacy => Filter::Legacy,
            },
        }
    }
}

impl FontRenderOptions {
    /// Cairo's FT merge gives explicit surface settings precedence, except
    /// that the font pattern's NONE values disable hinting, AA or filtering.
    /// This copy affects masks only; this font's metric policy stays intact.
    pub fn for_surface(self, surface: SurfaceFontOptions) -> RasterFontOptions {
        let mut raster = self;
        // With antialias=false Cairo never loads the pattern's hintstyle or
        // LCD filter; those remain DEFAULT until the surface merge.
        let pattern_hinting = self.antialias.then_some(self.hinting);
        raster.hinting = if pattern_hinting == Some(Hinting::None) {
            Hinting::None
        } else {
            // Cairo ignores pattern hintstyle when pattern AA is disabled;
            // unresolved DEFAULT then loads the hinted monochrome target.
            surface.hinting.or(pattern_hinting).unwrap_or(Hinting::Full)
        };
        raster.antialias = self.antialias && surface.antialias != SurfaceAntialias::None;
        raster.horizontal_lcd = match surface.antialias {
            SurfaceAntialias::Default => self.horizontal_lcd,
            SurfaceAntialias::Subpixel => matches!(
                surface.subpixel_order,
                SurfaceSubpixelOrder::Unknown
                    | SurfaceSubpixelOrder::Rgb
                    | SurfaceSubpixelOrder::Bgr
            ),
            _ => false,
        };
        raster.lcd_filter = if self.antialias && self.lcd_filter == Filter::None {
            Filter::None
        } else {
            surface.lcd_filter.unwrap_or(self.lcd_filter)
        };
        RasterFontOptions(raster)
    }

    /// PGTK supplies GSettings options at scaled-font creation, so its merged
    /// hinting/AA also affects glyph advances and opened-font metrics. Xlib's
    /// raster-only `for_surface` deliberately does not take this path.
    pub fn for_pgtk(self, surface: SurfaceFontOptions) -> Self {
        let pattern_mode = match self.metrics_mode {
            MetricPolicy::Pattern(mode) => mode,
            MetricPolicy::Pgtk(flags) => match flags.bits() & 0xf0000 {
                value if value == LoadFlag::TARGET_LCD.bits() => FontMetricMode::HorizontalSubpixel,
                value if value == LoadFlag::TARGET_LCD_V.bits() => FontMetricMode::VerticalSubpixel,
                _ => FontMetricMode::Alpha,
            },
        };
        // Cairo copies both AA and order from a SUBPIXEL pattern when surface
        // AA is DEFAULT. A retained order-only GSettings edit does not override
        // that branch until AA is explicitly set to "rgba".
        let mode = match surface.antialias {
            SurfaceAntialias::Default => pattern_mode,
            SurfaceAntialias::None | SurfaceAntialias::Gray => FontMetricMode::Alpha,
            SurfaceAntialias::Subpixel => match surface.subpixel_order {
                SurfaceSubpixelOrder::VRgb | SurfaceSubpixelOrder::VBgr => {
                    FontMetricMode::VerticalSubpixel
                }
                SurfaceSubpixelOrder::Unknown
                | SurfaceSubpixelOrder::Rgb
                | SurfaceSubpixelOrder::Bgr => FontMetricMode::HorizontalSubpixel,
                SurfaceSubpixelOrder::None => FontMetricMode::Alpha,
            },
        };
        let mut merged = self.for_surface(surface).0;
        let requested = match mode {
            FontMetricMode::HorizontalSubpixel => FontRenderMode::Subpixel,
            FontMetricMode::Alpha | FontMetricMode::VerticalSubpixel => FontRenderMode::Alpha,
        };
        let mut flags = merged.load_flags(false, requested) & !LoadFlag::NO_BITMAP;
        if !merged.antialias {
            flags |= LoadFlag::MONOCHROME;
        } else if merged.hinting == Hinting::Full
            && matches!(mode, FontMetricMode::VerticalSubpixel)
        {
            // Alpha above chose NORMAL (zero target bits), leaving the
            // vertical LCD target distinct from the horizontal renderer mode.
            flags |= LoadFlag::TARGET_LCD_V;
        }
        merged.metrics_mode = MetricPolicy::Pgtk(flags);
        merged
    }

    /// Preserve the configured native hinting target for device advances.
    pub fn metrics_load_flags(self) -> LoadFlag {
        match self.metrics_mode {
            MetricPolicy::Pattern(mode) => {
                // Preserve the pre-PGTK X11 metric policy: only horizontal
                // Fontconfig LCD used the LCD target here.
                let requested = match mode {
                    FontMetricMode::HorizontalSubpixel => FontRenderMode::Subpixel,
                    FontMetricMode::Alpha | FontMetricMode::VerticalSubpixel => {
                        FontRenderMode::Alpha
                    }
                };
                self.load_flags(false, requested) & !LoadFlag::NO_BITMAP
            }
            MetricPolicy::Pgtk(flags) => flags,
        }
    }

    pub fn lcd_filter(self) -> LcdFilter {
        self.lcd_filter.native()
    }

    pub fn load_flags(self, disable_hinting: bool, requested: FontRenderMode) -> LoadFlag {
        let mut flags = LoadFlag::NO_BITMAP;
        if disable_hinting || self.hinting == Hinting::None {
            flags |= LoadFlag::NO_HINTING;
        } else {
            flags |= if !self.antialias {
                LoadFlag::TARGET_MONO
            } else if self.hinting == Hinting::Slight {
                LoadFlag::TARGET_LIGHT
            } else if self.hinting == Hinting::Full
                && matches!(self.render_mode(requested), RenderMode::Lcd)
            {
                // Cairo 1.18.4 _cairo_ft_options_merge distinguishes medium
                // (NORMAL) from full hinting for horizontal LCD masks.
                LoadFlag::TARGET_LCD
            } else {
                LoadFlag::TARGET_NORMAL
            };
            if self.autohint {
                flags |= LoadFlag::FORCE_AUTOHINT;
            }
        }
        flags
    }

    pub fn render_mode(self, requested: FontRenderMode) -> RenderMode {
        if !self.antialias {
            RenderMode::Mono
        } else if requested == FontRenderMode::Subpixel && self.horizontal_lcd {
            RenderMode::Lcd
        } else {
            RenderMode::Normal
        }
    }
}

struct Pattern(NonNull<fc::FcPattern>);

impl Pattern {
    fn new() -> Option<Self> {
        // SAFETY: the returned allocation is owned by this RAII wrapper.
        NonNull::new(unsafe { fc::FcPatternCreate() }).map(Self)
    }

    fn raw(&self) -> *mut fc::FcPattern {
        self.0.as_ptr()
    }

    fn string(&self, name: &CStr, value: &CStr) -> Option<()> {
        // SAFETY: all pointers are live; Fontconfig copies the string value.
        (unsafe { fc::FcPatternAddString(self.raw(), name.as_ptr(), value.as_ptr().cast()) } != 0)
            .then_some(())
    }

    fn integer(&self, name: &CStr, value: i32) -> Option<()> {
        // SAFETY: live pattern and terminated property name, copied value.
        (unsafe { fc::FcPatternAddInteger(self.raw(), name.as_ptr(), value) } != 0).then_some(())
    }

    fn double(&self, name: &CStr, value: f64) -> Option<()> {
        // SAFETY: live pattern and terminated property name, copied value.
        (unsafe { fc::FcPatternAddDouble(self.raw(), name.as_ptr(), value) } != 0).then_some(())
    }

    fn get_integer(&self, name: &CStr) -> Option<i32> {
        let mut value = 0;
        // SAFETY: live pattern and property name; output is writable.
        (unsafe { fc::FcPatternGetInteger(self.raw(), name.as_ptr(), 0, &mut value) }
            == fc::FcResultMatch)
            .then_some(value)
    }

    fn boolean(&self, name: &CStr) -> Option<bool> {
        let mut value = 0;
        // SAFETY: live pattern and property name; output is writable.
        if unsafe { fc::FcPatternGetBool(self.raw(), name.as_ptr(), 0, &mut value) }
            != fc::FcResultMatch
        {
            return None;
        }
        match value {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn has_transform(&self) -> bool {
        let mut matrix = ptr::null_mut();
        // SAFETY: the returned matrix is borrowed from this still-live pattern.
        if unsafe { fc::FcPatternGetMatrix(self.raw(), c"matrix".as_ptr(), 0, &mut matrix) }
            != fc::FcResultMatch
        {
            return false;
        }
        let Some(matrix) = NonNull::new(matrix) else {
            return true;
        };
        // SAFETY: Fontconfig returned a non-null matrix owned by self.
        let matrix = unsafe { matrix.as_ref() };
        matrix.xx != 1.0 || matrix.yy != 1.0 || matrix.xy != 0.0 || matrix.yx != 0.0
    }
}

impl Drop for Pattern {
    fn drop(&mut self) {
        // SAFETY: exactly one wrapper owns this pattern; no borrow survives it.
        unsafe { fc::FcPatternDestroy(self.raw()) };
    }
}

#[cfg(test)]
#[path = "tests/fontconfig_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/surface_font_options_test.rs"]
mod surface_tests;

#[cfg(test)]
#[path = "tests/font_catalog_test.rs"]
mod catalog_tests;
