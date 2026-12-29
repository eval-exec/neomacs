//! AppleScript execution for `ns-do-applescript` (GNU `src/nsfns.m:2384-2441`).

use crossbeam_channel::Sender;
use neomacs_display_protocol::NsAppleScriptValue;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleScript, NSString};

/// An Apple event descriptor type, `DescType` in `AEDataModel.h`.
const fn descriptor_type(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

const NULL_EVENT: u32 = descriptor_type(b"null");
const UTF8_TEXT: u32 = descriptor_type(b"utf8");
const UTF16_EXTERNAL_TEXT: u32 = descriptor_type(b"ut16");
const UNICODE_TEXT: u32 = descriptor_type(b"utxt");
const C_STRING: u32 = descriptor_type(b"cstr");

/// Run SOURCE and send its result to the waiting evaluator.
pub(crate) fn serve(source: &str, reply: &Sender<Option<NsAppleScriptValue>>) {
    let result = MainThreadMarker::new().and_then(|mtm| run(source, mtm));
    let _ = reply.send(result);
}

/// Compile and run SOURCE. `None` means that it failed to compile or run.
///
/// `NSAppleScript` works only on the main thread. It serves the run loop while
/// it waits for other applications.
fn run(source: &str, _mtm: MainThreadMarker) -> Option<NsAppleScriptValue> {
    autoreleasepool(|_| {
        let script: Allocated<NSAppleScript> = NSAppleScript::alloc();
        let script = NSAppleScript::initWithSource(script, &NSString::from_str(source))?;
        // The generated binding declares a non-null result, but a failing
        // script returns nil.
        // SAFETY: the receiver is a live `NSAppleScript` on the main thread,
        // and AppKit accepts NULL for the error dictionary.
        let result: Option<Retained<NSAppleEventDescriptor>> = unsafe {
            msg_send![
                &script,
                executeAndReturnError: std::ptr::null_mut::<*mut objc2::runtime::AnyObject>()
            ]
        };
        result.map(|result| value(&result))
    })
}

fn value(result: &NSAppleEventDescriptor) -> NsAppleScriptValue {
    // SAFETY: `descriptorType` takes no argument and returns a `DescType`.
    let result_type: u32 = unsafe { msg_send![result, descriptorType] };
    if result_type == NULL_EVENT {
        return NsAppleScriptValue::Nothing;
    }
    // SAFETY: `coerceToDescriptorType:` takes a `DescType` and returns an
    // autoreleased descriptor, or nil when there is no such coercion.
    let text: Option<Retained<NSAppleEventDescriptor>> =
        unsafe { msg_send![result, coerceToDescriptorType: UTF8_TEXT] };
    let Some(text) = text else {
        return NsAppleScriptValue::Other;
    };
    match result_type {
        UNICODE_TEXT | UTF16_EXTERNAL_TEXT | UTF8_TEXT | C_STRING => NsAppleScriptValue::Text(
            text.stringValue()
                .map(|text| text.to_string())
                .unwrap_or_default(),
        ),
        _ => NsAppleScriptValue::Number(text.int32Value()),
    }
}
