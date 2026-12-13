//! Transactional per-window layout outcomes.
//!
//! A window may begin an attempt with retained or face-estimated chrome
//! metrics.  Shaping the tab/header/mode rows produces their actual intrinsic
//! metrics.  A mismatch is a layout invalidation: callers must discard the
//! attempt and retry before publishing any body/cursor/spatial output.

use crate::display_face_policy::EffectiveWindowDefaultFace;
use crate::display_frame_output::WindowFrameGeometry;
use crate::neovm_bridge::DividerCornerPolicy;
use crate::types::{FrameParams, WindowParams};
use neomacs_display_protocol::types::Rect;
use neovm_core::window::PresentedWindowRegions;
use neovm_core::window::WindowDisplaySnapshot;

/// The vertical metrics that partition one leaf window's body from its chrome.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct WindowChromeMetrics {
    pub(crate) tab_line_height: f32,
    pub(crate) header_line_height: f32,
    pub(crate) mode_line_height: f32,
}

impl WindowChromeMetrics {
    pub(crate) fn from_params(params: &WindowParams) -> Self {
        Self {
            tab_line_height: params.tab_line_height,
            header_line_height: params.header_line_height,
            mode_line_height: params.mode_line_height,
        }
    }

    pub(crate) fn from_snapshot(snapshot: &WindowDisplaySnapshot) -> Self {
        Self {
            tab_line_height: snapshot.tab_line_height.max(0) as f32,
            header_line_height: snapshot.header_line_height.max(0) as f32,
            mode_line_height: snapshot.mode_line_height.max(0) as f32,
        }
    }

    /// Seed a new attempt with accepted metrics while respecting the current
    /// window's wants-* decision.  A newly enabled row has no retained positive
    /// metric, so it keeps the bridge's face estimate for its first attempt.
    pub(crate) fn seed_params(self, params: &mut WindowParams) {
        params.tab_line_height =
            retained_or_estimated(params.tab_line_height, self.tab_line_height);
        params.header_line_height =
            retained_or_estimated(params.header_line_height, self.header_line_height);
        params.mode_line_height =
            retained_or_estimated(params.mode_line_height, self.mode_line_height);
    }

    fn is_stable_with(self, measured: Self) -> bool {
        metric_is_stable(self.tab_line_height, measured.tab_line_height)
            && metric_is_stable(self.header_line_height, measured.header_line_height)
            && metric_is_stable(self.mode_line_height, measured.mode_line_height)
    }
}

/// The complete physical partition of one leaf window.
///
/// This is a layout-domain value, not a renderer reconstruction.  Body rows,
/// chrome, scroll bars, hit testing, popup anchors, and evaluator queries must
/// all consume rectangles projected from this same value. GNU deliberately
/// uses disjoint bottom-owned corners for hit classification (xdisp.c:2945),
/// while its draw routines may overlap those dividers (xdisp.c:37780). Keep
/// that visual projection private; it is not overlapping interaction geometry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowLayoutBox {
    chrome: WindowChromeMetrics,
    regions: PresentedWindowRegions,
    divider_paint: WindowDividerPaint,
}

/// Visual rectangles derived with the accepted interaction partition. They
/// need not be disjoint: GNU draws the right edge last in its overlap case.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowDividerPaint {
    pub(crate) right: Option<Rect>,
    pub(crate) bottom: Option<Rect>,
    corner: DividerCornerPolicy,
}

impl WindowDividerPaint {
    pub(crate) fn right_paints_last(self) -> bool {
        self.corner == DividerCornerPolicy::Overlap && self.right.is_some() && self.bottom.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) struct WindowDividerLayout {
    right_edge: f32,
    bottom_edge: f32,
    right_width: f32,
    bottom_height: f32,
    corner: DividerCornerPolicy,
}

impl WindowDividerLayout {
    pub(crate) fn resolve(
        params: &WindowParams,
        frame_params: &FrameParams,
        geometry: WindowFrameGeometry,
    ) -> Self {
        let right_width = if !params.is_minibuffer()
            && !geometry.is_rightmost
            && frame_params.right_divider_width > 0
        {
            frame_params.right_divider_width as f32
        } else {
            0.0
        };
        let bottom_height = if geometry.has_bottom_divider(params, frame_params) {
            frame_params.bottom_divider_width as f32
        } else {
            0.0
        };
        Self {
            right_edge: geometry.right_edge,
            bottom_edge: geometry.bottom_edge,
            right_width,
            bottom_height,
            corner: geometry.divider_corner,
        }
    }

    #[cfg(test)]
    pub(crate) fn without_dividers(params: &WindowParams) -> Self {
        Self {
            right_edge: params.bounds.x + params.bounds.width,
            bottom_edge: params.bounds.y + params.bounds.height,
            right_width: 0.0,
            bottom_height: 0.0,
            corner: DividerCornerPolicy::Overlap,
        }
    }
}

/// Exact physical partition under which retained rows were produced.
///
/// Equality is the cache reuse gate.  Keeping the whole partition together
/// prevents a new margin, fringe ordering, scroll bar, or chrome height from
/// accidentally reusing rows whose origin/clip belonged to an older layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowPartitionSignature {
    regions: PresentedWindowRegions,
}

impl WindowPartitionSignature {
    pub(crate) fn from_layout_box(layout_box: WindowLayoutBox) -> Self {
        Self {
            regions: layout_box.regions(),
        }
    }

    pub(crate) fn text_body(self) -> Rect {
        self.regions.text_body
    }

    /// Whether two window partitions share identical outer bounds, dividers,
    /// margins, fringes, scrollbars, and horizontal text-body geometry,
    /// ignoring vertical chrome height differences (header/tab/mode line).
    /// Used by GNU's `needs_no_redisplay` window skip (`xdisp.c:14213-14231`).
    pub(crate) fn outer_and_non_chrome_match(self, other: Self) -> bool {
        let a = self.regions;
        let b = other.regions;
        let opt_x_w = |r: Option<Rect>| r.map(|r| (r.x.to_bits(), r.width.to_bits()));
        let opt_h = |r: Option<Rect>| r.map(|r| r.height.to_bits());
        a.outer == b.outer
            && a.left_margin_columns == b.left_margin_columns
            && a.right_margin_columns == b.right_margin_columns
            && a.right_divider == b.right_divider
            && a.bottom_divider == b.bottom_divider
            && a.text_body.x.to_bits() == b.text_body.x.to_bits()
            && a.text_body.width.to_bits() == b.text_body.width.to_bits()
            && opt_x_w(a.left_margin) == opt_x_w(b.left_margin)
            && opt_x_w(a.right_margin) == opt_x_w(b.right_margin)
            && opt_x_w(a.left_fringe) == opt_x_w(b.left_fringe)
            && opt_x_w(a.right_fringe) == opt_x_w(b.right_fringe)
            && opt_x_w(a.left_scroll_bar) == opt_x_w(b.left_scroll_bar)
            && opt_x_w(a.right_scroll_bar) == opt_x_w(b.right_scroll_bar)
            && opt_h(a.horizontal_scroll_bar) == opt_h(b.horizontal_scroll_bar)
    }

    #[cfg(test)]
    pub(crate) fn from_regions(regions: PresentedWindowRegions) -> Self {
        Self { regions }
    }

    #[cfg(test)]
    pub(crate) fn regions_mut(&mut self) -> &mut PresentedWindowRegions {
        &mut self.regions
    }
}

impl WindowLayoutBox {
    pub(crate) fn resolve(
        params: &WindowParams,
        chrome: WindowChromeMetrics,
        dividers: WindowDividerLayout,
    ) -> Self {
        let outer = params.bounds;
        let tab_h = chrome.tab_line_height.max(0.0);
        let header_h = chrome.header_line_height.max(0.0);
        let mode_h = chrome.mode_line_height.max(0.0);
        let right_divider_w = dividers.right_width.max(0.0).min(outer.width.max(0.0));
        let bottom_divider_h = dividers.bottom_height.max(0.0).min(outer.height.max(0.0));
        let content_width = (outer.width - right_divider_w).max(0.0);
        let content_height = (outer.height - bottom_divider_h).max(0.0);
        let hscroll_h = if params.horizontal_scroll_bar {
            params.scroll_bar_pixel_height.max(0.0)
        } else {
            0.0
        };
        let body_y = outer.y + tab_h + header_h;
        let body_h = (content_height - tab_h - header_h - hscroll_h - mode_h).max(0.0);
        let body = Rect::new(
            params.text_bounds.x,
            body_y,
            (params.text_bounds.width - right_divider_w).max(0.0),
            body_h,
        );
        let band = |x: f32, width: f32| (width > 0.0).then(|| Rect::new(x, body_y, width, body_h));

        let left_sb_w = if params.vertical_scroll_bar_side.as_deref() == Some("left") {
            params.scroll_bar_pixel_width.max(0.0)
        } else {
            0.0
        };
        let right_sb_w = if params.vertical_scroll_bar_side.as_deref() == Some("right") {
            params.scroll_bar_pixel_width.max(0.0)
        } else {
            0.0
        };

        let mut left_x = outer.x;
        let left_scroll_bar = band(left_x, left_sb_w);
        left_x += left_sb_w;
        let (left_fringe, left_margin) = if params.fringes_outside_margins {
            let fringe = band(left_x, params.left_fringe_width);
            left_x += params.left_fringe_width.max(0.0);
            let margin = band(left_x, params.left_margin_width);
            (fringe, margin)
        } else {
            let margin = band(left_x, params.left_margin_width);
            left_x += params.left_margin_width.max(0.0);
            let fringe = band(left_x, params.left_fringe_width);
            (fringe, margin)
        };

        let mut right_x = body.x + body.width;
        let (right_fringe, right_margin) = if params.fringes_outside_margins {
            let margin = band(right_x, params.right_margin_width);
            right_x += params.right_margin_width.max(0.0);
            let fringe = band(right_x, params.right_fringe_width);
            right_x += params.right_fringe_width.max(0.0);
            (fringe, margin)
        } else {
            let fringe = band(right_x, params.right_fringe_width);
            right_x += params.right_fringe_width.max(0.0);
            let margin = band(right_x, params.right_margin_width);
            right_x += params.right_margin_width.max(0.0);
            (fringe, margin)
        };
        let right_scroll_bar = band(right_x, right_sb_w);

        let optional_rect = |rect: Rect| (rect.width > 0.0 && rect.height > 0.0).then_some(rect);
        let tab_line = optional_rect(Rect::new(outer.x, outer.y, content_width, tab_h));
        let header_line =
            optional_rect(Rect::new(outer.x, outer.y + tab_h, content_width, header_h));
        let horizontal_scroll_bar = optional_rect(Rect::new(
            outer.x,
            body_y + body_h,
            content_width,
            hscroll_h,
        ));
        let mode_line = optional_rect(Rect::new(
            outer.x,
            outer.y + content_height - mode_h,
            content_width,
            mode_h,
        ));

        // GNU ON_RIGHT_DIVIDER excludes the bottom strip; ON_BOTTOM_DIVIDER
        // spans the full width, independently of the visual corner policy.
        let right_divider = optional_rect(Rect::new(
            dividers.right_edge - dividers.right_width,
            outer.y,
            right_divider_w,
            content_height,
        ));
        let bottom_divider = optional_rect(Rect::new(
            outer.x,
            dividers.bottom_edge - bottom_divider_h,
            outer.width.max(0.0),
            bottom_divider_h,
        ));
        let divider_paint = WindowDividerPaint {
            right: optional_rect(Rect::new(
                dividers.right_edge - dividers.right_width,
                outer.y,
                right_divider_w,
                if dividers.corner == DividerCornerPolicy::BottomCovers {
                    content_height
                } else {
                    outer.height.max(0.0)
                },
            )),
            bottom: optional_rect(Rect::new(
                outer.x,
                dividers.bottom_edge - bottom_divider_h,
                if dividers.corner == DividerCornerPolicy::RightCovers {
                    content_width
                } else {
                    outer.width.max(0.0)
                },
                bottom_divider_h,
            )),
            corner: dividers.corner,
        };

        Self {
            chrome,
            divider_paint,
            regions: PresentedWindowRegions {
                outer,
                text_body: body,
                left_margin_columns: params.left_margin_columns,
                right_margin_columns: params.right_margin_columns,
                left_margin,
                right_margin,
                left_fringe,
                right_fringe,
                left_scroll_bar,
                right_scroll_bar,
                horizontal_scroll_bar,
                tab_line,
                header_line,
                mode_line,
                right_divider,
                bottom_divider,
            },
        }
    }

    pub(crate) fn chrome(self) -> WindowChromeMetrics {
        self.chrome
    }

    pub(crate) fn regions(self) -> PresentedWindowRegions {
        self.regions
    }

    pub(crate) fn divider_paint(self) -> WindowDividerPaint {
        self.divider_paint
    }

    pub(crate) fn body(self) -> Rect {
        self.regions.text_body
    }
}

fn retained_or_estimated(estimated: f32, retained: f32) -> f32 {
    if estimated > 0.0 && retained > 0.0 {
        retained
    } else {
        estimated.max(0.0)
    }
}

fn metric_is_stable(assumed: f32, measured: f32) -> bool {
    // Measured display rows cross the layout boundary as integral logical
    // pixels (see `stable_pixel_ceil`).  Keep convergence exact here: treating
    // two distinct allocations as equivalent would let the body and chrome
    // publish rectangles derived from different partitions.
    assumed == measured
}

/// Why a cold image still has no decoded extent after a synchronous wait.
///
/// GNU `lookup_image` (`src/image.c:3568-3583`) always leaves a width and a
/// height before `display_line` keeps the row: a failed load uses `:width`
/// / `:height` or the 30×30 fallback, and `image_error` does not abort
/// redisplay. These receipts are the only way a still-pending load may
/// contribute to a published chrome height.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnsizableImage {
    /// The frame-wide decode deadline expired. A later redisplay shows the
    /// placeholder until the completion waker publishes the real extent.
    TimedOut,
    /// The display host has no synchronous decoder.
    Unsupported,
    /// This owner has no display host.
    Unhosted,
    /// The host hop failed with a non-quit `Flow`. The placeholder is kept.
    HostFault,
}

/// Whether the frame's resolve budget still allows this walk to be discarded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ResolvePass {
    /// A resolve pass remains: an unsettled load must be resolved and the
    /// frame re-walked before any chrome height is kept.
    RetryAllowed,
    /// Pass cap reached (or retries disabled for this walk): publish what
    /// this walk measured.
    #[default]
    Final,
}

impl ResolvePass {
    pub(crate) const fn for_completed_passes(completed_passes: usize, max_passes: usize) -> Self {
        if completed_passes + 1 < max_passes {
            Self::RetryAllowed
        } else {
            Self::Final
        }
    }
}

/// Whether every queued cold image load in the current walk already has a
/// decoded extent or a typed [`UnsizableImage`] receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingImageSettlement {
    /// Every queued load is decoded or carries an [`UnsizableImage`] receipt.
    Settled,
    /// At least one queued load still carries only a placeholder extent.
    Unsettled,
}

mod chrome_seal {
    use super::{PendingImageSettlement, ResolvePass, WindowChromeMetrics};

    /// Chrome metrics that are allowed to seed the next frame.
    ///
    /// Both constructors are module-private to `window_layout.rs`, reachable
    /// only through [`super::WindowLayoutOutcome`]: `publish` refuses a queue
    /// that still holds an unsettled load while another resolve pass is
    /// allowed, so a placeholder header height cannot enter
    /// `AcceptedWindowChromeMetrics`.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub(crate) struct SizedChromeMetrics {
        metrics: WindowChromeMetrics,
    }

    impl SizedChromeMetrics {
        /// The one admission decision for a walk's measured metrics.
        ///
        /// `settlement` is derived from the ledger's single settled-queue
        /// predicate — every queued load decoded or carrying an
        /// [`super::UnsizableImage`] receipt — which is also what the post-walk
        /// gate reads. `None` means this walk still owes a resolve and a
        /// re-walk: its measured height contains a placeholder and must not be
        /// inserted.
        pub(super) fn publish(
            metrics: WindowChromeMetrics,
            pass: ResolvePass,
            settlement: PendingImageSettlement,
        ) -> Option<Self> {
            match (pass, settlement) {
                (_, PendingImageSettlement::Settled) | (ResolvePass::Final, _) => {
                    Some(Self { metrics })
                }
                (ResolvePass::RetryAllowed, PendingImageSettlement::Unsettled) => None,
            }
        }

        /// Give-up snapshot after the frame retry budget is exhausted. The walk
        /// is no longer speculative: publishing the measured chrome is the point.
        pub(super) const fn exhaustion(metrics: WindowChromeMetrics) -> Self {
            Self { metrics }
        }

        /// Test-only helper for seeding retained chrome in unit tests.
        #[cfg(test)]
        pub(crate) const fn for_test(metrics: WindowChromeMetrics) -> Self {
            Self { metrics }
        }

        pub(crate) const fn metrics(self) -> WindowChromeMetrics {
            self.metrics
        }
    }
}

pub(crate) use chrome_seal::SizedChromeMetrics;

/// Publication outcome for one leaf-window attempt.
#[derive(Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum WindowLayoutOutcome {
    /// The window had no materializable body for this attempt.
    Skipped,
    /// Body, chrome, cursor, and spatial geometry use the same metrics.
    /// `chrome` was sealed by `window_layout`'s private `publish` or
    /// `exhaustion` constructor.
    Stable {
        layout_box: WindowLayoutBox,
        effective_default_face: EffectiveWindowDefaultFace,
        chrome: SizedChromeMetrics,
    },
    /// Shaping discovered different intrinsic metrics on a settled walk. The
    /// containing frame must discard the attempt and immediately relayout with
    /// the already-sealed `measured` chrome metrics.
    NeedsRelayout {
        assumed: WindowChromeMetrics,
        measured: SizedChromeMetrics,
    },
    /// The walk recorded a load it could not size and another resolve pass is
    /// still allowed. The measured height is the placeholder extent. Callers
    /// must not insert it; the post-walk gates run on the publication walk.
    ProvisionalImageExtent,
}

impl WindowLayoutOutcome {
    pub(crate) fn exhaustion(
        layout_box: WindowLayoutBox,
        effective_default_face: EffectiveWindowDefaultFace,
    ) -> Self {
        Self::Stable {
            layout_box,
            effective_default_face,
            chrome: SizedChromeMetrics::exhaustion(layout_box.chrome()),
        }
    }

    pub(crate) fn from_walk_measurement(
        layout_box: WindowLayoutBox,
        measured: WindowChromeMetrics,
        effective_default_face: EffectiveWindowDefaultFace,
        pass: ResolvePass,
        settlement: PendingImageSettlement,
    ) -> Self {
        let Some(sized_measured) = SizedChromeMetrics::publish(measured, pass, settlement) else {
            return Self::ProvisionalImageExtent;
        };
        let assumed = layout_box.chrome();
        if assumed.is_stable_with(measured) {
            Self::Stable {
                layout_box,
                effective_default_face,
                chrome: sized_measured,
            }
        } else {
            Self::NeedsRelayout {
                assumed,
                measured: sized_measured,
            }
        }
    }

    pub(crate) fn from_empty_body_measurement(
        assumed: WindowChromeMetrics,
        measured: WindowChromeMetrics,
        pass: ResolvePass,
        settlement: PendingImageSettlement,
    ) -> Self {
        match SizedChromeMetrics::publish(measured, pass, settlement) {
            Some(measured) => Self::NeedsRelayout { assumed, measured },
            None => Self::ProvisionalImageExtent,
        }
    }
}

#[cfg(test)]
#[path = "window_layout/tests/window_layout_test.rs"]
mod tests;
