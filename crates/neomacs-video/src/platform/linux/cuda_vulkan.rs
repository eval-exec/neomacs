//! Runtime-probed native NVIDIA CUDA-to-Vulkan external memory (`OPAQUE_FD`)
//! video interop.
//!
//! On Linux NVIDIA systems where GStreamer's `nvcodec` decoders output
//! `video/x-raw(memory:CUDAMemory)` (native `NV12` / `P010_10LE` or packed
//! `RGBA` / `BGRA`), this module transfers decoded frames directly in VRAM from
//! CUDA device memory into Vulkan optimal-tiled `VkImage`s allocated on the
//! renderer's own `wgpu` Vulkan device and shared via `VK_KHR_external_memory_fd`
//! (`OPAQUE_FD`) + `cuImportExternalMemory`.
//!
//! Design properties:
//! - **Zero compile-time C dependencies and zero Cargo feature flags:**
//!   `libcuda.so.1` and `libgstcuda-1.0.so.0` are loaded lazily via `dlopen`
//!   only when the active Vulkan physical device is NVIDIA (`0x10de`), exposes
//!   `VK_KHR_external_memory_fd`, and matches a live CUDA GPU by 16-byte
//!   `VkPhysicalDeviceIDProperties::device_uuid == cuDeviceGetUuid`.
//! - **No OpenGL, EGL, GBM, or RGB conversion:** native `NV12` and 10-bit
//!   `P010` planes stay bi-planar into Neomacs's GPU color-conversion shader.
//! - **Strict Vulkan external ownership (`VK_QUEUE_FAMILY_EXTERNAL`):**
//!   newly allocated plane images transition once from `UNDEFINED` to `GENERAL`
//!   and release to `VK_QUEUE_FAMILY_EXTERNAL`; every frame acquires into
//!   `SHADER_READ_ONLY_OPTIMAL` and releases back to `GENERAL` on retirement.
//! - **Safe teardown across threads:** each CUDA mapping holds an owning
//!   `GObject` reference to `GstCudaContext` so the CUDA context outlives every
//!   imported external memory handle even if the GStreamer pipeline closes first.

#![allow(clippy::field_reassign_with_default)]

use std::ffi::{CStr, c_int, c_uint, c_void};
use std::num::NonZeroU64;
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ash::vk;
use gstreamer as gst;
use gstreamer::glib::translate::ToGlibPtr;
use gstreamer_video as gst_video;

use super::decoder::NativeVideoFormatSupport;
use crate::sampling::{GpuFrameRelease, SubmittedWorkRetirement};
use crate::{BiPlanarVideoFormat, PackedVideoFormat, VideoFrameFormat, VideoGeometry};

const NVIDIA_PCI_VENDOR_ID: u32 = 0x10de;
const CUDA_VULKAN_POOL_CAPACITY: usize = 4;
const INITIAL_TRANSITION_TIMEOUT: Duration = Duration::from_secs(2);

/// GStreamer `GST_MAP_CUDA` flag (`GST_MAP_FLAG_LAST << 1`, `gstcudamemory.h`).
const GST_MAP_CUDA: u32 = gst::ffi::GST_MAP_FLAG_LAST << 1;
const GST_MAP_READ_CUDA: u32 = gst::ffi::GST_MAP_READ | GST_MAP_CUDA;

const CUDA_EXTERNAL_MEMORY_DEDICATED: c_uint = 0x1;

/// 16-byte GPU UUID shared by `VkPhysicalDeviceIDProperties::device_uuid` and
/// `cuDeviceGetUuid` (RFC 4122).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct GpuDeviceUuid([u8; 16]);

/// Stable monotonic identity for one pooled `CudaVulkanSlot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct CudaVulkanSlotId(NonZeroU64);

impl CudaVulkanSlotId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let raw = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(raw).expect("CUDA-Vulkan slot ID counter must not wrap to zero"))
    }
}

/// Address-based key distinguishing distinct `GstCudaContext` instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CudaContextKey(usize);

/// Pool compatibility key for reusable CUDA-Vulkan slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct CudaVulkanSlotKey {
    format: VideoFrameFormat,
    coded_width: u32,
    coded_height: u32,
    cuda_context: CudaContextKey,
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CudaResult(c_int);

impl CudaResult {
    const SUCCESS: Self = Self(0);

    fn is_ok(self) -> bool {
        self == Self::SUCCESS
    }

    fn check(self, op: &str) -> Result<(), String> {
        if self.is_ok() {
            Ok(())
        } else {
            Err(format!("{op} failed with CUDA error {}", self.0))
        }
    }
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CudaExternalHandleType {
    OpaqueFd = 1,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CudaArrayFormat {
    UnsignedInt8 = 0x01,
    UnsignedInt16 = 0x02,
}

#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CudaMemoryType {
    Device = 0x02,
    Array = 0x03,
}

#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CuDevice(c_int);

#[repr(transparent)]
#[derive(Debug, Clone, Copy)]
struct CuDevicePtr(u64);

type CuContext = *mut c_void;
type CuStream = *mut c_void;
type CuExternalMemory = *mut c_void;
type CuMipmappedArray = *mut c_void;
type CuArray = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
union CudaExternalMemoryHandleUnion {
    fd: c_int,
    win32: [*const c_void; 2],
}

#[repr(C)]
struct CudaExternalMemoryHandleDesc {
    handle_type: CudaExternalHandleType,
    handle: CudaExternalMemoryHandleUnion,
    size: u64,
    flags: c_uint,
    reserved: [c_uint; 16],
}

#[repr(C)]
struct CudaArray3dDescriptor {
    width: usize,
    height: usize,
    depth: usize,
    format: CudaArrayFormat,
    num_channels: c_uint,
    flags: c_uint,
}

#[repr(C)]
struct CudaExternalMemoryMipmappedArrayDesc {
    offset: u64,
    array_desc: CudaArray3dDescriptor,
    num_levels: c_uint,
    reserved: [c_uint; 16],
}

#[repr(C)]
struct CudaMemcpy2d {
    src_x_in_bytes: usize,
    src_y: usize,
    src_memory_type: CudaMemoryType,
    src_host: *const c_void,
    src_device: CuDevicePtr,
    src_array: CuArray,
    src_pitch: usize,
    dst_x_in_bytes: usize,
    dst_y: usize,
    dst_memory_type: CudaMemoryType,
    dst_host: *mut c_void,
    dst_device: CuDevicePtr,
    dst_array: CuArray,
    dst_pitch: usize,
    width_in_bytes: usize,
    height: usize,
}

/// Prefix of `struct _GstCudaMemory` (`gst/cuda/gstcudamemory.h:228-239`).
#[repr(C)]
struct GstCudaMemoryHeader {
    mem: gst::ffi::GstMemory,
    context: *mut c_void,
}

/// RAII handle to a `dlopen`'d shared library.
struct DynamicLibrary {
    handle: NonNull<c_void>,
}

// SAFETY: POSIX `dlopen` handles are process-global immutable library handles.
unsafe impl Send for DynamicLibrary {}
unsafe impl Sync for DynamicLibrary {}

impl DynamicLibrary {
    fn open(name: &CStr) -> Result<Self, String> {
        // SAFETY: `name` is a valid NUL-terminated C string.
        let ptr = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        NonNull::new(ptr)
            .map(|handle| Self { handle })
            .ok_or_else(|| {
                let reason = unsafe {
                    let err = libc::dlerror();
                    if err.is_null() {
                        "unknown dlopen failure".to_owned()
                    } else {
                        CStr::from_ptr(err).to_string_lossy().into_owned()
                    }
                };
                format!("failed to load {}: {reason}", name.to_string_lossy())
            })
    }

    /// Resolve a symbol and transmute it to a function pointer type `T`.
    ///
    /// # Safety
    /// Caller must ensure `T` matches the exact C ABI signature of `name`.
    unsafe fn symbol<T: Copy>(&self, name: &CStr) -> Result<T, String> {
        debug_assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
        // SAFETY: `self.handle` is a live `dlopen` handle and `name` is NUL-terminated.
        let ptr = unsafe { libc::dlsym(self.handle.as_ptr(), name.as_ptr()) };
        if ptr.is_null() {
            return Err(format!("missing symbol {}", name.to_string_lossy()));
        }
        // SAFETY: caller guarantees `T` is a matching C function pointer.
        Ok(unsafe { std::mem::transmute_copy(&ptr) })
    }

    /// Resolve the first available symbol name among `candidates`.
    ///
    /// # Safety
    /// Caller must ensure `T` matches the exact C ABI signature of every candidate.
    unsafe fn symbol_any<T: Copy>(&self, candidates: &[&CStr]) -> Result<T, String> {
        for &name in candidates {
            if let Ok(sym) = unsafe { self.symbol(name) } {
                return Ok(sym);
            }
        }
        let joined = candidates
            .iter()
            .map(|name| name.to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!("missing any of symbols [{joined}]"))
    }
}

impl Drop for DynamicLibrary {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was returned by `dlopen`.
        unsafe {
            libc::dlclose(self.handle.as_ptr());
        }
    }
}

struct CudaDriverApi {
    _lib: DynamicLibrary,
    cu_init: unsafe extern "C" fn(c_uint) -> CudaResult,
    cu_device_get_count: unsafe extern "C" fn(*mut c_int) -> CudaResult,
    cu_device_get: unsafe extern "C" fn(*mut CuDevice, c_int) -> CudaResult,
    cu_device_get_uuid: unsafe extern "C" fn(*mut [u8; 16], CuDevice) -> CudaResult,
    cu_ctx_get_device: unsafe extern "C" fn(*mut CuDevice) -> CudaResult,
    cu_stream_synchronize: unsafe extern "C" fn(CuStream) -> CudaResult,
    cu_import_external_memory: unsafe extern "C" fn(
        *mut CuExternalMemory,
        *const CudaExternalMemoryHandleDesc,
    ) -> CudaResult,
    cu_destroy_external_memory: unsafe extern "C" fn(CuExternalMemory) -> CudaResult,
    cu_external_memory_get_mapped_mipmapped_array: unsafe extern "C" fn(
        *mut CuMipmappedArray,
        CuExternalMemory,
        *const CudaExternalMemoryMipmappedArrayDesc,
    ) -> CudaResult,
    cu_mipmapped_array_get_level:
        unsafe extern "C" fn(*mut CuArray, CuMipmappedArray, c_uint) -> CudaResult,
    cu_mipmapped_array_destroy: unsafe extern "C" fn(CuMipmappedArray) -> CudaResult,
    cu_memcpy_2d_async: unsafe extern "C" fn(*const CudaMemcpy2d, CuStream) -> CudaResult,
}

impl CudaDriverApi {
    fn load() -> Result<Self, String> {
        let lib = DynamicLibrary::open(c"libcuda.so.1")?;
        // SAFETY: each signature matches NVIDIA's CUDA Driver API (`cuda.h`).
        unsafe {
            Ok(Self {
                cu_init: lib.symbol(c"cuInit")?,
                cu_device_get_count: lib.symbol(c"cuDeviceGetCount")?,
                cu_device_get: lib.symbol(c"cuDeviceGet")?,
                cu_device_get_uuid: lib.symbol_any(&[c"cuDeviceGetUuid_v2", c"cuDeviceGetUuid"])?,
                cu_ctx_get_device: lib.symbol(c"cuCtxGetDevice")?,
                cu_stream_synchronize: lib.symbol(c"cuStreamSynchronize")?,
                cu_import_external_memory: lib.symbol(c"cuImportExternalMemory")?,
                cu_destroy_external_memory: lib.symbol(c"cuDestroyExternalMemory")?,
                cu_external_memory_get_mapped_mipmapped_array: lib
                    .symbol(c"cuExternalMemoryGetMappedMipmappedArray")?,
                cu_mipmapped_array_get_level: lib.symbol(c"cuMipmappedArrayGetLevel")?,
                cu_mipmapped_array_destroy: lib.symbol(c"cuMipmappedArrayDestroy")?,
                cu_memcpy_2d_async: lib.symbol_any(&[c"cuMemcpy2DAsync_v2", c"cuMemcpy2DAsync"])?,
                _lib: lib,
            })
        }
    }

    fn has_device_uuid(&self, expected_uuid: GpuDeviceUuid) -> Result<bool, String> {
        unsafe { (self.cu_init)(0) }.check("cuInit")?;
        let mut count = 0;
        unsafe { (self.cu_device_get_count)(&mut count) }.check("cuDeviceGetCount")?;
        for ordinal in 0..count {
            let mut dev = CuDevice(0);
            if !unsafe { (self.cu_device_get)(&mut dev, ordinal) }.is_ok() {
                continue;
            }
            let mut uuid = [0u8; 16];
            if unsafe { (self.cu_device_get_uuid)(&mut uuid, dev) }.is_ok()
                && GpuDeviceUuid(uuid) == expected_uuid
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn current_context_device_uuid(&self) -> Result<GpuDeviceUuid, String> {
        let mut dev = CuDevice(0);
        unsafe { (self.cu_ctx_get_device)(&mut dev) }.check("cuCtxGetDevice")?;
        let mut uuid = [0u8; 16];
        unsafe { (self.cu_device_get_uuid)(&mut uuid, dev) }.check("cuDeviceGetUuid")?;
        Ok(GpuDeviceUuid(uuid))
    }
}

struct GstCudaApi {
    _lib: DynamicLibrary,
    gst_is_cuda_memory: unsafe extern "C" fn(*mut gst::ffi::GstMemory) -> gst::glib::ffi::gboolean,
    gst_cuda_context_push: unsafe extern "C" fn(*mut c_void) -> gst::glib::ffi::gboolean,
    gst_cuda_context_pop: unsafe extern "C" fn(*mut CuContext) -> gst::glib::ffi::gboolean,
    gst_cuda_memory_get_stream: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    gst_cuda_stream_get_handle: Option<unsafe extern "C" fn(*mut c_void) -> CuStream>,
}

impl GstCudaApi {
    fn load() -> Result<Self, String> {
        let lib = DynamicLibrary::open(c"libgstcuda-1.0.so.0")?;
        // SAFETY: each signature matches GStreamer's `gst/cuda/*.h` headers.
        unsafe {
            Ok(Self {
                gst_is_cuda_memory: lib.symbol(c"gst_is_cuda_memory")?,
                gst_cuda_context_push: lib.symbol(c"gst_cuda_context_push")?,
                gst_cuda_context_pop: lib.symbol(c"gst_cuda_context_pop")?,
                gst_cuda_memory_get_stream: lib.symbol(c"gst_cuda_memory_get_stream").ok(),
                gst_cuda_stream_get_handle: lib.symbol(c"gst_cuda_stream_get_handle").ok(),
                _lib: lib,
            })
        }
    }
}

struct CudaRuntime {
    driver: CudaDriverApi,
    gst_cuda: GstCudaApi,
}

fn load_cuda_runtime() -> Result<Arc<CudaRuntime>, String> {
    static RUNTIME: OnceLock<Result<Arc<CudaRuntime>, String>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let driver = CudaDriverApi::load()?;
            let gst_cuda = GstCudaApi::load()?;
            Ok(Arc::new(CudaRuntime { driver, gst_cuda }))
        })
        .clone()
}

/// Owning GObject reference to a `GstCudaContext`, keeping the underlying
/// `CUcontext` alive across thread boundaries until every imported CUDA
/// external memory handle has been destroyed.
struct GstCudaContextRef {
    ptr: NonNull<c_void>,
}

// SAFETY: `GstCudaContext` is a thread-safe `GstObject` (GObject refcount is
// atomic and `gst_cuda_context_push`/`pop` are safe from any thread).
unsafe impl Send for GstCudaContextRef {}
unsafe impl Sync for GstCudaContextRef {}

impl GstCudaContextRef {
    /// # Safety
    /// `ptr` must be a valid live `GstCudaContext*` (a `GObject` subclass).
    unsafe fn retain(ptr: *mut c_void) -> Option<Self> {
        let non_null = NonNull::new(ptr)?;
        // SAFETY: `GstCudaContext` inherits from `GstObject` -> `GObject`.
        unsafe {
            gst::glib::gobject_ffi::g_object_ref(non_null.as_ptr().cast());
        }
        Some(Self { ptr: non_null })
    }

    fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }

    fn key(&self) -> CudaContextKey {
        CudaContextKey(self.ptr.as_ptr() as usize)
    }
}

impl Clone for GstCudaContextRef {
    fn clone(&self) -> Self {
        // SAFETY: `self.ptr` is a live `GstCudaContext*`.
        unsafe {
            gst::glib::gobject_ffi::g_object_ref(self.ptr.as_ptr().cast());
        }
        Self { ptr: self.ptr }
    }
}

impl Drop for GstCudaContextRef {
    fn drop(&mut self) {
        // SAFETY: balances the `g_object_ref` in `retain` / `clone`.
        unsafe {
            gst::glib::gobject_ffi::g_object_unref(self.ptr.as_ptr().cast());
        }
    }
}

/// RAII guard pushing a `GstCudaContext` onto the current thread and popping it
/// unconditionally on drop.
struct GstCudaContextGuard<'a> {
    gst_cuda: &'a GstCudaApi,
}

impl<'a> GstCudaContextGuard<'a> {
    fn push(gst_cuda: &'a GstCudaApi, context: &GstCudaContextRef) -> Result<Self, String> {
        let ok = unsafe { (gst_cuda.gst_cuda_context_push)(context.as_ptr()) };
        if ok == 0 {
            return Err("gst_cuda_context_push failed".into());
        }
        Ok(Self { gst_cuda })
    }
}

impl Drop for GstCudaContextGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.gst_cuda.gst_cuda_context_pop)(std::ptr::null_mut());
        }
    }
}

/// RAII guard for a `GstVideoFrame` mapped with `GST_MAP_READ | GST_MAP_CUDA`.
struct MappedCudaVideoFrame {
    frame: gst_video::ffi::GstVideoFrame,
}

impl MappedCudaVideoFrame {
    fn map(info: &gst_video::VideoInfo, buffer: &gst::BufferRef) -> Result<Self, String> {
        let mut frame = std::mem::MaybeUninit::<gst_video::ffi::GstVideoFrame>::zeroed();
        // SAFETY: `info` and `buffer` are valid live GStreamer objects and
        // `GST_MAP_READ_CUDA` maps CUDA device pointers read-only.
        let ok = unsafe {
            gst_video::ffi::gst_video_frame_map(
                frame.as_mut_ptr(),
                info.to_glib_none().0 as *mut gst_video::ffi::GstVideoInfo,
                buffer.as_ptr() as *mut gst::ffi::GstBuffer,
                GST_MAP_READ_CUDA,
            )
        };
        if ok == 0 {
            return Err("gst_video_frame_map(GST_MAP_READ | GST_MAP_CUDA) failed".into());
        }
        Ok(Self {
            frame: unsafe { frame.assume_init() },
        })
    }

    fn plane_ptr_and_stride(&self, plane: usize) -> Result<(CuDevicePtr, usize), String> {
        if plane >= 4 {
            return Err(format!("invalid CUDA video plane index {plane}"));
        }
        let ptr = self.frame.data[plane] as usize as u64;
        if ptr == 0 {
            return Err(format!("CUDA video plane {plane} mapped to null pointer"));
        }
        let stride = usize::try_from(self.frame.info.stride[plane])
            .map_err(|_| format!("negative CUDA video plane {plane} stride"))?;
        Ok((CuDevicePtr(ptr), stride))
    }
}

impl Drop for MappedCudaVideoFrame {
    fn drop(&mut self) {
        // SAFETY: `self.frame` was successfully mapped by `gst_video_frame_map`.
        unsafe {
            gst_video::ffi::gst_video_frame_unmap(&mut self.frame);
        }
    }
}

/// Capabilities established once when creating the Linux video backend.
#[derive(Clone)]
pub(super) struct CudaVulkanCapability {
    pub(super) formats: NativeVideoFormatSupport,
    vulkan_uuid: GpuDeviceUuid,
    device: wgpu::Device,
    queue: wgpu::Queue,
    runtime: Arc<CudaRuntime>,
}

/// Whether the active Linux Vulkan renderer can import NVIDIA `CUDAMemory`
/// frames directly via `VK_KHR_external_memory_fd` (`OPAQUE_FD`).
#[derive(Clone)]
pub(super) enum LinuxCudaVulkanSupport {
    Available(CudaVulkanCapability),
    Unavailable,
}

impl LinuxCudaVulkanSupport {
    pub(super) const fn native_formats(&self) -> Option<NativeVideoFormatSupport> {
        match self {
            Self::Available(cap) => Some(cap.formats),
            Self::Unavailable => None,
        }
    }
}

/// Probe whether the active Vulkan device is an NVIDIA GPU with
/// `VK_KHR_external_memory_fd`, matching CUDA device UUID, and `libgstcuda`.
///
/// On non-NVIDIA GPUs (AMD/Intel/software Vulkan) this returns `Unavailable`
/// immediately without calling `dlopen`.
pub(super) fn probe_cuda_vulkan_support(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> LinuxCudaVulkanSupport {
    let Some(vulkan_uuid) = query_nvidia_vulkan_external_memory_uuid(device) else {
        return LinuxCudaVulkanSupport::Unavailable;
    };
    let runtime = match load_cuda_runtime() {
        Ok(runtime) => runtime,
        Err(reason) => {
            tracing::debug!(%reason, "CUDA-Vulkan video interop runtime libraries unavailable");
            return LinuxCudaVulkanSupport::Unavailable;
        }
    };
    match runtime.driver.has_device_uuid(vulkan_uuid) {
        Ok(true) => {}
        Ok(false) => {
            tracing::debug!(
                "no CUDA device matched the active Vulkan physical device UUID; skipping CUDA-Vulkan video interop"
            );
            return LinuxCudaVulkanSupport::Unavailable;
        }
        Err(reason) => {
            tracing::debug!(%reason, "CUDA device probe failed; skipping CUDA-Vulkan video interop");
            return LinuxCudaVulkanSupport::Unavailable;
        }
    }
    let has_16bit_norm = device
        .features()
        .contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM);
    // Separate R8Unorm + Rg8Unorm planes work on every Vulkan GPU without
    // requiring multi-planar NV12 sampling features; P010 uses R16Unorm + Rg16Unorm.
    let formats = NativeVideoFormatSupport::new(true, has_16bit_norm);
    tracing::info!(
        p010 = has_16bit_norm,
        "enabled runtime-probed native CUDA-to-Vulkan video interop (OPAQUE_FD)"
    );
    LinuxCudaVulkanSupport::Available(CudaVulkanCapability {
        formats,
        vulkan_uuid,
        device: device.clone(),
        queue: queue.clone(),
        runtime,
    })
}

/// Query the 16-byte Vulkan `deviceUUID` for an NVIDIA Vulkan 1.1+ device with
/// `VK_KHR_external_memory_fd` enabled.
fn query_nvidia_vulkan_external_memory_uuid(device: &wgpu::Device) -> Option<GpuDeviceUuid> {
    let (vendor_id, uuid) = query_vulkan_external_memory_identity(device)?;
    (vendor_id == NVIDIA_PCI_VENDOR_ID).then_some(uuid)
}

/// Query `(vendor_id, device_uuid)` for any Vulkan 1.1+ device with
/// `VK_KHR_external_memory_fd` enabled.
pub(super) fn query_vulkan_external_memory_identity(
    device: &wgpu::Device,
) -> Option<(u32, GpuDeviceUuid)> {
    use wgpu::hal::api::Vulkan;

    // SAFETY: read-only capability query through live wgpu Vulkan HAL guard.
    let hal = unsafe { device.as_hal::<Vulkan>() }?;
    let instance = hal.shared_instance().raw_instance();
    let physical = hal.raw_physical_device();
    let props = unsafe { instance.get_physical_device_properties(physical) };
    let api = props
        .api_version
        .min(hal.shared_instance().instance_api_version());
    if api < vk::API_VERSION_1_1 {
        return None;
    }
    if !hal
        .enabled_device_extensions()
        .contains(&ash::khr::external_memory_fd::NAME)
    {
        return None;
    }
    let mut id_props = vk::PhysicalDeviceIDProperties::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
    // SAFETY: Vulkan 1.1+ core entry point on the live instance/physical pair.
    unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
    Some((props.vendor_id, GpuDeviceUuid(id_props.device_uuid)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaneSpec {
    width: u32,
    height: u32,
    width_in_bytes: usize,
    vk_format: vk::Format,
    wgpu_format: wgpu::TextureFormat,
    cuda_format: CudaArrayFormat,
    cuda_channels: c_uint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlaneLayout {
    Packed(PlaneSpec),
    BiPlanar {
        luma: PlaneSpec,
        chroma: PlaneSpec,
        format: BiPlanarVideoFormat,
    },
}

fn plane_layout_for_format(
    format: VideoFrameFormat,
    coded_width: u32,
    coded_height: u32,
) -> Result<PlaneLayout, String> {
    if coded_width == 0 || coded_height == 0 {
        return Err("CUDA video frame dimensions must be positive".into());
    }
    match format {
        VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::Nv12) => {
            if !coded_width.is_multiple_of(2) || !coded_height.is_multiple_of(2) {
                return Err(format!(
                    "NV12 CUDA frame dimensions {coded_width}x{coded_height} must be even"
                ));
            }
            Ok(PlaneLayout::BiPlanar {
                luma: PlaneSpec {
                    width: coded_width,
                    height: coded_height,
                    width_in_bytes: coded_width as usize,
                    vk_format: vk::Format::R8_UNORM,
                    wgpu_format: wgpu::TextureFormat::R8Unorm,
                    cuda_format: CudaArrayFormat::UnsignedInt8,
                    cuda_channels: 1,
                },
                chroma: PlaneSpec {
                    width: coded_width / 2,
                    height: coded_height / 2,
                    width_in_bytes: coded_width as usize,
                    vk_format: vk::Format::R8G8_UNORM,
                    wgpu_format: wgpu::TextureFormat::Rg8Unorm,
                    cuda_format: CudaArrayFormat::UnsignedInt8,
                    cuda_channels: 2,
                },
                format: BiPlanarVideoFormat::Nv12,
            })
        }
        VideoFrameFormat::BiPlanar420(BiPlanarVideoFormat::P010) => {
            if !coded_width.is_multiple_of(2) || !coded_height.is_multiple_of(2) {
                return Err(format!(
                    "P010 CUDA frame dimensions {coded_width}x{coded_height} must be even"
                ));
            }
            let width_in_bytes = (coded_width as usize)
                .checked_mul(2)
                .ok_or_else(|| "P010 CUDA frame row width overflow".to_owned())?;
            Ok(PlaneLayout::BiPlanar {
                luma: PlaneSpec {
                    width: coded_width,
                    height: coded_height,
                    width_in_bytes,
                    vk_format: vk::Format::R16_UNORM,
                    wgpu_format: wgpu::TextureFormat::R16Unorm,
                    cuda_format: CudaArrayFormat::UnsignedInt16,
                    cuda_channels: 1,
                },
                chroma: PlaneSpec {
                    width: coded_width / 2,
                    height: coded_height / 2,
                    width_in_bytes,
                    vk_format: vk::Format::R16G16_UNORM,
                    wgpu_format: wgpu::TextureFormat::Rg16Unorm,
                    cuda_format: CudaArrayFormat::UnsignedInt16,
                    cuda_channels: 2,
                },
                format: BiPlanarVideoFormat::P010,
            })
        }
        VideoFrameFormat::Packed(packed) => {
            let (vk_format, wgpu_format) = match packed {
                PackedVideoFormat::Rgba8 => (
                    vk::Format::R8G8B8A8_SRGB,
                    wgpu::TextureFormat::Rgba8UnormSrgb,
                ),
                PackedVideoFormat::Bgra8 => (
                    vk::Format::B8G8R8A8_SRGB,
                    wgpu::TextureFormat::Bgra8UnormSrgb,
                ),
            };
            let width_in_bytes = (coded_width as usize)
                .checked_mul(4)
                .ok_or_else(|| "packed CUDA frame row width overflow".to_owned())?;
            Ok(PlaneLayout::Packed(PlaneSpec {
                width: coded_width,
                height: coded_height,
                width_in_bytes,
                vk_format,
                wgpu_format,
                cuda_format: CudaArrayFormat::UnsignedInt8,
                cuda_channels: 4,
            }))
        }
    }
}

/// Scoped RAII guard for a freshly created `vk::Image` prior to hand-off into
/// `ExportedVulkanImage`, eliminating manual cleanup branches on early errors.
struct ScopedVkImage<'a> {
    device: &'a ash::Device,
    image: Option<vk::Image>,
}

impl<'a> ScopedVkImage<'a> {
    fn new(device: &'a ash::Device, image: vk::Image) -> Self {
        Self {
            device,
            image: Some(image),
        }
    }

    fn handle(&self) -> vk::Image {
        self.image.expect("ScopedVkImage still owns handle")
    }

    fn into_raw(mut self) -> vk::Image {
        self.image.take().expect("ScopedVkImage still owns handle")
    }
}

impl Drop for ScopedVkImage<'_> {
    fn drop(&mut self) {
        if let Some(image) = self.image.take() {
            unsafe {
                self.device.destroy_image(image, None);
            }
        }
    }
}

/// Scoped RAII guard for a freshly allocated `vk::DeviceMemory` prior to
/// hand-off into `ExportedVulkanImage`.
struct ScopedVkMemory<'a> {
    device: &'a ash::Device,
    memory: Option<vk::DeviceMemory>,
}

impl<'a> ScopedVkMemory<'a> {
    fn new(device: &'a ash::Device, memory: vk::DeviceMemory) -> Self {
        Self {
            device,
            memory: Some(memory),
        }
    }

    fn handle(&self) -> vk::DeviceMemory {
        self.memory.expect("ScopedVkMemory still owns handle")
    }

    fn into_raw(mut self) -> vk::DeviceMemory {
        self.memory
            .take()
            .expect("ScopedVkMemory still owns handle")
    }
}

impl Drop for ScopedVkMemory<'_> {
    fn drop(&mut self) {
        if let Some(memory) = self.memory.take() {
            unsafe {
                self.device.free_memory(memory, None);
            }
        }
    }
}

struct ExportedVulkanImage {
    device: ash::Device,
    image: vk::Image,
    memory: vk::DeviceMemory,
    queue_family: u32,
    // Keep owning `wgpu::Device` alive until `Drop` destroys raw handles.
    wgpu_device: wgpu::Device,
}

impl Drop for ExportedVulkanImage {
    fn drop(&mut self) {
        // SAFETY: `self.wgpu_device` keeps `self.device` alive; every GPU
        // submission using `self.image` retains an `Arc<ExportedVulkanImage>`
        // until completion.
        unsafe {
            self.device.destroy_image(self.image, None);
            self.device.free_memory(self.memory, None);
        }
    }
}

/// Allocate an optimal-tiled `VkImage` with dedicated `OPAQUE_FD`-exportable
/// device memory, transition it once to `GENERAL` owned by
/// `VK_QUEUE_FAMILY_EXTERNAL`, and return `(wgpu::Texture, resources, fd, size)`.
fn create_exported_vulkan_plane(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    spec: PlaneSpec,
) -> Result<(wgpu::Texture, Arc<ExportedVulkanImage>, OwnedFd, u64), String> {
    use wgpu::hal::api::Vulkan;

    let max_dim = device.limits().max_texture_dimension_2d;
    if spec.width > max_dim || spec.height > max_dim {
        return Err("CUDA-Vulkan plane exceeds wgpu max texture dimension".into());
    }

    // SAFETY: all Vulkan calls use the live borrowed HAL device; RAII guards
    // destroy partially created objects automatically on every error path.
    unsafe {
        let hal = device
            .as_hal::<Vulkan>()
            .ok_or_else(|| "CUDA-Vulkan interop requires wgpu's Vulkan backend".to_owned())?;
        let instance = hal.shared_instance().raw_instance();
        let physical = hal.raw_physical_device();
        let raw_device = hal.raw_device();
        let queue_family = hal.queue_family_index();

        let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
        let mut ext_format_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let format_info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(spec.vk_format)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .push_next(&mut ext_format_info);
        let mut ext_props = vk::ExternalImageFormatProperties::default();
        let mut format_props = vk::ImageFormatProperties2::default().push_next(&mut ext_props);
        instance
            .get_physical_device_image_format_properties2(physical, &format_info, &mut format_props)
            .map_err(|err| format!("OPAQUE_FD external image format unsupported: {err:?}"))?;
        if !ext_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
        {
            return Err(format!(
                "Vulkan image format {:?} is not OPAQUE_FD-exportable",
                spec.vk_format
            ));
        }

        let mut external_create = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let image_info = vk::ImageCreateInfo::default()
            .push_next(&mut external_create)
            .image_type(vk::ImageType::TYPE_2D)
            .format(spec.vk_format)
            .extent(vk::Extent3D {
                width: spec.width,
                height: spec.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let scoped_image = ScopedVkImage::new(
            raw_device,
            raw_device
                .create_image(&image_info, None)
                .map_err(|err| format!("vkCreateImage for CUDA-Vulkan plane failed: {err:?}"))?,
        );

        let mem_req_info = vk::ImageMemoryRequirementsInfo2::default().image(scoped_image.handle());
        let mut dedicated_req = vk::MemoryDedicatedRequirements::default();
        let mut mem_req = vk::MemoryRequirements2::default().push_next(&mut dedicated_req);
        raw_device.get_image_memory_requirements2(&mem_req_info, &mut mem_req);
        let requirements = mem_req.memory_requirements;

        let mem_props = instance.get_physical_device_memory_properties(physical);
        let memory_type_index =
            find_device_local_memory_type(&mem_props, requirements.memory_type_bits).ok_or_else(
                || "no compatible Vulkan memory type for CUDA-Vulkan plane".to_owned(),
            )?;

        let mut export_info = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let mut dedicated_alloc =
            vk::MemoryDedicatedAllocateInfo::default().image(scoped_image.handle());
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(memory_type_index)
            .push_next(&mut export_info)
            .push_next(&mut dedicated_alloc);
        let scoped_memory = ScopedVkMemory::new(
            raw_device,
            raw_device
                .allocate_memory(&alloc_info, None)
                .map_err(|err| format!("vkAllocateMemory for CUDA-Vulkan plane failed: {err:?}"))?,
        );

        raw_device
            .bind_image_memory(scoped_image.handle(), scoped_memory.handle(), 0)
            .map_err(|err| format!("vkBindImageMemory for CUDA-Vulkan plane failed: {err:?}"))?;

        let image = scoped_image.into_raw();
        let memory = scoped_memory.into_raw();
        let resources = Arc::new(ExportedVulkanImage {
            device: raw_device.clone(),
            image,
            memory,
            queue_family,
            wgpu_device: device.clone(),
        });

        let external_memory_fd = ash::khr::external_memory_fd::Device::new(instance, raw_device);
        let fd_info = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let raw_fd = external_memory_fd
            .get_memory_fd(&fd_info)
            .map_err(|err| format!("vkGetMemoryFdKHR(OPAQUE_FD) failed: {err:?}"))?;
        let fd = OwnedFd::from_raw_fd(raw_fd);

        // Transition once from UNDEFINED -> GENERAL and release ownership to
        // VK_QUEUE_FAMILY_EXTERNAL so CUDA's first write enters a well-defined
        // external layout.
        submit_initial_external_transition(device, queue, &resources)?;

        let hal_desc = wgpu_hal::TextureDescriptor {
            label: Some("Neomacs CUDA-Vulkan video plane"),
            size: wgpu::Extent3d {
                width: spec.width,
                height: spec.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: spec.wgpu_format,
            usage: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
            memory_flags: wgpu_hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
            texture_binding_view_dimension: None,
        };
        let mut retained = Some(Arc::clone(&resources));
        let drop_callback: wgpu_hal::DropCallback = Box::new(move || drop(retained.take()));
        let hal_texture = hal.texture_from_raw(
            image,
            &hal_desc,
            Some(drop_callback),
            wgpu_hal::vulkan::TextureMemory::External,
        );
        let texture = device.create_texture_from_hal::<Vulkan>(
            hal_texture,
            &wgpu::TextureDescriptor {
                label: Some("Neomacs CUDA-Vulkan video plane"),
                size: hal_desc.size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: spec.wgpu_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::TextureUses::RESOURCE,
            true,
        );

        Ok((texture, resources, fd, requirements.size))
    }
}

fn find_device_local_memory_type(
    props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
) -> Option<u32> {
    let count = usize::try_from(props.memory_type_count).ok()?;
    let types = &props.memory_types[..count.min(props.memory_types.len())];
    types
        .iter()
        .enumerate()
        .find(|(idx, ty)| {
            (type_bits & (1u32 << *idx)) != 0
                && ty
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
        })
        .or_else(|| {
            types
                .iter()
                .enumerate()
                .find(|(idx, _)| (type_bits & (1u32 << *idx)) != 0)
        })
        .map(|(idx, _)| idx as u32)
}

fn color_subresource() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

fn submit_initial_external_transition(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    resources: &Arc<ExportedVulkanImage>,
) -> Result<(), String> {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("Neomacs CUDA-Vulkan initial external layout transition"),
    });
    let mut recorded = false;
    // SAFETY: fresh raw-only Vulkan command encoder on the owning device.
    unsafe {
        encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|hal| {
            let Some(hal) = hal else {
                return;
            };
            let barrier = vk::ImageMemoryBarrier {
                src_access_mask: vk::AccessFlags::empty(),
                dst_access_mask: vk::AccessFlags::empty(),
                old_layout: vk::ImageLayout::UNDEFINED,
                new_layout: vk::ImageLayout::GENERAL,
                src_queue_family_index: resources.queue_family,
                dst_queue_family_index: vk::QUEUE_FAMILY_EXTERNAL,
                image: resources.image,
                subresource_range: color_subresource(),
                ..Default::default()
            };
            resources.device.cmd_pipeline_barrier(
                hal.raw_handle(),
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            recorded = true;
        });
    }
    if !recorded {
        return Err("failed to record initial CUDA-Vulkan external layout transition".into());
    }
    let submission = queue.submit(std::iter::once(encoder.finish()));
    let retirement = SubmittedWorkRetirement::new(Arc::clone(resources));
    queue.on_submitted_work_done(retirement.into_completion_callback());
    // Wait once on the background decoder worker thread so the initial
    // UNDEFINED -> GENERAL transition completes before CUDA's first copy.
    device
        .poll(wgpu::PollType::Wait {
            submission_index: submission,
            timeout: Some(INITIAL_TRANSITION_TIMEOUT),
        })
        .map_err(|err| format!("timed out waiting for initial CUDA-Vulkan transition: {err:?}"))?;
    Ok(())
}

/// Scoped RAII guard for `CUexternalMemory` while constructing `CudaPlaneMapping`
/// inside an already-pushed CUDA context.
struct ScopedCuExternalMemory<'a> {
    driver: &'a CudaDriverApi,
    handle: Option<CuExternalMemory>,
}

impl<'a> ScopedCuExternalMemory<'a> {
    fn import_opaque_fd(
        driver: &'a CudaDriverApi,
        fd: OwnedFd,
        allocation_size: u64,
    ) -> Result<Self, String> {
        let raw_fd = fd.into_raw_fd();
        let mem_desc = CudaExternalMemoryHandleDesc {
            handle_type: CudaExternalHandleType::OpaqueFd,
            handle: CudaExternalMemoryHandleUnion { fd: raw_fd },
            size: allocation_size,
            flags: CUDA_EXTERNAL_MEMORY_DEDICATED,
            reserved: [0; 16],
        };
        let mut ext_mem: CuExternalMemory = std::ptr::null_mut();
        let rc = unsafe { (driver.cu_import_external_memory)(&mut ext_mem, &mem_desc) };
        if !rc.is_ok() {
            // Per CUDA Driver API spec, CUDA assumes FD ownership only on success.
            unsafe {
                libc::close(raw_fd);
            }
            return Err(format!(
                "cuImportExternalMemory(OPAQUE_FD) failed with CUDA error {}",
                rc.0
            ));
        }
        Ok(Self {
            driver,
            handle: Some(ext_mem),
        })
    }

    fn handle(&self) -> CuExternalMemory {
        self.handle
            .expect("ScopedCuExternalMemory still owns handle")
    }

    fn into_raw(mut self) -> CuExternalMemory {
        self.handle
            .take()
            .expect("ScopedCuExternalMemory still owns handle")
    }
}

impl Drop for ScopedCuExternalMemory<'_> {
    fn drop(&mut self) {
        if let Some(ext_mem) = self.handle.take() {
            unsafe {
                let _ = (self.driver.cu_destroy_external_memory)(ext_mem);
            }
        }
    }
}

/// Scoped RAII guard for `CUmipmappedArray` while constructing `CudaPlaneMapping`
/// inside an already-pushed CUDA context.
struct ScopedCuMipmappedArray<'a> {
    driver: &'a CudaDriverApi,
    handle: Option<CuMipmappedArray>,
}

impl<'a> ScopedCuMipmappedArray<'a> {
    fn map(
        driver: &'a CudaDriverApi,
        ext_mem: CuExternalMemory,
        spec: PlaneSpec,
    ) -> Result<Self, String> {
        let mipmap_desc = CudaExternalMemoryMipmappedArrayDesc {
            offset: 0,
            array_desc: CudaArray3dDescriptor {
                width: spec.width as usize,
                height: spec.height as usize,
                depth: 0,
                format: spec.cuda_format,
                num_channels: spec.cuda_channels,
                flags: 0,
            },
            num_levels: 1,
            reserved: [0; 16],
        };
        let mut mipmap: CuMipmappedArray = std::ptr::null_mut();
        unsafe {
            (driver.cu_external_memory_get_mapped_mipmapped_array)(
                &mut mipmap,
                ext_mem,
                &mipmap_desc,
            )
        }
        .check("cuExternalMemoryGetMappedMipmappedArray")?;
        Ok(Self {
            driver,
            handle: Some(mipmap),
        })
    }

    fn level_zero(&self) -> Result<CuArray, String> {
        let mut array: CuArray = std::ptr::null_mut();
        unsafe { (self.driver.cu_mipmapped_array_get_level)(&mut array, self.handle(), 0) }
            .check("cuMipmappedArrayGetLevel")?;
        Ok(array)
    }

    fn handle(&self) -> CuMipmappedArray {
        self.handle
            .expect("ScopedCuMipmappedArray still owns handle")
    }

    fn into_raw(mut self) -> CuMipmappedArray {
        self.handle
            .take()
            .expect("ScopedCuMipmappedArray still owns handle")
    }
}

impl Drop for ScopedCuMipmappedArray<'_> {
    fn drop(&mut self) {
        if let Some(mipmap) = self.handle.take() {
            unsafe {
                let _ = (self.driver.cu_mipmapped_array_destroy)(mipmap);
            }
        }
    }
}

/// CUDA-side mapping of one Vulkan `OPAQUE_FD` plane image.
struct CudaPlaneMapping {
    runtime: Arc<CudaRuntime>,
    context: GstCudaContextRef,
    ext_mem: CuExternalMemory,
    mipmap: CuMipmappedArray,
    array: CuArray,
}

// SAFETY: `CUexternalMemory`, `CUmipmappedArray`, and `CUarray` belong to the
// retained `GstCudaContext`, which is pushed before any CUDA call or Drop.
unsafe impl Send for CudaPlaneMapping {}
unsafe impl Sync for CudaPlaneMapping {}

impl CudaPlaneMapping {
    /// Import an exported Vulkan `OPAQUE_FD` into the currently pushed CUDA
    /// context and map level 0 as a `CUarray`.
    fn import_in_current_context(
        runtime: Arc<CudaRuntime>,
        context: GstCudaContextRef,
        fd: OwnedFd,
        allocation_size: u64,
        spec: PlaneSpec,
    ) -> Result<Self, String> {
        let ext_mem =
            ScopedCuExternalMemory::import_opaque_fd(&runtime.driver, fd, allocation_size)?;
        let mipmap = ScopedCuMipmappedArray::map(&runtime.driver, ext_mem.handle(), spec)?;
        let array = mipmap.level_zero()?;
        let mipmap = mipmap.into_raw();
        let ext_mem = ext_mem.into_raw();
        Ok(Self {
            runtime,
            context,
            ext_mem,
            mipmap,
            array,
        })
    }
}

impl Drop for CudaPlaneMapping {
    fn drop(&mut self) {
        if let Ok(_guard) = GstCudaContextGuard::push(&self.runtime.gst_cuda, &self.context) {
            unsafe {
                let _ = (self.runtime.driver.cu_mipmapped_array_destroy)(self.mipmap);
                let _ = (self.runtime.driver.cu_destroy_external_memory)(self.ext_mem);
            }
        }
    }
}

struct CudaVulkanPlane {
    spec: PlaneSpec,
    // Drop order invariant: `cuda` MUST drop before `texture`/`vulkan` so CUDA
    // releases its external memory handles before Vulkan frees `VkDeviceMemory`.
    cuda: CudaPlaneMapping,
    texture: wgpu::Texture,
    vulkan: Arc<ExportedVulkanImage>,
}

pub(super) enum CudaVulkanTextures {
    Packed {
        texture: wgpu::Texture,
        allocation_bytes: usize,
    },
    BiPlanar {
        luma: wgpu::Texture,
        chroma: wgpu::Texture,
        format: BiPlanarVideoFormat,
    },
}

enum CudaVulkanPlanes {
    Packed(CudaVulkanPlane),
    BiPlanar {
        luma: CudaVulkanPlane,
        chroma: CudaVulkanPlane,
        format: BiPlanarVideoFormat,
    },
}

/// One pooled Vulkan-backed GPU surface slot shared with CUDA via `OPAQUE_FD`.
pub(crate) struct CudaVulkanSlot {
    id: CudaVulkanSlotId,
    key: CudaVulkanSlotKey,
    planes: CudaVulkanPlanes,
}

impl CudaVulkanSlot {
    pub(super) const fn id(&self) -> CudaVulkanSlotId {
        self.id
    }

    pub(super) fn textures(&self, geometry: VideoGeometry) -> Result<CudaVulkanTextures, String> {
        match &self.planes {
            CudaVulkanPlanes::Packed(plane) => Ok(CudaVulkanTextures::Packed {
                texture: plane.texture.clone(),
                allocation_bytes: self
                    .key
                    .format
                    .allocation_bytes(geometry)
                    .map_err(|err| err.to_string())?,
            }),
            CudaVulkanPlanes::BiPlanar {
                luma,
                chroma,
                format,
            } => Ok(CudaVulkanTextures::BiPlanar {
                luma: luma.texture.clone(),
                chroma: chroma.texture.clone(),
                format: *format,
            }),
        }
    }

    fn vulkan_planes(&self) -> Vec<Arc<ExportedVulkanImage>> {
        match &self.planes {
            CudaVulkanPlanes::Packed(plane) => vec![Arc::clone(&plane.vulkan)],
            CudaVulkanPlanes::BiPlanar { luma, chroma, .. } => {
                vec![Arc::clone(&luma.vulkan), Arc::clone(&chroma.vulkan)]
            }
        }
    }

    /// Acquire ownership from `VK_QUEUE_FAMILY_EXTERNAL` (`GENERAL`) into the
    /// renderer's graphics queue (`SHADER_READ_ONLY_OPTIMAL`).
    pub(super) fn acquire(&self, queue: &wgpu::Queue) -> Result<(), String> {
        acquire_external_planes(self.vulkan_planes(), queue)
    }

    pub(super) fn release(&self) -> Box<dyn GpuFrameRelease> {
        Box::new(ExternalPlanesRelease(self.vulkan_planes()))
    }
}

fn acquire_external_planes(
    planes: Vec<Arc<ExportedVulkanImage>>,
    queue: &wgpu::Queue,
) -> Result<(), String> {
    let first = planes
        .first()
        .ok_or_else(|| "CUDA-Vulkan slot has no planes".to_owned())?;
    let mut encoder = first
        .wgpu_device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Neomacs CUDA-Vulkan external acquire"),
        });
    let mut recorded = false;
    // SAFETY: fresh raw-only Vulkan encoder owned by the same device.
    unsafe {
        encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|hal| {
            let Some(hal) = hal else {
                return;
            };
            let barriers: Vec<vk::ImageMemoryBarrier> = planes
                .iter()
                .map(|plane| vk::ImageMemoryBarrier {
                    src_access_mask: vk::AccessFlags::empty(),
                    dst_access_mask: vk::AccessFlags::SHADER_READ,
                    old_layout: vk::ImageLayout::GENERAL,
                    new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    src_queue_family_index: vk::QUEUE_FAMILY_EXTERNAL,
                    dst_queue_family_index: plane.queue_family,
                    image: plane.image,
                    subresource_range: color_subresource(),
                    ..Default::default()
                })
                .collect();
            first.device.cmd_pipeline_barrier(
                hal.raw_handle(),
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
            recorded = true;
        });
    }
    if !recorded {
        return Err("failed to record CUDA-Vulkan external acquire barrier".into());
    }
    queue.submit(std::iter::once(encoder.finish()));
    let retirement = SubmittedWorkRetirement::new(planes);
    queue.on_submitted_work_done(retirement.into_completion_callback());
    Ok(())
}

struct ExternalPlanesRelease(Vec<Arc<ExportedVulkanImage>>);

impl GpuFrameRelease for ExternalPlanesRelease {
    fn record(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder) {
        let Some(first) = self.0.first() else {
            return;
        };
        // SAFETY: `device` is verified to match `first.device` and `encoder` is
        // a fresh raw-only Vulkan encoder owned by `GpuVideoContext`.
        unsafe {
            let hal_device = device
                .as_hal::<wgpu::hal::api::Vulkan>()
                .expect("CUDA-Vulkan release requires wgpu's Vulkan backend");
            assert_eq!(
                hal_device.raw_device().handle(),
                first.device.handle(),
                "CUDA-Vulkan release encoder must belong to the owning Vulkan device"
            );
            encoder.as_hal_mut::<wgpu::hal::api::Vulkan, _, _>(|hal| {
                let hal = hal.expect("CUDA-Vulkan release requires a Vulkan command encoder");
                let barriers: Vec<vk::ImageMemoryBarrier> = self
                    .0
                    .iter()
                    .map(|plane| vk::ImageMemoryBarrier {
                        src_access_mask: vk::AccessFlags::SHADER_READ,
                        dst_access_mask: vk::AccessFlags::empty(),
                        old_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        new_layout: vk::ImageLayout::GENERAL,
                        src_queue_family_index: plane.queue_family,
                        dst_queue_family_index: vk::QUEUE_FAMILY_EXTERNAL,
                        image: plane.image,
                        subresource_range: color_subresource(),
                        ..Default::default()
                    })
                    .collect();
                first.device.cmd_pipeline_barrier(
                    hal.raw_handle(),
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
            });
        }
    }
}

/// Per-stream bounded pool of CUDA-Vulkan interop slots owned by the decoder
/// worker thread.
pub(super) struct CudaVulkanBridge {
    cap: CudaVulkanCapability,
    slots: Vec<Arc<CudaVulkanSlot>>,
}

impl CudaVulkanBridge {
    pub(super) fn new(cap: CudaVulkanCapability) -> Self {
        Self {
            cap,
            slots: Vec::with_capacity(CUDA_VULKAN_POOL_CAPACITY),
        }
    }

    /// True when every pool slot is still retained by Vulkan or the mailbox.
    pub(super) fn full(&self) -> bool {
        self.slots.len() >= CUDA_VULKAN_POOL_CAPACITY
            && self.slots.iter().all(|slot| Arc::strong_count(slot) > 1)
    }

    /// Copy one `memory:CUDAMemory` sample directly in VRAM into a free pooled
    /// Vulkan surface slot, returning `Ok(None)` under backpressure.
    pub(super) fn copy_from_buffer(
        &mut self,
        buffer: &gst::BufferRef,
        info: &gst_video::VideoInfo,
        format: VideoFrameFormat,
    ) -> Result<Option<Arc<CudaVulkanSlot>>, String> {
        if buffer.n_memory() == 0 {
            return Err("CUDA video buffer has no memory blocks".into());
        }
        let mem = buffer.peek_memory(0);
        let mem_ptr = mem.as_ptr() as *mut gst::ffi::GstMemory;
        let is_cuda = unsafe { (self.cap.runtime.gst_cuda.gst_is_cuda_memory)(mem_ptr) };
        if is_cuda == 0 {
            return Err("buffer advertised memory:CUDAMemory without GstCudaMemory".into());
        }

        // SAFETY: `gst_is_cuda_memory` confirmed `mem_ptr` is a `GstCudaMemory`.
        let raw_ctx = unsafe { (*(mem_ptr as *const GstCudaMemoryHeader)).context };
        let cuda_ctx = unsafe { GstCudaContextRef::retain(raw_ctx) }
            .ok_or_else(|| "GstCudaMemory has a null GstCudaContext".to_owned())?;

        let runtime = Arc::clone(&self.cap.runtime);
        let _ctx_guard = GstCudaContextGuard::push(&runtime.gst_cuda, &cuda_ctx)?;
        let active_uuid = runtime.driver.current_context_device_uuid()?;
        if active_uuid != self.cap.vulkan_uuid {
            return Err(
                "GStreamer CUDA decoder GPU UUID does not match the active Vulkan renderer GPU"
                    .into(),
            );
        }

        let key = CudaVulkanSlotKey {
            format,
            coded_width: info.width(),
            coded_height: info.height(),
            cuda_context: cuda_ctx.key(),
        };
        let Some(slot) = self.acquire_slot(key, &cuda_ctx)? else {
            return Ok(None);
        };

        let mapped = MappedCudaVideoFrame::map(info, buffer)?;
        let stream = resolve_cuda_stream(&runtime.gst_cuda, mem_ptr as *mut c_void);

        match &slot.planes {
            CudaVulkanPlanes::Packed(plane) => {
                let (src_ptr, src_pitch) = mapped.plane_ptr_and_stride(0)?;
                copy_plane_2d_async(&runtime.driver, src_ptr, src_pitch, plane, stream)?;
            }
            CudaVulkanPlanes::BiPlanar { luma, chroma, .. } => {
                let (y_ptr, y_pitch) = mapped.plane_ptr_and_stride(0)?;
                let (uv_ptr, uv_pitch) = mapped.plane_ptr_and_stride(1)?;
                copy_plane_2d_async(&runtime.driver, y_ptr, y_pitch, luma, stream)?;
                copy_plane_2d_async(&runtime.driver, uv_ptr, uv_pitch, chroma, stream)?;
            }
        }
        unsafe { (runtime.driver.cu_stream_synchronize)(stream) }.check("cuStreamSynchronize")?;
        Ok(Some(slot))
    }

    fn acquire_slot(
        &mut self,
        key: CudaVulkanSlotKey,
        cuda_ctx: &GstCudaContextRef,
    ) -> Result<Option<Arc<CudaVulkanSlot>>, String> {
        // Discard slots belonging to a previous resolution, format, or CUDA
        // context; any slot still held by Vulkan stays alive via its own `Arc`.
        self.slots.retain(|slot| slot.key == key);
        if let Some(reusable) = self.slots.iter().find(|slot| Arc::strong_count(slot) == 1) {
            return Ok(Some(Arc::clone(reusable)));
        }
        if self.slots.len() >= CUDA_VULKAN_POOL_CAPACITY {
            return Ok(None);
        }
        let slot = Arc::new(self.allocate_slot(key, cuda_ctx)?);
        self.slots.push(Arc::clone(&slot));
        Ok(Some(slot))
    }

    fn allocate_slot(
        &self,
        key: CudaVulkanSlotKey,
        cuda_ctx: &GstCudaContextRef,
    ) -> Result<CudaVulkanSlot, String> {
        let layout = plane_layout_for_format(key.format, key.coded_width, key.coded_height)?;
        let planes = match layout {
            PlaneLayout::Packed(spec) => {
                CudaVulkanPlanes::Packed(self.allocate_plane(spec, cuda_ctx)?)
            }
            PlaneLayout::BiPlanar {
                luma,
                chroma,
                format,
            } => {
                let luma = self.allocate_plane(luma, cuda_ctx)?;
                let chroma = self.allocate_plane(chroma, cuda_ctx)?;
                CudaVulkanPlanes::BiPlanar {
                    luma,
                    chroma,
                    format,
                }
            }
        };
        Ok(CudaVulkanSlot {
            id: CudaVulkanSlotId::next(),
            key,
            planes,
        })
    }

    fn allocate_plane(
        &self,
        spec: PlaneSpec,
        cuda_ctx: &GstCudaContextRef,
    ) -> Result<CudaVulkanPlane, String> {
        let (texture, vulkan, fd, allocation_size) =
            create_exported_vulkan_plane(&self.cap.device, &self.cap.queue, spec)?;
        let cuda = CudaPlaneMapping::import_in_current_context(
            Arc::clone(&self.cap.runtime),
            cuda_ctx.clone(),
            fd,
            allocation_size,
            spec,
        )?;
        Ok(CudaVulkanPlane {
            spec,
            cuda,
            texture,
            vulkan,
        })
    }
}

fn resolve_cuda_stream(gst_cuda: &GstCudaApi, cuda_mem: *mut c_void) -> CuStream {
    let (Some(get_stream), Some(get_handle)) = (
        gst_cuda.gst_cuda_memory_get_stream,
        gst_cuda.gst_cuda_stream_get_handle,
    ) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `gst_cuda_memory_get_stream` returns `[transfer: none] [nullable]`.
    let gst_stream = unsafe { get_stream(cuda_mem) };
    if gst_stream.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { get_handle(gst_stream) }
    }
}

fn copy_plane_2d_async(
    driver: &CudaDriverApi,
    src_ptr: CuDevicePtr,
    src_pitch: usize,
    dst: &CudaVulkanPlane,
    stream: CuStream,
) -> Result<(), String> {
    if src_pitch < dst.spec.width_in_bytes {
        return Err(format!(
            "CUDA source pitch {src_pitch} is smaller than plane width in bytes {}",
            dst.spec.width_in_bytes
        ));
    }
    let copy = CudaMemcpy2d {
        src_x_in_bytes: 0,
        src_y: 0,
        src_memory_type: CudaMemoryType::Device,
        src_host: std::ptr::null(),
        src_device: src_ptr,
        src_array: std::ptr::null_mut(),
        src_pitch,
        dst_x_in_bytes: 0,
        dst_y: 0,
        dst_memory_type: CudaMemoryType::Array,
        dst_host: std::ptr::null_mut(),
        dst_device: CuDevicePtr(0),
        dst_array: dst.cuda.array,
        dst_pitch: 0,
        width_in_bytes: dst.spec.width_in_bytes,
        height: dst.spec.height as usize,
    };
    unsafe { (driver.cu_memcpy_2d_async)(&copy, stream) }.check("cuMemcpy2DAsync")
}

#[cfg(test)]
#[path = "cuda_vulkan/tests/cuda_vulkan_test.rs"]
mod tests;
