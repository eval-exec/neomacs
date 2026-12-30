//! macOS AppKit platform capabilities.

#[cfg(target_os = "macos")]
pub(crate) mod app_presence;
#[cfg(target_os = "macos")]
pub(crate) mod applescript;
#[cfg(target_os = "macos")]
pub(crate) mod bell;
#[cfg(target_os = "macos")]
pub(crate) mod dock;
#[cfg(target_os = "macos")]
pub(crate) mod font_panel;
pub(crate) mod frame_stacking;
#[cfg(target_os = "macos")]
pub(crate) mod menu_bar_hiding;
pub(crate) mod pointer;
