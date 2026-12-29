//! Windows Win32 platform capabilities.

#[cfg(target_os = "windows")]
pub(crate) mod bell;
pub(crate) mod frame_stacking;
pub(crate) mod pointer;
