//! Inline media draw phases of `render_frame_glyphs` (z-order step 7):
//! images, videos, and WebKit xwidget views.

use std::ops::Range;

use neomacs_display_protocol::frame_glyphs::FrameGlyph;
use neomacs_display_protocol::types::Rect;
#[cfg(feature = "video")]
use neomacs_display_protocol::types::VideoId;
#[cfg(all(feature = "webview", target_os = "linux"))]
use neomacs_display_protocol::types::WebViewId;
use neomacs_display_protocol::{
    DeviceScale, ImageLayoutExtent, ImageRasterExtent, ImageSourceRect,
};

use super::super::vertex::{GlyphVertex, RectVertex};
use super::WgpuRenderer;
use super::frame_pass::FramePassCtx;

/// Whether the current render pass submits inline video frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MediaVideoPolicy {
    Include,
    Skip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InlineMediaKind {
    Image,
    Video,
    WebKit,
    Surface,
}

fn inline_media_kind(glyph: &FrameGlyph) -> Option<InlineMediaKind> {
    match glyph {
        FrameGlyph::Image { .. } => Some(InlineMediaKind::Image),
        FrameGlyph::Video { .. } => Some(InlineMediaKind::Video),
        FrameGlyph::Xwidget { .. } => Some(InlineMediaKind::WebKit),
        FrameGlyph::Surface { .. } => Some(InlineMediaKind::Surface),
        _ => None,
    }
}

/// A textured quad gathered for a batched arena draw: the cache id to bind
/// plus its six vertices. All quads of a phase upload as one arena region;
/// each draws its own range so the draw sequence matches the gather order.
pub(super) struct MediaQuad<Id> {
    pub(super) id: Id,
    pub(super) vertices: [GlyphVertex; 6],
}

/// Resolve one portable xwidget presentation into the GPU quad used by the
/// Linux composited-webview backend.
///
/// Root and child frames deliberately share this adapter: frame offsets move
/// only the destination vertices, while clipping and texture coordinates are
/// derived once from the protocol's intrinsic-content/layout/clip contract.
#[cfg(all(feature = "webview", target_os = "linux"))]
pub(super) fn inline_webview_quad(
    glyph: &FrameGlyph,
    offset_x: f32,
    offset_y: f32,
) -> Option<MediaQuad<WebViewId>> {
    let FrameGlyph::Xwidget {
        webview_id,
        presentation,
        ..
    } = glyph
    else {
        return None;
    };
    let visible = presentation.resolve_visible(None).ok()??;
    let draw = visible.visible_rect();
    let [u_min, u_max, v_min, v_max] = visible.texture_coordinates().as_array();

    Some(MediaQuad {
        id: *webview_id,
        vertices: textured_quad_vertices_uv(
            draw.x() + offset_x,
            draw.y() + offset_y,
            draw.width(),
            draw.height(),
            u_min,
            u_max,
            v_min,
            v_max,
        ),
    })
}

#[cfg(feature = "video")]
pub(super) struct PreparedInlineVideos<'a> {
    pub(super) draws: crate::video_cache::PreparedVideoDraws<'a>,
    pub(super) quads: Vec<MediaQuad<VideoId>>,
}

#[cfg(feature = "video")]
impl PreparedInlineVideos<'_> {
    pub(super) fn upload(
        &self,
        arena: &mut super::dynamic_buffer::FrameVertexArena<GlyphVertex>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Option<super::dynamic_buffer::VertexUpload> {
        let vertices: Vec<_> = self
            .quads
            .iter()
            .flat_map(|quad| quad.vertices.iter().copied())
            .collect();
        arena.upload(device, queue, &vertices)
    }

    pub(super) fn draw(
        &self,
        render_pass: &mut super::frame_pass::FrameRenderPass<'_>,
        upload: &super::dynamic_buffer::VertexUpload,
        packed_pipeline: &wgpu::RenderPipeline,
        bi_planar_pipeline: &wgpu::RenderPipeline,
    ) {
        let Some(video_pass) = render_pass.as_video_pass_mut() else {
            return;
        };
        video_pass.set_vertex_buffer(0, upload.buffer_slice());
        for (index, quad) in self.quads.iter().enumerate() {
            if let Some(frame) = self.draws.get(quad.id) {
                video_pass.set_pipeline(match frame.sample_kind() {
                    neomacs_video::VideoSampleKind::Packed => packed_pipeline,
                    neomacs_video::VideoSampleKind::BiPlanar => bi_planar_pipeline,
                });
                frame.bind_to_pass(video_pass, 1);
                video_pass.draw((index * 6) as u32..(index * 6 + 6) as u32, 0..1);
            }
        }
        // Later media phases intentionally inherit the canonical image path.
        video_pass.set_pipeline(packed_pipeline);
    }
}

pub(super) struct ClippedMediaRect {
    pub(super) draw_x: f32,
    pub(super) draw_y: f32,
    pub(super) draw_width: f32,
    pub(super) draw_height: f32,
    pub(super) u_min: f32,
    pub(super) u_max: f32,
    pub(super) v_min: f32,
    pub(super) v_max: f32,
}

pub(super) fn clipped_media_rect(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    clip: Option<&Rect>,
) -> Option<ClippedMediaRect> {
    let Some(clip) = clip else {
        return Some(ClippedMediaRect {
            draw_x: x,
            draw_y: y,
            draw_width: width,
            draw_height: height,
            u_min: 0.0,
            u_max: 1.0,
            v_min: 0.0,
            v_max: 1.0,
        });
    };
    let left = x.max(clip.x);
    let top = y.max(clip.y);
    let right = (x + width).min(clip.x + clip.width);
    let bottom = (y + height).min(clip.y + clip.height);
    let draw_width = right - left;
    let draw_height = bottom - top;
    if draw_width <= 0.0 || draw_height <= 0.0 || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(ClippedMediaRect {
        draw_x: left,
        draw_y: top,
        draw_width,
        draw_height,
        u_min: (left - x) / width,
        u_max: (right - x) / width,
        v_min: (top - y) / height,
        v_max: (bottom - y) / height,
    })
}

/// Place an image that was realized for this destination on the device grid.
/// A source slice, a scaled destination, or a fallback texture from another
/// scale still uses the requested logical rectangle and normal filtering.
pub(super) fn inline_image_rect(
    rect: Rect,
    source: ImageSourceRect,
    layout: Option<ImageLayoutExtent>,
    raster: ImageRasterExtent,
    scale: DeviceScale,
) -> Rect {
    let Some(layout) = layout else {
        return rect;
    };
    let scale = scale.get();
    // Fractional box-stroke insets (`1.0 / scale`) are added in layout and
    // subtracted back during `GlyphMatrix` materialization, which can drift
    // from an exact integer `layout` extent by 1 ULP at power-of-2 sizes
    // (e.g. `16.0 + 0.8 + 0.8 - 0.8 - 0.8 == 15.999999`). Tolerate sub-ULP
    // floating-point round-trip noise while still rejecting any genuine crop
    // or rescaled destination.
    const EXTENT_EPSILON: f32 = 1.0e-3;
    if source != ImageSourceRect::FULL
        || (rect.width - layout.width() as f32).abs() > EXTENT_EPSILON
        || (rect.height - layout.height() as f32).abs() > EXTENT_EPSILON
        || neomacs_display_protocol::ImageRealization::new(1.0, scale).raster_extent(layout)
            != raster
    {
        return rect;
    }
    // Keep the texture's physical extent. Rounding both logical edges could
    // drop the partial pixel that rasterization deliberately rounded up.
    Rect::new(
        (rect.x * scale).round() / scale,
        (rect.y * scale).round() / scale,
        raster.width() as f32 / scale,
        raster.height() as f32 / scale,
    )
}

/// Untinted (white) textured quad spanning the full u range and the given
/// (possibly clip-trimmed) v range.
// Default features use this only from test and feature-gated video/WebKit paths.
pub(super) fn textured_quad_vertices(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    tex_v_min: f32,
    tex_v_max: f32,
) -> [GlyphVertex; 6] {
    textured_quad_vertices_uv(x, y, width, height, 0.0, 1.0, tex_v_min, tex_v_max)
}

pub(super) fn textured_quad_vertices_uv(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    tex_u_min: f32,
    tex_u_max: f32,
    tex_v_min: f32,
    tex_v_max: f32,
) -> [GlyphVertex; 6] {
    let white = [1.0, 1.0, 1.0, 1.0];
    [
        GlyphVertex {
            position: [x, y],
            tex_coords: [tex_u_min, tex_v_min],
            color: white,
        },
        GlyphVertex {
            position: [x + width, y],
            tex_coords: [tex_u_max, tex_v_min],
            color: white,
        },
        GlyphVertex {
            position: [x + width, y + height],
            tex_coords: [tex_u_max, tex_v_max],
            color: white,
        },
        GlyphVertex {
            position: [x, y],
            tex_coords: [tex_u_min, tex_v_min],
            color: white,
        },
        GlyphVertex {
            position: [x + width, y + height],
            tex_coords: [tex_u_max, tex_v_max],
            color: white,
        },
        GlyphVertex {
            position: [x, y + height],
            tex_coords: [tex_u_min, tex_v_max],
            color: white,
        },
    ]
}

#[cfg(feature = "video")]
pub(super) fn video_quad_vertices(
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    texture: neomacs_video::VideoTextureCoordinates,
    opacity: f32,
) -> [GlyphVertex; 6] {
    let white = [1.0, 1.0, 1.0, opacity.clamp(0.0, 1.0)];
    let texture = texture.triangle_list();
    let positions = [
        [x, y],
        [x + width, y],
        [x + width, y + height],
        [x, y],
        [x + width, y + height],
        [x, y + height],
    ];
    std::array::from_fn(|index| GlyphVertex {
        position: positions[index],
        tex_coords: texture[index],
        color: white,
    })
}

#[cfg(feature = "video")]
fn fit_video_rect(slot: Rect, geometry: neomacs_video::VideoGeometry) -> Rect {
    let width = geometry.display_width.max(1) as f32;
    let height = geometry.display_height.max(1) as f32;
    let scale = (slot.width / width).min(slot.height / height);
    let (width, height) = (width * scale, height * scale);
    Rect::new(
        slot.x + (slot.width - width) / 2.0,
        slot.y + (slot.height - height) / 2.0,
        width,
        height,
    )
}

/// Resolve scene geometry and native sampling metadata together from one
/// immutable preparation. Root and child-frame paths share this operation so
/// neither re-queries video state between vertex generation and binding.
#[cfg(feature = "video")]
pub(super) fn collect_prepared_video_quads_for_overlay(
    glyphs: &[FrameGlyph],
    offset_x: f32,
    offset_y: f32,
    want_overlay: Option<bool>,
    draws: &crate::video_cache::PreparedVideoDraws<'_>,
) -> Vec<MediaQuad<VideoId>> {
    glyphs
        .iter()
        .filter_map(|glyph| {
            if let Some(expected_overlay) = want_overlay
                && glyph.is_overlay() != expected_overlay
            {
                return None;
            }
            let FrameGlyph::Video {
                fit_window,
                video_id,
                x,
                y,
                width,
                height,
                clip_rect,
                opacity,
                ..
            } = glyph
            else {
                return None;
            };
            let frame = draws.get(*video_id)?;
            let mut slot = Rect::new(*x + offset_x, *y + offset_y, *width, *height);
            if *fit_window {
                slot = fit_video_rect(slot, frame.geometry());
            }
            let translated_clip = clip_rect.map(|clip| Rect {
                x: clip.x + offset_x,
                y: clip.y + offset_y,
                ..clip
            });
            let clipped = clipped_media_rect(
                slot.x,
                slot.y,
                slot.width,
                slot.height,
                translated_clip.as_ref(),
            )?;
            Some(MediaQuad {
                id: *video_id,
                vertices: video_quad_vertices(
                    clipped.draw_x,
                    clipped.draw_y,
                    clipped.draw_width,
                    clipped.draw_height,
                    frame.sampling_transform().coordinates_for_destination_rect(
                        clipped.u_min,
                        clipped.u_max,
                        clipped.v_min,
                        clipped.v_max,
                    ),
                    *opacity,
                ),
            })
        })
        .collect()
}

#[cfg(feature = "video")]
pub(super) fn collect_prepared_video_quads(
    glyphs: &[FrameGlyph],
    offset_x: f32,
    offset_y: f32,
    draws: &crate::video_cache::PreparedVideoDraws<'_>,
) -> Vec<MediaQuad<VideoId>> {
    collect_prepared_video_quads_for_overlay(glyphs, offset_x, offset_y, None, draws)
}

/// One canonical preparation for root and child inline-video passes. It owns
/// ID discovery, generation-checked frame preparation, clipping, and native
/// sampling transforms so the two render targets cannot drift.
#[cfg(feature = "video")]
pub(super) fn prepare_inline_videos_for_overlay<'a>(
    cache: &'a crate::video_cache::VideoCache,
    glyphs: &[FrameGlyph],
    offset_x: f32,
    offset_y: f32,
    want_overlay: Option<bool>,
) -> Option<PreparedInlineVideos<'a>> {
    let ids = glyphs.iter().filter_map(|glyph| {
        if let Some(expected_overlay) = want_overlay
            && glyph.is_overlay() != expected_overlay
        {
            return None;
        }
        match glyph {
            FrameGlyph::Video { video_id, .. } => Some(*video_id),
            _ => None,
        }
    });
    let draws = cache.prepare_draws(ids)?;
    let quads =
        collect_prepared_video_quads_for_overlay(glyphs, offset_x, offset_y, want_overlay, &draws);
    Some(PreparedInlineVideos { draws, quads })
}

#[cfg(feature = "video")]
pub(super) fn prepare_inline_videos<'a>(
    cache: &'a crate::video_cache::VideoCache,
    glyphs: &[FrameGlyph],
    offset_x: f32,
    offset_y: f32,
) -> Option<PreparedInlineVideos<'a>> {
    prepare_inline_videos_for_overlay(cache, glyphs, offset_x, offset_y, None)
}

/// Emit the 1px hollow outline GNU's `x_draw_image_foreground` / `x_draw_rectangle`
/// (`src/xterm.c:10283-10286`, `6737-6752`) draws for an image that failed to load.
pub(super) fn append_clipped_hollow_box(
    vertices: &mut Vec<RectVertex>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    color: neomacs_display_protocol::Color,
    clip: Option<&Rect>,
) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let color_arr = [color.r, color.g, color.b, color.a];
    let mut push_clipped = |rx: f32, ry: f32, rw: f32, rh: f32| {
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (rx, ry, rx + rw, ry + rh);
        if let Some(clip) = clip {
            x0 = x0.max(clip.x);
            y0 = y0.max(clip.y);
            x1 = x1.min(clip.x + clip.width);
            y1 = y1.min(clip.y + clip.height);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
        }
        vertices.push(RectVertex {
            position: [x0, y0],
            color: color_arr,
        });
        vertices.push(RectVertex {
            position: [x1, y0],
            color: color_arr,
        });
        vertices.push(RectVertex {
            position: [x0, y1],
            color: color_arr,
        });
        vertices.push(RectVertex {
            position: [x1, y0],
            color: color_arr,
        });
        vertices.push(RectVertex {
            position: [x1, y1],
            color: color_arr,
        });
        vertices.push(RectVertex {
            position: [x0, y1],
            color: color_arr,
        });
    };
    let top_h = height.min(1.0);
    push_clipped(x, y, width, top_h);
    if height > 1.0 {
        push_clipped(x, y + height - 1.0, width, 1.0);
    }
    if height > 2.0 {
        let side_h = height - 2.0;
        let left_w = width.min(1.0);
        push_clipped(x, y + 1.0, left_w, side_h);
        if width > 1.0 {
            push_clipped(x + width - 1.0, y + 1.0, 1.0, side_h);
        }
    }
}

impl WgpuRenderer {
    /// Draw inline media glyphs within `glyph_indices` matching `want_overlay`,
    /// preserving exact left-to-right row order across images, videos, WebKit
    /// xwidgets, and shader surfaces.
    pub(super) fn draw_inline_media_range(
        &mut self,
        ctx: &mut FramePassCtx<'_, '_>,
        glyph_indices: Range<usize>,
        want_overlay: bool,
        video_policy: MediaVideoPolicy,
        #[cfg(feature = "video")] submitted_video_ids: &mut Vec<VideoId>,
    ) {
        let glyphs = &ctx.params.frame_glyphs.glyphs;
        let mode_line_chrome = ctx.params.mode_line_chrome;
        let mut cursor = glyph_indices.start;
        while cursor < glyph_indices.end {
            let Some(kind) = inline_media_kind(&glyphs[cursor])
                .filter(|_| mode_line_chrome.matches_glyph(&glyphs[cursor], want_overlay))
            else {
                cursor += 1;
                continue;
            };
            let run_start = cursor;
            cursor += 1;
            while cursor < glyph_indices.end {
                let g = &glyphs[cursor];
                if mode_line_chrome.matches_glyph(g, want_overlay)
                    && let Some(next_kind) = inline_media_kind(g)
                    && next_kind != kind
                {
                    break;
                }
                cursor += 1;
            }
            let run = run_start..cursor;
            match kind {
                InlineMediaKind::Image => self.draw_inline_images_in_range(ctx, run, want_overlay),
                InlineMediaKind::Video => {
                    #[cfg(feature = "video")]
                    if video_policy == MediaVideoPolicy::Include {
                        submitted_video_ids.extend(self.draw_inline_videos_in_range(
                            ctx,
                            run,
                            want_overlay,
                        ));
                    }
                    #[cfg(not(feature = "video"))]
                    let _ = (run, video_policy);
                }
                InlineMediaKind::WebKit => {
                    #[cfg(all(feature = "webview", target_os = "linux"))]
                    self.draw_inline_webkit_views_in_range(ctx, run, want_overlay);
                    #[cfg(not(all(feature = "webview", target_os = "linux")))]
                    let _ = run;
                }
                InlineMediaKind::Surface => {
                    self.draw_inline_surfaces_in_range(ctx, run, want_overlay)
                }
            }
        }
    }

    /// Draw inline images (textured quads and failed-placeholder hollow boxes)
    /// within `glyph_indices` for one overlay/non-overlay pass.
    fn draw_inline_images_in_range(
        &mut self,
        ctx: &mut FramePassCtx<'_, '_>,
        glyph_indices: Range<usize>,
        want_overlay: bool,
    ) {
        let frame_glyphs = ctx.params.frame_glyphs;
        // Gather quads for images with a ready texture (same skip logic the
        // per-quad draw used), then upload once and draw per-image ranges.
        let mut quads = Vec::new();
        let mut relief_vertices: Vec<RectVertex> = Vec::new();

        for glyph_index in glyph_indices {
            let glyph = &frame_glyphs.glyphs[glyph_index];
            if !ctx
                .params
                .mode_line_chrome
                .matches_glyph(glyph, want_overlay)
            {
                continue;
            }
            if let FrameGlyph::Image {
                image_id,
                source_rect,
                x,
                y,
                width,
                height,
                clip_rect,
                face_id,
                presentation,
                ..
            } = glyph
            {
                let effective_clip = *clip_rect;
                if matches!(
                    presentation,
                    neomacs_display_protocol::ImageGlyphPresentation::FailedPlaceholder
                ) {
                    let rf = frame_glyphs.resolved_face(*face_id);
                    append_clipped_hollow_box(
                        &mut relief_vertices,
                        *x,
                        *y,
                        *width,
                        *height,
                        rf.fg,
                        effective_clip.as_ref(),
                    );
                    continue;
                }
                let Some(cached) = self.caches.image.get(*image_id) else {
                    continue;
                };
                let draw = inline_image_rect(
                    Rect::new(*x, *y, *width, *height),
                    *source_rect,
                    cached.metadata.as_ref().map(|metadata| metadata.layout),
                    cached.raster,
                    ctx.params.device_scale,
                );
                let Some(clipped) = clipped_media_rect(
                    draw.x,
                    draw.y,
                    draw.width,
                    draw.height,
                    effective_clip.as_ref(),
                ) else {
                    continue;
                };
                if clipped.draw_width <= 0.0 || clipped.draw_height <= 0.0 {
                    continue;
                }
                let (tex_u_min, tex_v_min) = source_rect.map_uv(clipped.u_min, clipped.v_min);
                let (tex_u_max, tex_v_max) = source_rect.map_uv(clipped.u_max, clipped.v_max);
                // A decode that is still arriving has only part of its texture
                // written; draw that part and no more.
                let Some((tex_v_max, clipped_height)) =
                    cached
                        .filled
                        .clip_span(tex_v_min, tex_v_max, clipped.draw_height)
                else {
                    continue;
                };

                tracing::debug!(
                    "Rendering image {} at ({}, {}) size {}x{} (clipped to {})",
                    image_id,
                    x,
                    y,
                    width,
                    height,
                    clipped_height
                );
                self.media_budget
                    .touch(crate::media_budget::MediaType::Image, image_id.get());
                // Create vertices for image quad (white color = no tinting)
                quads.push(MediaQuad {
                    id: *image_id,
                    vertices: textured_quad_vertices_uv(
                        clipped.draw_x,
                        clipped.draw_y,
                        clipped.draw_width,
                        clipped_height,
                        tex_u_min,
                        tex_u_max,
                        tex_v_min,
                        tex_v_max,
                    ),
                });
                if let Some(override_paint) =
                    ctx.params.pointer_override.image_override(glyph_index)
                    && let neomacs_display_protocol::PointerDrawMode::ImageRelief(relief) =
                        override_paint.mode()
                {
                    let relief_clip = ctx
                        .params
                        .pointer_override
                        .image_clip(glyph_index, clip_rect.as_ref());
                    super::pointer_override::append_clipped_relief(
                        &mut relief_vertices,
                        *x,
                        *y,
                        *width,
                        *height,
                        relief,
                        relief_clip.as_ref(),
                    );
                }
            }
        }

        let all_vertices: Vec<GlyphVertex> = quads
            .iter()
            .flat_map(|quad| quad.vertices.iter().copied())
            .collect();
        let upload = self
            .arenas
            .image
            .upload(&self.device, &self.queue, &all_vertices);

        if let Some(upload) = upload {
            let render_pass = &mut ctx.pass;
            render_pass.set_pipeline(&self.pipelines.image);
            render_pass.set_vertex_buffer(0, upload.buffer_slice());
            for (i, quad) in quads.iter().enumerate() {
                if let Some(cached) = self.caches.image.get(quad.id) {
                    render_pass.set_bind_group(1, &cached.bind_group, &[]);
                    render_pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
                }
            }
        }
        if !relief_vertices.is_empty() {
            self.draw_rect_vertex_layer(&mut ctx.pass, &relief_vertices);
        }
    }

    /// Draw inline videos within `glyph_indices` for one overlay/non-overlay pass.
    #[cfg(feature = "video")]
    fn draw_inline_videos_in_range(
        &mut self,
        ctx: &mut FramePassCtx<'_, '_>,
        glyph_indices: Range<usize>,
        want_overlay: bool,
    ) -> Vec<VideoId> {
        let frame_glyphs = ctx.params.frame_glyphs;
        let Some(prepared) = prepare_inline_videos_for_overlay(
            &self.caches.video,
            &frame_glyphs.glyphs[glyph_indices],
            0.0,
            0.0,
            Some(want_overlay),
        ) else {
            return Vec::new();
        };
        if prepared.quads.is_empty() {
            return Vec::new();
        }
        self.media_budget.touch(
            crate::media_budget::MediaType::Video,
            crate::video_cache::VIDEO_GPU_POOL_ACCOUNTING_ID,
        );
        let Some(upload) = prepared.upload(&mut self.arenas.image, &self.device, &self.queue)
        else {
            return Vec::new();
        };
        let submitted = prepared.quads.iter().map(|quad| quad.id).collect();
        prepared.draw(
            &mut ctx.pass,
            &upload,
            &self.pipelines.image,
            &self.pipelines.video.bi_planar_video,
        );
        submitted
    }

    /// Draw inline WebKit views (opaque pipeline: DMA-BUF XRGB has alpha=0).
    #[cfg(all(feature = "webview", target_os = "linux"))]
    fn draw_inline_webkit_views_in_range(
        &mut self,
        ctx: &mut FramePassCtx<'_, '_>,
        glyph_indices: Range<usize>,
        want_overlay: bool,
    ) {
        let frame_glyphs = ctx.params.frame_glyphs;
        // Draw inline webkit views (use opaque pipeline — DMA-BUF XRGB has alpha=0)
        {
            let mut quads = Vec::new();
            for glyph in &frame_glyphs.glyphs[glyph_indices] {
                if !ctx
                    .params
                    .mode_line_chrome
                    .matches_glyph(glyph, want_overlay)
                {
                    continue;
                }
                if let Some(quad) = inline_webview_quad(glyph, 0.0, 0.0) {
                    let view_id = quad.id;
                    // Check if webkit texture is ready
                    if self.caches.webview.get(view_id).is_some() {
                        self.media_budget
                            .touch(crate::media_budget::MediaType::WebKit, view_id.get());
                        quads.push(quad);
                    } else {
                        tracing::debug!("WebView {} not found in cache", view_id);
                    }
                }
            }

            let all_vertices: Vec<GlyphVertex> = quads
                .iter()
                .flat_map(|quad| quad.vertices.iter().copied())
                .collect();
            let upload = self
                .arenas
                .image
                .upload(&self.device, &self.queue, &all_vertices);

            let render_pass = &mut ctx.pass;
            render_pass.set_pipeline(&self.pipelines.opaque_image);
            let Some(upload) = upload else {
                return;
            };
            render_pass.set_vertex_buffer(0, upload.buffer_slice());
            for (i, quad) in quads.iter().enumerate() {
                if let Some(cached) = self.caches.webview.get(quad.id) {
                    render_pass.set_bind_group(1, &cached.bind_group, &[]);
                    render_pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
                }
            }
        }
    }

    /// Draw inline shader surfaces (image pipeline, alpha blended). Also
    /// stamps each composited surface as recently drawn so its animation
    /// demand and iTime clock stay live only while visible.
    ///
    /// `iMouse` is not touched here. Deciding which surface the pointer is over
    /// means comparing a pointer position with glyph rects, and these rects are
    /// in the destination presentation's coordinates while the pointer position
    /// this pass carries is in the surface's — the same place for a settled
    /// frame, a different pixel for every frame of a pane morph. The compositor
    /// resolves it against the projection and calls `surface_mouse_hover`.
    fn draw_inline_surfaces_in_range(
        &mut self,
        ctx: &mut FramePassCtx<'_, '_>,
        glyph_indices: Range<usize>,
        want_overlay: bool,
    ) {
        let frame_glyphs = ctx.params.frame_glyphs;
        let mut quads = Vec::new();
        for glyph in &frame_glyphs.glyphs[glyph_indices] {
            if !ctx
                .params
                .mode_line_chrome
                .matches_glyph(glyph, want_overlay)
            {
                continue;
            }
            if let FrameGlyph::Surface {
                surface_id,
                x,
                y,
                width,
                height,
                clip_rect,
                ..
            } = glyph
            {
                let (draw_x, draw_y, clipped_width, clipped_height, u0, u1, v0, v1) =
                    if let Some(clip) = clip_rect {
                        let mut x0 = *x;
                        let mut y0 = *y;
                        let mut w0 = *width;
                        let mut h0 = *height;
                        let mut u0 = 0.0_f32;
                        let mut u1 = 1.0_f32;
                        let mut v0 = 0.0_f32;
                        let mut v1 = 1.0_f32;
                        let left = clip.x;
                        let right = clip.x + clip.width;
                        let top = clip.y;
                        let bottom = clip.y + clip.height;
                        if x0 < left {
                            let cut = left - x0;
                            if cut >= w0 {
                                continue;
                            }
                            x0 = left;
                            w0 -= cut;
                            if *width > 0.0 {
                                u0 += cut / *width;
                            }
                        }
                        if x0 + w0 > right {
                            let cut = (x0 + w0) - right;
                            if cut >= w0 {
                                continue;
                            }
                            w0 -= cut;
                            if *width > 0.0 {
                                u1 -= cut / *width;
                            }
                        }
                        if y0 < top {
                            let cut = top - y0;
                            if cut >= h0 {
                                continue;
                            }
                            y0 = top;
                            h0 -= cut;
                            if *height > 0.0 {
                                v0 += cut / *height;
                            }
                        }
                        if y0 + h0 > bottom {
                            let cut = (y0 + h0) - bottom;
                            if cut >= h0 {
                                continue;
                            }
                            h0 -= cut;
                            if *height > 0.0 {
                                v1 -= cut / *height;
                            }
                        }
                        (x0, y0, w0, h0, u0, u1, v0, v1)
                    } else {
                        (*x, *y, *width, *height, 0.0, 1.0, 0.0, 1.0)
                    };

                if clipped_width <= 0.0 || clipped_height <= 0.0 {
                    continue;
                }

                if self.caches.surface.get(surface_id.get()).is_some() {
                    self.caches.surface.mark_drawn(surface_id.get());
                    self.media_budget
                        .touch(crate::media_budget::MediaType::Surface, surface_id.get());
                    quads.push(MediaQuad {
                        id: surface_id.get(),
                        vertices: textured_quad_vertices_uv(
                            draw_x,
                            draw_y,
                            clipped_width,
                            clipped_height,
                            u0,
                            u1,
                            v0,
                            v1,
                        ),
                    });
                } else {
                    tracing::warn!("shader surface {} not found in cache", surface_id);
                }
            }
        }

        let all_vertices: Vec<GlyphVertex> = quads
            .iter()
            .flat_map(|quad| quad.vertices.iter().copied())
            .collect();
        let Some(upload) = self
            .arenas
            .image
            .upload(&self.device, &self.queue, &all_vertices)
        else {
            return;
        };

        let render_pass = &mut ctx.pass;
        render_pass.set_pipeline(&self.pipelines.image);
        render_pass.set_vertex_buffer(0, upload.buffer_slice());
        for (i, quad) in quads.iter().enumerate() {
            if let Some(cached) = self.caches.surface.get(quad.id) {
                render_pass.set_bind_group(1, &cached.composite_bind_group, &[]);
                render_pass.draw((i * 6) as u32..(i * 6 + 6) as u32, 0..1);
            }
        }
    }
}

#[cfg(test)]
#[path = "layer_media/tests/layer_media_test.rs"]
mod tests;
