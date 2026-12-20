//! Which panes moved between two presentations, and where they are mid-motion.
//!
//! Splitting a window, deleting one, or changing a frame's size rearranges
//! every pane at once. Installed as a single presentation, that arrives as a
//! jump: the pane the user was reading is suddenly half as wide, somewhere
//! else. What the compositor can do about it is visible in the two
//! presentations — the same window appears in both with a different rect — so
//! nothing needs to be declared for it to animate.
//!
//! # A morph is a whole-frame fact, not a per-pane one
//!
//! Panes tile: they share edges, and the edges have to stay shared throughout.
//! Animating each pane against its own clock would let two sides of a split
//! disagree about where their boundary is, and a one-pixel gap or overlap on a
//! moving seam is far more visible than the motion itself. So one [`Motion`] is
//! sampled once per frame and every pane is placed from that single sample.
//!
//! # Identity is the live window id
//!
//! Panes are matched by [`LiveDisplayWindowId`], which is the only identity that
//! survives a layout change: rects change by definition, buffers move between
//! windows, and ordering in `window_infos` is a producer detail. A window
//! present in both presentations *persisted* and can be moved; one only in the
//! destination *entered* and has no previous rect to come from; one only in the
//! source *exited* and has nothing left to draw from a retained scene.
//!
//! # What travels, and what does not
//!
//! Panes travel. The frame's overlays — the tool bar, scroll indicators, and
//! any child frame — stay where the destination presentation puts them, and
//! that is deliberate rather than an omission. A child frame's position is
//! computed by the evaluator against the layout it is being shown for, so
//! carrying it along a pane's path would move it away from the coordinates it
//! was placed at; the tool bar belongs to the frame and not to any pane at
//! all. The cursor is the exception that needs no special case: it is drawn as
//! part of a window's content, so it is already inside the picture each pane
//! samples and travels with its own pane for free.

use crate::render_thread::frame_compositor::motion::{Motion, MotionSample};
use crate::render_thread::render_quality::LayoutMotionSpec;
use neomacs_display_protocol::frame_glyphs::WindowInfo;
use neomacs_display_protocol::frame_time::{EventTime, FrameSample};
use neomacs_display_protocol::types::{LiveDisplayWindowId, Rect};

/// What happened to one pane between two presentations.
#[derive(Clone, Copy, Debug, PartialEq, strum::IntoStaticStr)]
#[strum(serialize_all = "snake_case")]
pub(in crate::render_thread) enum PaneChange {
    /// The same window, in a different place. Its content can be moved.
    ///
    /// `from` is where the box is on screen when this motion starts. `source`
    /// is that window's rect in the pinned previous picture, or `None` when
    /// the window is not in that picture. A fresh morph sets `source` to
    /// `from`. A splice moves `from` to the rect the pane occupies now and
    /// keeps `source`, because the picture is not repinned. An opening card
    /// that has filled its slot has `source` `None`: the pinned picture has
    /// no pixels of its own there, and the destination picture is what shows.
    Persisted {
        window: LiveDisplayWindowId,
        from: Rect,
        source: Option<Rect>,
        to: Rect,
        /// How thick this pane's chrome was in the picture being animated
        /// away. Cutting the outgoing blit on these is what lets a mode line
        /// travel to its new edge instead of being clipped away at its old one.
        insets: ChromeInsets,
    },
    /// A window the destination has and the source did not.
    ///
    /// It pops in. The finished picture scales on both axes, from half size
    /// or from the gap when the gap is narrower than that, and fades in on
    /// the same clock as the boxes. The card stays inside the gap the
    /// neighbour is giving up, flush with the moving edge, so the two
    /// windows do not cover each other. With no such gap it is centered on
    /// `to`. `insets` are that window's chrome in the
    /// destination picture.
    ///
    /// `resume` is the fade already shown. A fresh open is 0. A splice of a
    /// card that has not yet filled its slot keeps the mix it had reached,
    /// so the next motion continues that card instead of starting over. A
    /// card that has filled its slot is measured by the gap, which is where
    /// a later move starts.
    Entered {
        window: LiveDisplayWindowId,
        to: Rect,
        insets: ChromeInsets,
        resume: f32,
    },
    /// A window the source had and the destination does not.
    ///
    /// The same pop-in, run backward. It scales down toward half size around
    /// the center of `from` and fades out, sampled from the previous picture.
    ///
    /// `from` is the screen rect the card scales around. `source` is the rect
    /// in the pinned previous picture. A fresh close sets them equal. A pane
    /// deleted while it is resizing keeps `from` at the rect it occupies and
    /// `source` at the picture it is sampling. The card scales the fitted
    /// patches of that picture, the same patches [`push_fitted`] was already
    /// drawing, so the first frame does not squash the whole source into the
    /// smaller box. `insets` are the chrome thicknesses of that picture.
    ///
    /// `resume` is the fade already shown. A fresh close is 0. A splice keeps
    /// both rects and carries the mix, so the card does not jump back to full
    /// size. Replacing `from` with the scaled card would sample the wrong
    /// part of the picture and shrink a card that is already small. A window
    /// that opened during this morph is not closed here: it has no rect in
    /// the pinned picture.
    Exited {
        window: LiveDisplayWindowId,
        from: Rect,
        source: Rect,
        insets: ChromeInsets,
        resume: f32,
    },
}

impl PaneChange {
    pub(in crate::render_thread) const fn window(self) -> LiveDisplayWindowId {
        match self {
            Self::Persisted { window, .. }
            | Self::Entered { window, .. }
            | Self::Exited { window, .. } => window,
        }
    }
}

/// A layout change in progress. Non-empty and actively animating by
/// construction.
///
/// [`Self::try_new`] returns `None` when nothing persists or when the layout
/// spec is instant, so holding a morph means there is a live motion to sample.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::render_thread) struct PaneLayoutMorph {
    /// One shared motion for every pane that travels.
    ///
    /// One, not one per pane, and not one per role: `placed_bounds` reads a
    /// single progress and adjacent panes tile edge to edge. Two panes on two
    /// clocks disagree about where their shared edge is, and a one-pixel gap on
    /// a moving seam is far more visible than the motion itself.
    motion: Motion,
    first: PaneChange,
    additional: Vec<PaneChange>,
    /// Windows whose box did not move.
    ///
    /// They are absent from [`Self::changes`]: the settled frame already
    /// shows them, and a pop-in on a box that stayed put reads as that
    /// window animating when only its neighbours did. The list is what
    /// keeps the next commit from mistaking them for windows that just
    /// appeared.
    still: Vec<StillPane>,
    /// A layout committed while these panes were still travelling.
    ///
    /// Recorded rather than applied, because a splice must start the next
    /// motion from where the panes were last *placed*, and only a frame knows
    /// that instant. An install carries an `EventTime` and no `FrameSample`;
    /// the next sample has one. Holding it here is what lets the splice happen
    /// at the moment it can be done correctly instead of the moment it was
    /// requested.
    pending: Option<PendingRetarget>,
}

/// A window present on both sides of a layout change, sitting on its rect.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StillPane {
    window: LiveDisplayWindowId,
    rect: Rect,
    /// Where this window sits in the pinned previous picture.
    ///
    /// `Some` equal to `rect` when the window has not travelled. `None` when
    /// the window opened during this morph and is not in that picture. A
    /// splice that parks a pane where it currently is keeps this, so a later
    /// close still samples the pinned picture, or skips the close when there
    /// is nothing to sample.
    source: Option<Rect>,
    /// Chrome of the picture this window is still showing.
    insets: ChromeInsets,
}

/// A pane's rect on screen, and the rect it samples in the pinned picture.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CarriedPane {
    bounds: Rect,
    /// `None` when the pane is not in the pinned previous picture.
    source: Option<Rect>,
}

/// Where the panes must go next, once there is a frame to splice at.
#[derive(Clone, Debug, PartialEq)]
struct PendingRetarget {
    /// Destination rects and chrome insets ordered by window id, so a spliced
    /// morph is as reproducible as `try_new`'s sort makes a fresh one and
    /// newly entered panes keep their chrome pinning.
    destination: Vec<(LiveDisplayWindowId, Rect, ChromeInsets)>,
    spec: LayoutMotionSpec,
    requested: EventTime,
}

/// Rects closer than this are the same rect.
///
/// Layout arrives as `f32` from integer cell arithmetic, so exact equality
/// would call a pane "moved" over a rounding difference and animate a frame
/// that is not moving.
const RECT_EPSILON: f32 = 0.5;

/// The physical pixel grid every placement has to land on.
///
/// A morph interpolates rects as floats, so a pane's edge lands mid-texel on
/// almost every frame. The pass draws a 1:1 blit -- no magnification -- but the
/// snapshot is sampled through a `FilterMode::Linear` sampler, so a fractional
/// offset still resamples: already-rasterized, hinted glyphs get bilinearly
/// mixed with their neighbours, at a phase that walks from frame to frame. Text
/// softens for the length of the motion and hinted stems shimmer.
///
/// That is the same principle this module refuses to break when it declines to
/// *scale* a pane's content -- the translation term was simply overlooked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::render_thread) struct PixelGrid {
    scale: f32,
}

impl PixelGrid {
    /// The grid for a surface at `scale_factor` device pixels per logical one.
    pub(in crate::render_thread) fn new(scale_factor: f64) -> Self {
        let scale = scale_factor as f32;
        Self {
            scale: if scale.is_finite() && scale > 0.0 {
                scale
            } else {
                1.0
            },
        }
    }

    /// Snap one edge to a device pixel.
    ///
    /// Device, not logical: on a 2x display a logical `.5` *is* a whole device
    /// pixel, and rounding it away would discard precision the screen can show.
    fn edge(self, logical: f32) -> f32 {
        (logical * self.scale).round() / self.scale
    }

    /// Snap a rect by its **edges**, never by origin and extent separately.
    ///
    /// Rounding `x` and `width` independently is what opens a one-pixel seam
    /// between tiled neighbours -- it is the reported swayfx and Hyprland
    /// symptom. Two adjacent panes share an edge *value*, so rounding edges
    /// makes them round to the same number and the seam stays closed. This is
    /// the one place where fixing the resampling could reintroduce the tearing
    /// we do not have.
    fn rect(self, rect: Rect) -> Rect {
        let x = self.edge(rect.x);
        let y = self.edge(rect.y);
        Rect::new(
            x,
            y,
            self.edge(rect.x + rect.width) - x,
            self.edge(rect.y + rect.height) - y,
        )
    }

    /// Snap a placement whole, so the pixels it draws and the rect the
    /// interaction projection clips to stay the same rectangle.
    fn placement(self, mut placement: PanePlacement) -> PanePlacement {
        placement.bounds = self.rect(placement.bounds);
        placement.painted = self.rect(placement.painted);
        if let Some(mat) = placement.mat {
            placement.mat = Some(self.rect(mat));
        }
        // The source origin too: the offset from destination pixel to source
        // texel is `content_origin - bounds.x`, and only whole-texel offsets
        // sample without filtering. Snapping one end and not the other leaves
        // the phase fractional and fixes nothing.
        placement.content_origin = (
            self.edge(placement.content_origin.0),
            self.edge(placement.content_origin.1),
        );
        placement
    }
}

fn has_persisted_change(changes: &[PaneChange]) -> bool {
    changes
        .iter()
        .any(|change| matches!(change, PaneChange::Persisted { .. }))
}

fn rect_changed(from: Rect, to: Rect) -> bool {
    (from.x - to.x).abs() > RECT_EPSILON
        || (from.y - to.y).abs() > RECT_EPSILON
        || (from.width - to.width).abs() > RECT_EPSILON
        || (from.height - to.height).abs() > RECT_EPSILON
}

/// The panes a presentation offers, keyed by live window id.
///
/// A window whose id is a placeholder is skipped rather than matched: it has no
/// identity to match *by*, so pairing two of them would be pairing whatever
/// happened to be published in the same slot.
fn panes_by_window(
    windows: &[WindowInfo],
) -> std::collections::HashMap<LiveDisplayWindowId, (Rect, ChromeInsets)> {
    windows
        .iter()
        .filter(|info| !info.is_minibuffer)
        .filter_map(|info| {
            LiveDisplayWindowId::try_from(info.window_id)
                .ok()
                .map(|window| (window, (info.bounds, ChromeInsets::of(info.geometry))))
        })
        .collect()
}

/// Just the rects, for the callers that only compare destinations.
fn rects_by_window(windows: &[WindowInfo]) -> std::collections::HashMap<LiveDisplayWindowId, Rect> {
    panes_by_window(windows)
        .into_iter()
        .map(|(window, (rect, _))| (window, rect))
        .collect()
}

impl PaneLayoutMorph {
    /// The morph from `previous` to `next`, if there is one to animate.
    ///
    /// Returns `None` when no pane moved, entered or left, and when `spec` is
    /// [`MotionSpec::Instant`] — a policy that asks for no motion must not
    /// allocate one, which is what keeps a reduced-motion setting free rather
    /// than merely fast.
    ///
    /// The minibuffer is excluded throughout. It resizes on nearly every
    /// command as the echo area grows and shrinks, and sliding it would put a
    /// moving pane under the user's cursor while they type.
    pub(in crate::render_thread) fn try_new(
        previous: &[WindowInfo],
        next: &[WindowInfo],
        spec: LayoutMotionSpec,
        origin: EventTime,
    ) -> Option<Self> {
        let before = panes_by_window(previous);
        let after = panes_by_window(next);

        let mut changes = Vec::new();
        let mut still = Vec::new();
        for (window, (to, insets)) in &after {
            match before.get(window) {
                // The insets come from the *previous* presentation: they
                // describe the picture being animated away, which is the only
                // one this pane's outgoing patches sample.
                Some(&(from, previous_insets)) if rect_changed(from, *to) => {
                    changes.push(PaneChange::Persisted {
                        window: *window,
                        from,
                        source: Some(from),
                        to: *to,
                        insets: previous_insets,
                    });
                }
                // Same box. Leave it out of the morph so it keeps the settled
                // picture, with no fade, scale, border, or shadow.
                Some(&(_, previous_insets)) => still.push(StillPane {
                    window: *window,
                    rect: *to,
                    source: Some(*to),
                    insets: previous_insets,
                }),
                None => changes.push(PaneChange::Entered {
                    window: *window,
                    to: *to,
                    insets: *insets,
                    resume: 0.0,
                }),
            }
        }
        for (window, (from, _)) in &before {
            if !after.contains_key(window) {
                changes.push(PaneChange::Exited {
                    window: *window,
                    from: *from,
                    source: *from,
                    insets: ChromeInsets::ZERO,
                    resume: 0.0,
                });
            }
        }

        // Ordered by window id so a morph is reproducible: the maps above
        // iterate in hash order, and a projection whose pane order varied
        // between two runs of the same layout change would resolve overlapping
        // hits differently each time.
        changes.sort_by_key(|change| change.window().get());
        still.sort_by_key(|pane| pane.window.get());

        // Only animate when at least one surviving pane travels; a policy that
        // wants instant layout changes allocates nothing.
        if !has_persisted_change(&changes) {
            return None;
        }
        let motion = Motion::start(spec.spec(), origin)?;

        let mut changes = changes.into_iter();
        let first = changes.next()?;
        Some(Self {
            motion,
            first,
            additional: changes.collect(),
            still,
            pending: None,
        })
    }

    /// Where these panes are currently heading, ordered by window id.
    ///
    /// The pending retarget's destination when one is queued, because that is
    /// what the next sample will splice to; otherwise the destination of the
    /// changes in flight together with the windows that are sitting still.
    /// Leaving the still windows out makes every later commit look like a new
    /// layout, and the splice then pops them in.
    fn destination(&self) -> Vec<(LiveDisplayWindowId, Rect)> {
        if let Some(pending) = self.pending.as_ref() {
            return pending
                .destination
                .iter()
                .map(|&(window, rect, _)| (window, rect))
                .collect();
        }
        let mut destination: Vec<(LiveDisplayWindowId, Rect)> = self
            .changes()
            .filter_map(|change| match change {
                PaneChange::Persisted { window, to, .. }
                | PaneChange::Entered { window, to, .. } => Some((window, to)),
                // A pane that is leaving has no destination to head for.
                PaneChange::Exited { .. } => None,
            })
            .chain(self.still.iter().map(|pane| (pane.window, pane.rect)))
            .collect();
        destination.sort_by_key(|(window, _)| window.get());
        destination
    }

    /// Whether `next` wants the panes somewhere other than where they are
    /// already heading.
    ///
    /// The guard on retargeting at all. Commits arrive continuously while a
    /// morph runs — a keystroke, a blink, a mode-line clock tick — and almost
    /// none of them move a pane. Retargeting on one restarts the motion from
    /// the current instant, so retargeting on *every* commit pins progress near
    /// zero and the panes crawl instead of travelling: the animation appears
    /// not to happen, and then the layout arrives.
    pub(in crate::render_thread) fn destination_differs_from(&self, next: &[WindowInfo]) -> bool {
        let mut wanted: Vec<(LiveDisplayWindowId, Rect)> =
            rects_by_window(next).into_iter().collect();
        wanted.sort_by_key(|(window, _)| window.get());
        let heading = self.destination();
        if wanted.len() != heading.len() {
            return true;
        }
        wanted
            .iter()
            .zip(heading.iter())
            .any(|((a_id, a), (b_id, b))| a_id != b_id || rect_changed(*a, *b))
    }

    /// Record that `next` arrived while these panes were still moving.
    ///
    /// Replacing the morph outright is what the code did before, and it made
    /// the panes jump: the replacement's `from` rects came from the committed
    /// presentation, which is the *destination* the old motion was still
    /// travelling toward, so every pane snapped forward to a place it had not
    /// reached and then animated away from it.
    pub(in crate::render_thread) fn retarget(
        &mut self,
        next: &[WindowInfo],
        spec: LayoutMotionSpec,
        requested: EventTime,
    ) {
        let mut destination: Vec<(LiveDisplayWindowId, Rect, ChromeInsets)> = panes_by_window(next)
            .into_iter()
            .map(|(window, (rect, insets))| (window, rect, insets))
            .collect();
        destination.sort_by_key(|(window, _, _)| window.get());
        self.pending = Some(PendingRetarget {
            destination,
            spec,
            requested,
        });
    }

    /// The morph to carry on with at `frame`, applying any pending retarget.
    ///
    /// Returns `None` when the retarget leaves nothing travelling, entering,
    /// or leaving. A card that is still scaling is one of those, even when
    /// every surviving box is already where the new layout puts it. Settling
    /// in that case drops the card: a close vanishes, and an open jumps to
    /// full size.
    pub(in crate::render_thread) fn spliced(&self, frame: FrameSample) -> Option<Self> {
        let pending = self.pending.as_ref()?;
        let sample = self.motion.sample(frame);
        let vacated = self.vacated_at(sample);
        let mix = sample.content_mix.get();
        // Where the panes actually are on screen right now, and which rect
        // of the pinned picture they sample. The screen rect is what the
        // next motion starts from. The picture rect stays, because a
        // retarget does not repin that picture. An opening or closing card
        // is not this screen rect: `at` reports the gap or the home, and
        // the scale lives in the mix.
        let placed: std::collections::HashMap<LiveDisplayWindowId, CarriedPane> = self
            .changes()
            .filter_map(|change| {
                let carried = |bounds: Rect| CarriedPane {
                    bounds,
                    source: match change {
                        PaneChange::Persisted { source, .. } => source,
                        PaneChange::Exited { source, .. } => Some(source),
                        // An opening window is not in the pinned picture.
                        // The gap is the neighbour's old pixels. Carrying
                        // it as a source would sample those.
                        PaneChange::Entered { .. } => None,
                    },
                };
                match PanePlacement::at(change, sample, &vacated) {
                    Some(placement) => Some((placement.window, carried(placement.bounds))),
                    // A growing pane whose rect has not yet met its slot has
                    // no placement: the reveal is a clip of the destination,
                    // and there is nothing to clip. The pane is still on
                    // screen, at `placed_bounds`. Dropping it here restarts
                    // it as a pop-in at mix 0, which draws nothing, and a
                    // morph of only that pop-in is not a morph at all, so
                    // the pane snaps to its slot.
                    None => match change {
                        PaneChange::Persisted { window, .. } => {
                            Some((window, carried(placed_bounds(change, sample))))
                        }
                        PaneChange::Entered { .. } | PaneChange::Exited { .. } => None,
                    },
                }
            })
            .collect();

        // The insets travel with the window across a splice. A retarget does
        // not repin the outgoing picture -- it is still the one this morph
        // started from -- so the chrome thickness inside it is unchanged, and
        // re-deriving it from the new presentation would describe a picture
        // nothing is sampling.
        let insets_before: std::collections::HashMap<LiveDisplayWindowId, ChromeInsets> = self
            .changes()
            .filter_map(|change| match change {
                PaneChange::Persisted { window, insets, .. }
                | PaneChange::Entered { window, insets, .. } => Some((window, insets)),
                PaneChange::Exited { .. } => None,
            })
            .collect();

        // A card that is still scaling keeps that mix. Converting it to a
        // box, or restarting the mix at 0, snaps it to the gap or back to
        // full size for one frame. A card that has arrived falls through to
        // the box resume below. A window that was sitting still stays out
        // of the morph unless this layout actually moves its box.
        let held: std::collections::HashMap<LiveDisplayWindowId, StillPane> = self
            .still
            .iter()
            .copied()
            .map(|pane| (pane.window, pane))
            .collect();
        let mut opening: std::collections::HashMap<LiveDisplayWindowId, (ChromeInsets, f32)> =
            std::collections::HashMap::new();
        let mut closing: std::collections::HashMap<
            LiveDisplayWindowId,
            (Rect, Rect, ChromeInsets, f32),
        > = std::collections::HashMap::new();
        for change in self.changes() {
            match change {
                PaneChange::Entered {
                    window,
                    insets,
                    resume,
                    ..
                } => {
                    let reached = shown_mix(resume, mix);
                    if reached < POPIN_ARRIVED {
                        opening.insert(window, (insets, reached));
                    }
                }
                PaneChange::Exited {
                    window,
                    from,
                    source,
                    insets,
                    resume,
                } => {
                    closing.insert(window, (from, source, insets, shown_mix(resume, mix)));
                }
                PaneChange::Persisted { .. } => {}
            }
        }

        let mut changes = Vec::new();
        let mut still = Vec::new();
        for &(window, to, insets) in &pending.destination {
            if let Some(&(old_insets, reached)) = opening.get(&window) {
                changes.push(PaneChange::Entered {
                    window,
                    to,
                    insets: old_insets,
                    resume: reached,
                });
                continue;
            }
            if let Some(&(from, source, close_insets, _)) = closing.get(&window) {
                if rect_changed(from, to) {
                    changes.push(PaneChange::Persisted {
                        window,
                        from,
                        source: Some(source),
                        to,
                        insets: insets_before.get(&window).copied().unwrap_or(close_insets),
                    });
                } else {
                    still.push(StillPane {
                        window,
                        rect: to,
                        source: Some(source),
                        insets,
                    });
                }
                continue;
            }
            match placed.get(&window) {
                Some(&carried) if rect_changed(carried.bounds, to) => {
                    changes.push(PaneChange::Persisted {
                        window,
                        from: carried.bounds,
                        source: carried.source,
                        to,
                        insets: insets_before
                            .get(&window)
                            .copied()
                            .unwrap_or(ChromeInsets::ZERO),
                    })
                }
                Some(&carried) => still.push(StillPane {
                    window,
                    rect: to,
                    source: carried.source,
                    insets: insets_before.get(&window).copied().unwrap_or(insets),
                }),
                None => match held.get(&window) {
                    Some(pane) if rect_changed(pane.rect, to) => {
                        changes.push(PaneChange::Persisted {
                            window,
                            from: pane.rect,
                            source: pane.source,
                            to,
                            insets: pane.insets,
                        });
                    }
                    Some(pane) => still.push(StillPane {
                        window,
                        rect: to,
                        source: pane.source,
                        insets: pane.insets,
                    }),
                    None => changes.push(PaneChange::Entered {
                        window,
                        to,
                        insets,
                        resume: 0.0,
                    }),
                },
            }
        }
        // A window the new layout drops keeps its record at the position it had
        // reached, so it stays uncovered from where it was rather than from a
        // presentation two commits old. A close that was already running keeps
        // the source rect and the mix it had reached. A close that has finished
        // is left out. A window that opened during this morph is left out too:
        // the pinned picture has none of its pixels, and a close would sample
        // the neighbour.
        for (window, carried) in &placed {
            if pending.destination.iter().any(|(id, _, _)| id == window) {
                continue;
            }
            if let Some(&(from, source, insets, reached)) = closing.get(window) {
                if reached < POPIN_ARRIVED {
                    changes.push(PaneChange::Exited {
                        window: *window,
                        from,
                        source,
                        insets,
                        resume: reached,
                    });
                }
                continue;
            }
            let Some(source) = carried.source else {
                continue;
            };
            changes.push(PaneChange::Exited {
                window: *window,
                from: carried.bounds,
                source,
                insets: insets_before
                    .get(window)
                    .copied()
                    .unwrap_or(ChromeInsets::ZERO),
                resume: 0.0,
            });
        }
        // A window that was sitting still and is now gone starts its close
        // from that rect. It was never in `placed`. One that opened during
        // this morph has no picture to fade.
        for pane in &self.still {
            if pending
                .destination
                .iter()
                .any(|(id, _, _)| *id == pane.window)
            {
                continue;
            }
            let Some(source) = pane.source else {
                continue;
            };
            changes.push(PaneChange::Exited {
                window: pane.window,
                from: pane.rect,
                source,
                insets: pane.insets,
                resume: 0.0,
            });
        }
        changes.sort_by_key(|change| change.window().get());
        still.sort_by_key(|pane| pane.window.get());

        // A fresh layout with only an enter or an exit still snaps: that
        // gate is `try_new`. Here the card is already on screen. Dropping
        // the morph because no surviving box moved ends it on this frame.
        if changes.is_empty() {
            return None;
        }
        // Hand the shared layout motion's speed across so the panes do not
        // visibly stall at the splice.
        let motion = Motion::resume(
            pending.spec.spec(),
            pending.requested,
            super::super::motion::ProgressRate::new(sample.rate),
        )?;
        let mut changes = changes.into_iter();
        let first = changes.next()?;
        Some(Self {
            motion,
            first,
            additional: changes.collect(),
            still,
            pending: None,
        })
    }

    /// Whether a layout arrived while these panes were still travelling.
    pub(in crate::render_thread) const fn has_pending_retarget(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::render_thread) fn changes(&self) -> impl Iterator<Item = PaneChange> + '_ {
        std::iter::once(self.first).chain(self.additional.iter().copied())
    }

    /// Where every retreating pane is currently giving ground up.
    ///
    /// Needed wherever an entering pane is placed, because it arrives through
    /// that gap: `spliced` reads it for the same reason `sample` does, so a
    /// layout arriving mid-slide carries the pane on from where it actually is
    /// rather than snapping it to its destination.
    fn vacated_at(&self, motion: MotionSample) -> Vec<VacatedStrip> {
        self.changes()
            .filter_map(|change| match change {
                PaneChange::Persisted { from, to, .. } => {
                    Some(vacated_strips(from, to, placed_bounds(change, motion)))
                }
                PaneChange::Entered { .. } | PaneChange::Exited { .. } => None,
            })
            .flatten()
            .collect()
    }

    pub(in crate::render_thread) fn sample(
        &self,
        frame: FrameSample,
        grid: PixelGrid,
    ) -> LayoutSample {
        let motion = self.motion.sample(frame);
        let vacated = self.vacated_at(motion);
        let mut panes = Vec::new();
        // The backdrop is the finished frame. While a neighbour is still
        // moving, its picture covers the opening slot. Once every surviving
        // box is already in place, nothing does, and the settled window
        // shows around the card. Cover that slot with paper. A window that
        // did not move, and the frame chrome outside every window, stay in
        // the backdrop.
        let cover_opening_slots = !self
            .changes()
            .any(|change| matches!(change, PaneChange::Persisted { .. }));
        for change in self.changes() {
            let before = panes.len();
            place(change, motion, &vacated, &mut panes);
            if cover_opening_slots
                && let PaneChange::Entered { window, to, .. } = change
                && panes[before..].iter().any(|pane| {
                    pane.window == window
                        && pane.source == neomacs_renderer_wgpu::PaneSource::Destination
                        && pane.mat.is_some()
                })
            {
                push_slot_covers(&mut panes, window, to, &self.still);
            }
        }
        // Snapped once, here, after every placement exists: one rect for what
        // is drawn and what is hit-tested, landing on the device grid.
        for placement in &mut panes {
            *placement = grid.placement(*placement);
        }
        LayoutSample { panes, motion }
    }
}

/// Where one pane is drawn, and which of its content that shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::render_thread) struct PanePlacement {
    pub(in crate::render_thread) window: LiveDisplayWindowId,
    /// The pane's rect on the surface right now.
    ///
    /// On a moving seam this edge is the same value as the neighbour's, which
    /// is what keeps the seam from tearing. A window that is opening is a
    /// pop-in fitted inside the gap its neighbour has given up: the tight
    /// axis uses that gap's edges, and [`Self::mat`] is the gap while the
    /// card has not filled `to`. A window that is closing is the same scale
    /// around the center of the rect it occupied, and `mat` is that rect.
    pub(in crate::render_thread) bounds: Rect,
    /// The part of `bounds` that actually shows this pane's content.
    ///
    /// Smaller than `bounds` for a shrinking pane: it is larger than the
    /// content it owns, and the rest of it is the vacated strip showing the old
    /// picture. This is the rect the pass paints *and* the rect the interaction
    /// projection clips to, and it is one field because they were once two
    /// computations -- the renderer clamped, the projection did not, so the
    /// projection claimed the strip and translated a click there by the pane's
    /// whole travel. On an 800px frame a click at 700 resolved to 900.
    pub(in crate::render_thread) painted: Rect,
    /// Where the pane's top-left sits in the picture it samples.
    ///
    /// While a pane is still travelling, the pixels under it belong to a
    /// different place in that picture than its surface position says. This is
    /// that place, and it is what makes the interaction projection exact.
    pub(in crate::render_thread) content_origin: (f32, f32),
    /// Source region fitted into `painted`, when it is not the painted rect.
    ///
    /// `None` samples `painted` at natural scale. `Some` is the finished
    /// window a pop-in scales into `bounds` on both axes, so the whole
    /// picture — text and mode line together — grows or shrinks as one.
    /// `Some((0.0, 0.0))` with [`Self::mat`] set samples nothing. On the
    /// previous picture it is the card's border and shadow, and the fitted
    /// patches are the picture. On the destination picture it is paper
    /// covering the opening slot, so the settled window does not show
    /// around a card that is still scaling. Neither is a hit target.
    pub(in crate::render_thread) sample_size: Option<(f32, f32)>,
    /// The slot a pop-in has not yet filled, or has not yet left.
    ///
    /// `None` once the window is at full size, and for every pane whose box
    /// is only moving. While it is set, the pass draws a border and a shadow
    /// around `bounds`, clipped to this rect. For a window that is opening
    /// this is the gap, so the shadow stops at the seam.
    pub(in crate::render_thread) mat: Option<Rect>,
    /// How solid this picture is. A window that stays is 1. A window that is
    /// opening fades in with the motion, and a window that is closing fades out.
    pub(in crate::render_thread) opacity: f32,
    /// Which picture holds this pane's pixels.
    pub(in crate::render_thread) source: neomacs_renderer_wgpu::PaneSource,
    /// This textured picture is a window that is closing.
    ///
    /// The border envelope is not: it carries the slot, and it samples
    /// nothing. The patches are, including the first frame, when the scale
    /// is still 1 and the sample matches the rect they draw.
    pub(in crate::render_thread) closing: bool,
}

/// Linear interpolation at `t`, which may exceed `[0, 1]` for a spring.
fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

impl PanePlacement {
    /// Where `change` puts its pane at `motion`.
    ///
    /// One placement each. A shrinking or growing pane contributes more, and
    /// [`place`] is what adds them.
    fn at(change: PaneChange, motion: MotionSample, vacated: &[VacatedStrip]) -> Option<Self> {
        Some(match change {
            PaneChange::Persisted {
                window, from, to, ..
            } => {
                let bounds = placed_bounds(change, motion);
                if !grows(from, to) {
                    return Some(Self {
                        window,
                        bounds,
                        painted: Rect {
                            width: bounds.width.min(to.width),
                            height: bounds.height.min(to.height),
                            ..bounds
                        },
                        // The pane shows its destination content throughout, so
                        // the content under its moving top-left is the
                        // destination's top-left. Interpolating the content
                        // origin instead would scroll the text inside the pane
                        // as it travelled.
                        content_origin: (to.x, to.y),
                        sample_size: None,
                        mat: None,
                        opacity: 1.0,
                        source: neomacs_renderer_wgpu::PaneSource::Destination,
                        closing: false,
                    });
                }
                // A *growing* pane cannot carry its content. Carrying means
                // "the pane's top-left shows the destination's top-left", and
                // that only works while the pane is at least as large as the
                // content it is showing. A pane smaller than its destination
                // shows the destination's leading corner at its own leading
                // corner -- the correct pixels in the wrong place, sliding into
                // position over the length of the motion.
                //
                // That is what `delete-window` looked like: the survivor grows
                // into the space the deleted window gave up, so the whole new
                // layout slid in from the side while the remnant of the deleted
                // window sat beside it. With both windows on one buffer it read
                // as the text having been duplicated.
                //
                // So a growing pane is anchored where it belongs and revealed
                // where it has reached. Destination coordinates are screen
                // coordinates -- the destination picture *is* the settled frame
                // -- which makes the reveal a plain clip.
                let visible = intersection(bounds, to)?;
                Self {
                    window,
                    bounds,
                    painted: visible,
                    content_origin: (visible.x, visible.y),
                    sample_size: None,
                    mat: None,
                    opacity: 1.0,
                    source: neomacs_renderer_wgpu::PaneSource::Destination,
                    closing: false,
                }
            }
            // The gap, not the scaled card. `place` draws the opening window.
            // A splice of a card that has filled its slot starts the next
            // move from this rect. A card that is still opening keeps its
            // mix instead; see [`PaneLayoutMorph::spliced`].
            PaneChange::Entered { window, to, .. } => {
                let bounds = entered_bounds(to, vacated);
                Self {
                    window,
                    bounds,
                    painted: bounds,
                    content_origin: (to.x, to.y),
                    sample_size: Some((to.width, to.height)),
                    mat: None,
                    opacity: 1.0,
                    source: neomacs_renderer_wgpu::PaneSource::Destination,
                    closing: false,
                }
            }
            // The source rect a close scales around. [`place`] draws the
            // card; this rect stays the whole picture so a splice can keep
            // sampling it. The fade lives on `resume`, not here.
            PaneChange::Exited {
                window,
                from,
                source,
                ..
            } => Self {
                window,
                bounds: from,
                painted: from,
                content_origin: (source.x, source.y),
                sample_size: None,
                mat: None,
                opacity: 1.0,
                source: neomacs_renderer_wgpu::PaneSource::Previous,
                closing: false,
            },
        })
    }
}

/// Whether a pane ends up larger than it started, on either axis.
///
/// The one thing that decides whether a pane can carry its content: see
/// [`PanePlacement::at`].
fn grows(from: Rect, to: Rect) -> bool {
    to.width - from.width > REFLOW_WIDTH_EPSILON || to.height - from.height > REFLOW_WIDTH_EPSILON
}

/// The whole rect a pane covers at `motion`, before any clipping.
fn placed_bounds(change: PaneChange, motion: MotionSample) -> Rect {
    match change {
        PaneChange::Persisted { from, to, .. } => {
            let t = motion.progress;
            Rect {
                x: lerp(from.x, to.x, t),
                y: lerp(from.y, to.y, t),
                // Clamped because `t` is deliberately not. A spring overshoots
                // past 1.0 and that is the point -- it is what makes the motion
                // read as physical, and `MotionSample::progress` documents that
                // clamping it would delete exactly that. But an extent is not a
                // position: `x` extrapolating past its destination is a picture
                // of something, a negative width is not. A pane collapsing to
                // near nothing (an echo area, say) inverts within a few percent
                // of overshoot, and `GeometryRect::new` then rejects it -- which
                // drops the pane from the interaction projection and falls the
                // hit test silently back to identity.
                width: lerp(from.width, to.width, t).max(0.0),
                height: lerp(from.height, to.height, t).max(0.0),
            }
        }
        PaneChange::Entered { to, .. } => to,
        PaneChange::Exited { from, .. } => from,
    }
}

/// The overlap of two rects, or `None` when they are disjoint.
///
/// Touching rects overlap in a zero-extent rect rather than in nothing, and
/// that degenerate answer is load-bearing: a pane growing from zero width
/// starts exactly on the edge it will grow away from, and a `None` there would
/// leave it unplaced on the first frame. Its neighbour is placed, so the two
/// would disagree about where their shared edge is at the one instant the edge
/// is easiest to see. The zero-extent quad draws nothing.
fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = (a.x + a.width).min(b.x + b.width);
    let bottom = (a.y + a.height).min(b.y + b.height);
    (right >= x && bottom >= y).then(|| Rect::new(x, y, right - x, bottom - y))
}

/// How much a width must change for the text inside to be worth crossfading.
///
/// Below this a reflow either did not happen or moved nothing a reader would
/// notice, and crossfading two nearly identical pictures only costs a texture
/// and softens the glyphs for the duration.
const REFLOW_WIDTH_EPSILON: f32 = 1.0;

/// Paper over `slot`, except where a window that did not move already sits.
///
/// The pieces are drawn before the opening card. A touch along a shared edge
/// is not an overlap: tiled neighbours meet at a value, and shaving that
/// edge would open a seam.
fn push_slot_covers(
    out: &mut Vec<PanePlacement>,
    window: LiveDisplayWindowId,
    slot: Rect,
    still: &[StillPane],
) {
    if slot.width <= 0.0 || slot.height <= 0.0 {
        return;
    }
    let mut regions = vec![slot];
    for pane in still {
        let mut next = Vec::new();
        for region in regions {
            next.extend(subtract_rect(region, pane.rect));
        }
        regions = next;
    }
    for region in regions {
        if region.width <= 0.0 || region.height <= 0.0 {
            continue;
        }
        out.push(PanePlacement {
            window,
            bounds: region,
            painted: region,
            content_origin: (0.0, 0.0),
            sample_size: Some((0.0, 0.0)),
            mat: Some(slot),
            opacity: 1.0,
            source: neomacs_renderer_wgpu::PaneSource::Destination,
            closing: false,
        });
    }
}

/// `region` with `cut` removed, when `cut` actually covers area.
fn subtract_rect(region: Rect, cut: Rect) -> Vec<Rect> {
    let Some(overlap) = intersection(region, cut) else {
        return vec![region];
    };
    if overlap.width <= RECT_EPSILON || overlap.height <= RECT_EPSILON {
        return vec![region];
    }
    let mut out = Vec::new();
    let region_right = region.x + region.width;
    let region_bottom = region.y + region.height;
    let overlap_right = overlap.x + overlap.width;
    let overlap_bottom = overlap.y + overlap.height;
    if overlap.y - region.y > RECT_EPSILON {
        out.push(Rect::new(
            region.x,
            region.y,
            region.width,
            overlap.y - region.y,
        ));
    }
    if region_bottom - overlap_bottom > RECT_EPSILON {
        out.push(Rect::new(
            region.x,
            overlap_bottom,
            region.width,
            region_bottom - overlap_bottom,
        ));
    }
    if overlap.x - region.x > RECT_EPSILON {
        out.push(Rect::new(
            region.x,
            overlap.y,
            overlap.x - region.x,
            overlap.height,
        ));
    }
    if region_right - overlap_right > RECT_EPSILON {
        out.push(Rect::new(
            overlap_right,
            overlap.y,
            region_right - overlap_right,
            overlap.height,
        ));
    }
    out
}

/// Every placement `change` contributes at `motion`.
///
/// A pane that only *moved* contributes one: its text did not rewrap, so the
/// destination picture is correct for it at every instant.
///
/// A pane whose size changed contributes the old picture, fitted onto the
/// rect it occupies right now, and a destination underlayer. The old picture
/// is opaque and drawn last, so the settled mode line stays covered until the
/// edge that carries the old one arrives. Glyphs are clipped, not scaled and
/// not crossfaded. A growing axis leaves a gap the destination shows through.
///
/// An entering pane is a pop-in. Its finished picture scales on both axes
/// and fades in on the same clock. The card is fitted inside the gap the
/// neighbour has given up, so it meets the moving edge and does not cover
/// the window that is still there. A border and shadow belong to that
/// picture only while it is still smaller than its slot, and they are
/// clipped to the gap. At the first instant the fade is zero, so nothing
/// is drawn for it.
///
/// An exiting pane is the same pop-in run backward: it scales down toward
/// half size around the center of the rect it occupied, and fades out.
/// The pass paints it before the windows that are resizing, so their boxes
/// cover it. What remains is the part of the card they have not reached.
/// The window that stays keeps its glyphs unscaled.
fn place(
    change: PaneChange,
    motion: MotionSample,
    vacated: &[VacatedStrip],
    out: &mut Vec<PanePlacement>,
) {
    let bounds = placed_bounds(change, motion);
    if let PaneChange::Entered {
        window, to, resume, ..
    } = change
    {
        // `content_mix` stays in range when a spring overshoots, so the
        // fade does too. `resume` is the mix a splice already showed, and
        // it is 0 for a fresh open. The neighbour's box uses `progress`.
        // The card follows the gap that box has opened. Centering it on
        // `to` covers the window that is still shrinking. Painting it under
        // that window would hide it for the whole of a vertical split: a
        // card centered on the finished slot stays across the seam until
        // the last frame.
        let t = shown_mix(resume, motion.content_mix.get());
        if t <= 0.0 || to.width <= 0.0 || to.height <= 0.0 {
            return;
        }
        let gap = entered_bounds(to, vacated);
        if gap.width <= 0.0 || gap.height <= 0.0 {
            return;
        }
        let (drawn, scale) = popin_in_gap(to, gap, t);
        if drawn.width <= 0.0 || drawn.height <= 0.0 {
            return;
        }
        out.push(PanePlacement {
            window,
            bounds: drawn,
            painted: drawn,
            content_origin: (to.x, to.y),
            sample_size: Some((to.width, to.height)),
            // The shadow reaches past the card. The gap is the only ground
            // that is not still the neighbour's.
            mat: (scale < 1.0).then_some(gap),
            opacity: t,
            source: neomacs_renderer_wgpu::PaneSource::Destination,
            closing: false,
        });
        return;
    }
    if let PaneChange::Exited {
        window,
        from,
        source,
        insets,
        resume,
    } = change
    {
        let t = shown_mix(resume, motion.content_mix.get());
        if t >= 1.0 || from.width <= 0.0 || from.height <= 0.0 {
            return;
        }
        let scale = popin_scale(t, false);
        // The picture already on screen is the fitted patches, not the whole
        // source squeezed into `from`. Scale those patches around the home.
        // The border and shadow belong to the whole card. Putting `mat` on
        // every patch draws that border along the seam between the body and
        // the mode line.
        let mut fitted = Vec::new();
        push_fitted(
            &mut fitted,
            window,
            source,
            from,
            insets,
            neomacs_renderer_wgpu::PaneSource::Previous,
        );
        let center_x = from.x + from.width * 0.5;
        let center_y = from.y + from.height * 0.5;
        let mut drew_picture = false;
        for patch in fitted {
            let sample = (patch.bounds.width, patch.bounds.height);
            let drawn = scale_about(patch.bounds, center_x, center_y, scale);
            if drawn.width <= 0.0 || drawn.height <= 0.0 {
                continue;
            }
            drew_picture = true;
            out.push(PanePlacement {
                window,
                bounds: drawn,
                painted: drawn,
                content_origin: patch.content_origin,
                sample_size: Some(sample),
                mat: None,
                opacity: 1.0 - t,
                source: neomacs_renderer_wgpu::PaneSource::Previous,
                closing: true,
            });
        }
        if drew_picture && scale < 1.0 {
            let card = scale_about(from, center_x, center_y, scale);
            if card.width > 0.0 && card.height > 0.0 {
                // No texels. The pass draws the border and shadow from
                // `mat` and skips a sample of this size.
                out.push(PanePlacement {
                    window,
                    bounds: card,
                    painted: card,
                    content_origin: (0.0, 0.0),
                    sample_size: Some((0.0, 0.0)),
                    mat: Some(from),
                    opacity: 1.0 - t,
                    source: neomacs_renderer_wgpu::PaneSource::Previous,
                    closing: false,
                });
            }
        }
        return;
    }
    if let PaneChange::Persisted {
        window,
        from,
        source: Some(source),
        to,
        ..
    } = change
        && ((from.width - to.width).abs() > REFLOW_WIDTH_EPSILON
            || (from.height - to.height).abs() > REFLOW_WIDTH_EPSILON)
    {
        // The old picture, opaque, chrome pinned to the current edges. It is
        // drawn after the destination, so the settled mode line stays covered
        // until the edge that carries the old one arrives. `source` is the
        // rect in the pinned picture; `bounds` is where the pane is now.
        // An opening card has no `source`: the destination picture is all it
        // has.
        push_fitted(
            out,
            window,
            source,
            bounds,
            insets_of(change),
            neomacs_renderer_wgpu::PaneSource::Previous,
        );
    }
    let Some(placement) = PanePlacement::at(change, motion, vacated) else {
        return;
    };
    out.push(placement);
}

/// The rect an entering window occupies right now.
///
/// Its stable edges are the edges of `to` that no retreating neighbour is
/// sweeping. Each moving edge is the seam on the retreating neighbour's
/// [`VacatedStrip`]: a trailing strip clamps the entering window's leading
/// edge, and a leading strip clamps its trailing edge. At the first instant
/// the strip reaches the stable edge and this rect has no area, so the frame
/// is still the previous layout.
///
/// With no strip touching `to`, the window has nowhere to grow from and is
/// already at its destination.
///
/// A strip only moves an edge of a slot that grows out of that strip. A
/// bottom strip from a window on the left overlaps the lower-left corner of
/// a window opening on the right, and treating that corner as a vertical
/// seam raises the opening window's top to the frame bottom. The gap then
/// has no height and the card disappears for a frame.
fn entered_bounds(to: Rect, vacated: &[VacatedStrip]) -> Rect {
    let mut left = to.x;
    let mut top = to.y;
    let mut right = to.x + to.width;
    let mut bottom = to.y + to.height;

    for strip in vacated {
        let overlaps = intersection(strip.bounds, to).is_some_and(|shared| {
            shared.width > REFLOW_WIDTH_EPSILON && shared.height > REFLOW_WIDTH_EPSILON
        });
        if !overlaps || !strip_opens_into(strip, to) {
            continue;
        }
        match (strip.axis, strip.edge) {
            (StripAxis::Horizontal, VacatedEdge::Trailing) => {
                let seam = strip.bounds.x + strip.bounds.width;
                left = left.max(seam).min(right);
            }
            (StripAxis::Horizontal, VacatedEdge::Leading) => {
                let seam = strip.bounds.x;
                right = right.min(seam).max(left);
            }
            (StripAxis::Vertical, VacatedEdge::Trailing) => {
                let seam = strip.bounds.y + strip.bounds.height;
                top = top.max(seam).min(bottom);
            }
            (StripAxis::Vertical, VacatedEdge::Leading) => {
                let seam = strip.bounds.y;
                bottom = bottom.min(seam).max(top);
            }
        }
    }

    Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
}

/// Whether `to` is the slot that grows out of `strip`.
///
/// A trailing strip is the ground beyond a retreating right or bottom edge,
/// so the new window's slot starts on that strip. A leading strip is the
/// ground before a retreating left or top edge, so the new window's slot
/// ends on that strip. A strip beside the slot overlaps a corner of `to`
/// and is not one of its seams.
///
/// The comparison is the edge the neighbour is retreating toward, not the
/// clipped strip. A pane that is also sliding can still cover ground past
/// its destination, and the strip is then clipped to the pane's current
/// rect. That clipped edge is not the seam: the slot on the far side of the
/// destination still grows out of this strip, and the moving edge of
/// `bounds` is what [`entered_bounds`] clamps to.
fn strip_opens_into(strip: &VacatedStrip, to: Rect) -> bool {
    let to_right = to.x + to.width;
    let to_bottom = to.y + to.height;
    match (strip.axis, strip.edge) {
        (StripAxis::Horizontal, VacatedEdge::Trailing) => {
            to.x + REFLOW_WIDTH_EPSILON >= strip.destination_edge
        }
        (StripAxis::Horizontal, VacatedEdge::Leading) => {
            to_right <= strip.destination_edge + REFLOW_WIDTH_EPSILON
        }
        (StripAxis::Vertical, VacatedEdge::Trailing) => {
            to.y + REFLOW_WIDTH_EPSILON >= strip.destination_edge
        }
        (StripAxis::Vertical, VacatedEdge::Leading) => {
            to_bottom <= strip.destination_edge + REFLOW_WIDTH_EPSILON
        }
    }
}

/// A pop-in this close to settled has arrived.
///
/// The mix after a splice is `resume + (1 - resume) * t`, which reaches 1
/// only as `t` does. Treating a mix already within a thousandth of 1 as
/// arrived lets the splice finish the card instead of carrying it forever.
const POPIN_ARRIVED: f32 = 1.0 - 1e-3;

/// The mix a pop-in shows, given the mix a splice already displayed.
///
/// A fresh open or close passes `resume` 0 and this is `mix`. A splice
/// stores the mix the card had reached, and the new motion starts at 0, so
/// the first frame after the splice draws that same card.
fn shown_mix(resume: f32, mix: f32) -> f32 {
    let resume = resume.clamp(0.0, 1.0);
    let mix = mix.clamp(0.0, 1.0);
    resume + (1.0 - resume) * mix
}

/// Where a pop-in starts, as a fraction of the finished window.
///
/// Half is the scale Niri's default open uses (`progress / 2 + 0.5`).
/// Hyprland's `popin` is the same motion with the percentage chosen in
/// config; half is the one both describe as a scale around the center
/// rather than a resize of one edge.
const POPIN_MIN: f32 = 0.5;

/// `opening` grows from [`POPIN_MIN`] to 1. Closing shrinks from 1 to
/// [`POPIN_MIN`]. `t` is the clamped mix, so a spring overshoot does not
/// push the scale outside that range.
fn popin_scale(t: f32, opening: bool) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if opening {
        POPIN_MIN + (1.0 - POPIN_MIN) * t
    } else {
        1.0 - (1.0 - POPIN_MIN) * t
    }
}

/// A uniform scale of `to` that stays inside `gap`.
///
/// The scale is the pop-in fraction, unless that card would cross the seam,
/// in which case it is the largest scale the gap can hold. An axis that is
/// tight against the gap uses the gap's edges, so the shared seam is the
/// neighbour's edge value. The other axis stays centered in the gap. With
/// no retreating neighbour, `gap` is `to` and the card is that rect
/// scaled about its center.
fn popin_in_gap(to: Rect, gap: Rect, t: f32) -> (Rect, f32) {
    let fit_x = gap.width / to.width;
    let fit_y = gap.height / to.height;
    let scale = popin_scale(t, true).min(fit_x).min(fit_y).clamp(0.0, 1.0);
    // `scale` is one of these fits when that axis is what holds the card
    // back, so the comparison is exact: `min` returns its operand.
    let x_tight = scale >= fit_x;
    let y_tight = scale >= fit_y;
    let width = if x_tight {
        gap.width
    } else {
        (to.width * scale).clamp(0.0, gap.width)
    };
    let height = if y_tight {
        gap.height
    } else {
        (to.height * scale).clamp(0.0, gap.height)
    };
    let x = if x_tight {
        gap.x
    } else {
        gap.x + (gap.width - width) * 0.5
    };
    let y = if y_tight {
        gap.y
    } else {
        gap.y + (gap.height - height) * 0.5
    };
    (Rect::new(x, y, width, height), scale)
}

/// `rect` scaled by `scale` about `(center_x, center_y)`.
fn scale_about(rect: Rect, center_x: f32, center_y: f32, scale: f32) -> Rect {
    let width = (rect.width * scale).max(0.0);
    let height = (rect.height * scale).max(0.0);
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let next_x = center_x + (cx - center_x) * scale;
    let next_y = center_y + (cy - center_y) * scale;
    Rect::new(next_x - width * 0.5, next_y - height * 0.5, width, height)
}

/// Draw `src` onto `dst` as a nine-patch: chrome pinned to the current edges,
/// the body clipped rather than scaled, every patch opaque.
///
/// An axis whose edges did not move is one span. Cutting it would describe one
/// picture three times. A growing axis leaves a gap between the body and the
/// trailing chrome, because the old picture has no pixels there; the
/// destination placement underneath shows through that gap.
fn push_fitted(
    out: &mut Vec<PanePlacement>,
    window: LiveDisplayWindowId,
    src: Rect,
    dst: Rect,
    insets: ChromeInsets,
    source: neomacs_renderer_wgpu::PaneSource,
) {
    if dst.width <= 0.0 || dst.height <= 0.0 || src.width <= 0.0 || src.height <= 0.0 {
        return;
    }
    let moved_x = (src.width - dst.width).abs() > REFLOW_WIDTH_EPSILON
        || (src.x - dst.x).abs() > REFLOW_WIDTH_EPSILON;
    let moved_y = (src.height - dst.height).abs() > REFLOW_WIDTH_EPSILON
        || (src.y - dst.y).abs() > REFLOW_WIDTH_EPSILON;
    let (lead_x, trail_x) = if moved_x {
        (insets.left, insets.right)
    } else {
        (0.0, 0.0)
    };
    let (lead_y, trail_y) = if moved_y {
        (insets.top, insets.bottom)
    } else {
        (0.0, 0.0)
    };
    let columns = cut_axis(src.x, src.width, dst.x, dst.width, lead_x, trail_x);
    let rows = cut_axis(src.y, src.height, dst.y, dst.height, lead_y, trail_y);
    for row in &rows {
        for column in &columns {
            let rect = Rect::new(column.dest, row.dest, column.extent, row.extent);
            out.push(PanePlacement {
                window,
                bounds: rect,
                painted: rect,
                content_origin: (column.source, row.source),
                sample_size: None,
                mat: None,
                opacity: 1.0,
                source,
                closing: false,
            });
        }
    }
}

/// The four edge insets that make one window a nine-patch.
///
/// Derived from `outer` and `text_body`, the only two unconditional rects a
/// presentation publishes per window, because every optional band — fringe,
/// margin, scroll bar, divider, mode/header/tab line — is already inside one of
/// these four sums. Reading the twelve optional rects would add twelve `None`
/// cases and answer the same question.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::render_thread) struct ChromeInsets {
    top: f32,
    bottom: f32,
    left: f32,
    right: f32,
}

impl ChromeInsets {
    #[cfg(test)]
    pub(in crate::render_thread) const fn for_test(
        top: f32,
        bottom: f32,
        left: f32,
        right: f32,
    ) -> Self {
        Self {
            top,
            bottom,
            left,
            right,
        }
    }

    const ZERO: Self = Self {
        top: 0.0,
        bottom: 0.0,
        left: 0.0,
        right: 0.0,
    };
}

impl ChromeInsets {
    /// The insets of the picture being animated away.
    ///
    /// All zero for a window whose regions were never materialized. That is a
    /// correct answer rather than a fallback that loses the animation: at zero
    /// the cut yields one patch covering the whole rect, which is a plain
    /// whole-picture blit — exactly what this replaced.
    fn of(geometry: neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry) -> Self {
        use neomacs_display_protocol::frame_glyphs::PresentedWindowGeometry as Geometry;
        let Geometry::Complete { regions, .. } = geometry else {
            return Self::default();
        };
        let (outer, body) = (regions.outer, regions.text_body);
        Self {
            top: (body.y - outer.y).max(0.0),
            bottom: (outer.y + outer.height - body.y - body.height).max(0.0),
            left: (body.x - outer.x).max(0.0),
            right: (outer.x + outer.width - body.x - body.width).max(0.0),
        }
    }
}

/// How thick this pane's chrome was in the picture being animated away.
const fn insets_of(change: PaneChange) -> ChromeInsets {
    match change {
        PaneChange::Persisted { insets, .. } | PaneChange::Entered { insets, .. } => insets,
        PaneChange::Exited { .. } => ChromeInsets::ZERO,
    }
}

/// One patch's extent on one axis: where it lands, and where it came from.
///
/// Within a span the mapping from destination to source is a pure translation,
/// which is what lets a span be split at an arbitrary boundary without
/// recomputing anything.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    dest: f32,
    source: f32,
    extent: f32,
}

/// Cut one axis of the outgoing picture into leading chrome, a clipped middle,
/// and trailing chrome.
///
/// This is the nine-patch. A window is not a uniform picture: its chrome is
/// anchored to its edges — a mode line and a horizontal scroll bar ride the
/// bottom, a header and tab line the top, fringes, margins, scroll bars and
/// dividers the sides — while only the text body between them reflows. Blitting
/// the whole old picture as one rectangle can only translate or clip all of it
/// together, so a shrinking pane's old mode line gets clipped away at the
/// bottom of the frame while its replacement dissolves in at the new edge. Cut
/// into bands, the old mode line *travels* to where the new one is and lands on
/// it.
///
/// `lead` and `trail` are the source's own thicknesses, used unchanged: the
/// blit is 1:1 and interpolating a chrome thickness would mean scaling glyphs.
/// Trailing wins a squeeze, which matches GNU — a window too short for its
/// chrome drops the header line before the mode line.
fn cut_axis(
    src: f32,
    src_extent: f32,
    dst: f32,
    dst_extent: f32,
    lead: f32,
    trail: f32,
) -> Vec<Span> {
    let trail = trail.min(dst_extent).min(src_extent).max(0.0);
    let lead = lead
        .min(dst_extent - trail)
        .min(src_extent - trail)
        .max(0.0);
    let middle = (dst_extent - lead - trail)
        .min(src_extent - lead - trail)
        .max(0.0);
    [
        Span {
            dest: dst,
            source: src,
            extent: lead,
        },
        Span {
            dest: dst + lead,
            source: src + lead,
            extent: middle,
        },
        Span {
            dest: dst + dst_extent - trail,
            source: src + src_extent - trail,
            extent: trail,
        },
    ]
    .into_iter()
    .filter(|span| span.extent > 0.0)
    .collect()
}

/// Which side of a pane gave ground up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum VacatedEdge {
    /// Left edge on the horizontal axis, or top edge on the vertical axis.
    Leading,
    /// Right edge on the horizontal axis, or bottom edge on the vertical axis.
    Trailing,
}

/// One rectangle of ground a retreating pane has not given up.
///
/// `entered_bounds` reads the moving seam edge (the leading edge of a
/// [`VacatedEdge::Leading`] strip, or the trailing edge of a
/// [`VacatedEdge::Trailing`] strip): that is the boundary the new window grows
/// from. The old pixels inside the retreating pane are placed by `place`, which
/// fits the old picture onto the pane's current rect.
struct VacatedStrip {
    bounds: Rect,
    axis: StripAxis,
    edge: VacatedEdge,
    /// The edge the pane is retreating toward, before `bounds` is clipped to
    /// the pane's current rect. [`strip_opens_into`] classifies with this.
    /// The clamp uses the moving edge of `bounds`.
    destination_edge: f32,
}

/// Which way a pane gave ground up.
///
/// Kept because an entering pane arrives *through* the gap: the axis and edge
/// say which boundary is the moving seam.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StripAxis {
    Horizontal,
    Vertical,
}

/// The strips of `bounds` that lie beyond the edges the pane is giving up.
fn vacated_strips(from: Rect, to: Rect, bounds: Rect) -> impl Iterator<Item = VacatedStrip> {
    let from_right = from.x + from.width;
    let to_right = to.x + to.width;
    let bounds_right = bounds.x + bounds.width;
    let from_bottom = from.y + from.height;
    let to_bottom = to.y + to.height;
    let bounds_bottom = bounds.y + bounds.height;

    // Each edge is gated on the *change* retreating that edge, not merely on
    // the instantaneous rect: a growing pane overshooting past its destination
    // must never publish a vacated strip.
    let left = (to.x - from.x > REFLOW_WIDTH_EPSILON)
        .then(|| {
            let end = to.x.min(bounds_right);
            let width = end - bounds.x;
            (width > REFLOW_WIDTH_EPSILON).then_some(VacatedStrip {
                bounds: Rect::new(bounds.x, bounds.y, width, bounds.height),
                axis: StripAxis::Horizontal,
                edge: VacatedEdge::Leading,
                destination_edge: to.x,
            })
        })
        .flatten();
    let right = (from_right - to_right > REFLOW_WIDTH_EPSILON)
        .then(|| {
            let start = to_right.max(bounds.x);
            let width = bounds_right - start;
            (width > REFLOW_WIDTH_EPSILON).then_some(VacatedStrip {
                bounds: Rect::new(start, bounds.y, width, bounds.height),
                axis: StripAxis::Horizontal,
                edge: VacatedEdge::Trailing,
                destination_edge: to_right,
            })
        })
        .flatten();
    let top = (to.y - from.y > REFLOW_WIDTH_EPSILON)
        .then(|| {
            let end = to.y.min(bounds_bottom);
            let height = end - bounds.y;
            (height > REFLOW_WIDTH_EPSILON).then_some(VacatedStrip {
                bounds: Rect::new(bounds.x, bounds.y, bounds.width, height),
                axis: StripAxis::Vertical,
                edge: VacatedEdge::Leading,
                destination_edge: to.y,
            })
        })
        .flatten();
    let bottom = (from_bottom - to_bottom > REFLOW_WIDTH_EPSILON)
        .then(|| {
            let start = to_bottom.max(bounds.y);
            let height = bounds_bottom - start;
            (height > REFLOW_WIDTH_EPSILON).then_some(VacatedStrip {
                bounds: Rect::new(bounds.x, start, bounds.width, height),
                axis: StripAxis::Vertical,
                edge: VacatedEdge::Trailing,
                destination_edge: to_bottom,
            })
        })
        .flatten();

    [left, right, top, bottom].into_iter().flatten()
}

/// Every pane's placement for one frame, from one shared motion sample.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::render_thread) struct LayoutSample {
    pub(in crate::render_thread) panes: Vec<PanePlacement>,
    pub(in crate::render_thread) motion: MotionSample,
}

/// What one composition places, and the transform matching those pixels.
///
/// The two travel together because they come from a single sample of a single
/// motion; separating them is how a hit test and a render come to disagree.
#[derive(Default)]
pub(in crate::render_thread) struct PaneLayoutComposition {
    pub(in crate::render_thread) blits: Vec<neomacs_renderer_wgpu::PaneBlit>,
    pub(in crate::render_thread) projection:
        Option<neomacs_display_protocol::InteractionProjection>,
}

impl LayoutSample {
    /// The placements, as the renderer's per-pane blits.
    pub(in crate::render_thread) fn pane_blits(&self) -> Vec<neomacs_renderer_wgpu::PaneBlit> {
        self.panes
            .iter()
            .map(|placement| neomacs_renderer_wgpu::PaneBlit {
                bounds: placement.painted,
                content_origin: placement.content_origin,
                content_size: placement
                    .sample_size
                    .unwrap_or((placement.painted.width, placement.painted.height)),
                source: placement.source,
                opacity: placement.opacity,
                mat: placement.mat,
                closing: placement.closing,
            })
            .collect()
    }

    /// The interaction projection matching exactly what this sample draws.
    ///
    /// Built here, from the same placements the layout pass renders, so the two
    /// cannot drift apart: there is no second place that computes a transform.
    pub(in crate::render_thread) fn projection(
        &self,
        presentation: neomacs_display_protocol::PresentationId,
    ) -> neomacs_display_protocol::InteractionProjection {
        let panes = self
            .panes
            .iter()
            // Only destination-sourced placements. A reflow ghost shows the
            // *previous* presentation's wrapping, so a point inside it does not
            // name a position in the destination at all — including it would
            // let a click resolve against text that is on its way off screen.
            // Mid-crossfade a click therefore resolves to the destination,
            // which is the layout the user is about to have. The paper cover
            // of an opening slot samples nothing. A click there falls
            // through, the same as a click in the gap beside the card.
            .filter(|placement| {
                placement.source == neomacs_renderer_wgpu::PaneSource::Destination
                    && placement.sample_size != Some((0.0, 0.0))
            })
            .filter_map(|placement| {
                let clip = neomacs_display_protocol::GeometryRect::<
                    neomacs_display_protocol::RootSurfaceSpace,
                    neomacs_display_protocol::LogicalPixels,
                >::new(
                    placement.painted.x,
                    placement.painted.y,
                    placement.painted.width,
                    placement.painted.height,
                )
                .ok()?;
                let origin = neomacs_display_protocol::GeometryPoint::<
                    neomacs_display_protocol::PresentationFrameSpace,
                    neomacs_display_protocol::LogicalPixels,
                >::from_px(
                    placement.content_origin.0, placement.content_origin.1
                )
                .ok()?;
                let (sample_w, sample_h) = placement
                    .sample_size
                    .unwrap_or((placement.painted.width, placement.painted.height));
                neomacs_display_protocol::PaneProjection::new(placement.window, clip, origin)
                    .ok()
                    .map(|pane| pane.scaled(sample_w, sample_h))
            })
            .collect();
        neomacs_display_protocol::InteractionProjection::new(presentation, panes)
    }
}

#[cfg(test)]
#[path = "pane_layout/tests/pane_layout_test.rs"]
mod tests;
