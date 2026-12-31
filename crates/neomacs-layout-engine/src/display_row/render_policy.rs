use crate::display_item::DisplayItem;
use crate::display_row::builder::DisplayRowItemMeasurement;
use crate::font::frame_fonts::FrameFonts;
use crate::neovm_bridge::ResolvedFace;
use neomacs_display_protocol::types::FaceId;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DisplayRowRenderClipBehavior {
    PreserveRemainderAndStop,
    Continue,
}

pub(crate) trait DisplayRowRenderPolicy {
    /// Inspect an admitted face before consuming an item. Concrete-font
    /// newline measurements are available here even when a policy intercepts
    /// the break; logical-cell rendering never supplies font measurements.
    fn stop_before_item(
        &mut self,
        _item: &DisplayItem,
        _face_id: FaceId,
        _face: &ResolvedFace,
        _newline_font_metrics: Option<super::metrics::DisplayRowMeasuredFaceMetrics>,
    ) -> bool {
        false
    }

    fn measurement_for(
        &mut self,
        _item: &DisplayItem,
        _face_id: FaceId,
        _font_metrics: FrameFonts<'_>,
    ) -> DisplayRowItemMeasurement {
        DisplayRowItemMeasurement::Default
    }

    fn clipped_behavior(&mut self, _item: &DisplayItem) -> DisplayRowRenderClipBehavior {
        DisplayRowRenderClipBehavior::PreserveRemainderAndStop
    }

    /// True when this policy performs no pre-item stop, custom measurement, or
    /// custom clipping override, allowing the direct plain-text fast path.
    fn allows_direct_natural_append(&self) -> bool {
        false
    }
}

pub(crate) struct NaturalDisplayRowRenderPolicy;

impl DisplayRowRenderPolicy for NaturalDisplayRowRenderPolicy {
    #[inline]
    fn allows_direct_natural_append(&self) -> bool {
        true
    }
}
