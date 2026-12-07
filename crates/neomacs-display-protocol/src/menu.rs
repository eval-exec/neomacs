//! Plain menu presentation data shared by the runtime and painter.

mod item;
mod text;
pub use item::{MenuAvailability, MenuItemKind};
pub use text::{MeasuredMenu, MenuItemText, MenuPanelRole, MenuTextLayout, MenuTextRun};

/// Correlates a native heading intent with the evaluator's menu response.
/// Distinct from MenuToken: one intent can produce multiple menu revisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuBarRequestId(pub u64);

impl MenuBarRequestId {
    pub fn fresh() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// Identifies one immutable revision of an evaluator-owned menu session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuToken {
    pub session: u64,
    pub revision: u64,
}

impl MenuToken {
    pub fn fresh() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            session: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            revision: 0,
        }
    }

    pub fn next_revision(&mut self) {
        self.revision = self
            .revision
            .checked_add(1)
            .expect("menu revision exhausted");
    }
}

/// An item identity within a menu snapshot, independent of panel-local rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuItemId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuResult {
    pub token: MenuToken,
    pub item: Option<MenuItemId>,
}

impl MenuResult {
    pub fn from_index(token: MenuToken, index: i32) -> Self {
        Self {
            token,
            item: u32::try_from(index).ok().map(MenuItemId),
        }
    }

    pub fn index(self) -> i32 {
        self.item.map_or(-1, |item| item.0 as i32)
    }
}

/// Lisp-owned button state, distinct from runtime hover or keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuCheckState {
    Off,
    On,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MenuIndicator {
    #[default]
    None,
    Toggle(MenuCheckState),
    Radio(MenuCheckState),
}

/// A single item in a popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupMenuItem {
    pub kind: MenuItemKind,
    /// Help belongs to the item snapshot, including disabled items.
    pub help: Option<String>,
    /// Display label for the item
    pub label: String,
    /// Keyboard shortcut text (e.g., "C-x C-s"), or empty
    pub shortcut: String,
    /// Nesting depth (0 = top-level, 1 = first submenu, etc.)
    pub depth: u32,
}

#[derive(Clone, Debug)]
pub struct MenuPanel {
    /// Position (logical pixels)
    pub x: f32,
    pub y: f32,
    /// Indices into the menu's item list for items shown in this panel
    pub item_indices: Vec<usize>,
    /// Currently hovered index within item_indices (-1 = none)
    pub hover_index: i32,
    /// Computed layout: (x, y, width, height) in logical pixels
    pub bounds: (f32, f32, f32, f32),
    /// Per-item Y offsets (relative to bounds.y)
    pub item_offsets: Vec<f32>,
    /// Item height
    pub item_height: f32,
}

impl MenuPanel {
    pub fn shortcut_right(&self, items: &[PopupMenuItem], advance: f32) -> f32 {
        let arrow = if self
            .item_indices
            .iter()
            .any(|&index| items[index].submenu())
        {
            3.0 * advance
        } else {
            0.0
        };
        self.bounds.0 + self.bounds.2 - 8.0 - arrow
    }

    /// A panel-wide gutter: ordinary labels align with check/radio labels.
    pub fn indicator_width(&self, items: &[PopupMenuItem]) -> f32 {
        if self
            .item_indices
            .iter()
            .any(|&index| items[index].indicator() != MenuIndicator::None)
        {
            self.item_height
        } else {
            0.0
        }
    }
}

/// One measured panel. Coordinates are local to its drawing target.
pub struct MenuPanelPaint<'a> {
    pub panel: &'a MenuPanel,
    pub menu: &'a MeasuredMenu,
    pub role: MenuPanelRole,
    pub face_fg: Option<(f32, f32, f32)>,
    pub face_bg: Option<(f32, f32, f32)>,
    pub font_face: Option<&'a crate::face::Face>,
}

/// Pure-data snapshot of the global macOS menu bar (`[NSApp setMainMenu:]`).
///
/// Built strictly on the Main evaluator thread from active keymaps and sent
/// to the AppKit main thread as immutable data. Submenu items may be omitted
/// (`items: None`) during shallow updates and populated lazily on
/// `menuNeedsUpdate:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarSnapshot {
    pub generation: u64,
    pub frame_id: u64,
    pub enabled: bool,
    pub panes: Vec<NativeMenuBarPane>,
}

/// One top-level Emacs menu bar pane (e.g., `File`, `Edit`, `Options`, `Help`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarPane {
    pub key: String,
    pub title: String,
    /// `None` for shallow updates (headings only); `Some(items)` after deep parse.
    pub items: Option<Vec<NativeMenuBarItem>>,
}

/// One item inside a native macOS `NSMenu` submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarItem {
    /// Monotonic leaf identifier used as `[NSMenuItem tag]` and mapped back to
    /// its Lisp key-sequence path on the evaluator thread.
    pub id: u32,
    pub label: String,
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub check_state: MenuCheckState,
    pub help: Option<String>,
    pub kind: NativeMenuBarItemKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeMenuBarItemKind {
    Action,
    Submenu(Vec<NativeMenuBarItem>),
    Separator,
}

/// Read-only inspection snapshot of the live AppKit `[NSApp mainMenu]` used by
/// in-process macOS GUI tests (no Accessibility/TCC permissions required).
#[cfg(feature = "gui-test-control")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarInspectPane {
    pub title: String,
    pub items: Vec<NativeMenuBarInspectItem>,
}

#[cfg(feature = "gui-test-control")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarInspectItem {
    pub title: String,
    pub enabled: bool,
    pub checked: bool,
    pub separator: bool,
    pub submenu: Vec<NativeMenuBarInspectItem>,
}
