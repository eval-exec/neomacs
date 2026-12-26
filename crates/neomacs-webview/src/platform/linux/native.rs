//! Pure-FFI Rust-owned WPEPlatform GObject subclasses.
//!
//! WPE exposes frame acceptance through the `WPEViewClass::render_buffer`
//! virtual method. Registering the three tiny subclasses (`NeomacsWpeView`,
//! `NeomacsWpeToplevel`, `NeomacsWpeDisplay`) directly via runtime-loaded
//! `g_type_query` + `g_type_register_static_simple` and attaching Rust state
//! via `g_object_set_qdata_full` keeps every lifetime rule in Rust with zero
//! compile-time or link-time GLib/WPE dependencies, while supporting both WPE
//! 2.50.x and WPE 2.52.x vtable layouts from one binary.

use std::cell::RefCell;
use std::ptr::NonNull;
use std::sync::OnceLock;

use super::glib_error::{WpeVfuncError, run_gerror_gboolean_vfunc, run_gerror_pointer_vfunc};
use super::sys::{
    self, FormatOps, GArray, GError, GObject, GQuark, GType, GTypeInstance, GTypeQuery, WPEBuffer,
    WPEBufferDMABufFormats, WPEBufferFormats, WPEClipboard, WPEDRMDevice, WPEDisplay,
    WPEDisplayClassV2_50, WPEDisplayClassV2_52, WPEGamepadManager, WPEKeymap, WPERectangle,
    WPEScreen, WPEToplevel, WPEToplevelClass, WPEView, WPEViewClassV2_50, WPEViewClassV2_52,
    WpeBufferFormatsApi, WpePlatformAbi, gboolean, gpointer, guint,
};

/// Contain panics at every Rust vfunc exported through WPE's C ABI.
fn guard_native_vfunc<T>(name: &str, neutral: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(_) => {
            tracing::error!(
                name,
                "Rust WPE vfunc panicked; returning its neutral result"
            );
            neutral
        }
    }
}

pub(super) type RenderBufferCallback = unsafe fn(
    *mut WPEView,
    *mut WPEBuffer,
    *const WPERectangle,
    guint,
    *mut *mut GError,
    gpointer,
) -> gboolean;

struct RenderBufferSink {
    callback: RenderBufferCallback,
    user_data: gpointer,
}

type ViewState = RefCell<Option<RenderBufferSink>>;

/// Refcounted handle to the delegate `WPEDisplay` owned by `NeomacsWpeDisplay`.
struct DelegateDisplay(NonNull<WPEDisplay>);

impl DelegateDisplay {
    unsafe fn retain(raw: *mut WPEDisplay) -> Option<Self> {
        let ptr = NonNull::new(raw)?;
        (sys::loaded_api().g_object_ref)(ptr.as_ptr().cast());
        Some(Self(ptr))
    }

    fn as_ptr(&self) -> *mut WPEDisplay {
        self.0.as_ptr()
    }
}

impl Drop for DelegateDisplay {
    fn drop(&mut self) {
        // SAFETY: `DelegateDisplay` owns one GObject ref acquired in `retain`.
        unsafe {
            (sys::loaded_api().g_object_unref)(self.0.as_ptr().cast());
        }
    }
}

type DisplayState = RefCell<Option<DelegateDisplay>>;

unsafe extern "C" fn drop_boxed<T>(raw: gpointer) {
    if !raw.is_null() {
        // SAFETY: `raw` was produced by `Box::into_raw` in `attach_qdata`.
        let _ = Box::from_raw(raw.cast::<T>());
    }
}

unsafe fn attach_qdata<T>(object: *mut GObject, quark: GQuark, state: T) {
    let boxed = Box::into_raw(Box::new(state)).cast::<libc::c_void>();
    (sys::loaded_api().g_object_set_qdata_full)(object, quark, boxed, Some(drop_boxed::<T>));
}

unsafe fn borrow_qdata<'a, T>(object: *mut GObject, quark: GQuark) -> Option<&'a T> {
    if object.is_null() {
        return None;
    }
    let ptr = (sys::loaded_api().g_object_get_qdata)(object, quark);
    if ptr.is_null() {
        None
    } else {
        Some(&*(ptr.cast::<T>()))
    }
}

fn view_state_quark() -> GQuark {
    static QUARK: OnceLock<GQuark> = OnceLock::new();
    *QUARK.get_or_init(|| unsafe {
        (sys::loaded_api().g_quark_from_static_string)(c"neomacs-wpe-view-state".as_ptr())
    })
}

fn display_state_quark() -> GQuark {
    static QUARK: OnceLock<GQuark> = OnceLock::new();
    *QUARK.get_or_init(|| unsafe {
        (sys::loaded_api().g_quark_from_static_string)(c"neomacs-wpe-display-state".as_ptr())
    })
}

unsafe fn register_subclass(
    parent_type: GType,
    name: &'static std::ffi::CStr,
    class_init: unsafe extern "C" fn(gpointer, gpointer),
    instance_init: Option<unsafe extern "C" fn(*mut GTypeInstance, gpointer)>,
) -> GType {
    let api = sys::loaded_api();
    let mut query = GTypeQuery {
        r#type: 0,
        type_name: std::ptr::null(),
        class_size: 0,
        instance_size: 0,
    };
    (api.g_type_query)(parent_type, &mut query);
    assert!(
        query.class_size > 0 && query.instance_size > 0,
        "g_type_query failed for parent type {parent_type}"
    );
    (api.g_type_register_static_simple)(
        parent_type,
        name.as_ptr(),
        query.class_size,
        Some(class_init),
        query.instance_size,
        instance_init,
        0,
    )
}

unsafe extern "C" fn view_class_init(class: gpointer, _class_data: gpointer) {
    match sys::loaded_api().abi {
        WpePlatformAbi::V2_50 => {
            let class = &mut *(class.cast::<WPEViewClassV2_50>());
            class.render_buffer = Some(render_buffer);
        }
        WpePlatformAbi::V2_52 => {
            let class = &mut *(class.cast::<WPEViewClassV2_52>());
            class.render_buffer = Some(render_buffer);
        }
    }
}

unsafe extern "C" fn view_instance_init(instance: *mut GTypeInstance, _class: gpointer) {
    attach_qdata::<ViewState>(instance.cast(), view_state_quark(), RefCell::new(None));
}

fn neomacs_wpe_view_type() -> GType {
    static TYPE: OnceLock<GType> = OnceLock::new();
    *TYPE.get_or_init(|| unsafe {
        let parent = (sys::loaded_api().wpe_view_get_type)();
        register_subclass(
            parent,
            c"NeomacsWpeView",
            view_class_init,
            Some(view_instance_init),
        )
    })
}

unsafe extern "C" fn render_buffer(
    view: *mut WPEView,
    buffer: *mut WPEBuffer,
    damage_rects: *const WPERectangle,
    damage_rect_count: guint,
    error: *mut *mut GError,
) -> gboolean {
    run_gerror_gboolean_vfunc("render-buffer", error, |error_out| unsafe {
        let Some(state) = borrow_qdata::<ViewState>(view.cast(), view_state_quark()) else {
            return Err(WpeVfuncError::MissingViewState);
        };
        let Ok(sink) = state.try_borrow() else {
            return Err(WpeVfuncError::ReentrantViewStateBorrow);
        };
        let Some(sink) = sink.as_ref() else {
            return Err(WpeVfuncError::DetachedRenderCallback);
        };
        let ok = (sink.callback)(
            view,
            buffer,
            damage_rects,
            damage_rect_count,
            error_out.raw(),
            sink.user_data,
        );
        if ok != 0 {
            Ok(())
        } else {
            // If `sink.callback` already populated `*error`, `set_if_unset`
            // preserves it; otherwise it writes this fallback so WebKit never
            // observes `FALSE` with a null `GError` (issue #1408).
            Err(WpeVfuncError::CallbackReturnedFailureWithoutError {
                name: "render-buffer",
            })
        }
    })
}

unsafe extern "C" fn toplevel_class_init(class: gpointer, _class_data: gpointer) {
    let class = &mut *(class.cast::<WPEToplevelClass>());
    class.resize = Some(resize_toplevel);
    class.set_fullscreen = Some(set_toplevel_fullscreen);
    class.get_preferred_formats = Some(preferred_formats);
}

fn formats_quark() -> GQuark {
    static QUARK: OnceLock<GQuark> = OnceLock::new();
    *QUARK.get_or_init(|| unsafe {
        (sys::loaded_api().g_quark_from_static_string)(c"neomacs-wpe-preferred-formats".as_ptr())
    })
}

unsafe extern "C" fn preferred_formats(top: *mut WPEToplevel) -> gpointer {
    guard_native_vfunc("preferred-formats", std::ptr::null_mut(), || unsafe {
        // Transfer none. A null result delegates to the display's preferences.
        (sys::loaded_api().g_object_get_qdata)(top.cast(), formats_quark())
    })
}

/// RAII owner for an in-progress `WPEBufferDMABufFormatsBuilder` /
/// `WPEBufferFormatsBuilder`.
///
/// Dropping the guard without calling [`FormatBuilderGuard::finish`] releases
/// the builder via `builder_unref` (preventing leaks on empty results, early
/// returns, or panics). Calling [`FormatBuilderGuard::finish`] transfers
/// ownership to `builder_end`, which WPEPlatform documents as unreffing the
/// builder (`transfer full`).
struct FormatBuilderGuard<'a> {
    raw: NonNull<std::ffi::c_void>,
    ops: &'a FormatOps,
}

impl<'a> FormatBuilderGuard<'a> {
    /// # Safety
    /// `device` must be either null or a valid `WPEDRMDevice` pointer for this
    /// call, and `ops` must match the loaded WPE ABI.
    unsafe fn new(ops: &'a FormatOps, device: *mut WPEDRMDevice) -> Option<Self> {
        // SAFETY: caller upholds `device` and `ops` invariants.
        let raw = unsafe { (ops.builder_new)(device) };
        NonNull::new(raw).map(|raw| Self { raw, ops })
    }

    /// # Safety
    /// `device` must be either null or a valid `WPEDRMDevice` pointer for this
    /// call.
    unsafe fn append_group(&mut self, device: *mut WPEDRMDevice, usage: guint) {
        // SAFETY: `self.raw` is a live builder owned by this guard.
        unsafe { (self.ops.builder_append_group)(self.raw.as_ptr(), device, usage) };
    }

    fn append_format(&mut self, fourcc: u32, modifier: u64) {
        // SAFETY: `self.raw` is a live builder owned by this guard.
        unsafe { (self.ops.builder_append_format)(self.raw.as_ptr(), fourcc, modifier) };
    }

    /// Finalizes the builder and transfers one reference of the constructed
    /// `WPEBuffer[DMABuf]Formats` to the caller.
    fn finish(self) -> gpointer {
        let guard = std::mem::ManuallyDrop::new(self);
        // SAFETY: `guard.raw` is a live builder whose reference transfers to
        // `builder_end`; `ManuallyDrop` suppresses `Drop::drop` so
        // `builder_unref` is not called a second time.
        unsafe { (guard.ops.builder_end)(guard.raw.as_ptr()) }
    }
}

impl Drop for FormatBuilderGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a live builder not consumed by `finish`.
        unsafe { (self.ops.builder_unref)(self.raw.as_ptr()) };
    }
}

/// Borrows the elements of a GLib `GArray` of `guint64` modifiers, returning
/// an empty slice if the array is null, empty, or carries a null or misaligned
/// data pointer.
///
/// # Safety
/// If `array` is non-null, it must point to a valid `GArray` whose `data`
/// buffer (when non-null and aligned for `u64`) holds at least `len`
/// initialized `u64` elements valid and immutable for `'a`.
unsafe fn g_array_u64_slice<'a>(array: *const GArray) -> &'a [u64] {
    // SAFETY: caller guarantees `array` is null or points to a valid `GArray`.
    let Some(array) = (unsafe { array.as_ref() }) else {
        return &[];
    };
    let len = array.len as usize;
    if len == 0 || array.data.is_null() {
        return &[];
    }
    let data = array.data.cast::<u64>();
    if !data.is_aligned() {
        tracing::warn!(
            ptr = ?array.data,
            len,
            "ignoring unaligned WPE modifier GArray"
        );
        return &[];
    }
    // SAFETY: `data` is non-null, aligned for `u64`, and caller guarantees
    // `len` initialized `u64` elements live and immutable for `'a`.
    unsafe { std::slice::from_raw_parts(data, len) }
}

/// One toplevel per view: update its preferences before mapping and whenever
/// the renderer changes, including a switch back to pixel capture.
///
/// # Safety
/// `top` must point to a live `NeomacsWpeToplevel` owned by the WPE reactor
/// thread.
pub(super) unsafe fn set_formats(
    top: NonNull<WPEToplevel>,
    transport: &super::view::WpeFrameTransport,
) {
    let api = sys::loaded_api();
    let Some(ops) = &api.format_ops else {
        return;
    };
    let top_ptr = top.as_ptr();
    let formats = match transport {
        super::view::WpeFrameTransport::DmaBuf(import) => {
            // SAFETY: `top_ptr` is a live `WPEToplevel` on the reactor thread;
            // `wpe_toplevel_get_display` is nullable per WPEPlatform GIR.
            let display = unsafe { (api.wpe_toplevel_get_display)(top_ptr) };
            match NonNull::new(display) {
                Some(display) => {
                    // SAFETY: `display` is non-null and borrowed from `top_ptr`
                    // for this reactor-thread call.
                    let src = unsafe {
                        match api.buffer_formats {
                            WpeBufferFormatsApi::V2_50 {
                                display_get_preferred_dma_buf_formats,
                                ..
                            } => display_get_preferred_dma_buf_formats(display.as_ptr()).cast(),
                            WpeBufferFormatsApi::V2_52 {
                                display_get_preferred_buffer_formats,
                                ..
                            } => display_get_preferred_buffer_formats(display.as_ptr()).cast(),
                        }
                    };
                    // SAFETY: `src` is either null or a display-owned formats
                    // object matching `ops`'s ABI, borrowed for this call.
                    unsafe { filter_formats(ops, src, import) }
                }
                None => std::ptr::null_mut(),
            }
        }
        super::view::WpeFrameTransport::SoftwarePixels => std::ptr::null_mut(),
    };
    // SAFETY: `top_ptr` is a live `NeomacsWpeToplevel` on the reactor thread.
    if formats.is_null() && unsafe { preferred_formats(top_ptr) }.is_null() {
        return;
    }
    // builder_end transfers one reference. Replacing qdata releases the old
    // formats, and finalizing the toplevel releases the last set.
    // SAFETY: `top_ptr` is a live `GObject`; `formats` is either null or an
    // owned `WPEBuffer[DMABuf]Formats` released via `g_object_unref`.
    unsafe {
        (api.g_object_set_qdata_full)(
            top_ptr.cast(),
            formats_quark(),
            formats,
            Some(api.g_object_unref),
        );
        (ops.changed)(top_ptr);
    }
}

/// Filters a display's preferred DMA-BUF formats down to layouts the renderer
/// can import, preserving exporter group and modifier order.
///
/// Returns an owned (`transfer full`) `WPEBuffer[DMABuf]Formats` pointer, or
/// null when `src` is null, builder creation fails, or no layout matches.
///
/// # Safety
/// `src` must be either null or a live `WPEBuffer[DMABuf]Formats` matching
/// `ops`'s WPE ABI for the duration of this call.
unsafe fn filter_formats(
    ops: &FormatOps,
    src: gpointer,
    import: &neomacs_display_protocol::DmaBufImportFormats,
) -> gpointer {
    use neomacs_display_protocol::DmaBufFormat;
    if src.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `src` is non-null and valid for `ops`'s ABI.
    let device = unsafe { (ops.get_device)(src) };
    // SAFETY: `device` is either null or borrowed from `src` for this call.
    let Some(mut builder) = (unsafe { FormatBuilderGuard::new(ops, device) }) else {
        return std::ptr::null_mut();
    };
    let mut any = false;
    // SAFETY: `src` is a live formats object for the entire loop.
    let n_groups = unsafe { (ops.get_n_groups)(src) };
    for group in 0..n_groups {
        let mut started = false;
        // SAFETY: `group < n_groups`.
        let n_formats = unsafe { (ops.get_group_n_formats)(src, group) };
        for index in 0..n_formats {
            // SAFETY: `group < n_groups` and `index < n_formats`.
            let fourcc = unsafe { (ops.get_format_fourcc)(src, group, index) };
            // SAFETY: WPE owns the returned `GArray` of `guint64` until the
            // source formats object changes; this call stays on the reactor
            // thread.
            let modifiers =
                unsafe { g_array_u64_slice((ops.get_format_modifiers)(src, group, index)) };
            for &modifier in modifiers {
                if !import.contains(DmaBufFormat { fourcc, modifier }) {
                    continue;
                }
                if !started {
                    // SAFETY: `group < n_groups`; `get_group_device` returns a
                    // nullable `WPEDRMDevice` borrowed from `src`.
                    unsafe {
                        builder.append_group(
                            (ops.get_group_device)(src, group),
                            (ops.get_group_usage)(src, group),
                        );
                    }
                    started = true;
                    any = true;
                }
                builder.append_format(fourcc, modifier);
            }
        }
    }
    if !any {
        // Dropping `builder` calls `builder_unref` automatically.
        return std::ptr::null_mut();
    }
    builder.finish()
}

fn neomacs_wpe_toplevel_type() -> GType {
    static TYPE: OnceLock<GType> = OnceLock::new();
    *TYPE.get_or_init(|| unsafe {
        let parent = (sys::loaded_api().wpe_toplevel_get_type)();
        register_subclass(parent, c"NeomacsWpeToplevel", toplevel_class_init, None)
    })
}

unsafe extern "C" fn resize_view(
    _toplevel: *mut WPEToplevel,
    view: *mut WPEView,
    dimensions: gpointer,
) -> gboolean {
    guard_native_vfunc("resize-view", 0, || unsafe {
        if view.is_null() || dimensions.is_null() {
            return 0;
        }
        let dimensions = &*(dimensions.cast::<(i32, i32)>());
        (sys::loaded_api().wpe_view_resized)(view, dimensions.0, dimensions.1);
        0
    })
}

unsafe extern "C" fn resize_toplevel(
    toplevel: *mut WPEToplevel,
    width: i32,
    height: i32,
) -> gboolean {
    guard_native_vfunc("resize-toplevel", 0, || unsafe {
        if toplevel.is_null() {
            return 0;
        }
        let api = sys::loaded_api();
        (api.wpe_toplevel_resized)(toplevel, width, height);
        let dimensions = (width, height);
        (api.wpe_toplevel_foreach_view)(
            toplevel,
            Some(resize_view),
            (&raw const dimensions).cast_mut().cast(),
        );
        1
    })
}

unsafe extern "C" fn set_toplevel_fullscreen(
    toplevel: *mut WPEToplevel,
    fullscreen: gboolean,
) -> gboolean {
    guard_native_vfunc("set-toplevel-fullscreen", 0, || unsafe {
        if toplevel.is_null() {
            return 0;
        }
        let api = sys::loaded_api();
        let mut state = (api.wpe_toplevel_get_state)(toplevel);
        if fullscreen != 0 {
            state |= sys::WPE_TOPLEVEL_STATE_FULLSCREEN;
        } else {
            state &= !sys::WPE_TOPLEVEL_STATE_FULLSCREEN;
        }
        (api.wpe_toplevel_state_changed)(toplevel, state);
        1
    })
}

unsafe extern "C" fn display_class_init(class: gpointer, _class_data: gpointer) {
    match sys::loaded_api().abi {
        WpePlatformAbi::V2_50 => {
            let class = &mut *(class.cast::<WPEDisplayClassV2_50>());
            class.connect = Some(connect_display);
            class.create_view = Some(create_view);
            class.get_egl_display = Some(egl_display);
            class.get_keymap = Some(keymap);
            class.get_clipboard = Some(clipboard);
            class.get_preferred_dma_buf_formats = Some(preferred_dma_buf_formats);
            class.get_n_screens = Some(screen_count);
            class.get_screen = Some(screen);
            class.get_drm_device = Some(drm_device);
            class.use_explicit_sync = Some(uses_explicit_sync);
            class.create_gamepad_manager = Some(create_gamepad_manager);
        }
        WpePlatformAbi::V2_52 => {
            let class = &mut *(class.cast::<WPEDisplayClassV2_52>());
            class.connect = Some(connect_display);
            class.create_view = Some(create_view);
            class.get_egl_display = Some(egl_display);
            class.get_keymap = Some(keymap);
            class.get_clipboard = Some(clipboard);
            class.get_preferred_buffer_formats = Some(preferred_buffer_formats);
            class.get_n_screens = Some(screen_count);
            class.get_screen = Some(screen);
            class.get_drm_device = Some(drm_device);
            class.use_explicit_sync = Some(uses_explicit_sync);
            class.create_gamepad_manager = Some(create_gamepad_manager);
        }
    }
}

unsafe extern "C" fn display_instance_init(instance: *mut GTypeInstance, _class: gpointer) {
    attach_qdata::<DisplayState>(instance.cast(), display_state_quark(), RefCell::new(None));
}

fn neomacs_wpe_display_type() -> GType {
    static TYPE: OnceLock<GType> = OnceLock::new();
    *TYPE.get_or_init(|| unsafe {
        let parent = (sys::loaded_api().wpe_display_get_type)();
        register_subclass(
            parent,
            c"NeomacsWpeDisplay",
            display_class_init,
            Some(display_instance_init),
        )
    })
}

unsafe fn delegate(display: *mut WPEDisplay) -> Option<*mut WPEDisplay> {
    let state = borrow_qdata::<DisplayState>(display.cast(), display_state_quark())?;
    state
        .try_borrow()
        .ok()?
        .as_ref()
        .map(DelegateDisplay::as_ptr)
}

unsafe extern "C" fn connect_display(
    display: *mut WPEDisplay,
    error: *mut *mut GError,
) -> gboolean {
    run_gerror_gboolean_vfunc("connect-display", error, |error_out| unsafe {
        let Some(delegate) = delegate(display) else {
            return Err(WpeVfuncError::MissingDelegateDisplay);
        };
        if (sys::loaded_api().wpe_display_connect)(delegate, error_out.raw()) != 0 {
            Ok(())
        } else {
            Err(WpeVfuncError::CallbackReturnedFailureWithoutError {
                name: "connect-display",
            })
        }
    })
}

unsafe extern "C" fn create_view(display: *mut WPEDisplay) -> *mut WPEView {
    guard_native_vfunc("create-view", std::ptr::null_mut(), || unsafe {
        if display.is_null() {
            return std::ptr::null_mut();
        }
        let api = sys::loaded_api();
        let view = (api.g_object_new)(
            neomacs_wpe_view_type(),
            c"display".as_ptr(),
            display.cast::<libc::c_void>(),
            std::ptr::null::<libc::c_char>(),
        )
        .cast::<WPEView>();
        if view.is_null() {
            return std::ptr::null_mut();
        }
        let toplevel = (api.g_object_new)(
            neomacs_wpe_toplevel_type(),
            c"display".as_ptr(),
            display.cast::<libc::c_void>(),
            c"max-views".as_ptr(),
            1u32,
            std::ptr::null::<libc::c_char>(),
        )
        .cast::<WPEToplevel>();
        if toplevel.is_null() {
            (api.g_object_unref)(view.cast());
            return std::ptr::null_mut();
        }
        (api.wpe_toplevel_state_changed)(toplevel, sys::WPE_TOPLEVEL_STATE_ACTIVE);
        (api.wpe_view_set_toplevel)(view, toplevel);
        (api.g_object_unref)(toplevel.cast());
        view
    })
}

unsafe extern "C" fn egl_display(display: *mut WPEDisplay, error: *mut *mut GError) -> gpointer {
    run_gerror_pointer_vfunc("get-egl-display", error, |error_out| unsafe {
        let Some(delegate) = delegate(display) else {
            return Err(WpeVfuncError::MissingDelegateDisplay);
        };
        let egl = (sys::loaded_api().wpe_display_get_egl_display)(delegate, error_out.raw());
        if !egl.is_null() {
            Ok(egl)
        } else {
            Err(WpeVfuncError::CallbackReturnedFailureWithoutError {
                name: "get-egl-display",
            })
        }
    })
}

unsafe extern "C" fn keymap(display: *mut WPEDisplay) -> *mut WPEKeymap {
    guard_native_vfunc("get-keymap", std::ptr::null_mut(), || unsafe {
        delegate(display).map_or(std::ptr::null_mut(), |d| {
            (sys::loaded_api().wpe_display_get_keymap)(d)
        })
    })
}

unsafe extern "C" fn clipboard(display: *mut WPEDisplay) -> *mut WPEClipboard {
    guard_native_vfunc("get-clipboard", std::ptr::null_mut(), || unsafe {
        delegate(display).map_or(std::ptr::null_mut(), |d| {
            (sys::loaded_api().wpe_display_get_clipboard)(d)
        })
    })
}

unsafe extern "C" fn preferred_dma_buf_formats(
    display: *mut WPEDisplay,
) -> *mut WPEBufferDMABufFormats {
    guard_native_vfunc(
        "get-preferred-dma-buf-formats",
        std::ptr::null_mut(),
        || unsafe {
            let api = sys::loaded_api();
            let WpeBufferFormatsApi::V2_50 {
                display_get_preferred_dma_buf_formats,
                ..
            } = api.buffer_formats
            else {
                return std::ptr::null_mut();
            };
            let Some(delegate) = delegate(display) else {
                return std::ptr::null_mut();
            };
            // `WPEDisplay::get_preferred_dma_buf_formats` stores this vfunc's
            // return with `adoptGRef` (transfer full), while the delegate getter
            // returns transfer none. Retain a new ref so display finalize does
            // not double-unref the delegate's object.
            let formats = display_get_preferred_dma_buf_formats(delegate);
            if !formats.is_null() {
                (api.g_object_ref)(formats.cast());
            }
            formats
        },
    )
}

unsafe extern "C" fn preferred_buffer_formats(display: *mut WPEDisplay) -> *mut WPEBufferFormats {
    guard_native_vfunc(
        "get-preferred-buffer-formats",
        std::ptr::null_mut(),
        || unsafe {
            let api = sys::loaded_api();
            let WpeBufferFormatsApi::V2_52 {
                display_get_preferred_buffer_formats,
                ..
            } = api.buffer_formats
            else {
                return std::ptr::null_mut();
            };
            let Some(delegate) = delegate(display) else {
                return std::ptr::null_mut();
            };
            // `WPEDisplay::get_preferred_buffer_formats` stores this vfunc's
            // return with `adoptGRef` (transfer full). The delegate getter is
            // transfer none, so return one new ref and leave the delegate's
            // ref in place. Returning the borrowed pointer makes display
            // finalize unref an object the delegate already released.
            let formats = display_get_preferred_buffer_formats(delegate);
            if !formats.is_null() {
                (api.g_object_ref)(formats.cast());
            }
            formats
        },
    )
}

unsafe extern "C" fn screen_count(display: *mut WPEDisplay) -> guint {
    guard_native_vfunc("get-screen-count", 0, || unsafe {
        delegate(display).map_or(0, |d| (sys::loaded_api().wpe_display_get_n_screens)(d))
    })
}

unsafe extern "C" fn screen(display: *mut WPEDisplay, index: guint) -> *mut WPEScreen {
    guard_native_vfunc("get-screen", std::ptr::null_mut(), || unsafe {
        delegate(display).map_or(std::ptr::null_mut(), |d| {
            (sys::loaded_api().wpe_display_get_screen)(d, index)
        })
    })
}

unsafe extern "C" fn drm_device(display: *mut WPEDisplay) -> *mut WPEDRMDevice {
    guard_native_vfunc("get-drm-device", std::ptr::null_mut(), || unsafe {
        delegate(display).map_or(std::ptr::null_mut(), |d| {
            (sys::loaded_api().wpe_display_get_drm_device)(d)
        })
    })
}

unsafe extern "C" fn uses_explicit_sync(display: *mut WPEDisplay) -> gboolean {
    guard_native_vfunc("uses-explicit-sync", 0, || unsafe {
        delegate(display).map_or(0, |d| (sys::loaded_api().wpe_display_use_explicit_sync)(d))
    })
}

unsafe extern "C" fn create_gamepad_manager(display: *mut WPEDisplay) -> *mut WPEGamepadManager {
    guard_native_vfunc("create-gamepad-manager", std::ptr::null_mut(), || unsafe {
        delegate(display).map_or(std::ptr::null_mut(), |d| {
            (sys::loaded_api().wpe_display_create_gamepad_manager)(d)
        })
    })
}

pub(super) unsafe fn new_display(delegate: *mut WPEDisplay) -> *mut WPEDisplay {
    let Some(retained) = DelegateDisplay::retain(delegate) else {
        return std::ptr::null_mut();
    };
    let api = sys::loaded_api();
    let display = (api.g_object_new)(neomacs_wpe_display_type(), std::ptr::null::<libc::c_char>())
        .cast::<WPEDisplay>();
    if display.is_null() {
        return std::ptr::null_mut();
    }
    if let Some(state) = borrow_qdata::<DisplayState>(display.cast(), display_state_quark()) {
        state.replace(Some(retained));
    } else {
        (api.g_object_unref)(display.cast());
        return std::ptr::null_mut();
    }
    display
}

pub(super) unsafe fn is_custom_view(view: *mut WPEView) -> bool {
    !view.is_null()
        && (sys::loaded_api().g_type_check_instance_is_a)(
            view.cast::<GTypeInstance>(),
            neomacs_wpe_view_type(),
        ) != 0
}

/// Install the Rust render-buffer callback on a `NeomacsWpeView` instance.
///
/// # Safety
/// - `view` must be either null or a valid `WPEView` GObject owned on the
///   current reactor thread.
/// - `user_data` must remain valid for every invocation of `callback` until
///   [`clear_render_buffer_callback`] returns `true` or `view` is finalized.
pub(super) unsafe fn set_render_buffer_callback(
    view: *mut WPEView,
    callback: RenderBufferCallback,
    user_data: gpointer,
) -> bool {
    if !is_custom_view(view) {
        return false;
    }
    let Some(state) = borrow_qdata::<ViewState>(view.cast(), view_state_quark()) else {
        return false;
    };
    let Ok(mut sink) = state.try_borrow_mut() else {
        return false;
    };
    *sink = Some(RenderBufferSink {
        callback,
        user_data,
    });
    true
}

/// Clear the render-buffer callback on a `NeomacsWpeView` instance.
///
/// Returns `true` if the sink is cleared (or `view` is not a custom view), and
/// `false` if the sink `RefCell` is currently borrowed and could not be
/// cleared. Callers must fail closed (e.g. leak callback userdata) when this
/// returns `false`.
///
/// # Safety
/// `view` must be either null or a valid `WPEView` GObject owned on the current
/// reactor thread.
pub(super) unsafe fn clear_render_buffer_callback(view: *mut WPEView) -> bool {
    if !is_custom_view(view) {
        return true;
    }
    let Some(state) = borrow_qdata::<ViewState>(view.cast(), view_state_quark()) else {
        return true;
    };
    let Ok(mut sink) = state.try_borrow_mut() else {
        return false;
    };
    *sink = None;
    true
}

#[cfg(test)]
pub(super) unsafe fn with_borrowed_render_buffer_sink<R>(
    view: *mut WPEView,
    body: impl FnOnce() -> R,
) -> R {
    assert!(is_custom_view(view), "expected NeomacsWpeView");
    let state = borrow_qdata::<ViewState>(view.cast(), view_state_quark())
        .expect("NeomacsWpeView must carry ViewState qdata");
    // Hold a mutable borrow so both `try_borrow()` (inside `render_buffer`,
    // exercising `ReentrantViewStateBorrow`) and `try_borrow_mut()` (inside
    // `clear_render_buffer_callback`) conflict.
    let _guard = state.borrow_mut();
    body()
}

#[cfg(test)]
pub(super) unsafe fn has_render_buffer_callback(view: *mut WPEView) -> bool {
    if !is_custom_view(view) {
        return false;
    }
    borrow_qdata::<ViewState>(view.cast(), view_state_quark())
        .and_then(|state| state.try_borrow().ok())
        .is_some_and(|sink| sink.is_some())
}

#[cfg(test)]
pub(super) unsafe fn invoke_render_buffer_for_test(
    view: *mut WPEView,
    buffer: *mut WPEBuffer,
    damage_rects: *const WPERectangle,
    damage_rect_count: guint,
    error: *mut *mut GError,
) -> gboolean {
    render_buffer(view, buffer, damage_rects, damage_rect_count, error)
}

#[cfg(test)]
pub(super) unsafe fn invoke_connect_display_for_test(
    display: *mut WPEDisplay,
    error: *mut *mut GError,
) -> gboolean {
    connect_display(display, error)
}

#[cfg(test)]
pub(super) unsafe fn invoke_egl_display_for_test(
    display: *mut WPEDisplay,
    error: *mut *mut GError,
) -> gpointer {
    egl_display(display, error)
}

#[cfg(test)]
#[path = "native/tests/native_test.rs"]
mod tests;
