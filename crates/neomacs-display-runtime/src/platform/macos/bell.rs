//! The bells of macOS (GNU `ns_ring_bell` and `EmacsBell`,
//! `src/nsterm.m:1345-1467`).

use neomacs_display_protocol::bell::BellStyle;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSBeep, NSImage, NSImageNameCaution, NSImageView, NSView, NSWindowOrderingMode,
};
use objc2_core_foundation::CGSize;
use objc2_foundation::{NSCopying, NSObject, NSObjectNSDelayedPerforming, NSPoint, NSRect};
use winit::window::Window;

/// How long the image stays after the last bell.
const VISIBLE_SECONDS: f64 = 0.5;

/// The image is this many times larger than AppKit's.
const IMAGE_SCALE: f64 = 5.0;

#[derive(Default)]
pub(crate) struct MacosBell {
    /// The caution image, created by the first visible bell.
    caution: Option<Retained<NSImageView>>,
}

impl MacosBell {
    pub(crate) fn ring(&mut self, style: BellStyle, window: Option<&dyn Window>) {
        let Some(mtm) = MainThreadMarker::new() else {
            tracing::warn!(?style, "the bell did not ring on the AppKit main thread");
            return;
        };
        match style {
            BellStyle::Audible => NSBeep(),
            BellStyle::Visible => {
                let content = window
                    .and_then(|window| crate::window_icon::macos_ns_window(window, mtm))
                    .and_then(|window| window.contentView());
                if let Some(content) = content {
                    self.show_over(&content, mtm);
                }
            }
        }
    }

    /// Show the image in the middle of `content`. As in GNU, an image that is
    /// still up stays where it is, and goes after the last bell's time.
    fn show_over(&mut self, content: &NSView, mtm: MainThreadMarker) {
        if self.caution.is_none() {
            self.caution = caution_view(mtm);
        }
        let Some(view) = &self.caution else {
            return;
        };
        // SAFETY: called on the main thread, where the view lives.
        if unsafe { view.superview() }.is_none() {
            let bounds = content.bounds();
            let size = view.frame().size;
            view.setFrameOrigin(NSPoint::new(
                bounds.origin.x + (bounds.size.width - size.width) / 2.0,
                bounds.origin.y + (bounds.size.height - size.height) / 2.0,
            ));
            content.addSubview_positioned_relativeTo(view, NSWindowOrderingMode::Above, None);
        }
        let target: &AnyObject = view;
        // SAFETY: `removeFromSuperview` takes no argument and returns nothing.
        // The run loop retains the view until it has sent the message.
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(
                target,
                sel!(removeFromSuperview),
                None,
            );
            view.performSelector_withObject_afterDelay(
                sel!(removeFromSuperview),
                None,
                VISIBLE_SECONDS,
            );
        }
    }
}

fn caution_view(mtm: MainThreadMarker) -> Option<Retained<NSImageView>> {
    // SAFETY: an AppKit string constant.
    let name = unsafe { NSImageNameCaution };
    // AppKit shares named images, so resize a copy.
    let image = NSImage::imageNamed(name)?.copy();
    let CGSize { width, height } = image.size();
    let size = CGSize::new(width * IMAGE_SCALE, height * IMAGE_SCALE);
    image.setSize(size);
    let view = NSImageView::new(mtm);
    view.setImage(Some(&image));
    view.setFrame(NSRect::new(NSPoint::new(0.0, 0.0), size));
    Some(view)
}
