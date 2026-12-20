//! Immutable frame ancestry and parent-relative child placement.

use std::collections::{HashMap, HashSet};

use crate::{
    DisplayFrameId, FrameSpace, GeometryError, GeometryPoint, GeometryRect, LogicalPixels,
    ParentFrameSpace, PresentationId, RootSurfaceSpace, SpaceTranslation,
};

/// A frame rectangle in placement coordinates.
///
/// Unlike [`crate::FrameRect`], whose origin is inside a frame's own nonnegative
/// chrome coordinate space, a child frame's origin is relative to its parent
/// and may be negative when the child is clipped at the parent's top or left
/// edge.
pub type ParentFrameRect = GeometryRect<ParentFrameSpace, LogicalPixels>;

/// A derived frame rectangle in root-surface coordinates.
pub type RootSurfaceRect = GeometryRect<RootSurfaceSpace, LogicalPixels>;

pub type FramePlacementError = GeometryError;

/// Nonnegative origin of a frame's child-frame coordinate system
/// (`ParentFrameSpace`) inside this frame's own surface (`FrameSpace`).
///
/// GNU Emacs positions child frames relative to their parent's native frame
/// (`x_calc_absolute_position`, `src/xterm.c:27528-27649`; `frame_geometry`,
/// `src/xfns.c:6814-6900`): below any client-drawn external menu/tool/compact
/// bars, and above the tab bar and internal border.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(transparent)]
pub struct ChildFrameOrigin(GeometryPoint<FrameSpace, LogicalPixels>);

impl ChildFrameOrigin {
    pub fn new(x: f32, y: f32) -> Result<Self, FramePlacementError> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
            return Err(GeometryError::InvalidGeometry);
        }
        Ok(Self(GeometryPoint::<FrameSpace, LogicalPixels>::from_px(
            x, y,
        )?))
    }

    #[must_use]
    pub fn zero() -> Self {
        Self(GeometryPoint::default())
    }

    #[must_use]
    pub const fn as_point(self) -> GeometryPoint<FrameSpace, LogicalPixels> {
        self.0
    }

    #[must_use]
    pub const fn x(self) -> f32 {
        self.0.x()
    }

    #[must_use]
    pub const fn y(self) -> f32 {
        self.0.y()
    }
}

impl Default for ChildFrameOrigin {
    fn default() -> Self {
        Self::zero()
    }
}

impl<'de> serde::Deserialize<'de> for ChildFrameOrigin {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let point = GeometryPoint::<FrameSpace, LogicalPixels>::deserialize(deserializer)?;
        Self::new(point.x(), point.y()).map_err(serde::de::Error::custom)
    }
}

/// Nonnegative thickness of client-drawn external bars (menu, tool, compact)
/// along each edge of a frame's surface (`FrameSpace`).
///
/// Child frames live inside the parent's native frame inset by these bars:
/// their `(0, 0)` origin sits at `(left, top)`, and descendant clipping
/// excludes all four external bar bands (`[left .. width - right]` ×
/// `[top .. height - bottom]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize)]
pub struct ExternalBarInsets {
    left: LogicalPixels,
    top: LogicalPixels,
    right: LogicalPixels,
    bottom: LogicalPixels,
}

impl ExternalBarInsets {
    pub const ZERO: Self = Self {
        left: LogicalPixels::ZERO,
        top: LogicalPixels::ZERO,
        right: LogicalPixels::ZERO,
        bottom: LogicalPixels::ZERO,
    };

    pub fn new(left: f32, top: f32, right: f32, bottom: f32) -> Result<Self, FramePlacementError> {
        if !left.is_finite()
            || !top.is_finite()
            || !right.is_finite()
            || !bottom.is_finite()
            || left < 0.0
            || top < 0.0
            || right < 0.0
            || bottom < 0.0
        {
            return Err(GeometryError::InvalidGeometry);
        }
        Ok(Self {
            left: LogicalPixels::new(left)?,
            top: LogicalPixels::new(top)?,
            right: LogicalPixels::new(right)?,
            bottom: LogicalPixels::new(bottom)?,
        })
    }

    #[must_use]
    pub const fn from_u32(left: u32, top: u32, right: u32, bottom: u32) -> Self {
        Self {
            left: LogicalPixels::from_u32(left),
            top: LogicalPixels::from_u32(top),
            right: LogicalPixels::from_u32(right),
            bottom: LogicalPixels::from_u32(bottom),
        }
    }

    #[must_use]
    pub const fn from_child_origin(origin: ChildFrameOrigin) -> Self {
        Self {
            left: origin.as_point().x_unit(),
            top: origin.as_point().y_unit(),
            right: LogicalPixels::ZERO,
            bottom: LogicalPixels::ZERO,
        }
    }

    #[must_use]
    pub const fn left(self) -> f32 {
        self.left.get()
    }

    #[must_use]
    pub const fn top(self) -> f32 {
        self.top.get()
    }

    #[must_use]
    pub const fn right(self) -> f32 {
        self.right.get()
    }

    #[must_use]
    pub const fn bottom(self) -> f32 {
        self.bottom.get()
    }

    #[must_use]
    pub const fn child_origin(self) -> ChildFrameOrigin {
        ChildFrameOrigin(GeometryPoint::from_validated_units(self.left, self.top))
    }
}

impl<'de> serde::Deserialize<'de> for ExternalBarInsets {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct RawExternalBarInsets {
            #[serde(default)]
            left: f32,
            #[serde(default)]
            top: f32,
            #[serde(default)]
            right: f32,
            #[serde(default)]
            bottom: f32,
        }
        let raw = RawExternalBarInsets::deserialize(deserializer)?;
        Self::new(raw.left, raw.top, raw.right, raw.bottom).map_err(serde::de::Error::custom)
    }
}

/// Explicit placement of one presented frame in its immediate parent's native
/// coordinate space, together with the client-drawn external bar insets
/// (`external_bar_insets`) defining this frame's own native child-frame region
/// inside its surface. Root placement is always `(0, 0)` and never includes
/// desktop/window-manager offsets.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PresentedFramePlacement {
    frame: DisplayFrameId,
    presentation: PresentationId,
    parent: Option<DisplayFrameId>,
    outer_in_parent: ParentFrameRect,
    #[serde(default)]
    external_bar_insets: ExternalBarInsets,
    z_order: i32,
}

impl Default for PresentedFramePlacement {
    fn default() -> Self {
        Self::new(
            DisplayFrameId::new(0),
            PresentationId::default(),
            None,
            ParentFrameRect::new(0.0, 0.0, 0.0, 0.0).expect("zero placement is valid"),
            0,
        )
    }
}

impl PresentedFramePlacement {
    #[must_use]
    pub const fn new(
        frame: DisplayFrameId,
        presentation: PresentationId,
        parent: Option<DisplayFrameId>,
        outer_in_parent: ParentFrameRect,
        z_order: i32,
    ) -> Self {
        Self {
            frame,
            presentation,
            parent,
            outer_in_parent,
            external_bar_insets: ExternalBarInsets::ZERO,
            z_order,
        }
    }

    #[must_use]
    pub const fn with_external_bar_insets(
        mut self,
        external_bar_insets: ExternalBarInsets,
    ) -> Self {
        self.external_bar_insets = external_bar_insets;
        self
    }

    #[must_use]
    pub const fn with_child_origin(mut self, child_origin_in_frame: ChildFrameOrigin) -> Self {
        self.external_bar_insets = ExternalBarInsets::from_child_origin(child_origin_in_frame);
        self
    }

    #[must_use]
    pub const fn with_presentation(mut self, presentation: PresentationId) -> Self {
        self.presentation = presentation;
        self
    }

    pub const fn frame(self) -> DisplayFrameId {
        self.frame
    }
    pub const fn presentation(self) -> PresentationId {
        self.presentation
    }
    pub const fn parent(self) -> Option<DisplayFrameId> {
        self.parent
    }
    pub const fn outer_in_parent(self) -> ParentFrameRect {
        self.outer_in_parent
    }
    pub const fn external_bar_insets(self) -> ExternalBarInsets {
        self.external_bar_insets
    }
    pub const fn child_origin_in_frame(self) -> ChildFrameOrigin {
        self.external_bar_insets.child_origin()
    }
    pub const fn z_order(self) -> i32 {
        self.z_order
    }
}

#[derive(Clone, Debug, Default)]
pub struct PresentedFrameScene {
    frames: HashMap<DisplayFrameId, PresentedFramePlacement>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaceChildQuery {
    frame: DisplayFrameId,
    presentation: PresentationId,
}

impl PlaceChildQuery {
    pub const fn new(frame: DisplayFrameId, presentation: PresentationId) -> Self {
        Self {
            frame,
            presentation,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlacedFrame {
    frame: DisplayFrameId,
    root: DisplayFrameId,
    parent_relative: ParentFrameRect,
    root_relative: RootSurfaceRect,
    clip_in_root: PresentedClip,
    z_path: Vec<i32>,
}

impl PlacedFrame {
    pub const fn frame(&self) -> DisplayFrameId {
        self.frame
    }
    pub const fn root(&self) -> DisplayFrameId {
        self.root
    }
    pub const fn parent_relative(&self) -> ParentFrameRect {
        self.parent_relative
    }
    pub const fn root_relative(&self) -> RootSurfaceRect {
        self.root_relative
    }
    pub const fn clip_in_root(&self) -> PresentedClip {
        self.clip_in_root
    }
    pub fn z_path(&self) -> &[i32] {
        &self.z_path
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PresentedClip {
    Empty,
    Rect(RootSurfaceRect),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceChildError {
    MissingFrame(DisplayFrameId),
    MissingParent {
        frame: DisplayFrameId,
        parent: DisplayFrameId,
    },
    StalePresentation {
        frame: DisplayFrameId,
        requested: PresentationId,
        available: PresentationId,
    },
    AncestryCycle(DisplayFrameId),
    InvalidRootOrigin(DisplayFrameId),
    InvalidDerivedPlacement(DisplayFrameId),
}

impl PresentedFrameScene {
    pub fn from_placements(
        placements: impl IntoIterator<Item = PresentedFramePlacement>,
    ) -> Result<Self, PlaceChildError> {
        let mut frames = HashMap::new();
        for placement in placements {
            if placement.parent.is_none()
                && (placement.outer_in_parent.x() != 0.0 || placement.outer_in_parent.y() != 0.0)
            {
                return Err(PlaceChildError::InvalidRootOrigin(placement.frame));
            }
            if frames.insert(placement.frame, placement).is_some() {
                return Err(PlaceChildError::AncestryCycle(placement.frame));
            }
        }
        let scene = Self { frames };
        for placement in scene.frames.values() {
            scene.ancestry(*placement)?;
        }
        Ok(scene)
    }

    pub fn place(&self, query: PlaceChildQuery) -> Result<PlacedFrame, PlaceChildError> {
        let placement = *self
            .frames
            .get(&query.frame)
            .ok_or(PlaceChildError::MissingFrame(query.frame))?;
        if placement.presentation != query.presentation {
            return Err(PlaceChildError::StalePresentation {
                frame: query.frame,
                requested: query.presentation,
                available: placement.presentation,
            });
        }
        let ancestry = self.ancestry(placement)?;
        let mut parent_root_x = 0.0;
        let mut parent_root_y = 0.0;
        let mut root_relative = None;
        let mut clip = None;
        let mut descendant_clip = None;
        let mut z_path = Vec::with_capacity(ancestry.len());
        for ancestor in ancestry.iter().rev() {
            let parent_to_root = SpaceTranslation::<
                ParentFrameSpace,
                RootSurfaceSpace,
                LogicalPixels,
            >::from_px(parent_root_x, parent_root_y)
            .map_err(|_| PlaceChildError::InvalidDerivedPlacement(ancestor.frame))?;
            let outer = parent_to_root
                .map_rect(ancestor.outer_in_parent)
                .map_err(|_| PlaceChildError::InvalidDerivedPlacement(ancestor.frame))?;
            let self_clip = match descendant_clip {
                None => PresentedClip::Rect(outer),
                Some(PresentedClip::Empty) => PresentedClip::Empty,
                Some(PresentedClip::Rect(current)) => {
                    match current
                        .try_intersection(outer)
                        .map_err(|_| PlaceChildError::InvalidDerivedPlacement(ancestor.frame))?
                    {
                        Some(visible) => PresentedClip::Rect(visible),
                        None => PresentedClip::Empty,
                    }
                }
            };
            let insets = ancestor.external_bar_insets;
            parent_root_x = outer.x() + insets.left();
            parent_root_y = outer.y() + insets.top();
            descendant_clip = Some(match self_clip {
                PresentedClip::Empty => PresentedClip::Empty,
                PresentedClip::Rect(visible_outer) => {
                    let native_w = outer.width() - insets.left() - insets.right();
                    let native_h = outer.height() - insets.top() - insets.bottom();
                    if native_w > 0.0 && native_h > 0.0 {
                        let native_rect =
                            RootSurfaceRect::new(parent_root_x, parent_root_y, native_w, native_h)
                                .map_err(|_| {
                                    PlaceChildError::InvalidDerivedPlacement(ancestor.frame)
                                })?;
                        match visible_outer
                            .try_intersection(native_rect)
                            .map_err(|_| PlaceChildError::InvalidDerivedPlacement(ancestor.frame))?
                        {
                            Some(visible_native) => PresentedClip::Rect(visible_native),
                            None => PresentedClip::Empty,
                        }
                    } else {
                        PresentedClip::Empty
                    }
                }
            });
            clip = Some(self_clip);
            root_relative = Some(outer);
            z_path.push(ancestor.z_order);
        }
        Ok(PlacedFrame {
            frame: placement.frame,
            root: ancestry.last().expect("ancestry is nonempty").frame,
            parent_relative: placement.outer_in_parent,
            root_relative: root_relative.expect("ancestry is nonempty"),
            clip_in_root: clip.expect("ancestry is nonempty"),
            z_path,
        })
    }

    fn ancestry(
        &self,
        placement: PresentedFramePlacement,
    ) -> Result<Vec<PresentedFramePlacement>, PlaceChildError> {
        let mut result = Vec::new();
        let mut current = placement;
        let mut seen = HashSet::new();
        loop {
            if !seen.insert(current.frame) {
                return Err(PlaceChildError::AncestryCycle(current.frame));
            }
            result.push(current);
            let Some(parent) = current.parent else { break };
            current = *self
                .frames
                .get(&parent)
                .ok_or(PlaceChildError::MissingParent {
                    frame: current.frame,
                    parent,
                })?;
        }
        Ok(result)
    }
}

#[cfg(test)]
#[path = "presented_frame/tests/presented_frame_test.rs"]
mod tests;
