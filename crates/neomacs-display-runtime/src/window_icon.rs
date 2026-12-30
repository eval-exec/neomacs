//! Winit window icon utilities.
//!
//! Uses the project SVG icon (`assets/window-icon.svg`) and rasterizes it at
//! runtime for platform window APIs that require RGBA pixel buffers.

use std::collections::HashMap;

use winit::icon::Icon;
use winit::window::Window;

const WINDOW_ICON_SVG: &[u8] = include_bytes!("../assets/window-icon.svg");
const WINDOW_ICON_SIZE: u32 = 256;

#[derive(Clone)]
pub(crate) struct RasterizedWindowIcon {
    width: u32,
    height: u32,
    /// Premultiplied RGBA, matching tiny-skia's native output.
    premultiplied_rgba: Vec<u8>,
}

impl RasterizedWindowIcon {
    #[cfg(target_os = "linux")]
    pub(crate) const fn width(&self) -> u32 {
        self.width
    }

    #[cfg(target_os = "linux")]
    pub(crate) const fn height(&self) -> u32 {
        self.height
    }

    fn to_winit_icon(&self) -> Option<Icon> {
        // Winit's cross-platform icon API expects straight-alpha RGBA.
        winit::icon::RgbaIcon::new(self.straight_rgba(), self.width, self.height)
            .ok()
            .map(Into::into)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn to_wayland_argb8888(&self) -> Vec<u8> {
        self.premultiplied_rgba
            .chunks_exact(4)
            .map(|pixel| {
                let [red, green, blue, alpha] = pixel else {
                    unreachable!("chunks_exact always yields four bytes")
                };
                u32::from(*alpha) << 24
                    | u32::from(*red) << 16
                    | u32::from(*green) << 8
                    | u32::from(*blue)
            })
            .flat_map(u32::to_ne_bytes)
            .collect()
    }
}

fn decode_svg_icon(data: &[u8], size: u32) -> Option<RasterizedWindowIcon> {
    let opts = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(data, &opts).ok()?;
    let svg_size = tree.size();
    let svg_w = svg_size.width();
    let svg_h = svg_size.height();
    if svg_w <= 0.0 || svg_h <= 0.0 || size == 0 {
        return None;
    }

    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)?;
    let scale_x = size as f32 / svg_w;
    let scale_y = size as f32 / svg_h;
    let transform = resvg::tiny_skia::Transform::from_scale(scale_x, scale_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Some(RasterizedWindowIcon {
        width: size,
        height: size,
        premultiplied_rgba: pixmap.take(),
    })
}

pub(crate) fn load_window_icon() -> Option<RasterizedWindowIcon> {
    decode_svg_icon(WINDOW_ICON_SVG, WINDOW_ICON_SIZE)
}

use neovm_core::emacs_core::WindowsStandardIcon;

const ICON_MAX_EDGE: u32 = 512;
const ICON_MAX_SOURCE_EDGE: u32 = 16_384;
const ICON_MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// A Lisp `icon-type` update for one frame. Key `0` is the primary window.
#[derive(Clone, Debug)]
pub(crate) enum FrameIconUpdate {
    Default,
    File(String),
    WindowsStandard(WindowsStandardIcon),
}

#[derive(Clone)]
enum IconOverride {
    Custom(RasterizedWindowIcon),
    WindowsStandard(WindowsStandardIcon),
    #[cfg(windows)]
    WindowsFile(String),
}

/// Decode a user icon file. `None` means the bytes are not an image the
/// window can show; the caller keeps the previous pixels. PNG, JPEG, GIF,
/// WEBP, ICO, BMP, and TIFF come from the `image` crate. SVG uses resvg.
/// XPM uses `neomacs_renderer_wgpu::xpm`. XBM is GNU's `XReadBitmapFile`
/// fallback.
pub(crate) fn decode_icon_bytes(data: &[u8]) -> Option<RasterizedWindowIcon> {
    if looks_like_svg(data) {
        return decode_user_svg(data);
    }
    decode_raster(data)
        .or_else(|| decode_xpm(data))
        .or_else(|| decode_xbm(data))
}

pub(crate) fn decode_icon_file(path: &str) -> Option<RasterizedWindowIcon> {
    let bytes = std::fs::read(path).ok()?;
    decode_icon_bytes(&bytes)
}

fn looks_like_svg(data: &[u8]) -> bool {
    let head = &data[..data.len().min(256)];
    String::from_utf8_lossy(head)
        .to_ascii_lowercase()
        .contains("<svg")
}

fn decode_user_svg(data: &[u8]) -> Option<RasterizedWindowIcon> {
    let tree = resvg::usvg::Tree::from_data(data, &resvg::usvg::Options::default()).ok()?;
    let svg_w = tree.size().width();
    let svg_h = tree.size().height();
    if svg_w <= 0.0 || svg_h <= 0.0 {
        return None;
    }
    let scale = (ICON_MAX_EDGE as f32 / svg_w.max(svg_h)).min(1.0);
    let width = (svg_w * scale).round().max(1.0) as u32;
    let height = (svg_h * scale).round().max(1.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)?;
    let transform =
        resvg::tiny_skia::Transform::from_scale(width as f32 / svg_w, height as f32 / svg_h);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(RasterizedWindowIcon {
        width,
        height,
        premultiplied_rgba: pixmap.take(),
    })
}

fn finalize_straight_rgba(rgba: image::RgbaImage) -> Option<RasterizedWindowIcon> {
    let (source_w, source_h) = rgba.dimensions();
    if source_w == 0 || source_h == 0 {
        return None;
    }
    let long = source_w.max(source_h);
    let rgba = if long > ICON_MAX_EDGE {
        let scale = ICON_MAX_EDGE as f32 / long as f32;
        let width = (source_w as f32 * scale).round().max(1.0) as u32;
        let height = (source_h as f32 * scale).round().max(1.0) as u32;
        image::imageops::resize(&rgba, width, height, image::imageops::FilterType::Triangle)
    } else {
        rgba
    };
    let (width, height) = rgba.dimensions();
    let mut pixels = rgba.into_raw();
    premultiply(&mut pixels);
    Some(RasterizedWindowIcon {
        width,
        height,
        premultiplied_rgba: pixels,
    })
}

fn decode_raster(data: &[u8]) -> Option<RasterizedWindowIcon> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(ICON_MAX_SOURCE_EDGE);
    limits.max_image_height = Some(ICON_MAX_SOURCE_EDGE);
    limits.max_alloc = Some(ICON_MAX_DECODE_ALLOC);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    finalize_straight_rgba(image.to_rgba8())
}

fn decode_xpm(data: &[u8]) -> Option<RasterizedWindowIcon> {
    let (width, height, straight_rgba) =
        neomacs_renderer_wgpu::xpm::decode_xpm_data(data, [0, 0, 0])?;
    let image = image::RgbaImage::from_raw(width, height, straight_rgba)?;
    finalize_straight_rgba(image)
}

fn decode_xbm(data: &[u8]) -> Option<RasterizedWindowIcon> {
    // Reuse the single hardened XBM decoder shared with `insert-image`:
    // bit 1 = opaque black foreground, bit 0 = opaque white background.
    let (width, height, straight_rgba) =
        neomacs_renderer_wgpu::xbm::decode_xbm_data(data, [0, 0, 0, 255], [255, 255, 255, 255])?;
    let image = image::RgbaImage::from_raw(width, height, straight_rgba)?;
    finalize_straight_rgba(image)
}

fn premultiply(rgba: &mut [u8]) {
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        if alpha < 255 {
            pixel[0] = ((u16::from(pixel[0]) * alpha) / 255) as u8;
            pixel[1] = ((u16::from(pixel[1]) * alpha) / 255) as u8;
            pixel[2] = ((u16::from(pixel[2]) * alpha) / 255) as u8;
        }
    }
}

/// Owns decoded icon pixels and any display-scoped native icon protocol.
///
/// Keeping this beside the render application's display lifetime avoids
/// reconnecting for child frames and makes teardown order explicit.
///
/// Frame key `0` is the primary window (`FrameRef::Primary`). A later default
/// apply consults `overrides`, so a user icon that arrived before the native
/// window existed is not replaced by the SVG.
pub(crate) struct WindowIconService {
    default_icon: Option<RasterizedWindowIcon>,
    overrides: HashMap<u64, IconOverride>,
    /// The file each title bar shows, kept for windows not created yet.
    #[cfg(target_os = "macos")]
    represented_files: HashMap<u64, String>,
    #[cfg(target_os = "linux")]
    wayland: crate::wayland_toplevel_icon::WaylandToplevelIconService,
    /// `LoadImageW` handles this service owns. System `LoadIconW` icons are
    /// shared and are not stored here.
    #[cfg(windows)]
    owned_icons: HashMap<u64, isize>,
}

impl WindowIconService {
    pub(crate) fn new() -> Self {
        let default_icon = load_window_icon();
        if default_icon.is_none() {
            tracing::warn!("Failed to decode window icon SVG");
        }
        Self {
            default_icon,
            overrides: HashMap::new(),
            #[cfg(target_os = "macos")]
            represented_files: HashMap::new(),
            #[cfg(target_os = "linux")]
            wayland: crate::wayland_toplevel_icon::WaylandToplevelIconService::new(),
            #[cfg(windows)]
            owned_icons: HashMap::new(),
        }
    }

    /// Remember `update` for `frame_id`. A file that does not decode leaves
    /// the previous choice in place, matching X11's "keep the old pixmap"
    /// path. Windows file loads are checked by the host before this runs.
    pub(crate) fn set_frame_icon(&mut self, frame_id: u64, update: FrameIconUpdate) {
        match update {
            FrameIconUpdate::Default => {
                self.overrides.remove(&frame_id);
            }
            FrameIconUpdate::File(path) => {
                #[cfg(windows)]
                {
                    self.overrides
                        .insert(frame_id, IconOverride::WindowsFile(path));
                }
                #[cfg(not(windows))]
                if let Some(icon) = decode_icon_file(&path) {
                    self.overrides.insert(frame_id, IconOverride::Custom(icon));
                }
            }
            FrameIconUpdate::WindowsStandard(standard) => {
                self.overrides
                    .insert(frame_id, IconOverride::WindowsStandard(standard));
            }
        }
    }

    /// Drop a destroyed frame's override and any file icon this service owns.
    pub(crate) fn forget_frame(&mut self, frame_id: u64) {
        self.overrides.remove(&frame_id);
        #[cfg(target_os = "macos")]
        self.represented_files.remove(&frame_id);
        self.destroy_owned(frame_id);
    }

    /// Show the icon of FILE in the title bar of FRAME_ID. Without WINDOW, the
    /// frame's window gets it when it is created.
    #[cfg(target_os = "macos")]
    pub(crate) fn set_represented_file(
        &mut self,
        frame_id: u64,
        file: String,
        window: Option<&dyn Window>,
    ) {
        if let Some(window) = window {
            install_represented_file(window, &file);
        }
        self.represented_files.insert(frame_id, file);
    }

    /// Apply the icon currently chosen for `frame_id`.
    ///
    /// `display` is `Some` on the create path, which may open the Wayland
    /// icon protocol. A later update passes `None` and reuses that connection.
    pub(crate) fn apply(
        &mut self,
        frame_id: u64,
        window: &dyn Window,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] display: Option<
            winit::event_loop::OwnedDisplayHandle,
        >,
    ) {
        #[cfg(target_os = "macos")]
        if let Some(file) = self.represented_files.get(&frame_id) {
            install_represented_file(window, file);
        }
        match self.overrides.get(&frame_id).cloned() {
            None => {
                if let Some(icon) = self.default_icon.clone() {
                    self.install_pixels(frame_id, window, display, &icon, true);
                }
            }
            Some(IconOverride::Custom(icon)) => {
                self.install_pixels(frame_id, window, display, &icon, false);
            }
            Some(IconOverride::WindowsStandard(standard)) => {
                self.install_standard(frame_id, window, display, standard);
            }
            #[cfg(windows)]
            Some(IconOverride::WindowsFile(path)) => {
                self.install_file(frame_id, window, &path);
            }
        }
    }

    pub(crate) fn shutdown(&mut self) {
        self.release_owned_icons();
        #[cfg(target_os = "linux")]
        self.wayland.shutdown();
    }

    fn install_pixels(
        &mut self,
        frame_id: u64,
        window: &dyn Window,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] display: Option<
            winit::event_loop::OwnedDisplayHandle,
        >,
        icon: &RasterizedWindowIcon,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] is_default: bool,
    ) {
        if let Some(winit_icon) = icon.to_winit_icon() {
            window.set_window_icon(Some(winit_icon));
        }

        #[cfg(target_os = "linux")]
        {
            use crate::wayland_toplevel_icon::WaylandIconSource;
            let source = if is_default {
                WaylandIconSource::Default(icon)
            } else {
                WaylandIconSource::Custom(icon)
            };
            let result = match display {
                Some(display) => self.wayland.apply(window, display, source),
                None => self.wayland.apply_current(window, source),
            };
            if let Err(error) = result {
                tracing::warn!(%error, "failed to set native Wayland toplevel icon");
            }
        }

        #[cfg(target_os = "macos")]
        apply_macos_miniwindow(window, Some(icon));

        self.destroy_owned(frame_id);
    }

    fn install_standard(
        &mut self,
        frame_id: u64,
        window: &dyn Window,
        #[cfg_attr(windows, allow(unused_variables))] display: Option<
            winit::event_loop::OwnedDisplayHandle,
        >,
        standard: WindowsStandardIcon,
    ) {
        #[cfg(windows)]
        {
            if let Some(hwnd) = win32::hwnd(window)
                && let Some(icon) = win32::load_standard(standard)
            {
                win32::post_both(hwnd, icon);
                self.destroy_owned(frame_id);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = standard;
            if let Some(icon) = self.default_icon.clone() {
                self.install_pixels(frame_id, window, display, &icon, true);
            }
        }
    }

    #[cfg(windows)]
    fn install_file(&mut self, frame_id: u64, window: &dyn Window, path: &str) {
        let Some(hwnd) = win32::hwnd(window) else {
            return;
        };
        let Some(handle) = win32::load_file(path) else {
            return;
        };
        win32::post_both(hwnd, handle);
        self.destroy_owned(frame_id);
        self.owned_icons.insert(frame_id, handle);
    }

    fn destroy_owned(&mut self, frame_id: u64) {
        #[cfg(windows)]
        if let Some(handle) = self.owned_icons.remove(&frame_id) {
            win32::destroy(handle);
        }
        #[cfg(not(windows))]
        {
            let _ = frame_id;
        }
    }

    fn release_owned_icons(&mut self) {
        #[cfg(windows)]
        {
            for (_, handle) in self.owned_icons.drain() {
                win32::destroy(handle);
            }
        }
    }
}

impl Drop for WindowIconService {
    fn drop(&mut self) {
        self.release_owned_icons();
    }
}

#[cfg(windows)]
pub(crate) fn windows_icon_file_loads(path: &str) -> bool {
    win32::load_file(path).is_some_and(|handle| {
        win32::destroy(handle);
        true
    })
}

#[cfg(windows)]
mod win32 {
    use super::Window;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, ICON_BIG, ICON_SMALL, IDI_APPLICATION, IDI_ASTERISK, IDI_EXCLAMATION,
        IDI_HAND, IDI_QUESTION, IDI_WINLOGO, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE,
        LoadIconW, LoadImageW, PostMessageW, WM_SETICON,
    };

    pub(super) fn hwnd(window: &dyn Window) -> Option<HWND> {
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return None;
        };
        Some(win32.hwnd.get() as HWND)
    }

    pub(super) fn load_file(path: &str) -> Option<isize> {
        let wide: Vec<u16> = OsStr::new(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path. `LoadImageW` with
        // `LR_LOADFROMFILE` copies the icon; a non-null return is an owned
        // `HICON` the caller must `DestroyIcon`.
        let handle = unsafe {
            LoadImageW(
                std::ptr::null_mut(),
                wide.as_ptr(),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            )
        };
        if handle.is_null() {
            None
        } else {
            Some(handle as isize)
        }
    }

    pub(super) fn load_standard(standard: super::WindowsStandardIcon) -> Option<isize> {
        let name = match standard {
            super::WindowsStandardIcon::Application => IDI_APPLICATION,
            super::WindowsStandardIcon::Hand => IDI_HAND,
            super::WindowsStandardIcon::Question => IDI_QUESTION,
            super::WindowsStandardIcon::Exclamation => IDI_EXCLAMATION,
            super::WindowsStandardIcon::Asterisk => IDI_ASTERISK,
            super::WindowsStandardIcon::Winlogo => IDI_WINLOGO,
        };
        // SAFETY: the IDs above are the system icon constants `LoadIconW`
        // documents. The returned icon is shared; the caller must not
        // `DestroyIcon` it.
        let icon = unsafe { LoadIconW(std::ptr::null_mut(), name) };
        if icon.is_null() {
            None
        } else {
            Some(icon as isize)
        }
    }

    pub(super) fn post_both(hwnd: HWND, icon: isize) {
        // SAFETY: `hwnd` came from the live winit window in this call. `icon`
        // is either a system icon or an owned `HICON` that stays alive until
        // a later `destroy` of a file icon. `WM_SETICON` copies the reference.
        unsafe {
            PostMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
            PostMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
        }
    }

    pub(super) fn destroy(handle: isize) {
        // SAFETY: `handle` was stored from `load_file` and has not been
        // destroyed. System icons are never passed here.
        unsafe {
            DestroyIcon(handle as *mut std::ffi::c_void);
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_miniwindow(window: &dyn Window, icon: Option<&RasterizedWindowIcon>) {
    use objc2::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(native) = macos_ns_window(window, mtm) else {
        return;
    };
    match icon.and_then(|icon| macos_nsimage(icon, mtm)) {
        Some(image) => native.setMiniwindowImage(Some(&image)),
        None => native.setMiniwindowImage(None),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_ns_view(
    window: &dyn Window,
    _mtm: objc2::MainThreadMarker,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSView>> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: the borrowed winit handle guarantees a live `NSView` on the main thread.
    unsafe { objc2::rc::Retained::retain(handle.ns_view.as_ptr().cast()) }
}

#[cfg(target_os = "macos")]
pub(crate) fn macos_ns_window(
    window: &dyn Window,
    mtm: objc2::MainThreadMarker,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSWindow>> {
    macos_ns_view(window, mtm)?.window()
}

/// GNU `ns_set_represented_filename` (`src/nsfns.m:471`): AppKit draws the
/// file's icon beside the title and offers its folders in a menu.
#[cfg(target_os = "macos")]
fn install_represented_file(window: &dyn Window, file: &str) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let Some(ns_window) = macos_ns_window(window, mtm) else {
        return;
    };
    let file = represented_file(file);
    if !std::path::Path::new(file).exists() {
        // AppKit keeps the previous icon for a name that does not exist.
        ns_window.setRepresentedFilename(objc2_foundation::ns_string!(""));
    }
    ns_window.setRepresentedFilename(&objc2_foundation::NSString::from_str(file));
}

/// Interpret the result of `NSURL::getResourceValue_forKey_error` for
/// `NSURLIsUbiquitousItemKey`, matching GNU's bug#38618 guard
/// (`src/nsfns.m:499-504`), where `isUbiquitousItem` starts as `YES` so a
/// failed query treats the file as ubiquitous and hides the proxy icon.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn is_ubiquitous_from_query(read_ok: bool, resource_bool: Option<bool>) -> bool {
    if !read_ok {
        return true;
    }
    resource_bool.unwrap_or(false)
}

/// FILE, or no file at all for one in iCloud: GNU leaves those out because
/// macOS leaks Mach ports for them (bug#38618).
#[cfg(target_os = "macos")]
fn represented_file(file: &str) -> &str {
    use objc2_foundation::{NSNumber, NSString, NSURL, NSURLIsUbiquitousItemKey};

    if file.is_empty() {
        return file;
    }
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(file), false);
    let mut value = None;
    // SAFETY: the key names a boolean resource, checked by the downcast below.
    let read = unsafe { url.getResourceValue_forKey_error(&mut value, NSURLIsUbiquitousItemKey) };
    let resource_bool = value
        .and_then(|value| value.downcast::<NSNumber>().ok())
        .map(|value| value.as_bool());
    if is_ubiquitous_from_query(read.is_ok(), resource_bool) {
        ""
    } else {
        file
    }
}

#[cfg(target_os = "macos")]
fn macos_nsimage(
    icon: &RasterizedWindowIcon,
    mtm: objc2::MainThreadMarker,
) -> Option<objc2::rc::Retained<objc2_app_kit::NSImage>> {
    use objc2_app_kit::{NSBitmapFormat, NSBitmapImageRep, NSCalibratedRGBColorSpace, NSImage};
    use objc2_core_foundation::CGSize;

    let straight = icon.straight_rgba();
    let expected = (icon.width as usize)
        .checked_mul(icon.height as usize)?
        .checked_mul(4)?;
    if straight.len() != expected {
        return None;
    }
    let bytes_per_row = (icon.width as isize).checked_mul(4)?;
    // SAFETY: a null plane pointer asks AppKit to allocate the bitmap. The
    // buffer length is `bytes_per_row * height`, which equals `expected`.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bitmapFormat_bytesPerRow_bitsPerPixel(
            mtm.alloc::<NSBitmapImageRep>(),
            std::ptr::null_mut(),
            icon.width as isize,
            icon.height as isize,
            8,
            4,
            true,
            false,
            NSCalibratedRGBColorSpace,
            NSBitmapFormat::empty(),
            bytes_per_row,
            32,
        )?
    };
    let dst = rep.bitmapData();
    if dst.is_null() {
        return None;
    }
    // SAFETY: `rep` owns `expected` writable bytes, checked above.
    unsafe {
        std::ptr::copy_nonoverlapping(straight.as_ptr(), dst, expected);
    }
    let point_size = CGSize::new(f64::from(icon.width), f64::from(icon.height));
    rep.setSize(point_size);
    let image = NSImage::initWithSize(mtm.alloc::<NSImage>(), point_size);
    image.addRepresentation(&rep);
    Some(image)
}

impl RasterizedWindowIcon {
    fn straight_rgba(&self) -> Vec<u8> {
        let mut rgba = self.premultiplied_rgba.clone();
        for px in rgba.chunks_exact_mut(4) {
            let alpha = px[3] as f32 / 255.0;
            if alpha > 0.0 && alpha < 1.0 {
                px[0] = (px[0] as f32 / alpha).min(255.0) as u8;
                px[1] = (px[1] as f32 / alpha).min(255.0) as u8;
                px[2] = (px[2] as f32 / alpha).min(255.0) as u8;
            }
        }
        rgba
    }
}

#[cfg(test)]
mod decode_tests {
    use super::*;

    #[test]
    fn png_bytes_decode_to_premultiplied_pixels() {
        let mut rgba = image::RgbaImage::new(2, 2);
        rgba.put_pixel(0, 0, image::Rgba([10, 20, 30, 255]));
        rgba.put_pixel(1, 0, image::Rgba([255, 0, 0, 128]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(rgba)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("encode png");
        let icon = decode_icon_bytes(&bytes).expect("png");
        assert_eq!((icon.width, icon.height), (2, 2));
        assert_eq!(&icon.premultiplied_rgba[0..4], &[10, 20, 30, 255]);
        assert_eq!(&icon.premultiplied_rgba[4..8], &[128, 0, 0, 128]);
    }

    #[test]
    fn non_image_bytes_are_not_an_icon() {
        assert!(decode_icon_bytes(b"not an image\n").is_none());
    }

    #[test]
    fn xbm_bit_one_is_opaque_black() {
        let xbm =
            b"#define ok_width 1\n#define ok_height 1\nstatic unsigned char ok_bits[] = { 0x01 };";
        let icon = decode_icon_bytes(xbm).expect("xbm");
        assert_eq!((icon.width, icon.height), (1, 1));
        assert_eq!(icon.premultiplied_rgba, vec![0, 0, 0, 255]);
    }

    #[test]
    fn xpm_bytes_decode_to_premultiplied_pixels() {
        let xpm = br##"/* XPM */
static char * dot_xpm[] = {
"2 1 2 1",
"a c #ff0000",
"b c #0000ff",
"ab"};
"##;
        let icon = decode_icon_bytes(xpm).expect("xpm");
        assert_eq!((icon.width, icon.height), (2, 1));
        assert_eq!(&icon.premultiplied_rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&icon.premultiplied_rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn huge_header_xpm3_xpm2_xbm_and_png_return_none_without_aborting() {
        let mut xpm3 = String::from(
            "/* XPM */\nstatic char * evil[] = {\n\"4294967295 16384 1 1\",\n\". c #ff0000\",\n",
        );
        for _ in 0..16384 {
            xpm3.push_str("\".\",\n");
        }
        xpm3.push_str("};\n");
        assert!(decode_icon_bytes(xpm3.as_bytes()).is_none());

        let mut xpm2 = String::from("! XPM2\n4294967295 64 1 1\n. c #ff0000\n");
        for _ in 0..64 {
            xpm2.push_str(".\n");
        }
        assert!(decode_icon_bytes(xpm2.as_bytes()).is_none());

        let huge_xbm = b"#define bad_width 4294967295\n#define bad_height 16384\nstatic unsigned char bad_bits[] = { 0x01 };\n";
        assert!(decode_icon_bytes(huge_xbm).is_none());

        // Minimal PNG signature + IHDR claiming 100000x100000 must be rejected
        // cleanly by image::Limits before allocating.
        let mut huge_png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, // signature
            0x00, 0x00, 0x00, 0x0d, // IHDR len = 13
            b'I', b'H', b'D', b'R',
        ];
        huge_png.extend_from_slice(&100_000u32.to_be_bytes());
        huge_png.extend_from_slice(&100_000u32.to_be_bytes());
        huge_png.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        huge_png.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC
        assert!(decode_icon_bytes(&huge_png).is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn a_missing_file_keeps_the_previous_override() {
        let mut service = WindowIconService::new();
        let existing = RasterizedWindowIcon {
            width: 1,
            height: 1,
            premultiplied_rgba: vec![255, 0, 0, 255],
        };
        service
            .overrides
            .insert(7, IconOverride::Custom(existing.clone()));
        service.set_frame_icon(7, FrameIconUpdate::File("/no/such/icon.xpm".to_owned()));
        assert!(matches!(
            service.overrides.get(&7),
            Some(IconOverride::Custom(icon))
                if icon.width == existing.width && icon.premultiplied_rgba == existing.premultiplied_rgba
        ));
    }

    #[test]
    fn failed_icloud_ubiquity_query_treats_file_as_ubiquitous() {
        assert!(is_ubiquitous_from_query(false, None));
        assert!(is_ubiquitous_from_query(false, Some(false)));
        assert!(is_ubiquitous_from_query(true, Some(true)));
        assert!(!is_ubiquitous_from_query(true, Some(false)));
        assert!(!is_ubiquitous_from_query(true, None));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "tests/window_icon_test.rs"]
mod tests;
