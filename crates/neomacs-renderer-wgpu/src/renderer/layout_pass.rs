//! Drawing one composed presentation with its panes somewhere other than
//! where the presentation puts them.
//!
//! Everything up to here produces a picture of the *destination*: the frame as
//! it will look once the layout change has settled. A pane morph does not
//! change that picture — it changes where each piece of it is drawn. So the
//! composed frame is rendered once into a texture and then blitted back one
//! pane at a time, each from the region of the picture the pane owns to the
//! rect the pane currently occupies.
//!
//! # Why not re-render per pane
//!
//! Re-running layout for each pane at each intermediate size would be both far
//! more expensive and *wrong*: it would reflow the text as the pane narrowed,
//! so the user would watch their lines rewrap dozens of times on the way to a
//! width they never asked to read at. Sampling one finished picture keeps the
//! text exactly as it will be when the motion ends; only its position moves.
//!
//! # Why the source region is anchored at the pane's destination origin
//!
//! A pane that is moving or changing size shows its destination content at
//! natural scale. The region it samples starts at its destination origin and
//! extends by its current size, and that region is drawn into its current
//! rect one texel per pixel. Stretching that picture would resample glyphs
//! the user is still reading.
//!
//! A window that is opening or closing is the exception. `content_size` is
//! then the finished window, while `bounds` is a uniform scale of that
//! window. For a split, the opening card sits inside the ground the
//! neighbour has given up, and `mat` is that ground, so the border and
//! shadow cannot paint on the neighbour. Those marks are shades of the
//! frame background, they fade with the window, and they are gone once the
//! window is at full size. A window that is opening is drawn after the
//! windows that are resizing, in that gap. A window that is closing is
//! drawn before them, so their boxes cover it and the close shows only in
//! the ground they have not reached.
//!
//! A morph that keeps only that card, because every surviving box is
//! already where the new layout puts it, has no resizing window to cover
//! the slot. The backdrop would show the settled window around the card.
//! A zero-sample destination blit is paper over that slot, drawn before
//! any card. It stops short of a window that did not move. Frame chrome
//! sits outside the slot and stays in the backdrop.
//!
//! One consequence is worth naming, because it looks like a bug and is not.
//! A pane still larger than its destination samples past its destination edge,
//! into the region the picture gives to whatever sits there — its new
//! neighbour, or the mode line and echo area below. As the pane's quad narrows
//! toward its final size, that borrowed strip narrows with it and the real
//! neighbour is uncovered underneath. The result reads as the old window
//! shrinking to reveal the new one, which is what a split looks like, and it
//! is why the quad itself is the clip: there is nothing to draw outside it.

use crate::renderer::{GlyphVertex, WgpuRenderer};
use neomacs_display_protocol::types::{Color, Rect};

/// Which picture a pane's pixels come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneSource {
    /// The frame just composed. Every pane that still exists reads from here.
    Destination,
    /// The composition before it, which is the only place a pane the
    /// destination no longer contains still has pixels. A window that has been
    /// deleted is absent from the new presentation entirely, so there is
    /// nothing of it to sample there — without this it can only vanish.
    Previous,
}

/// One pane's placement for this frame, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PaneBlit {
    /// Where the pane is drawn right now.
    pub bounds: Rect,
    /// Where in its source picture its content lives.
    pub content_origin: (f32, f32),
    /// How much of the source picture this quad samples.
    ///
    /// Equal to `bounds` for a pane drawn at natural scale. The finished
    /// window, for a window that is opening: both axes of that picture scale
    /// into `bounds`. Zero on both axes, with [`Self::mat`] set, contributes
    /// no quad. On the previous picture that is a closing card's border and
    /// shadow. On the destination picture it is paper covering the opening
    /// slot, drawn before the card.
    pub content_size: (f32, f32),
    pub source: PaneSource,
    /// The source picture's interpolation weight for a pane entering or leaving.
    pub opacity: f32,
    /// The slot a pop-in has not yet filled, or has not yet left.
    ///
    /// `None` for a window whose box is only moving, and once a pop-in is at
    /// full size. While it is set, the pass draws a border and a shadow
    /// around `bounds`, clipped to this rect.
    pub mat: Option<Rect>,
    /// This picture is a window that is closing.
    ///
    /// The pass draws it before the windows that are resizing, so their boxes
    /// cover it. A fitted patch can sample a region within half a pixel of
    /// the rect it draws: at the start of the close, and for a thin patch
    /// until the scale has moved further. The old wrapping of a window that
    /// stays is the same previous picture at natural scale, and it is not
    /// this.
    pub closing: bool,
}

/// One solid rect of the opening window's cradle.
#[derive(Clone, Copy, Debug, PartialEq)]
struct InkMark {
    rect: Rect,
    color: Color,
    layer: InkLayer,
}

/// Where a cradle mark sits relative to the scaled window picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InkLayer {
    /// Paper and shadow, painted after the backdrop and before the picture.
    Under,
    /// The border, painted after the picture and before the previous panes.
    Over,
}

/// How far a drop shadow steps down and to the right, in logical pixels.
const SHADOW_OFFSET_X: f32 = 3.0;
const SHADOW_OFFSET_Y: f32 = 4.0;
/// The tighter shadow band, and the wider, softer one behind it.
const SHADOW_NEAR: f32 = 4.0;
const SHADOW_WIDE: f32 = 10.0;
/// The wider band is the same shade at a lower strength.
const WIDE_ALPHA_SCALE: f32 = 0.45;
/// The rim around the scaled window, inset so it stays on the picture.
const BORDER_PX: f32 = 1.5;

/// Shadow and border for one pop-in.
///
/// `paper` is the frame background. The border and shadow are the same
/// shades a page curl uses on that paper: light paper darkens, dark paper
/// lightens, and the hue stays. `opacity` fades them with the window. The
/// shadow is clipped to `slot`, so it stays inside the window's place and
/// does not paint the minibuffer. The border is inset on the scaled window.
/// The slot itself is not filled: an opaque cradle would hide the window
/// that is still resizing across that place.
fn opening_marks(window: Rect, slot: Rect, paper: Color, opacity: f32) -> Vec<InkMark> {
    let mut marks = Vec::new();
    if opacity <= 0.0 || slot.width <= 0.0 || slot.height <= 0.0 {
        return marks;
    }
    let fade = |mut color: Color| {
        color.a *= opacity;
        color
    };
    let cues = super::deform::page_curl_cue_colors(paper);
    let mut wide = cues.shadow;
    wide.a *= WIDE_ALPHA_SCALE;
    for (reach, color) in [(SHADOW_WIDE, wide), (SHADOW_NEAR, cues.shadow)] {
        let shadow = Rect::new(
            window.x + SHADOW_OFFSET_X - reach,
            window.y + SHADOW_OFFSET_Y - reach,
            window.width + reach * 2.0,
            window.height + reach * 2.0,
        );
        if let Some(rect) = clip_to(shadow, slot) {
            marks.push(InkMark {
                rect,
                color: fade(color),
                layer: InkLayer::Under,
            });
        }
    }
    let thickness = BORDER_PX.min(window.width * 0.5).min(window.height * 0.5);
    if thickness > 0.0 {
        let inner_height = (window.height - thickness * 2.0).max(0.0);
        let strips = [
            Rect::new(window.x, window.y, window.width, thickness),
            Rect::new(
                window.x,
                window.y + window.height - thickness,
                window.width,
                thickness,
            ),
            Rect::new(window.x, window.y + thickness, thickness, inner_height),
            Rect::new(
                window.x + window.width - thickness,
                window.y + thickness,
                thickness,
                inner_height,
            ),
        ];
        for rect in strips {
            if rect.width > 0.0 && rect.height > 0.0 {
                marks.push(InkMark {
                    rect,
                    color: fade(cues.border),
                    layer: InkLayer::Over,
                });
            }
        }
    }
    marks
}

/// Whether this blit contributes a textured quad.
///
/// A closing card is several fitted patches plus one envelope. The envelope's
/// sample is zero and its `mat` is the slot, so the pass draws the border and
/// shadow once around the whole card. The patches keep their textures and
/// carry no slot. An opening card has a real sample and still draws. A
/// destination blit with an empty sample is paper over the slot, not a quad.
fn draws_picture(pane: &PaneBlit) -> bool {
    pane.mat.is_none() || pane.content_size.0 > 0.0 || pane.content_size.1 > 0.0
}

/// Whether this picture is a card drawn apart from the windows that are resizing.
///
/// A closing card is marked, because its sample matches the drawn rect at the
/// start of the close and for a thin patch afterwards. `mat` covers the frame
/// where the device grid snaps an opening card onto its slot. Size still
/// catches an opening card whose slot was not recorded. The old wrapping of a
/// window that stays matches its rect and is not a card, so it keeps drawing
/// over its destination underlayer.
fn popin_picture(pane: &PaneBlit) -> bool {
    pane.closing
        || pane.mat.is_some()
        || (pane.content_size.0 - pane.bounds.width).abs() > 0.5
        || (pane.content_size.1 - pane.bounds.height).abs() > 0.5
}

/// Paper covering an opening slot, when this blit is that cover.
///
/// The sample is empty and the picture is the destination, so it is not the
/// closing card's border. The rect is `bounds`: a still window that overlaps
/// the slot has already been cut out.
fn slot_cover(pane: &PaneBlit) -> Option<Rect> {
    if pane.source != PaneSource::Destination || pane.mat.is_none() {
        return None;
    }
    if pane.content_size.0 > 0.0 || pane.content_size.1 > 0.0 {
        return None;
    }
    (pane.bounds.width > 0.0 && pane.bounds.height > 0.0).then_some(pane.bounds)
}

/// How the slot cover is drawn.
///
/// `color` is the vertex color. `output_alpha` is the frame opacity the
/// background blend writes. `replaces` selects that blend: the covered
/// pixels become the premultiplied frame background, and the window that
/// was there does not show through. An opaque frame keeps the ordinary
/// rect blend and the paper color unchanged.
struct SlotCoverInk {
    color: Color,
    output_alpha: f32,
    replaces: bool,
}

/// The slot cover for `paper` at `background_alpha`.
///
/// The glyph pass clears with `paper.a * background_alpha` and premultiplied
/// RGB. The cover has to land on that same color. Blending a translucent
/// paper over the finished frame would leave the settled window visible, and
/// painting `paper` as stored would make a translucent frame opaque.
fn slot_cover_ink(paper: Color, background_alpha: f32) -> SlotCoverInk {
    if background_alpha >= 1.0 - 1e-6 {
        return SlotCoverInk {
            color: paper,
            output_alpha: 1.0,
            replaces: false,
        };
    }
    let alpha = (paper.a * background_alpha).clamp(0.0, 1.0);
    SlotCoverInk {
        color: Color::new(paper.r * alpha, paper.g * alpha, paper.b * alpha, 1.0),
        output_alpha: alpha,
        replaces: true,
    }
}

/// The overlap of `rect` and `bounds`, when it has area.
fn clip_to(rect: Rect, bounds: Rect) -> Option<Rect> {
    let x = rect.x.max(bounds.x);
    let y = rect.y.max(bounds.y);
    let right = (rect.x + rect.width).min(bounds.x + bounds.width);
    let bottom = (rect.y + rect.height).min(bounds.y + bounds.height);
    let width = right - x;
    let height = bottom - y;
    (width > 0.0 && height > 0.0).then_some(Rect::new(x, y, width, height))
}

impl WgpuRenderer {
    /// Draw `panes` from the composed picture in `source` onto `destination`.
    ///
    /// `frame_size` is the composed picture's logical size, which is what the
    /// source coordinates are relative to. `paper` is the frame background.
    /// `background_alpha` is the frame opacity the glyph pass multiplies into
    /// that background. A pop-in's border and shadow are shades of `paper`,
    /// faded with the window, while that window is still smaller than its slot.
    pub fn render_pane_layout(
        &mut self,
        source: &wgpu::BindGroup,
        previous: Option<&wgpu::BindGroup>,
        destination: &wgpu::TextureView,
        frame_size: (f32, f32),
        panes: &[PaneBlit],
        paper: Color,
        background_alpha: f32,
    ) {
        let (frame_width, frame_height) = frame_size;
        if frame_width <= 0.0 || frame_height <= 0.0 || panes.is_empty() {
            return;
        }

        let corner = |x: f32, y: f32, u: f32, v: f32, a: f32| GlyphVertex {
            position: [x, y],
            tex_coords: [u, v],
            // The copy shader weights premultiplied RGB and alpha together.
            // The patch blend applies the complementary destination weight.
            color: [1.0, 1.0, 1.0, a],
        };

        let mut vertices = Vec::with_capacity((panes.len() + 1) * 6);
        let mut body_dest = Vec::new();
        let mut body_prev = Vec::new();
        let mut popin_dest = Vec::new();
        let mut popin_prev = Vec::new();
        // The settled picture, underneath everything: the frame the motion is
        // travelling toward. It is a backdrop. The parts of the frame no pane
        // owns (echo area, tab bar, tool bar, padding) stay visible because of
        // it, and a growing pane's gap shows it where the old picture has no
        // pixels.
        //
        // The staying window's `Previous` picture draws over its destination
        // underlayer, at the weight the blit carries. That weight is 1, so
        // the old picture covers the settled mode line until the moving edge
        // arrives. A pop-in draws after that, so the card is visible while
        // the neighbour's box is still crossing its slot. The previous
        // picture is why the composition ring has to already be warm when the
        // change lands: see `RenderFeaturePlan::compose_offscreen`.
        vertices.extend_from_slice(&[
            corner(0.0, 0.0, 0.0, 0.0, 1.0),
            corner(frame_width, 0.0, 1.0, 0.0, 1.0),
            corner(frame_width, frame_height, 1.0, 1.0, 1.0),
            corner(0.0, 0.0, 0.0, 0.0, 1.0),
            corner(frame_width, frame_height, 1.0, 1.0, 1.0),
            corner(0.0, frame_height, 0.0, 1.0, 1.0),
        ]);
        // Quads are grouped by source, because a bind group cannot change
        // within one draw call.
        for pane in panes {
            // The envelope is the border and shadow. Uploading it would smear
            // one texel across the card, on top of the fitted patches.
            if !draws_picture(pane) {
                continue;
            }
            // The pane's rect *is* what it draws. There is no clamp here any
            // more: the compositor clamps when it builds the placement, so the
            // quad and the interaction projection are the same rectangle by
            // construction. Clamping here as well made this the second place
            // that decided a pane's geometry, and the projection -- built from
            // the unclamped rect -- claimed the vacated strip beside a
            // shrinking pane and translated a click there by the pane's whole
            // travel, off the end of the frame.
            let drawn_w = pane.bounds.width;
            let drawn_h = pane.bounds.height;
            let u0 = pane.content_origin.0 / frame_width;
            let v0 = pane.content_origin.1 / frame_height;
            let u1 = (pane.content_origin.0 + pane.content_size.0) / frame_width;
            let v1 = (pane.content_origin.1 + pane.content_size.1) / frame_height;
            let x0 = pane.bounds.x;
            let y0 = pane.bounds.y;
            let x1 = pane.bounds.x + drawn_w;
            let y1 = pane.bounds.y + drawn_h;
            let quad = [
                corner(x0, y0, u0, v0, pane.opacity),
                corner(x1, y0, u1, v0, pane.opacity),
                corner(x1, y1, u1, v1, pane.opacity),
                corner(x0, y0, u0, v0, pane.opacity),
                corner(x1, y1, u1, v1, pane.opacity),
                corner(x0, y1, u0, v1, pane.opacity),
            ];
            // A closing card stays under the windows that are resizing even
            // when its sample matches the rect it draws. An opening card is
            // the other pop-in. A window whose box is only moving samples
            // its rect at 1:1 and stays in the body.
            let popin = popin_picture(pane);
            let bucket = match (pane.source, popin) {
                (PaneSource::Destination, false) => &mut body_dest,
                (PaneSource::Destination, true) => &mut popin_dest,
                // Dropped when there is no previous composition. The first frame a
                // window is ever drawn on has no history, and an unwritten
                // texture would show whatever that memory held.
                (PaneSource::Previous, false) if previous.is_some() => &mut body_prev,
                (PaneSource::Previous, true) if previous.is_some() => &mut popin_prev,
                (PaneSource::Previous, _) => continue,
            };
            bucket.extend_from_slice(&quad);
        }
        let body_dest_start = vertices.len() as u32;
        vertices.append(&mut body_dest);
        let body_prev_start = vertices.len() as u32;
        vertices.append(&mut body_prev);
        let popin_dest_start = vertices.len() as u32;
        vertices.append(&mut popin_dest);
        let popin_prev_start = vertices.len() as u32;
        vertices.append(&mut popin_prev);
        let vertex_end = vertices.len() as u32;
        // Shadow under each pop-in, border over it, clipped to the slot.
        // A closing window's marks travel with its picture, before the windows
        // that are resizing, so those boxes cover the card. An opening
        // window's marks stay with its picture, after those boxes.
        let cover_ink = slot_cover_ink(paper, background_alpha);
        let mut mask = Vec::new();
        let mut close_under = Vec::new();
        let mut close_over = Vec::new();
        let mut open_under = Vec::new();
        let mut open_over = Vec::new();
        for pane in panes {
            // A discarded previous picture leaves the close running. Its
            // shadow and border would paint over the settled frame with no
            // card under them. An opening window's marks do not need that
            // picture.
            if pane.source == PaneSource::Previous && previous.is_none() {
                continue;
            }
            if let Some(fill) = slot_cover(pane) {
                // The card is drawn later, over this. The color matches the
                // frame clear, so a translucent frame stays translucent and
                // the settled window does not show around the card.
                self.add_rect(
                    &mut mask,
                    fill.x,
                    fill.y,
                    fill.width,
                    fill.height,
                    &cover_ink.color,
                );
                continue;
            }
            let Some(slot) = pane.mat else {
                continue;
            };
            for mark in opening_marks(pane.bounds, slot, paper, pane.opacity) {
                let dest = match (pane.source, mark.layer) {
                    (PaneSource::Previous, InkLayer::Under) => &mut close_under,
                    (PaneSource::Previous, InkLayer::Over) => &mut close_over,
                    (PaneSource::Destination, InkLayer::Under) => &mut open_under,
                    (PaneSource::Destination, InkLayer::Over) => &mut open_over,
                };
                self.add_rect(
                    dest,
                    mark.rect.x,
                    mark.rect.y,
                    mark.rect.width,
                    mark.rect.height,
                    &mark.color,
                );
            }
        }
        let mask_end = mask.len() as u32;
        mask.append(&mut close_under);
        let close_under_end = mask.len() as u32;
        mask.append(&mut close_over);
        let close_over_end = mask.len() as u32;
        mask.append(&mut open_under);
        let open_under_end = mask.len() as u32;
        mask.append(&mut open_over);
        let ink_end = mask.len() as u32;
        let upload = self
            .arenas
            .image
            .upload(&self.device, &self.queue, &vertices);
        let Some(upload) = upload else {
            return;
        };
        let ink = if mask.is_empty() {
            None
        } else {
            self.arenas.rect.upload(&self.device, &self.queue, &mask)
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Pane Layout Encoder"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Pane Layout Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: destination,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Cleared rather than loaded: whatever was on the
                        // target is a picture of the *previous* frame, and
                        // letting it show through would put two layouts on
                        // screen at once. The base quad above covers the target
                        // completely, so nothing is left cleared.
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipelines.surface_copy);
            let Ok(frame_params) = self.frame_parameters() else {
                return;
            };
            pass.set_bind_group(0, frame_params.binding(), &[]);
            pass.set_bind_group(1, source, &[]);
            pass.set_vertex_buffer(0, upload.buffer_slice());
            pass.draw(0..6, 0..1);
            // A patch mixes with what is already there by its blit weight.
            // Weight 1 replaces that rect. The windows that stay pass 1, and
            // they are drawn after a window that is closing, so their boxes
            // cover that card. A window that is opening passes its fade and
            // is drawn after those boxes, so its card stays visible. Each
            // card's shadow is drawn just before it and its border just after.
            let draw_range = |pass: &mut wgpu::RenderPass<'_>,
                              start: u32,
                              end: u32,
                              texture: &wgpu::BindGroup| {
                if start >= end {
                    return;
                }
                pass.set_pipeline(&self.pipelines.picture_interpolate);
                pass.set_bind_group(0, frame_params.binding(), &[]);
                pass.set_bind_group(1, texture, &[]);
                pass.set_vertex_buffer(0, upload.buffer_slice());
                let mut at = start;
                while at < end {
                    let weight = vertices[at as usize].color[3] as f64;
                    pass.set_blend_constant(wgpu::Color {
                        r: weight,
                        g: weight,
                        b: weight,
                        a: weight,
                    });
                    pass.draw(at..at + 6, 0..1);
                    at += 6;
                }
            };
            let draw_ink = |pass: &mut wgpu::RenderPass<'_>, start: u32, end: u32| {
                if start >= end {
                    return;
                }
                let Some(ink) = ink.as_ref() else {
                    return;
                };
                pass.set_pipeline(&self.pipelines.rect);
                pass.set_bind_group(0, frame_params.binding(), &[]);
                pass.set_vertex_buffer(0, ink.buffer_slice());
                pass.draw(start..end, 0..1);
            };
            // Paper over an opening slot, before any card. A closing card is
            // drawn after it, so the close stays visible where the two meet.
            // The windows that did not move were cut out of this rect. A
            // translucent frame replaces the slot with the premultiplied
            // background; blending the paper on top would leave the window.
            if cover_ink.replaces {
                if mask_end > 0
                    && let Some(ink) = ink.as_ref()
                {
                    pass.set_blend_constant(wgpu::Color {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: cover_ink.output_alpha as f64,
                    });
                    pass.set_pipeline(&self.pipelines.background_rect);
                    pass.set_bind_group(0, frame_params.binding(), &[]);
                    pass.set_vertex_buffer(0, ink.buffer_slice());
                    pass.draw(0..mask_end, 0..1);
                }
            } else {
                draw_ink(&mut pass, 0, mask_end);
            }
            draw_ink(&mut pass, mask_end, close_under_end);
            if let Some(previous) = previous {
                draw_range(&mut pass, popin_prev_start, vertex_end, previous);
            }
            draw_ink(&mut pass, close_under_end, close_over_end);
            draw_range(&mut pass, body_dest_start, body_prev_start, source);
            if let Some(previous) = previous {
                draw_range(&mut pass, body_prev_start, popin_dest_start, previous);
            }
            draw_ink(&mut pass, close_over_end, open_under_end);
            draw_range(&mut pass, popin_dest_start, popin_prev_start, source);
            draw_ink(&mut pass, open_under_end, ink_end);
        }
        self.queue.submit(std::iter::once(encoder.finish()));
    }
}

#[cfg(test)]
#[path = "layout_pass/tests/layout_pass_test.rs"]
mod tests;
