//! Pure-data protocol snapshots for native macOS per-window `NSToolbar`.
//!
//! Built strictly on the Main evaluator thread from `tool-bar-map` and pushed
//! asynchronously to the AppKit main thread (`nsmenu.m:1095-1411` contract).

use crate::ui_types::{ToolBarImageSource, ToolBarItemType};

/// Pure-data snapshot of a single top-level macOS window's native `NSToolbar`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeToolBarSnapshot {
    pub generation: u64,
    pub frame_id: u64,
    pub visible: bool,
    /// True when `frame-inhibit-implied-resize` inhibits an outer-window resize
    /// for `tool-bar-lines` (`src/nsfns.m:770`, `src/frame.c:200-217`).
    pub inhibit_implied_resize: bool,
    pub items: Vec<NativeToolBarItem>,
}

/// One button inside a native macOS `NSToolbar`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeToolBarItem {
    /// 1-based monotonic dispatch identifier stamped onto the AppKit
    /// `NSToolbarItem` subclass ivars and verified on the Main evaluator thread.
    pub item_id: u32,
    pub key: String,
    pub label: String,
    pub help: String,
    pub image: Option<ToolBarImageSource>,
    pub enabled: bool,
    pub selected: bool,
    pub item_type: ToolBarItemType,
}

/// Read-only inspection snapshot of a live AppKit `NSWindow`'s `NSToolbar`
/// used by in-process macOS GUI tests (enabled only under
/// `cfg(any(test, feature = "gui-test-control"))`).
#[cfg(feature = "gui-test-control")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeToolBarInspectFrame {
    pub frame_id: u64,
    pub attached: bool,
    pub visible: bool,
    pub generation: u64,
    pub title_bar_height: u32,
    pub toolbar_height: u32,
    pub items: Vec<NativeToolBarInspectItem>,
}

#[cfg(feature = "gui-test-control")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeToolBarInspectItem {
    pub item_id: u32,
    pub key: String,
    pub label: String,
    pub tooltip: String,
    pub enabled: bool,
    pub selected: bool,
    pub is_toggle: bool,
    pub has_image: bool,
    pub generation: u64,
    pub frame_id: u64,
}
