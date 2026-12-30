//! The Services menu and `ns-perform-service`.
//!
//! AppKit asks the responder chain of the key window which services apply and
//! for the text to send. GNU's view answers with PRIMARY, the active region
//! (`src/nsterm.m:9617-9680`). The view here belongs to winit, so an object that
//! follows it in the responder chain answers instead.

use std::sync::{Arc, Mutex};

use crossbeam_channel::Sender;
use neomacs_display_protocol::NsServiceResult;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSPasteboard, NSPasteboardType, NSPasteboardTypeString, NSPerformService,
    NSResponder, NSView,
};
use objc2_foundation::{NSArray, NSString};

/// The text of PRIMARY while this process owns it. The clipboard worker keeps
/// it current, since AppKit wants an answer on the main thread.
#[derive(Clone, Debug, Default)]
pub(crate) struct PrimaryText(Arc<Mutex<Option<String>>>);

impl PrimaryText {
    pub(crate) fn set(&self, text: Option<String>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = text;
    }

    pub(crate) fn has_text(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    pub(crate) fn get(&self) -> Option<String> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

define_class!(
    // SAFETY:
    // - `NSResponder` is designed for subclassing.
    // - `ServicesResponder` is main-thread-only and does not implement `Drop`.
    #[unsafe(super(NSResponder))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PrimaryText]
    struct ServicesResponder;

    impl ServicesResponder {
        // SAFETY: the signature matches `-[NSResponder
        // validRequestorForSendType:returnType:]`; both types may be nil.
        #[unsafe(method_id(validRequestorForSendType:returnType:))]
        fn valid_requestor(
            &self,
            send: Option<&NSPasteboardType>,
            returned: Option<&NSPasteboardType>,
        ) -> Option<Retained<AnyObject>> {
            if sends_only_text(send, returned) && self.ivars().has_text() {
                // SAFETY: `self` is a live object.
                unsafe { Retained::retain(std::ptr::from_ref(self).cast_mut().cast::<AnyObject>()) }
            } else {
                // SAFETY: the superclass declares the same signature.
                unsafe {
                    msg_send![super(self), validRequestorForSendType: send, returnType: returned]
                }
            }
        }

        // SAFETY: the signature matches `NSServicesMenuRequestor`.
        #[unsafe(method(writeSelectionToPasteboard:types:))]
        fn write_selection(
            &self,
            pasteboard: &NSPasteboard,
            types: &NSArray<NSPasteboardType>,
        ) -> Bool {
            let wants_text = types.iter().any(|kind| is_text(&kind));
            match self.ivars().get().filter(|_| wants_text) {
                Some(text) => {
                    write_text(pasteboard, Some(&text));
                    Bool::YES
                }
                None => Bool::NO,
            }
        }

        // SAFETY: the signature matches `NSServicesMenuRequestor`. GNU does not
        // take text back here either (`src/nsterm.m:9643`).
        #[unsafe(method(readSelectionFromPasteboard:))]
        fn read_selection(&self, _pasteboard: &NSPasteboard) -> Bool {
            Bool::NO
        }
    }
);

fn is_text(kind: &NSPasteboardType) -> bool {
    // SAFETY: AppKit defines this constant.
    kind == unsafe { NSPasteboardTypeString }
}

/// GNU offers the region only to services that send nothing back.
fn sends_only_text(send: Option<&NSPasteboardType>, returned: Option<&NSPasteboardType>) -> bool {
    send.is_some_and(is_text) && returned.is_none()
}

/// GNU `ns_string_to_pasteboard` (`src/nsselect.m:383`).
fn write_text(pasteboard: &NSPasteboard, text: Option<&str>) {
    // SAFETY: AppKit defines this constant.
    let kind = unsafe { NSPasteboardTypeString };
    let types: Vec<&NSPasteboardType> = text.iter().map(|_| kind).collect();
    // SAFETY: the types are pasteboard types and the data follows at once.
    unsafe { pasteboard.declareTypes_owner(&NSArray::from_slice(&types), None) };
    if let Some(text) = text {
        pasteboard.setString_forType(&NSString::from_str(text), kind);
    }
}

/// Free a pasteboard with a unique name, which otherwise lasts until logout.
fn release(pasteboard: &NSPasteboard) {
    // SAFETY: `-[NSPasteboard releaseGlobally]` takes and returns nothing.
    unsafe { msg_send![pasteboard, releaseGlobally] }
}

/// Offers the region of this process to the Services menu.
#[derive(Default)]
pub(crate) struct ServicesMenu {
    primary: Option<PrimaryText>,
}

impl ServicesMenu {
    pub(crate) fn install(&mut self, primary: PrimaryText) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        self.primary = Some(primary);
        // SAFETY: AppKit defines this constant.
        let text = NSArray::from_slice(&[unsafe { NSPasteboardTypeString }]);
        NSApplication::sharedApplication(mtm)
            .registerServicesMenuSendTypes_returnTypes(&text, &text);
    }

    /// Answer for WINDOW. Doing it again has no effect.
    pub(crate) fn attach(&self, window: &dyn winit::window::Window) {
        let (Some(primary), Some(mtm)) = (&self.primary, MainThreadMarker::new()) else {
            return;
        };
        if let Some(view) = crate::window_icon::macos_ns_view(window, mtm) {
            answer_after(&view, primary, mtm);
        }
    }
}

/// Put a [`ServicesResponder`] right after VIEW in the responder chain. It
/// cannot go at the end: `NSWindow` does not pass the question on.
fn answer_after(view: &NSView, primary: &PrimaryText, mtm: MainThreadMarker) {
    // SAFETY: AppKit keeps the next responder of a live view valid.
    let next = unsafe { view.nextResponder() };
    if next
        .as_ref()
        .is_some_and(|next| next.downcast_ref::<ServicesResponder>().is_some())
    {
        return;
    }
    let responder = ServicesResponder::alloc(mtm).set_ivars(primary.clone());
    // SAFETY: the designated `NSResponder` initializer, after the ivars.
    let responder: Retained<ServicesResponder> = unsafe { msg_send![super(responder), init] };
    // The address of this static is the key; its value has no meaning.
    static KEY: u8 = 0;
    // SAFETY: a next responder is not retained, so VIEW owns the new one, as
    // an associated object. The view replaces its link to a previous one
    // before that is released, and AppKit resets the link when VIEW moves.
    unsafe {
        responder.setNextResponder(next.as_deref());
        view.setNextResponder(Some(&responder));
        objc2::ffi::objc_setAssociatedObject(
            std::ptr::from_ref(view).cast_mut().cast(),
            std::ptr::from_ref(&KEY).cast(),
            Retained::as_ptr(&responder).cast_mut().cast(),
            objc2::ffi::OBJC_ASSOCIATION_RETAIN_NONATOMIC,
        );
    }
}

/// Perform SERVICE on TEXT and send its result to the waiting evaluator: GNU
/// `Fns_perform_service` (`src/nsfns.m:2356`).
pub(crate) fn serve(service: &str, text: Option<&str>, reply: &Sender<NsServiceResult>) {
    let result = match MainThreadMarker::new() {
        Some(_) => perform(service, text),
        None => NsServiceResult::Unavailable,
    };
    let _ = reply.send(result);
}

fn perform(service: &str, text: Option<&str>) -> NsServiceResult {
    let pasteboard = NSPasteboard::pasteboardWithUniqueName();
    write_text(&pasteboard, text);
    let performed = NSPerformService(&NSString::from_str(service), Some(&pasteboard));
    let result = if !performed {
        NsServiceResult::Unavailable
    } else if pasteboard.types().is_none_or(|types| types.is_empty()) {
        NsServiceResult::Text(String::new())
    } else {
        // SAFETY: AppKit defines this constant.
        match pasteboard.stringForType(unsafe { NSPasteboardTypeString }) {
            Some(text) => NsServiceResult::Text(text.to_string()),
            None => NsServiceResult::NoText,
        }
    };
    release(&pasteboard);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_services_that_take_text_and_return_nothing_get_the_region() {
        // SAFETY: AppKit defines this constant.
        let text = unsafe { NSPasteboardTypeString };
        let picture = NSString::from_str("public.png");
        assert!(sends_only_text(Some(text), None));
        assert!(!sends_only_text(Some(text), Some(text)));
        assert!(!sends_only_text(Some(&picture), None));
        assert!(!sends_only_text(None, None));
    }

    #[test]
    fn a_service_gets_the_text_or_an_empty_pasteboard() {
        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        // SAFETY: AppKit defines this constant.
        let kind = unsafe { NSPasteboardTypeString };
        write_text(&pasteboard, Some("caf\u{e9}\nline"));
        assert_eq!(
            pasteboard.stringForType(kind).map(|text| text.to_string()),
            Some("caf\u{e9}\nline".to_owned())
        );
        write_text(&pasteboard, None);
        assert!(pasteboard.stringForType(kind).is_none());
        release(&pasteboard);
    }
}
