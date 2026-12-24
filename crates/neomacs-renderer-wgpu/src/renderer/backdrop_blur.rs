//! Lazily-compiled GPU Dual Kawase backdrop blur engine.
//!
//! Architecture:
//! - **Zero cost when disabled:** neither WGSL pipelines, dynamic uniform
//!   rings, nor mip-pyramid textures are created until a frame actually
//!   submits at least one [`BackdropBlurRegion`].
//! - **Per-snapshot pyramid caching:** callers wrap a rendered root texture in
//!   a frame-scoped [`BackdropSource`] carrying a unique monotonic
//!   [`BackdropEpoch`]. Multiple consumers sampling the same snapshot at the
//!   same quantized physical radius (e.g. frosted mode-line + Corfu +
//!   Corfu-popupinfo) run the Dual Kawase pyramid **once** and reuse `levels[0]`.
//! - **Zero steady-state uniform allocations:** Kawase pass uniforms and
//!   composite uniforms stream through persistent [`DynamicUniformRing`]
//!   buffers (`has_dynamic_offset: true`) uploaded in one `queue.write_buffer`
//!   call per submission.
//! - **Budget-governed RAII targets:** mip levels allocate through
//!   [`FullFrameTexture::allocate`] under [`UnpooledTexture::BackdropBlurPyramid`]
//!   after checking [`GpuBudget::can_admit_backdrop_blur_pyramid`], and
//!   [`BackdropBlurPass::release_targets`] frees and retires them immediately
//!   when blur becomes inactive.

use std::marker::PhantomData;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::atomic::{AtomicU64, Ordering};

use bytemuck::{Pod, Zeroable};
use neomacs_display_protocol::{BackdropMaterial, FrameRect, KawaseBlurPlan};

use super::SnapshotSize;
use super::full_frame_texture::FullFrameTexture;
use super::gpu_budget::{GpuBudget, GpuBudgetOwner, UnpooledTexture};
use super::scissor::SurfaceScissor;
use super::snapshot_pool::texture_bytes;

/// Monotonic identifier minted once per freshly rendered root backdrop picture.
///
/// Carrying a unique epoch prevents cross-frame stale pyramid cache hits even
/// when a `SnapshotLease` slot is recycled by `CompositionRing` or rewritten
/// in an offscreen test.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BackdropEpoch(NonZeroU64);

impl BackdropEpoch {
    #[must_use]
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let raw = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(raw).unwrap_or(NonZeroU64::MIN))
    }
}

/// Frame-scoped proof that `view` holds an immutable rendered backdrop picture
/// for the lifetime of this frame's blur consumers.
#[derive(Clone, Copy)]
pub struct BackdropSource<'a> {
    view: &'a wgpu::TextureView,
    size: SnapshotSize,
    epoch: BackdropEpoch,
}

impl<'a> BackdropSource<'a> {
    #[must_use]
    pub fn new(view: &'a wgpu::TextureView, size: SnapshotSize) -> Self {
        Self {
            view,
            size,
            epoch: BackdropEpoch::next(),
        }
    }

    #[must_use]
    pub const fn view(self) -> &'a wgpu::TextureView {
        self.view
    }

    #[must_use]
    pub const fn size(self) -> SnapshotSize {
        self.size
    }

    #[must_use]
    pub const fn epoch(self) -> BackdropEpoch {
        self.epoch
    }
}

/// Diagnostic counters exposed for regression tests and frame telemetry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackdropBlurStats {
    /// Number of Dual Kawase mip-pyramid runs executed.
    pub pyramid_passes: u64,
    /// Number of batches that reused a cached pyramid for the same
    /// `(BackdropEpoch, surface_size, quantized_physical_radius)`.
    pub pyramid_cache_hits: u64,
    /// Number of backdrop regions composited onto a destination target.
    pub composite_draws: u64,
    /// Number of persistent dynamic uniform buffer allocations (grows on
    /// demand; 0 on steady-state frames).
    pub uniform_buffer_allocations: u64,
}

/// One frosted-glass / Gaussian-blurred UI surface to composite from the live
/// rendered backdrop texture onto the destination frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropBlurRegion {
    /// Destination bounds in logical pixels (surface-local coordinates).
    pub rect: FrameRect,
    /// Optional GPU scissor clip in logical pixels (e.g. child-frame `clip_in_root`),
    /// preserving true corner-radius geometry when a child frame is clipped by
    /// the root viewport.
    pub clip: Option<FrameRect>,
    /// Rounded corner radius in logical pixels (`0.0` for sharp rectangles).
    pub corner_radius: f32,
    /// Validated blur material (strictly positive radius, saturation, tint, dither).
    pub material: BackdropMaterial,
    /// Overall surface opacity (`0.0..=1.0`, e.g. child-frame open/close fade).
    pub opacity: f32,
    /// Optional 1px top/bottom specular glass hairline opacity (`0.0` disables;
    /// used on frosted-glass mode-lines after blur so hairlines remain crisp).
    pub glass_edge_opacity: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct KawasePassUniforms {
    halfpixel: [f32; 2],
    offset: f32,
    _pad: f32,
}

const _: () = assert!(std::mem::size_of::<KawasePassUniforms>() == 16);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct BackdropCompositeUniforms {
    surface_size: [f32; 2],
    corner_radius: f32,
    opacity: f32,
    rect: [f32; 4],
    tint: [f32; 4],
    saturation: f32,
    noise_opacity: f32,
    glass_edge_opacity: f32,
    _pad: f32,
}

const _: () = assert!(std::mem::size_of::<BackdropCompositeUniforms>() == 64);

fn align_up(value: u32, alignment: u32) -> u32 {
    let align = alignment.max(1);
    value.div_ceil(align).saturating_mul(align)
}

/// Persistent GPU uniform buffer with dynamic offsets (`has_dynamic_offset: true`)
/// so steady-state Dual Kawase passes and composite draws perform zero per-frame
/// buffer or bind-group allocations.
struct DynamicUniformRing<T: Pod> {
    label: &'static str,
    stride: u32,
    capacity: usize,
    buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    staging: Vec<u8>,
    _marker: PhantomData<T>,
}

impl<T: Pod> DynamicUniformRing<T> {
    fn new(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        label: &'static str,
        initial_capacity: usize,
    ) -> Self {
        let alignment = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = align_up(std::mem::size_of::<T>() as u32, alignment);
        let capacity = initial_capacity.max(1);
        let (buffer, bind_group) = Self::allocate(device, layout, label, stride, capacity);
        Self {
            label,
            stride,
            capacity,
            buffer,
            bind_group,
            staging: Vec::with_capacity(capacity * stride as usize),
            _marker: PhantomData,
        }
    }

    fn allocate(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        label: &'static str,
        stride: u32,
        capacity: usize,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let size = (stride as u64).saturating_mul(capacity as u64);
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: wgpu::BufferSize::new(std::mem::size_of::<T>() as u64),
                }),
            }],
        });
        (buffer, bind_group)
    }

    fn clear(&mut self) {
        self.staging.clear();
    }

    /// Stage one uniform struct and return its dynamic byte offset.
    fn push(&mut self, value: &T) -> u32 {
        let offset = self.staging.len() as u32;
        let stride = self.stride as usize;
        let bytes = bytemuck::bytes_of(value);
        self.staging.extend_from_slice(bytes);
        if stride > bytes.len() {
            self.staging
                .resize(self.staging.len() + (stride - bytes.len()), 0);
        }
        offset
    }

    /// Upload all staged uniforms in one `queue.write_buffer` call, growing
    /// the GPU buffer geometrically if this frame exceeded current capacity.
    /// Returns `true` if a new GPU buffer was allocated.
    fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
    ) -> bool {
        if self.staging.is_empty() {
            return false;
        }
        let needed_slots = self.staging.len() / self.stride as usize;
        let mut reallocated = false;
        if needed_slots > self.capacity {
            let new_capacity = needed_slots.next_power_of_two().max(self.capacity * 2);
            let (buffer, bind_group) =
                Self::allocate(device, layout, self.label, self.stride, new_capacity);
            self.buffer = buffer;
            self.bind_group = bind_group;
            self.capacity = new_capacity;
            reallocated = true;
        }
        queue.write_buffer(&self.buffer, 0, &self.staging);
        reallocated
    }

    fn bind_group(&self) -> &wgpu::BindGroup {
        &self.bind_group
    }
}

struct BlurPipelines {
    kawase_texture_layout: wgpu::BindGroupLayout,
    composite_texture_layout: wgpu::BindGroupLayout,
    kawase_uniform_layout: wgpu::BindGroupLayout,
    composite_uniform_layout: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
    downsample: wgpu::RenderPipeline,
    upsample: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
    kawase_ring: DynamicUniformRing<KawasePassUniforms>,
    composite_ring: DynamicUniformRing<BackdropCompositeUniforms>,
}

impl BlurPipelines {
    fn compile(
        device: &wgpu::Device,
        target_format: wgpu::TextureFormat,
        stats: &mut BackdropBlurStats,
    ) -> Self {
        let kawase_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Dual Kawase Blur Shader"),
            source: wgpu::ShaderSource::Wgsl(
                include_str!("../shaders/dual_kawase_blur.wgsl").into(),
            ),
        });
        let composite_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Backdrop Blur Composite Shader"),
            source: wgpu::ShaderSource::Wgsl(
                include_str!("../shaders/backdrop_composite.wgsl").into(),
            ),
        });

        let kawase_texture_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Dual Kawase Texture Layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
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

        let composite_texture_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Backdrop Composite Texture Layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            multisampled: false,
                            view_dimension: wgpu::TextureViewDimension::D2,
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        let kawase_uniform_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Dual Kawase Pass Uniform Layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<
                            KawasePassUniforms,
                        >() as u64),
                    },
                    count: None,
                }],
            });

        let composite_uniform_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Backdrop Composite Uniform Layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<
                            BackdropCompositeUniforms,
                        >() as u64),
                    },
                    count: None,
                }],
            });

        let kawase_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Dual Kawase Pipeline Layout"),
                bind_group_layouts: &[Some(&kawase_texture_layout), Some(&kawase_uniform_layout)],
                immediate_size: 0,
            });

        let composite_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Backdrop Composite Pipeline Layout"),
                bind_group_layouts: &[
                    Some(&composite_texture_layout),
                    Some(&composite_uniform_layout),
                ],
                immediate_size: 0,
            });

        let make_kawase_pipeline = |label: &str, entry_point: &str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&kawase_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &kawase_shader,
                    entry_point: Some("vs_fullscreen"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &kawase_shader,
                    entry_point: Some(entry_point),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target_format,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        let downsample = make_kawase_pipeline("Dual Kawase Downsample Pipeline", "fs_downsample");
        let upsample = make_kawase_pipeline("Dual Kawase Upsample Pipeline", "fs_upsample");

        // Composite shader mixes `sharp_texture` and `glass` in premultiplied
        // linear space (`mix(sharp, glass, mask)`) and writes the exact RGBA
        // result with `BlendState::REPLACE`, preserving translucent
        // `alpha-background < 100` surfaces without forcing `dst.a = 1.0`.
        let composite = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Backdrop Blur Composite Pipeline"),
            layout: Some(&composite_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &composite_shader,
                entry_point: Some("vs_composite_rect"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &composite_shader,
                entry_point: Some("fs_composite_backdrop"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Dual Kawase Linear Sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let kawase_ring = DynamicUniformRing::new(
            device,
            &kawase_uniform_layout,
            "Dual Kawase Pass Uniform Ring",
            16,
        );
        let composite_ring = DynamicUniformRing::new(
            device,
            &composite_uniform_layout,
            "Backdrop Composite Uniform Ring",
            16,
        );
        stats.uniform_buffer_allocations += 2;

        Self {
            kawase_texture_layout,
            composite_texture_layout,
            kawase_uniform_layout,
            composite_uniform_layout,
            linear_sampler,
            downsample,
            upsample,
            composite,
            kawase_ring,
            composite_ring,
        }
    }

    fn bind_kawase_source(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Dual Kawase Source Bind Group"),
            layout: &self.kawase_texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        })
    }

    fn bind_composite_textures(
        &self,
        device: &wgpu::Device,
        blurred_view: &wgpu::TextureView,
        sharp_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Backdrop Composite Texture Bind Group"),
            layout: &self.composite_texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(blurred_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(sharp_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.linear_sampler),
                },
            ],
        })
    }
}

struct PyramidTexture {
    texture: FullFrameTexture,
    bind_group: wgpu::BindGroup,
}

impl PyramidTexture {
    fn new(
        device: &wgpu::Device,
        pipelines: &BlurPipelines,
        format: wgpu::TextureFormat,
        width: NonZeroU32,
        height: NonZeroU32,
    ) -> Option<Self> {
        let size = SnapshotSize::new(width.get(), height.get())?;
        let texture = FullFrameTexture::allocate(
            device,
            UnpooledTexture::BackdropBlurPyramid,
            "Dual Kawase Pyramid Level",
            size,
            format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let bind_group = pipelines.bind_kawase_source(device, texture.view());
        Some(Self {
            texture,
            bind_group,
        })
    }

    fn view(&self) -> &wgpu::TextureView {
        self.texture.view()
    }
}

/// Reusable mip-pyramid textures owned by [`BackdropBlurPass`].
struct BlurPyramid {
    source_size: SnapshotSize,
    levels: Vec<PyramidTexture>,
}

/// Cache key proving `pyramid.levels[0]` already holds the blurred output for
/// one `(BackdropEpoch, surface_size, quantized_physical_radius)` tuple.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedPyramidKey {
    epoch: BackdropEpoch,
    surface_size: SnapshotSize,
    radius_key: u32,
}

/// Per-epoch cached source bind groups so multiple consumers on the same frame
/// (e.g. frosted mode-line + multiple translucent child frames) create zero
/// extra texture bind groups.
struct CachedSourceBindings {
    epoch: BackdropEpoch,
    kawase_source_bg: wgpu::BindGroup,
    composite_tex_bg: Option<wgpu::BindGroup>,
}

enum ScheduledBatch {
    /// Run Dual Kawase downsample + upsample passes, then composite draws.
    RunPyramid {
        level_count: usize,
        downsample_offsets: Vec<u32>,
        upsample_offsets: Vec<u32>,
        composite_draws: Vec<(u32, SurfaceScissor)>,
        cache_key: CachedPyramidKey,
    },
    /// Pyramid already holds the exact blurred output for this `(epoch, radius)`.
    ReusePyramid {
        composite_draws: Vec<(u32, SurfaceScissor)>,
    },
}

/// Lazy GPU Dual Kawase blur pass owner.
pub(crate) struct BackdropBlurPass {
    target_format: wgpu::TextureFormat,
    pipelines: Option<BlurPipelines>,
    pyramid: Option<BlurPyramid>,
    cached_pyramid_key: Option<CachedPyramidKey>,
    cached_source: Option<CachedSourceBindings>,
    stats: BackdropBlurStats,
}

impl BackdropBlurPass {
    #[must_use]
    pub(crate) const fn new(target_format: wgpu::TextureFormat) -> Self {
        Self {
            target_format,
            pipelines: None,
            pyramid: None,
            cached_pyramid_key: None,
            cached_source: None,
            stats: BackdropBlurStats {
                pyramid_passes: 0,
                pyramid_cache_hits: 0,
                composite_draws: 0,
                uniform_buffer_allocations: 0,
            },
        }
    }

    #[must_use]
    pub(crate) const fn stats(&self) -> BackdropBlurStats {
        self.stats
    }

    /// Release all mip-pyramid GPU textures immediately when no blur is active
    /// and retire their GPU budget census entry.
    pub(crate) fn release_targets(&mut self, budget: &mut GpuBudget) {
        self.cached_pyramid_key = None;
        self.cached_source = None;
        if self.pyramid.take().is_some() {
            budget.retire_full_frame_texture(
                GpuBudgetOwner::Renderer,
                UnpooledTexture::BackdropBlurPyramid,
            );
        }
    }

    fn plan_bytes(plan: &KawaseBlurPlan, format: wgpu::TextureFormat) -> u64 {
        plan.levels().iter().fold(0u64, |acc, level| {
            let Some(size) = SnapshotSize::new(level.width.get(), level.height.get()) else {
                return acc;
            };
            acc.saturating_add(texture_bytes(size, format))
        })
    }

    /// Ensure `pyramid` has at least `plan.levels().len()` textures sized for
    /// `source_size`, respecting [`GpuBudget::can_admit_backdrop_blur_pyramid`].
    /// Returns `true` if a new pyramid was allocated (invalidating cached
    /// `composite_tex_bg`), or `None` if GPU budget refused admission.
    fn ensure_pyramid(
        pyramid: &mut Option<BlurPyramid>,
        device: &wgpu::Device,
        pipelines: &BlurPipelines,
        budget: &mut GpuBudget,
        format: wgpu::TextureFormat,
        source_size: SnapshotSize,
        plan: &KawaseBlurPlan,
    ) -> Option<bool> {
        let needs_rebuild = match pyramid.as_ref() {
            Some(existing) => {
                existing.source_size != source_size || existing.levels.len() < plan.levels().len()
            }
            None => true,
        };
        if !needs_rebuild {
            return Some(false);
        }
        let needed_bytes = Self::plan_bytes(plan, format);
        if !budget.can_admit_backdrop_blur_pyramid(needed_bytes) {
            tracing::debug!(
                needed_bytes,
                in_use_bytes = budget.in_use_bytes(),
                limit_bytes = budget.limit_bytes().get(),
                "skipping backdrop blur pyramid allocation: GPU budget limit reached"
            );
            if pyramid.take().is_some() {
                budget.retire_full_frame_texture(
                    GpuBudgetOwner::Renderer,
                    UnpooledTexture::BackdropBlurPyramid,
                );
            }
            return None;
        }
        let levels: Vec<PyramidTexture> = plan
            .levels()
            .iter()
            .filter_map(|level| {
                PyramidTexture::new(device, pipelines, format, level.width, level.height)
            })
            .collect();
        if levels.len() < plan.levels().len() || levels.is_empty() {
            return None;
        }
        budget.record_backdrop_blur_pyramid(levels.iter().map(|level| &level.texture));
        *pyramid = Some(BlurPyramid {
            source_size,
            levels,
        });
        Some(true)
    }

    /// Encode the Dual Kawase blur pyramid (reusing cached output whenever
    /// `(source.epoch(), source.size(), radius)` already ran) and composite
    /// each [`BackdropBlurRegion`] onto `destination_view`, returning the
    /// finished command buffer for the caller to submit.
    ///
    /// **Submission contract:** because `kawase_ring` and `composite_ring`
    /// upload from offset `0` via `queue.write_buffer`, callers must submit
    /// the returned `CommandBuffer` before invoking `render_regions` again.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_regions(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        budget: &mut GpuBudget,
        source: BackdropSource<'_>,
        destination_view: &wgpu::TextureView,
        scale_factor: f32,
        regions: &[BackdropBlurRegion],
    ) -> Option<wgpu::CommandBuffer> {
        if regions.is_empty() {
            return None;
        }
        let surface_size = source.size();
        let source_w = NonZeroU32::new(surface_size.width())?;
        let source_h = NonZeroU32::new(surface_size.height())?;
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let full_scissor = SurfaceScissor::intersect(
            (0, 0, surface_size.width(), surface_size.height()),
            surface_size.width(),
            surface_size.height(),
        )?;

        let stats = &mut self.stats;
        let pipelines = self
            .pipelines
            .get_or_insert_with(|| BlurPipelines::compile(device, self.target_format, stats));

        let radius_key = |region: &BackdropBlurRegion| -> u32 {
            (region.material.radius.scaled_physical_px(scale) * 4.0).round() as u32
        };

        // Pre-scan visible regions to find the deepest pyramid required by any
        // batch in this call and ensure the pyramid BEFORE scheduling
        // `ReusePyramid` vs `RunPyramid`. If reallocation happens here, the
        // new textures are blank so `cached_pyramid_key` MUST be invalidated
        // before any earlier batch decides to reuse them.
        let mut deepest_plan: Option<KawaseBlurPlan> = None;
        for region in regions {
            let opacity = region.opacity.clamp(0.0, 1.0);
            if opacity <= 0.0 {
                continue;
            }
            let raw = region.rect.raw();
            if raw.width <= 0.0 || raw.height <= 0.0 {
                continue;
            }
            if let Some(clip) = region.clip
                && SurfaceScissor::from_logical_rect(
                    clip,
                    scale,
                    surface_size.width(),
                    surface_size.height(),
                )
                .is_none()
            {
                continue;
            }
            let physical_radius = region.material.radius.scaled_physical_px(scale);
            let plan = KawaseBlurPlan::plan(source_w, source_h, physical_radius);
            if !plan.levels().is_empty()
                && deepest_plan
                    .as_ref()
                    .is_none_or(|existing| existing.levels().len() < plan.levels().len())
            {
                deepest_plan = Some(plan);
            }
        }
        let deepest_plan = deepest_plan?;

        let pyramid_rebuilt = match Self::ensure_pyramid(
            &mut self.pyramid,
            device,
            pipelines,
            budget,
            self.target_format,
            surface_size,
            &deepest_plan,
        ) {
            Some(rebuilt) => rebuilt,
            None => {
                self.cached_pyramid_key = None;
                self.cached_source = None;
                return None;
            }
        };
        if pyramid_rebuilt {
            self.cached_pyramid_key = None;
        }

        pipelines.kawase_ring.clear();
        pipelines.composite_ring.clear();

        // Phase 1: plan batches and stage every uniform into the persistent
        // dynamic rings before uploading once per submission.
        let mut scheduled: Vec<ScheduledBatch> = Vec::new();
        let mut planned_pyramid_key = self.cached_pyramid_key;

        let mut start = 0;
        while start < regions.len() {
            let key_radius = radius_key(&regions[start]);
            let mut end = start + 1;
            while end < regions.len() && radius_key(&regions[end]) == key_radius {
                end += 1;
            }
            let batch = &regions[start..end];
            start = end;

            let mut composite_draws: Vec<(u32, SurfaceScissor)> = Vec::with_capacity(batch.len());
            for region in batch {
                let opacity = region.opacity.clamp(0.0, 1.0);
                if opacity <= 0.0 {
                    continue;
                }
                let raw = region.rect.raw();
                if raw.width <= 0.0 || raw.height <= 0.0 {
                    continue;
                }
                let scissor = match region.clip {
                    Some(clip) => {
                        let Some(s) = SurfaceScissor::from_logical_rect(
                            clip,
                            scale,
                            surface_size.width(),
                            surface_size.height(),
                        ) else {
                            continue;
                        };
                        s
                    }
                    None => full_scissor,
                };
                let uniforms = BackdropCompositeUniforms {
                    surface_size: [surface_size.width() as f32, surface_size.height() as f32],
                    corner_radius: (region.corner_radius.max(0.0) * scale),
                    opacity,
                    rect: [
                        raw.x * scale,
                        raw.y * scale,
                        raw.width * scale,
                        raw.height * scale,
                    ],
                    tint: [
                        region.material.tint.r,
                        region.material.tint.g,
                        region.material.tint.b,
                        region.material.tint.a.clamp(0.0, 1.0),
                    ],
                    saturation: region.material.saturation.get(),
                    noise_opacity: region.material.noise_opacity.get(),
                    glass_edge_opacity: region.glass_edge_opacity.clamp(0.0, 1.0),
                    _pad: 0.0,
                };
                let offset = pipelines.composite_ring.push(&uniforms);
                composite_draws.push((offset, scissor));
            }
            if composite_draws.is_empty() {
                continue;
            }

            let cache_key = CachedPyramidKey {
                epoch: source.epoch(),
                surface_size,
                radius_key: key_radius,
            };
            if planned_pyramid_key == Some(cache_key) {
                scheduled.push(ScheduledBatch::ReusePyramid { composite_draws });
                continue;
            }

            let physical_radius = batch[0].material.radius.scaled_physical_px(scale);
            let plan = KawaseBlurPlan::plan(source_w, source_h, physical_radius);
            let level_count = plan.levels().len();
            if level_count == 0 {
                continue;
            }

            let mut downsample_offsets = Vec::with_capacity(level_count);
            for level in plan.levels() {
                let offset = pipelines.kawase_ring.push(&KawasePassUniforms {
                    halfpixel: [
                        0.5 / level.width.get() as f32,
                        0.5 / level.height.get() as f32,
                    ],
                    offset: plan.downsample_offset(),
                    _pad: 0.0,
                });
                downsample_offsets.push(offset);
            }
            let mut upsample_offsets = Vec::with_capacity(level_count.saturating_sub(1));
            for idx in (0..level_count.saturating_sub(1)).rev() {
                let dst = &plan.levels()[idx];
                let offset = pipelines.kawase_ring.push(&KawasePassUniforms {
                    halfpixel: [0.5 / dst.width.get() as f32, 0.5 / dst.height.get() as f32],
                    offset: plan.upsample_offset(),
                    _pad: 0.0,
                });
                upsample_offsets.push(offset);
            }

            planned_pyramid_key = Some(cache_key);
            scheduled.push(ScheduledBatch::RunPyramid {
                level_count,
                downsample_offsets,
                upsample_offsets,
                composite_draws,
                cache_key,
            });
        }

        if scheduled.is_empty() {
            return None;
        }

        let Some(pyramid) = self.pyramid.as_ref() else {
            return None;
        };
        if pyramid.levels.is_empty() {
            return None;
        }

        // Refresh epoch-cached source bindings only when `epoch` changes or
        // the pyramid was freshly reallocated.
        let need_new_source_bindings = self
            .cached_source
            .as_ref()
            .is_none_or(|cached| cached.epoch != source.epoch());
        if need_new_source_bindings {
            self.cached_source = Some(CachedSourceBindings {
                epoch: source.epoch(),
                kawase_source_bg: pipelines.bind_kawase_source(device, source.view()),
                composite_tex_bg: Some(pipelines.bind_composite_textures(
                    device,
                    pyramid.levels[0].view(),
                    source.view(),
                )),
            });
        } else if pyramid_rebuilt && let Some(cached) = self.cached_source.as_mut() {
            cached.composite_tex_bg = Some(pipelines.bind_composite_textures(
                device,
                pyramid.levels[0].view(),
                source.view(),
            ));
        }

        // Phase 2: upload both dynamic rings in at most two `queue.write_buffer` calls.
        if pipelines
            .kawase_ring
            .upload(device, queue, &pipelines.kawase_uniform_layout)
        {
            self.stats.uniform_buffer_allocations += 1;
        }
        if pipelines
            .composite_ring
            .upload(device, queue, &pipelines.composite_uniform_layout)
        {
            self.stats.uniform_buffer_allocations += 1;
        }

        let Some(cached_source) = self.cached_source.as_ref() else {
            return None;
        };
        let Some(composite_tex_bg) = cached_source.composite_tex_bg.as_ref() else {
            return None;
        };

        // Phase 3: encode GPU passes using dynamic offsets (zero allocations).
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Dual Kawase Backdrop Blur Encoder"),
        });

        let levels = &pyramid.levels;
        for batch in scheduled {
            match batch {
                ScheduledBatch::RunPyramid {
                    level_count,
                    downsample_offsets,
                    upsample_offsets,
                    composite_draws,
                    cache_key,
                } => {
                    for (idx, &dyn_offset) in downsample_offsets.iter().enumerate() {
                        let src_bg = if idx == 0 {
                            &cached_source.kawase_source_bg
                        } else {
                            &levels[idx - 1].bind_group
                        };
                        let dst = &levels[idx];
                        Self::encode_kawase_pass(
                            &mut encoder,
                            &pipelines.downsample,
                            src_bg,
                            pipelines.kawase_ring.bind_group(),
                            dyn_offset,
                            dst.view(),
                            "Dual Kawase Downsample",
                        );
                    }
                    for (step, &dyn_offset) in upsample_offsets.iter().enumerate() {
                        let idx = level_count - 2 - step;
                        let src = &levels[idx + 1];
                        let dst = &levels[idx];
                        Self::encode_kawase_pass(
                            &mut encoder,
                            &pipelines.upsample,
                            &src.bind_group,
                            pipelines.kawase_ring.bind_group(),
                            dyn_offset,
                            dst.view(),
                            "Dual Kawase Upsample",
                        );
                    }
                    Self::encode_composite_pass(
                        &mut encoder,
                        &pipelines.composite,
                        composite_tex_bg,
                        pipelines.composite_ring.bind_group(),
                        destination_view,
                        &composite_draws,
                    );
                    self.cached_pyramid_key = Some(cache_key);
                    self.stats.pyramid_passes += 1;
                    self.stats.composite_draws += composite_draws.len() as u64;
                }
                ScheduledBatch::ReusePyramid { composite_draws } => {
                    Self::encode_composite_pass(
                        &mut encoder,
                        &pipelines.composite,
                        composite_tex_bg,
                        pipelines.composite_ring.bind_group(),
                        destination_view,
                        &composite_draws,
                    );
                    self.stats.pyramid_cache_hits += 1;
                    self.stats.composite_draws += composite_draws.len() as u64;
                }
            }
        }

        Some(encoder.finish())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_kawase_pass(
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        src_bind_group: &wgpu::BindGroup,
        uniform_bind_group: &wgpu::BindGroup,
        dynamic_offset: u32,
        dst_view: &wgpu::TextureView,
        label: &str,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, src_bind_group, &[]);
        pass.set_bind_group(1, uniform_bind_group, &[dynamic_offset]);
        pass.draw(0..3, 0..1);
    }

    fn encode_composite_pass(
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        composite_tex_bg: &wgpu::BindGroup,
        uniform_bind_group: &wgpu::BindGroup,
        destination_view: &wgpu::TextureView,
        draws: &[(u32, SurfaceScissor)],
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Backdrop Blur Composite Pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination_view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, composite_tex_bg, &[]);
        for &(dynamic_offset, scissor) in draws {
            scissor.apply_raw(&mut pass);
            pass.set_bind_group(1, uniform_bind_group, &[dynamic_offset]);
            pass.draw(0..6, 0..1);
        }
    }
}
