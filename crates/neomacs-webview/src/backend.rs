use std::path::Path;

use neomacs_display_protocol::WebViewId;

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
use crate::LoadPhase;
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
use crate::WebFindOptions;
#[cfg(any(test, target_os = "windows"))]
use crate::WebViewModifiers;
use crate::{
    BrowsingRelationship, FindAction, FocusIntent, HistoryAction, HostWindowId, NavigationTarget,
    ResolvedWebViewPlacement, ScriptRequest, StoragePartition, SyntheticKeyPress, WebContentSize,
    WebViewEvent, WebViewFrame, WebViewGeneration, WebViewInput, WebViewPolicy, ZoomDelta,
};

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

/// Classification of a committed navigation observed by [`SessionHistoryTracker`].
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NavigationCommitKind {
    /// A brand-new navigation (link click, `goto-uri`, form submission).
    NewDocument,
    /// A back/forward history traversal (host `GoBack`/`GoForward`/`history.go`
    /// or page-initiated `history.back()`/`history.forward()`).
    BackOrForward,
    /// A reload of the current history entry.
    Reload,
}

/// Native back/forward boundary hints observed from the browser after a
/// navigation commits, used to disambiguate repeated URLs on page-initiated
/// history traversals when the platform has no native history-list API.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HistoryBounds {
    pub(crate) can_go_back: Option<bool>,
    pub(crate) can_go_forward: Option<bool>,
}

/// Track linear session history for backends (such as Windows WebView2) that
/// expose navigation/title callbacks and `GoBack`/`GoForward`/`history.go`
/// without a native back-forward list inspection API.
#[cfg(any(test, target_os = "windows"))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionHistoryTracker {
    entries: Vec<crate::WebHistoryItem>,
    cursor: Option<usize>,
    pending_relative: Option<isize>,
}

#[cfg(any(test, target_os = "windows"))]
impl SessionHistoryTracker {
    /// Record that the backend initiated a relative history jump (`-1` back,
    /// `+1` forward, or `window.history.go(offset)`).
    pub(crate) fn record_relative_navigation(&mut self, offset: isize) {
        if offset == 0 {
            self.pending_relative = None;
            return;
        }
        let valid = self
            .cursor
            .and_then(|cur| cur.checked_add_signed(offset))
            .is_some_and(|target| target < self.entries.len());
        self.pending_relative = valid.then_some(offset);
    }

    /// Clear any unconsumed host-initiated relative traversal (called when a
    /// navigation is stopped or superseded by an explicit new navigation).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn clear_pending_relative(&mut self) {
        self.pending_relative = None;
    }

    /// Update the tracker when the view commits a navigation to `(uri, title)`.
    pub(crate) fn record_navigation_commit(
        &mut self,
        uri: String,
        title: String,
        kind: NavigationCommitKind,
        bounds: HistoryBounds,
    ) {
        if uri.is_empty() {
            return;
        }
        let pending = self.pending_relative.take();
        match kind {
            NavigationCommitKind::Reload => {
                if let Some(cur) = self.cursor {
                    self.entries[cur].uri = uri;
                    if !title.is_empty() {
                        self.entries[cur].title = title;
                    }
                    return;
                }
            }
            NavigationCommitKind::BackOrForward => {
                if let Some(delta) = pending
                    && let Some(cur) = self.cursor
                    && let Some(target) = cur.checked_add_signed(delta)
                    && target < self.entries.len()
                {
                    self.cursor = Some(target);
                    self.entries[target].uri = uri;
                    if !title.is_empty() {
                        self.entries[target].title = title;
                    }
                    return;
                }
                if let Some(cur) = self.cursor {
                    let target = if bounds.can_go_back == Some(false)
                        && self.entries.first().is_some_and(|item| item.uri == uri)
                    {
                        Some(0)
                    } else if bounds.can_go_forward == Some(false)
                        && self.entries.last().is_some_and(|item| item.uri == uri)
                    {
                        Some(self.entries.len() - 1)
                    } else {
                        let back_match =
                            self.entries[..cur].iter().rposition(|item| item.uri == uri);
                        let forward_match = self.entries[cur + 1..]
                            .iter()
                            .position(|item| item.uri == uri)
                            .map(|offset| cur + 1 + offset);
                        match (back_match, forward_match) {
                            (Some(b), Some(f)) => {
                                if cur - b <= f - cur {
                                    Some(b)
                                } else {
                                    Some(f)
                                }
                            }
                            (Some(b), None) => Some(b),
                            (None, Some(f)) => Some(f),
                            (None, None) => None,
                        }
                    };
                    if let Some(target) = target {
                        self.cursor = Some(target);
                        if !title.is_empty() {
                            self.entries[target].title = title;
                        }
                        return;
                    }
                }
            }
            NavigationCommitKind::NewDocument => {}
        }
        if let Some(cur) = self.cursor {
            if self.entries[cur].uri == uri {
                if !title.is_empty() {
                    self.entries[cur].title = title;
                }
                return;
            }
            self.entries.truncate(cur + 1);
        }
        self.entries.push(crate::WebHistoryItem { title, uri });
        self.cursor = Some(self.entries.len() - 1);
    }

    /// Update the title of the current history item, if any.
    pub(crate) fn record_title_change(&mut self, title: String) {
        if let Some(cur) = self.cursor
            && let Some(entry) = self.entries.get_mut(cur)
        {
            entry.title = title;
        }
    }

    /// Build a GNU-ordered back/current/forward snapshot (`back[0]` is `-1`,
    /// `forward[0]` is `+1`).
    #[must_use]
    pub(crate) fn snapshot(&self) -> crate::WebHistorySnapshot {
        let Some(cur) = self.cursor else {
            return crate::WebHistorySnapshot::default();
        };
        let Some(current) = self.entries.get(cur).cloned() else {
            return crate::WebHistorySnapshot::default();
        };
        let back = self.entries[..cur].iter().rev().cloned().collect();
        let forward = self.entries[cur + 1..].to_vec();
        crate::WebHistorySnapshot {
            back,
            current: Some(current),
            forward,
        }
    }
}

/// Build a safe JS snippet synthesizing a key event and text/editing/caret
/// navigation action on the active DOM element for backends without a direct
/// offscreen key injection API.
#[cfg(any(test, target_os = "windows"))]
pub(crate) fn build_js_synthetic_key(key: SyntheticKeyPress) -> String {
    let (dom_key, insert_text) = match key.key_value {
        0xff08 => ("Backspace".to_owned(), None),
        0xff09 => ("Tab".to_owned(), None),
        0xff0b => ("Clear".to_owned(), None),
        0xff0d | 0xff8d => ("Enter".to_owned(), None),
        0xff13 => ("Pause".to_owned(), None),
        0xff14 => ("ScrollLock".to_owned(), None),
        0xff15 => ("PrintScreen".to_owned(), None),
        0xff1b => ("Escape".to_owned(), None),
        0xff50 | 0xff95 => ("Home".to_owned(), None),
        0xff51 | 0xff96 => ("ArrowLeft".to_owned(), None),
        0xff52 | 0xff97 => ("ArrowUp".to_owned(), None),
        0xff53 | 0xff98 => ("ArrowRight".to_owned(), None),
        0xff54 | 0xff99 => ("ArrowDown".to_owned(), None),
        0xff55 | 0xff9a => ("PageUp".to_owned(), None),
        0xff56 | 0xff9b => ("PageDown".to_owned(), None),
        0xff57 | 0xff9c => ("End".to_owned(), None),
        0xff58 | 0xff9d => ("Clear".to_owned(), None),
        0xff60 => ("Select".to_owned(), None),
        0xff61 => ("PrintScreen".to_owned(), None),
        0xff62 => ("Execute".to_owned(), None),
        0xff63 | 0xff9e => ("Insert".to_owned(), None),
        0xff65 => ("Undo".to_owned(), None),
        0xff66 => ("Redo".to_owned(), None),
        0xff67 => ("ContextMenu".to_owned(), None),
        0xff68 => ("Find".to_owned(), None),
        0xff69 => ("Cancel".to_owned(), None),
        0xff6a => ("Help".to_owned(), None),
        0xff6b => ("Pause".to_owned(), None),
        0xff7f => ("NumLock".to_owned(), None),
        0xff80 => (" ".to_owned(), Some(" ".to_owned())),
        0xff89 => ("Tab".to_owned(), None),
        0xff91..=0xff94 => (format!("F{}", key.key_value - 0xff90), None),
        0xff9f | 0xffff => ("Delete".to_owned(), None),
        0xffaa => ("*".to_owned(), Some("*".to_owned())),
        0xffab => ("+".to_owned(), Some("+".to_owned())),
        0xffac => (",".to_owned(), Some(",".to_owned())),
        0xffad => ("-".to_owned(), Some("-".to_owned())),
        0xffae => (".".to_owned(), Some(".".to_owned())),
        0xffaf => ("/".to_owned(), Some("/".to_owned())),
        0xffb0..=0xffb9 => {
            let digit = ((key.key_value - 0xffb0) as u8 + b'0') as char;
            let s = digit.to_string();
            (s.clone(), Some(s))
        }
        0xffbd => ("=".to_owned(), Some("=".to_owned())),
        0xffbe..=0xffe0 => (format!("F{}", key.key_value - 0xffbd), None),
        // Any other X11 non-character keysym (0xff00..=0xffff) must not fall
        // through to Unicode text insertion.
        0xff00..=0xffff => ("Unidentified".to_owned(), None),
        code => {
            let scalar = if (code & 0x0100_0000) != 0 {
                char::from_u32(code & 0x00ff_ffff)
            } else if code <= 0x00ff {
                char::from_u32(code)
            } else {
                None
            };
            match scalar {
                Some(ch) if !ch.is_control() => {
                    let s = ch.to_string();
                    let text = (key.modifiers.is_empty()
                        || key.modifiers == WebViewModifiers::SHIFT)
                        .then(|| s.clone());
                    (s, text)
                }
                _ => ("Unidentified".to_owned(), None),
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
var k={key_json},sh={shift},ct={ctrl},al={alt},mt={meta};\
var init={{key:k,ctrlKey:ct,shiftKey:sh,altKey:al,metaKey:mt,bubbles:true,cancelable:true}};\
var kd=new KeyboardEvent('keydown',init);\
var ok=el.dispatchEvent(kd);\
if(ok){{\
var txt={text_json};\
var isInput=(el.tagName==='INPUT'),isTA=(el.tagName==='TEXTAREA'),isText=(isInput||isTA);\
var locked=!!(el.readOnly||el.disabled);\
var editable=((isText&&!locked)||el.isContentEditable);\
function prevChar(v,i){{if(i<=0)return 0;var c=v.charCodeAt(i-1);if(i>=2&&c>=0xDC00&&c<=0xDFFF&&v.charCodeAt(i-2)>=0xD800&&v.charCodeAt(i-2)<=0xDBFF)return i-2;return i-1;}}\
function nextChar(v,i){{if(i>=v.length)return v.length;var c=v.charCodeAt(i);if(i+1<v.length&&c>=0xD800&&c<=0xDBFF&&v.charCodeAt(i+1)>=0xDC00&&v.charCodeAt(i+1)<=0xDFFF)return i+2;return i+1;}}\
if(k==='Tab'&&!ct&&!al&&!mt){{\
var q='a[href],button:not([disabled]),input:not([disabled]):not([type=\"hidden\"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex=\"-1\"])';\
var all=Array.prototype.slice.call(document.querySelectorAll(q));\
var list=all.filter(function(n){{if(n.closest&&n.closest('[hidden]'))return false;var cs=window.getComputedStyle?window.getComputedStyle(n):null;if(cs&&(cs.display==='none'||cs.visibility==='hidden'))return false;return n.getClientRects&&n.getClientRects().length>0;}});\
if(list.length){{var idx=list.indexOf(el),step=sh?-1:1;if(idx<0)idx=sh?0:list.length-1;for(var tries=0;tries<list.length;tries++){{idx=(idx+step+list.length)%list.length;var cand=list[idx];cand.focus();if(document.activeElement===cand)break;}}}}\
}}else if(k==='Enter'&&!ct&&!al&&!mt){{\
if(isInput){{var it=(el.type||'text').toLowerCase();if(it==='button'||it==='reset'||it==='submit'||it==='checkbox'||it==='radio'||it==='file'||it==='image'){{el.click();}}else if(el.form){{if(el.form.requestSubmit)el.form.requestSubmit();else el.form.submit();}}}}\
else if(isTA){{if(!locked){{var s=el.selectionStart??el.value.length,e=el.selectionEnd??el.value.length;el.value=el.value.slice(0,s)+'\\n'+el.value.slice(e);el.selectionStart=el.selectionEnd=s+1;el.dispatchEvent(new Event('input',{{bubbles:true}}));}}}}\
else if(el.isContentEditable){{document.execCommand('insertLineBreak',false,null);}}\
else if(typeof el.click==='function'){{el.click();}}\
}}else if(editable&&txt!==null&&!ct&&!al&&!mt){{\
if(isText){{\
var s=el.selectionStart??el.value.length,e=el.selectionEnd??el.value.length;\
el.value=el.value.slice(0,s)+txt+el.value.slice(e);\
el.selectionStart=el.selectionEnd=s+txt.length;\
el.dispatchEvent(new Event('input',{{bubbles:true}}));\
}}else{{document.execCommand('insertText',false,txt);}}\
}}else if(editable&&k==='Backspace'){{\
if(isText){{\
var s=el.selectionStart??0,e=el.selectionEnd??0;\
if(s===e)s=prevChar(el.value,s);\
el.value=el.value.slice(0,s)+el.value.slice(e);\
el.selectionStart=el.selectionEnd=s;\
el.dispatchEvent(new Event('input',{{bubbles:true}}));\
}}else{{document.execCommand('delete',false,null);}}\
}}else if(editable&&k==='Delete'){{\
if(isText){{\
var s=el.selectionStart??0,e=el.selectionEnd??0;\
if(s===e)e=nextChar(el.value,e);\
el.value=el.value.slice(0,s)+el.value.slice(e);\
el.selectionStart=el.selectionEnd=s;\
el.dispatchEvent(new Event('input',{{bubbles:true}}));\
}}else{{document.execCommand('forwardDelete',false,null);}}\
}}else if(k==='ArrowLeft'||k==='ArrowRight'||k==='ArrowUp'||k==='ArrowDown'||k==='Home'||k==='End'||k==='PageUp'||k==='PageDown'){{\
if(isText){{\
var v=el.value,s=el.selectionStart??0,e=el.selectionEnd??0,dir=el.selectionDirection||'forward';\
var pos=(dir==='backward'?s:e),anchor=(dir==='backward'?e:s);\
var next=pos;\
if(k==='ArrowLeft')next=(!sh&&s!==e)?s:prevChar(v,pos);\
else if(k==='ArrowRight')next=(!sh&&s!==e)?e:nextChar(v,pos);\
else if(k==='Home'){{var nl=v.lastIndexOf('\\n',pos-1);next=nl===-1?0:nl+1;}}\
else if(k==='End'){{var nl=v.indexOf('\\n',pos);next=nl===-1?v.length:nl;}}\
else if(k==='ArrowUp'||k==='ArrowDown'){{\
var ls=v.lastIndexOf('\\n',pos-1)+1,col=pos-ls;\
if(k==='ArrowUp'){{if(ls>0){{var pls=v.lastIndexOf('\\n',ls-2)+1;next=Math.min(ls-1,pls+col);}}else next=0;}}\
else{{var le=v.indexOf('\\n',pos);if(le!==-1){{var nle=v.indexOf('\\n',le+1);next=Math.min(nle===-1?v.length:nle,le+1+col);}}else next=v.length;}}\
}}\
if(sh){{if(next<anchor)el.setSelectionRange(next,anchor,'backward');else el.setSelectionRange(anchor,next,'forward');}}\
else el.setSelectionRange(next,next,'none');\
}}else if(el.isContentEditable&&window.getSelection){{\
var sel=window.getSelection();\
if(sel&&sel.modify){{\
var altMode=sh?'extend':'move';\
if(k==='ArrowLeft')sel.modify(altMode,'backward','character');\
else if(k==='ArrowRight')sel.modify(altMode,'forward','character');\
else if(k==='ArrowUp')sel.modify(altMode,'backward','line');\
else if(k==='ArrowDown')sel.modify(altMode,'forward','line');\
else if(k==='Home')sel.modify(altMode,'backward','lineboundary');\
else if(k==='End')sel.modify(altMode,'forward','lineboundary');\
}}\
}}else{{\
if(k==='ArrowUp')window.scrollBy(0,-40);\
else if(k==='ArrowDown')window.scrollBy(0,40);\
else if(k==='ArrowLeft')window.scrollBy(-40,0);\
else if(k==='ArrowRight')window.scrollBy(40,0);\
else if(k==='PageUp')window.scrollBy(0,-window.innerHeight);\
else if(k==='PageDown')window.scrollBy(0,window.innerHeight);\
else if(k==='Home')window.scrollTo(0,0);\
else if(k==='End')window.scrollTo(0,document.body.scrollHeight);\
}}\
}}\
}}\
el.dispatchEvent(new KeyboardEvent('keyup',init));\
}})();"
    )
}
