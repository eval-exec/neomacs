//! NVDEC can lend GL textures but not DMA-BUFs. NVIDIA's EGL export can
//! produce tiled modifiers that Vulkan cannot import. Allocate in the other
//! direction and blit into a GBM surface with a mutually supported layout.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gl::prelude::*;
use glow::HasContext;
use gstreamer as gst;
use gstreamer_gl as gl;
use khronos_egl as egl;

use super::frame::{DmaBufObject, DmaBufPlane, DmaBufSurface};
use crate::sampling::LinuxDrmDevice;

const CAPACITY: usize = 6;

pub(super) struct Bridge {
    device: gbm::Device<File>,
    modifiers: Arc<[u64]>,
    pool: SurfacePool,
}

#[derive(Default)]
struct SurfacePool {
    surfaces: Vec<PoolSlot>,
}

struct PoolSlot {
    size: (u32, u32),
    surface: Arc<DmaBufSurface>,
}

impl SurfacePool {
    // Only the decoder worker can acquire a slot. Once a slot is free it
    // stays available until this worker pulls and copies the next sample.
    fn full(&self) -> bool {
        self.surfaces.len() == CAPACITY
            && self
                .surfaces
                .iter()
                .all(|slot| Arc::strong_count(&slot.surface) > 1)
    }

    fn acquire(
        &mut self,
        size: (u32, u32),
        allocate: impl FnOnce() -> Result<DmaBufSurface, String>,
    ) -> Result<Option<Arc<DmaBufSurface>>, String> {
        // A resize invalidates unused slots, not the leases still being
        // sampled by Vulkan. Count those against the same global limit.
        self.surfaces
            .retain(|slot| slot.size == size || Arc::strong_count(&slot.surface) > 1);
        if let Some(slot) = self
            .surfaces
            .iter()
            .find(|slot| slot.size == size && Arc::strong_count(&slot.surface) == 1)
        {
            return Ok(Some(Arc::clone(&slot.surface)));
        }
        if self.surfaces.len() == CAPACITY {
            return Ok(None);
        }
        let slot = Arc::new(allocate()?);
        self.surfaces.push(PoolSlot {
            size,
            surface: Arc::clone(&slot),
        });
        Ok(Some(slot))
    }
}

impl Bridge {
    pub(super) fn full(&self) -> bool {
        self.pool.full()
    }

    pub(super) fn open(node: LinuxDrmDevice, modifiers: Arc<[u64]>) -> Option<Self> {
        let path = node.render_node();
        if LinuxDrmDevice::from_path(&path) != Some(node) {
            return None;
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "GBM needs a read/write device descriptor, not a file publication"
        )]
        let device =
            gbm::Device::new(File::options().read(true).write(true).open(path).ok()?).ok()?;
        Some(Self {
            device,
            modifiers,
            pool: SurfacePool::default(),
        })
    }

    fn allocate(
        device: &gbm::Device<File>,
        modifiers: &[u64],
        width: u32,
        height: u32,
    ) -> Result<DmaBufSurface, String> {
        let bo = device
            .create_buffer_object_with_modifiers2::<()>(
                width,
                height,
                gbm::Format::Abgr8888,
                modifiers.iter().copied().map(gbm::Modifier::from),
                gbm::BufferObjectFlags::RENDERING,
            )
            .map_err(|e| e.to_string())?;
        let modifier = u64::from(bo.modifier());
        if bo.plane_count() != 1 || !modifiers.contains(&modifier) {
            return Err("unexpected GBM plane layout".into());
        }
        // The exported fd holds a reference independent of the GBM handle.
        Ok(DmaBufSurface {
            fourcc: u32::from_le_bytes(*b"AB24"),
            objects: vec![DmaBufObject {
                fd: bo.fd().map_err(|e| e.to_string())?,
                modifier,
            }],
            planes: vec![DmaBufPlane {
                object_index: 0,
                stride: bo.stride(),
                offset: bo.offset(0),
            }],
        })
    }

    pub(super) fn copy(
        &mut self,
        buffer: &gst::BufferRef,
        info: &gstreamer_video::VideoInfo,
    ) -> Result<Option<Arc<DmaBufSurface>>, String> {
        let size = (info.width(), info.height());
        let Some(target) = self.pool.acquire(size, || {
            Self::allocate(&self.device, &self.modifiers, size.0, size.1)
        })?
        else {
            return Ok(None);
        };
        let frame = gl::GLVideoFrameRef::from_buffer_ref_readable(buffer, info)
            .map_err(|e| e.to_string())?;
        let memory = frame.memory(0).map_err(|e| e.to_string())?;
        let context = memory.context();
        if context.gl_version() < (3, 0)
            || memory.texture_target() != gl::GLTextureTarget::_2d
            || !context.gl_platform().contains(gl::GLPlatform::EGL)
        {
            return Err("GL transfer requires a 2D texture on EGL with GL 3 or newer".into());
        }
        if let Some(sync) = buffer.meta::<gl::GLSyncMeta>() {
            sync.wait(context);
        }
        let src = std::num::NonZeroU32::new(memory.texture_id()).ok_or("invalid GL texture")?;
        let mut result = Err("GL thread unavailable".to_string());
        // thread_add is synchronous: the GL frame remains mapped and the
        // destination fd remains owned across the whole callback.
        context.thread_add(|ctx| {
            result = blit(ctx, glow::NativeTexture(src), &target, size);
        });
        result?;
        Ok(Some(target))
    }
}

// The packed Vulkan view and frame metadata both assume sRGB.
fn gl_caps() -> gst::Caps {
    gst::Caps::builder("video/x-raw")
        .features(["memory:GLMemory"])
        .field("format", "RGBA")
        .field("colorimetry", "sRGB")
        .field("texture-target", "2D")
        .build()
}

/// Probe only a local file, before processing playback commands. The filter
/// requires GL input (no CPU upload). gldownload passes GL through until the
/// existing bounded renegotiation path requests system memory.
pub(super) fn preroll(
    pipeline: &gst::Element,
    appsink: &gstreamer_app::AppSink,
    stop: &AtomicBool,
) -> Result<(), String> {
    let bin = gst::Bin::new();
    let convert = gst::ElementFactory::make("glcolorconvert")
        .build()
        .map_err(|e| e.to_string())?;
    let download = gst::ElementFactory::make("gldownload")
        .build()
        .map_err(|e| e.to_string())?;
    bin.add_many([&convert, &download])
        .map_err(|e| e.to_string())?;
    convert.link(&download).map_err(|e| e.to_string())?;
    let pad = gst::GhostPad::with_target(&convert.static_pad("sink").ok_or("no GL input")?)
        .map_err(|e| e.to_string())?;
    bin.add_pad(&pad).map_err(|e| e.to_string())?;
    bin.add(appsink).map_err(|e| e.to_string())?;
    let attempt = || -> Result<(), String> {
        let caps = gl_caps();
        appsink.set_caps(Some(&caps));
        download.link(appsink).map_err(|e| e.to_string())?;
        pipeline.set_property("video-sink", &bin);
        pipeline
            .set_state(gst::State::Paused)
            .map_err(|e| e.to_string())?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
            let (result, state, _) = pipeline.state(gst::ClockTime::from_mseconds(50));
            result.map_err(|e| e.to_string())?;
            if state == gst::State::Paused {
                return Ok(());
            }
        }
        Err("GL preroll timed out or cancelled".into())
    };
    let result = attempt();
    if result.is_err() {
        let _ = pipeline.set_state(gst::State::Null);
        let _ = bin.remove(appsink);
    }
    result
}

// EGL_EXT_image_dma_buf_import and EGL_EXT_image_dma_buf_import_modifiers.
const LINUX_DMA_BUF_EXT: u32 = 0x3270;
const DRM_FOURCC: usize = 0x3271;
const PLANE_FD: usize = 0x3272;
const PLANE_OFFSET: usize = 0x3273;
const PLANE_PITCH: usize = 0x3274;
const MODIFIER_LO: usize = 0x3443;
const MODIFIER_HI: usize = 0x3444;

fn blit(
    ctx: &gl::GLContext,
    src: glow::NativeTexture,
    target: &DmaBufSurface,
    size: (u32, u32),
) -> Result<(), String> {
    let display = egl::API
        .get_current_display()
        .ok_or("no current EGL display")?;
    let extensions = egl::API
        .query_string(Some(display), egl::EXTENSIONS)
        .map_err(|e| e.to_string())?;
    if !extensions
        .to_bytes()
        .split(|b| *b == b' ')
        .any(|e| e == b"EGL_EXT_image_dma_buf_import_modifiers")
    {
        return Err("EGL cannot import DRM modifiers".into());
    }
    let object = &target.objects[0];
    let plane = &target.planes[0];
    let attrs = [
        egl::WIDTH as usize,
        size.0 as usize,
        egl::HEIGHT as usize,
        size.1 as usize,
        DRM_FOURCC,
        target.fourcc as usize,
        PLANE_FD,
        object.fd.as_raw_fd() as usize,
        PLANE_OFFSET,
        plane.offset as usize,
        PLANE_PITCH,
        plane.stride as usize,
        MODIFIER_LO,
        object.modifier as u32 as usize,
        MODIFIER_HI,
        (object.modifier >> 32) as usize,
        egl::ATTRIB_NONE,
    ];
    // SAFETY: EGL_LINUX_DMA_BUF_EXT requires EGL_NO_CONTEXT and a null
    // client buffer; all plane metadata refers to the live GBM allocation.
    let image = unsafe {
        egl::API.create_image(
            display,
            egl::Context::from_ptr(egl::NO_CONTEXT),
            LINUX_DMA_BUF_EXT,
            egl::ClientBuffer::from_ptr(std::ptr::null_mut()),
            &attrs,
        )
    }
    .map_err(|e| e.to_string())?;
    thread_local! { static GL:std::cell::OnceCell<glow::Context> = const {std::cell::OnceCell::new()}; }
    let result = GL.with(|slot| {
        // SAFETY: GStreamer runs this callback on its own current GL context.
        let gl = slot.get_or_init(|| unsafe {
            glow::Context::from_loader_function(|name| ctx.proc_address(name) as *const _)
        });
        draw(gl, src, image, size)
    });
    let _ = egl::API.destroy_image(display, image);
    result
}

// This context is shared with GStreamer. Clear prior errors, but never
// spin on a lost context or a driver that keeps returning errors.
fn clear_prior_errors(mut get_error: impl FnMut() -> u32) -> Result<(), String> {
    for _ in 0..16 {
        match get_error() {
            glow::NO_ERROR => return Ok(()),
            glow::CONTEXT_LOST => return Err("GL context lost".into()),
            error => tracing::debug!(error, "GL error predating video transfer"),
        }
    }
    Err("could not clear prior GL errors".into())
}

fn draw(
    gl: &glow::Context,
    src: glow::NativeTexture,
    image: egl::Image,
    size: (u32, u32),
) -> Result<(), String> {
    let target = egl::API
        .get_proc_address("glEGLImageTargetTexture2DOES")
        .ok_or("missing GL_OES_EGL_image")?;
    // SAFETY: the source is mapped on this current GL context, the EGLImage
    // is live until return, and all temporary GL names are local to it.
    unsafe {
        let target: unsafe extern "system" fn(u32, *mut std::ffi::c_void) =
            std::mem::transmute(target);
        clear_prior_errors(|| gl.get_error())?;
        let texture = gl.create_texture()?;
        let mut fbos = Vec::new();
        let old_read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
        let old_draw = gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING);
        let old_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
        let scissor = gl.is_enabled(glow::SCISSOR_TEST);
        let result = (|| {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            target(glow::TEXTURE_2D, image.as_ptr());
            for (bind, tex) in [
                (glow::READ_FRAMEBUFFER, src),
                (glow::DRAW_FRAMEBUFFER, texture),
            ] {
                let fbo = gl.create_framebuffer()?;
                fbos.push(fbo);
                gl.bind_framebuffer(bind, Some(fbo));
                gl.framebuffer_texture_2d(
                    bind,
                    glow::COLOR_ATTACHMENT0,
                    glow::TEXTURE_2D,
                    Some(tex),
                    0,
                );
                if gl.check_framebuffer_status(bind) != glow::FRAMEBUFFER_COMPLETE {
                    return Err("incomplete video framebuffer".into());
                }
            }
            gl.disable(glow::SCISSOR_TEST);
            let (w, h) = (size.0 as i32, size.1 as i32);
            gl.blit_framebuffer(
                0,
                0,
                w,
                h,
                0,
                0,
                w,
                h,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            // Complete the producer write before handing ownership to Vulkan.
            gl.finish();
            let err = gl.get_error();
            if err != glow::NO_ERROR {
                return Err(format!("GL video transfer error {err:#x}"));
            }
            Ok(())
        })();
        if scissor {
            gl.enable(glow::SCISSOR_TEST);
        }
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, old_read);
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, old_draw);
        gl.bind_texture(glow::TEXTURE_2D, old_tex);
        for fbo in fbos {
            gl.delete_framebuffer(fbo);
        }
        gl.delete_texture(texture);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surface() -> Result<DmaBufSurface, String> {
        Ok(DmaBufSurface {
            objects: vec![],
            planes: vec![],
            fourcc: u32::from_le_bytes(*b"AB24"),
        })
    }

    #[test]
    fn bounded_pool_waits_for_last_lease_before_reuse() {
        let mut pool = SurfacePool::default();
        let mut leases: Vec<_> = (0..CAPACITY)
            .map(|_| pool.acquire((32, 32), surface).unwrap().unwrap())
            .collect();
        let last = leases.pop().unwrap();
        let id = Arc::as_ptr(&last);
        let retained = Arc::clone(&last);
        drop(last);
        assert!(
            pool.acquire((32, 32), || panic!("pool exceeded capacity"))
                .unwrap()
                .is_none()
        );
        assert!(pool.full());
        drop(retained);
        assert!(!pool.full());
        let reused = pool
            .acquire((32, 32), || panic!("allocated instead of reusing"))
            .unwrap()
            .unwrap();
        assert_eq!(Arc::as_ptr(&reused), id);
    }

    #[test]
    fn resize_does_not_recycle_incompatible_buffers_or_cache_failures() {
        let mut pool = SurfacePool::default();
        drop(pool.acquire((32, 32), surface).unwrap());
        assert!(
            pool.acquire((64, 32), || Err("allocation failed".into()))
                .is_err()
        );
        assert!(pool.surfaces.is_empty());
        assert!(pool.acquire((64, 32), surface).unwrap().is_some());
    }

    #[test]
    fn resizing_counts_leases_from_every_generation() {
        let mut pool = SurfacePool::default();
        let mut leases: Vec<_> = (0..CAPACITY)
            .map(|i| pool.acquire((32 + i as u32, 32), surface).unwrap().unwrap())
            .collect();
        assert!(pool.acquire((128, 32), surface).unwrap().is_none());
        drop(leases.remove(0));
        let replacement = pool.acquire((128, 32), surface).unwrap().unwrap();
        assert!(pool.acquire((256, 32), surface).unwrap().is_none());
        drop(replacement);
    }

    #[test]
    fn packed_gl_output_requires_srgb() {
        gst::init().unwrap();
        assert_eq!(
            gl_caps()
                .structure(0)
                .unwrap()
                .get::<String>("colorimetry")
                .unwrap(),
            "sRGB"
        );
    }

    #[test]
    fn shared_context_drains_only_prior_errors_and_stops_on_loss() {
        let mut errors = [
            glow::INVALID_OPERATION,
            glow::INVALID_VALUE,
            glow::NO_ERROR,
            glow::OUT_OF_MEMORY,
        ]
        .into_iter();
        clear_prior_errors(|| errors.next().unwrap()).unwrap();
        assert_eq!(errors.next(), Some(glow::OUT_OF_MEMORY));
        assert!(clear_prior_errors(|| glow::CONTEXT_LOST).is_err());
        assert!(clear_prior_errors(|| glow::INVALID_OPERATION).is_err());
    }
}
