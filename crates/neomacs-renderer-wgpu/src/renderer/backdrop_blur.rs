//! Lazily-compiled GPU Dual Kawase backdrop blur engine.
//!
//! Zero cost when disabled: neither WGSL pipelines nor mip-pyramid textures are
//! created until a frame actually submits at least one [`BackdropBlurRegion`].
//! Calling [`BackdropBlurPass::release_targets`] when blur becomes inactive
//! frees all mip textures immediately via RAII `Drop`.

use std::num::NonZeroU32;

use bytemuck::{Pod, Zeroable};
use neomacs_display_protocol::{BackdropMaterial, FrameRect, KawaseBlurPlan};
use wgpu::util::DeviceExt;

use super::SnapshotSize;
use super::full_frame_texture::FullFrameTexture;
use super::gpu_budget::{GpuBudget, GpuBudgetOwner, UnpooledTexture};
use super::scissor::SurfaceScissor;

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

struct BlurPipelines {
    kawase_texture_layout: wgpu::BindGroupLayout,
    composite_texture_layout: wgpu::BindGroupLayout,
    kawase_uniform_layout: wgpu::BindGroupLayout,
    composite_uniform_layout: wgpu::BindGroupLayout,
    linear_sampler: wgpu::Sampler,
    downsample: wgpu::RenderPipeline,
    upsample: wgpu::RenderPipeline,
    composite: wgpu::RenderPipeline,
}

impl BlurPipelines {
    fn compile(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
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
                        has_dynamic_offset: false,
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
                        has_dynamic_offset: false,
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

        Self {
            kawase_texture_layout,
            composite_texture_layout,
            kawase_uniform_layout,
            composite_uniform_layout,
            linear_sampler,
            downsample,
            upsample,
            composite,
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

    fn width(&self) -> u32 {
        self.texture.size().width()
    }

    fn height(&self) -> u32 {
        self.texture.size().height()
    }
}

/// Reusable mip-pyramid textures owned by [`BackdropBlurPass`].
struct BlurPyramid {
    source_size: SnapshotSize,
    levels: Vec<PyramidTexture>,
}

/// Lazy GPU Dual Kawase blur pass owner.
pub(crate) struct BackdropBlurPass {
    target_format: wgpu::TextureFormat,
    pipelines: Option<BlurPipelines>,
    pyramid: Option<BlurPyramid>,
}

impl BackdropBlurPass {
    #[must_use]
    pub(crate) const fn new(target_format: wgpu::TextureFormat) -> Self {
        Self {
            target_format,
            pipelines: None,
            pyramid: None,
        }
    }

    /// Release all mip-pyramid GPU textures immediately when no blur is active
    /// and retire their GPU budget census entry.
    pub(crate) fn release_targets(&mut self, budget: &mut GpuBudget) {
        if self.pyramid.take().is_some() {
            budget.retire_full_frame_texture(
                GpuBudgetOwner::Renderer,
                UnpooledTexture::BackdropBlurPyramid,
            );
        }
    }

    fn ensure_pyramid<'a>(
        pyramid: &'a mut Option<BlurPyramid>,
        device: &wgpu::Device,
        pipelines: &BlurPipelines,
        budget: &mut GpuBudget,
        format: wgpu::TextureFormat,
        source_size: SnapshotSize,
        plan: &KawaseBlurPlan,
    ) -> &'a [PyramidTexture] {
        let needs_rebuild = match pyramid.as_ref() {
            Some(existing) => {
                existing.source_size != source_size || existing.levels.len() < plan.levels().len()
            }
            None => true,
        };
        if needs_rebuild {
            let levels: Vec<PyramidTexture> = plan
                .levels()
                .iter()
                .filter_map(|level| {
                    PyramidTexture::new(device, pipelines, format, level.width, level.height)
                })
                .collect();
            budget.record_backdrop_blur_pyramid(levels.iter().map(|level| &level.texture));
            let inserted = pyramid.insert(BlurPyramid {
                source_size,
                levels,
            });
            return &inserted.levels;
        }
        pyramid
            .as_ref()
            .map_or(&[], |existing| existing.levels.as_slice())
    }

    /// Encode the Dual Kawase blur pyramid over `source_view` and composite
    /// each [`BackdropBlurRegion`] onto `destination_view`, returning the
    /// finished command buffer for the caller to submit.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_regions(
        &mut self,
        device: &wgpu::Device,
        budget: &mut GpuBudget,
        source_view: &wgpu::TextureView,
        destination_view: &wgpu::TextureView,
        surface_size: SnapshotSize,
        scale_factor: f32,
        regions: &[BackdropBlurRegion],
    ) -> Option<wgpu::CommandBuffer> {
        if regions.is_empty() {
            return None;
        }
        let source_w = NonZeroU32::new(surface_size.width())?;
        let source_h = NonZeroU32::new(surface_size.height())?;
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let pipelines = self
            .pipelines
            .get_or_insert_with(|| BlurPipelines::compile(device, self.target_format));

        let source_bind_group = pipelines.bind_kawase_source(device, source_view);
        let full_scissor = SurfaceScissor::intersect(
            (0, 0, surface_size.width(), surface_size.height()),
            surface_size.width(),
            surface_size.height(),
        )?;

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Dual Kawase Backdrop Blur Encoder"),
        });

        // Batch consecutive regions sharing the same quantized physical radius
        // so e.g. multiple child frames or mode-lines reuse one pyramid pass.
        let radius_key = |region: &BackdropBlurRegion| -> u32 {
            (region.material.radius.scaled_physical_px(scale) * 4.0).round() as u32
        };

        let mut encoded_any = false;
        let mut start = 0;
        while start < regions.len() {
            let key = radius_key(&regions[start]);
            let mut end = start + 1;
            while end < regions.len() && radius_key(&regions[end]) == key {
                end += 1;
            }
            let batch = &regions[start..end];
            start = end;

            let mut prepared_draws: Vec<(wgpu::BindGroup, SurfaceScissor)> =
                Vec::with_capacity(batch.len());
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
                let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Backdrop Composite Uniforms"),
                    contents: bytemuck::bytes_of(&uniforms),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("Backdrop Composite Uniform Bind Group"),
                    layout: &pipelines.composite_uniform_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform_buffer.as_entire_binding(),
                    }],
                });
                prepared_draws.push((uniform_bg, scissor));
            }
            if prepared_draws.is_empty() {
                continue;
            }

            let physical_radius = batch[0].material.radius.scaled_physical_px(scale);
            let plan = KawaseBlurPlan::plan(source_w, source_h, physical_radius);
            let level_count = plan.levels().len();
            let levels = Self::ensure_pyramid(
                &mut self.pyramid,
                device,
                pipelines,
                budget,
                self.target_format,
                surface_size,
                &plan,
            );
            if levels.len() < level_count || level_count == 0 {
                continue;
            }

            // 1. Downsample chain: source -> level[0] -> level[1] -> ... -> level[N-1]
            // Bjørge SIGGRAPH 2015 Dual Kawase defines `halfpixel = 0.5 / dst_size`
            // for both downsample and upsample passes.
            for idx in 0..level_count {
                let src_bg = if idx == 0 {
                    &source_bind_group
                } else {
                    &levels[idx - 1].bind_group
                };
                let dst = &levels[idx];
                Self::encode_kawase_pass(
                    device,
                    &mut encoder,
                    pipelines,
                    &pipelines.downsample,
                    src_bg,
                    dst.view(),
                    KawasePassUniforms {
                        halfpixel: [0.5 / dst.width() as f32, 0.5 / dst.height() as f32],
                        offset: plan.downsample_offset(),
                        _pad: 0.0,
                    },
                    "Dual Kawase Downsample",
                );
            }

            // 2. Upsample chain: level[N-1] -> ... -> level[0]
            for idx in (0..level_count.saturating_sub(1)).rev() {
                let src = &levels[idx + 1];
                let dst = &levels[idx];
                Self::encode_kawase_pass(
                    device,
                    &mut encoder,
                    pipelines,
                    &pipelines.upsample,
                    &src.bind_group,
                    dst.view(),
                    KawasePassUniforms {
                        halfpixel: [0.5 / dst.width() as f32, 0.5 / dst.height() as f32],
                        offset: plan.upsample_offset(),
                        _pad: 0.0,
                    },
                    "Dual Kawase Upsample",
                );
            }

            // 3. Composite every visible region in this radius batch in one render pass.
            let composite_tex_bg =
                pipelines.bind_composite_textures(device, levels[0].view(), source_view);
            {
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
                pass.set_pipeline(&pipelines.composite);
                pass.set_bind_group(0, &composite_tex_bg, &[]);
                for (uniform_bg, scissor) in &prepared_draws {
                    scissor.apply_raw(&mut pass);
                    pass.set_bind_group(1, uniform_bg, &[]);
                    pass.draw(0..6, 0..1);
                }
            }
            encoded_any = true;
        }

        encoded_any.then(|| encoder.finish())
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_kawase_pass(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        pipelines: &BlurPipelines,
        pipeline: &wgpu::RenderPipeline,
        src_bind_group: &wgpu::BindGroup,
        dst_view: &wgpu::TextureView,
        uniforms: KawasePassUniforms,
        label: &str,
    ) {
        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Dual Kawase Pass Uniforms"),
            contents: bytemuck::bytes_of(&uniforms),
            usage: wgpu::BufferUsages::UNIFORM,
        });

        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Dual Kawase Pass Uniform Bind Group"),
            layout: &pipelines.kawase_uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });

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
        pass.set_bind_group(1, &uniform_bg, &[]);
        pass.draw(0..3, 0..1);
    }
}
