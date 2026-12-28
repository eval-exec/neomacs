//! Badge, progress indicator and attention request on the Dock icon
//! (GNU `src/nsfns.m:3779-3903`).

use neomacs_display_protocol::{NsAttentionUrgency, NsDockRequest};
use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSColor, NSDockTile, NSImageView, NSLevelIndicator, NSLevelIndicatorStyle,
    NSRequestUserAttentionType,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSInteger, NSPoint, NSRect, NSString};

/// Height of the progress indicator as a fraction of the icon's height.
const INDICATOR_HEIGHT: f64 = 0.10;

#[derive(Default)]
pub(super) struct MacosDock {
    /// The attention request AppKit still holds. AppKit drops it by itself
    /// when the application becomes active, and then ignores its cancellation.
    attention: Option<NSInteger>,
}

impl MacosDock {
    pub(super) fn apply(&mut self, request: NsDockRequest) {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!(?request, "Dock request was not on the AppKit main thread");
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        match request {
            NsDockRequest::Badge(label) => {
                let label = label.map(|label| NSString::from_str(&label));
                app.dockTile().setBadgeLabel(label.as_deref());
            }
            NsDockRequest::Attention(urgency) => {
                if let Some(request) = self.attention.take() {
                    app.cancelUserAttentionRequest(request);
                }
                self.attention = urgency.map(|urgency| {
                    app.requestUserAttention(match urgency {
                        NsAttentionUrgency::Informational => {
                            NSRequestUserAttentionType::InformationalRequest
                        }
                        NsAttentionUrgency::Critical => NSRequestUserAttentionType::CriticalRequest,
                    })
                });
            }
            NsDockRequest::Progress(fraction) => {
                let tile = app.dockTile();
                if let Some(indicator) = progress_indicator(&app, &tile, mtm) {
                    indicator.setDoubleValue(fraction.unwrap_or(0.0));
                    indicator.setHidden(fraction.is_none());
                }
                tile.display();
            }
        }
    }
}

/// The progress indicator over the icon, created on first use.
///
/// GNU uses a level indicator because `NSProgressIndicator` does not redraw
/// reliably in a Dock tile.
fn progress_indicator(
    app: &NSApplication,
    tile: &NSDockTile,
    mtm: MainThreadMarker,
) -> Option<Retained<NSLevelIndicator>> {
    let existing = tile
        .contentView(mtm)
        .and_then(|content| content.subviews().lastObject())
        .and_then(|view| view.downcast::<NSLevelIndicator>().ok());
    if existing.is_some() {
        return existing;
    }

    let icon = app.applicationIconImage()?;
    // A tile with a content view no longer draws the icon by itself.
    let content = tile.contentView(mtm).unwrap_or_else(|| {
        let image_view = NSImageView::new(mtm);
        image_view.setImage(Some(&icon));
        tile.setContentView(Some(&image_view));
        Retained::into_super(Retained::into_super(image_view))
    });
    let CGSize { width, height } = icon.size();
    let frame = NSRect::new(
        NSPoint::new(0.0, 0.0),
        CGSize::new(width, INDICATOR_HEIGHT * height),
    );
    let indicator = NSLevelIndicator::initWithFrame(NSLevelIndicator::alloc(mtm), frame);
    indicator.setWantsLayer(true);
    indicator.setEnabled(false);
    indicator.setLevelIndicatorStyle(NSLevelIndicatorStyle::ContinuousCapacity);
    indicator.setFillColor(Some(&NSColor::controlAccentColor()));
    indicator.setMinValue(0.0);
    indicator.setMaxValue(1.0);
    content.addSubview(&indicator);
    Some(indicator)
}
