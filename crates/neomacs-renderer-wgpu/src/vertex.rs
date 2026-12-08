//! Vertex types for wgpu rendering.

use bytemuck::{Pod, Zeroable};

/// Vertex for solid color rectangles.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct RectVertex {
    pub position: [f32; 2],
    pub color: [f32; 4],
}

impl RectVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<RectVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x4,
                },
            ],
        }
    }
}

/// Vertex for textured quads (images, video, webkit).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct TextureVertex {
    pub position: [f32; 2],
    pub tex_coords: [f32; 2],
}

impl TextureVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<TextureVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
            ],
        }
    }
}

/// Vertex for glyph rendering (textured with color).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct GlyphVertex {
    pub position: [f32; 2],
    pub tex_coords: [f32; 2],
    pub color: [f32; 4],
}

impl GlyphVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<GlyphVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    // position (2) + tex_coords (2) = 4 floats offset
                    offset: (std::mem::size_of::<[f32; 2]>() + std::mem::size_of::<[f32; 2]>())
                        as wgpu::BufferAddress,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32x4,
                },
            ],
        }
    }
}

/// Linear foreground/background paint required by grayscale and LCD coverage.
/// Unlike image quads, a coverage quad cannot omit its background.
/// Lossless blend parameters increase this vertex from 48 to 64 bytes on every
/// platform: +96 bytes per six-vertex glyph (+33.33% coverage upload/cache size).
/// The GUI scroll/redisplay board measures that cost before landing (#942 D4).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct CoverageGlyphVertex {
    pub position: [f32; 2],
    pub tex_coords: [f32; 2],
    pub fg_color: [f32; 4],
    pub bg_color: [f32; 4],
    /// Per-glyph coverage blend parameters packed by
    /// `GlyphCoverageBlend::to_shader_params`:
    /// `[mode (0 = Standard, 1 = DirectWrite), enhanced_contrast, contrast_boost, clear_type_level]`.
    pub blend_params: [f32; 4],
}

impl CoverageGlyphVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<CoverageGlyphVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                wgpu::VertexAttribute {
                    offset: (std::mem::size_of::<[f32; 2]>() + std::mem::size_of::<[f32; 2]>())
                        as wgpu::BufferAddress,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute {
                    offset: (std::mem::size_of::<[f32; 2]>()
                        + std::mem::size_of::<[f32; 2]>()
                        + std::mem::size_of::<[f32; 4]>())
                        as wgpu::BufferAddress,
                    shader_location: 3,
                    format: wgpu::VertexFormat::Float32x4,
                },
                wgpu::VertexAttribute {
                    offset: (std::mem::size_of::<[f32; 2]>()
                        + std::mem::size_of::<[f32; 2]>()
                        + std::mem::size_of::<[f32; 4]>()
                        + std::mem::size_of::<[f32; 4]>())
                        as wgpu::BufferAddress,
                    shader_location: 4,
                    format: wgpu::VertexFormat::Float32x4,
                },
            ],
        }
    }
}

/// Vertex for SDF rounded rectangle borders.
///
/// Each vertex carries the full rect geometry so the fragment shader can
/// compute the signed distance field per-pixel for anti-aliased rounded corners.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct RoundedRectVertex {
    /// Quad corner position (screen pixels, slightly oversized for AA fringe)
    pub position: [f32; 2],
    /// Border color (RGBA, linear)
    pub color: [f32; 4],
    /// Top-left corner of the logical box (screen pixels)
    pub rect_min: [f32; 2],
    /// Bottom-right corner of the logical box (screen pixels)
    pub rect_max: [f32; 2],
    /// [border_width, corner_radius] in pixels
    pub params: [f32; 2],
    /// [style_id, speed, _reserved1, _reserved2]
    pub style_params: [f32; 4],
    /// Secondary color (RGBA, linear) for gradient/neon effects
    pub color2: [f32; 4],
}

impl RoundedRectVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        use std::mem::size_of;
        wgpu::VertexBufferLayout {
            array_stride: size_of::<RoundedRectVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                // @location(0) position
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // @location(1) color
                wgpu::VertexAttribute {
                    offset: size_of::<[f32; 2]>() as wgpu::BufferAddress,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x4,
                },
                // @location(2) rect_min
                wgpu::VertexAttribute {
                    offset: (size_of::<[f32; 2]>() + size_of::<[f32; 4]>()) as wgpu::BufferAddress,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // @location(3) rect_max
                wgpu::VertexAttribute {
                    offset: (size_of::<[f32; 2]>() + size_of::<[f32; 4]>() + size_of::<[f32; 2]>())
                        as wgpu::BufferAddress,
                    shader_location: 3,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // @location(4) params [border_width, corner_radius]
                wgpu::VertexAttribute {
                    offset: (size_of::<[f32; 2]>()
                        + size_of::<[f32; 4]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 2]>()) as wgpu::BufferAddress,
                    shader_location: 4,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // @location(5) style_params [style_id, speed, reserved, reserved]
                wgpu::VertexAttribute {
                    offset: (size_of::<[f32; 2]>()
                        + size_of::<[f32; 4]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 2]>()) as wgpu::BufferAddress,
                    shader_location: 5,
                    format: wgpu::VertexFormat::Float32x4,
                },
                // @location(6) color2 [r, g, b, a]
                wgpu::VertexAttribute {
                    offset: (size_of::<[f32; 2]>()
                        + size_of::<[f32; 4]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 2]>()
                        + size_of::<[f32; 4]>()) as wgpu::BufferAddress,
                    shader_location: 6,
                    format: wgpu::VertexFormat::Float32x4,
                },
            ],
        }
    }
}

/// Uniforms passed to shaders.
///
/// Layout must match the WGSL `Uniforms` structs field for field: the CPU
/// struct is 32 bytes so the implicit WGSL padding before the vec2 pivot
/// (`content_scale` then a four-byte hole) lands where the shader expects
/// it. Shaders that read only `screen_size` are unaffected by the extra
/// bytes — a larger buffer binds fine.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct Uniforms {
    pub screen_size: [f32; 2],
    /// Elapsed time in seconds since renderer creation (for animated effects)
    pub time: f32,
    /// Global multiplier on every alpha this draw produces.
    ///
    /// The child-frame composition path scales a fading or appearing
    /// frame's whole picture — background, border, shadow and glyphs alike
    /// — by one value; everything else passes 1.0.
    pub content_alpha: f32,
    /// Global scale around `content_pivot`, again child-frame-only.
    ///
    /// Positions multiply away from the pivot; sizes (rounded-rect radii,
    /// border widths, the CPU-built chrome geometry) scale by the same
    /// factor CPU-side. `1.0` with a zero pivot is the identity and produces
    /// the same draw-parameters cache entry as before this existed.
    pub content_scale: f32,
    /// Keeps `content_pivot` at an 8-byte-aligned WGSL offset.
    pub _pivot_padding: f32,
    /// The scale's anchor, in the logical surface coordinates the vertex
    /// positions use.
    pub content_pivot: [f32; 2],
}

#[cfg(test)]
#[path = "vertex/tests/vertex_test.rs"]
mod tests;
