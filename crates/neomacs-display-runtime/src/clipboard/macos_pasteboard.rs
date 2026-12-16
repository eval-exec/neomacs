//! Native macOS `NSPasteboard` selection backend.
//!
//! GNU `src/nsselect.m` maps CLIPBOARD to the general pasteboard, PRIMARY and
//! SECONDARY to the legacy `Selection`/`Secondary` pasteboards, and named
//! selections to a pasteboard with the selection's symbol name. Target names
//! map onto modern pasteboard UTIs (`public.png`, `public.rtf`, ...); unknown
//! MIME targets use their own spelling, which AppKit accepts as a pasteboard
//! type. Text is written as `public.utf8-plain-text` from the producer's
//! decoded text.

use super::transport_error;
use crate::thread_comm::ClipboardSelection;
use neomacs_display_protocol::{
    KnownTarget, SelectionAbsence, SelectionBytes, SelectionCapability, SelectionData,
    SelectionError, SelectionExistence, SelectionName, SelectionOfferData, SelectionOperation,
    SelectionOwner, SelectionReply, SelectionRequest, SelectionTarget, SelectionValue, TargetList,
};
use objc2::rc::Retained;
use objc2_app_kit::NSPasteboard;
use objc2_foundation::{NSArray, NSData, NSString};
use std::collections::HashMap;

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

pub(crate) struct MacosPasteboardClipboard {
    written: HashMap<SelectionName, isize>,
}

impl MacosPasteboardClipboard {
    pub(crate) fn new() -> Result<Self, String> {
        Ok(Self {
            written: HashMap::new(),
        })
    }

    fn pasteboard_for(selection: &SelectionName) -> Retained<NSPasteboard> {
        if selection.is_clipboard() {
            return NSPasteboard::generalPasteboard();
        }
        let name = if selection.is_primary() {
            "Selection"
        } else if selection.is_secondary() {
            "Secondary"
        } else {
            selection.symbol_name()
        };
        NSPasteboard::pasteboardWithName(&NSString::from_str(name))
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
            .is_some_and(|count| *count == pasteboard.changeCount())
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
        let pasteboard = Self::pasteboard_for(selection);
        let mut text = offer.text_payload();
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
        if text.is_some()
            && !offer.entries().iter().any(|entry| {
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
            })
        {
            // Keep producer text only when the offer actually advertises a
            // text target; a binary-only offer must not silently become text.
            text = None;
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
        // SAFETY: `NSPasteboard` accepts a nil owner for data-provided types;
        // every type in `type_array` is an NSString and every value is stored
        // immediately below before the object is returned.
        unsafe {
            pasteboard.declareTypes_owner(&type_array, None);
        }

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
        self.written
            .insert(selection.clone(), pasteboard.changeCount());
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
        let pasteboard = Self::pasteboard_for(selection);
        if self.is_own_pasteboard(selection, &pasteboard) {
            pasteboard.clearContents();
        }
        self.written.remove(selection);
        Ok(())
    }

    fn get(
        &mut self,
        selection: &ClipboardSelection,
        request: &SelectionRequest,
    ) -> Result<SelectionReply, SelectionError> {
        let pasteboard = Self::pasteboard_for(selection);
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
        let pasteboard = Self::pasteboard_for(selection);
        Ok(if Self::available_types(&pasteboard).is_empty() {
            SelectionExistence::Absent
        } else {
            SelectionExistence::Present
        })
    }

    fn owner(&mut self, selection: &ClipboardSelection) -> Result<SelectionOwner, SelectionError> {
        let pasteboard = Self::pasteboard_for(selection);
        if self.is_own_pasteboard(selection, &pasteboard) {
            Ok(SelectionOwner::ThisProcess)
        } else if Self::available_types(&pasteboard).is_empty() {
            Ok(SelectionOwner::None)
        } else {
            Ok(SelectionOwner::OtherProcess)
        }
    }
}
