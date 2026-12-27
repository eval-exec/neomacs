//! Pure-Rust C ABI definitions for GLib/GObject, WPEPlatform 2.0, and WPE WebKit 2.0.
//!
//! No compile-time C headers, `pkg-config`, or `bindgen` are needed: all symbols
//! are resolved dynamically at runtime via `dlopen` (`libWPEWebKit-2.0.so.1`),
//! and both WPE 2.50.x and WPE 2.52.x class layouts are modeled explicitly so
//! one binary runs cleanly across both ABI revisions.

#![allow(non_camel_case_types, non_upper_case_globals)]

use std::ffi::{c_char, c_double, c_int, c_uint, c_ulong, c_void};

// GLib / GObject primitive typedefs (matching <glib/gtypes.h> on Linux).
pub(crate) type gboolean = c_int;
pub(crate) type gchar = c_char;
pub(crate) type gint = c_int;
pub(crate) type guint = c_uint;
pub(crate) type guint32 = u32;
pub(crate) type guint64 = u64;
pub(crate) type gulong = c_ulong;
pub(crate) type gdouble = c_double;
pub(crate) type gsize = usize;
pub(crate) type gssize = isize;
pub(crate) type gpointer = *mut c_void;
pub(crate) type gconstpointer = *const c_void;
pub(crate) type GQuark = guint32;
pub(crate) type GType = usize;

// Opaque C handles.
macro_rules! opaque_type {
    ($($name:ident),* $(,)?) => {
        $(
            #[repr(C)]
            pub(crate) struct $name {
                _opaque: [u8; 0],
            }
        )*
    };
}

opaque_type!(
    GObject,
    GTypeInstance,
    GMainContext,
    GBytes,
    GAsyncResult,
    GCancellable,
    GClosure,
    WPEDisplay,
    WPEView,
    WPEToplevel,
    WPEBuffer,
    WPEBufferDMABuf,
    WPEBufferDMABufFormats,
    WPEBufferFormats,
    WPEClipboard,
    WPEDRMDevice,
    WPEEvent,
    WPEGamepadManager,
    WPEKeymap,
    WPEScreen,
    WPEInputMethodContext,
    WebKitWebView,
    WebKitNetworkSession,
    WebKitCookieManager,
    WebKitBackForwardList,
    WebKitBackForwardListItem,
    WebKitFindController,
    WebKitSettings,
    WebKitPolicyDecision,
    WebKitNavigationPolicyDecision,
    WebKitNavigationAction,
    WebKitURIRequest,
    JSCValue,
);

#[cfg(test)]
opaque_type!(WPEBufferSHM);

// Concrete GLib / GObject ABI structs (stable across GLib 2.x).
#[repr(C)]
pub(crate) struct GError {
    pub domain: GQuark,
    pub code: gint,
    pub message: *mut gchar,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GTypeClass {
    pub g_type: GType,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct GTypeQuery {
    pub r#type: GType,
    pub type_name: *const gchar,
    pub class_size: guint,
    pub instance_size: guint,
}

#[repr(C)]
pub(crate) struct GObjectClass {
    pub g_type_class: GTypeClass,
    pub construct_properties: gpointer,
    pub constructor: gpointer,
    pub set_property: gpointer,
    pub get_property: gpointer,
    pub dispose: gpointer,
    pub finalize: gpointer,
    pub dispatch_properties_changed: gpointer,
    pub notify: gpointer,
    pub constructed: gpointer,
    pub flags: gsize,
    pub n_construct_properties: gsize,
    pub pspecs: gpointer,
    pub n_pspecs: gsize,
    pub pdummy: [gpointer; 3],
}

// Concrete WPE structs.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WPERectangle {
    pub x: c_int,
    pub y: c_int,
    pub width: c_int,
    pub height: c_int,
}

// Callback function pointer types.
pub(crate) type GCallback = Option<unsafe extern "C" fn()>;
pub(crate) type GClosureNotify = Option<unsafe extern "C" fn(gpointer, *mut GClosure)>;
pub(crate) type GDestroyNotify = Option<unsafe extern "C" fn(gpointer)>;
pub(crate) type GClassInitFunc = Option<unsafe extern "C" fn(gpointer, gpointer)>;
pub(crate) type GInstanceInitFunc = Option<unsafe extern "C" fn(*mut GTypeInstance, gpointer)>;
pub(crate) type GAsyncReadyCallback =
    Option<unsafe extern "C" fn(*mut GObject, *mut GAsyncResult, gpointer)>;
pub(crate) type WPEToplevelForeachViewFunc =
    Option<unsafe extern "C" fn(*mut WPEToplevel, *mut WPEView, gpointer) -> gboolean>;

// WPE Platform class vtable layouts.
//
// WPE 2.50.x and WPE 2.52.x differ in two class layouts:
// - `WPEDisplayClass`: 2.52 replaced `get_preferred_dma_buf_formats` with
//   `get_preferred_buffer_formats` (same slot) and inserted `create_toplevel`
//   immediately before `create_gamepad_manager`.
// - `WPEViewClass`: 2.52 inserted `buffers_changed` immediately before
//   `render_buffer`.
// - `WPEToplevelClass`: identical field offsets across 2.50 and 2.52.

#[repr(C)]
pub(crate) struct WPEDisplayClassV2_50 {
    pub parent_class: GObjectClass,
    pub connect: Option<unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gboolean>,
    pub create_view: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEView>,
    pub get_egl_display:
        Option<unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gpointer>,
    pub get_keymap: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEKeymap>,
    pub get_clipboard: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEClipboard>,
    pub get_preferred_dma_buf_formats:
        Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEBufferDMABufFormats>,
    pub get_n_screens: Option<unsafe extern "C" fn(*mut WPEDisplay) -> guint>,
    pub get_screen: Option<unsafe extern "C" fn(*mut WPEDisplay, guint) -> *mut WPEScreen>,
    pub get_drm_device: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEDRMDevice>,
    pub use_explicit_sync: Option<unsafe extern "C" fn(*mut WPEDisplay) -> gboolean>,
    pub create_input_method_context:
        Option<unsafe extern "C" fn(*mut WPEDisplay, *mut WPEView) -> *mut WPEInputMethodContext>,
    pub create_gamepad_manager:
        Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEGamepadManager>,
    pub padding: [gpointer; 32],
}

#[repr(C)]
pub(crate) struct WPEDisplayClassV2_52 {
    pub parent_class: GObjectClass,
    pub connect: Option<unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gboolean>,
    pub create_view: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEView>,
    pub get_egl_display:
        Option<unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gpointer>,
    pub get_keymap: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEKeymap>,
    pub get_clipboard: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEClipboard>,
    pub get_preferred_buffer_formats:
        Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEBufferFormats>,
    pub get_n_screens: Option<unsafe extern "C" fn(*mut WPEDisplay) -> guint>,
    pub get_screen: Option<unsafe extern "C" fn(*mut WPEDisplay, guint) -> *mut WPEScreen>,
    pub get_drm_device: Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEDRMDevice>,
    pub use_explicit_sync: Option<unsafe extern "C" fn(*mut WPEDisplay) -> gboolean>,
    pub create_input_method_context:
        Option<unsafe extern "C" fn(*mut WPEDisplay, *mut WPEView) -> *mut WPEInputMethodContext>,
    pub create_toplevel: Option<unsafe extern "C" fn(*mut WPEDisplay, guint) -> *mut WPEToplevel>,
    pub create_gamepad_manager:
        Option<unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEGamepadManager>,
    pub padding: [gpointer; 32],
}

#[repr(C)]
pub(crate) struct WPEViewClassV2_50 {
    pub parent_class: GObjectClass,
    pub render_buffer: Option<
        unsafe extern "C" fn(
            *mut WPEView,
            *mut WPEBuffer,
            *const WPERectangle,
            guint,
            *mut *mut GError,
        ) -> gboolean,
    >,
    pub lock_pointer: gpointer,
    pub unlock_pointer: gpointer,
    pub set_cursor_from_name: gpointer,
    pub set_cursor_from_bytes: gpointer,
    pub set_opaque_rectangles: gpointer,
    pub can_be_mapped: gpointer,
    pub get_accessible: gpointer,
    pub padding: [gpointer; 32],
}

#[repr(C)]
pub(crate) struct WPEViewClassV2_52 {
    pub parent_class: GObjectClass,
    pub buffers_changed: gpointer,
    pub render_buffer: Option<
        unsafe extern "C" fn(
            *mut WPEView,
            *mut WPEBuffer,
            *const WPERectangle,
            guint,
            *mut *mut GError,
        ) -> gboolean,
    >,
    pub lock_pointer: gpointer,
    pub unlock_pointer: gpointer,
    pub set_cursor_from_name: gpointer,
    pub set_cursor_from_bytes: gpointer,
    pub set_opaque_rectangles: gpointer,
    pub can_be_mapped: gpointer,
    pub get_accessible: gpointer,
    pub padding: [gpointer; 32],
}

#[repr(C)]
pub(crate) struct WPEToplevelClass {
    pub parent_class: GObjectClass,
    pub set_title: gpointer,
    pub get_screen: gpointer,
    pub resize: Option<unsafe extern "C" fn(*mut WPEToplevel, c_int, c_int) -> gboolean>,
    pub set_fullscreen: Option<unsafe extern "C" fn(*mut WPEToplevel, gboolean) -> gboolean>,
    pub set_maximized: gpointer,
    pub set_minimized: gpointer,
    pub get_preferred_formats: Option<unsafe extern "C" fn(*mut WPEToplevel) -> gpointer>,
    pub padding: [gpointer; 32],
}

// Enum types and constants (verified against WPE 2.50.4 & 2.52.3 and GLib 2.x).
#[cfg(test)]
pub(crate) type GSignalMatchType = guint;
#[cfg(test)]
pub(crate) const G_SIGNAL_MATCH_DATA: GSignalMatchType = 1 << 4;

pub(crate) type GConnectFlags = guint;
pub(crate) type GTypeFlags = guint;

pub(crate) type WPEToplevelState = guint;
pub(crate) const WPE_TOPLEVEL_STATE_FULLSCREEN: WPEToplevelState = 1 << 0;
pub(crate) const WPE_TOPLEVEL_STATE_ACTIVE: WPEToplevelState = 1 << 2;

pub(crate) type WPEEventType = guint;
pub(crate) const WPE_EVENT_POINTER_DOWN: WPEEventType = 1;
pub(crate) const WPE_EVENT_POINTER_UP: WPEEventType = 2;
pub(crate) const WPE_EVENT_POINTER_MOVE: WPEEventType = 3;
pub(crate) const WPE_EVENT_KEYBOARD_KEY_DOWN: WPEEventType = 7;
pub(crate) const WPE_EVENT_KEYBOARD_KEY_UP: WPEEventType = 8;

pub(crate) type WPEInputSource = guint;
pub(crate) const WPE_INPUT_SOURCE_MOUSE: WPEInputSource = 0;
pub(crate) const WPE_INPUT_SOURCE_KEYBOARD: WPEInputSource = 2;

pub(crate) type WPEModifiers = guint;
pub(crate) const WPE_MODIFIER_KEYBOARD_CONTROL: WPEModifiers = 1 << 0;
pub(crate) const WPE_MODIFIER_KEYBOARD_SHIFT: WPEModifiers = 1 << 1;
pub(crate) const WPE_MODIFIER_KEYBOARD_ALT: WPEModifiers = 1 << 2;
pub(crate) const WPE_MODIFIER_KEYBOARD_META: WPEModifiers = 1 << 3;

pub(crate) type WebKitWebProcessTerminationReason = guint;
pub(crate) const WEBKIT_WEB_PROCESS_CRASHED: WebKitWebProcessTerminationReason = 0;
pub(crate) const WEBKIT_WEB_PROCESS_EXCEEDED_MEMORY_LIMIT: WebKitWebProcessTerminationReason = 1;
pub(crate) const WEBKIT_WEB_PROCESS_TERMINATED_BY_API: WebKitWebProcessTerminationReason = 2;

pub(crate) type WebKitFindOptions = guint32;
pub(crate) const WEBKIT_FIND_OPTIONS_NONE: WebKitFindOptions = 0;
pub(crate) const WEBKIT_FIND_OPTIONS_CASE_INSENSITIVE: WebKitFindOptions = 1 << 0;
pub(crate) const WEBKIT_FIND_OPTIONS_BACKWARDS: WebKitFindOptions = 1 << 3;
pub(crate) const WEBKIT_FIND_OPTIONS_WRAP_AROUND: WebKitFindOptions = 1 << 4;

pub(crate) type WebKitCookiePersistentStorage = guint;
pub(crate) const WEBKIT_COOKIE_PERSISTENT_STORAGE_TEXT: WebKitCookiePersistentStorage = 0;

/// Public GLib doubly-linked list node layout (stable across GLib 2.x).
#[repr(C)]
pub(crate) struct GList {
    pub data: gpointer,
    pub next: *mut GList,
    pub prev: *mut GList,
}

/// Public GLib GArray layout; WPE owns the guint64 modifier array.
#[repr(C)]
pub(crate) struct GArray {
    pub data: *mut c_char,
    pub len: guint,
}
