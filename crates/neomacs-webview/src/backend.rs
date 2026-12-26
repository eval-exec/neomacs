use std::path::Path;

use neomacs_display_protocol::WebViewId;

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
use crate::LoadPhase;
use crate::{
    BrowsingRelationship, FindAction, FocusIntent, HistoryAction, HostWindowId, NavigationTarget,
    ResolvedWebViewPlacement, ScriptRequest, StoragePartition, SyntheticKeyPress, WebContentSize,
    WebViewEvent, WebViewFrame, WebViewGeneration, WebViewInput, WebViewPolicy, ZoomDelta,
};
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
use crate::{WebFindOptions, WebViewModifiers};

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct MissingPrerequisites: u8 {
        const PROFILE = 1 << 0;
        const HOST = 1 << 1;
        const GPU = 1 << 2;
        const RELATED_VIEW = 1 << 3;
        const RUNTIME = 1 << 4;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlatformCreateRequest {
    id: WebViewId,
    generation: WebViewGeneration,
    storage: StoragePartition,
    relationship: BrowsingRelationship,
    size: WebContentSize,
    policy: WebViewPolicy,
    navigation: Option<NavigationTarget>,
}

impl PlatformCreateRequest {
    pub(crate) fn new(
        id: WebViewId,
        generation: WebViewGeneration,
        storage: StoragePartition,
        relationship: BrowsingRelationship,
        size: WebContentSize,
        policy: WebViewPolicy,
        navigation: Option<NavigationTarget>,
    ) -> Self {
        Self {
            id,
            generation,
            storage,
            relationship,
            size,
            policy,
            navigation,
        }
    }

    pub(crate) const fn id(&self) -> WebViewId {
        self.id
    }

    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub(crate) const fn generation(&self) -> WebViewGeneration {
        self.generation
    }

    #[cfg_attr(target_os = "windows", allow(dead_code))]
    pub(crate) const fn size(&self) -> WebContentSize {
        self.size
    }

    pub(crate) const fn navigation(&self) -> Option<&NavigationTarget> {
        self.navigation.as_ref()
    }

    pub(crate) const fn storage(&self) -> &StoragePartition {
        &self.storage
    }

    pub(crate) const fn relationship(&self) -> &BrowsingRelationship {
        &self.relationship
    }

    pub(crate) const fn policy(&self) -> &WebViewPolicy {
        &self.policy
    }
}

// Linux and Windows create asynchronously; macOS currently creates inline.
// Windows may additionally wait for a host placement that supplies the HWND
// required by its composition controller.
#[allow(dead_code)]
pub(crate) enum CreateOutcome<V, C> {
    Ready(V),
    Pending(C),
}

#[derive(Debug)]
// Kept in the platform contract because native engines may complete creation
// asynchronously; the deterministic fake platform exercises stale completion
// handling even when the current native adapters complete inline.
#[allow(dead_code)]
pub(crate) enum BackendEvent<V> {
    CreateFinished {
        id: WebViewId,
        generation: WebViewGeneration,
        result: Result<V, String>,
    },
}

pub(crate) enum PlatformUpdate<'a> {
    ModelSize(WebContentSize),
    Navigation(&'a NavigationTarget),
    History(HistoryAction),
    StopLoading,
    AdjustZoom(ZoomDelta),
    Find(&'a FindAction),
    SetCookieStorageFile(&'a Path),
    SyntheticKeyPress(SyntheticKeyPress),
    EvaluateScript(&'a ScriptRequest),
    Focus(FocusIntent),
}

/// The lifecycle points that every native browser can report without
/// inventing a polling clock.
///
/// A backend may publish finer-grained progress independently, but these
/// milestones give callers deterministic start/finish events even when native
/// wakeups coalesce before the frontend services them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
pub(crate) enum NavigationMilestone {
    Started,
    Redirected,
    Committed,
    Finished,
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
impl NavigationMilestone {
    /// The GNU `load-changed` phase this milestone is delivered as.
    pub(crate) fn phase(self) -> LoadPhase {
        match self {
            Self::Started => LoadPhase::Started,
            Self::Redirected => LoadPhase::Redirected,
            Self::Committed => LoadPhase::Committed,
            Self::Finished => LoadPhase::Finished,
        }
    }

    /// The progress a milestone pins by itself: the two ends of a load.
    /// The middle comes from the browser's own progress property.
    pub(crate) fn progress_marker(self) -> Option<f64> {
        match self {
            Self::Started => Some(0.0),
            Self::Redirected | Self::Committed => None,
            Self::Finished => Some(1.0),
        }
    }

    /// The events a milestone implies with no other progress source.  A
    /// backend that also observes progress must not use this directly:
    /// `crate::load_state::PageLoadState` owns the deduplication then.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn normalized_events(
        self,
        id: WebViewId,
        generation: WebViewGeneration,
    ) -> Vec<WebViewEvent> {
        let mut events = Vec::new();
        if let Some(progress) = self.progress_marker() {
            events.push(WebViewEvent::LoadProgressChanged {
                id,
                generation,
                progress,
            });
        }
        events.push(WebViewEvent::LoadChanged {
            id,
            generation,
            phase: self.phase(),
        });
        if self == Self::Finished {
            events.push(WebViewEvent::LoadFinished {
                id,
                generation,
                navigation: None,
            });
        }
        events
    }
}

// Composited Linux views do not consume native host placement; native-overlay
// adapters on macOS and Windows do.
#[cfg_attr(target_os = "linux", allow(dead_code))]
pub(crate) enum PlatformPresentation<'a> {
    Hidden,
    Visible {
        host: HostWindowId,
        placement: &'a ResolvedWebViewPlacement,
    },
}

/// What registering a native host changed at the platform seam.
///
/// A logical [`HostWindowId`] can survive recreation of the native window
/// behind it.  The system must reapply its current scene after
/// [`HostRegistration::Replaced`], even when redisplay produced no new scene
/// revision; otherwise native-overlay views remain attached to the dead host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
// Native-overlay adapters use every outcome.  Composited/unsupported target
// builds intentionally collapse the host capability and therefore construct
// only a subset.
#[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
pub(crate) enum HostRegistration {
    Added,
    Unchanged,
    Replaced,
    Unavailable,
}

pub(crate) trait Platform {
    type Host;
    type PendingCreate;
    type View;

    fn register_host(&mut self, id: HostWindowId, host: Self::Host) -> HostRegistration;
    fn unregister_host(&mut self, host: HostWindowId);

    fn missing_prerequisites(&self, request: &PlatformCreateRequest) -> MissingPrerequisites;

    fn begin_create(
        &mut self,
        request: PlatformCreateRequest,
    ) -> Result<CreateOutcome<Self::View, Self::PendingCreate>, String>;

    fn drain_events(&mut self) -> Vec<BackendEvent<Self::View>>;

    /// Give a platform-owned pending creation the presentation capability it
    /// needs to finish. Native-overlay platforms such as WebView2 cannot
    /// create their controller until a concrete host window is known.
    fn activate_pending(
        &mut self,
        _generation: WebViewGeneration,
        _pending: &mut Self::PendingCreate,
        _presentation: PlatformPresentation<'_>,
    ) -> Result<Option<Self::View>, String> {
        Ok(None)
    }

    fn service_view(
        &mut self,
        _id: WebViewId,
        _generation: WebViewGeneration,
        _view: &mut Self::View,
    ) -> Vec<WebViewEvent> {
        Vec::new()
    }

    fn take_frame(&mut self, _view: &mut Self::View) -> Option<WebViewFrame> {
        None
    }

    fn has_pending_frame(&self, _view: &Self::View) -> bool {
        false
    }

    /// Native-overlay backends do not export DMA-BUFs. Composited backends
    /// replace their receiving-device capabilities without recreating pages.
    fn set_dma_buf_import_formats(
        &mut self,
        _formats: neomacs_display_protocol::DmaBufImportFormats,
    ) -> Result<(), String> {
        Ok(())
    }

    fn update(
        &mut self,
        _view: &mut Self::View,
        _update: PlatformUpdate<'_>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn input(
        &mut self,
        _generation: WebViewGeneration,
        _view: &mut Self::View,
        _input: WebViewInput,
    ) -> Result<(), String> {
        Ok(())
    }

    fn present(
        &mut self,
        _generation: WebViewGeneration,
        _view: &mut Self::View,
        _presentation: PlatformPresentation<'_>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn close(&mut self, _view: Self::View) {}

    /// Drive native teardown from the owner event loop.
    ///
    /// The first call releases controllers and starts the platform wait.
    /// Later calls poll. `true` means the platform may be dropped. The
    /// default is immediate: only Windows WebView2 has a browser process
    /// whose exit must arrive through the real message pump.
    fn drive_shutdown(&mut self) -> bool {
        true
    }

    /// The instant native teardown completes without another owner event.
    ///
    /// While this is `Some`, the owner event loop blocks on its own events
    /// (woken by the platform when a tracked process exits) and runs again at
    /// this deadline. `None` means no owner wait is pending.
    fn shutdown_deadline(&self) -> Option<std::time::Instant> {
        None
    }
}

/// Build a safe JS snippet invoking `window.find(...)` for native-overlay
/// backends (macOS WKWebView and Windows WebView2) that do not expose
/// WebKitGTK/WPE's `WebKitFindController`.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(crate) fn build_js_window_find(
    query: &str,
    options: WebFindOptions,
    override_backwards: Option<bool>,
) -> String {
    let encoded_query = serde_json::to_string(query).expect("JSON string encoding cannot fail");
    let case_sensitive = !options.contains(WebFindOptions::CASE_INSENSITIVE);
    let backwards =
        override_backwards.unwrap_or_else(|| options.contains(WebFindOptions::BACKWARDS));
    let wrap_around = options.contains(WebFindOptions::WRAP_AROUND);
    format!("window.find({encoded_query}, {case_sensitive}, {backwards}, {wrap_around});")
}

/// Build a safe JS snippet synthesizing a key event and text/editing action
/// on the active DOM element for backends without a direct offscreen key
/// injection API.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(crate) fn build_js_synthetic_key(key: SyntheticKeyPress) -> String {
    let (dom_key, insert_text) = match key.key_value {
        0xff08 => ("Backspace".to_owned(), None),
        0xff09 => ("Tab".to_owned(), Some("\t".to_owned())),
        0xff0d | 0xff8d => ("Enter".to_owned(), Some("\n".to_owned())),
        0xff1b => ("Escape".to_owned(), None),
        0xff50 => ("Home".to_owned(), None),
        0xff51 => ("ArrowLeft".to_owned(), None),
        0xff52 => ("ArrowUp".to_owned(), None),
        0xff53 => ("ArrowRight".to_owned(), None),
        0xff54 => ("ArrowDown".to_owned(), None),
        0xff55 => ("PageUp".to_owned(), None),
        0xff56 => ("PageDown".to_owned(), None),
        0xff57 => ("End".to_owned(), None),
        0xffff => ("Delete".to_owned(), None),
        code => {
            let scalar = if (code & 0x0100_0000) != 0 {
                char::from_u32(code & 0x00ff_ffff)
            } else {
                char::from_u32(code)
            };
            match scalar {
                Some(ch) => {
                    let s = ch.to_string();
                    let text = (key.modifiers.is_empty()
                        || key.modifiers == WebViewModifiers::SHIFT)
                        .then(|| s.clone());
                    (s, text)
                }
                None => ("Unidentified".to_owned(), None),
            }
        }
    };
    let key_json = serde_json::to_string(&dom_key).expect("JSON string encoding cannot fail");
    let text_json = match insert_text {
        Some(text) => serde_json::to_string(&text).expect("JSON string encoding cannot fail"),
        None => "null".to_owned(),
    };
    let ctrl = key.modifiers.contains(WebViewModifiers::CONTROL);
    let shift = key.modifiers.contains(WebViewModifiers::SHIFT);
    let alt = key.modifiers.contains(WebViewModifiers::ALT);
    let meta = key.modifiers.contains(WebViewModifiers::META)
        || key.modifiers.contains(WebViewModifiers::SUPER);
    format!(
        "(function(){{\
var el=document.activeElement||document.body;\
if(!el)return;\
var init={{key:{key_json},ctrlKey:{ctrl},shiftKey:{shift},altKey:{alt},metaKey:{meta},bubbles:true,cancelable:true}};\
var kd=new KeyboardEvent('keydown',init);\
var ok=el.dispatchEvent(kd);\
if(ok){{\
var txt={text_json};\
var editable=(el.tagName==='INPUT'||el.tagName==='TEXTAREA'||el.isContentEditable);\
if(editable&&txt!==null&&!{ctrl}&&!{alt}&&!{meta}){{\
if(el.tagName==='INPUT'||el.tagName==='TEXTAREA'){{\
var s=el.selectionStart??el.value.length,e=el.selectionEnd??el.value.length;\
el.value=el.value.slice(0,s)+txt+el.value.slice(e);\
el.selectionStart=el.selectionEnd=s+txt.length;\
el.dispatchEvent(new Event('input',{{bubbles:true}}));\
}}else{{document.execCommand('insertText',false,txt);}}\
}}else if(editable&&{key_json}==='Backspace'){{\
if(el.tagName==='INPUT'||el.tagName==='TEXTAREA'){{\
var s=el.selectionStart??0,e=el.selectionEnd??0;\
if(s===e&&s>0)s--;\
el.value=el.value.slice(0,s)+el.value.slice(e);\
el.selectionStart=el.selectionEnd=s;\
el.dispatchEvent(new Event('input',{{bubbles:true}}));\
}}else{{document.execCommand('delete',false,null);}}\
}}\
}}\
el.dispatchEvent(new KeyboardEvent('keyup',init));\
}})();"
    )
}
