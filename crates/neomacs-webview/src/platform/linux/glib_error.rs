//! Owning and writing adapters for GLib's nullable `GError **` convention.
//!
//! - [`GlibErrorSlot`] receives a full-transfer `GError *` from GLib/WPE calls
//!   and guarantees it is freed once via runtime-loaded `g_error_free`.
//! - [`GlibErrorOut`] and the [`run_gerror_gboolean_vfunc`] /
//!   [`run_gerror_pointer_vfunc`] boundary combinators enforce the inverse
//!   contract on Rust-implemented WPEPlatform vfuncs: every failure return
//!   (`FALSE` / `NULL`), including a caught panic, populates `*error` when the
//!   caller supplied a non-null `GError **` slot. WebKit's
//!   `AcceleratedBackingStore::renderPendingBuffer()` dereferences
//!   `error->message` unconditionally whenever `wpe_view_render_buffer()`
//!   returns `FALSE` (issue #1408).

use std::ffi::{CStr, CString};
use std::sync::OnceLock;
use std::{mem, ptr};

use super::sys::{self, GError, GQuark, gboolean};

pub(super) struct GlibErrorSlot {
    raw: *mut GError,
}

impl GlibErrorSlot {
    pub(super) const fn new() -> Self {
        Self {
            raw: ptr::null_mut(),
        }
    }

    /// Returns the storage address expected by a GLib `GError **` parameter.
    pub(super) fn out_ptr(&mut self) -> *mut *mut GError {
        ptr::from_mut(&mut self.raw)
    }

    pub(super) fn is_set(&self) -> bool {
        !self.raw.is_null()
    }

    pub(super) fn into_message(mut self, fallback: &str) -> String {
        self.take_message().unwrap_or_else(|| fallback.to_owned())
    }

    fn take_message(&mut self) -> Option<String> {
        let raw = mem::replace(&mut self.raw, ptr::null_mut());
        if raw.is_null() {
            return None;
        }
        // SAFETY: GLib error out-parameters return a newly allocated,
        // full-transfer `GError` whose `message` is a NUL-terminated UTF-8
        // string (or null). `take_message` clears `self.raw` before freeing, so
        // it cannot be read or freed twice.
        unsafe {
            let msg_ptr = (*raw).message;
            let text = if msg_ptr.is_null() {
                None
            } else {
                Some(CStr::from_ptr(msg_ptr).to_string_lossy().into_owned())
            };
            (sys::loaded_api().g_error_free)(raw);
            text
        }
    }
}

impl Drop for GlibErrorSlot {
    fn drop(&mut self) {
        let _ = self.take_message();
    }
}

/// Stable GLib error codes under the `neomacs-wpe-error-quark` domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub(super) enum WpeVfuncErrorCode {
    NullArgument = 1,
    MissingViewState = 2,
    ReentrantViewStateBorrow = 3,
    DetachedRenderCallback = 4,
    InvalidDimensions = 5,
    ReentrantFrameCapture = 6,
    FrameCaptureFailed = 7,
    CallbackReturnedFailureWithoutError = 8,
    MissingDelegateDisplay = 9,
    VfuncPanicked = 10,
}

/// Typed rejection reported across a WPEPlatform `GError **` vfunc boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum WpeVfuncError {
    #[error("WPE render_buffer received null view, buffer, or user_data")]
    NullArgument,
    #[error("WPE view is missing Neomacs ViewState qdata")]
    MissingViewState,
    #[error("WPE view render_buffer sink is already borrowed")]
    ReentrantViewStateBorrow,
    #[error("WPE view render_buffer callback is detached")]
    DetachedRenderCallback,
    #[error("WPE buffer dimensions {width}x{height} outside 1..={max}")]
    InvalidDimensions { width: u32, height: u32, max: u32 },
    #[error("WPE render_buffer frame capture is reentrant")]
    ReentrantFrameCapture,
    #[error("WPE frame capture failed: {detail}")]
    FrameCaptureFailed { detail: String },
    #[error("WPE vfunc {name} returned failure without setting GError")]
    CallbackReturnedFailureWithoutError { name: &'static str },
    #[error("WPE display adapter is missing its delegate WPEDisplay")]
    MissingDelegateDisplay,
    #[error("WPE vfunc {name} panicked: {detail}")]
    VfuncPanicked { name: &'static str, detail: String },
}

impl WpeVfuncError {
    pub(super) const fn code(&self) -> WpeVfuncErrorCode {
        match self {
            Self::NullArgument => WpeVfuncErrorCode::NullArgument,
            Self::MissingViewState => WpeVfuncErrorCode::MissingViewState,
            Self::ReentrantViewStateBorrow => WpeVfuncErrorCode::ReentrantViewStateBorrow,
            Self::DetachedRenderCallback => WpeVfuncErrorCode::DetachedRenderCallback,
            Self::InvalidDimensions { .. } => WpeVfuncErrorCode::InvalidDimensions,
            Self::ReentrantFrameCapture => WpeVfuncErrorCode::ReentrantFrameCapture,
            Self::FrameCaptureFailed { .. } => WpeVfuncErrorCode::FrameCaptureFailed,
            Self::CallbackReturnedFailureWithoutError { .. } => {
                WpeVfuncErrorCode::CallbackReturnedFailureWithoutError
            }
            Self::MissingDelegateDisplay => WpeVfuncErrorCode::MissingDelegateDisplay,
            Self::VfuncPanicked { .. } => WpeVfuncErrorCode::VfuncPanicked,
        }
    }
}

fn neomacs_wpe_error_quark() -> Option<GQuark> {
    static QUARK: OnceLock<GQuark> = OnceLock::new();
    let api = sys::api().ok()?;
    Some(*QUARK.get_or_init(|| unsafe {
        (api.g_quark_from_static_string)(c"neomacs-wpe-error-quark".as_ptr())
    }))
}

fn sanitize_c_message(message: &str) -> CString {
    if !message.as_bytes().contains(&0)
        && let Ok(clean) = CString::new(message)
    {
        return clean;
    }
    let replaced: Vec<u8> = message
        .as_bytes()
        .iter()
        .map(|&byte| if byte == 0 { b'?' } else { byte })
        .collect();
    CString::new(replaced).unwrap_or_else(|_| c"neomacs WPE vfunc failed".to_owned())
}

/// Safe writer for a caller-supplied GLib `GError **` out-parameter.
///
/// Upholds GLib's `g_set_error_literal` invariants:
/// - A null `GError **` pointer is a no-op.
/// - A non-null `*error` already set by a callee is preserved (never overwritten
///   or leaked).
/// - Interior NUL bytes in dynamic messages are sanitized before `CString`
///   allocation so writing an error can never panic across the C ABI.
pub(super) struct GlibErrorOut {
    slot: *mut *mut GError,
}

impl GlibErrorOut {
    /// Wrap a `GError **` received from a C/GLib caller.
    ///
    /// # Safety
    /// If non-null, `slot` must point to a writable, properly aligned
    /// `*mut GError` (initialized to null or a valid `GError *`) for the
    /// duration of the vfunc call.
    pub(super) const unsafe fn from_raw(slot: *mut *mut GError) -> Self {
        Self { slot }
    }

    pub(super) const fn raw(&self) -> *mut *mut GError {
        self.slot
    }

    /// Populate `*slot` if `slot` is non-null and `*slot` is currently null.
    pub(super) fn set_if_unset(&mut self, error: &WpeVfuncError) {
        if self.slot.is_null() {
            return;
        }
        let Ok(api) = sys::api() else {
            return;
        };
        let Some(domain) = neomacs_wpe_error_quark() else {
            return;
        };
        // SAFETY: `self.slot` was validated by `from_raw`'s caller as a valid
        // writable `GError **` for this vfunc call.
        unsafe {
            if !(*self.slot).is_null() {
                return;
            }
            let message = sanitize_c_message(&error.to_string());
            let allocated =
                (api.g_error_new_literal)(domain, error.code() as sys::gint, message.as_ptr());
            *self.slot = allocated;
        }
    }
}

fn panic_payload_detail(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic payload>".to_owned())
}

/// Run a fallible GLib/WPE `extern "C"` vfunc returning `gboolean` (`TRUE`/`FALSE`).
///
/// Compile-time contract:
/// - `Ok(())` returns `1` (`TRUE`) without modifying `error`.
/// - `Err(err)` populates `error` (unless already populated by a delegate) and
///   returns `0` (`FALSE`).
/// - Any panic is caught, logged, populates `error` with `VfuncPanicked`, and
///   returns `0` (`FALSE`).
///
/// # Safety
/// `error` must satisfy [`GlibErrorOut::from_raw`].
pub(super) unsafe fn run_gerror_gboolean_vfunc(
    name: &'static str,
    error: *mut *mut GError,
    body: impl FnOnce(&mut GlibErrorOut) -> Result<(), WpeVfuncError>,
) -> gboolean {
    let mut out = unsafe { GlibErrorOut::from_raw(error) };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut out))) {
        Ok(Ok(())) => 1,
        Ok(Err(err)) => {
            out.set_if_unset(&err);
            0
        }
        Err(payload) => {
            let detail = panic_payload_detail(payload.as_ref());
            tracing::error!(
                name,
                detail,
                "Rust WPE vfunc panicked; reporting GError and returning FALSE"
            );
            out.set_if_unset(&WpeVfuncError::VfuncPanicked { name, detail });
            0
        }
    }
}

/// Run a fallible GLib/WPE `extern "C"` vfunc returning `*mut T` (non-null on
/// success, null on error).
///
/// Populates `error` on every `Err` or caught panic before returning null.
///
/// # Safety
/// `error` must satisfy [`GlibErrorOut::from_raw`].
pub(super) unsafe fn run_gerror_pointer_vfunc<T>(
    name: &'static str,
    error: *mut *mut GError,
    body: impl FnOnce(&mut GlibErrorOut) -> Result<*mut T, WpeVfuncError>,
) -> *mut T {
    let mut out = unsafe { GlibErrorOut::from_raw(error) };
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&mut out))) {
        Ok(Ok(value)) => value,
        Ok(Err(err)) => {
            out.set_if_unset(&err);
            ptr::null_mut()
        }
        Err(payload) => {
            let detail = panic_payload_detail(payload.as_ref());
            tracing::error!(
                name,
                detail,
                "Rust WPE vfunc panicked; reporting GError and returning NULL"
            );
            out.set_if_unset(&WpeVfuncError::VfuncPanicked { name, detail });
            ptr::null_mut()
        }
    }
}

#[cfg(test)]
#[path = "glib_error/tests/glib_error_test.rs"]
mod tests;
