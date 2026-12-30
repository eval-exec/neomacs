//! Shared UI menu/toolbar/popup item types.

use strum::IntoStaticStr;

pub use crate::menu::PopupMenuItem;

/// A top-level menu bar item (e.g., "File", "Edit", "Tools").
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MenuBarItem {
    pub index: u32,
    pub label: String,
    pub key: String,
}

/// Image backing for a toolbar item.
///
/// GNU Emacs keeps the parsed `:image` property as an image specification.
/// The display protocol mirrors that shape by transporting the resolved image
/// source, instead of replacing it with a frontend-private icon name.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ToolBarImageSource {
    /// An ordinary GNU image source: the parsed `:image` file, or the GNU theme
    /// asset when the GNU icon theme is selected.  GNU `compute_image_size`
    /// semantics apply — the slot is a clamp, and the realized raster is never
    /// enlarged past its scaled native extent.
    GnuRaster { path: String },
    /// A Neomacs chrome-owned vector (themed or custom icon directory).  A
    /// vector has no meaningful native resolution, so it is realized at the
    /// slot's exact physical size instead of being stretched from its authored
    /// size.
    ThemedVector { path: String },
}

impl ToolBarImageSource {
    pub fn cache_key(&self) -> String {
        match self {
            Self::GnuRaster { path } => format!("gnu-raster:{path}"),
            Self::ThemedVector { path } => format!("themed-vector:{path}"),
        }
    }

    pub fn file_path(&self) -> Option<&str> {
        match self {
            Self::GnuRaster { path } | Self::ThemedVector { path } => Some(path),
        }
    }
}

/// GNU toolbar item type.  The C redisplay path stores this in
/// `TOOL_BAR_ITEM_TYPE`.  Wrapping is a separate GNU slot
/// (`TOOL_BAR_ITEM_WRAP`) and is represented by [`ToolBarItem::wrap`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr, serde::Serialize, serde::Deserialize,
)]
pub enum ToolBarItemType {
    #[strum(to_string = "button")]
    Button,
    #[strum(to_string = "separator")]
    Separator,
    #[strum(to_string = ":radio")]
    Radio,
    #[strum(to_string = ":toggle")]
    Toggle,
}

impl ToolBarItemType {
    pub fn gnu_type_name(self) -> &'static str {
        self.into()
    }
}

/// Key event kind stored in a `tool-bar-map` entry (GNU `TOOL_BAR_ITEM_KEY`,
/// `src/keyboard.c:7247, 9940`).
///
/// Symbol keys receive `A-C-H-M-S-s-` modifier prefixes on click and serve as
/// fallback label text when caption is absent; non-symbol keys (such as
/// character/integer events) pass through unmodified and do not generate a
/// key-derived label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ToolBarKeyKind {
    #[default]
    Symbol,
    Fixnum(i64),
}

/// A single toolbar item.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ToolBarItem {
    pub index: u32,
    pub key: String,
    #[serde(default)]
    pub key_kind: ToolBarKeyKind,
    pub image: Option<ToolBarImageSource>,
    /// Original menu-item caption string (GNU `TOOL_BAR_ITEM_CAPTION`), used as
    /// tooltip fallback when `:help` is nil (`src/nsmenu.m:1183-1185`).
    #[serde(default)]
    pub caption: String,
    pub label: String,
    pub help: String,
    /// True when `TOOL_BAR_ITEM_HELP` is non-nil (including an explicit `:help ""`
    /// string, which must NOT fall back to `caption` per `src/nsmenu.m:1184`).
    #[serde(default)]
    pub has_help: bool,
    pub enabled: bool,
    pub selected: bool,
    pub item_type: ToolBarItemType,
    pub wrap: bool,
}

impl ToolBarItem {
    pub fn is_separator(&self) -> bool {
        self.item_type == ToolBarItemType::Separator
    }
}

/// A single tab bar item.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TabBarItem {
    pub index: u32,
    pub label: String,
    pub help: String,
    pub enabled: bool,
    pub selected: bool,
    pub is_separator: bool,
}
/// Application-level hide/unhide/activate action for macOS Nextstep commands
/// (`ns-hide-emacs` / `ns-hide-others`, GNU Emacs `src/nsfns.m:2161-2201`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NsApplicationHideAction {
    /// Hide the entire Emacs application (`[NSApp hide: NSApp]`).
    Hide,
    /// Unhide Emacs if hidden (`[NSApp unhide: NSApp]`).
    Unhide,
    /// Unhide Emacs and make it the active application
    /// (`[NSApp unhide: NSApp]` + `[NSApp activateIgnoringOtherApps: YES]`).
    Activate,
    /// Unhide Emacs and activate only its frontmost frame
    /// (`[NSApp unhide: NSApp]` +
    /// `[[NSRunningApplication currentApplication] activateWithOptions: ...]`).
    ActivateFront,
    /// Hide all applications other than Emacs
    /// (`[NSApp hideOtherApplications: NSApp]`).
    HideOthers,
}

/// Kind of macOS native file panel (`ns-read-file-name`, GNU `src/nsfns.m:1758-1883`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NsFilePanelKind {
    /// Save panel (`NSSavePanel`): `mustmatch` nil and `dir-only-p` nil.
    Save,
    /// Open file panel (`NSOpenPanel`, files only): `mustmatch` non-nil and `dir-only-p` nil.
    OpenFile,
    /// Open directory panel (`NSOpenPanel`, directories only): `dir-only-p` non-nil.
    OpenDirectory,
}

/// Request payload for `ns-read-file-name` (`src/nsfns.m:1758-1883`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NsFilePanelRequest {
    pub kind: NsFilePanelKind,
    pub prompt: Option<String>,
    pub directory: Option<String>,
    pub initial_name: Option<String>,
}

/// Kind of modeless macOS native panel (`ns-popup-color-panel`, `ns-show-character-palette`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NsPanelKind {
    /// macOS color panel (`[NSApp orderFrontColorPanel: NSApp]`, GNU `src/nsfns.m:1705-1713`).
    ColorPanel,
    /// macOS character palette (`[NSApp orderFrontCharacterPalette: ...]`, GNU `src/nsfns.m:3745-3756`).
    CharacterPalette,
}

/// How insistently the macOS Dock icon bounces (`ns-request-user-attention`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NsAttentionUrgency {
    /// Bounce for a few seconds (`NSInformationalRequest`).
    Informational,
    /// Bounce until the application is active (`NSCriticalRequest`).
    Critical,
}

/// One change to the macOS Dock icon (GNU `src/nsfns.m:3779-3903`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum NsDockRequest {
    /// `ns-badge`: show this label, or remove the badge.
    Badge(Option<String>),
    /// `ns-request-user-attention`: replace the outstanding request, or only
    /// cancel it.
    Attention(Option<NsAttentionUrgency>),
    /// `ns-progress-indicator`: show this fraction from 0 to 1, or hide the
    /// indicator.
    Progress(Option<f64>),
}

/// GNU's message for a script that failed to compile or run. It discards the
/// reason AppleScript gives (`src/nsfns.m:2435-2439, 2508`).
pub const NS_APPLESCRIPT_ERROR: &str = "AppleScript error 1";

/// Result of `ns-perform-service` (GNU `src/nsfns.m:2356-2380`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NsServiceResult {
    /// No such service, or it does not take this text.
    Unavailable,
    /// The text the service sent back; empty when it sent back nothing.
    Text(String),
    /// The service sent back something other than text.
    NoText,
}

/// Result of a script run by `ns-do-applescript` (GNU `src/nsfns.m:2384-2441`).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NsAppleScriptValue {
    /// The script returned nothing.
    Nothing,
    Text(String),
    /// The integer value of a result that AppleScript can express as text.
    Number(i32),
    /// A result with no text form.
    Other,
}

/// Emacs face weight carried to the macOS font panel (`x-select-font`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NsFontWeight {
    Thin,
    UltraLight,
    Light,
    SemiLight,
    #[default]
    Normal,
    Medium,
    SemiBold,
    Bold,
    ExtraBold,
    Black,
    UltraHeavy,
}

impl NsFontWeight {
    /// Weight on AppKit `NSFontManager`'s 0..=15 scale (`5` = regular, `9` = bold).
    #[must_use]
    pub const fn appkit_manager_weight(self) -> isize {
        match self {
            Self::Thin => 1,
            Self::UltraLight => 2,
            Self::Light => 3,
            Self::SemiLight => 4,
            Self::Normal => 5,
            Self::Medium => 6,
            Self::SemiBold => 8,
            Self::Bold => 9,
            Self::ExtraBold => 10,
            Self::Black => 11,
            Self::UltraHeavy => 12,
        }
    }

    #[must_use]
    pub const fn is_bold(self) -> bool {
        matches!(
            self,
            Self::SemiBold | Self::Bold | Self::ExtraBold | Self::Black | Self::UltraHeavy
        )
    }
}

/// Emacs face slant carried to the macOS font panel (`x-select-font`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NsFontSlant {
    #[default]
    Normal,
    Italic,
    Oblique,
    ReverseItalic,
    ReverseOblique,
}

impl NsFontSlant {
    #[must_use]
    pub const fn is_slanted(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

/// Emacs face width carried to the macOS font panel (`x-select-font`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NsFontWidth {
    UltraCondensed,
    ExtraCondensed,
    Condensed,
    SemiCondensed,
    #[default]
    Normal,
    SemiExpanded,
    Expanded,
    ExtraExpanded,
    UltraExpanded,
}

impl NsFontWidth {
    #[must_use]
    pub const fn is_condensed(self) -> bool {
        matches!(
            self,
            Self::UltraCondensed | Self::ExtraCondensed | Self::Condensed | Self::SemiCondensed
        )
    }

    #[must_use]
    pub const fn is_expanded(self) -> bool {
        matches!(
            self,
            Self::SemiExpanded | Self::Expanded | Self::ExtraExpanded | Self::UltraExpanded
        )
    }
}

/// The font that `x-select-font` shows first, preserving full weight, slant,
/// and width so confirming the panel without changes keeps the frame's style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NsFontRequest {
    pub family: String,
    /// Size in points.
    pub size: f64,
    pub weight: NsFontWeight,
    pub slant: NsFontSlant,
    pub width: NsFontWidth,
}

/// A font selected in the macOS font panel, as AppKit describes it. The traits
/// with a number run from -1 to 1, with 0 for a regular font.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NsFontChoice {
    pub family: Option<String>,
    /// Size in points.
    pub size: f64,
    pub bold: bool,
    pub italic: bool,
    pub condensed: bool,
    pub expanded: bool,
    pub weight: Option<f32>,
    pub slant: Option<f32>,
    pub width: Option<f32>,
}
