//! WPE WebKit view wrapper using WPEPlatform.
//!
//! Uses the modern WPE Platform API for GPU-accelerated buffer export
//! instead of the legacy wpebackend-fdo.

use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::num::NonZeroI32;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr;
use std::ptr::NonNull;
use std::rc::Rc;

use super::error::{DisplayError, DisplayResult};

use super::display::{
    DmaBufPixelImportCapability, WpeBufferKind, WpePlatformDisplay, buffer_dmabuf_info,
    classify_buffer,
};
use super::glib_error::{GlibErrorSlot, WpeVfuncError, run_gerror_gboolean_vfunc};
use super::native;
use super::sys::{self, WpeBufferFormatsApi};
use crate::{
    ButtonState, FindAction, FocusIntent, PointerButton, ScriptError, ScriptRequest,
    ScriptRequestId, ScriptWorld, SyntheticKeyPress, WebContentPoint, WebContentSize,
    WebFindOptions, WebHistoryItem, WebHistorySnapshot, WebProcessFailure, WebValue, WebViewEvent,
    WebViewFrameTransport, WebViewGeneration, WebViewId, WebViewInput, WebViewModifiers,
    WebViewPolicy, WebViewScrollDelta, WebViewWake, ZoomDelta,
};

/// RAII owner for a GLib `GList` returned by WebKit back-forward queries.
struct GListGuard(*mut sys::GList);

impl Drop for GListGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by GLib and owned exclusively here.
            unsafe { (sys::loaded_api().g_list_free)(self.0) };
        }
    }
}

/// Concrete Linux frame transport. Unlike the public preference, this enum
/// has no `Auto` state, so capture code must select exactly one representation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WpeFrameTransport {
    SoftwarePixels,
    DmaBuf(neomacs_display_protocol::DmaBufImportFormats),
}

impl WpeFrameTransport {
    pub(super) fn resolve(
        preference: WebViewFrameTransport,
        formats: neomacs_display_protocol::DmaBufImportFormats,
    ) -> Self {
        match preference {
            WebViewFrameTransport::Auto | WebViewFrameTransport::DmaBuf => {
                if formats.is_empty() {
                    Self::SoftwarePixels
                } else {
                    Self::DmaBuf(formats)
                }
            }
            WebViewFrameTransport::SoftwarePixels => Self::SoftwarePixels,
        }
    }
}

pub(crate) struct WpeViewCreation<'a> {
    pub(crate) id: WebViewId,
    pub(crate) generation: WebViewGeneration,
    pub(crate) platform_display: &'a WpePlatformDisplay,
    pub(crate) network_session: &'a super::NetworkSession,
    pub(crate) related_view: Option<&'a WpeWebView>,
    pub(crate) size: WebContentSize,
    pub(crate) policy: &'a WebViewPolicy,
    pub(crate) frame_transport: WpeFrameTransport,
    pub(crate) wake: WebViewWake,
}

/// State of a WPE WebKit view
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WpeViewState {
    /// View is loading content
    Loading,
    /// View is ready/idle
    Ready,
}

/// Raw pixel data from WebKit buffer (fallback path)
/// Used when DMA-BUF is not available.
pub(super) struct RawFrameData {
    /// Raw BGRA pixel data
    pub(super) pixels: Vec<u8>,
    /// Frame width in pixels
    pub(super) width: u32,
    /// Frame height in pixels
    pub(super) height: u32,
    /// Defers native acknowledgement until after this owned pixel frame has
    /// left the WPE callback.
    _lease: NativeWpeBufferLease,
}

pub(super) struct DmaBufPlaneData {
    pub(super) fd: OwnedFd,
    pub(super) stride: u32,
    pub(super) offset: u32,
}

/// One browser-owned DMA-BUF frame. Plane descriptors, producer fence, and
/// native buffer lifetime move together and therefore cannot get out of sync.
pub(super) struct DmaBufData {
    pub(super) planes: Vec<DmaBufPlaneData>,
    pub(super) rendering_fence: Option<OwnedFd>,
    /// DRM fourcc format code
    pub(super) fourcc: u32,
    /// DRM modifier
    pub(super) modifier: u64,
    /// Frame width in pixels
    pub(super) width: u32,
    /// Frame height in pixels
    pub(super) height: u32,
    pub(super) lease: NativeWpeBufferLease,
}

pub(super) enum CapturedFrame {
    Pixels(RawFrameData),
    DmaBuf(DmaBufData),
}

const MAX_WPE_BUFFER_DIMENSION: u32 = 8_192;

/// Validated WPE toplevel scale clamped against [`MAX_WPE_BUFFER_DIMENSION`].
///
/// Preserves the caller's CSS/logical dimensions while guaranteeing that both
/// the `f64` toplevel scale and WebKit's narrowed `f32` intrinsic device scale
/// satisfy `ceil(max(width, height) * scale) <= MAX_WPE_BUFFER_DIMENSION` so
/// `capture_render_buffer` never silently drops frames on oversize HiDPI views.
///
/// Note: on extreme aspect ratios where `max(width, height) > 8_192` and the
/// minor axis is tiny (e.g. `100_000 x 1`), clamping below `1.0` can collapse
/// the minor axis below 1 device pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WpeBackingScale(f32);

impl WpeBackingScale {
    #[must_use]
    pub(super) fn resolve(
        logical_width: u32,
        logical_height: u32,
        requested: neomacs_display_protocol::DeviceScale,
    ) -> Self {
        let requested = requested.get();
        let max_logical = logical_width.max(logical_height);
        if max_logical == 0 {
            return Self(requested);
        }
        let ceiling = f64::from(MAX_WPE_BUFFER_DIMENSION);
        let max_logical_f64 = f64::from(max_logical);
        let max_scale = (ceiling / max_logical_f64) as f32;
        let mut clamped = requested.min(max_scale);
        while (max_logical_f64 * f64::from(clamped)).ceil() > ceiling && clamped > f32::from_bits(1)
        {
            clamped = clamped.next_down();
        }
        Self(clamped.max(f32::from_bits(1)))
    }

    #[must_use]
    pub(super) const fn get(self) -> f64 {
        self.0 as f64
    }

    #[cfg(test)]
    #[must_use]
    pub(super) const fn as_f32(self) -> f32 {
        self.0
    }
}

const SOFTWARE_PIXEL_BYTES_PER_PIXEL: usize = 4;
const MAX_SOFTWARE_FRAME_BYTES: usize = MAX_WPE_BUFFER_DIMENSION as usize
    * MAX_WPE_BUFFER_DIMENSION as usize
    * SOFTWARE_PIXEL_BYTES_PER_PIXEL;

/// Validated memory layout for a software frame borrowed from WPE.
///
/// WPE's DMA-BUF fallback may pad each row, so imported bytes are not assumed
/// to be tightly packed. The constructor validates every value derived from
/// foreign metadata before Rust creates a slice or allocates a destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SoftwarePixelLayout {
    width: usize,
    height: usize,
    stride: usize,
    packed_len: usize,
}

impl SoftwarePixelLayout {
    fn new(width: u32, height: u32, byte_len: usize) -> Result<Self, SoftwarePixelLayoutError> {
        let width = width as usize;
        let height = height as usize;

        if byte_len > MAX_SOFTWARE_FRAME_BYTES {
            return Err(SoftwarePixelLayoutError::ExceedsFrameLimit {
                actual: byte_len,
                maximum: MAX_SOFTWARE_FRAME_BYTES,
            });
        }
        if height == 0 {
            return Err(SoftwarePixelLayoutError::PartialRow { byte_len, height });
        }
        if !byte_len.is_multiple_of(height) {
            return Err(SoftwarePixelLayoutError::PartialRow { byte_len, height });
        }

        let stride = byte_len / height;
        let minimum_stride = width
            .checked_mul(SOFTWARE_PIXEL_BYTES_PER_PIXEL)
            .ok_or(SoftwarePixelLayoutError::DimensionOverflow)?;
        if stride < minimum_stride {
            return Err(SoftwarePixelLayoutError::StrideTooShort {
                actual: stride,
                minimum: minimum_stride,
            });
        }

        let packed_len = minimum_stride
            .checked_mul(height)
            .ok_or(SoftwarePixelLayoutError::DimensionOverflow)?;
        Ok(Self {
            width,
            height,
            stride,
            packed_len,
        })
    }

    const fn stride(self) -> usize {
        self.stride
    }

    const fn packed_len(self) -> usize {
        self.packed_len
    }

    fn copy_bgra_opaque(self, source: &[u8]) -> Vec<u8> {
        debug_assert_eq!(source.len(), self.stride * self.height);

        let mut packed = Vec::with_capacity(self.packed_len());
        for row in source.chunks_exact(self.stride).take(self.height) {
            for pixel in row[..self.width * SOFTWARE_PIXEL_BYTES_PER_PIXEL]
                .as_chunks::<4>()
                .0
            {
                packed.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
            }
        }
        packed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
enum SoftwarePixelLayoutError {
    #[error("software pixel dimensions overflow addressable memory")]
    DimensionOverflow,
    #[error("software pixel import has {actual} bytes; supported frames use at most {maximum}")]
    ExceedsFrameLimit { actual: usize, maximum: usize },
    #[error("software pixel import length {byte_len} does not contain {height} complete rows")]
    PartialRow { byte_len: usize, height: usize },
    #[error("software pixel row stride {actual} is shorter than {minimum}")]
    StrideTooShort { actual: usize, minimum: usize },
}

/// A WPE buffer borrowed from a native callback or a retained frame owner.
///
/// This is a pointer token rather than `&WPEBuffer`: importing pixels may
/// mutate WPE's internal cache, so representing the foreign object as a Rust
/// shared reference would promise an aliasing guarantee that the C API does
/// not make.
struct BorrowedWpeBuffer(NonNull<sys::WPEBuffer>);

impl BorrowedWpeBuffer {
    unsafe fn from_render_callback(buffer: *mut sys::WPEBuffer) -> Self {
        Self(NonNull::new_unchecked(buffer))
    }

    unsafe fn import_pixels(
        &self,
        width: u32,
        height: u32,
        dmabuf_pixel_import: &RefCell<DmaBufPixelImportCapability>,
    ) -> Result<BorrowedWpePixels<'_>, SoftwarePixelImportError> {
        let buffer_kind = classify_buffer(self.0.as_ptr());
        if buffer_kind == WpeBufferKind::DmaBuf
            && let Ok(capability) = dmabuf_pixel_import.try_borrow()
            && let DmaBufPixelImportCapability::Unavailable { reason } = &*capability
        {
            return Err(SoftwarePixelImportError::DmaBufPixelImportUnavailable(
                reason.clone(),
            ));
        }

        let api = sys::loaded_api();
        let mut error = GlibErrorSlot::new();
        let bytes = (api.wpe_buffer_import_to_pixels)(self.0.as_ptr(), error.out_ptr());

        if bytes.is_null() {
            let message = error.into_message("pixel import failed without an error");
            if buffer_kind == WpeBufferKind::DmaBuf
                && message.contains("GBM device")
                && let Ok(mut capability) = dmabuf_pixel_import.try_borrow_mut()
            {
                *capability = DmaBufPixelImportCapability::Unavailable {
                    reason: message.clone(),
                };
            }
            return Err(SoftwarePixelImportError::Native(message));
        }

        let mut byte_len: sys::gsize = 0;
        let data = (api.g_bytes_get_data)(bytes, &mut byte_len);
        if data.is_null() || byte_len == 0 {
            return Err(SoftwarePixelImportError::Empty);
        }

        let byte_len = byte_len as usize;
        let layout = SoftwarePixelLayout::new(width, height, byte_len)?;
        let bytes = std::slice::from_raw_parts(data.cast(), byte_len);
        Ok(BorrowedWpePixels { bytes, layout })
    }
}

/// Pixels borrowed for the duration of the native buffer borrow.
///
/// `wpe_buffer_import_to_pixels` returns `(transfer none)`: the `GBytes` and
/// its storage remain owned by `WPEBuffer`. Binding the resulting Rust slice
/// to [`BorrowedWpeBuffer`] prevents it from escaping that borrow.
struct BorrowedWpePixels<'buffer> {
    bytes: &'buffer [u8],
    layout: SoftwarePixelLayout,
}

impl<'buffer> BorrowedWpePixels<'buffer> {
    fn into_bgra_opaque(self) -> Vec<u8> {
        self.layout.copy_bgra_opaque(self.bytes)
    }
}

#[derive(Debug, thiserror::Error)]
enum SoftwarePixelImportError {
    #[error("DMA-BUF software pixel import unavailable: {0}")]
    DmaBufPixelImportUnavailable(String),
    #[error("{0}")]
    Native(String),
    #[error("software pixel import returned no data")]
    Empty,
    #[error(transparent)]
    Layout(#[from] SoftwarePixelLayoutError),
}

/// Reason a valid native `(WPEView, WPEBuffer)` frame could not be imported.
///
/// Distinct from [`WpeVfuncError`] (structural FFI contract failures): frames
/// with a `FrameDropReason` are accepted and acknowledged via
/// [`NativeWpeBufferLease`] so WebKit's `Failed to render frame` /
/// `bufferDiscarded` path never runs, while the editor draws nothing for that
/// frame and reports the failure once via [`FrameFailureNotice`] (issue #1414).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum FrameDropReason {
    #[error("WPE buffer dimensions {width}x{height} outside 1..={max}")]
    InvalidDimensions { width: u32, height: u32, max: u32 },
    #[error("WPE frame capture failed: {detail}")]
    CaptureFailed { detail: String },
}

/// Deduplicates per-view frame import failure notices so persistent failures
/// (e.g. missing GBM device) warn and emit `WebViewEvent::FrameDropped` once
/// until a subsequent frame succeeds or the failure reason changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum FrameFailureNotice {
    #[default]
    Healthy,
    Reported(String),
}

impl FrameFailureNotice {
    fn record_failure(&mut self, reason: String) -> Option<String> {
        match self {
            Self::Reported(previous) if *previous == reason => None,
            _ => {
                *self = Self::Reported(reason.clone());
                Some(reason)
            }
        }
    }

    fn record_success(&mut self) {
        *self = Self::Healthy;
    }
}

/// Reactor-local acknowledgement for one buffer accepted by our custom
/// `WPEView::render_buffer` implementation.
///
/// WPE requires both notifications after `render_buffer` returns true. Keeping
/// the view and buffer references in one non-cloneable value makes omission,
/// duplication, and cross-thread native-pointer transfer unrepresentable in
/// the safe Rust layer.
pub(super) struct NativeWpeBufferLease {
    pending: Option<RenderedWpeBuffer>,
}

/// A completed frame still retained for recovery. WebKit may render its next
/// frame, but cannot recycle this allocation until this value is dropped.
pub(super) struct RenderedWpeBuffer {
    view: NonNull<sys::WPEView>,
    buffer: NonNull<sys::WPEBuffer>,
    dmabuf_pixel_import: Rc<RefCell<DmaBufPixelImportCapability>>,
}

impl NativeWpeBufferLease {
    unsafe fn retain(
        view: *mut sys::WPEView,
        buffer: *mut sys::WPEBuffer,
        dmabuf_pixel_import: Rc<RefCell<DmaBufPixelImportCapability>>,
    ) -> Self {
        let api = sys::loaded_api();
        (api.g_object_ref)(view.cast());
        (api.g_object_ref)(buffer.cast());
        Self {
            pending: Some(RenderedWpeBuffer {
                view: NonNull::new_unchecked(view),
                buffer: NonNull::new_unchecked(buffer),
                dmabuf_pixel_import,
            }),
        }
    }

    pub(super) fn into_rendered(mut self) -> RenderedWpeBuffer {
        let buffer = self
            .pending
            .take()
            .expect("one pending frame acknowledgement");
        let api = sys::loaded_api();
        unsafe {
            (api.wpe_view_buffer_rendered)(buffer.view.as_ptr(), buffer.buffer.as_ptr());
        }
        buffer
    }
}

impl Drop for NativeWpeBufferLease {
    fn drop(&mut self) {
        if let Some(buffer) = &self.pending {
            let api = sys::loaded_api();
            unsafe {
                (api.wpe_view_buffer_rendered)(buffer.view.as_ptr(), buffer.buffer.as_ptr());
            }
        }
        // Dropping the pending buffer also releases it. `into_rendered` moved
        // that responsibility to the retained frame instead.
    }
}

impl RenderedWpeBuffer {
    pub(super) fn copy_pixels(&self) -> Option<crate::PixelFrame> {
        let api = sys::loaded_api();
        // SAFETY: this reactor-local owner keeps both WPE references alive and
        // has not released the native allocation for reuse by the producer.
        unsafe {
            let width = (api.wpe_buffer_get_width)(self.buffer.as_ptr()) as u32;
            let height = (api.wpe_buffer_get_height)(self.buffer.as_ptr()) as u32;
            let borrowed = BorrowedWpeBuffer(self.buffer);
            match borrowed.import_pixels(width, height, &self.dmabuf_pixel_import) {
                Ok(pixels) => Some(crate::PixelFrame::new(
                    pixels.into_bgra_opaque(),
                    width,
                    height,
                )),
                Err(error) => {
                    tracing::warn!(%error, "failed to recover retained WebView pixels");
                    None
                }
            }
        }
    }
}

impl Drop for RenderedWpeBuffer {
    fn drop(&mut self) {
        let api = sys::loaded_api();
        unsafe {
            (api.wpe_view_buffer_released)(self.view.as_ptr(), self.buffer.as_ptr());
            (api.g_object_unref)(self.buffer.as_ptr().cast());
            (api.g_object_unref)(self.view.as_ptr().cast());
        }
    }
}

/// Callback data for the custom WPE render vfunc.
struct BufferCallbackData {
    /// View ID for callbacks to Emacs
    view_id: u32,
    /// Bounded latest-frame slot. The resolved transport ensures one native
    /// buffer creates one representation, never parallel DMA-BUF and pixels.
    latest_frame: RefCell<Option<CapturedFrame>>,
    /// Accepted-but-unimportable buffer leases queued for reactor retirement
    /// after `render_buffer` returns (never acknowledged re-entrantly).
    dropped_leases: RefCell<Vec<NativeWpeBufferLease>>,
    /// Whether `WPEBufferDMABuf` software pixel import via GBM is safe on the
    /// owning display (issue #1414).
    dmabuf_pixel_import: Rc<RefCell<DmaBufPixelImportCapability>>,
    /// Deduplicates `WebViewEvent::FrameDropped` notifications for dropped frames.
    failure_notice: RefCell<FrameFailureNotice>,
    frame_transport: WpeFrameTransport,
    generation: WebViewGeneration,
    events: Rc<RefCell<Vec<WebViewEvent>>>,
    wake: WebViewWake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallbackDataState {
    Connected,
    Disconnected,
    LeakedOnDisconnectFailure,
}

/// Owns the heap-allocated `BufferCallbackData` together with every native
/// callback handle (`WPEView` render sink and `WebKitWebView` GObject signal
/// handlers) that borrows its raw pointer.
///
/// `disconnect` must run before `WpeWebView` drops its `WebKitWebView` ref so
/// neither teardown notifications nor surviving external GObject references can
/// invoke a callback after `BufferCallbackData` is freed.
struct ViewCallbackRegistration {
    data: NonNull<BufferCallbackData>,
    decide_policy_handler_id: sys::gulong,
    process_failed_handler_id: sys::gulong,
    state: CallbackDataState,
}

impl ViewCallbackRegistration {
    fn new(
        data: NonNull<BufferCallbackData>,
        decide_policy_handler_id: sys::gulong,
        process_failed_handler_id: sys::gulong,
    ) -> Self {
        Self {
            data,
            decide_policy_handler_id,
            process_failed_handler_id,
            state: CallbackDataState::Connected,
        }
    }

    fn as_ptr(&self) -> *mut BufferCallbackData {
        self.data.as_ptr()
    }

    /// Borrow the owned callback state immutably.
    ///
    /// # Safety
    /// Caller must be on the reactor thread with no active C callback
    /// mutably borrowing `self.data`.
    unsafe fn as_ref(&self) -> &BufferCallbackData {
        self.data.as_ref()
    }

    /// Borrow the owned callback state mutably.
    ///
    /// # Safety
    /// Caller must be on the reactor thread with no active C callback
    /// borrowing `self.data`.
    unsafe fn as_mut(&mut self) -> &mut BufferCallbackData {
        self.data.as_mut()
    }

    /// Clear the WPEView render sink and disconnect every WebKitWebView signal
    /// handler referencing `self.data`.
    ///
    /// If clearing the render sink fails (because the sink `RefCell` is
    /// currently borrowed), this fails closed by marking `self.data` leaked so
    /// [`Drop`] will not free userdata while a native callback may still hold
    /// it.
    ///
    /// # Safety
    /// `web_view` and `wpe_view` must still be valid GObjects (or null) owned
    /// on the reactor thread.
    unsafe fn disconnect(
        &mut self,
        web_view: *mut sys::WebKitWebView,
        wpe_view: *mut sys::WPEView,
    ) {
        if self.state != CallbackDataState::Connected {
            return;
        }
        let api = sys::loaded_api();
        let sink_cleared = if !wpe_view.is_null() {
            native::clear_render_buffer_callback(wpe_view)
        } else {
            true
        };
        if !web_view.is_null() {
            for handler_id in [
                &mut self.decide_policy_handler_id,
                &mut self.process_failed_handler_id,
            ] {
                if *handler_id != 0 {
                    if (api.g_signal_handler_is_connected)(web_view.cast(), *handler_id) != 0 {
                        (api.g_signal_handler_disconnect)(web_view.cast(), *handler_id);
                    }
                    *handler_id = 0;
                }
            }
        }
        if sink_cleared {
            self.state = CallbackDataState::Disconnected;
        } else {
            tracing::error!(
                "WpeWebView::drop: failed to clear WPEView render sink; leaking BufferCallbackData to avoid use-after-free"
            );
            self.state = CallbackDataState::LeakedOnDisconnectFailure;
        }
    }
}

impl Drop for ViewCallbackRegistration {
    fn drop(&mut self) {
        match self.state {
            CallbackDataState::Disconnected => {
                // SAFETY: `WpeWebView::drop` cleared the render sink,
                // disconnected every GObject signal handler, and unreferenced
                // `web_view` before this field drops.
                unsafe {
                    let _ = Box::from_raw(self.data.as_ptr());
                }
            }
            CallbackDataState::LeakedOnDisconnectFailure => {
                // Fail closed: the render sink could not be cleared because it
                // was still borrowed, so leak `BufferCallbackData` instead of
                // risking a use-after-free.
            }
            CallbackDataState::Connected => {
                debug_assert!(
                    false,
                    "ViewCallbackRegistration dropped without disconnecting native callbacks"
                );
                // Fail closed in release builds as well: never free userdata
                // that may still be registered with live native callbacks.
            }
        }
    }
}

/// A WPE WebKit browser view using WPE Platform API.
///
/// Uses WPEDisplay headless mode and WPEView buffer-rendered signals
/// for efficient GPU texture extraction.
pub struct WpeWebView {
    /// View ID (for callbacks to Emacs)
    pub view_id: WebViewId,

    generation: WebViewGeneration,

    /// Current URL
    pub url: String,

    /// View state
    pub state: WpeViewState,

    /// View dimensions
    pub width: u32,
    pub height: u32,

    /// Requested presentation scale before clamping to `MAX_WPE_BUFFER_DIMENSION`.
    requested_scale: neomacs_display_protocol::DeviceScale,

    /// Page title
    pub title: Option<String>,

    /// Loading progress (0.0 - 1.0)
    pub progress: f64,

    /// Latest observed back-forward navigation history snapshot.
    pub history: WebHistorySnapshot,

    /// The WebKit web view
    web_view: *mut sys::WebKitWebView,

    /// The WPEView (obtained from WebKitWebView)
    wpe_view: *mut sys::WPEView,

    /// Callback data and its native signal/render-sink handles.
    callbacks: ViewCallbackRegistration,

    events: Rc<RefCell<Vec<WebViewEvent>>>,
    wake: WebViewWake,
}

impl WpeWebView {
    pub(super) const fn generation(&self) -> WebViewGeneration {
        self.generation
    }

    /// Create a new WPE WebKit view using WPE Platform API.
    ///
    pub fn new(creation: WpeViewCreation<'_>) -> DisplayResult<Self> {
        let view_id = creation.id;
        let width = creation.size.width();
        let height = creation.size.height();
        tracing::info!(
            "WpeWebView::new (Platform API) called with id={}, {}x{}",
            view_id,
            width,
            height
        );

        let api = sys::api().map_err(|error| DisplayError::WebKit(error.to_string()))?;
        let display = creation.platform_display.raw();
        if display.is_null() {
            return Err(DisplayError::WebKit("WPE Platform display is null".into()));
        }

        unsafe {
            // Create WebKitWebView with "display" construct-only property via g_object_new.
            // This ensures the view uses our headless WPE Platform display rather than
            // falling back to wpe_display_get_default() which may differ on multi-GPU systems.
            let display_ptr = display;
            tracing::debug!(
                "WpeWebView::new: creating WebKitWebView with WPE Platform display {:?}...",
                display_ptr
            );

            let display_prop = CString::new("display").unwrap();
            let web_view = if let Some(related) = creation.related_view {
                let related_prop = CString::new("related-view").unwrap();
                // SAFETY: `display` is checked non-null and borrowed from `platform_display`,
                // and `related` borrows a live `WpeWebView` whose `native()` pointer stays valid.
                (api.g_object_new)(
                    (api.webkit_web_view_get_type)(),
                    display_prop.as_ptr(),
                    display as *mut libc::c_void,
                    related_prop.as_ptr(),
                    related.native().as_ptr(),
                    ptr::null::<libc::c_char>(),
                )
            } else {
                let session_prop = CString::new("network-session").unwrap();
                // SAFETY: `display` is checked non-null and borrowed from `platform_display`,
                // and `network_session` borrows a live `NetworkSession` whose raw handle stays valid.
                (api.g_object_new)(
                    (api.webkit_web_view_get_type)(),
                    display_prop.as_ptr(),
                    display as *mut libc::c_void,
                    session_prop.as_ptr(),
                    creation.network_session.raw().as_ptr(),
                    ptr::null::<libc::c_char>(),
                )
            } as *mut sys::WebKitWebView;
            tracing::debug!("WpeWebView::new: web_view={:?}", web_view);

            if web_view.is_null() {
                return Err(DisplayError::WebKit(
                    "Failed to create WebKitWebView".into(),
                ));
            }

            let settings = (api.webkit_web_view_get_settings)(web_view);
            if settings.is_null() {
                (api.g_object_unref)(web_view.cast());
                return Err(DisplayError::WebKit(
                    "Failed to acquire WebKitSettings".into(),
                ));
            }
            (api.webkit_settings_set_enable_javascript)(
                settings,
                i32::from(creation.policy.javascript()),
            );
            (api.webkit_settings_set_enable_developer_extras)(
                settings,
                i32::from(creation.policy.developer_tools()),
            );

            // Get the WPEView from WebKitWebView
            let wpe_view = (api.webkit_web_view_get_wpe_view)(web_view);
            tracing::debug!("WpeWebView::new: wpe_view={:?}", wpe_view);

            if wpe_view.is_null() {
                // Clean up
                (api.g_object_unref)(web_view.cast());
                return Err(DisplayError::WebKit(
                    "Failed to get WPEView from WebKitWebView - display may not be connected"
                        .into(),
                ));
            }

            // Set initial size
            (api.wpe_view_resized)(wpe_view, width as i32, height as i32);

            // Allocate callback data
            // Store raw pixel data in callback, create textures on main thread
            let events = Rc::new(RefCell::new(Vec::new()));
            let dmabuf_pixel_import = Rc::new(RefCell::new(
                creation.platform_display.dmabuf_pixel_import().clone(),
            ));
            let callback_data = NonNull::from(Box::leak(Box::new(BufferCallbackData {
                view_id: view_id.get(),
                latest_frame: RefCell::new(None),
                dropped_leases: RefCell::new(Vec::new()),
                dmabuf_pixel_import,
                failure_notice: RefCell::new(FrameFailureNotice::Healthy),
                frame_transport: creation.frame_transport,
                generation: creation.generation,
                events: events.clone(),
                wake: creation.wake.clone(),
            })));
            tracing::debug!("WpeWebView::new: callback_data={:?}", callback_data);

            // The Neomacs display creates our WPEView subclass. Its
            // render_buffer vfunc transfers each accepted frame into Rust and
            // lets the frame lease decide the exact acknowledgement time.
            if !native::set_render_buffer_callback(
                wpe_view,
                render_buffer_callback,
                callback_data.as_ptr().cast(),
            ) {
                let _ = Box::from_raw(callback_data.as_ptr());
                (api.g_object_unref)(web_view.cast());
                return Err(DisplayError::WebKit(
                    "WPE display did not create the Rust frame-owning view".into(),
                ));
            }

            // Connect decide-policy signal for new window handling
            let decide_policy_signal = CString::new("decide-policy").unwrap();
            let decide_policy_handler_id = (api.g_signal_connect_data)(
                web_view.cast(),
                decide_policy_signal.as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut sys::WebKitWebView,
                        *mut sys::WebKitPolicyDecision,
                        u32,
                        *mut libc::c_void,
                    ) -> i32,
                    unsafe extern "C" fn(),
                >(decide_policy_callback)),
                callback_data.as_ptr().cast(),
                None,
                0, // G_CONNECT_DEFAULT
            );
            tracing::debug!(
                "WpeWebView::new: connected decide-policy signal, handler_id={}",
                decide_policy_handler_id
            );

            let process_failed_signal = CString::new("web-process-terminated").unwrap();
            let process_failed_handler_id = (api.g_signal_connect_data)(
                web_view.cast(),
                process_failed_signal.as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut sys::WebKitWebView,
                        sys::WebKitWebProcessTerminationReason,
                        *mut libc::c_void,
                    ),
                    unsafe extern "C" fn(),
                >(web_process_terminated_callback)),
                callback_data.as_ptr().cast(),
                None,
                0,
            );
            let callbacks = ViewCallbackRegistration::new(
                callback_data,
                decide_policy_handler_id,
                process_failed_handler_id,
            );

            // The custom display attaches a matching custom toplevel while it
            // creates the view, keeping WPE's same-display invariant intact.
            match NonNull::new((api.wpe_view_get_toplevel)(wpe_view)) {
                None => {
                    tracing::warn!("WpeWebView::new: custom view has no toplevel");
                }
                Some(toplevel) => {
                    native::set_formats(toplevel, &callbacks.as_ref().frame_transport);
                    let initial_scale = WpeBackingScale::resolve(
                        width,
                        height,
                        neomacs_display_protocol::DeviceScale::ONE,
                    )
                    .get();
                    if (api.wpe_toplevel_get_scale)(toplevel.as_ptr()) != initial_scale {
                        (api.wpe_toplevel_scale_changed)(toplevel.as_ptr(), initial_scale);
                    }
                    (api.wpe_toplevel_resize)(toplevel.as_ptr(), width as i32, height as i32);
                }
            }

            // Map and make the view visible so it starts rendering
            (api.wpe_view_set_visible)(wpe_view, 1);
            (api.wpe_view_map)(wpe_view);
            tracing::debug!("WpeWebView::new: view mapped and set visible");

            tracing::info!(
                "WPE Platform WebKitWebView created successfully ({}x{})",
                width,
                height
            );

            Ok(Self {
                view_id,
                generation: creation.generation,
                url: String::new(),
                state: WpeViewState::Ready,
                width,
                height,
                requested_scale: neomacs_display_protocol::DeviceScale::ONE,
                title: None,
                progress: 0.0,
                history: WebHistorySnapshot::default(),
                web_view,
                wpe_view,
                callbacks,
                events,
                wake: creation.wake,
            })
        }
    }

    pub(crate) fn native(&self) -> NonNull<sys::WebKitWebView> {
        // Construction rejects a null WebKitWebView and the pointer remains
        // valid until this wrapper's Drop implementation releases it.
        unsafe { NonNull::new_unchecked(self.web_view) }
    }

    /// Load a URL
    pub fn load_uri(&mut self, uri: &str) -> DisplayResult<()> {
        self.url = uri.to_string();
        self.state = WpeViewState::Loading;
        self.progress = 0.0;

        let c_uri = CString::new(uri).map_err(|_| DisplayError::WebKit("Invalid URI".into()))?;
        let api = sys::loaded_api();

        tracing::debug!(
            "WpeWebView::load_uri: calling webkit_web_view_load_uri({:?}, {:?})",
            self.web_view,
            uri
        );
        unsafe {
            (api.webkit_web_view_load_uri)(self.web_view, c_uri.as_ptr());
        }
        tracing::info!("WPE: Loading URI: {}", uri);
        Ok(())
    }

    /// Load HTML content directly
    pub fn load_html(&mut self, html: &str, base_uri: Option<&str>) -> DisplayResult<()> {
        self.state = WpeViewState::Loading;
        self.progress = 0.0;

        let c_html = CString::new(html).map_err(|_| DisplayError::WebKit("Invalid HTML".into()))?;
        let c_base_uri = base_uri.and_then(|u| CString::new(u).ok());
        let api = sys::loaded_api();

        unsafe {
            (api.webkit_web_view_load_html)(
                self.web_view,
                c_html.as_ptr(),
                c_base_uri
                    .as_ref()
                    .map(|s| s.as_ptr())
                    .unwrap_or(ptr::null()),
            );
        }

        tracing::info!("WPE: Loading HTML content");
        Ok(())
    }

    /// Navigate back
    pub fn go_back(&mut self) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            if (api.webkit_web_view_can_go_back)(self.web_view) != 0 {
                (api.webkit_web_view_go_back)(self.web_view);
            }
        }
        Ok(())
    }

    /// Navigate forward
    pub fn go_forward(&mut self) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            if (api.webkit_web_view_can_go_forward)(self.web_view) != 0 {
                (api.webkit_web_view_go_forward)(self.web_view);
            }
        }
        Ok(())
    }

    /// Reload the page
    pub fn reload(&mut self) -> DisplayResult<()> {
        self.state = WpeViewState::Loading;
        let api = sys::loaded_api();
        unsafe {
            (api.webkit_web_view_reload)(self.web_view);
        }
        Ok(())
    }

    /// Navigate to a non-zero offset relative to the current back-forward list item.
    pub fn go_to_history_relative(&mut self, rel_pos: NonZeroI32) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            let list = (api.webkit_web_view_get_back_forward_list)(self.web_view);
            if list.is_null() {
                return Err(DisplayError::WebKit(
                    "There is no item at this index".into(),
                ));
            }
            let item = (api.webkit_back_forward_list_get_nth_item)(list, rel_pos.get());
            if item.is_null() {
                return Err(DisplayError::WebKit(
                    "There is no item at this index".into(),
                ));
            }
            self.state = WpeViewState::Loading;
            (api.webkit_web_view_go_to_back_forward_list_item)(self.web_view, item);
        }
        Ok(())
    }

    /// Stop any in-progress page load.
    pub fn stop_loading(&mut self) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            (api.webkit_web_view_stop_loading)(self.web_view);
        }
        Ok(())
    }

    /// Adjust page zoom additively (matching GNU `xwidget-webkit-zoom`).
    pub fn adjust_zoom(&self, delta: ZoomDelta) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            let current = (api.webkit_web_view_get_zoom_level)(self.web_view);
            let next = (current + delta.get()).clamp(0.1, 10.0);
            (api.webkit_web_view_set_zoom_level)(self.web_view, next);
        }
        Ok(())
    }

    /// Perform an incremental find operation via `WebKitFindController`.
    pub fn find(&self, action: &FindAction) -> DisplayResult<()> {
        let api = sys::loaded_api();
        unsafe {
            let controller = (api.webkit_web_view_get_find_controller)(self.web_view);
            if controller.is_null() {
                return Err(DisplayError::WebKit(
                    "WebKit find controller is unavailable".into(),
                ));
            }
            match action {
                FindAction::Search { query, options } => {
                    let c_query = CString::new(query.as_str()).map_err(|_| {
                        DisplayError::WebKit("search query contains a NUL byte".into())
                    })?;
                    let mut flags = sys::WEBKIT_FIND_OPTIONS_NONE;
                    if options.contains(WebFindOptions::CASE_INSENSITIVE) {
                        flags |= sys::WEBKIT_FIND_OPTIONS_CASE_INSENSITIVE;
                    }
                    if options.contains(WebFindOptions::BACKWARDS) {
                        flags |= sys::WEBKIT_FIND_OPTIONS_BACKWARDS;
                    }
                    if options.contains(WebFindOptions::WRAP_AROUND) {
                        flags |= sys::WEBKIT_FIND_OPTIONS_WRAP_AROUND;
                    }
                    (api.webkit_find_controller_search)(
                        controller,
                        c_query.as_ptr(),
                        flags,
                        u32::MAX,
                    );
                }
                FindAction::Next => (api.webkit_find_controller_search_next)(controller),
                FindAction::Previous => (api.webkit_find_controller_search_previous)(controller),
                FindAction::Finish => (api.webkit_find_controller_search_finish)(controller),
            }
        }
        Ok(())
    }

    /// Configure persistent text cookie storage on this view's network session.
    pub fn set_cookie_storage_file(&self, path: &Path) -> DisplayResult<()> {
        let path_str = path.to_string_lossy();
        let c_path = CString::new(path_str.as_ref())
            .map_err(|_| DisplayError::WebKit("cookie file path contains a NUL byte".into()))?;
        let api = sys::loaded_api();
        unsafe {
            let session = (api.webkit_web_view_get_network_session)(self.web_view);
            if session.is_null() {
                return Err(DisplayError::WebKit(
                    "WebKit network session is unavailable".into(),
                ));
            }
            if (api.webkit_network_session_is_ephemeral)(session) != 0 {
                // WebKit asserts `!is_ephemeral` inside
                // `webkit_cookie_manager_set_persistent_storage`; ephemeral
                // sessions deliberately do not persist cookies to disk.
                return Ok(());
            }
            let manager = (api.webkit_network_session_get_cookie_manager)(session);
            if manager.is_null() {
                return Err(DisplayError::WebKit(
                    "WebKit cookie manager is unavailable".into(),
                ));
            }
            (api.webkit_cookie_manager_set_persistent_storage)(
                manager,
                c_path.as_ptr(),
                sys::WEBKIT_COOKIE_PERSISTENT_STORAGE_TEXT,
            );
        }
        Ok(())
    }

    /// Synthesize a key press and release pair (GNU `xwidget-perform-lispy-event`).
    pub fn send_synthetic_key_press(&self, key: SyntheticKeyPress) {
        self.send_keyboard_event(key.key_value, 0, ButtonState::Pressed, key.modifiers);
        self.send_keyboard_event(key.key_value, 0, ButtonState::Released, key.modifiers);
    }

    unsafe fn read_history_item(
        api: &sys::WpeApi,
        item: *mut sys::WebKitBackForwardListItem,
    ) -> WebHistoryItem {
        let title_ptr = (api.webkit_back_forward_list_item_get_title)(item);
        let uri_ptr = (api.webkit_back_forward_list_item_get_uri)(item);
        let title = if title_ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(title_ptr).to_string_lossy().into_owned()
        };
        let uri = if uri_ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(uri_ptr).to_string_lossy().into_owned()
        };
        WebHistoryItem { title, uri }
    }

    fn snapshot_history(&self) -> WebHistorySnapshot {
        let api = sys::loaded_api();
        unsafe {
            let list = (api.webkit_web_view_get_back_forward_list)(self.web_view);
            if list.is_null() {
                return WebHistorySnapshot::default();
            }
            let current_item = (api.webkit_back_forward_list_get_current_item)(list);
            let current =
                (!current_item.is_null()).then(|| Self::read_history_item(api, current_item));

            let back_list = GListGuard((api.webkit_back_forward_list_get_back_list_with_limit)(
                list,
                u32::MAX,
            ));
            let mut back = Vec::new();
            let mut cursor = back_list.0;
            while !cursor.is_null() {
                let item = (*cursor).data.cast::<sys::WebKitBackForwardListItem>();
                if !item.is_null() {
                    back.push(Self::read_history_item(api, item));
                }
                cursor = (*cursor).next;
            }

            let forward_list = GListGuard((api
                .webkit_back_forward_list_get_forward_list_with_limit)(
                list, u32::MAX
            ));
            let mut forward = Vec::new();
            let mut cursor = forward_list.0;
            while !cursor.is_null() {
                let item = (*cursor).data.cast::<sys::WebKitBackForwardListItem>();
                if !item.is_null() {
                    forward.push(Self::read_history_item(api, item));
                }
                cursor = (*cursor).next;
            }

            WebHistorySnapshot {
                back,
                current,
                forward,
            }
        }
    }

    /// Execute JavaScript
    pub fn execute_javascript(&self, request: &ScriptRequest) -> DisplayResult<()> {
        let c_script = CString::new(request.source.as_str())
            .map_err(|_| DisplayError::WebKit("script contains a NUL byte".into()))?;
        let isolated_world = (request.world == ScriptWorld::Isolated)
            .then(|| CString::new("neomacs-isolated").expect("static world name is valid"));
        let callback = Box::new(ScriptCallbackData {
            view: self.view_id,
            generation: self.generation,
            request: request.request,
            events: self.events.clone(),
            wake: self.wake.clone(),
        });
        let api = sys::loaded_api();

        unsafe {
            (api.webkit_web_view_evaluate_javascript)(
                self.web_view,
                c_script.as_ptr(),
                -1,
                isolated_world
                    .as_ref()
                    .map_or(ptr::null(), |world| world.as_ptr()),
                ptr::null(),
                ptr::null_mut(),
                Some(script_finished_callback),
                Box::into_raw(callback).cast(),
            );
        }

        tracing::debug!("WPE: Executing JavaScript");
        Ok(())
    }

    pub(crate) fn take_events(&self) -> Vec<WebViewEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    /// Update view state from WebKit
    pub fn update(&mut self) {
        tracing::trace!("WpeWebView::update() called for view {}", self.view_id);
        let api = sys::loaded_api();
        unsafe {
            // Update title
            let title_ptr = (api.webkit_web_view_get_title)(self.web_view);
            if !title_ptr.is_null() {
                self.title = Some(CStr::from_ptr(title_ptr).to_string_lossy().into_owned());
            }

            // Update URL
            let uri_ptr = (api.webkit_web_view_get_uri)(self.web_view);
            if !uri_ptr.is_null() {
                self.url = CStr::from_ptr(uri_ptr).to_string_lossy().into_owned();
            }

            // Update progress
            self.progress = (api.webkit_web_view_get_estimated_load_progress)(self.web_view);

            // Update state
            if (api.webkit_web_view_is_loading)(self.web_view) != 0 {
                self.state = WpeViewState::Loading;
            } else {
                self.state = WpeViewState::Ready;
            }

            // Update back-forward navigation history snapshot
            self.history = self.snapshot_history();

            // Check for new frame from callback
            tracing::trace!(
                "WPE update: callback_data ptr = {:?}",
                self.callbacks.as_ptr()
            );
            let callback_data = self.callbacks.as_ref();
            let frame_avail = callback_data
                .latest_frame
                .try_borrow()
                .is_ok_and(|frame| frame.is_some());
            tracing::trace!("WPE update: frame_available = {}", frame_avail);
            if frame_avail {
                tracing::info!("WPE update: new frame available, triggering redraw");
            }
        }
    }

    /// Change the backing resolution without changing CSS or input coordinates.
    pub(super) fn set_scale(
        &mut self,
        scale: neomacs_display_protocol::DeviceScale,
    ) -> Result<(), String> {
        self.requested_scale = scale;
        self.apply_backing_scale()
    }

    fn apply_backing_scale(&self) -> Result<(), String> {
        let effective =
            WpeBackingScale::resolve(self.width, self.height, self.requested_scale).get();
        let api = sys::loaded_api();
        // SAFETY: the reactor owns this live view and borrows its toplevel only here.
        unsafe {
            let toplevel = (api.wpe_view_get_toplevel)(self.wpe_view);
            if toplevel.is_null() {
                return Err("WPE view has no toplevel".into());
            }
            if (api.wpe_toplevel_get_scale)(toplevel) != effective {
                (api.wpe_toplevel_scale_changed)(toplevel, effective);
            }
        }
        Ok(())
    }

    /// Resize the view
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let effective =
            WpeBackingScale::resolve(self.width, self.height, self.requested_scale).get();
        let api = sys::loaded_api();
        // Lower the backing scale before growing the logical view so WPE never
        // observes a transient oversize buffer, and raise it only after
        // shrinking the logical view for the same reason.
        // SAFETY: the reactor owns this live view and borrows its toplevel only here.
        let current_scale = unsafe {
            let toplevel = (api.wpe_view_get_toplevel)(self.wpe_view);
            (!toplevel.is_null()).then(|| (api.wpe_toplevel_get_scale)(toplevel))
        };
        if current_scale.is_some_and(|current| effective < current)
            && let Err(error) = self.apply_backing_scale()
        {
            tracing::warn!(view = ?self.view_id, %error, "failed to clamp WPE backing scale before resize");
        }
        unsafe {
            (api.wpe_view_resized)(self.wpe_view, width as i32, height as i32);
        }
        if current_scale.is_none_or(|current| effective > current)
            && let Err(error) = self.apply_backing_scale()
        {
            tracing::warn!(view = ?self.view_id, %error, "failed to reapply WPE backing scale after resize");
        }
    }

    /// Apply native keyboard-focus state to the WPE view.
    pub fn set_focus(&self, intent: FocusIntent) -> bool {
        let api = sys::loaded_api();
        unsafe {
            let before = (api.wpe_view_get_has_focus)(self.wpe_view) != 0;
            match intent {
                FocusIntent::Focus => (api.wpe_view_focus_in)(self.wpe_view),
                FocusIntent::Blur => (api.wpe_view_focus_out)(self.wpe_view),
            }
            before != ((api.wpe_view_get_has_focus)(self.wpe_view) != 0)
        }
    }

    /// Replace consumer capabilities without navigating or recreating the page.
    pub(super) fn set_frame_transport(&mut self, transport: WpeFrameTransport) {
        // SAFETY: the reactor alone owns and calls this view. The callback data
        // stays live until its owner disconnects the callbacks in Drop.
        unsafe {
            self.callbacks.as_mut().frame_transport = transport;
            if let Some(top) =
                NonNull::new((sys::loaded_api().wpe_view_get_toplevel)(self.wpe_view))
            {
                native::set_formats(top, &self.callbacks.as_ref().frame_transport);
            }
        }
    }

    /// Acknowledge and release any unimportable frames that `render_buffer`
    /// accepted for graceful drop (issue #1414).
    pub(super) fn retire_dropped_frames(&self) {
        let leases = unsafe {
            let callback_data = self.callbacks.as_ref();
            callback_data
                .dropped_leases
                .try_borrow_mut()
                .map(|mut dropped| std::mem::take(&mut *dropped))
                .unwrap_or_default()
        };
        // Dropping each `NativeWpeBufferLease` outside `render_buffer` emits
        // `wpe_view_buffer_rendered` then `wpe_view_buffer_released`.
        drop(leases);
    }

    /// Take the one negotiated representation of the latest native frame.
    pub(super) fn take_latest_frame(&self) -> Option<CapturedFrame> {
        unsafe {
            let callback_data = self.callbacks.as_ref();
            if let Ok(mut latest) = callback_data.latest_frame.try_borrow_mut() {
                return latest.take();
            }
        }
        None
    }

    pub fn send_input(&self, input: WebViewInput) {
        match input {
            WebViewInput::Keyboard {
                key_value,
                hardware_key_code,
                state,
                modifiers,
            } => self.send_keyboard_event(key_value, hardware_key_code, state, modifiers),
            WebViewInput::PointerMove {
                position,
                modifiers,
            } => self.send_pointer_move(position, modifiers),
            WebViewInput::PointerButton {
                position,
                button,
                state,
                modifiers,
            } => self.send_pointer_button(position, button, state, modifiers),
            WebViewInput::Scroll {
                position,
                delta,
                modifiers,
            } => self.send_scroll(position, delta, modifiers),
        }
    }

    fn send_keyboard_event(
        &self,
        key_value: u32,
        hardware_key_code: u32,
        state: ButtonState,
        modifiers: WebViewModifiers,
    ) {
        let api = sys::loaded_api();
        unsafe {
            let event_type = match state {
                ButtonState::Pressed => sys::WPE_EVENT_KEYBOARD_KEY_DOWN,
                ButtonState::Released => sys::WPE_EVENT_KEYBOARD_KEY_UP,
            };
            let wpe_modifiers = Self::convert_modifiers(modifiers);
            let time = Self::get_time_ms();

            let event = (api.wpe_event_keyboard_new)(
                event_type,
                self.wpe_view,
                sys::WPE_INPUT_SOURCE_KEYBOARD,
                time,
                wpe_modifiers,
                hardware_key_code,
                key_value,
            );

            if !event.is_null() {
                (api.wpe_view_event)(self.wpe_view, event);
                (api.wpe_event_unref)(event);
                tracing::debug!(
                    ?state,
                    key_value,
                    hardware_key_code,
                    "WPE Platform keyboard event"
                );
            } else {
                tracing::warn!("WPE Platform: Failed to create keyboard event");
            }
        }
    }

    fn send_pointer_move(&self, position: WebContentPoint, modifiers: WebViewModifiers) {
        let api = sys::loaded_api();
        unsafe {
            let wpe_modifiers = Self::convert_modifiers(modifiers);
            let time = Self::get_time_ms();
            let event = (api.wpe_event_pointer_move_new)(
                sys::WPE_EVENT_POINTER_MOVE,
                self.wpe_view,
                sys::WPE_INPUT_SOURCE_MOUSE,
                time,
                wpe_modifiers,
                position.x().into(),
                position.y().into(),
                0.0,
                0.0,
            );
            if !event.is_null() {
                (api.wpe_view_event)(self.wpe_view, event);
                (api.wpe_event_unref)(event);
            }
        }
    }

    fn send_pointer_button(
        &self,
        position: WebContentPoint,
        button: PointerButton,
        state: ButtonState,
        modifiers: WebViewModifiers,
    ) {
        let api = sys::loaded_api();
        unsafe {
            let wpe_modifiers = Self::convert_modifiers(modifiers);
            let time = Self::get_time_ms();
            let event_type = match state {
                ButtonState::Pressed => sys::WPE_EVENT_POINTER_DOWN,
                ButtonState::Released => sys::WPE_EVENT_POINTER_UP,
            };
            let button = match button {
                PointerButton::Primary => 1,
                PointerButton::Middle => 2,
                PointerButton::Secondary => 3,
                PointerButton::Back => 4,
                PointerButton::Forward => 5,
                PointerButton::Other(button) => u32::from(button),
            };
            let press_count = match state {
                ButtonState::Pressed => 1,
                ButtonState::Released => 0,
            };
            let event = (api.wpe_event_pointer_button_new)(
                event_type,
                self.wpe_view,
                sys::WPE_INPUT_SOURCE_MOUSE,
                time,
                wpe_modifiers,
                button,
                position.x().into(),
                position.y().into(),
                press_count,
            );
            if !event.is_null() {
                (api.wpe_view_event)(self.wpe_view, event);
                (api.wpe_event_unref)(event);
            }
        }
    }

    fn send_scroll(
        &self,
        position: WebContentPoint,
        delta: WebViewScrollDelta,
        modifiers: WebViewModifiers,
    ) {
        let (x, y, precise) = match delta {
            WebViewScrollDelta::Lines { x, y } => (x, y, 0),
            WebViewScrollDelta::Pixels { x, y } => (x, y, 1),
        };
        let api = sys::loaded_api();
        unsafe {
            let event = (api.wpe_event_scroll_new)(
                self.wpe_view,
                sys::WPE_INPUT_SOURCE_MOUSE,
                Self::get_time_ms(),
                Self::convert_modifiers(modifiers),
                x.into(),
                y.into(),
                precise,
                0,
                position.x().into(),
                position.y().into(),
            );
            if !event.is_null() {
                (api.wpe_view_event)(self.wpe_view, event);
                (api.wpe_event_unref)(event);
            }
        }
    }

    fn convert_modifiers(modifiers: WebViewModifiers) -> u32 {
        let mut wpe_mods = 0u32;
        if modifiers.contains(WebViewModifiers::SHIFT) {
            wpe_mods |= sys::WPE_MODIFIER_KEYBOARD_SHIFT;
        }
        if modifiers.contains(WebViewModifiers::CONTROL) {
            wpe_mods |= sys::WPE_MODIFIER_KEYBOARD_CONTROL;
        }
        if modifiers.intersects(WebViewModifiers::META | WebViewModifiers::SUPER) {
            wpe_mods |= sys::WPE_MODIFIER_KEYBOARD_META;
        }
        if modifiers.contains(WebViewModifiers::ALT) {
            wpe_mods |= sys::WPE_MODIFIER_KEYBOARD_ALT;
        }
        wpe_mods
    }

    /// Get current time in milliseconds (for event timestamps)
    fn get_time_ms() -> u32 {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| (d.as_millis() & 0xFFFFFFFF) as u32)
            .unwrap_or(0)
    }
}

unsafe extern "C" fn web_process_terminated_callback(
    _web_view: *mut sys::WebKitWebView,
    reason: sys::WebKitWebProcessTerminationReason,
    user_data: *mut libc::c_void,
) {
    guard_wpe_callback("web-process-terminated", (), || unsafe {
        let Some(callback) = (user_data as *mut BufferCallbackData).as_ref() else {
            return;
        };
        let failure = match reason {
            sys::WEBKIT_WEB_PROCESS_CRASHED => WebProcessFailure::Crashed,
            sys::WEBKIT_WEB_PROCESS_EXCEEDED_MEMORY_LIMIT => WebProcessFailure::ExceededMemoryLimit,
            sys::WEBKIT_WEB_PROCESS_TERMINATED_BY_API => WebProcessFailure::Terminated,
            other => WebProcessFailure::Other(other as i32),
        };
        callback
            .events
            .borrow_mut()
            .push(WebViewEvent::ProcessFailed {
                id: WebViewId::new(callback.view_id),
                generation: callback.generation,
                failure,
            });
        callback.wake.notify();
    });
}

impl Drop for WpeWebView {
    fn drop(&mut self) {
        let api = sys::loaded_api();
        unsafe {
            // Disconnect every native callback handle (WPEView render sink and
            // WebKitWebView GObject signals) before releasing the GObject ref
            // and freeing BufferCallbackData, so neither teardown notifications
            // nor surviving external GObject refs can invoke callbacks on freed
            // userdata.
            self.callbacks.disconnect(self.web_view, self.wpe_view);
            self.retire_dropped_frames();
            if !self.web_view.is_null() {
                (api.g_object_unref)(self.web_view.cast());
            }
        }
        // `self.callbacks` drops immediately after `drop(&mut self)`, freeing
        // `BufferCallbackData` once all native handles are disconnected and
        // `self.web_view` has been unreferenced.
        tracing::debug!("WPE Platform WebKitWebView destroyed");
    }
}

struct ScriptCallbackData {
    view: WebViewId,
    generation: WebViewGeneration,
    request: ScriptRequestId,
    events: Rc<RefCell<Vec<WebViewEvent>>>,
    wake: WebViewWake,
}

unsafe extern "C" fn script_finished_callback(
    source: *mut sys::GObject,
    result: *mut sys::GAsyncResult,
    user_data: sys::gpointer,
) {
    guard_wpe_callback("script-finished", (), || unsafe {
        if user_data.is_null() {
            return;
        }
        let callback = Box::from_raw(user_data.cast::<ScriptCallbackData>());
        let script_result = finish_script(source.cast(), result);
        callback
            .events
            .borrow_mut()
            .push(WebViewEvent::ScriptFinished {
                view: callback.view,
                generation: callback.generation,
                request: callback.request,
                result: script_result,
            });
        callback.wake.notify();
    });
}

unsafe fn finish_script(
    web_view: *mut sys::WebKitWebView,
    result: *mut sys::GAsyncResult,
) -> Result<WebValue, ScriptError> {
    let api = sys::loaded_api();
    let mut error = GlibErrorSlot::new();
    let value = (api.webkit_web_view_evaluate_javascript_finish)(web_view, result, error.out_ptr());
    if error.is_set() {
        return Err(ScriptError::Rejected(
            error.into_message("WebKit rejected script evaluation"),
        ));
    }
    if value.is_null() {
        return Err(ScriptError::ProcessFailed);
    }

    let converted =
        if (api.jsc_value_is_undefined)(value) != 0 || (api.jsc_value_is_null)(value) != 0 {
            Ok(WebValue::Null)
        } else {
            let json = (api.jsc_value_to_json)(value, 0);
            if json.is_null() {
                Err(ScriptError::Rejected(
                    "WebKit returned a non-serializable script value".to_owned(),
                ))
            } else {
                let parsed = CStr::from_ptr(json).to_string_lossy();
                let converted = serde_json::from_str(parsed.as_ref())
                    .map(WebValue::from_json)
                    .map_err(|error| ScriptError::Rejected(error.to_string()));
                (api.g_free)(json.cast());
                converted
            }
        };
    (api.g_object_unref)(value.cast());
    converted
}

/// Run a WPE/WebKit `extern "C"` callback body under a panic guard.
///
/// libwpe and WebKit invoke these callbacks synchronously across the FFI
/// boundary in response to web-content-driven events (buffer rendered/released,
/// frame displayed, navigation policy, load state). A Rust panic that unwound
/// across that boundary is undefined behavior and, in practice, aborts the whole
/// editor — so untrusted page activity must never be able to trigger one. We
/// contain any panic here: log it once with the callback name and a best-effort
/// payload string, then hand the C caller `neutral` so it observes an ordinary
/// return. `neutral` is the caller-chosen safe result for the callback's return
/// type (`()` for the void callbacks; see each call site's comment otherwise).
fn guard_wpe_callback<T>(name: &str, neutral: T, body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(payload) => {
            let detail = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "<non-string panic payload>".to_string());
            tracing::error!(
                "WPE callback {} panicked; contained and returning neutral value: {}",
                name,
                detail
            );
            neutral
        }
    }
}

/// FFI callback for the custom `WPEView::render_buffer` implementation.
///
/// Returning true transfers acknowledgement responsibility to Neomacs. Both
/// transports carry a native lease out of this callback: pixels release it on
/// the next reactor service pass, while DMA-BUF releases it after GPU
/// retirement. Every false return populates `error` via
/// [`run_gerror_gboolean_vfunc`] so WebKit never dereferences a null `GError`
/// (issue #1408).
unsafe fn render_buffer_callback(
    wpe_view: *mut sys::WPEView,
    buffer: *mut sys::WPEBuffer,
    _damage_rects: *const sys::WPERectangle,
    _damage_rect_count: sys::guint,
    error: *mut *mut sys::GError,
    user_data: *mut libc::c_void,
) -> sys::gboolean {
    run_gerror_gboolean_vfunc("render_buffer_callback", error, |_| unsafe {
        capture_render_buffer(wpe_view, buffer, user_data)
    })
}

fn validate_render_buffer_dimensions(width: u32, height: u32) -> Result<(), FrameDropReason> {
    if width == 0
        || height == 0
        || width > MAX_WPE_BUFFER_DIMENSION
        || height > MAX_WPE_BUFFER_DIMENSION
    {
        return Err(FrameDropReason::InvalidDimensions {
            width,
            height,
            max: MAX_WPE_BUFFER_DIMENSION,
        });
    }
    Ok(())
}

unsafe fn accept_and_drop_unimportable_frame(
    wpe_view: *mut sys::WPEView,
    buffer: *mut sys::WPEBuffer,
    callback_data: &BufferCallbackData,
    reason: FrameDropReason,
) {
    let lease = NativeWpeBufferLease::retain(
        wpe_view,
        buffer,
        Rc::clone(&callback_data.dmabuf_pixel_import),
    );
    if let Ok(mut dropped) = callback_data.dropped_leases.try_borrow_mut() {
        dropped.push(lease);
    } else {
        // Fallback: dropping here still acknowledges and releases the buffer.
        drop(lease);
    }

    let message = reason.to_string();
    let first_report = callback_data
        .failure_notice
        .try_borrow_mut()
        .ok()
        .and_then(|mut notice| notice.record_failure(message.clone()));
    if let Some(error) = first_report {
        tracing::warn!(
            view_id = callback_data.view_id,
            %error,
            "dropping unimportable WPE webview frame"
        );
        if let Ok(mut events) = callback_data.events.try_borrow_mut() {
            events.push(WebViewEvent::FrameDropped {
                id: WebViewId::new(callback_data.view_id),
                generation: callback_data.generation,
                error,
            });
        }
        callback_data.wake.notify();
    } else {
        tracing::debug!(
            view_id = callback_data.view_id,
            %message,
            "dropping repeated unimportable WPE webview frame"
        );
    }
}

unsafe fn capture_render_buffer(
    wpe_view: *mut sys::WPEView,
    buffer: *mut sys::WPEBuffer,
    user_data: *mut libc::c_void,
) -> Result<(), WpeVfuncError> {
    tracing::trace!("render_buffer_callback called: buffer={:?}", buffer);

    if wpe_view.is_null() || user_data.is_null() || buffer.is_null() {
        tracing::warn!("render_buffer_callback: null view, user data, or buffer");
        return Err(WpeVfuncError::NullArgument);
    }

    let api = sys::loaded_api();
    let callback_data = &*(user_data as *const BufferCallbackData);
    let width = (api.wpe_buffer_get_width)(buffer) as u32;
    let height = (api.wpe_buffer_get_height)(buffer) as u32;

    if let Err(reason) = validate_render_buffer_dimensions(width, height) {
        accept_and_drop_unimportable_frame(wpe_view, buffer, callback_data, reason);
        return Ok(());
    }

    // Acquire the reactor-local bounded slot before creating a native lease.
    // RefCell makes the thread confinement explicit and rejects reentrant
    // capture before the adapter accepts a buffer.
    let Ok(mut latest) = callback_data.latest_frame.try_borrow_mut() else {
        tracing::error!("render_buffer_callback: reentrant latest-frame capture");
        return Err(WpeVfuncError::ReentrantFrameCapture);
    };

    let captured = match &callback_data.frame_transport {
        WpeFrameTransport::SoftwarePixels => capture_pixels(
            wpe_view,
            buffer,
            width,
            height,
            &callback_data.dmabuf_pixel_import,
        )
        .map_err(|err| FrameDropReason::CaptureFailed {
            detail: err.to_string(),
        }),
        WpeFrameTransport::DmaBuf(formats) => match capture_dmabuf(
            wpe_view,
            buffer,
            width,
            height,
            formats,
            &callback_data.dmabuf_pixel_import,
        ) {
            Some(frame) => Ok(frame),
            None => {
                // This remains one representation for this frame. The fallback is
                // local to an unexportable native buffer, not a second parallel
                // capture stream.
                tracing::debug!(
                    "render_buffer_callback: DMA-BUF unsupported by consumer or unavailable; using one software frame"
                );
                capture_pixels(
                    wpe_view,
                    buffer,
                    width,
                    height,
                    &callback_data.dmabuf_pixel_import,
                )
                .map_err(|err| FrameDropReason::CaptureFailed {
                    detail: format!("DMA-BUF unavailable and software fallback failed: {err}"),
                })
            }
        },
    };

    match captured {
        Ok(frame) => {
            if let Ok(mut notice) = callback_data.failure_notice.try_borrow_mut() {
                notice.record_success();
            }
            *latest = Some(frame);
            callback_data.wake.notify();
        }
        Err(reason) => {
            drop(latest);
            accept_and_drop_unimportable_frame(wpe_view, buffer, callback_data, reason);
        }
    }
    Ok(())
}

/// Capture a DMA-BUF frame from WPE's `render-buffer` callback.
///
/// # Safety
/// `wpe_view` and `buffer` must be live GObject instances valid on the WPE
/// reactor thread for the duration of this callback.
unsafe fn capture_dmabuf(
    wpe_view: *mut sys::WPEView,
    buffer: *mut sys::WPEBuffer,
    width: u32,
    height: u32,
    formats: &neomacs_display_protocol::DmaBufImportFormats,
    dmabuf_pixel_import: &Rc<RefCell<DmaBufPixelImportCapability>>,
) -> Option<CapturedFrame> {
    // SAFETY: `capture_dmabuf`'s caller passed the live `WPEBuffer` from WPE's
    // render-buffer callback on the reactor thread.
    let dmabuf_info = unsafe { buffer_dmabuf_info(buffer)? };
    if !formats.contains(neomacs_display_protocol::DmaBufFormat {
        fourcc: dmabuf_info.fourcc,
        modifier: dmabuf_info.modifier,
    }) {
        return None;
    }
    tracing::debug!("render_buffer_callback: capturing DMA-BUF {width}x{height}");

    let mut planes = Vec::with_capacity(dmabuf_info.planes.len());
    for plane in &dmabuf_info.planes {
        let duped_fd = libc::dup(plane.fd);
        if duped_fd < 0 {
            tracing::warn!("render_buffer_callback: failed to duplicate DMA-BUF plane");
            return None;
        }
        planes.push(DmaBufPlaneData {
            // SAFETY: `dup` returned a fresh descriptor whose ownership is
            // transferred exactly once into `OwnedFd`.
            fd: OwnedFd::from_raw_fd(duped_fd),
            stride: plane.stride,
            offset: plane.offset,
        });
    }

    // WPE 2.52 moved the fence accessors from WPEBufferDMABuf onto the base
    // WPEBuffer type.
    let api = sys::loaded_api();
    let rendering_fence = match &api.buffer_formats {
        WpeBufferFormatsApi::V2_50 {
            buffer_dma_buf_get_rendering_fence,
            ..
        } => {
            let dma_buf = buffer.cast::<sys::WPEBufferDMABuf>();
            buffer_dma_buf_get_rendering_fence(dma_buf)
        }
        WpeBufferFormatsApi::V2_52 {
            buffer_get_rendering_fence,
            ..
        } => buffer_get_rendering_fence(buffer),
    };
    let rendering_fence = if rendering_fence < 0 {
        None
    } else {
        let duplicate = libc::dup(rendering_fence);
        if duplicate < 0 {
            tracing::warn!("render_buffer_callback: failed to duplicate rendering fence");
            return None;
        }
        // SAFETY: `dup` returned a fresh descriptor owned by this frame.
        Some(OwnedFd::from_raw_fd(duplicate))
    };

    Some(CapturedFrame::DmaBuf(DmaBufData {
        planes,
        rendering_fence,
        fourcc: dmabuf_info.fourcc,
        modifier: dmabuf_info.modifier,
        width: dmabuf_info.width,
        height: dmabuf_info.height,
        // Retain only after every fallible operation. From this point the
        // custom view has accepted the buffer and must acknowledge it once.
        lease: NativeWpeBufferLease::retain(wpe_view, buffer, Rc::clone(dmabuf_pixel_import)),
    }))
}

unsafe fn capture_pixels(
    wpe_view: *mut sys::WPEView,
    buffer: *mut sys::WPEBuffer,
    width: u32,
    height: u32,
    dmabuf_pixel_import: &Rc<RefCell<DmaBufPixelImportCapability>>,
) -> Result<CapturedFrame, SoftwarePixelImportError> {
    tracing::trace!("render_buffer_callback: capturing software pixels");

    let borrowed_buffer = BorrowedWpeBuffer::from_render_callback(buffer);
    let imported = match borrowed_buffer.import_pixels(width, height, dmabuf_pixel_import) {
        Ok(imported) => imported,
        Err(error) => {
            tracing::debug!("render_buffer_callback: pixel import failed: {error}");
            return Err(error);
        }
    };
    tracing::debug!(
        "render_buffer_callback: pixel data size={}, {}x{}, stride={} (min={})",
        imported.bytes.len(),
        width,
        height,
        imported.layout.stride(),
        width as usize * SOFTWARE_PIXEL_BYTES_PER_PIXEL
    );

    // Cairo ARGB32 / XRGB8888 format: bytes in memory [B, G, R, A/X] on little-endian.
    // Target: BGRA for wgpu Bgra8UnormSrgb — same byte order, just force alpha=255.
    let pixels_with_alpha = imported.into_bgra_opaque();

    Ok(CapturedFrame::Pixels(RawFrameData {
        pixels: pixels_with_alpha,
        width,
        height,
        // Retain only after the owned copy and all validation are complete.
        _lease: NativeWpeBufferLease::retain(wpe_view, buffer, Rc::clone(dmabuf_pixel_import)),
    }))
}

/// FFI callback for decide-policy signal from WebKitWebView
/// Handles new window requests (target="_blank", window.open(), etc.)
///
/// Thin panic-containment shim over [`decide_policy_callback_impl`]; see
/// [`guard_wpe_callback`].
unsafe extern "C" fn decide_policy_callback(
    web_view: *mut sys::WebKitWebView,
    decision: *mut sys::WebKitPolicyDecision,
    decision_type: u32,
    user_data: *mut libc::c_void,
) -> i32 {
    // Conservative neutral value on panic is `0` (GLib FALSE). `decide-policy`
    // returns a gboolean: TRUE stops signal emission and asserts that this
    // handler fully resolved the WebKitPolicyDecision (via use/ignore/download),
    // while FALSE lets WebKit's built-in default handler resolve it. A panic can
    // interrupt us before we call any decision method, so returning TRUE would
    // leave the decision unresolved and stall the load; returning FALSE hands it
    // to WebKit's default handler, which resolves deterministically. That is the
    // conservative outcome, it matches what this callback already returns for the
    // cases it declines to special-case (null decision, plain navigation,
    // resource responses, unknown decision types), and — because neomacs wires no
    // `create` signal — it cannot spawn an uncontrolled new WebKitWebView.
    guard_wpe_callback("decide_policy_callback", 0, || unsafe {
        decide_policy_callback_impl(web_view, decision, decision_type, user_data)
    })
}

unsafe fn decide_policy_callback_impl(
    _web_view: *mut sys::WebKitWebView,
    decision: *mut sys::WebKitPolicyDecision,
    decision_type: u32,
    user_data: *mut libc::c_void,
) -> i32 {
    // Policy decision type constants
    const WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION: u32 = 0;
    const WEBKIT_POLICY_DECISION_TYPE_NEW_WINDOW_ACTION: u32 = 1;
    const WEBKIT_POLICY_DECISION_TYPE_RESPONSE: u32 = 2;

    if user_data.is_null() || decision.is_null() {
        return 0; // FALSE - let WebKit handle it
    }

    let api = sys::loaded_api();
    let callback_data = &*(user_data as *const BufferCallbackData);

    match decision_type {
        WEBKIT_POLICY_DECISION_TYPE_NEW_WINDOW_ACTION => {
            // Cast to WebKitNavigationPolicyDecision
            let nav_decision = decision as *mut sys::WebKitNavigationPolicyDecision;

            // Get the navigation action
            let nav_action =
                (api.webkit_navigation_policy_decision_get_navigation_action)(nav_decision);
            if nav_action.is_null() {
                tracing::warn!("decide_policy_callback: null navigation action");
                (api.webkit_policy_decision_ignore)(decision);
                return 1; // TRUE - we handled it
            }

            // Get the request URL
            let request = (api.webkit_navigation_action_get_request)(nav_action);
            let url = if !request.is_null() {
                let uri_ptr = (api.webkit_uri_request_get_uri)(request);
                if !uri_ptr.is_null() {
                    CStr::from_ptr(uri_ptr).to_string_lossy().into_owned()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            tracing::info!(
                view_id = callback_data.view_id,
                "ignoring page-requested new window for {url:?}"
            );
            (api.webkit_policy_decision_ignore)(decision);
            1 // TRUE - we handled it (by ignoring)
        }

        WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION => {
            // Normal navigation - let WebKit handle it
            0 // FALSE
        }

        WEBKIT_POLICY_DECISION_TYPE_RESPONSE => {
            // Resource response - let WebKit handle it
            0 // FALSE
        }

        _ => {
            // Unknown type - let WebKit handle it
            0 // FALSE
        }
    }
}

#[cfg(test)]
#[path = "view/tests/guard_test.rs"]
mod guard_tests;

#[cfg(test)]
#[path = "view/tests/software_pixel_test.rs"]
mod software_pixel_tests;

#[cfg(test)]
#[path = "view/tests/transport_test.rs"]
mod transport_tests;

#[cfg(test)]
#[path = "view/tests/drop_teardown_test.rs"]
mod drop_teardown_tests;

#[cfg(test)]
#[path = "view/tests/render_buffer_gerror_test.rs"]
mod render_buffer_gerror_tests;
