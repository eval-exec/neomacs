//! Every render pipeline the renderer draws with, compiled for one device
//! and surface format.
//!
//! Compiling these pipelines is nearly all of a renderer's construction
//! cost: each one is a backend shader compile (Vulkan driver pipeline
//! creation, D3D12 DXIL, Metal library). A [`RenderPipelineSet`] holds only
//! `Send` wgpu objects, so the render thread can compile it on a worker and
//! keep serving its event loop, and [`RenderPipelineSet::compile`] compiles
//! the pipelines in parallel. [`super::WgpuRenderer`] is assembled from a
//! compiled set on the thread that owns it.

use std::num::NonZeroUsize;

use strum::{EnumCount, IntoEnumIterator};

use super::super::image_cache::ImageCache;
use super::{GlyphCoverageMask, Pipelines, background_blend};
use crate::vertex::{CoverageGlyphVertex, GlyphVertex, RectVertex, RoundedRectVertex};

/// The compiled pipelines and every bind group layout they were compiled
/// against. The renderer's caches bind with these same layouts.
pub struct RenderPipelineSet {
    pub(super) surface_format: wgpu::TextureFormat,
    pub(super) uniform_layout: wgpu::BindGroupLayout,
    pub(super) glyph_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) image_bind_group_layout: wgpu::BindGroupLayout,
    #[cfg(feature = "video")]
    pub(super) bi_planar_bind_group_layout: wgpu::BindGroupLayout,
    pub(super) pipelines: Pipelines,
    /// The styled box-border pipelines' inputs; they compile on first use.
    pub(super) styled_borders: super::styled_borders::StyledBorderInputs,
}

// The render thread compiles a set on a worker and moves it back.
const _: () = {
    const fn send<T: Send>() {}
    send::<RenderPipelineSet>();
};

/// The most threads one compile uses. Drivers serialize parts of pipeline
/// creation, so threads past this mostly wait.
const MAX_COMPILE_THREADS: usize = 8;

impl RenderPipelineSet {
    /// Compile every pipeline for SURFACE_FORMAT on DEVICE, in parallel.
    pub fn compile(device: &wgpu::Device, surface_format: wgpu::TextureFormat) -> Self {
        let inputs = PipelineInputs::new(device, surface_format);
        let threads = std::thread::available_parallelism()
            .map_or(1, NonZeroUsize::get)
            .clamp(1, MAX_COMPILE_THREADS.min(PipelineSlot::COUNT));
        let mut compiled = inputs.compile_all(threads);
        let styled_borders = inputs.styled_border_inputs();
        let mut take = |slot: PipelineSlot| {
            compiled[slot as usize]
                .take()
                .expect("compile_all compiles every slot once")
        };
        let pipelines = Pipelines {
            rect: take(PipelineSlot::Rect),
            background_rect: take(PipelineSlot::BackgroundRect),
            transition_background_add: take(PipelineSlot::TransitionBackgroundAdd),
            transition_composition_marked: take(PipelineSlot::TransitionCompositionMarked),
            transition_uncovered_background: take(PipelineSlot::TransitionUncoveredBackground),
            background_rounded_rect: take(PipelineSlot::BackgroundRoundedRect),
            rounded_rect: take(PipelineSlot::RoundedRect),
            rounded_fill: take(PipelineSlot::RoundedFill),
            corner_mask: take(PipelineSlot::CornerMask),
            glyph: take(PipelineSlot::Glyph),
            grayscale_glyph: take(PipelineSlot::GrayscaleGlyph),
            transparent_glyph: take(PipelineSlot::TransparentGlyph),
            subpixel_glyph: take(PipelineSlot::SubpixelGlyph),
            image: take(PipelineSlot::Image),
            surface_copy: take(PipelineSlot::SurfaceCopy),
            native_copy: take(PipelineSlot::NativeCopy),
            composition: take(PipelineSlot::Composition),
            crossfade_add: take(PipelineSlot::CrossfadeAdd),
            picture_interpolate: take(PipelineSlot::PictureInterpolate),
            #[cfg(feature = "video")]
            bi_planar_video: take(PipelineSlot::BiPlanarVideo),
            #[cfg(feature = "video")]
            packed_video_copy: take(PipelineSlot::PackedVideoCopy),
            #[cfg(feature = "video")]
            bi_planar_video_copy: take(PipelineSlot::BiPlanarVideoCopy),
            opaque_image: take(PipelineSlot::OpaqueImage),
            stencil_background_rect: take(PipelineSlot::StencilBackgroundRect),
            stencil_background_rounded_rect: take(PipelineSlot::StencilBackgroundRoundedRect),
            stencil_transparent_glyph: take(PipelineSlot::StencilTransparentGlyph),
            stencil_rect: take(PipelineSlot::StencilRect),
            stencil_rounded_rect: take(PipelineSlot::StencilRoundedRect),
            stencil_grayscale_glyph: take(PipelineSlot::StencilGrayscaleGlyph),
            stencil_subpixel_glyph: take(PipelineSlot::StencilSubpixelGlyph),
            stencil_image: take(PipelineSlot::StencilImage),
            #[cfg(feature = "video")]
            stencil_bi_planar_video: take(PipelineSlot::StencilBiPlanarVideo),
            stencil_opaque_image: take(PipelineSlot::StencilOpaqueImage),
            stencil_write: take(PipelineSlot::StencilWrite),
        };
        Self {
            surface_format,
            uniform_layout: inputs.uniform_layout,
            glyph_bind_group_layout: inputs.glyph_bind_group_layout,
            image_bind_group_layout: inputs.image_bind_group_layout,
            #[cfg(feature = "video")]
            bi_planar_bind_group_layout: inputs.bi_planar_bind_group_layout,
            pipelines,
            styled_borders,
        }
    }

    /// The surface format the pipelines target.
    pub fn surface_format(&self) -> wgpu::TextureFormat {
        self.surface_format
    }
}

/// One pipeline of [`Pipelines`]. [`PipelineInputs::build`] matches every
/// slot, and [`RenderPipelineSet::compile`] takes every slot into its field,
/// so a pipeline cannot be added to one without the other. Slots are listed
/// costliest first so the parallel compile starts the long ones early, and
/// [`PipelineSlot::program`] names the shader program each one compiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::EnumCount, strum::EnumIter)]
enum PipelineSlot {
    RoundedRect,
    RoundedFill,
    BackgroundRoundedRect,
    StencilBackgroundRoundedRect,
    StencilRoundedRect,
    CornerMask,
    StencilWrite,
    TransparentGlyph,
    GrayscaleGlyph,
    SubpixelGlyph,
    StencilTransparentGlyph,
    StencilGrayscaleGlyph,
    StencilSubpixelGlyph,
    Glyph,
    StencilOpaqueImage,
    OpaqueImage,
    Image,
    StencilImage,
    SurfaceCopy,
    NativeCopy,
    Composition,
    CrossfadeAdd,
    PictureInterpolate,
    TransitionCompositionMarked,
    Rect,
    BackgroundRect,
    TransitionBackgroundAdd,
    TransitionUncoveredBackground,
    StencilBackgroundRect,
    StencilRect,
    #[cfg(feature = "video")]
    BiPlanarVideo,
    #[cfg(feature = "video")]
    StencilBiPlanarVideo,
    #[cfg(feature = "video")]
    PackedVideoCopy,
    #[cfg(feature = "video")]
    BiPlanarVideoCopy,
}

impl PipelineSlot {
    /// The shader program this slot's pipeline compiles. NATIVE_COPY is the
    /// fragment [`PipelineInputs::native_copy_fragment`] picked for the
    /// target format.
    fn program(self, native_copy: ImageFragment) -> ShaderProgram {
        match self {
            Self::Rect
            | Self::BackgroundRect
            | Self::TransitionBackgroundAdd
            | Self::TransitionUncoveredBackground
            | Self::StencilBackgroundRect
            | Self::StencilRect => ShaderProgram::Rect,
            Self::RoundedRect
            | Self::RoundedFill
            | Self::BackgroundRoundedRect
            | Self::StencilBackgroundRoundedRect
            | Self::StencilRoundedRect
            | Self::CornerMask
            | Self::StencilWrite => ShaderProgram::RoundedRect,
            Self::Glyph => ShaderProgram::Glyph,
            Self::GrayscaleGlyph | Self::StencilGrayscaleGlyph => ShaderProgram::GrayscaleCoverage,
            Self::TransparentGlyph | Self::StencilTransparentGlyph => {
                ShaderProgram::TransparentCoverage
            }
            Self::SubpixelGlyph | Self::StencilSubpixelGlyph => ShaderProgram::SubpixelCoverage,
            Self::Image | Self::StencilImage => ShaderProgram::Image(ImageFragment::Main),
            Self::OpaqueImage | Self::StencilOpaqueImage => {
                ShaderProgram::Image(ImageFragment::Opaque)
            }
            Self::SurfaceCopy
            | Self::Composition
            | Self::CrossfadeAdd
            | Self::PictureInterpolate
            | Self::TransitionCompositionMarked => ShaderProgram::Image(ImageFragment::Copy),
            Self::NativeCopy => ShaderProgram::Image(native_copy),
            #[cfg(feature = "video")]
            Self::BiPlanarVideo | Self::StencilBiPlanarVideo => ShaderProgram::BiPlanarVideo,
            #[cfg(feature = "video")]
            Self::PackedVideoCopy => ShaderProgram::PackedVideoCopy,
            #[cfg(feature = "video")]
            Self::BiPlanarVideoCopy => ShaderProgram::BiPlanarVideoCopy,
        }
    }
}

/// The fragment entry point of `image.wgsl` an image pipeline runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ImageFragment {
    /// Texture alpha times vertex alpha.
    Main,
    /// Vertex alpha only, for XRGB/BGRX textures whose alpha byte is 0.
    Opaque,
    /// The texel unchanged.
    Copy,
    /// The texel encoded for an sRGB target.
    Native,
}

impl ImageFragment {
    fn entry_point(self) -> &'static str {
        match self {
            Self::Main => "fs_main",
            Self::Opaque => "fs_main_opaque",
            Self::Copy => "fs_copy",
            Self::Native => "fs_native",
        }
    }
}

/// The shader module and entry points a pipeline compiles. Blend, stencil
/// and target state are not part of it.
///
/// Pipelines of one program share their backend shader compile when the
/// backend caches compiled stages: wgpu-hal's DX12 backend keys its cache by
/// generated HLSL, entry point and stage. If two such pipelines compile at
/// once, both miss the cache, and DX12's FXC compiles the same shader twice.
/// [`CompilePlan`] therefore compiles one pipeline per program first and the
/// rest after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShaderProgram {
    Rect,
    RoundedRect,
    Glyph,
    GrayscaleCoverage,
    TransparentCoverage,
    SubpixelCoverage,
    Image(ImageFragment),
    #[cfg(feature = "video")]
    BiPlanarVideo,
    #[cfg(feature = "video")]
    PackedVideoCopy,
    #[cfg(feature = "video")]
    BiPlanarVideoCopy,
}

/// Which slots compile first. The first slot of each program, in
/// [`PipelineSlot`] order, leads it; the program's other slots follow their
/// leader and are queued only once it has compiled.
struct CompilePlan {
    leaders: Vec<PipelineSlot>,
    /// Indexed by a leader's slot index.
    followers: Vec<Vec<PipelineSlot>>,
}

impl CompilePlan {
    fn new(program: impl Fn(PipelineSlot) -> ShaderProgram) -> Self {
        let mut leaders: Vec<PipelineSlot> = Vec::new();
        let mut followers = vec![Vec::new(); PipelineSlot::COUNT];
        for slot in PipelineSlot::iter() {
            match leaders
                .iter()
                .find(|leader| program(**leader) == program(slot))
            {
                Some(leader) => followers[*leader as usize].push(slot),
                None => leaders.push(slot),
            }
        }
        Self { leaders, followers }
    }

    fn followers_of(&self, slot: PipelineSlot) -> &[PipelineSlot] {
        &self.followers[slot as usize]
    }

    /// Run BUILD once for every slot on up to THREADS threads (the calling
    /// thread included), each follower after its leader. A panicking BUILD
    /// stops the schedule and is re-raised here.
    fn run<T: Send>(
        &self,
        threads: usize,
        build: &(dyn Fn(PipelineSlot) -> T + Sync),
    ) -> Vec<(PipelineSlot, T)> {
        let schedule = Schedule::new(self);
        let work = || {
            let mut done = Vec::new();
            while let Some(claim) = schedule.claim() {
                done.push((claim.slot, build(claim.slot)));
            }
            done
        };
        std::thread::scope(|scope| {
            let helpers: Vec<_> = (1..threads)
                .map(|_| {
                    std::thread::Builder::new()
                        .name("gpu-pipelines".into())
                        .spawn_scoped(scope, work)
                })
                // A helper that cannot start leaves its share to the others.
                .filter_map(Result::ok)
                .collect();
            let mut finished = work();
            for helper in helpers {
                // A panicking compile is a wgpu validation error; surface it.
                finished.extend(
                    helper
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                );
            }
            finished
        })
    }
}

/// The shared queue of one [`CompilePlan::run`].
struct Schedule<'p> {
    plan: &'p CompilePlan,
    state: std::sync::Mutex<ScheduleState>,
    changed: std::sync::Condvar,
}

struct ScheduleState {
    /// Slots whose leader, if any, has compiled.
    ready: std::collections::VecDeque<PipelineSlot>,
    /// Slots not yet compiled, claimed or not.
    unfinished: usize,
    /// A claimed slot's build panicked; nobody claims again.
    aborted: bool,
}

impl<'p> Schedule<'p> {
    fn new(plan: &'p CompilePlan) -> Self {
        Self {
            plan,
            state: std::sync::Mutex::new(ScheduleState {
                ready: plan.leaders.iter().copied().collect(),
                unfinished: PipelineSlot::COUNT,
                aborted: false,
            }),
            changed: std::sync::Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ScheduleState> {
        // No code that can panic runs under the lock, so a poisoned state
        // is still consistent.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The next slot to build, waiting while every unfinished slot is a
    /// follower of a leader still compiling. None once every slot is built
    /// or the schedule was aborted.
    fn claim(&self) -> Option<Claim<'_, 'p>> {
        let mut state = self.lock();
        loop {
            if state.aborted {
                return None;
            }
            if let Some(slot) = state.ready.pop_front() {
                return Some(Claim {
                    schedule: self,
                    slot,
                });
            }
            if state.unfinished == 0 {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// A slot one thread is building. Dropping it after the build releases the
/// slot's followers; dropping it while the build unwinds aborts the
/// schedule, so no thread waits for a leader that never finishes.
struct Claim<'s, 'p> {
    schedule: &'s Schedule<'p>,
    slot: PipelineSlot,
}

impl Drop for Claim<'_, '_> {
    fn drop(&mut self) {
        let mut state = self.schedule.lock();
        if std::thread::panicking() {
            state.aborted = true;
        } else {
            state
                .ready
                .extend(self.schedule.plan.followers_of(self.slot).iter().copied());
            state.unfinished -= 1;
        }
        drop(state);
        self.schedule.changed.notify_all();
    }
}

/// The shaders, layouts and fixed states the pipelines share.
struct PipelineInputs<'device> {
    device: &'device wgpu::Device,
    target_format: wgpu::TextureFormat,
    uniform_layout: wgpu::BindGroupLayout,
    glyph_bind_group_layout: wgpu::BindGroupLayout,
    image_bind_group_layout: wgpu::BindGroupLayout,
    #[cfg(feature = "video")]
    bi_planar_bind_group_layout: wgpu::BindGroupLayout,
    rect_shader: wgpu::ShaderModule,
    rounded_rect_shader: wgpu::ShaderModule,
    glyph_shader: wgpu::ShaderModule,
    coverage_glyph_shader: wgpu::ShaderModule,
    image_shader: wgpu::ShaderModule,
    #[cfg(feature = "video")]
    bi_planar_video_shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    glyph_pipeline_layout: wgpu::PipelineLayout,
    image_pipeline_layout: wgpu::PipelineLayout,
    #[cfg(feature = "video")]
    bi_planar_video_pipeline_layout: wgpu::PipelineLayout,
    /// Content pipelines pass only where stencil == reference.
    stencil_read_state: wgpu::DepthStencilState,
}

impl<'device> PipelineInputs<'device> {
    fn new(device: &'device wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Uniform Bind Group Layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let rect_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Rect Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/rect.wgsl").into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Rect Pipeline Layout"),
            bind_group_layouts: &[Some(&uniform_layout)],
            immediate_size: 0,
        });
        // SDF-based rounded borders.
        let rounded_rect_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Rounded Rect Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/rounded_rect.wgsl").into()),
        });
        let glyph_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Glyph Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/glyph.wgsl").into()),
        });
        let coverage_glyph_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Coverage Glyph Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/glyph_coverage.wgsl").into()),
        });
        // Per-glyph texture.
        let glyph_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Glyph Bind Group Layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
        // Uniform + glyph texture.
        let glyph_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Glyph Pipeline Layout"),
                bind_group_layouts: &[Some(&uniform_layout), Some(&glyph_bind_group_layout)],
                immediate_size: 0,
            });
        let image_bind_group_layout = ImageCache::create_bind_group_layout(device);
        let image_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Image Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/image.wgsl").into()),
        });
        // Uniform + image texture.
        let image_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Image Pipeline Layout"),
                bind_group_layouts: &[Some(&uniform_layout), Some(&image_bind_group_layout)],
                immediate_size: 0,
            });
        #[cfg(feature = "video")]
        let bi_planar_bind_group_layout =
            neomacs_video::VideoSamplingResources::create_bi_planar_bind_group_layout(device);
        #[cfg(feature = "video")]
        let bi_planar_video_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Bi-planar Video Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../shaders/video_biplanar.wgsl").into()),
        });
        #[cfg(feature = "video")]
        let bi_planar_video_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Bi-planar Video Pipeline Layout"),
                bind_group_layouts: &[Some(&uniform_layout), Some(&bi_planar_bind_group_layout)],
                immediate_size: 0,
            });
        let stencil_read_state = wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Stencil8,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState {
                front: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Keep,
                },
                back: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Keep,
                },
                read_mask: 0xFF,
                write_mask: 0x00,
            },
            bias: wgpu::DepthBiasState::default(),
        };
        Self {
            device,
            target_format,
            uniform_layout,
            glyph_bind_group_layout,
            image_bind_group_layout,
            #[cfg(feature = "video")]
            bi_planar_bind_group_layout,
            rect_shader,
            rounded_rect_shader,
            glyph_shader,
            coverage_glyph_shader,
            image_shader,
            #[cfg(feature = "video")]
            bi_planar_video_shader,
            pipeline_layout,
            glyph_pipeline_layout,
            image_pipeline_layout,
            #[cfg(feature = "video")]
            bi_planar_video_pipeline_layout,
            stencil_read_state,
        }
    }

    /// Compile every slot on THREADS threads (the caller's among them),
    /// indexed by slot.
    fn compile_all(&self, threads: usize) -> Vec<Option<wgpu::RenderPipeline>> {
        let plan = CompilePlan::new(|slot| slot.program(self.native_copy_fragment()));
        let mut compiled: Vec<Option<wgpu::RenderPipeline>> = std::iter::repeat_with(|| None)
            .take(PipelineSlot::COUNT)
            .collect();
        for (slot, pipeline) in plan.run(threads, &|slot| self.build(slot)) {
            compiled[slot as usize] = Some(pipeline);
        }
        compiled
    }

    /// The image fragment entry NativeCopy uses: an sRGB target encodes
    /// in the shader, any other copies the texel through.
    fn native_copy_fragment(&self) -> ImageFragment {
        if self.target_format.is_srgb() {
            ImageFragment::Native
        } else {
            ImageFragment::Copy
        }
    }

    fn build(&self, slot: PipelineSlot) -> wgpu::RenderPipeline {
        let stencil = || Some(self.stencil_read_state.clone());
        // Crossfades are a weighted sum of two complete premultiplied pictures,
        // not source-over layers (which would change their background opacity).
        let additive = wgpu::BlendState {
            color: ADDITIVE_COMPONENT,
            alpha: ADDITIVE_COMPONENT,
        };
        match slot {
            PipelineSlot::Rect => self.rect("rect", wgpu::BlendState::ALPHA_BLENDING, None),
            PipelineSlot::BackgroundRect => {
                self.rect("background_rect", background_blend(false), None)
            }
            PipelineSlot::RoundedRect => {
                self.rounded("rounded_rect", wgpu::BlendState::ALPHA_BLENDING, None)
            }
            // SDF fills emit premultiplied RGB; leave border blending unchanged.
            PipelineSlot::RoundedFill => self.rounded(
                "rounded_fill",
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
                None,
            ),
            PipelineSlot::BackgroundRoundedRect => {
                self.rounded("background_rounded_rect", background_blend(true), None)
            }
            PipelineSlot::CornerMask => self.corner_mask(),
            PipelineSlot::Glyph => self.glyph(),
            PipelineSlot::GrayscaleGlyph => {
                self.coverage(GlyphCoverageMask::Grayscale, None, false)
            }
            PipelineSlot::TransparentGlyph => {
                self.coverage(GlyphCoverageMask::Grayscale, None, true)
            }
            PipelineSlot::SubpixelGlyph => self.coverage(GlyphCoverageMask::Subpixel, None, false),
            PipelineSlot::Image => self.image(
                Some(wgpu::BlendState::ALPHA_BLENDING),
                ImageFragment::Main,
                None,
            ),
            PipelineSlot::SurfaceCopy => self.image(None, ImageFragment::Copy, None),
            PipelineSlot::NativeCopy => self.image(None, self.native_copy_fragment(), None),
            PipelineSlot::Composition => self.image(
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                ImageFragment::Copy,
                None,
            ),
            PipelineSlot::TransitionBackgroundAdd => {
                self.rect("Transition Background Complement", additive, None)
            }
            PipelineSlot::CrossfadeAdd => self.image(Some(additive), ImageFragment::Copy, None),
            // A pane patch replaces a fraction of the already placed
            // destination with the same fraction of its old picture. The
            // destination weight comes from the pane's fade, never from the
            // old texture's pixel alpha.
            PipelineSlot::PictureInterpolate => self.image(
                Some(wgpu::BlendState {
                    color: INTERPOLATE_COMPONENT,
                    alpha: INTERPOLATE_COMPONENT,
                }),
                ImageFragment::Copy,
                None,
            ),
            #[cfg(feature = "video")]
            PipelineSlot::BiPlanarVideo => super::create_bi_planar_video_pipeline(
                self.device,
                &self.bi_planar_video_shader,
                &self.bi_planar_video_pipeline_layout,
                self.target_format,
                None,
                "Bi-planar Video Pipeline",
            ),
            #[cfg(feature = "video")]
            PipelineSlot::PackedVideoCopy => super::create_video_copy_pipeline(
                self.device,
                &self.image_shader,
                &self.image_pipeline_layout,
                crate::video_cache::VIDEO_CHANNEL_FORMAT,
                "Packed Video Shader-channel Copy Pipeline",
            ),
            #[cfg(feature = "video")]
            PipelineSlot::BiPlanarVideoCopy => super::create_video_copy_pipeline(
                self.device,
                &self.bi_planar_video_shader,
                &self.bi_planar_video_pipeline_layout,
                crate::video_cache::VIDEO_CHANNEL_FORMAT,
                "Bi-planar Video Shader-channel Copy Pipeline",
            ),
            // For XRGB/BGRX DMA-BUF textures where alpha=0x00: fs_main_opaque
            // ignores texture alpha and uses vertex alpha instead.
            PipelineSlot::OpaqueImage => self.opaque_image("Opaque Image Pipeline", None),
            // Transition coverage: every rasterized picture fragment marks its
            // pixel, then the frame background fills only unmarked pixels.
            PipelineSlot::TransitionCompositionMarked => self.image(
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                ImageFragment::Copy,
                Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Stencil8,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState {
                        front: TRANSITION_MARK_FACE,
                        back: TRANSITION_MARK_FACE,
                        read_mask: 0xFF,
                        write_mask: 0xFF,
                    },
                    bias: wgpu::DepthBiasState::default(),
                }),
            ),
            PipelineSlot::TransitionUncoveredBackground => self.rect(
                "Transition Uncovered Background",
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
                stencil(),
            ),
            PipelineSlot::StencilBackgroundRect => self.rect(
                "Stencil background_rect",
                background_blend(false),
                stencil(),
            ),
            PipelineSlot::StencilBackgroundRoundedRect => self.rounded(
                "Stencil background_rounded_rect",
                background_blend(true),
                stencil(),
            ),
            PipelineSlot::StencilTransparentGlyph => {
                self.coverage(GlyphCoverageMask::Grayscale, stencil(), true)
            }
            PipelineSlot::StencilRect => {
                self.rect("Stencil rect", wgpu::BlendState::ALPHA_BLENDING, stencil())
            }
            PipelineSlot::StencilRoundedRect => self.rounded(
                "Stencil rounded_rect",
                wgpu::BlendState::ALPHA_BLENDING,
                stencil(),
            ),
            PipelineSlot::StencilGrayscaleGlyph => {
                self.coverage(GlyphCoverageMask::Grayscale, stencil(), false)
            }
            PipelineSlot::StencilSubpixelGlyph => {
                self.coverage(GlyphCoverageMask::Subpixel, stencil(), false)
            }
            PipelineSlot::StencilImage => self.stencil_image(),
            #[cfg(feature = "video")]
            PipelineSlot::StencilBiPlanarVideo => super::create_bi_planar_video_pipeline(
                self.device,
                &self.bi_planar_video_shader,
                &self.bi_planar_video_pipeline_layout,
                self.target_format,
                stencil(),
                "Stencil Bi-planar Video Pipeline",
            ),
            PipelineSlot::StencilOpaqueImage => {
                self.opaque_image("Stencil Opaque Image Pipeline", stencil())
            }
            PipelineSlot::StencilWrite => self.stencil_write(),
        }
    }

    fn rect(
        &self,
        label: &str,
        blend: wgpu::BlendState,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> wgpu::RenderPipeline {
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.rect_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(RectVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.rect_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil,
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }

    fn rounded(
        &self,
        label: &str,
        blend: wgpu::BlendState,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> wgpu::RenderPipeline {
        rounded_rect_pipeline(
            self.device,
            &RoundedRectShader {
                module: &self.rounded_rect_shader,
                layout: &self.pipeline_layout,
                target_format: self.target_format,
            },
            label,
            blend,
            depth_stencil,
            BorderShading::Solid,
        )
    }

    /// What the box-border pipelines with styled borders compile from, for
    /// [`super::styled_borders::StyledBorders`] to compile on first use.
    fn styled_border_inputs(&self) -> super::styled_borders::StyledBorderInputs {
        super::styled_borders::StyledBorderInputs {
            device: self.device.clone(),
            module: self.rounded_rect_shader.clone(),
            layout: self.pipeline_layout.clone(),
            target_format: self.target_format,
            stencil_read_state: self.stencil_read_state.clone(),
        }
    }

    /// The SDF rounded rect shader with a blend that multiplies the
    /// destination by the source alpha, clipping window corners.
    fn corner_mask(&self) -> wgpu::RenderPipeline {
        let mask = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::SrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Corner Mask Pipeline"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.rounded_rect_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(RoundedRectVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.rounded_rect_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        // dst = dst * src_alpha (mask mode)
                        blend: Some(wgpu::BlendState {
                            color: mask,
                            alpha: mask,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil: None,
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }

    fn glyph(&self) -> wgpu::RenderPipeline {
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Glyph Pipeline"),
                layout: Some(&self.glyph_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.glyph_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(GlyphVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.glyph_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil: None,
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }

    fn coverage(
        &self,
        mask: GlyphCoverageMask,
        stencil: Option<wgpu::DepthStencilState>,
        transparent: bool,
    ) -> wgpu::RenderPipeline {
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Coverage Glyph Pipeline"),
                layout: Some(&self.glyph_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.coverage_glyph_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(CoverageGlyphVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.coverage_glyph_shader,
                    entry_point: Some(if transparent {
                        "fs_transparent"
                    } else {
                        mask.fragment_entry_point()
                    }),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        blend: transparent.then_some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil: stencil,
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }

    /// Image pipelines sample RGBA textures with the glyph vertex format.
    fn image(
        &self,
        blend: Option<wgpu::BlendState>,
        fragment: ImageFragment,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> wgpu::RenderPipeline {
        self.image_pipeline("Image Pipeline", blend, fragment, depth_stencil)
    }

    fn opaque_image(
        &self,
        label: &str,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> wgpu::RenderPipeline {
        self.image_pipeline(
            label,
            Some(wgpu::BlendState::ALPHA_BLENDING),
            ImageFragment::Opaque,
            depth_stencil,
        )
    }

    fn stencil_image(&self) -> wgpu::RenderPipeline {
        self.image_pipeline(
            "Stencil Image Pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
            ImageFragment::Main,
            Some(self.stencil_read_state.clone()),
        )
    }

    fn image_pipeline(
        &self,
        label: &str,
        blend: Option<wgpu::BlendState>,
        fragment: ImageFragment,
        depth_stencil: Option<wgpu::DepthStencilState>,
    ) -> wgpu::RenderPipeline {
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&self.image_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.image_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(GlyphVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.image_shader,
                    entry_point: Some(fragment.entry_point()),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil,
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }

    /// Writes the clip shape to the stencil, with no color output.
    fn stencil_write(&self) -> wgpu::RenderPipeline {
        let replace = wgpu::StencilFaceState {
            compare: wgpu::CompareFunction::Always,
            fail_op: wgpu::StencilOperation::Keep,
            depth_fail_op: wgpu::StencilOperation::Keep,
            pass_op: wgpu::StencilOperation::Replace,
        };
        self.device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Stencil Write Pipeline"),
                layout: Some(&self.pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &self.rounded_rect_shader,
                    entry_point: Some("vs_main"),
                    buffers: &[Some(RoundedRectVertex::desc())],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.rounded_rect_shader,
                    entry_point: Some("fs_main"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: self.target_format,
                        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::empty(),
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: TRIANGLES,
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: wgpu::TextureFormat::Stencil8,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Always),
                    stencil: wgpu::StencilState {
                        front: replace,
                        back: replace,
                        read_mask: 0xFF,
                        write_mask: 0xFF,
                    },
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: SINGLE_SAMPLE,
                cache: None,
                multiview_mask: None,
            })
    }
}

const TRIANGLES: wgpu::PrimitiveState = wgpu::PrimitiveState {
    topology: wgpu::PrimitiveTopology::TriangleList,
    strip_index_format: None,
    front_face: wgpu::FrontFace::Ccw,
    cull_mode: None,
    polygon_mode: wgpu::PolygonMode::Fill,
    unclipped_depth: false,
    conservative: false,
};

const SINGLE_SAMPLE: wgpu::MultisampleState = wgpu::MultisampleState {
    count: 1,
    mask: !0,
    alpha_to_coverage_enabled: false,
};

const ADDITIVE_COMPONENT: wgpu::BlendComponent = wgpu::BlendComponent {
    src_factor: wgpu::BlendFactor::One,
    dst_factor: wgpu::BlendFactor::One,
    operation: wgpu::BlendOperation::Add,
};

const INTERPOLATE_COMPONENT: wgpu::BlendComponent = wgpu::BlendComponent {
    src_factor: wgpu::BlendFactor::One,
    dst_factor: wgpu::BlendFactor::OneMinusConstant,
    operation: wgpu::BlendOperation::Add,
};

const TRANSITION_MARK_FACE: wgpu::StencilFaceState = wgpu::StencilFaceState {
    compare: wgpu::CompareFunction::Always,
    fail_op: wgpu::StencilOperation::Keep,
    depth_fail_op: wgpu::StencilOperation::Keep,
    pass_op: wgpu::StencilOperation::Replace,
};

/// Which border styles a rounded-rect pipeline's fragment shader draws:
/// the value of `rounded_rect.wgsl`'s `STYLED_BORDERS` override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BorderShading {
    /// Every border solid. The backend compiles the solid path only.
    Solid,
    /// Every style `style_params.x` names. The backend compiles all of them.
    Styled,
}

impl BorderShading {
    fn constants(self) -> &'static [(&'static str, f64)] {
        match self {
            Self::Solid => &[("STYLED_BORDERS", 0.0)],
            Self::Styled => &[("STYLED_BORDERS", 1.0)],
        }
    }
}

/// The rounded-rect shader module and the layout and target it compiles for.
pub(super) struct RoundedRectShader<'a> {
    pub(super) module: &'a wgpu::ShaderModule,
    pub(super) layout: &'a wgpu::PipelineLayout,
    pub(super) target_format: wgpu::TextureFormat,
}

/// A rounded-rect pipeline: SDF fills and borders from `rounded_rect.wgsl`.
pub(super) fn rounded_rect_pipeline(
    device: &wgpu::Device,
    shader: &RoundedRectShader<'_>,
    label: &str,
    blend: wgpu::BlendState,
    depth_stencil: Option<wgpu::DepthStencilState>,
    shading: BorderShading,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(shader.layout),
        vertex: wgpu::VertexState {
            module: shader.module,
            entry_point: Some("vs_main"),
            buffers: &[Some(RoundedRectVertex::desc())],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader.module,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: shader.target_format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: shading.constants(),
                ..Default::default()
            },
        }),
        primitive: TRIANGLES,
        depth_stencil,
        multisample: SINGLE_SAMPLE,
        cache: None,
        multiview_mask: None,
    })
}

#[cfg(test)]
#[path = "tests/pipeline_set_test.rs"]
mod tests;
