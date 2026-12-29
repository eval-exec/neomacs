//! macOS AppKit platform capabilities.

#[cfg(target_os = "macos")]
pub(crate) mod app_presence;
#[cfg(target_os = "macos")]
pub(crate) mod applescript;
#[cfg(target_os = "macos")]
pub(crate) mod bell;
#[cfg(target_os = "macos")]
pub(crate) mod dock;
pub(crate) mod frame_stacking;
pub(crate) mod pointer;
