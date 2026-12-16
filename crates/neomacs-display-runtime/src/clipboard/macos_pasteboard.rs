//! Native macOS `NSPasteboard` selection backend.
//!
//! GNU `src/nsselect.m` maps CLIPBOARD to the general pasteboard, PRIMARY and
//! SECONDARY to the legacy `Selection`/`Secondary` pasteboards, and named
//! selections to a pasteboard with the selection's symbol name. Target names
//! map onto modern pasteboard UTIs (`public.png`, `public.rtf`, ...); unknown
//! MIME targets use their own spelling, which AppKit accepts as a pasteboard
//! type. Text is written as `public.utf8-plain-text` from the producer's
//! decoded text. Static offers write their snapshot immediately; offers flagged
//! for request-time conversion declare an `NSPasteboardTypeOwner` that asks
//! Lisp for the current value when AppKit requests the data.

use super::{SelectionRefreshClient, transport_error};
use crate::thread_comm::ClipboardSelection;
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionBytes, SelectionCapability, SelectionData,
    SelectionError, SelectionExistence, SelectionName, SelectionOfferData, SelectionOperation,
    SelectionOwner, SelectionReply, SelectionRequest, SelectionTarget, SelectionValue, TargetList,
};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send};
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeOwner};
use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSString};
use std::collections::HashMap;
use std::sync::Arc;

const PUBLIC_UTF8_TEXT: &str = "public.utf8-plain-text";
const PUBLIC_UTF16_TEXT: &str = "public.utf16-plain-text";
const PUBLIC_TABULAR_TEXT: &str = "public.tabular-text";
const PUBLIC_URL: &str = "public.url";
const PUBLIC_FILE_URL: &str = "public.file-url";
const PUBLIC_PNG: &str = "public.png";
const PUBLIC_TIFF: &str = "public.tiff";
const PUBLIC_HTML: &str = "public.html";
const PUBLIC_RTF: &str = "public.rtf";
const PUBLIC_RTFD: &str = "com.apple.flat-rtfd";
const PUBLIC_PDF: &str = "com.adobe.pdf";
const MULTIPLE_TEXT: &str = "public.multiple-text-selection";

struct PasteboardOwnerIvars {
    selection: SelectionName,
    refresh: SelectionRefreshClient,
    offer: Arc<SelectionOfferData>,
}

define_class!(
    // SAFETY: NSObject is the required superclass for an NSPasteboardTypeOwner;
    // ivars hold only Send + Sync Rust state and no Lisp values.
    #[unsafe(super(NSObject))]
    #[ivars = PasteboardOwnerIvars]
    #[name = "NeomacsPasteboardOwner"]
    struct PasteboardOwner;

    // SAFETY: NSObject implements NSObjectProtocol.
    unsafe impl NSObjectProtocol for PasteboardOwner {}

    // SAFETY: pasteboard:provideDataForType: matches AppKit's
    // NSPasteboardTypeOwner protocol; the callback reconverts the owned offer
    // and writes the requested pasteboard type.
    unsafe impl NSPasteboardTypeOwner for PasteboardOwner {
        #[unsafe(method(pasteboard:provideDataForType:))]
        fn provide_data_for_type(&self, pasteboard: &NSPasteboard, kind: &NSString) {
            provide_pasteboard_data(self.ivars(), pasteboard, kind);
        }
    }
);

impl PasteboardOwner {
    fn new(
        selection: SelectionName,
        refresh: SelectionRefreshClient,
        offer: Arc<SelectionOfferData>,
    ) -> Retained<Self> {
        let this = Self::alloc().set_ivars(PasteboardOwnerIvars {
            selection,
            refresh,
            offer,
        });
        // SAFETY: NSObject's designated initializer after ivars are installed.
        unsafe { msg_send![super(this), init] }
    }
}

fn provide_pasteboard_data(
    state: &PasteboardOwnerIvars,
    pasteboard: &NSPasteboard,
    kind: &NSString,
) {
    let offer = if state.offer.request_time() {
        match state
            .refresh
            .refresh(&state.selection, state.offer.generation())
        {
            Some(refreshed) => refreshed,
            None => return,
        }
    } else {
        Arc::clone(&state.offer)
    };
    let type_name = kind.to_string();
    if type_name == PUBLIC_UTF8_TEXT {
        if let Some(text) = offer_text_payload(&offer) {
            let value = NSString::from_str(&text);
            let uti = NSString::from_str(PUBLIC_UTF8_TEXT);
            let _ = pasteboard.setString_forType(&value, &uti);
        }
        return;
    }
    let Some(bytes) = offer.entries().iter().find_map(|entry| {
        if write_type_for_target(entry.advertised().as_str()).as_deref() != Some(type_name.as_str())
        {
            return None;
        }
        let SelectionData::Bytes(bytes) = entry.data() else {
            return None;
        };
        Some(bytes.as_slice().to_vec())
    }) else {
        return;
    };
    let uti = NSString::from_str(&type_name);
    let data = NSData::with_bytes(&bytes);
    let _ = pasteboard.setData_forType(Some(&data), &uti);
}

struct WrittenClipboardClaim {
    change_count: isize,
    generation: neomacs_display_protocol::SelectionGeneration,
}

pub(crate) struct MacosPasteboardClipboard {
    refresh: SelectionRefreshClient,
    written: HashMap<SelectionName, WrittenClipboardClaim>,
    owners: HashMap<SelectionName, Retained<PasteboardOwner>>,
}

impl MacosPasteboardClipboard {
    pub(crate) fn new(refresh: SelectionRefreshClient) -> Result<Self, String> {
        Ok(Self {
            refresh,
            written: HashMap::new(),
            owners: HashMap::new(),
        })
    }

    fn pasteboard_for(
        selection: &SelectionName,
        operation: SelectionOperation,
    ) -> Result<Retained<NSPasteboard>, SelectionError> {
        if selection.is_clipboard() {
            // SAFETY: generalPasteboard may return NULL under launchd/daemon
            // sessions; decoding it as Option avoids objc2's non-null panic.
            let pasteboard: Option<Retained<NSPasteboard>> =
                unsafe { msg_send![NSPasteboard::class(), generalPasteboard] };
            return pasteboard.ok_or_else(|| {
                transport_error(operation, "NSPasteboard general pasteboard is unavailable")
            });
        }
        let name = if selection.is_primary() {
            "Selection"
        } else if selection.is_secondary() {
            "Secondary"
        } else {
            selection.symbol_name()
        };
        let name = NSString::from_str(name);
        // SAFETY: pasteboardWithName: returns a named pasteboard or nil when
        // AppKit rejects the name; decode nil as an error instead of panicking.
        let pasteboard: Option<Retained<NSPasteboard>> =
            unsafe { msg_send![NSPasteboard::class(), pasteboardWithName: &*name] };
        pasteboard.ok_or_else(|| {
            transport_error(operation, "NSPasteboard named pasteboard is unavailable")
        })
    }

    fn available_types(pasteboard: &NSPasteboard) -> Vec<String> {
        pasteboard
            .types()
            .map(|types| types.to_vec().iter().map(|name| name.to_string()).collect())
            .unwrap_or_default()
    }

    fn is_own_pasteboard(&self, selection: &SelectionName, pasteboard: &NSPasteboard) -> bool {
        self.written
            .get(selection)
            .is_some_and(|claim| claim.change_count == pasteboard.changeCount())
    }

    /// Detect a foreign copy on a later query and report the exact claim that
    /// was displaced with its ownership generation.
    fn report_foreign_change_if_needed(
        &mut self,
        selection: &SelectionName,
        pasteboard: &NSPasteboard,
    ) {
        let displaced = self
            .written
            .get(selection)
            .is_some_and(|claim| claim.change_count != pasteboard.changeCount());
        if displaced && let Some(claim) = self.written.remove(selection) {
            self.owners.remove(selection);
            self.refresh.notify_lost(selection, claim.generation);
        }
    }

    fn find_available_type(available: &[String], target: &str) -> Option<String> {
        for candidate in candidate_types(target) {
            if available.iter().any(|name| name == &candidate) {
                return Some(candidate);
            }
        }
        if available.iter().any(|name| name == target) {
            return Some(target.to_owned());
        }
        None
    }

    fn write(
        &mut self,
        selection: &SelectionName,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        let pasteboard = Self::pasteboard_for(selection, SelectionOperation::Set)?;
        let text = offer_text_payload(offer);
        let mut binary: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in offer.entries() {
            let target = entry.advertised().as_str();
            if is_text_target(target) {
                continue;
            }
            let SelectionData::Bytes(bytes) = entry.data() else {
                continue;
            };
            let Some(uti) = write_type_for_target(target) else {
                continue;
            };
            if !binary.iter().any(|(existing, _)| existing == &uti) {
                binary.push((uti, bytes.as_slice().to_vec()));
            }
        }
        if text.is_none() && binary.is_empty() {
            return Err(SelectionError::Unsupported(
                SelectionCapability::BinaryTargets,
            ));
        }

        let mut type_names = Vec::new();
        if text.is_some() {
            type_names.push(PUBLIC_UTF8_TEXT.to_owned());
        }
        for (uti, _) in &binary {
            if !type_names.iter().any(|existing| existing == uti) {
                type_names.push(uti.clone());
            }
        }
        if type_names.is_empty() {
            return Err(SelectionError::Unsupported(
                SelectionCapability::BinaryTargets,
            ));
        }
        let owned_types: Vec<Retained<NSString>> = type_names
            .iter()
            .map(|name| NSString::from_str(name))
            .collect();
        let type_refs: Vec<&NSString> = owned_types.iter().map(|name| name.as_ref()).collect();
        let type_array = NSArray::from_slice(&type_refs);

        if offer.request_time() {
            let owner = PasteboardOwner::new(
                selection.clone(),
                self.refresh.clone(),
                Arc::new(offer.clone()),
            );
            let owner_object: &AnyObject = &owner;
            // SAFETY: `type_array` contains NSString types and `owner` is
            // retained in `self.owners` for as long as this pasteboard owner
            // may be asked to provide data.
            let declared_count =
                unsafe { pasteboard.declareTypes_owner(&type_array, Some(owner_object)) };
            self.owners.insert(selection.clone(), owner);
            self.written.insert(
                selection.clone(),
                WrittenClipboardClaim {
                    change_count: declared_count,
                    generation: offer.generation(),
                },
            );
            return Ok(());
        }

        // SAFETY: `type_array` contains NSString types; nil owner means the
        // data is supplied immediately by the setters below.
        let declared_count = unsafe { pasteboard.declareTypes_owner(&type_array, None) };
        if let Some(text) = text {
            let value = NSString::from_str(&text);
            let uti = NSString::from_str(PUBLIC_UTF8_TEXT);
            if !pasteboard.setString_forType(&value, &uti) {
                return Err(transport_error(
                    SelectionOperation::Set,
                    "NSPasteboard rejected text data",
                ));
            }
        }
        for (uti, bytes) in binary {
            let uti_ns = NSString::from_str(&uti);
            let data = NSData::with_bytes(&bytes);
            if !pasteboard.setData_forType(Some(&data), &uti_ns) {
                return Err(transport_error(
                    SelectionOperation::Set,
                    format!("NSPasteboard rejected {uti} data"),
                ));
            }
        }
        self.owners.remove(selection);
        self.written.insert(
            selection.clone(),
            WrittenClipboardClaim {
                change_count: declared_count,
                generation: offer.generation(),
            },
        );
        Ok(())
    }
}

fn is_text_target(target: &str) -> bool {
    matches!(
        target,
        "STRING"
            | "TEXT"
            | "UTF8_STRING"
            | "COMPOUND_TEXT"
            | "C_STRING"
            | "text/plain"
            | "text/plain;charset=utf-8"
    )
}

fn offer_text_payload(offer: &SelectionOfferData) -> Option<String> {
    let has_utf8_text_target = offer.entries().iter().any(|entry| {
        matches!(
            entry.advertised().known(),
            Some(
                KnownTarget::String
                    | KnownTarget::Utf8String
                    | KnownTarget::Text
                    | KnownTarget::TextPlain
                    | KnownTarget::TextPlainUtf8
            )
        )
    });
    let has_c_string_target = offer
        .entries()
        .iter()
        .any(|entry| matches!(entry.advertised().known(), Some(KnownTarget::CString)));
    if has_utf8_text_target {
        return offer.text_payload();
    }
    // C_STRING wire bytes are not UTF-8; accept only producer-supplied
    // decoded text rather than interpreting the raw bytes.
    if has_c_string_target {
        return offer.decoded_text().map(str::to_owned);
    }
    None
}

fn candidate_types(target: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |name: &str| {
        if !out.iter().any(|existing: &String| existing == name) {
            out.push(name.to_owned());
        }
    };
    match target {
        "STRING"
        | "TEXT"
        | "UTF8_STRING"
        | "COMPOUND_TEXT"
        | "C_STRING"
        | "text/plain"
        | "text/plain;charset=utf-8" => {
            push(PUBLIC_UTF8_TEXT);
            push(PUBLIC_UTF16_TEXT);
            push(PUBLIC_TABULAR_TEXT);
            push(PUBLIC_URL);
            push(PUBLIC_FILE_URL);
            push(MULTIPLE_TEXT);
        }
        "image/png" => push(PUBLIC_PNG),
        "image/tiff" => push(PUBLIC_TIFF),
        "text/html" => push(PUBLIC_HTML),
        "application/pdf" => push(PUBLIC_PDF),
        "application/rtf" => push(PUBLIC_RTF),
        "application/rtfd" => push(PUBLIC_RTFD),
        "text/uri-list" | "FILE_NAME" => {
            push(PUBLIC_FILE_URL);
            push(PUBLIC_URL);
        }
        _ => {}
    }
    if target.contains('/') && !out.iter().any(|existing| existing == target) {
        out.push(target.to_owned());
    }
    out
}

fn write_type_for_target(target: &str) -> Option<String> {
    match target {
        "image/png" => Some(PUBLIC_PNG.to_owned()),
        "image/tiff" => Some(PUBLIC_TIFF.to_owned()),
        "text/html" => Some(PUBLIC_HTML.to_owned()),
        "application/pdf" => Some(PUBLIC_PDF.to_owned()),
        "application/rtf" => Some(PUBLIC_RTF.to_owned()),
        "application/rtfd" => Some(PUBLIC_RTFD.to_owned()),
        "text/uri-list" | "FILE_NAME" => Some(PUBLIC_FILE_URL.to_owned()),
        _ if target.contains('/') => Some(target.to_owned()),
        _ => None,
    }
}

fn target_for_pasteboard_type(pasteboard_type: &str) -> String {
    match pasteboard_type {
        PUBLIC_UTF8_TEXT | PUBLIC_UTF16_TEXT | "NSStringPboardType" => "STRING".to_owned(),
        PUBLIC_TABULAR_TEXT | PUBLIC_URL | MULTIPLE_TEXT => "text/plain".to_owned(),
        PUBLIC_FILE_URL => "text/uri-list".to_owned(),
        PUBLIC_PNG => "image/png".to_owned(),
        PUBLIC_TIFF => "image/tiff".to_owned(),
        PUBLIC_HTML => "text/html".to_owned(),
        PUBLIC_PDF => "application/pdf".to_owned(),
        PUBLIC_RTF => "application/rtf".to_owned(),
        PUBLIC_RTFD => "application/rtfd".to_owned(),
        other => other.to_owned(),
    }
}

impl super::ClipboardBackend for MacosPasteboardClipboard {
    fn set(
        &mut self,
        selection: &ClipboardSelection,
        offer: &SelectionOfferData,
    ) -> Result<(), SelectionError> {
        self.write(selection, offer)
    }

    fn clear(&mut self, selection: &ClipboardSelection) -> Result<(), SelectionError> {
        let pasteboard = Self::pasteboard_for(selection, SelectionOperation::Clear)?;
        self.report_foreign_change_if_needed(selection, &pasteboard);
        // AppKit has no compare-and-clear primitive; relinquishing our local
        // claim without calling clearContents avoids erasing a peer copy that
        // raced the ownership check.
        self.written.remove(selection);
        self.owners.remove(selection);
        Ok(())
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        let pasteboard = Self::pasteboard_for(selection, SelectionOperation::Get)?;
        self.report_foreign_change_if_needed(selection, &pasteboard);
        let available = Self::available_types(&pasteboard);
        match request {
            SelectionRequest::Timestamp => {
                return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
            }
            SelectionRequest::Targets => {
                let mut targets = vec![SelectionTarget::from_known(KnownTarget::Targets)];
                for type_name in &available {
                    let target_name = target_for_pasteboard_type(type_name);
                    if let Ok(target) = SelectionTarget::new(&target_name) {
                        targets.push(target);
                    }
                }
                return Ok(SelectionReply::Targets(TargetList::new(targets)));
            }
            SelectionRequest::Target(target) => {
                let target_name = target.as_str();
                let Some(type_name) = Self::find_available_type(&available, target_name) else {
                    return Ok(SelectionReply::Absent(if available.is_empty() {
                        SelectionAbsence::NoSelection
                    } else {
                        SelectionAbsence::TargetUnavailable
                    }));
                };
                let type_ns = NSString::from_str(&type_name);
                if is_text_target(target_name) {
                    if let Some(string) = pasteboard.stringForType(&type_ns) {
                        return Ok(SelectionReply::Data(SelectionValue::Decoded(
                            string.to_string(),
                        )));
                    }
                    if let Some(data) = pasteboard.dataForType(&type_ns) {
                        return Ok(SelectionReply::Data(SelectionValue::Decoded(
                            String::from_utf8_lossy(&data.to_vec()).into_owned(),
                        )));
                    }
                    return Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable));
                }
                if let Some(data) = pasteboard.dataForType(&type_ns) {
                    return Ok(SelectionReply::Data(SelectionValue::Data(
                        SelectionData::Bytes(SelectionBytes::from_vec(data.to_vec())),
                    )));
                }
                if let Some(string) = pasteboard.stringForType(&type_ns) {
                    return Ok(SelectionReply::Data(SelectionValue::Decoded(
                        string.to_string(),
                    )));
                }
                Ok(SelectionReply::Absent(SelectionAbsence::TargetUnavailable))
            }
        }
    }

    fn existence(
        &mut self,
        selection: &ClipboardSelection,
    ) -> Result<SelectionExistence, SelectionError> {
        let pasteboard = Self::pasteboard_for(selection, SelectionOperation::Exists)?;
        self.report_foreign_change_if_needed(selection, &pasteboard);
        Ok(if Self::available_types(&pasteboard).is_empty() {
            SelectionExistence::Absent
        } else {
            SelectionExistence::Present
        })
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        let pasteboard = Self::pasteboard_for(selection, SelectionOperation::Owner)?;
        self.report_foreign_change_if_needed(selection, &pasteboard);
        if self.is_own_pasteboard(selection, &pasteboard) {
            Ok(SelectionOwner::ThisProcess)
        } else if Self::available_types(&pasteboard).is_empty() {
            Ok(SelectionOwner::None)
        } else {
            Ok(SelectionOwner::OtherProcess)
        }
    }
}
