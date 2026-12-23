//! Box-border pipelines for the animated border styles, compiled on first use.
//!
//! `rounded_rect.wgsl` draws eleven border styles, chosen per vertex. The
//! renderer's startup pipelines compile it with `STYLED_BORDERS` false, so
//! the backend compiles the solid style only: on DX12's FXC that takes
//! ~15 ms per pipeline, where all eleven styles take ~100 ms. The styles
//! other than solid come only from a face's `BoxBorderStyle`, a Neomacs
//! extension whose default is solid, so most sessions never draw one.
//!
//! The first frame that draws a styled box border starts a worker that
//! compiles the two box-border pipelines with every style. Until they
//! arrive those borders draw solid, through the startup pipelines, and each
//! such frame asks for another (`has_animated_borders`), so the styled
//! pipelines replace the solid stand-ins on the first frame after they exist.

use std::sync::mpsc::{Receiver, TryRecvError};

use super::pipeline_set::{BorderShading, RoundedRectShader, rounded_rect_pipeline};

/// What the styled box-border pipelines compile from. Every field is a
/// shared wgpu handle, so this moves to the compile worker.
pub(crate) struct StyledBorderInputs {
    pub(super) device: wgpu::Device,
    pub(super) module: wgpu::ShaderModule,
    pub(super) layout: wgpu::PipelineLayout,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) stencil_read_state: wgpu::DepthStencilState,
}

impl StyledBorderInputs {
    /// Compile both box-border pipelines with every border style.
    pub(super) fn compile(&self) -> StyledBorderPipelines {
        let shader = RoundedRectShader {
            module: &self.module,
            layout: &self.layout,
            target_format: self.target_format,
        };
        StyledBorderPipelines {
            unclipped: rounded_rect_pipeline(
                &self.device,
                &shader,
                "Styled rounded_rect",
                wgpu::BlendState::ALPHA_BLENDING,
                None,
                BorderShading::Styled,
            ),
            corner_stencil: rounded_rect_pipeline(
                &self.device,
                &shader,
                "Stencil styled rounded_rect",
                wgpu::BlendState::ALPHA_BLENDING,
                Some(self.stencil_read_state.clone()),
                BorderShading::Styled,
            ),
        }
    }
}

/// The box-border pipelines that draw every border style: the styled
/// counterparts of `Pipelines::rounded_rect` and
/// `Pipelines::stencil_rounded_rect`.
pub(crate) struct StyledBorderPipelines {
    unclipped: wgpu::RenderPipeline,
    corner_stencil: wgpu::RenderPipeline,
}

/// Whether a box-border draw is clipped to a child frame's rounded corners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BorderClip {
    Unclipped,
    CornerStencil,
}

impl BorderClip {
    pub(crate) fn from_corner_stencil(use_stencil: bool) -> Self {
        if use_stencil {
            Self::CornerStencil
        } else {
            Self::Unclipped
        }
    }
}

/// Whether the styled pipelines can draw a styled border, as `request`
/// reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StyledAvailability {
    /// Compiled: styled borders draw with their style.
    Ready,
    /// A worker is compiling them: styled borders draw solid, and the
    /// frame must ask for another so the style appears once they arrive.
    Pending,
    /// They will never exist: styled borders draw solid for good, and no
    /// frame needs to ask for another on their account.
    Unavailable,
}

/// Where the styled box-border pipelines are.
pub(crate) enum StyledBorders {
    /// No styled border has been drawn; nothing is compiled.
    Idle(StyledBorderInputs),
    /// A worker is compiling them. Styled borders draw solid meanwhile.
    Compiling(Receiver<StyledBorderPipelines>),
    Ready(StyledBorderPipelines),
    /// The worker could not start, or stopped without pipelines (a wgpu
    /// validation error). Styled borders stay solid.
    Unavailable,
}

impl StyledBorders {
    pub(crate) fn new(inputs: StyledBorderInputs) -> Self {
        Self::Idle(inputs)
    }

    /// A frame draws a styled border: start compiling if nothing has, and
    /// say whether the styled pipelines can draw it.
    pub(crate) fn request(&mut self) -> StyledAvailability {
        let (state, availability) = match std::mem::replace(self, Self::Unavailable) {
            Self::Idle(inputs) => match Self::start_worker(inputs) {
                Some(receiver) => (Self::Compiling(receiver), StyledAvailability::Pending),
                None => (Self::Unavailable, StyledAvailability::Unavailable),
            },
            Self::Compiling(receiver) => (Self::Compiling(receiver), StyledAvailability::Pending),
            Self::Ready(pipelines) => (Self::Ready(pipelines), StyledAvailability::Ready),
            Self::Unavailable => (Self::Unavailable, StyledAvailability::Unavailable),
        };
        *self = state;
        availability
    }

    /// Start the compile worker, or log why it could not start.
    fn start_worker(inputs: StyledBorderInputs) -> Option<Receiver<StyledBorderPipelines>> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("gpu-styled-borders".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                let pipelines = inputs.compile();
                tracing::debug!(
                    elapsed_us = started.elapsed().as_micros() as u64,
                    "styled box-border pipelines compiled"
                );
                // The renderer may be gone; then nobody wants them.
                let _ = sender.send(pipelines);
            });
        match spawned {
            Ok(_) => Some(receiver),
            Err(error) => {
                tracing::warn!(%error, "styled box borders stay solid: compile worker did not start");
                None
            }
        }
    }

    /// Take the worker's pipelines if they have arrived. Called once per
    /// frame, before the frame draws.
    pub(crate) fn poll(&mut self) {
        let Self::Compiling(receiver) = self else {
            return;
        };
        match receiver.try_recv() {
            Ok(pipelines) => *self = Self::Ready(pipelines),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                tracing::error!(
                    "styled box borders stay solid: compile worker exited without pipelines"
                );
                *self = Self::Unavailable;
            }
        }
    }

    /// Block until a compiling worker delivers its pipelines or stops.
    pub(crate) fn wait(&mut self) {
        let Self::Compiling(receiver) = self else {
            return;
        };
        *self = match receiver.recv() {
            Ok(pipelines) => Self::Ready(pipelines),
            Err(_) => {
                tracing::error!(
                    "styled box borders stay solid: compile worker exited without pipelines"
                );
                Self::Unavailable
            }
        };
    }

    /// The pipeline that draws a box-border batch: the styled one for CLIP
    /// when the batch has a styled border (STYLED) and it is compiled, else
    /// SOLID, the startup pipeline, which draws every border solid.
    pub(crate) fn batch_pipeline<'a>(
        &'a self,
        solid: &'a wgpu::RenderPipeline,
        styled: bool,
        clip: BorderClip,
    ) -> &'a wgpu::RenderPipeline {
        match (styled, self.pipeline(clip)) {
            (true, Some(pipeline)) => pipeline,
            (true, None) | (false, _) => solid,
        }
    }

    /// The pipeline that draws every style for CLIP, once compiled.
    fn pipeline(&self, clip: BorderClip) -> Option<&wgpu::RenderPipeline> {
        match self {
            Self::Ready(pipelines) => Some(match clip {
                BorderClip::Unclipped => &pipelines.unclipped,
                BorderClip::CornerStencil => &pipelines.corner_stencil,
            }),
            Self::Idle(_) | Self::Compiling(_) | Self::Unavailable => None,
        }
    }
}

#[cfg(test)]
#[path = "tests/styled_borders_test.rs"]
mod tests;
