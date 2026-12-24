//! Owning adapter for GLib's nullable `GError **` convention.
//!
//! Native APIs write a full-transfer `GError` into the slot on failure. Keeping
//! that pointer private guarantees the message is extracted safely and freed
//! once through the runtime-loaded `g_error_free`.

use std::ffi::CStr;
use std::{mem, ptr};

use super::sys::{self, GError};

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

#[cfg(test)]
#[path = "glib_error/tests/glib_error_test.rs"]
mod tests;
