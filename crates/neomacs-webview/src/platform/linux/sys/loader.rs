//! Runtime `dlopen` loader for `libWPEWebKit-2.0.so.1` (and its transitive
//! `libgobject-2.0` / `libglib-2.0` symbols).
//!
//! Keeping WPE WebKit out of the binary's `DT_NEEDED` table allows a single
//! default Linux build to launch on hosts without WPE installed, while
//! automatically supporting both WPE 2.50.x and WPE 2.52.x when present.

use std::ffi::{OsStr, OsString, c_char, c_double, c_int};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use libloading::Library;

use super::abi::*;

/// Standard SONAMEs for WPE WebKit 2.0 (which also exports WPEPlatform 2.0
/// and WPEPlatform headless on Linux).
const DEFAULT_SONAMES: &[&str] = &["libWPEWebKit-2.0.so.1", "libWPEWebKit-2.0.so"];

/// Optional directory override for locating `libWPEWebKit-2.0.so.1` at runtime.
pub(crate) const WPE_LIB_DIR_ENV: &str = "NEOMACS_WPE_LIB_DIR";

/// Set to a non-empty value other than `"0"` to disable loading WPE WebKit at
/// runtime (useful for testing WPE-absent degradation and for users who want
/// to opt out).
pub(crate) const DISABLE_WPE_ENV: &str = "NEOMACS_DISABLE_WPE";

/// Runtime ABI revision of the loaded WPEPlatform library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WpePlatformAbi {
    /// WPE WebKit 2.50.x (`WPEDisplayClassV2_50`, `WPEViewClassV2_50`,
    /// `wpe_display_get_preferred_dma_buf_formats`,
    /// `wpe_buffer_dma_buf_get_rendering_fence`).
    V2_50,
    /// WPE WebKit 2.52.x+ (`WPEDisplayClassV2_52`, `WPEViewClassV2_52`,
    /// `wpe_display_get_preferred_buffer_formats`,
    /// `wpe_buffer_get_rendering_fence`).
    V2_52,
}

/// Version-dispatched buffer-format & rendering-fence entry points.
pub(crate) enum WpeBufferFormatsApi {
    V2_50 {
        display_get_preferred_dma_buf_formats:
            unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEBufferDMABufFormats,
        buffer_dma_buf_get_rendering_fence: unsafe extern "C" fn(*mut WPEBufferDMABuf) -> c_int,
    },
    V2_52 {
        display_get_preferred_buffer_formats:
            unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEBufferFormats,
        buffer_get_rendering_fence: unsafe extern "C" fn(*mut WPEBuffer) -> c_int,
    },
}

/// WPE 2.52 renamed these symbols together. Format and builder handles
/// remain opaque; the loaded ABI determines which family owns both.
#[derive(Clone, Copy)]
pub(crate) struct FormatOps {
    pub get_device: unsafe extern "C" fn(gpointer) -> *mut WPEDRMDevice,
    pub get_n_groups: unsafe extern "C" fn(gpointer) -> guint,
    pub get_group_usage: unsafe extern "C" fn(gpointer, guint) -> guint,
    pub get_group_device: unsafe extern "C" fn(gpointer, guint) -> *mut WPEDRMDevice,
    pub get_group_n_formats: unsafe extern "C" fn(gpointer, guint) -> guint,
    pub get_format_fourcc: unsafe extern "C" fn(gpointer, guint, guint) -> u32,
    pub get_format_modifiers: unsafe extern "C" fn(gpointer, guint, guint) -> *mut GArray,
    pub builder_new: unsafe extern "C" fn(*mut WPEDRMDevice) -> gpointer,
    pub builder_append_group: unsafe extern "C" fn(gpointer, *mut WPEDRMDevice, guint),
    pub builder_append_format: unsafe extern "C" fn(gpointer, u32, u64),
    pub builder_end: unsafe extern "C" fn(gpointer) -> gpointer,
    pub builder_unref: unsafe extern "C" fn(gpointer),
    pub changed: unsafe extern "C" fn(*mut WPEToplevel),
}

impl FormatOps {
    /// Resolves the WPE 2.50 or 2.52 buffer-formats inspection and builder
    /// symbols from `library`.
    ///
    /// # Safety
    /// `library` must be a loaded `libWPEWebKit-2.0` handle whose exported
    /// buffer-format symbols match the C ABI selected by `abi` and outlive any
    /// returned function pointers.
    unsafe fn load(library: &Library, abi: WpePlatformAbi) -> Option<Self> {
        macro_rules! op {
            ($name:literal) => {
                // SAFETY: caller guarantees `library` matches `abi` and outlives
                // the returned function pointers.
                unsafe {
                    try_load_symbol(
                        library,
                        match abi {
                            WpePlatformAbi::V2_50 => concat!("wpe_buffer_dma_buf_formats_", $name),
                            WpePlatformAbi::V2_52 => concat!("wpe_buffer_formats_", $name),
                        },
                    )?
                }
            };
        }
        Some(Self {
            get_device: op!("get_device"),
            get_n_groups: op!("get_n_groups"),
            get_group_usage: op!("get_group_usage"),
            get_group_device: op!("get_group_device"),
            get_group_n_formats: op!("get_group_n_formats"),
            get_format_fourcc: op!("get_format_fourcc"),
            get_format_modifiers: op!("get_format_modifiers"),
            builder_new: op!("builder_new"),
            builder_append_group: op!("builder_append_group"),
            builder_append_format: op!("builder_append_format"),
            builder_end: op!("builder_end"),
            builder_unref: op!("builder_unref"),
            // SAFETY: caller guarantees `library` matches `abi` and outlives
            // the returned function pointer.
            changed: unsafe {
                try_load_symbol(
                    library,
                    match abi {
                        WpePlatformAbi::V2_50 => "wpe_toplevel_preferred_dma_buf_formats_changed",
                        WpePlatformAbi::V2_52 => "wpe_toplevel_preferred_buffer_formats_changed",
                    },
                )?
            },
        })
    }
}

/// Typed failure when probing or loading WPE WebKit at runtime.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum WpeLoadError {
    #[error("WPE WebKit runtime disabled via {DISABLE_WPE_ENV}")]
    Disabled,
    #[error(
        "WPE WebKit runtime library not found (tried {candidates}): {detail}; \
         install wpewebkit 2.50+ or set {WPE_LIB_DIR_ENV}"
    )]
    LibraryNotFound { candidates: String, detail: String },
    #[error("WPE WebKit library is missing required symbol `{symbol}`: {detail}")]
    MissingSymbol {
        symbol: &'static str,
        detail: String,
    },
    #[error("unsupported WPE WebKit runtime version {major}.{minor}.{micro}: {detail}")]
    UnsupportedAbi {
        major: u32,
        minor: u32,
        micro: u32,
        detail: String,
    },
}

/// Resolved WPE WebKit + WPEPlatform + GLib/GObject runtime function table.
///
/// The owning [`Library`] is retained inside the process-wide `OnceLock` and
/// intentionally never unloaded, because GLib/GObject type registrations live
/// for the remainder of the process lifetime.
pub(crate) struct WpeApi {
    _library: Library,
    pub version: (u32, u32, u32),
    pub abi: WpePlatformAbi,
    pub buffer_formats: WpeBufferFormatsApi,
    pub format_ops: Option<FormatOps>,

    // GLib / GObject core
    pub g_free: unsafe extern "C" fn(gpointer),
    pub g_list_free: unsafe extern "C" fn(*mut GList),
    pub g_error_free: unsafe extern "C" fn(*mut GError),
    pub g_error_new_literal: unsafe extern "C" fn(GQuark, gint, *const gchar) -> *mut GError,
    pub g_quark_from_static_string: unsafe extern "C" fn(*const gchar) -> GQuark,
    pub g_bytes_get_data: unsafe extern "C" fn(*mut GBytes, *mut gsize) -> gconstpointer,
    #[cfg(test)]
    pub g_bytes_new: unsafe extern "C" fn(gconstpointer, gsize) -> *mut GBytes,
    #[cfg(test)]
    pub g_bytes_unref: unsafe extern "C" fn(*mut GBytes),
    pub g_main_context_new: unsafe extern "C" fn() -> *mut GMainContext,
    pub g_main_context_unref: unsafe extern "C" fn(*mut GMainContext),
    pub g_main_context_acquire: unsafe extern "C" fn(*mut GMainContext) -> gboolean,
    pub g_main_context_release: unsafe extern "C" fn(*mut GMainContext),
    pub g_main_context_push_thread_default: unsafe extern "C" fn(*mut GMainContext),
    pub g_main_context_pop_thread_default: unsafe extern "C" fn(*mut GMainContext),
    pub g_main_context_iteration: unsafe extern "C" fn(*mut GMainContext, gboolean) -> gboolean,
    pub g_main_context_wakeup: unsafe extern "C" fn(*mut GMainContext),
    pub g_object_new: unsafe extern "C" fn(GType, *const c_char, ...) -> *mut GObject,
    pub g_object_ref: unsafe extern "C" fn(gpointer) -> gpointer,
    pub g_object_unref: unsafe extern "C" fn(gpointer),
    pub g_object_get_qdata: unsafe extern "C" fn(*mut GObject, GQuark) -> gpointer,
    pub g_object_set_qdata_full:
        unsafe extern "C" fn(*mut GObject, GQuark, gpointer, GDestroyNotify),
    pub g_type_check_instance_is_a: unsafe extern "C" fn(*mut GTypeInstance, GType) -> gboolean,
    pub g_type_query: unsafe extern "C" fn(GType, *mut GTypeQuery),
    pub g_type_register_static_simple: unsafe extern "C" fn(
        GType,
        *const gchar,
        guint,
        GClassInitFunc,
        guint,
        GInstanceInitFunc,
        GTypeFlags,
    ) -> GType,
    pub g_signal_connect_data: unsafe extern "C" fn(
        gpointer,
        *const gchar,
        GCallback,
        gpointer,
        GClosureNotify,
        GConnectFlags,
    ) -> gulong,
    pub g_signal_handler_disconnect: unsafe extern "C" fn(gpointer, gulong),
    pub g_signal_handler_is_connected: unsafe extern "C" fn(gpointer, gulong) -> gboolean,
    #[cfg(test)]
    pub g_signal_handler_find: unsafe extern "C" fn(
        gpointer,
        GSignalMatchType,
        guint,
        GQuark,
        *mut GClosure,
        gpointer,
        gpointer,
    ) -> gulong,

    // WPEPlatform Display
    pub wpe_display_get_type: unsafe extern "C" fn() -> GType,
    pub wpe_display_headless_new: unsafe extern "C" fn() -> *mut WPEDisplay,
    pub wpe_display_headless_new_for_device:
        unsafe extern "C" fn(*const c_char, *mut *mut GError) -> *mut WPEDisplay,
    pub wpe_display_connect: unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gboolean,
    pub wpe_display_get_egl_display:
        unsafe extern "C" fn(*mut WPEDisplay, *mut *mut GError) -> gpointer,
    pub wpe_display_get_keymap: unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEKeymap,
    pub wpe_display_get_clipboard: unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEClipboard,
    pub wpe_display_get_n_screens: unsafe extern "C" fn(*mut WPEDisplay) -> guint,
    pub wpe_display_get_screen: unsafe extern "C" fn(*mut WPEDisplay, guint) -> *mut WPEScreen,
    pub wpe_display_get_drm_device: unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEDRMDevice,
    pub wpe_display_use_explicit_sync: unsafe extern "C" fn(*mut WPEDisplay) -> gboolean,
    pub wpe_display_create_gamepad_manager:
        unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEGamepadManager,

    // WPEPlatform View
    pub wpe_view_get_type: unsafe extern "C" fn() -> GType,
    #[cfg(test)]
    pub wpe_view_new: unsafe extern "C" fn(*mut WPEDisplay) -> *mut WPEView,
    #[cfg(test)]
    pub wpe_view_get_display: unsafe extern "C" fn(*mut WPEView) -> *mut WPEDisplay,
    pub wpe_view_get_toplevel: unsafe extern "C" fn(*mut WPEView) -> *mut WPEToplevel,
    pub wpe_view_set_toplevel: unsafe extern "C" fn(*mut WPEView, *mut WPEToplevel),
    pub wpe_view_set_visible: unsafe extern "C" fn(*mut WPEView, gboolean),
    pub wpe_view_map: unsafe extern "C" fn(*mut WPEView),
    pub wpe_view_resized: unsafe extern "C" fn(*mut WPEView, c_int, c_int),
    pub wpe_view_get_has_focus: unsafe extern "C" fn(*mut WPEView) -> gboolean,
    pub wpe_view_focus_in: unsafe extern "C" fn(*mut WPEView),
    pub wpe_view_focus_out: unsafe extern "C" fn(*mut WPEView),
    pub wpe_view_event: unsafe extern "C" fn(*mut WPEView, *mut WPEEvent),
    pub wpe_view_buffer_rendered: unsafe extern "C" fn(*mut WPEView, *mut WPEBuffer),
    pub wpe_view_buffer_released: unsafe extern "C" fn(*mut WPEView, *mut WPEBuffer),

    // WPEPlatform Toplevel
    pub wpe_toplevel_get_type: unsafe extern "C" fn() -> GType,
    pub wpe_toplevel_get_display: unsafe extern "C" fn(*mut WPEToplevel) -> *mut WPEDisplay,
    pub wpe_toplevel_get_state: unsafe extern "C" fn(*mut WPEToplevel) -> WPEToplevelState,
    pub wpe_toplevel_state_changed: unsafe extern "C" fn(*mut WPEToplevel, WPEToplevelState),
    pub wpe_toplevel_get_scale: unsafe extern "C" fn(*mut WPEToplevel) -> gdouble,
    pub wpe_toplevel_scale_changed: unsafe extern "C" fn(*mut WPEToplevel, gdouble),
    pub wpe_toplevel_resize: unsafe extern "C" fn(*mut WPEToplevel, c_int, c_int) -> gboolean,
    pub wpe_toplevel_resized: unsafe extern "C" fn(*mut WPEToplevel, c_int, c_int),
    pub wpe_toplevel_foreach_view:
        unsafe extern "C" fn(*mut WPEToplevel, WPEToplevelForeachViewFunc, gpointer),

    // WPEPlatform Buffer & DMA-BUF
    pub wpe_buffer_get_width: unsafe extern "C" fn(*mut WPEBuffer) -> c_int,
    pub wpe_buffer_get_height: unsafe extern "C" fn(*mut WPEBuffer) -> c_int,
    pub wpe_buffer_import_to_pixels:
        unsafe extern "C" fn(*mut WPEBuffer, *mut *mut GError) -> *mut GBytes,
    pub wpe_buffer_dma_buf_get_type: unsafe extern "C" fn() -> GType,
    #[cfg(test)]
    pub wpe_buffer_dma_buf_new: unsafe extern "C" fn(
        *mut WPEDisplay,
        c_int,
        c_int,
        guint32,
        guint32,
        *mut c_int,
        *mut guint32,
        *mut guint32,
        guint64,
    ) -> *mut WPEBufferDMABuf,
    #[cfg(test)]
    pub wpe_buffer_shm_new: unsafe extern "C" fn(
        *mut WPEDisplay,
        c_int,
        c_int,
        guint32,
        *mut GBytes,
        guint,
    ) -> *mut WPEBufferSHM,
    pub wpe_buffer_dma_buf_get_format: unsafe extern "C" fn(*mut WPEBufferDMABuf) -> guint32,
    pub wpe_buffer_dma_buf_get_n_planes: unsafe extern "C" fn(*mut WPEBufferDMABuf) -> guint32,
    pub wpe_buffer_dma_buf_get_fd: unsafe extern "C" fn(*mut WPEBufferDMABuf, guint32) -> c_int,
    pub wpe_buffer_dma_buf_get_offset:
        unsafe extern "C" fn(*mut WPEBufferDMABuf, guint32) -> guint32,
    pub wpe_buffer_dma_buf_get_stride:
        unsafe extern "C" fn(*mut WPEBufferDMABuf, guint32) -> guint32,
    pub wpe_buffer_dma_buf_get_modifier: unsafe extern "C" fn(*mut WPEBufferDMABuf) -> guint64,

    // WPEPlatform Events
    pub wpe_event_keyboard_new: unsafe extern "C" fn(
        WPEEventType,
        *mut WPEView,
        WPEInputSource,
        guint32,
        WPEModifiers,
        guint,
        guint,
    ) -> *mut WPEEvent,
    pub wpe_event_pointer_move_new: unsafe extern "C" fn(
        WPEEventType,
        *mut WPEView,
        WPEInputSource,
        guint32,
        WPEModifiers,
        c_double,
        c_double,
        c_double,
        c_double,
    ) -> *mut WPEEvent,
    pub wpe_event_pointer_button_new: unsafe extern "C" fn(
        WPEEventType,
        *mut WPEView,
        WPEInputSource,
        guint32,
        WPEModifiers,
        guint,
        c_double,
        c_double,
        guint,
    ) -> *mut WPEEvent,
    pub wpe_event_scroll_new: unsafe extern "C" fn(
        *mut WPEView,
        WPEInputSource,
        guint32,
        WPEModifiers,
        c_double,
        c_double,
        gboolean,
        gboolean,
        c_double,
        c_double,
    ) -> *mut WPEEvent,
    pub wpe_event_unref: unsafe extern "C" fn(*mut WPEEvent),

    // WebKit & JSC
    pub webkit_network_session_new:
        unsafe extern "C" fn(*const c_char, *const c_char) -> *mut WebKitNetworkSession,
    pub webkit_network_session_new_ephemeral: unsafe extern "C" fn() -> *mut WebKitNetworkSession,
    pub webkit_web_view_get_type: unsafe extern "C" fn() -> GType,
    pub webkit_web_view_get_settings:
        unsafe extern "C" fn(*mut WebKitWebView) -> *mut WebKitSettings,
    pub webkit_settings_set_enable_javascript: unsafe extern "C" fn(*mut WebKitSettings, gboolean),
    pub webkit_settings_set_enable_developer_extras:
        unsafe extern "C" fn(*mut WebKitSettings, gboolean),
    pub webkit_web_view_get_wpe_view: unsafe extern "C" fn(*mut WebKitWebView) -> *mut WPEView,
    pub webkit_web_view_load_uri: unsafe extern "C" fn(*mut WebKitWebView, *const c_char),
    pub webkit_web_view_load_html:
        unsafe extern "C" fn(*mut WebKitWebView, *const c_char, *const c_char),
    pub webkit_web_view_can_go_back: unsafe extern "C" fn(*mut WebKitWebView) -> gboolean,
    pub webkit_web_view_go_back: unsafe extern "C" fn(*mut WebKitWebView),
    pub webkit_web_view_can_go_forward: unsafe extern "C" fn(*mut WebKitWebView) -> gboolean,
    pub webkit_web_view_go_forward: unsafe extern "C" fn(*mut WebKitWebView),
    pub webkit_web_view_reload: unsafe extern "C" fn(*mut WebKitWebView),
    pub webkit_web_view_stop_loading: unsafe extern "C" fn(*mut WebKitWebView),
    pub webkit_web_view_get_zoom_level: unsafe extern "C" fn(*mut WebKitWebView) -> gdouble,
    pub webkit_web_view_set_zoom_level: unsafe extern "C" fn(*mut WebKitWebView, gdouble),
    pub webkit_web_view_get_back_forward_list:
        unsafe extern "C" fn(*mut WebKitWebView) -> *mut WebKitBackForwardList,
    pub webkit_web_view_go_to_back_forward_list_item:
        unsafe extern "C" fn(*mut WebKitWebView, *mut WebKitBackForwardListItem),
    pub webkit_back_forward_list_get_current_item:
        unsafe extern "C" fn(*mut WebKitBackForwardList) -> *mut WebKitBackForwardListItem,
    pub webkit_back_forward_list_get_nth_item:
        unsafe extern "C" fn(*mut WebKitBackForwardList, gint) -> *mut WebKitBackForwardListItem,
    pub webkit_back_forward_list_get_back_list_with_limit:
        unsafe extern "C" fn(*mut WebKitBackForwardList, guint) -> *mut GList,
    pub webkit_back_forward_list_get_forward_list_with_limit:
        unsafe extern "C" fn(*mut WebKitBackForwardList, guint) -> *mut GList,
    pub webkit_back_forward_list_item_get_title:
        unsafe extern "C" fn(*mut WebKitBackForwardListItem) -> *const c_char,
    pub webkit_back_forward_list_item_get_uri:
        unsafe extern "C" fn(*mut WebKitBackForwardListItem) -> *const c_char,
    pub webkit_web_view_get_find_controller:
        unsafe extern "C" fn(*mut WebKitWebView) -> *mut WebKitFindController,
    pub webkit_find_controller_search:
        unsafe extern "C" fn(*mut WebKitFindController, *const c_char, WebKitFindOptions, guint),
    pub webkit_find_controller_search_next: unsafe extern "C" fn(*mut WebKitFindController),
    pub webkit_find_controller_search_previous: unsafe extern "C" fn(*mut WebKitFindController),
    pub webkit_find_controller_search_finish: unsafe extern "C" fn(*mut WebKitFindController),
    pub webkit_web_view_get_network_session:
        unsafe extern "C" fn(*mut WebKitWebView) -> *mut WebKitNetworkSession,
    pub webkit_network_session_is_ephemeral:
        unsafe extern "C" fn(*mut WebKitNetworkSession) -> gboolean,
    pub webkit_network_session_get_cookie_manager:
        unsafe extern "C" fn(*mut WebKitNetworkSession) -> *mut WebKitCookieManager,
    pub webkit_cookie_manager_set_persistent_storage: unsafe extern "C" fn(
        *mut WebKitCookieManager,
        *const c_char,
        WebKitCookiePersistentStorage,
    ),
    pub webkit_web_view_get_title: unsafe extern "C" fn(*mut WebKitWebView) -> *const c_char,
    pub webkit_web_view_get_uri: unsafe extern "C" fn(*mut WebKitWebView) -> *const c_char,
    pub webkit_web_view_get_estimated_load_progress:
        unsafe extern "C" fn(*mut WebKitWebView) -> gdouble,
    pub webkit_web_view_is_loading: unsafe extern "C" fn(*mut WebKitWebView) -> gboolean,
    pub webkit_web_view_evaluate_javascript: unsafe extern "C" fn(
        *mut WebKitWebView,
        *const c_char,
        gssize,
        *const c_char,
        *const c_char,
        *mut GCancellable,
        GAsyncReadyCallback,
        gpointer,
    ),
    pub webkit_web_view_evaluate_javascript_finish: unsafe extern "C" fn(
        *mut WebKitWebView,
        *mut GAsyncResult,
        *mut *mut GError,
    ) -> *mut JSCValue,
    pub webkit_navigation_policy_decision_get_navigation_action:
        unsafe extern "C" fn(*mut WebKitNavigationPolicyDecision) -> *mut WebKitNavigationAction,
    pub webkit_navigation_action_get_request:
        unsafe extern "C" fn(*mut WebKitNavigationAction) -> *mut WebKitURIRequest,
    pub webkit_uri_request_get_uri: unsafe extern "C" fn(*mut WebKitURIRequest) -> *const c_char,
    pub webkit_policy_decision_ignore: unsafe extern "C" fn(*mut WebKitPolicyDecision),
    pub jsc_value_is_undefined: unsafe extern "C" fn(*mut JSCValue) -> gboolean,
    pub jsc_value_is_null: unsafe extern "C" fn(*mut JSCValue) -> gboolean,
    pub jsc_value_to_json: unsafe extern "C" fn(*mut JSCValue, guint) -> *mut c_char,
}

// SAFETY: `WpeApi` contains only immutable resolved function pointers and the
// loaded `Library` handle kept alive for the lifetime of the process.
unsafe impl Send for WpeApi {}
unsafe impl Sync for WpeApi {}

static WPE_API: OnceLock<Result<WpeApi, WpeLoadError>> = OnceLock::new();

/// Return the process-wide runtime-loaded WPE WebKit API table.
pub(crate) fn api() -> Result<&'static WpeApi, &'static WpeLoadError> {
    WPE_API.get_or_init(load_default).as_ref()
}

/// Return the already-loaded WPE WebKit API table.
///
/// Only call from paths that already hold a live WPE/GObject handle (such as
/// `Drop` implementations or C callbacks invoked by WPE itself).
pub(crate) fn loaded_api() -> &'static WpeApi {
    api().expect("WPE WebKit runtime API must already be loaded")
}

fn is_disabled_env(value: Option<&OsStr>) -> bool {
    value.is_some_and(|raw| !raw.is_empty() && raw != OsStr::new("0"))
}

fn candidate_paths(lib_dir: Option<&Path>) -> Vec<OsString> {
    let mut candidates = Vec::new();
    if let Some(dir) = lib_dir {
        for soname in DEFAULT_SONAMES {
            candidates.push(dir.join(soname).into_os_string());
        }
    }
    for soname in DEFAULT_SONAMES {
        candidates.push(OsString::from(soname));
    }
    candidates
}

fn load_default() -> Result<WpeApi, WpeLoadError> {
    if is_disabled_env(std::env::var_os(DISABLE_WPE_ENV).as_deref()) {
        return Err(WpeLoadError::Disabled);
    }
    let override_dir = std::env::var_os(WPE_LIB_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let candidates = candidate_paths(override_dir.as_deref());
    load_from_candidates(&candidates)
}

#[cfg(test)]
pub(crate) fn load_from_dir(dir: &Path) -> Result<WpeApi, WpeLoadError> {
    let candidates: Vec<OsString> = DEFAULT_SONAMES
        .iter()
        .map(|soname| dir.join(soname).into_os_string())
        .collect();
    load_from_candidates(&candidates)
}

unsafe fn load_symbol<T: Copy>(library: &Library, name: &'static str) -> Result<T, WpeLoadError> {
    let mut bytes = Vec::with_capacity(name.len() + 1);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    // SAFETY: caller ensures `T` matches the exact C ABI signature of `name`
    // and the returned function pointer is not used after `library` drops.
    let symbol = unsafe { library.get::<T>(bytes.as_slice()) }.map_err(|err| {
        WpeLoadError::MissingSymbol {
            symbol: name,
            detail: err.to_string(),
        }
    })?;
    Ok(*symbol)
}

unsafe fn try_load_symbol<T: Copy>(library: &Library, name: &'static str) -> Option<T> {
    let mut bytes = Vec::with_capacity(name.len() + 1);
    bytes.extend_from_slice(name.as_bytes());
    bytes.push(0);
    // SAFETY: caller ensures `T` matches the exact C ABI signature of `name`.
    unsafe { library.get::<T>(bytes.as_slice()) }
        .ok()
        .map(|symbol| *symbol)
}

fn load_from_candidates(candidates: &[OsString]) -> Result<WpeApi, WpeLoadError> {
    let mut last_error = String::from("no candidates attempted");
    let mut loaded = None;
    for candidate in candidates {
        // SAFETY: `Library::new` invokes `dlopen` on a standard shared library
        // path or SONAME. We never unload the returned handle after GObject
        // types are registered.
        match unsafe { Library::new(candidate) } {
            Ok(library) => {
                loaded = Some((candidate.clone(), library));
                break;
            }
            Err(error) => {
                last_error = error.to_string();
            }
        }
    }
    let Some((loaded_path, library)) = loaded else {
        let tried = candidates
            .iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(WpeLoadError::LibraryNotFound {
            candidates: tried,
            detail: last_error,
        });
    };

    // SAFETY: Every symbol signature below is verified against WPE WebKit
    // 2.50.4 / 2.52.3 and GLib 2.x public C headers.
    unsafe {
        let get_major: unsafe extern "C" fn() -> guint =
            load_symbol(&library, "webkit_get_major_version")?;
        let get_minor: unsafe extern "C" fn() -> guint =
            load_symbol(&library, "webkit_get_minor_version")?;
        let get_micro: unsafe extern "C" fn() -> guint =
            load_symbol(&library, "webkit_get_micro_version")?;
        let version = (get_major(), get_minor(), get_micro());

        let (abi, buffer_formats) = if let (Some(get_formats), Some(get_fence)) = (
            try_load_symbol(&library, "wpe_display_get_preferred_buffer_formats"),
            try_load_symbol(&library, "wpe_buffer_get_rendering_fence"),
        ) {
            (
                WpePlatformAbi::V2_52,
                WpeBufferFormatsApi::V2_52 {
                    display_get_preferred_buffer_formats: get_formats,
                    buffer_get_rendering_fence: get_fence,
                },
            )
        } else if let (Some(get_formats), Some(get_fence)) = (
            try_load_symbol(&library, "wpe_display_get_preferred_dma_buf_formats"),
            try_load_symbol(&library, "wpe_buffer_dma_buf_get_rendering_fence"),
        ) {
            (
                WpePlatformAbi::V2_50,
                WpeBufferFormatsApi::V2_50 {
                    display_get_preferred_dma_buf_formats: get_formats,
                    buffer_dma_buf_get_rendering_fence: get_fence,
                },
            )
        } else {
            return Err(WpeLoadError::UnsupportedAbi {
                major: version.0,
                minor: version.1,
                micro: version.2,
                detail: "neither WPEPlatform 2.50 nor 2.52 buffer-format symbols were exported"
                    .to_owned(),
            });
        };

        let api = WpeApi {
            version,
            abi,
            buffer_formats,
            format_ops: FormatOps::load(&library, abi),
            g_free: load_symbol(&library, "g_free")?,
            g_list_free: load_symbol(&library, "g_list_free")?,
            g_error_free: load_symbol(&library, "g_error_free")?,
            g_error_new_literal: load_symbol(&library, "g_error_new_literal")?,
            g_quark_from_static_string: load_symbol(&library, "g_quark_from_static_string")?,
            g_bytes_get_data: load_symbol(&library, "g_bytes_get_data")?,
            #[cfg(test)]
            g_bytes_new: load_symbol(&library, "g_bytes_new")?,
            #[cfg(test)]
            g_bytes_unref: load_symbol(&library, "g_bytes_unref")?,
            g_main_context_new: load_symbol(&library, "g_main_context_new")?,
            g_main_context_unref: load_symbol(&library, "g_main_context_unref")?,
            g_main_context_acquire: load_symbol(&library, "g_main_context_acquire")?,
            g_main_context_release: load_symbol(&library, "g_main_context_release")?,
            g_main_context_push_thread_default: load_symbol(
                &library,
                "g_main_context_push_thread_default",
            )?,
            g_main_context_pop_thread_default: load_symbol(
                &library,
                "g_main_context_pop_thread_default",
            )?,
            g_main_context_iteration: load_symbol(&library, "g_main_context_iteration")?,
            g_main_context_wakeup: load_symbol(&library, "g_main_context_wakeup")?,
            g_object_new: load_symbol(&library, "g_object_new")?,
            g_object_ref: load_symbol(&library, "g_object_ref")?,
            g_object_unref: load_symbol(&library, "g_object_unref")?,
            g_object_get_qdata: load_symbol(&library, "g_object_get_qdata")?,
            g_object_set_qdata_full: load_symbol(&library, "g_object_set_qdata_full")?,
            g_type_check_instance_is_a: load_symbol(&library, "g_type_check_instance_is_a")?,
            g_type_query: load_symbol(&library, "g_type_query")?,
            g_type_register_static_simple: load_symbol(&library, "g_type_register_static_simple")?,
            g_signal_connect_data: load_symbol(&library, "g_signal_connect_data")?,
            g_signal_handler_disconnect: load_symbol(&library, "g_signal_handler_disconnect")?,
            g_signal_handler_is_connected: load_symbol(&library, "g_signal_handler_is_connected")?,
            #[cfg(test)]
            g_signal_handler_find: load_symbol(&library, "g_signal_handler_find")?,
            wpe_display_get_type: load_symbol(&library, "wpe_display_get_type")?,
            wpe_display_headless_new: load_symbol(&library, "wpe_display_headless_new")?,
            wpe_display_headless_new_for_device: load_symbol(
                &library,
                "wpe_display_headless_new_for_device",
            )?,
            wpe_display_connect: load_symbol(&library, "wpe_display_connect")?,
            wpe_display_get_egl_display: load_symbol(&library, "wpe_display_get_egl_display")?,
            wpe_display_get_keymap: load_symbol(&library, "wpe_display_get_keymap")?,
            wpe_display_get_clipboard: load_symbol(&library, "wpe_display_get_clipboard")?,
            wpe_display_get_n_screens: load_symbol(&library, "wpe_display_get_n_screens")?,
            wpe_display_get_screen: load_symbol(&library, "wpe_display_get_screen")?,
            wpe_display_get_drm_device: load_symbol(&library, "wpe_display_get_drm_device")?,
            wpe_display_use_explicit_sync: load_symbol(&library, "wpe_display_use_explicit_sync")?,
            wpe_display_create_gamepad_manager: load_symbol(
                &library,
                "wpe_display_create_gamepad_manager",
            )?,
            wpe_view_get_type: load_symbol(&library, "wpe_view_get_type")?,
            #[cfg(test)]
            wpe_view_new: load_symbol(&library, "wpe_view_new")?,
            #[cfg(test)]
            wpe_view_get_display: load_symbol(&library, "wpe_view_get_display")?,
            wpe_view_get_toplevel: load_symbol(&library, "wpe_view_get_toplevel")?,
            wpe_view_set_toplevel: load_symbol(&library, "wpe_view_set_toplevel")?,
            wpe_view_set_visible: load_symbol(&library, "wpe_view_set_visible")?,
            wpe_view_map: load_symbol(&library, "wpe_view_map")?,
            wpe_view_resized: load_symbol(&library, "wpe_view_resized")?,
            wpe_view_get_has_focus: load_symbol(&library, "wpe_view_get_has_focus")?,
            wpe_view_focus_in: load_symbol(&library, "wpe_view_focus_in")?,
            wpe_view_focus_out: load_symbol(&library, "wpe_view_focus_out")?,
            wpe_view_event: load_symbol(&library, "wpe_view_event")?,
            wpe_view_buffer_rendered: load_symbol(&library, "wpe_view_buffer_rendered")?,
            wpe_view_buffer_released: load_symbol(&library, "wpe_view_buffer_released")?,
            wpe_toplevel_get_type: load_symbol(&library, "wpe_toplevel_get_type")?,
            wpe_toplevel_get_display: load_symbol(&library, "wpe_toplevel_get_display")?,
            wpe_toplevel_get_state: load_symbol(&library, "wpe_toplevel_get_state")?,
            wpe_toplevel_state_changed: load_symbol(&library, "wpe_toplevel_state_changed")?,
            wpe_toplevel_get_scale: load_symbol(&library, "wpe_toplevel_get_scale")?,
            wpe_toplevel_scale_changed: load_symbol(&library, "wpe_toplevel_scale_changed")?,
            wpe_toplevel_resize: load_symbol(&library, "wpe_toplevel_resize")?,
            wpe_toplevel_resized: load_symbol(&library, "wpe_toplevel_resized")?,
            wpe_toplevel_foreach_view: load_symbol(&library, "wpe_toplevel_foreach_view")?,
            wpe_buffer_get_width: load_symbol(&library, "wpe_buffer_get_width")?,
            wpe_buffer_get_height: load_symbol(&library, "wpe_buffer_get_height")?,
            wpe_buffer_import_to_pixels: load_symbol(&library, "wpe_buffer_import_to_pixels")?,
            wpe_buffer_dma_buf_get_type: load_symbol(&library, "wpe_buffer_dma_buf_get_type")?,
            #[cfg(test)]
            wpe_buffer_dma_buf_new: load_symbol(&library, "wpe_buffer_dma_buf_new")?,
            #[cfg(test)]
            wpe_buffer_shm_new: load_symbol(&library, "wpe_buffer_shm_new")?,
            wpe_buffer_dma_buf_get_format: load_symbol(&library, "wpe_buffer_dma_buf_get_format")?,
            wpe_buffer_dma_buf_get_n_planes: load_symbol(
                &library,
                "wpe_buffer_dma_buf_get_n_planes",
            )?,
            wpe_buffer_dma_buf_get_fd: load_symbol(&library, "wpe_buffer_dma_buf_get_fd")?,
            wpe_buffer_dma_buf_get_offset: load_symbol(&library, "wpe_buffer_dma_buf_get_offset")?,
            wpe_buffer_dma_buf_get_stride: load_symbol(&library, "wpe_buffer_dma_buf_get_stride")?,
            wpe_buffer_dma_buf_get_modifier: load_symbol(
                &library,
                "wpe_buffer_dma_buf_get_modifier",
            )?,
            wpe_event_keyboard_new: load_symbol(&library, "wpe_event_keyboard_new")?,
            wpe_event_pointer_move_new: load_symbol(&library, "wpe_event_pointer_move_new")?,
            wpe_event_pointer_button_new: load_symbol(&library, "wpe_event_pointer_button_new")?,
            wpe_event_scroll_new: load_symbol(&library, "wpe_event_scroll_new")?,
            wpe_event_unref: load_symbol(&library, "wpe_event_unref")?,
            webkit_network_session_new: load_symbol(&library, "webkit_network_session_new")?,
            webkit_network_session_new_ephemeral: load_symbol(
                &library,
                "webkit_network_session_new_ephemeral",
            )?,
            webkit_web_view_get_type: load_symbol(&library, "webkit_web_view_get_type")?,
            webkit_web_view_get_settings: load_symbol(&library, "webkit_web_view_get_settings")?,
            webkit_settings_set_enable_javascript: load_symbol(
                &library,
                "webkit_settings_set_enable_javascript",
            )?,
            webkit_settings_set_enable_developer_extras: load_symbol(
                &library,
                "webkit_settings_set_enable_developer_extras",
            )?,
            webkit_web_view_get_wpe_view: load_symbol(&library, "webkit_web_view_get_wpe_view")?,
            webkit_web_view_load_uri: load_symbol(&library, "webkit_web_view_load_uri")?,
            webkit_web_view_load_html: load_symbol(&library, "webkit_web_view_load_html")?,
            webkit_web_view_can_go_back: load_symbol(&library, "webkit_web_view_can_go_back")?,
            webkit_web_view_go_back: load_symbol(&library, "webkit_web_view_go_back")?,
            webkit_web_view_can_go_forward: load_symbol(
                &library,
                "webkit_web_view_can_go_forward",
            )?,
            webkit_web_view_go_forward: load_symbol(&library, "webkit_web_view_go_forward")?,
            webkit_web_view_reload: load_symbol(&library, "webkit_web_view_reload")?,
            webkit_web_view_stop_loading: load_symbol(&library, "webkit_web_view_stop_loading")?,
            webkit_web_view_get_zoom_level: load_symbol(
                &library,
                "webkit_web_view_get_zoom_level",
            )?,
            webkit_web_view_set_zoom_level: load_symbol(
                &library,
                "webkit_web_view_set_zoom_level",
            )?,
            webkit_web_view_get_back_forward_list: load_symbol(
                &library,
                "webkit_web_view_get_back_forward_list",
            )?,
            webkit_web_view_go_to_back_forward_list_item: load_symbol(
                &library,
                "webkit_web_view_go_to_back_forward_list_item",
            )?,
            webkit_back_forward_list_get_current_item: load_symbol(
                &library,
                "webkit_back_forward_list_get_current_item",
            )?,
            webkit_back_forward_list_get_nth_item: load_symbol(
                &library,
                "webkit_back_forward_list_get_nth_item",
            )?,
            webkit_back_forward_list_get_back_list_with_limit: load_symbol(
                &library,
                "webkit_back_forward_list_get_back_list_with_limit",
            )?,
            webkit_back_forward_list_get_forward_list_with_limit: load_symbol(
                &library,
                "webkit_back_forward_list_get_forward_list_with_limit",
            )?,
            webkit_back_forward_list_item_get_title: load_symbol(
                &library,
                "webkit_back_forward_list_item_get_title",
            )?,
            webkit_back_forward_list_item_get_uri: load_symbol(
                &library,
                "webkit_back_forward_list_item_get_uri",
            )?,
            webkit_web_view_get_find_controller: load_symbol(
                &library,
                "webkit_web_view_get_find_controller",
            )?,
            webkit_find_controller_search: load_symbol(&library, "webkit_find_controller_search")?,
            webkit_find_controller_search_next: load_symbol(
                &library,
                "webkit_find_controller_search_next",
            )?,
            webkit_find_controller_search_previous: load_symbol(
                &library,
                "webkit_find_controller_search_previous",
            )?,
            webkit_find_controller_search_finish: load_symbol(
                &library,
                "webkit_find_controller_search_finish",
            )?,
            webkit_web_view_get_network_session: load_symbol(
                &library,
                "webkit_web_view_get_network_session",
            )?,
            webkit_network_session_is_ephemeral: load_symbol(
                &library,
                "webkit_network_session_is_ephemeral",
            )?,
            webkit_network_session_get_cookie_manager: load_symbol(
                &library,
                "webkit_network_session_get_cookie_manager",
            )?,
            webkit_cookie_manager_set_persistent_storage: load_symbol(
                &library,
                "webkit_cookie_manager_set_persistent_storage",
            )?,
            webkit_web_view_get_title: load_symbol(&library, "webkit_web_view_get_title")?,
            webkit_web_view_get_uri: load_symbol(&library, "webkit_web_view_get_uri")?,
            webkit_web_view_get_estimated_load_progress: load_symbol(
                &library,
                "webkit_web_view_get_estimated_load_progress",
            )?,
            webkit_web_view_is_loading: load_symbol(&library, "webkit_web_view_is_loading")?,
            webkit_web_view_evaluate_javascript: load_symbol(
                &library,
                "webkit_web_view_evaluate_javascript",
            )?,
            webkit_web_view_evaluate_javascript_finish: load_symbol(
                &library,
                "webkit_web_view_evaluate_javascript_finish",
            )?,
            webkit_navigation_policy_decision_get_navigation_action: load_symbol(
                &library,
                "webkit_navigation_policy_decision_get_navigation_action",
            )?,
            webkit_navigation_action_get_request: load_symbol(
                &library,
                "webkit_navigation_action_get_request",
            )?,
            webkit_uri_request_get_uri: load_symbol(&library, "webkit_uri_request_get_uri")?,
            webkit_policy_decision_ignore: load_symbol(&library, "webkit_policy_decision_ignore")?,
            jsc_value_is_undefined: load_symbol(&library, "jsc_value_is_undefined")?,
            jsc_value_is_null: load_symbol(&library, "jsc_value_is_null")?,
            jsc_value_to_json: load_symbol(&library, "jsc_value_to_json")?,
            _library: library,
        };

        // Verify live GObject class sizes match the selected Rust vtable struct
        // before returning so any future ABI shift fails cleanly instead of
        // corrupting memory.
        verify_class_sizes(&api)?;

        tracing::info!(
            library = %loaded_path.to_string_lossy(),
            version = %format!("{}.{}.{}", version.0, version.1, version.2),
            abi = ?abi,
            "loaded WPE WebKit runtime library"
        );
        Ok(api)
    }
}

unsafe fn query_class_size(api: &WpeApi, gtype: GType) -> usize {
    let mut query = GTypeQuery {
        r#type: 0,
        type_name: std::ptr::null(),
        class_size: 0,
        instance_size: 0,
    };
    (api.g_type_query)(gtype, &mut query);
    query.class_size as usize
}

unsafe fn verify_class_sizes(api: &WpeApi) -> Result<(), WpeLoadError> {
    let (expected_display, expected_view) = match api.abi {
        WpePlatformAbi::V2_50 => (
            std::mem::size_of::<WPEDisplayClassV2_50>(),
            std::mem::size_of::<WPEViewClassV2_50>(),
        ),
        WpePlatformAbi::V2_52 => (
            std::mem::size_of::<WPEDisplayClassV2_52>(),
            std::mem::size_of::<WPEViewClassV2_52>(),
        ),
    };
    let expected_toplevel = std::mem::size_of::<WPEToplevelClass>();

    let actual_display = query_class_size(api, (api.wpe_display_get_type)());
    let actual_view = query_class_size(api, (api.wpe_view_get_type)());
    let actual_toplevel = query_class_size(api, (api.wpe_toplevel_get_type)());

    // Checking `actual >= expected` (and exact match for known ABIs) catches
    // missing or shifted struct fields before we write vfunc pointers.
    if actual_display != expected_display
        || actual_view != expected_view
        || actual_toplevel != expected_toplevel
    {
        return Err(WpeLoadError::UnsupportedAbi {
            major: api.version.0,
            minor: api.version.1,
            micro: api.version.2,
            detail: format!(
                "GObject class size mismatch for {:?}: display={actual_display} (expected {expected_display}), \
                 view={actual_view} (expected {expected_view}), \
                 toplevel={actual_toplevel} (expected {expected_toplevel})",
                api.abi
            ),
        });
    }
    Ok(())
}
