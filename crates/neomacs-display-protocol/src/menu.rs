//! Plain menu presentation data shared by the runtime and painter.

use neovm_display_identity::FrameId;

mod item;
mod terminal;
mod text;
pub use item::{MenuAvailability, MenuItemKind};
pub use terminal::{MenuPaint, TerminalMenuFaces, TerminalMenuHighlight};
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

/// How many columns a terminal needs for the widest item name.
#[must_use]
pub fn tty_name_width(items: &[PopupMenuItem]) -> usize {
    items
        .iter()
        .map(|item| item.label.chars().count())
        .max()
        .unwrap_or(0)
}

/// How many columns a terminal needs for the widest item.
///
/// GNU `tty_menu_show` pads an item that has a key description to the widest
/// name in the pane, then appends the description, which starts with two
/// blanks.
#[must_use]
pub fn tty_pane_width(items: &[PopupMenuItem]) -> usize {
    let name_width = tty_name_width(items);
    items
        .iter()
        .filter(|item| !item.shortcut.is_empty())
        .map(|item| name_width + 2 + item.shortcut.chars().count())
        .fold(name_width, usize::max)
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

/// Monotonic generation identifying one published native macOS menu-bar
/// snapshot (shallow recompute or deep fill).
///
/// Ordered so out-of-order snapshots (e.g. a deferred shallow snapshot on
/// `cmd_rx` arriving after a newer deep fill on `reply_rx`) are rejected by
/// construction (`incoming < current`).
///
/// The field is private and no public function builds a generation from an
/// integer: a live one exists only because [`MenuBarGenerations`] minted it.
/// Consumers (AppKit item stamps, the render thread's slot state, the input
/// events) carry the value and compare it; they never make one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MenuBarGeneration(u64);

impl MenuBarGeneration {
    /// The state before the evaluator published anything.
    pub const ZERO: Self = Self(0);

    /// Private: a generation comes from [`MenuBarGenerations`] only.
    const fn new(index: u64) -> Self {
        Self(index)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// A generation with a chosen index, for tests outside this crate that
    /// need a specific ordering (an older snapshot arriving late). Product
    /// code mints through [`MenuBarGenerations`] only.
    #[cfg(any(test, feature = "test-support", feature = "gui-test-control"))]
    #[cfg_attr(
        any(feature = "test-support", feature = "gui-test-control"),
        visibility::make(pub)
    )]
    pub(crate) const fn from_test_index(index: u64) -> Self {
        Self::new(index)
    }
}

/// The evaluator's source of fresh [`MenuBarGeneration`] values.
///
/// The evaluator's menu-bar dispatch table owns the only one, so the component
/// that stamps snapshots is the component that publishes them. Outside this
/// crate only that dispatch table may name the type: a second sequence would
/// mint numbers that collide with the evaluator's.
#[derive(Debug, Default)]
pub struct MenuBarGenerations {
    last: MenuBarGeneration,
}

impl MenuBarGenerations {
    /// Mint the next generation. Saturating: `u64::MAX` is never reached in
    /// practice (one mint per published snapshot).
    pub fn mint(&mut self) -> MenuBarGeneration {
        self.last = MenuBarGeneration::new(self.last.0.saturating_add(1));
        self.last
    }
}

#[cfg(test)]
mod generation_producer_tests {
    use std::path::{Path, PathBuf};

    /// Every Rust source of the workspace crates.
    fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .is_some_and(|name| matches!(name.to_str(), Some("target" | "tmp")))
                {
                    continue;
                }
                rust_sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    /// Outside this crate, only the evaluator's dispatch table names
    /// [`super::MenuBarGenerations`], so no other component can own a second
    /// sequence: its numbers would collide with the evaluator's, and a stale
    /// snapshot stamped with one would pass as the newest.
    #[test]
    fn the_dispatch_table_owns_the_only_sequence() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("this crate sits in the workspace's crates directory");
        let mut sources = Vec::new();
        rust_sources(&crates, &mut sources);
        sources.sort();
        assert!(
            sources.len() > 1000,
            "source walk found only {} files",
            sources.len()
        );
        let mut naming = Vec::new();
        for path in &sources {
            let relative = path
                .strip_prefix(&crates)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            // The defining crate may name its own type (these tests do).
            if relative.starts_with("neomacs-display-protocol/") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            let code = text
                .lines()
                .map(|line| line.trim_start())
                .filter(|line| !line.starts_with("//"))
                .collect::<Vec<_>>();
            if code.iter().any(|line| {
                line.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .any(|word| word == "MenuBarGenerations")
            }) {
                naming.push(relative);
            }
        }
        assert_eq!(
            naming,
            vec!["neovm-eval/src/emacs_core/runtime/eval/keyboard.rs"],
            "MenuBarGenerations may be named only by the evaluator's dispatch table"
        );
    }

    #[test]
    fn minting_advances() {
        let mut generations = super::MenuBarGenerations::default();
        assert_eq!(generations.mint().get(), 1);
        assert_eq!(generations.mint().get(), 2);
        assert!(super::MenuBarGeneration::ZERO.is_zero());
        assert!(!super::MenuBarGeneration::from_test_index(2).is_zero());
    }
}

/// Top-level heading in a shallow native macOS menu-bar snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarHeading {
    pub key: String,
    pub title: String,
}

/// Payload of a [`NativeMenuBarSnapshot`], typed so shallow recomputes and
/// deep fills cannot be confused or half-populated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeMenuBarUpdate {
    /// Shallow recompute (`update_menu_bar`): establishes the ordered
    /// top-level slot list and invalidates every submenu (`Stale`).
    Shallow(Vec<NativeMenuBarHeading>),
    /// Deep fill (`menuNeedsUpdate:`): populates submenus of existing slots
    /// keyed by `pane.key`, without re-deriving or shifting the slot list.
    Deep(Vec<NativeMenuBarPane>),
}

/// Pure-data snapshot of the global macOS menu bar (`[NSApp setMainMenu:]`).
///
/// Built strictly on the Main evaluator thread from active keymaps and sent
/// to the AppKit main thread as immutable data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarSnapshot {
    pub generation: MenuBarGeneration,
    pub frame_id: FrameId,
    pub enabled: bool,
    pub update: NativeMenuBarUpdate,
}

/// One deep-filled top-level Emacs menu bar pane (e.g., `File`, `Edit`,
/// `Options`, `Help`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuBarPane {
    pub key: String,
    pub title: String,
    pub items: Vec<NativeMenuBarItem>,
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
