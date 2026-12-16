//! Native `NSPasteboard` change-count query for the clipboard service.

/// The system general pasteboard's change count, or `None` when unavailable.
pub(crate) fn pasteboard_change_count() -> Option<isize> {
    use objc2::rc::Retained;
    use objc2::{ClassType, msg_send};
    use objc2_app_kit::NSPasteboard;

    // SAFETY: `generalPasteboard` is a class method on `NSPasteboard` that
    // may return NULL under launchd/daemon sessions (same check as arboard).
    let pasteboard: Option<Retained<NSPasteboard>> =
        unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
    pasteboard.map(|pasteboard| pasteboard.changeCount())
}
