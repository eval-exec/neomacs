//! Windows backend using WebView2's composition controller.
//!
//! A composition controller does not create a child HWND. Its WebView visual
//! is inserted into a DirectComposition tree above the wgpu surface, while
//! pointer input is forwarded explicitly through `SendMouseInput`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BrowserProcessExitedEventHandler, CoTaskMemPWSTR,
    CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    FocusChangedEventHandler, HistoryChangedEventHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, ProcessFailedEventHandler, ProcessInfosChangedEventHandler,
};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDevice, IDCompositionRectangleClip,
    IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::core::{HRESULT, HSTRING, IUnknown, Interface, PCWSTR, PWSTR};

use crate::backend::{
    BackendEvent, CreateOutcome, HistoryBounds, HostRegistration, MissingPrerequisites,
    NavigationCommitKind, NavigationMilestone, Platform, PlatformCreateRequest,
    PlatformPresentation, PlatformUpdate, SessionHistoryTracker, build_js_synthetic_key,
    build_js_window_find,
};
use crate::{
    BrowsingRelationship, ButtonState, FindAction, FocusIntent, HistoryAction, HostWindowId,
    NavigationTarget, PointerButton, ScriptError, ScriptWorld, StoragePartition, SyntheticKeyPress,
    WebContentPoint, WebFindOptions, WebProcessFailure, WebValue, WebViewEvent, WebViewGeneration,
    WebViewHost, WebViewId, WebViewInput, WebViewModifiers, WebViewScrollDelta,
    WebViewSystemConfig, WebViewWake, ZoomDelta,
};

mod geometry;
use geometry::{RawPixelPlacement, RawPixelScale};

struct ComApartment;

impl ComApartment {
    fn initialize() -> Result<Self, HRESULT> {
        // SAFETY: WebViewSystem is thread-affine and this guard balances the
        // successful apartment initialization on that same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
            .ok()
            .map_err(|error| error.code())?;
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: paired with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

struct HostComposition {
    hwnd: HWND,
    device: IDCompositionDevice,
    _target: IDCompositionTarget,
    root: IDCompositionVisual,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum CompositionTargetStage {
    CreateTargetForHwnd,
    CreateRootVisual,
    InstallRootVisual,
    CreateWebViewVisual,
    CreateWebViewClip,
    AttachWebViewVisual,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CompositionTargetError {
    pub(super) stage: CompositionTargetStage,
    pub(super) hresult: HRESULT,
}

impl std::fmt::Display for CompositionTargetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "DirectComposition {:?} failed (0x{:08x})",
            self.stage, self.hresult.0 as u32
        )
    }
}

impl HostComposition {
    fn new(hwnd: HWND, device: IDCompositionDevice) -> Result<Self, CompositionTargetError> {
        let target = unsafe { device.CreateTargetForHwnd(hwnd, true) }.map_err(|error| {
            CompositionTargetError {
                stage: CompositionTargetStage::CreateTargetForHwnd,
                hresult: error.code(),
            }
        })?;
        let root = unsafe { device.CreateVisual() }.map_err(|error| CompositionTargetError {
            stage: CompositionTargetStage::CreateRootVisual,
            hresult: error.code(),
        })?;
        unsafe {
            target
                .SetRoot(&root)
                .and_then(|()| device.Commit())
                .map_err(|error| CompositionTargetError {
                    stage: CompositionTargetStage::InstallRootVisual,
                    hresult: error.code(),
                })?;
        }
        Ok(Self {
            hwnd,
            device,
            _target: target,
            root,
        })
    }

    fn add_webview_visual(
        &self,
    ) -> Result<(IDCompositionVisual, IDCompositionRectangleClip), CompositionTargetError> {
        let visual =
            unsafe { self.device.CreateVisual() }.map_err(|error| CompositionTargetError {
                stage: CompositionTargetStage::CreateWebViewVisual,
                hresult: error.code(),
            })?;
        let clip = unsafe { self.device.CreateRectangleClip() }.map_err(|error| {
            CompositionTargetError {
                stage: CompositionTargetStage::CreateWebViewClip,
                hresult: error.code(),
            }
        })?;
        unsafe {
            visual
                .SetClip(&clip)
                .and_then(|()| {
                    self.root
                        .AddVisual(&visual, true, None::<&IDCompositionVisual>)
                })
                .and_then(|()| self.device.Commit())
                .map_err(|error| CompositionTargetError {
                    stage: CompositionTargetStage::AttachWebViewVisual,
                    hresult: error.code(),
                })?;
        }
        Ok((visual, clip))
    }
}

pub(crate) enum PendingWindowsView {
    AwaitingPresentation(PlatformCreateRequest),
    CreatingController,
}

#[derive(Debug, Clone)]
pub(super) enum EnvironmentInitError {
    ComInitFailed(HRESULT),
    CreateEnvironmentFailed(HRESULT),
    MissingEnvironment,
    CallbackPanicked,
    /// The profile slot could not be leased (an explicit root is held, every
    /// sibling slot is in use, or the lock file could not be created).
    ProfileSlotUnavailable(String),
}

impl std::fmt::Display for EnvironmentInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ComInitFailed(hr) => {
                write!(
                    f,
                    "failed to initialize WebView2 STA (0x{:08x})",
                    hr.0 as u32
                )
            }
            Self::CreateEnvironmentFailed(hr) => {
                write!(
                    f,
                    "failed to create WebView2 environment (0x{:08x})",
                    hr.0 as u32
                )
            }
            Self::MissingEnvironment => write!(f, "WebView2 returned no environment"),
            Self::ProfileSlotUnavailable(message) => {
                write!(f, "webview profile slot unavailable: {message}")
            }
            Self::CallbackPanicked => {
                write!(f, "WebView2 environment completion callback panicked")
            }
        }
    }
}

pub(crate) struct WindowsWebView {
    host: HostWindowId,
    host_hwnd: HWND,
    composition: ICoreWebView2CompositionController,
    controller: ICoreWebView2Controller,
    controller3: ICoreWebView2Controller3,
    core: ICoreWebView2,
    visual: IDCompositionVisual,
    clip: IDCompositionRectangleClip,
    id: WebViewId,
    generation: WebViewGeneration,
    events: Rc<RefCell<Vec<WebViewEvent>>>,
    wake: WebViewWake,
    title: String,
    uri: String,
    history: Rc<RefCell<SessionHistoryTracker>>,
    last_history: Rc<RefCell<crate::WebHistorySnapshot>>,
    queued_relative_offset: Rc<Cell<Option<isize>>>,
    pending_commit: Rc<Cell<Option<(u64, NavigationCommitKind, Option<isize>)>>>,
    active_find: Option<(String, WebFindOptions)>,
    navigation_starting_token: i64,
    history_changed_token: i64,
    navigation_completed_token: i64,
    process_failed_token: i64,
    got_focus_token: i64,
    lost_focus_token: i64,
    pixel_scale: RawPixelScale,
}

impl WindowsWebView {
    fn from_composition_controller(
        request: PlatformCreateRequest,
        generation: WebViewGeneration,
        host: HostWindowId,
        host_hwnd: HWND,
        visual: IDCompositionVisual,
        clip: IDCompositionRectangleClip,
        composition: ICoreWebView2CompositionController,
        wake: WebViewWake,
    ) -> Result<Self, String> {
        let controller: ICoreWebView2Controller = composition.cast().map_err(|error| {
            format!("WebView2 composition controller lacks base controller: {error}")
        })?;
        let controller3: ICoreWebView2Controller3 = controller
            .cast()
            .map_err(|error| format!("WebView2 runtime lacks raw-pixel bounds support: {error}"))?;
        let core = unsafe { controller.CoreWebView2() }
            .map_err(|error| format!("failed to acquire WebView2 core: {error}"))?;
        unsafe {
            composition
                .SetRootVisualTarget(&visual)
                .and_then(|()| controller.SetIsVisible(false))
                .map_err(|error| {
                    format!("failed to connect WebView2 composition visual: {error}")
                })?;
            let settings = core
                .Settings()
                .map_err(|error| format!("failed to acquire WebView2 settings: {error}"))?;
            settings
                .SetIsScriptEnabled(request.policy().javascript())
                .and_then(|()| settings.SetAreDevToolsEnabled(request.policy().developer_tools()))
                .map_err(|error| format!("failed to apply WebView2 policy: {error}"))?;
        }

        let mut view = Self {
            host,
            host_hwnd,
            composition,
            controller,
            controller3,
            core,
            visual,
            clip,
            id: request.id(),
            generation,
            events: Rc::new(RefCell::new(Vec::new())),
            wake,
            title: String::new(),
            uri: String::new(),
            history: Rc::new(RefCell::new(SessionHistoryTracker::default())),
            last_history: Rc::new(RefCell::new(crate::WebHistorySnapshot::default())),
            queued_relative_offset: Rc::new(Cell::new(None)),
            pending_commit: Rc::new(Cell::new(None)),
            active_find: None,
            navigation_starting_token: 0,
            history_changed_token: 0,
            navigation_completed_token: 0,
            process_failed_token: 0,
            got_focus_token: 0,
            lost_focus_token: 0,
            pixel_scale: RawPixelScale::default(),
        };
        view.install_event_handlers()?;
        if let Some(navigation) = request.navigation() {
            view.update_navigation(navigation)?;
        }
        Ok(view)
    }

    fn update_navigation(&mut self, target: &NavigationTarget) -> Result<(), String> {
        self.queued_relative_offset.set(None);
        match target {
            NavigationTarget::Uri(uri) => unsafe {
                self.core.Navigate(&HSTRING::from(uri))
            },
            NavigationTarget::Html { contents, base_uri } => {
                if base_uri.as_deref().is_some_and(|uri| uri != "about:blank") {
                    return Err(
                        "WebView2 NavigateToString cannot assign a custom HTML base URI; use a URI or file target"
                            .to_owned(),
                    );
                }
                unsafe { self.core.NavigateToString(&HSTRING::from(contents)) }
            }
            NavigationTarget::File(path) => {
                let uri = url::Url::from_file_path(path)
                    .map_err(|()| format!("cannot convert file path {path:?} to a URI"))?;
                unsafe { self.core.Navigate(&HSTRING::from(uri.as_str())) }
            }
        }
        .map_err(|error| format!("WebView2 navigation failed: {error}"))
    }

    fn history(&mut self, action: HistoryAction) -> Result<(), String> {
        unsafe {
            match action {
                HistoryAction::Back => {
                    self.queued_relative_offset.set(Some(-1));
                    self.core.GoBack()
                }
                HistoryAction::Forward => {
                    self.queued_relative_offset.set(Some(1));
                    self.core.GoForward()
                }
                HistoryAction::Reload => {
                    self.queued_relative_offset.set(None);
                    self.core.Reload()
                }
                HistoryAction::GoToRelative(rel_pos) => {
                    if !self.last_history.borrow().contains_relative(rel_pos) {
                        return Err("There is no item at this index".to_owned());
                    }
                    self.queued_relative_offset
                        .set(Some(rel_pos.get() as isize));
                    match rel_pos.get() {
                        -1 => self.core.GoBack(),
                        1 => self.core.GoForward(),
                        offset => {
                            let script = format!("window.history.go({offset});");
                            return self.eval_fire_and_forget_js(&script);
                        }
                    }
                }
            }
        }
        .map_err(|error| format!("WebView2 history operation failed: {error}"))
    }

    fn stop_loading(&mut self) -> Result<(), String> {
        self.queued_relative_offset.set(None);
        unsafe { self.core.Stop() }
            .map_err(|error| format!("WebView2 stop loading failed: {error}"))
    }

    fn adjust_zoom(&self, delta: ZoomDelta) -> Result<(), String> {
        let mut current = 1.0_f64;
        unsafe { self.controller.ZoomFactor(&mut current) }
            .map_err(|error| format!("WebView2 query zoom factor failed: {error}"))?;
        let next = (current + delta.get()).clamp(0.1, 10.0);
        unsafe { self.controller.SetZoomFactor(next) }
            .map_err(|error| format!("WebView2 set zoom factor failed: {error}"))
    }

    fn eval_fire_and_forget_js(&self, source: &str) -> Result<(), String> {
        let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
        unsafe { self.core.ExecuteScript(&HSTRING::from(source), &handler) }
            .map_err(|error| format!("WebView2 script execution failed: {error}"))
    }

    fn find(&mut self, action: &FindAction) -> Result<(), String> {
        match action {
            FindAction::Search { query, options } => {
                self.active_find = Some((query.clone(), *options));
                let js = build_js_window_find(query, *options, None);
                self.eval_fire_and_forget_js(&js)
            }
            FindAction::Next => {
                if let Some((query, options)) = self.active_find.as_ref() {
                    let js = build_js_window_find(query, *options, Some(false));
                    return self.eval_fire_and_forget_js(&js);
                }
                Ok(())
            }
            FindAction::Previous => {
                if let Some((query, options)) = self.active_find.as_ref() {
                    let js = build_js_window_find(query, *options, Some(true));
                    return self.eval_fire_and_forget_js(&js);
                }
                Ok(())
            }
            FindAction::Finish => {
                self.active_find = None;
                self.eval_fire_and_forget_js(
                    "if (window.getSelection) { window.getSelection().removeAllRanges(); }",
                )
            }
        }
    }

    fn send_synthetic_key_press(&self, key: SyntheticKeyPress) -> Result<(), String> {
        let js = build_js_synthetic_key(key);
        self.eval_fire_and_forget_js(&js)
    }

    fn evaluate_script(&self, request: &crate::ScriptRequest) -> Result<(), String> {
        if request.world == ScriptWorld::Isolated {
            return Err(
                "WebView2 does not expose an isolated world through ExecuteScript".to_owned(),
            );
        }
        let events = self.events.clone();
        let id = self.id;
        let generation = self.generation;
        let request_id = request.request;
        let wake = self.wake.clone();
        let handler = ExecuteScriptCompletedHandler::create(Box::new(move |error, json| {
            let result = match error {
                Ok(()) => serde_json::from_str(&json)
                    .map(WebValue::from_json)
                    .map_err(|error| ScriptError::Rejected(error.to_string())),
                Err(error) => Err(ScriptError::Rejected(error.to_string())),
            };
            events.borrow_mut().push(WebViewEvent::ScriptFinished {
                view: id,
                generation,
                request: request_id,
                result,
            });
            wake.notify();
            Ok(())
        }));
        unsafe {
            self.core
                .ExecuteScript(&HSTRING::from(&request.source), &handler)
        }
        .map_err(|error| format!("WebView2 script evaluation failed: {error}"))
    }

    fn focus(&self) -> Result<(), String> {
        unsafe {
            self.controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
        }
        .map_err(|error| format!("failed to focus WebView2: {error}"))
    }

    fn install_event_handlers(&mut self) -> Result<(), String> {
        let starting_events = self.events.clone();
        let starting_wake = self.wake.clone();
        let starting_queued_offset = self.queued_relative_offset.clone();
        let starting_pending_commit = self.pending_commit.clone();
        let id = self.id;
        let generation = self.generation;
        let navigation_starting =
            NavigationStartingEventHandler::create(Box::new(move |_sender, args| {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let nav_id = args
                        .as_ref()
                        .and_then(|args| {
                            let mut raw_id = 0_u64;
                            unsafe { args.NavigationId(&mut raw_id) }
                                .ok()
                                .map(|()| raw_id)
                        })
                        .unwrap_or(0);
                    let kind = args
                        .and_then(|args| {
                            args.cast::<ICoreWebView2NavigationStartingEventArgs3>()
                                .ok()
                        })
                        .and_then(|args3| {
                            let mut raw = COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT;
                            unsafe { args3.NavigationKind(&mut raw) }.ok().map(|()| raw)
                        })
                        .map_or(NavigationCommitKind::NewDocument, |raw| {
                            if raw == COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD {
                                NavigationCommitKind::BackOrForward
                            } else if raw == COREWEBVIEW2_NAVIGATION_KIND_RELOAD {
                                NavigationCommitKind::Reload
                            } else {
                                NavigationCommitKind::NewDocument
                            }
                        });
                    let is_redirect_repeat = nav_id != 0
                        && starting_pending_commit
                            .get()
                            .is_some_and(|(existing_id, _, _)| existing_id == nav_id);
                    if !is_redirect_repeat {
                        let bound_offset = match kind {
                            NavigationCommitKind::BackOrForward => starting_queued_offset.take(),
                            NavigationCommitKind::NewDocument | NavigationCommitKind::Reload => {
                                starting_queued_offset.set(None);
                                None
                            }
                        };
                        starting_pending_commit.set(Some((nav_id, kind, bound_offset)));
                    }
                    starting_events
                        .borrow_mut()
                        .extend(NavigationMilestone::Started.normalized_events(id, generation));
                    starting_wake.notify();
                }));
                Ok(())
            }));
        unsafe {
            self.core
                .add_NavigationStarting(&navigation_starting, &mut self.navigation_starting_token)
        }
        .map_err(|error| format!("failed to observe WebView2 navigation start: {error}"))?;

        let history_events = self.events.clone();
        let history_wake = self.wake.clone();
        let history_tracker = self.history.clone();
        let history_last = self.last_history.clone();
        let history_queued_offset = self.queued_relative_offset.clone();
        let history_pending_commit = self.pending_commit.clone();
        let history_changed = HistoryChangedEventHandler::create(Box::new(move |sender, _args| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some(core) = sender else {
                    return;
                };
                let Ok(uri) = webview2_string(|value| unsafe { core.Source(value) }) else {
                    return;
                };
                let title = webview2_string(|value| unsafe { core.DocumentTitle(value) })
                    .unwrap_or_default();
                let mut raw_back = windows::core::BOOL(0);
                let can_go_back = unsafe { core.CanGoBack(&mut raw_back) }
                    .ok()
                    .map(|()| raw_back.as_bool());
                let mut raw_forward = windows::core::BOOL(0);
                let can_go_forward = unsafe { core.CanGoForward(&mut raw_forward) }
                    .ok()
                    .map(|()| raw_forward.as_bool());
                let (commit_kind, bound_offset) = match history_pending_commit.take() {
                    Some((_nav_id, kind, offset)) => (kind, offset),
                    None => match history_queued_offset.take() {
                        Some(offset) => (NavigationCommitKind::BackOrForward, Some(offset)),
                        None if can_go_forward == Some(true) => {
                            (NavigationCommitKind::BackOrForward, None)
                        }
                        None => (NavigationCommitKind::NewDocument, None),
                    },
                };
                let snapshot = {
                    let mut tracker = history_tracker.borrow_mut();
                    tracker.record_navigation_commit(
                        uri,
                        title,
                        commit_kind,
                        bound_offset,
                        HistoryBounds {
                            can_go_back,
                            can_go_forward,
                        },
                    );
                    tracker.snapshot()
                };
                let mut last = history_last.borrow_mut();
                if snapshot != *last {
                    *last = snapshot.clone();
                    history_events
                        .borrow_mut()
                        .push(WebViewEvent::HistoryChanged {
                            id,
                            generation,
                            history: snapshot,
                        });
                    history_wake.notify();
                }
            }));
            Ok(())
        }));
        unsafe {
            self.core
                .add_HistoryChanged(&history_changed, &mut self.history_changed_token)
        }
        .map_err(|error| format!("failed to observe WebView2 history changes: {error}"))?;

        let navigation_events = self.events.clone();
        let navigation_wake = self.wake.clone();
        let completed_pending_commit = self.pending_commit.clone();
        let navigation = NavigationCompletedEventHandler::create(Box::new(move |_sender, args| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(args) = args.as_ref() {
                    let mut raw_id = 0_u64;
                    if unsafe { args.NavigationId(&mut raw_id) }.is_ok()
                        && completed_pending_commit
                            .get()
                            .is_some_and(|(pending_id, _, _)| pending_id == raw_id)
                    {
                        completed_pending_commit.set(None);
                    }
                }
                navigation_events
                    .borrow_mut()
                    .extend(NavigationMilestone::Finished.normalized_events(id, generation));
                navigation_wake.notify();
            }));
            Ok(())
        }));
        unsafe {
            self.core
                .add_NavigationCompleted(&navigation, &mut self.navigation_completed_token)
        }
        .map_err(|error| format!("failed to observe WebView2 navigation: {error}"))?;

        let process_events = self.events.clone();
        let process_wake = self.wake.clone();
        let process_failed = ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let failure = args
                    .as_ref()
                    .map(webview2_process_failure)
                    .unwrap_or(WebProcessFailure::Other(-1));
                process_events
                    .borrow_mut()
                    .push(WebViewEvent::ProcessFailed {
                        id,
                        generation,
                        failure,
                    });
                process_wake.notify();
            }));
            Ok(())
        }));
        unsafe {
            self.core
                .add_ProcessFailed(&process_failed, &mut self.process_failed_token)
        }
        .map_err(|error| format!("failed to observe WebView2 process failure: {error}"))?;

        let install_focus = |focused: bool, token: &mut i64| -> Result<(), String> {
            let events = self.events.clone();
            let wake = self.wake.clone();
            let handler = FocusChangedEventHandler::create(Box::new(move |_sender, _args| {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    events.borrow_mut().push(WebViewEvent::FocusChanged {
                        id,
                        generation,
                        focused,
                    });
                    wake.notify();
                }));
                Ok(())
            }));
            let result = unsafe {
                if focused {
                    self.controller.add_GotFocus(&handler, token)
                } else {
                    self.controller.add_LostFocus(&handler, token)
                }
            };
            result.map_err(|error| format!("failed to observe WebView2 focus: {error}"))
        };
        let mut got_focus_token = 0;
        install_focus(true, &mut got_focus_token)?;
        self.got_focus_token = got_focus_token;
        let mut lost_focus_token = 0;
        install_focus(false, &mut lost_focus_token)?;
        self.lost_focus_token = lost_focus_token;
        Ok(())
    }

    fn service_events(&mut self) -> Vec<WebViewEvent> {
        let mut events = std::mem::take(&mut *self.events.borrow_mut());
        if let Ok(title) = webview2_string(|value| unsafe { self.core.DocumentTitle(value) })
            && title != self.title
        {
            self.title = title.clone();
            events.push(WebViewEvent::TitleChanged {
                id: self.id,
                generation: self.generation,
                title: title.clone(),
            });
            let snapshot = {
                let mut tracker = self.history.borrow_mut();
                tracker.record_title_change(title);
                tracker.snapshot()
            };
            let mut last = self.last_history.borrow_mut();
            if snapshot != *last {
                *last = snapshot.clone();
                let insert_at = events
                    .iter()
                    .position(|event| matches!(event, WebViewEvent::LoadFinished { .. }))
                    .unwrap_or(events.len());
                events.insert(
                    insert_at,
                    WebViewEvent::HistoryChanged {
                        id: self.id,
                        generation: self.generation,
                        history: snapshot,
                    },
                );
            }
        }
        if let Ok(uri) = webview2_string(|value| unsafe { self.core.Source(value) })
            && uri != self.uri
        {
            self.uri = uri.clone();
            events.push(WebViewEvent::UriChanged {
                id: self.id,
                generation: self.generation,
                uri,
            });
        }
        events
    }

    fn set_model_size(&self, size: crate::WebContentSize) -> Result<(), String> {
        let (width, height) = self.pixel_scale.model_size(size);
        unsafe {
            self.controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            })
        }
        .map_err(|error| format!("failed to resize WebView2: {error}"))
    }

    fn present(
        &mut self,
        host: &HostComposition,
        placement: &crate::ResolvedWebViewPlacement,
    ) -> Result<(), String> {
        let geometry = RawPixelPlacement::new(placement);
        unsafe {
            self.controller3
                .SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)
                // The sealed scene owns the scale for bounds and input too;
                // WebView2 must not independently replace that scale on a DPI event.
                .and_then(|()| self.controller3.SetShouldDetectMonitorScaleChanges(false))
                .and_then(|()| self.controller3.SetRasterizationScale(geometry.scale.get()))
                .and_then(|()| {
                    self.controller.SetBounds(RECT {
                        left: 0,
                        top: 0,
                        right: geometry.width,
                        bottom: geometry.height,
                    })
                })
                .and_then(|()| self.visual.SetOffsetX2(geometry.origin_x))
                .and_then(|()| self.visual.SetOffsetY2(geometry.origin_y))
                .and_then(|()| self.clip.SetLeft2(geometry.clip_left))
                .and_then(|()| self.clip.SetTop2(geometry.clip_top))
                .and_then(|()| self.clip.SetRight2(geometry.clip_right))
                .and_then(|()| self.clip.SetBottom2(geometry.clip_bottom))
                .and_then(|()| self.controller.SetIsVisible(true))
                .and_then(|()| host.device.Commit())
                .map_err(|error| {
                    format!("failed to present WebView2 composition visual: {error}")
                })?;
        }
        self.pixel_scale = geometry.scale;
        Ok(())
    }

    fn hide(&self, host: &HostComposition) -> Result<(), String> {
        unsafe {
            self.controller
                .SetIsVisible(false)
                .and_then(|()| host.device.Commit())
        }
        .map_err(|error| format!("failed to hide WebView2: {error}"))
    }

    fn send_input(&self, input: WebViewInput) -> Result<(), String> {
        let (kind, modifiers, data, point) = match input {
            // Once focused, WebView2 receives keyboard messages from its
            // parent HWND. Injecting the winit copy would type every key twice.
            WebViewInput::Keyboard { .. } => return Ok(()),
            WebViewInput::PointerMove {
                position,
                modifiers,
            } => (
                COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE,
                mouse_modifiers(modifiers),
                0,
                webview_point(position, self.pixel_scale),
            ),
            WebViewInput::PointerButton {
                position,
                button,
                state,
                modifiers,
            } => {
                let (kind, data, held) = mouse_button(button, state)?;
                (
                    kind,
                    mouse_modifiers(modifiers) | held,
                    data,
                    webview_point(position, self.pixel_scale),
                )
            }
            WebViewInput::Scroll {
                position,
                delta,
                modifiers,
            } => {
                let (kind, delta) = match delta {
                    WebViewScrollDelta::Lines { x, y } if y.abs() >= x.abs() => {
                        (COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, y * 120.0)
                    }
                    WebViewScrollDelta::Lines { x, .. } => {
                        (COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL, x * 120.0)
                    }
                    WebViewScrollDelta::Pixels { x, y } if y.abs() >= x.abs() => {
                        (COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, y)
                    }
                    WebViewScrollDelta::Pixels { x, .. } => {
                        (COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL, x)
                    }
                };
                (
                    kind,
                    mouse_modifiers(modifiers),
                    wheel_data(delta),
                    webview_point(position, self.pixel_scale),
                )
            }
        };
        unsafe {
            self.composition
                .SendMouseInput(kind, modifiers, data, point)
        }
        .map_err(|error| format!("failed to forward WebView2 pointer input: {error}"))
    }
}

impl Drop for WindowsWebView {
    fn drop(&mut self) {
        if self.navigation_starting_token != 0 {
            let _ = unsafe {
                self.core
                    .remove_NavigationStarting(self.navigation_starting_token)
            };
        }
        if self.history_changed_token != 0 {
            let _ = unsafe { self.core.remove_HistoryChanged(self.history_changed_token) };
        }
        if self.navigation_completed_token != 0 {
            let _ = unsafe {
                self.core
                    .remove_NavigationCompleted(self.navigation_completed_token)
            };
        }
        if self.process_failed_token != 0 {
            let _ = unsafe { self.core.remove_ProcessFailed(self.process_failed_token) };
        }
        if self.got_focus_token != 0 {
            let _ = unsafe { self.controller.remove_GotFocus(self.got_focus_token) };
        }
        if self.lost_focus_token != 0 {
            let _ = unsafe { self.controller.remove_LostFocus(self.lost_focus_token) };
        }
        let _ = unsafe { self.controller.Close() };
    }
}

fn webview2_process_failure(args: &ICoreWebView2ProcessFailedEventArgs) -> WebProcessFailure {
    if let Ok(args2) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
        let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON::default();
        if unsafe { args2.Reason(&mut reason) }.is_ok() {
            return match reason {
                COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED => WebProcessFailure::Crashed,
                COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY => {
                    WebProcessFailure::ExceededMemoryLimit
                }
                COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED
                | COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED => {
                    WebProcessFailure::Terminated
                }
                COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE => WebProcessFailure::Unresponsive,
                COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED => WebProcessFailure::LaunchFailed,
                other => WebProcessFailure::Other(other.0),
            };
        }
    }

    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
    if unsafe { args.ProcessFailedKind(&mut kind) }.is_ok() {
        if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE {
            WebProcessFailure::Unresponsive
        } else {
            WebProcessFailure::Other(kind.0)
        }
    } else {
        WebProcessFailure::Other(-1)
    }
}

fn webview2_string(
    read: impl FnOnce(*mut PWSTR) -> windows_core::Result<()>,
) -> Result<String, String> {
    let mut raw = PWSTR::null();
    read(&mut raw).map_err(|error| error.to_string())?;
    Ok(CoTaskMemPWSTR::from(raw).to_string())
}

struct ApartmentScoped<T, A> {
    // Field order is significant: `resources` and every COM interface it owns
    // drop before `_apartment` calls `CoUninitialize`.
    resources: T,
    _apartment: A,
}

impl<T, A> ApartmentScoped<T, A> {
    const fn new(resources: T, apartment: A) -> Self {
        Self {
            resources,
            _apartment: apartment,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum HostRegistrationError {
    MissingHwnd,
    ComInitFailed(HRESULT),
    CompositionDeviceUnavailable(HRESULT),
    CompositionTargetFailed(CompositionTargetError),
}

impl std::fmt::Display for HostRegistrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingHwnd => write!(f, "winit did not expose an HWND for WebView2 hosting"),
            Self::ComInitFailed(hr) => {
                write!(
                    f,
                    "failed to initialize WebView2 STA (0x{:08x})",
                    hr.0 as u32
                )
            }
            Self::CompositionDeviceUnavailable(hr) => {
                write!(
                    f,
                    "DirectComposition is unavailable (0x{:08x})",
                    hr.0 as u32
                )
            }
            Self::CompositionTargetFailed(error) => write!(f, "{error}"),
        }
    }
}

/// Held `SYNCHRONIZE` (and optionally `TERMINATE`) handle to a WebView2 runtime
/// process (browser, renderer, GPU, utility, or crashpad).
///
/// Chromium's sandboxed child processes refuse `AssignProcessToJobObject` with
/// `E_ACCESSDENIED` (0x80070005), and crashpad is omitted from `GetProcessInfos`.
/// A Job Object therefore cannot be the teardown fallback: it can hold only the
/// browser, which a `PROCESS_TERMINATE` handle already covers, and
/// `KILL_ON_JOB_CLOSE` would not reach the children or crashpad. Teardown keeps
/// no job. It opens a `SYNCHRONIZE` handle for every observed runtime PID
/// (`BrowserProcessId`, `GetProcessInfos`, `ProcessInfosChanged`, and a
/// toolhelp scan of the browser's children, which is where crashpad shows up).
/// The event handlers are detached when shutdown begins (releasing the
/// environment is what makes the browser exit), so `BrowserProcessExited`
/// cannot fire afterwards: the graceful proof is the browser's signaled
/// process handle. The fallback calls `TerminateProcess` on each verified
/// browser handle, then `WaitForMultipleObjects` on the held handles. An
/// `OpenProcess` failure is recorded and is not treated as "the process is
/// already dead."
struct TrackedProcess {
    pid: u32,
    handle: windows::Win32::Foundation::HANDLE,
    can_terminate: bool,
}

impl TrackedProcess {
    /// An observation-only handle. This constructor never grants a kill right.
    fn open_observed(pid: u32) -> windows_core::Result<Self> {
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        };

        // SAFETY: `pid` is a process identifier; we open only synchronization
        // and limited query rights and close on Drop.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        }?;
        Ok(Self {
            pid,
            handle,
            can_terminate: false,
        })
    }

    /// The only constructor of a terminate-capable handle. It opens one handle
    /// with every needed right, verifies the image and the exact
    /// `--user-data-dir` on that same handle, and returns `None` when the
    /// process is not this slot's browser. A PID recycled between a scan and
    /// this open therefore cannot yield a kill-capable handle to a foreign
    /// process.
    fn open_verified_browser(
        pid: u32,
        expected_ebwebview: &str,
    ) -> windows_core::Result<Option<Self>> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        };

        // SAFETY: `pid` is a process identifier; the handle is closed below on
        // every mismatch path and owned by `self` on success.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                false,
                pid,
            )
        }?;
        let verified = (|| {
            let image = process_image_name(handle)?;
            if !image.eq_ignore_ascii_case("msedgewebview2.exe") {
                return None;
            }
            let command = command_line_from_handle(handle)?;
            if command.to_ascii_lowercase().contains("--type=") {
                return None;
            }
            let actual = user_data_dir_argument(&command)
                .map(|dir| normalize_windows_path(std::path::Path::new(&dir)))?;
            (actual == expected_ebwebview).then_some(())
        })()
        .is_some();
        if !verified {
            // SAFETY: `handle` is live and owned here; the slot is not ours.
            let _ = unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(Self {
            pid,
            handle,
            can_terminate: true,
        }))
    }

    /// True when the process has exited. A signaled handle is a dead process
    /// even if the PID has not been reused; an unsignaled handle is not.
    fn is_signaled(&self) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;

        // SAFETY: `self.handle` is a live process handle with `PROCESS_SYNCHRONIZE`.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }

    fn terminate(&self) {
        use windows::Win32::System::Threading::TerminateProcess;

        if self.can_terminate {
            // SAFETY: `self.handle` was opened with `PROCESS_TERMINATE`.
            let _ = unsafe { TerminateProcess(self.handle, 0) };
        }
    }
}

impl Drop for TrackedProcess {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;

        // SAFETY: `self.handle` is owned by `self`.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// `(pid, parent pid, image name)` for every process the caller can enumerate.
fn enumerate_process_images() -> Vec<(u32, u32, String)> {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut out = Vec::new();
    // SAFETY: the snapshot handle is closed below; `PROCESSENTRY32W` is
    // initialized with its required `dwSize`.
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            if entry.th32ProcessID != 0 {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|unit| *unit == 0)
                    .unwrap_or(entry.szExeFile.len());
                out.push((
                    entry.th32ProcessID,
                    entry.th32ParentProcessID,
                    String::from_utf16_lossy(&entry.szExeFile[..len]),
                ));
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snapshot) };
    out
}

/// Read a process's command line. `None` when the process exited or access is
/// denied, which the caller treats as "not identifiable here".
fn process_command_line(pid: u32) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: `pid` is a process identifier; the returned handle owns
    // `PROCESS_QUERY_LIMITED_INFORMATION` and is closed exactly once here.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let result = command_line_from_handle(handle);
    // SAFETY: `handle` was opened above and is closed exactly once here.
    let _ = unsafe { CloseHandle(handle) };
    result
}

/// The image file name of an open process handle.
fn process_image_name(handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use windows::Win32::System::Threading::PROCESS_NAME_WIN32;
    use windows::Win32::System::Threading::QueryFullProcessImageNameW;

    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: `buffer` is writable for `size` UTF-16 units and the handle is
    // live with PROCESS_QUERY_LIMITED_INFORMATION.
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    }
    .ok()?;
    let text = String::from_utf16_lossy(&buffer[..size as usize]);
    text.rsplit(['\\', '/']).next().map(str::to_owned)
}

/// Read a process's command line through an already-open handle. The same
/// handle that verifies ownership is the one that is kept, so a PID cannot be
/// recycled between the check and the terminate-capable open.
fn command_line_from_handle(handle: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use std::mem::size_of;

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process: *mut c_void,
            class: u32,
            info: *mut c_void,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }

    #[repr(C)]
    struct CommandLineString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    // PROCESSINFOCLASS 60 is ProcessCommandLineInformation. The API writes a
    // `UNICODE_STRING` at the start of the caller buffer and points `Buffer`
    // at the wide characters later in that same buffer. `u64` keeps the
    // header aligned for the pointer; a byte buffer is not guaranteed to be.
    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;

    let mut words = vec![0u64; 128];
    let result = loop {
        let mut returned = 0u32;
        // SAFETY: `words` is a valid, writable buffer of the stated length;
        // the API writes at most that many bytes.
        let status = unsafe {
            NtQueryInformationProcess(
                handle.0,
                PROCESS_COMMAND_LINE_INFORMATION,
                words.as_mut_ptr().cast(),
                (words.len() * size_of::<u64>()) as u32,
                &mut returned,
            )
        };
        if status == 0 {
            if words.len() * size_of::<u64>() < size_of::<CommandLineString>() {
                break None;
            }
            // SAFETY: `words` is u64-aligned and long enough for the header.
            let header = unsafe { &*words.as_ptr().cast::<CommandLineString>() };
            if header.buffer.is_null() || header.length < 2 {
                break None;
            }
            let buffer_bytes = words.len() * size_of::<u64>();
            let offset = header.buffer as usize;
            let start = words.as_ptr() as usize;
            // The header must point inside this allocation, and the whole
            // string must fit: never trust a length to slice past the buffer.
            let Some(end) = offset.checked_add(header.length as usize) else {
                break None;
            };
            if offset < start || end > start + buffer_bytes {
                break None;
            }
            // `u16` requires two-byte alignment; a kernel-returned odd offset
            // is not a sound slice even if it lies inside the allocation.
            if offset % 2 != 0 {
                break None;
            }
            // SAFETY: the pointer lies inside `words`, the byte range fits,
            // it is two-byte aligned, and `length` is even (UNICODE_STRING
            // lengths are byte counts of UTF-16 code units).
            let units =
                unsafe { std::slice::from_raw_parts(header.buffer, header.length as usize / 2) };
            break Some(String::from_utf16_lossy(units));
        }
        let code = status as u32;
        // STATUS_INFO_LENGTH_MISMATCH, STATUS_BUFFER_TOO_SMALL,
        // STATUS_BUFFER_OVERFLOW.
        if code == 0xC000_0004 || code == 0xC000_0023 || code == 0x8000_0005 {
            let bytes = (returned as usize).max(words.len() * size_of::<u64>() + 1024);
            if bytes > 1_048_576 {
                break None;
            }
            words.resize(bytes.div_ceil(size_of::<u64>()), 0);
            continue;
        }
        break None;
    };
    result
}

/// True when `OpenProcess` failed because the PID no longer names a process
/// (`ERROR_INVALID_PARAMETER`). Access denied is different: that process is
/// alive and the caller must not treat it as dead.
fn process_already_gone(error: &windows_core::Error) -> bool {
    const ERROR_INVALID_PARAMETER_HRESULT: u32 = 0x8007_0057;
    error.code().0 as u32 == ERROR_INVALID_PARAMETER_HRESULT
}

/// The `--user-data-dir` value from a WebView2 command line.
///
/// The value may be quoted. The flag must start a token; a substring such as
/// `C:\p\wv` inside `C:\p\wv2` is not a match (acceptance compares the whole
/// normalized path, never a substring).

fn user_data_dir_argument(command: &str) -> Option<String> {
    const FLAG: &str = "--user-data-dir=";
    let lowered = command.to_ascii_lowercase();
    let mut search = 0;
    while let Some(position) = lowered[search..].find(FLAG) {
        let start = search + position;
        let starts_token = start == 0
            || command[..start]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        if starts_token {
            let value = &command[start + FLAG.len()..];
            if let Some(quoted) = value.strip_prefix('"') {
                return quoted.find('"').map(|end| quoted[..end].to_string());
            }
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            return Some(value[..end].to_string());
        }
        search = start + FLAG.len();
    }
    None
}

/// Canonical, case-folded comparison form for a Windows path.
///
/// Both sides of the ownership comparison go through this, so 8.3 names,
/// `\\?\` prefixes, forward slashes, trailing separators, and case cannot make
/// two different directories compare equal.
fn normalize_windows_path(path: &std::path::Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = canonical.to_string_lossy().replace('/', "\\");
    text.trim_end_matches('\\').to_lowercase()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShutdownStatus {
    Draining,
    Completed {
        graceful: bool,
        elapsed: std::time::Duration,
    },
}

/// Test-facing view of the lifecycle's environment state.
#[cfg(test)]
pub(super) enum EnvironmentReadiness {
    Creating,
    Ready,
    Failed(String),
}

/// How long the event loop may drain after `request_shutdown` before the
/// browser is terminated.
/// Hang backstop, not a graceful-exit budget. Graceful completion is the
/// `BrowserProcessExited` event (or a signaled browser handle), and the
/// browser exits on its own after its last controller is closed and this
/// environment is released. This deadline exists only so a wedged browser
/// cannot hang shutdown forever; reaching it is a defect and the fallback
/// terminates the browser and reports non-graceful.
const GRACEFUL_SHUTDOWN_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
/// Budget for the fallback wait on the held process handles.
const HANDLE_WAIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);
/// Budget for the `Drop` backstop wait. `Drop` never pumps messages.
const DROP_HANDLE_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

struct ProcessOpenFailure {
    pid: u32,
    /// Read by the teardown test. Production only records it.
    #[cfg_attr(not(test), allow(dead_code))]
    error: windows_core::Error,
}

/// Windows WebView2 lifecycle. One machine owns the environment and every
/// held browser handle, so shutdown is defined for every state.
///
/// `Creating` means `CreateCoreWebView2Environment` is still in flight and no
/// browser process can exist yet. A controller creation in flight lives in
/// `Live` and counts as draining: WebView2 may already have launched the
/// browser even though `CreateFinished` has not been delivered, so a pending
/// creation must never report `Done`.
#[derive(Default)]
enum WebViewLifecycle {
    #[default]
    Creating,
    Live(LiveRuntime),
    Draining {
        runtime: LiveRuntime,
        started: std::time::Instant,
        deadline: std::time::Instant,
    },
    /// Shutdown began while the environment creation was still pending: the
    /// browser processes exist without a `LiveRuntime`. The slot-verified
    /// processes are tracked directly and terminated at the deadline, so
    /// `Creating` can never report `Done` while a tree is alive.
    DrainingCreating {
        started: std::time::Instant,
        deadline: std::time::Instant,
        tracked: Vec<TrackedProcess>,
        open_failures: Vec<ProcessOpenFailure>,
        /// The environment completion callback released its environment, so
        /// no further browser process can appear.
        creation_finished: bool,
    },
    /// Shutdown completed. The environment is released; the process handles
    /// and last sync failures are retained as teardown evidence until the
    /// platform drops.
    Done {
        graceful: bool,
        elapsed: std::time::Duration,
        evidence: DrainEvidence,
    },
    Failed(EnvironmentInitError),
}

/// Post-shutdown evidence: every handle observed before teardown, plus the
/// last `GetProcessInfos` and `OpenProcess` failures. Retaining the handles
/// lets a caller prove that each one is signaled after `Done`.
#[derive(Default)]
#[cfg_attr(not(test), allow(dead_code))]
struct DrainEvidence {
    tracked: Vec<TrackedProcess>,
    open_failures: Vec<ProcessOpenFailure>,
    process_info_error: Option<windows_core::Error>,
    trace: String,
}

impl DrainEvidence {
    fn take_from(runtime: &mut LiveRuntime) -> Self {
        Self {
            tracked: std::mem::take(&mut runtime.tracked),
            open_failures: std::mem::take(&mut runtime.open_failures),
            process_info_error: runtime.process_info_error.take(),
            trace: runtime.trace_text(),
        }
    }
}

impl WebViewLifecycle {
    fn live(&self) -> Option<&LiveRuntime> {
        match self {
            Self::Live(runtime) => Some(runtime),
            Self::Draining { runtime, .. } => Some(runtime),
            Self::Creating
            | Self::DrainingCreating { .. }
            | Self::Done { .. }
            | Self::Failed(_) => None,
        }
    }

    fn live_mut(&mut self) -> Option<&mut LiveRuntime> {
        match self {
            Self::Live(runtime) => Some(runtime),
            Self::Draining { runtime, .. } => Some(runtime),
            Self::Creating
            | Self::DrainingCreating { .. }
            | Self::Done { .. }
            | Self::Failed(_) => None,
        }
    }

    #[cfg(test)]
    fn evidence(&self) -> Option<&DrainEvidence> {
        match self {
            Self::Done { evidence, .. } => Some(evidence),
            _ => None,
        }
    }

    fn environment(&self) -> Option<&ICoreWebView2Environment> {
        self.live().and_then(|runtime| runtime.environment.as_ref())
    }
}

/// Environment and browser handles held from environment-ready until shutdown
/// completes.
struct LiveRuntime {
    /// Released once shutdown starts, in WebView2's documented order
    /// (close every controller, release the environment, keep pumping). The
    /// browser is a shared process; an environment is a client of it.
    environment: Option<ICoreWebView2Environment>,
    /// `--user-data-dir` used by every process of this WebView2 tree. The
    /// Drop/deadline backstops use it to identify a browser that WebView2's
    /// own process list does not report yet.
    profile_root: Option<std::path::PathBuf>,
    browser_exited_token: Option<i64>,
    process_infos_token: Option<i64>,
    browser_pid: Option<u32>,
    /// More than one process named this environment's profile as a browser
    /// candidate. Ambiguous ownership disables termination: killing the wrong
    /// candidate would break another live instance sharing the profile.
    browser_exited: bool,
    /// Shutdown trace, in milliseconds since `request_shutdown` began.
    requested_at: Option<std::time::Instant>,
    environment_released_at: Option<std::time::Instant>,
    browser_exited_at: Option<std::time::Instant>,
    handle_exited_at: Option<std::time::Instant>,
    /// Controller creations still in flight. A pending creation may already
    /// have launched the browser, so it keeps shutdown in `Draining`.
    pending_creations: usize,
    /// Last `GetProcessInfos` / `Count` / `GetValueAtIndex` / `ProcessId` /
    /// `Kind` failure. Empty after a successful sync.
    process_info_error: Option<windows_core::Error>,
    /// PIDs whose `OpenProcess` failed. Absent from `tracked`, and not treated as exited.
    open_failures: Vec<ProcessOpenFailure>,
    tracked: Vec<TrackedProcess>,
}

impl LiveRuntime {
    fn new(
        environment: ICoreWebView2Environment,
        profile_root: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            environment: Some(environment),
            profile_root,
            browser_exited_token: None,
            process_infos_token: None,
            browser_pid: None,
            browser_exited: false,
            requested_at: None,
            environment_released_at: None,
            browser_exited_at: None,
            handle_exited_at: None,
            pending_creations: 0,
            process_info_error: None,
            open_failures: Vec::new(),
            tracked: Vec::new(),
        }
    }

    fn open_tracked(&mut self, pid: u32) {
        match TrackedProcess::open_observed(pid) {
            Ok(proc) => {
                self.open_failures.retain(|failure| failure.pid != pid);
                self.tracked.retain(|p| p.pid != pid);
                self.tracked.push(proc);
            }
            Err(error) if process_already_gone(&error) => {
                // The PID vanished between the snapshot and the open. It is
                // not a live process that escaped tracking, so it must not
                // hold graceful completion back until the deadline.
                tracing::debug!(pid, "WebView2 process exited before its handle was opened");
            }
            Err(error) => {
                tracing::warn!(pid, %error, "failed to open WebView2 process handle");
                self.open_failures.retain(|failure| failure.pid != pid);
                self.open_failures.push(ProcessOpenFailure { pid, error });
            }
        }
    }

    /// Track an owned non-browser process (renderer, GPU, utility, crashpad)
    /// with a `SYNCHRONIZE` handle.
    fn track_process(&mut self, pid: u32) {
        if pid == 0 {
            return;
        }
        if self.tracked.iter().any(|p| p.pid == pid) {
            return;
        }
        self.open_tracked(pid);
    }

    /// Record `pid` as one of this environment's browsers. Ownership is the
    /// exclusively locked slot: every type-less `msedgewebview2.exe` whose
    /// command line names this slot's `EBWebView` is ours, so every candidate
    /// is tracked and may be terminated at the deadline; `browser_pid` keeps
    /// the first for the exit-event evidence.
    fn record_browser(&mut self, pid: u32) {
        if pid == 0 {
            return;
        }
        self.browser_pid.get_or_insert(pid);
        if self.tracked.iter().any(|p| p.pid == pid && p.can_terminate) {
            return;
        }
        self.tracked.retain(|p| p.pid != pid);
        let Some(expected) = self
            .profile_root
            .as_ref()
            .map(|root| normalize_windows_path(&root.join("EBWebView")))
        else {
            // Windows always leases a slot; without one nothing may be killed.
            self.open_tracked(pid);
            return;
        };
        match TrackedProcess::open_verified_browser(pid, &expected) {
            Ok(Some(process)) => {
                self.open_failures.retain(|failure| failure.pid != pid);
                self.tracked.push(process);
            }
            // A browser that denies PROCESS_TERMINATE or cannot be verified is
            // still observable through a SYNCHRONIZE handle. Losing only the
            // kill right must not turn a clean browser exit into a fallback.
            Ok(None) | Err(_) => {
                self.tracked.retain(|p| p.pid != pid);
                self.open_tracked(pid);
            }
        }
    }

    fn track_browser(&mut self, browser_pid: u32) {
        self.record_browser(browser_pid);
    }

    /// Adopt the browser PID a controller reports only when this process
    /// launched it. On a shared user-data directory WebView2 serves the
    /// controller from a browser another live instance started; that browser
    /// is not ours to wait on or terminate.
    fn adopt_reported_browser(&mut self, browser_pid: u32) {
        // The controller is served by the browser of this process's
        // exclusively locked profile slot; ownership is by construction.
        self.track_browser(browser_pid);
    }

    /// True when a browser process exists or may exist: a recorded browser
    /// PID, any held handle, or a controller creation that WebView2 may have
    /// already backed with a browser process.
    fn may_have_browser(&self) -> bool {
        self.browser_pid.is_some() || self.pending_creations > 0 || !self.tracked.is_empty()
    }

    /// Every owned process is dead and no live PID escaped tracking. This is
    /// the shutdown contract: when it holds, the profile directory is
    /// releasable.
    fn shutdown_settled(&self) -> bool {
        self.open_failures.is_empty() && self.tracked.iter().all(TrackedProcess::is_signaled)
    }

    fn browser_handle_exited(&self) -> bool {
        self.browser_pid.is_some_and(|pid| {
            self.tracked
                .iter()
                .find(|process| process.pid == pid)
                .is_some_and(TrackedProcess::is_signaled)
        })
    }

    /// Identify the browser independently of WebView2's process list.
    ///
    /// A browser that has not finished its handshake is absent from
    /// `GetProcessInfos`, but its `msedgewebview2.exe` process already exists.
    /// Ownership is a typed fact, not a heuristic:
    ///
    /// - the process's parent chain reaches this process (this process
    ///   launched it), and
    /// - with a configured profile, its `--user-data-dir` argument names
    ///   exactly `<profile_root>\EBWebView` (case-insensitive canonical path,
    ///   never a substring).
    ///
    /// The browser is the owned process whose parent is this process and whose
    /// command line has no `--type=`. A shared profile's browser was launched
    /// by another instance, so its parent chain does not reach us and it is
    /// neither waited on nor killed. Two browser candidates are ambiguous:
    /// neither is recorded, so the fallback cannot terminate the wrong tree.
    fn identify_browser_from_processes(&mut self) {
        use windows::Win32::System::Threading::GetCurrentProcessId;

        // The profile slot is exclusively locked by this process, so every
        // WebView2 process whose --user-data-dir is exactly this slot's
        // EBWebView directory is ours. No parent-chain, PID-reuse, or
        // shared-browser heuristics are needed, and no non-WebView2 image is
        // ever considered.
        // SAFETY: `GetCurrentProcessId` has no preconditions and cannot fail.
        let current = unsafe { GetCurrentProcessId() };
        let rows = enumerate_process_images();
        // Windows always leases a slot, so the slot's EBWebView directory is
        // the exact ownership token. Without one there is nothing ours.
        let Some(expected) = self
            .profile_root
            .as_ref()
            .map(|root| normalize_windows_path(&root.join("EBWebView")))
        else {
            return;
        };
        let mut browser_candidates = Vec::new();
        let mut owned_processes = Vec::new();
        for (pid, _parent_pid, image) in &rows {
            if *pid == 0 || *pid == current || !image.eq_ignore_ascii_case("msedgewebview2.exe") {
                continue;
            }
            let Some(command) = process_command_line(*pid) else {
                continue;
            };
            let Some(actual) = user_data_dir_argument(&command)
                .map(|dir| normalize_windows_path(std::path::Path::new(&dir)))
            else {
                continue;
            };
            if actual != expected {
                continue;
            }
            let is_browser = !command.to_ascii_lowercase().contains("--type=");
            if is_browser {
                browser_candidates.push(*pid);
            } else {
                owned_processes.push(*pid);
            }
        }
        for browser in browser_candidates {
            self.record_browser(browser);
        }
        for pid in owned_processes {
            self.track_process(pid);
        }
    }

    /// Remove the WebView2 event handlers while the environment is alive.
    fn detach_handlers(&mut self) {
        let Some(environment) = &self.environment else {
            return;
        };
        if let Some(token) = self.browser_exited_token.take()
            && let Ok(env5) = environment.cast::<ICoreWebView2Environment5>()
        {
            let _ = unsafe { env5.remove_BrowserProcessExited(token) };
        }
        if let Some(token) = self.process_infos_token.take()
            && let Ok(env8) = environment.cast::<ICoreWebView2Environment8>()
        {
            let _ = unsafe { env8.remove_ProcessInfosChanged(token) };
        }
    }

    /// Release this environment's reference to the browser. Handlers are
    /// detached first; `GetProcessInfos` stops working, and the process-table
    /// scan plus the held handles carry shutdown from here.
    fn release_environment(&mut self) {
        if self.environment.take().is_some() {
            self.environment_released_at = Some(std::time::Instant::now());
        }
    }

    fn trace_text(&self) -> String {
        let Some(started) = self.requested_at else {
            return "trace=not-requested".to_string();
        };
        let ms = |at: Option<std::time::Instant>| {
            at.map(|at| at.saturating_duration_since(started).as_millis())
                .map_or_else(|| "-".to_string(), |ms| ms.to_string())
        };
        format!(
            "trace_ms(request={} released={} event={} handle={})",
            ms(Some(started)),
            ms(self.environment_released_at),
            ms(self.browser_exited_at),
            ms(self.handle_exited_at),
        )
    }

    fn terminate_browser_and_wait_handles(&self, budget: std::time::Duration) {
        // Every terminate-capable handle is a slot-verified browser; a second
        // type-less browser naming the same exclusive slot is ours too.
        for process in self.tracked.iter().filter(|process| process.can_terminate) {
            process.terminate();
        }
        let handles: Vec<_> = self.tracked.iter().map(|proc| proc.handle).collect();
        wait_for_process_handles(&handles, budget);
    }
}

/// Wait until every handle is signaled or `budget` expires.
///
/// One deadline covers the whole set: `MAXIMUM_WAIT_OBJECTS` is 64 and a
/// WebView2 tree is far smaller, so the chunks share one budget instead of
/// multiplying the worst case by the chunk count. Callers that only need the
/// processes gone use this instead of a `yield_now` spin.
fn wait_for_process_handles(
    handles: &[windows::Win32::Foundation::HANDLE],
    budget: std::time::Duration,
) {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForMultipleObjects;

    const MAXIMUM_WAIT_OBJECTS: usize = 64;
    let deadline = std::time::Instant::now() + budget;
    for chunk in handles.chunks(MAXIMUM_WAIT_OBJECTS) {
        if chunk.is_empty() {
            continue;
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        let timeout = u32::try_from(remaining.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: every handle was opened with `PROCESS_SYNCHRONIZE` and is
        // still owned by the caller's tracked set. `bWaitAll` returns when
        // every handle in the chunk is signaled, or when the budget expires.
        let waited = unsafe { WaitForMultipleObjects(chunk, true, timeout) };
        if waited != WAIT_OBJECT_0 {
            tracing::warn!(
                ?waited,
                count = chunk.len(),
                "owned process handles were not all signaled before the wait budget"
            );
        }
    }
}

/// Wake the owner event loop when the drained WebView2 processes exit.
///
/// This is the exit path's event: the owner loop blocks on its own events
/// (instead of polling the pump at a fixed interval) and runs the shutdown
/// state machine when this waiter signals. It opens `SYNCHRONIZE` handles by
/// PID inside its own thread, so no platform-owned handle crosses threads and
/// the waiter cannot outlive them. The wait budget is the graceful deadline;
/// a missed wake is still bounded because the owner loop also waits until the
/// platform's `shutdown_deadline`.
fn spawn_shutdown_waker(wake: WebViewWake, pids: Vec<u32>, deadline: std::time::Instant) {
    let budget = deadline.saturating_duration_since(std::time::Instant::now());
    let spawned = std::thread::Builder::new()
        .name("webview2-shutdown-wake".to_owned())
        .spawn(move || {
            let tracked: Vec<TrackedProcess> = pids
                .iter()
                .filter_map(|pid| TrackedProcess::open_observed(*pid).ok())
                .collect();
            let handles: Vec<windows::Win32::Foundation::HANDLE> =
                tracked.iter().map(|process| process.handle).collect();
            if !handles.is_empty() {
                wait_for_process_handles(&handles, budget);
            }
            wake.notify();
        });
    if spawned.is_err() {
        tracing::warn!(
            "could not start the WebView2 shutdown waker; the exit wait holds until the shutdown deadline"
        );
    }
}

fn sync_process_infos(lifecycle: &Rc<RefCell<WebViewLifecycle>>) -> windows_core::Result<()> {
    // The environment is cloned first so the collection walk can hold the
    // lifecycle mutably. A clone of a COM interface is one `AddRef`.
    let env8 = lifecycle
        .borrow()
        .environment()
        .and_then(|environment| environment.cast::<ICoreWebView2Environment8>().ok());
    let Some(env8) = env8 else {
        return Ok(());
    };
    let collection = unsafe { env8.GetProcessInfos() }.map_err(|error| {
        record_process_info_error(lifecycle, &error);
        tracing::warn!(%error, "ICoreWebView2Environment8::GetProcessInfos failed");
        error
    })?;
    let mut count = 0u32;
    unsafe { collection.Count(&mut count) }.map_err(|error| {
        record_process_info_error(lifecycle, &error);
        tracing::warn!(%error, "ICoreWebView2ProcessInfoCollection::Count failed");
        error
    })?;
    let mut index_error = None;
    // Snapshot the environment's process list without holding the lifecycle
    // borrow: `GetProcessInfos` and the per-index calls are COM calls on an
    // STA, and a reentrant `ProcessInfosChanged` / `BrowserProcessExited`
    // callback would otherwise panic on an active `borrow_mut`.
    let mut observed: Vec<(u32, bool)> = Vec::new();
    for i in 0..count {
        let info = match unsafe { collection.GetValueAtIndex(i) } {
            Ok(info) => info,
            Err(error) => {
                tracing::warn!(%error, index = i, "ICoreWebView2ProcessInfoCollection::GetValueAtIndex failed");
                index_error = Some(error);
                continue;
            }
        };
        let mut pid = 0i32;
        if let Err(error) = unsafe { info.ProcessId(&mut pid) } {
            tracing::warn!(%error, index = i, "ICoreWebView2ProcessInfo::ProcessId failed");
            index_error = Some(error);
            continue;
        }
        if pid <= 0 {
            continue;
        }
        // `GetProcessInfos` is the only synchronous source of the browser PID
        // before controller creation completes. Recording it here closes the
        // window in which a pending creation had launched the browser but
        // `browser_pid` was still None.
        let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
        let is_browser = match unsafe { info.Kind(&mut kind) } {
            Ok(()) => kind == COREWEBVIEW2_PROCESS_KIND_BROWSER,
            Err(error) => {
                tracing::warn!(%error, index = i, "ICoreWebView2ProcessInfo::Kind failed");
                index_error = Some(error);
                false
            }
        };
        observed.push((pid as u32, is_browser));
    }
    // The environment belongs to this process's exclusive profile slot, so
    // every process it reports is ours to wait on; the browser is the one
    // WebView2 marks BROWSER, and no other instance can share the slot.
    {
        let mut state = lifecycle.borrow_mut();
        let Some(runtime) = state.live_mut() else {
            return Ok(());
        };
        runtime.process_info_error = None;
        for (pid, is_browser) in observed {
            if is_browser {
                runtime.track_browser(pid);
            } else {
                runtime.track_process(pid);
            }
        }
        if let Some(error) = &index_error {
            runtime.process_info_error = Some(error.clone());
        }
    }
    match index_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn record_process_info_error(
    lifecycle: &Rc<RefCell<WebViewLifecycle>>,
    error: &windows_core::Error,
) {
    if let Some(runtime) = lifecycle.borrow_mut().live_mut() {
        runtime.process_info_error = Some(error.clone());
    }
}

/// Identify the browser for a kill path: first through WebView2's own process
/// list, then through the process table and user-data-dir scan. The second
/// pass is what makes the Drop backstop and the deadline fallback work while a
/// controller creation is still in flight and `GetProcessInfos` reports
/// nothing.
fn identify_browser(lifecycle: &Rc<RefCell<WebViewLifecycle>>) {
    let _ = sync_process_infos(lifecycle);
    if let Some(runtime) = lifecycle.borrow_mut().live_mut() {
        runtime.identify_browser_from_processes();
    }
}

/// Track every WebView2 process whose command line names exactly this slot's
/// `EBWebView` directory, without an environment handle.
///
/// Environment creation can launch the browser and its helpers before the
/// completion callback fires; a shutdown in that window must drain them.
fn track_slot_processes(
    slot_directory: &std::path::Path,
    tracked: &mut Vec<TrackedProcess>,
    open_failures: &mut Vec<ProcessOpenFailure>,
) {
    use windows::Win32::System::Threading::GetCurrentProcessId;

    let expected = normalize_windows_path(&slot_directory.join("EBWebView"));
    // SAFETY: `GetCurrentProcessId` has no preconditions and cannot fail.
    let current = unsafe { GetCurrentProcessId() };
    for (pid, _parent, image) in enumerate_process_images() {
        if pid == 0 || pid == current || !image.eq_ignore_ascii_case("msedgewebview2.exe") {
            continue;
        }
        let Some(command) = process_command_line(pid) else {
            continue;
        };
        let Some(actual) = user_data_dir_argument(&command)
            .map(|dir| normalize_windows_path(std::path::Path::new(&dir)))
        else {
            continue;
        };
        if actual != expected {
            continue;
        }
        if tracked.iter().any(|process| process.pid == pid) {
            continue;
        }
        let is_browser = !command.to_ascii_lowercase().contains("--type=");
        if is_browser {
            match TrackedProcess::open_verified_browser(pid, &expected) {
                Ok(Some(process)) => tracked.push(process),
                Ok(None) => {}
                Err(error) if process_already_gone(&error) => {}
                Err(error) => open_failures.push(ProcessOpenFailure { pid, error }),
            }
        } else {
            match TrackedProcess::open_observed(pid) {
                Ok(process) => tracked.push(process),
                Err(error) if process_already_gone(&error) => {}
                Err(error) => open_failures.push(ProcessOpenFailure { pid, error }),
            }
        }
    }
}

/// The draining state one process-handle waiter was armed for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShutdownWakerKey {
    deadline: std::time::Instant,
    pids: Vec<u32>,
}

struct WindowsPlatformResources {
    // Field order is significant: queued WebView2 completions and host
    // DirectComposition trees drop before the shared composition device and
    // the WebView2 environment held by `lifecycle`.
    completions: Rc<RefCell<Vec<BackendEvent<WindowsWebView>>>>,
    hosts: HashMap<HostWindowId, HostComposition>,
    composition_device: Result<IDCompositionDevice, HostRegistrationError>,
    lifecycle: Rc<RefCell<WebViewLifecycle>>,
    wake: WebViewWake,
    /// One armed process-handle waiter per draining state. Its thread owns no
    /// platform memory: it opens `SYNCHRONIZE` handles by PID, waits on them
    /// with the existing helper, and wakes the owner event loop. The key
    /// prevents duplicate waiters while the tracked set is unchanged.
    shutdown_waker: Option<ShutdownWakerKey>,
    /// Held for the platform's lifetime so the slot stays exclusively ours
    /// until teardown has released every process of the tree. Declared last
    /// so it drops after `lifecycle` and its teardown.
    profile_slot: Option<Rc<crate::profile_slot::ProfileSlot>>,
}

impl Drop for WindowsPlatformResources {
    fn drop(&mut self) {
        // No-pump backstop: never run a nested PeekMessageW loop in Drop.
        // Event-loop callers drive `request_shutdown()` + `poll_shutdown()`.
        self.completions.borrow_mut().clear();
        self.hosts.clear();
        // The backstop must identify the browser itself: a controller creation
        // may have launched it, and WebView2's process list may still be empty.
        identify_browser(&self.lifecycle);
        // Moving the state to `Done` releases the environment after the
        // bounded teardown below. A creation completion that lands after this
        // point sees `Done` and must not install a controller.
        let state = std::mem::replace(
            &mut *self.lifecycle.borrow_mut(),
            WebViewLifecycle::Done {
                graceful: false,
                elapsed: std::time::Duration::ZERO,
                evidence: DrainEvidence::default(),
            },
        );
        match state {
            WebViewLifecycle::Live(mut runtime) => {
                if !runtime.browser_exited && runtime.may_have_browser() {
                    runtime.detach_handlers();
                    runtime.terminate_browser_and_wait_handles(DROP_HANDLE_BUDGET);
                }
            }
            WebViewLifecycle::Draining { mut runtime, .. } => {
                if !runtime.browser_exited {
                    runtime.detach_handlers();
                    runtime.terminate_browser_and_wait_handles(DROP_HANDLE_BUDGET);
                }
            }
            WebViewLifecycle::DrainingCreating {
                tracked,
                creation_finished,
                ..
            } => {
                for process in &tracked {
                    process.terminate();
                }
                let handles: Vec<_> = tracked.iter().map(|process| process.handle).collect();
                wait_for_process_handles(&handles, DROP_HANDLE_BUDGET);
                let _ = creation_finished;
            }
            // No `request_shutdown`: the Drop backstop must still identify
            // and terminate the slot's processes. The browser is not visible
            // in WebView2's process list yet, so scan the process table by the
            // exact --user-data-dir, the same identification the live path
            // uses once the environment exists.
            WebViewLifecycle::Creating | WebViewLifecycle::Failed(_) => {
                if let Some(slot) = self.profile_slot.as_deref() {
                    let mut tracked = Vec::new();
                    let mut open_failures = Vec::new();
                    track_slot_processes(slot.directory(), &mut tracked, &mut open_failures);
                    for process in &tracked {
                        process.terminate();
                    }
                    let handles: Vec<_> = tracked.iter().map(|process| process.handle).collect();
                    wait_for_process_handles(&handles, DROP_HANDLE_BUDGET);
                }
            }
            WebViewLifecycle::Done { .. } => {}
        }
    }
}

pub(crate) struct WindowsPlatform {
    // Keeps all COM, DirectComposition, and WebView2 resources strictly ahead
    // of `ComApartment` so future fields cannot land after `CoUninitialize`.
    scoped: ApartmentScoped<WindowsPlatformResources, Option<ComApartment>>,
    /// Tests inject a short backstop for the forced-fallback cycle so the
    /// suite does not wait out the production hang backstop.
    #[cfg(test)]
    shutdown_deadline_override: Option<std::time::Duration>,
}

impl WindowsPlatform {
    /// The WebView2 visual lives in a topmost DirectComposition tree above the
    /// wgpu surface. Pointer input is forwarded; keyboard reaches the focused
    /// WebView2 through its host HWND.
    pub(crate) const fn capabilities() -> crate::WebViewCapabilities {
        crate::WebViewCapabilities::available(
            crate::WebViewEngineId::WebView2,
            crate::WebViewPresentationModel::CompositionVisual,
            crate::WebViewInputRouting::Mixed,
        )
    }

    pub(crate) fn runtime_availability() -> crate::WebViewRuntimeAvailability {
        // SAFETY: `GetAvailableCoreWebView2BrowserVersionString` accepts a null
        // folder pointer to probe the system-installed WebView2 runtime and
        // allocates `*mut PWSTR` via `CoTaskMemAlloc`, which `webview2_string`
        // frees through `CoTaskMemPWSTR`.
        match webview2_string(|version| unsafe {
            GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), version)
        }) {
            Ok(version) if !version.is_empty() => {
                crate::WebViewRuntimeAvailability::Available(Self::capabilities())
            }
            Ok(_) => crate::WebViewRuntimeAvailability::Unavailable {
                compiled: Self::capabilities(),
                reason: "Microsoft Edge WebView2 runtime version string was empty".to_owned(),
            },
            Err(error) => crate::WebViewRuntimeAvailability::Unavailable {
                compiled: Self::capabilities(),
                reason: format!("Microsoft Edge WebView2 runtime unavailable: {error}"),
            },
        }
    }

    pub(crate) fn new(config: WebViewSystemConfig, wake: WebViewWake) -> Self {
        let lifecycle = Rc::new(RefCell::new(WebViewLifecycle::default()));
        match ComApartment::initialize() {
            Ok(apartment) => {
                // Windows always leases a profile slot: ownership is the
                // locked directory, so an instance that names no root would
                // have no way to identify its browser tree. Derive the
                // platform default root instead.
                let profile_root = config
                    .profile_root
                    .clone()
                    .or_else(crate::model::default_profile_root);
                let profile_slot = match profile_root.as_deref() {
                    Some(root) => match crate::profile_slot::ProfileSlot::acquire(
                        root,
                        config.profile_slot_policy,
                    ) {
                        Ok(slot) => Some(Rc::new(slot)),
                        Err(error) => {
                            *lifecycle.borrow_mut() = WebViewLifecycle::Failed(
                                EnvironmentInitError::ProfileSlotUnavailable(error.to_string()),
                            );
                            None
                        }
                    },
                    None => {
                        *lifecycle.borrow_mut() =
                            WebViewLifecycle::Failed(EnvironmentInitError::ProfileSlotUnavailable(
                                "no webview profile root is available on this host".to_owned(),
                            ));
                        None
                    }
                };
                let slot_failed = matches!(&*lifecycle.borrow(), WebViewLifecycle::Failed(_));
                if !slot_failed
                    && let Err(error) = start_environment_creation(
                        profile_slot.as_ref().map(|slot| slot.directory()),
                        lifecycle.clone(),
                        wake.clone(),
                    )
                {
                    *lifecycle.borrow_mut() = WebViewLifecycle::Failed(error);
                }
                // A software-independent DComp device is sufficient because
                // WebView2 owns the content supplied to each child visual.
                let composition_device = unsafe { DCompositionCreateDevice2(None::<&IUnknown>) }
                    .map_err(|error| {
                        HostRegistrationError::CompositionDeviceUnavailable(error.code())
                    });
                Self {
                    #[cfg(test)]
                    shutdown_deadline_override: None,
                    scoped: ApartmentScoped::new(
                        WindowsPlatformResources {
                            completions: Rc::new(RefCell::new(Vec::new())),
                            hosts: HashMap::new(),
                            composition_device,
                            lifecycle,
                            wake,
                            shutdown_waker: None,
                            profile_slot,
                        },
                        Some(apartment),
                    ),
                }
            }
            Err(hresult) => {
                *lifecycle.borrow_mut() =
                    WebViewLifecycle::Failed(EnvironmentInitError::ComInitFailed(hresult));
                Self {
                    #[cfg(test)]
                    shutdown_deadline_override: None,
                    scoped: ApartmentScoped::new(
                        WindowsPlatformResources {
                            completions: Rc::new(RefCell::new(Vec::new())),
                            hosts: HashMap::new(),
                            composition_device: Err(HostRegistrationError::ComInitFailed(hresult)),
                            lifecycle,
                            wake,
                            shutdown_waker: None,
                            profile_slot: None,
                        },
                        None,
                    ),
                }
            }
        }
    }

    /// Arm one process-handle waiter for the current draining state.
    ///
    /// The owner event loop no longer polls: this waiter wakes it when every
    /// tracked process has exited, or at the graceful deadline so the
    /// terminate backstop runs. The key is (deadline, pids), so a child
    /// discovered by a later poll gets its own waiter without duplicating the
    /// current one.
    fn ensure_shutdown_waker(&mut self) {
        let resources = &mut self.scoped.resources;
        let key = {
            let state = resources.lifecycle.borrow();
            match &*state {
                WebViewLifecycle::Draining {
                    runtime, deadline, ..
                } => {
                    let mut pids: Vec<u32> =
                        runtime.tracked.iter().map(|process| process.pid).collect();
                    if let Some(pid) = runtime.browser_pid {
                        pids.push(pid);
                    }
                    pids.sort_unstable();
                    pids.dedup();
                    Some(ShutdownWakerKey {
                        deadline: *deadline,
                        pids,
                    })
                }
                WebViewLifecycle::DrainingCreating {
                    tracked, deadline, ..
                } => {
                    let mut pids: Vec<u32> = tracked.iter().map(|process| process.pid).collect();
                    pids.sort_unstable();
                    pids.dedup();
                    Some(ShutdownWakerKey {
                        deadline: *deadline,
                        pids,
                    })
                }
                WebViewLifecycle::Creating
                | WebViewLifecycle::Live(_)
                | WebViewLifecycle::Done { .. }
                | WebViewLifecycle::Failed(_) => None,
            }
        };
        let Some(key) = key else {
            resources.shutdown_waker = None;
            return;
        };
        if resources.shutdown_waker.as_ref() == Some(&key) {
            return;
        }
        if !key.pids.is_empty() {
            spawn_shutdown_waker(resources.wake.clone(), key.pids.clone(), key.deadline);
        }
        resources.shutdown_waker = Some(key);
    }

    /// Begin event-loop-driven graceful WebView2 shutdown.
    ///
    /// The lifecycle is defined for every state. `Creating` cannot own a
    /// browser; a `Live` runtime with no browser and no pending creation
    /// completes immediately; a pending controller creation is treated as
    /// draining because WebView2 may already have launched the browser.
    /// `GetProcessInfos` is read synchronously so the browser PID is known
    /// before the first event-loop poll.
    pub(super) fn request_shutdown(&mut self) -> ShutdownStatus {
        use std::time::{Duration, Instant};

        #[cfg(test)]
        let graceful_deadline = self
            .shutdown_deadline_override
            .unwrap_or(GRACEFUL_SHUTDOWN_DEADLINE);
        #[cfg(not(test))]
        let graceful_deadline = GRACEFUL_SHUTDOWN_DEADLINE;
        let resources = &mut self.scoped.resources;
        resources.completions.borrow_mut().clear();
        resources.hosts.clear();

        // A controller creation may have launched the browser without having
        // delivered `CreateFinished`. Resolve the browser PID now, through
        // WebView2's list and the process-table scan.
        identify_browser(&resources.lifecycle);
        let mut state = resources.lifecycle.borrow_mut();
        let current = std::mem::replace(&mut *state, WebViewLifecycle::Creating);
        let (next, status) = match current {
            WebViewLifecycle::Creating => {
                // A pending environment creation counts as draining: WebView2
                // may already have launched the browser and its helpers even
                // though no completion has been delivered. Track the
                // slot-verified processes; the completion callback marks the
                // creation finished and releases its environment.
                let mut tracked = Vec::new();
                let mut open_failures = Vec::new();
                if let Some(slot) = resources.profile_slot.as_deref() {
                    track_slot_processes(slot.directory(), &mut tracked, &mut open_failures);
                }
                let started = Instant::now();
                (
                    WebViewLifecycle::DrainingCreating {
                        started,
                        deadline: started + graceful_deadline,
                        tracked,
                        open_failures,
                        creation_finished: false,
                    },
                    ShutdownStatus::Draining,
                )
            }
            WebViewLifecycle::Failed(error) => {
                // The creation finished with an error: a held or exhausted
                // slot, a synchronous environment-creation failure (no
                // WebView2 runtime), a COM init failure, or a completed
                // callback error. No environment exists and no creation is in
                // flight, so there is nothing to drain and the 30 s backstop
                // must not run. The typed init error stays in the trace.
                let mut evidence = DrainEvidence::default();
                evidence.trace = format!("environment-init-failed: {error}");
                (
                    WebViewLifecycle::Done {
                        graceful: true,
                        elapsed: Duration::ZERO,
                        evidence,
                    },
                    ShutdownStatus::Completed {
                        graceful: true,
                        elapsed: Duration::ZERO,
                    },
                )
            }
            WebViewLifecycle::DrainingCreating {
                started,
                deadline,
                tracked,
                open_failures,
                creation_finished,
            } => (
                WebViewLifecycle::DrainingCreating {
                    started,
                    deadline,
                    tracked,
                    open_failures,
                    creation_finished,
                },
                ShutdownStatus::Draining,
            ),
            WebViewLifecycle::Live(mut runtime) => {
                if !runtime.may_have_browser() {
                    runtime.detach_handlers();
                    let evidence = DrainEvidence::take_from(&mut runtime);
                    let status = ShutdownStatus::Completed {
                        graceful: true,
                        elapsed: Duration::ZERO,
                    };
                    (
                        WebViewLifecycle::Done {
                            graceful: true,
                            elapsed: Duration::ZERO,
                            evidence,
                        },
                        status,
                    )
                } else {
                    if let Some(pid) = runtime.browser_pid {
                        runtime.track_browser(pid);
                    }
                    let started = Instant::now();
                    runtime.requested_at = Some(started);
                    // Documented shutdown order: every controller is closed
                    // (the caller dropped them), then this environment's
                    // browser reference is released, then the event loop keeps
                    // pumping. Holding an environment is holding a client.
                    runtime.detach_handlers();
                    runtime.release_environment();
                    (
                        WebViewLifecycle::Draining {
                            runtime,
                            started,
                            deadline: started + graceful_deadline,
                        },
                        ShutdownStatus::Draining,
                    )
                }
            }
            WebViewLifecycle::Draining {
                runtime,
                started,
                deadline,
            } => (
                WebViewLifecycle::Draining {
                    runtime,
                    started,
                    deadline,
                },
                ShutdownStatus::Draining,
            ),
            WebViewLifecycle::Done {
                graceful,
                elapsed,
                evidence,
            } => (
                WebViewLifecycle::Done {
                    graceful,
                    elapsed,
                    evidence,
                },
                ShutdownStatus::Completed { graceful, elapsed },
            ),
        };
        *state = next;
        status
    }

    /// Advance event-loop-driven shutdown without running a nested message pump.
    pub(super) fn poll_shutdown(&mut self) -> ShutdownStatus {
        use std::time::Instant;

        let resources = &mut self.scoped.resources;
        // Refresh the owned process table while the browser is still alive: a
        // child that appears after the last `ProcessInfosChanged` delivery
        // must be tracked before its parent can exit. The refresh is a
        // toolhelp/command-line scan only (no COM); running the full COM sync
        // on every poll starves the pump that delivers the browser-exit event.
        let at_deadline = {
            let state = resources.lifecycle.borrow();
            match &*state {
                WebViewLifecycle::Draining { deadline, .. }
                | WebViewLifecycle::DrainingCreating { deadline, .. } => {
                    Instant::now() >= *deadline
                }
                WebViewLifecycle::Creating
                | WebViewLifecycle::Live(_)
                | WebViewLifecycle::Done { .. }
                | WebViewLifecycle::Failed(_) => false,
            }
        };
        let refresh = {
            let state = resources.lifecycle.borrow();
            matches!(
                &*state,
                WebViewLifecycle::Draining { .. } | WebViewLifecycle::DrainingCreating { .. }
            )
        };
        if refresh {
            let mut state = resources.lifecycle.borrow_mut();
            if let WebViewLifecycle::DrainingCreating {
                tracked,
                open_failures,
                ..
            } = &mut *state
                && let Some(slot) = resources.profile_slot.as_deref()
            {
                track_slot_processes(slot.directory(), tracked, open_failures);
            }
        }
        if at_deadline {
            identify_browser(&resources.lifecycle);
        } else if refresh && let Some(runtime) = resources.lifecycle.borrow_mut().live_mut() {
            // The environment is released while draining, so this is a
            // toolhelp/command-line scan only (no COM call). The browser now
            // exits in a few hundred milliseconds; scanning each poll is what
            // catches a child spawned just before the exit.
            runtime.identify_browser_from_processes();
        }
        let mut state = resources.lifecycle.borrow_mut();
        let current = std::mem::replace(&mut *state, WebViewLifecycle::Creating);
        let (next, status) = match current {
            WebViewLifecycle::Done {
                graceful,
                elapsed,
                evidence,
            } => (
                WebViewLifecycle::Done {
                    graceful,
                    elapsed,
                    evidence,
                },
                ShutdownStatus::Completed { graceful, elapsed },
            ),
            WebViewLifecycle::DrainingCreating {
                started,
                deadline,
                tracked,
                open_failures,
                creation_finished,
            } => {
                let now = Instant::now();
                let settled = creation_finished
                    && open_failures.is_empty()
                    && tracked.iter().all(TrackedProcess::is_signaled);
                if settled {
                    let elapsed = started.elapsed();
                    let evidence = DrainEvidence {
                        tracked,
                        open_failures,
                        process_info_error: None,
                        trace: "environment-creation".to_string(),
                    };
                    (
                        WebViewLifecycle::Done {
                            graceful: true,
                            elapsed,
                            evidence,
                        },
                        ShutdownStatus::Completed {
                            graceful: true,
                            elapsed,
                        },
                    )
                } else if now >= deadline {
                    // The environment creation is still pending or a helper
                    // did not exit after its environment was released: kill
                    // the slot-verified processes and report the deadline.
                    for process in &tracked {
                        process.terminate();
                    }
                    let handles: Vec<_> = tracked.iter().map(|process| process.handle).collect();
                    wait_for_process_handles(&handles, DROP_HANDLE_BUDGET);
                    let elapsed = started.elapsed();
                    let evidence = DrainEvidence {
                        tracked,
                        open_failures,
                        process_info_error: None,
                        trace: "environment-creation-deadline".to_string(),
                    };
                    (
                        WebViewLifecycle::Done {
                            graceful: false,
                            elapsed,
                            evidence,
                        },
                        ShutdownStatus::Completed {
                            graceful: false,
                            elapsed,
                        },
                    )
                } else {
                    (
                        WebViewLifecycle::DrainingCreating {
                            started,
                            deadline,
                            tracked,
                            open_failures,
                            creation_finished,
                        },
                        ShutdownStatus::Draining,
                    )
                }
            }
            WebViewLifecycle::Draining {
                mut runtime,
                started,
                deadline,
            } => {
                let now = Instant::now();
                // The browser is gone when its exit event fired or when its
                // held handle is signaled. `Done` additionally requires every
                // owned process handle to be signaled and no live PID to have
                // escaped tracking: only then is the profile directory
                // releasable, and only then does `Done` keep its contract.
                let browser_gone = runtime.browser_exited || runtime.browser_handle_exited();
                if browser_gone && runtime.handle_exited_at.is_none() {
                    runtime.handle_exited_at = Some(Instant::now());
                }
                if browser_gone && runtime.shutdown_settled() {
                    runtime.detach_handlers();
                    let elapsed = started.elapsed();
                    let evidence = DrainEvidence::take_from(&mut runtime);
                    (
                        WebViewLifecycle::Done {
                            graceful: true,
                            elapsed,
                            evidence,
                        },
                        ShutdownStatus::Completed {
                            graceful: true,
                            elapsed,
                        },
                    )
                } else if now >= deadline {
                    tracing::warn!(
                        elapsed = ?started.elapsed(),
                        browser_pid = ?runtime.browser_pid,
                        browser_exited = runtime.browser_exited,
                        pending_creations = runtime.pending_creations,
                        tracked = runtime.tracked.len(),
                        unsignaled = ?runtime
                            .tracked
                            .iter()
                            .filter(|process| !process.is_signaled())
                            .map(|process| process.pid)
                            .collect::<Vec<_>>(),
                        "WebView2 BrowserProcessExited did not fire within the shutdown deadline; terminating the browser and waiting on tracked handles"
                    );
                    runtime.detach_handlers();
                    runtime.terminate_browser_and_wait_handles(HANDLE_WAIT_BUDGET);
                    let elapsed = started.elapsed();
                    let evidence = DrainEvidence::take_from(&mut runtime);
                    (
                        WebViewLifecycle::Done {
                            graceful: false,
                            elapsed,
                            evidence,
                        },
                        ShutdownStatus::Completed {
                            graceful: false,
                            elapsed,
                        },
                    )
                } else {
                    (
                        WebViewLifecycle::Draining {
                            runtime,
                            started,
                            deadline,
                        },
                        ShutdownStatus::Draining,
                    )
                }
            }
            WebViewLifecycle::Creating => (WebViewLifecycle::Creating, ShutdownStatus::Draining),
            WebViewLifecycle::Live(runtime) => {
                (WebViewLifecycle::Live(runtime), ShutdownStatus::Draining)
            }
            WebViewLifecycle::Failed(error) => {
                // A poll can observe Failed when no request preceded it. No
                // environment exists and no creation is in flight, so the
                // only correct outcome is immediate completion.
                let mut evidence = DrainEvidence::default();
                evidence.trace = format!("environment-init-failed: {error}");
                (
                    WebViewLifecycle::Done {
                        graceful: true,
                        elapsed: std::time::Duration::ZERO,
                        evidence,
                    },
                    ShutdownStatus::Completed {
                        graceful: true,
                        elapsed: std::time::Duration::ZERO,
                    },
                )
            }
        };
        *state = next;
        status
    }

    #[cfg(test)]
    pub(super) fn set_shutdown_deadline_override(&mut self, deadline: Option<std::time::Duration>) {
        self.shutdown_deadline_override = deadline;
    }

    #[cfg(test)]
    pub(super) fn tracked_handle_count(&self) -> usize {
        let state = self.scoped.resources.lifecycle.borrow();
        if let Some(runtime) = state.live() {
            runtime.tracked.len()
        } else {
            state
                .evidence()
                .map_or(0, |evidence| evidence.tracked.len())
        }
    }

    #[cfg(test)]
    pub(super) fn all_tracked_handles_signaled(&self) -> bool {
        let state = self.scoped.resources.lifecycle.borrow();
        if let Some(runtime) = state.live() {
            runtime.tracked.iter().all(TrackedProcess::is_signaled)
        } else {
            state
                .evidence()
                .is_none_or(|evidence| evidence.tracked.iter().all(TrackedProcess::is_signaled))
        }
    }

    /// Facts a failing teardown assertion prints: which processes were held,
    /// whether each was signaled, and which open/sync errors kept the product
    /// from declaring graceful completion.
    #[cfg(test)]
    pub(super) fn profile_slot_directory(&self) -> Option<std::path::PathBuf> {
        self.scoped
            .resources
            .profile_slot
            .as_ref()
            .map(|slot| slot.directory().to_path_buf())
    }

    #[cfg(test)]
    pub(super) fn shutdown_diagnostics(&self) -> String {
        let state = self.scoped.resources.lifecycle.borrow();
        if let Some(runtime) = state.live() {
            return format!(
                "state=live browser_pid={:?} exited={} pending={} tracked={:?} open_failures={} info_error={:?} {}",
                runtime.browser_pid,
                runtime.browser_exited,
                runtime.pending_creations,
                runtime
                    .tracked
                    .iter()
                    .map(|process| (process.pid, process.is_signaled()))
                    .collect::<Vec<_>>(),
                runtime.open_failures.len(),
                runtime
                    .process_info_error
                    .as_ref()
                    .map(|error| error.message()),
                runtime.trace_text(),
            );
        }
        match state.evidence() {
            Some(evidence) => format!(
                "state=done tracked={:?} open_failures={} info_error={:?} {}",
                evidence
                    .tracked
                    .iter()
                    .map(|process| (process.pid, process.is_signaled()))
                    .collect::<Vec<_>>(),
                evidence.open_failures.len(),
                evidence
                    .process_info_error
                    .as_ref()
                    .map(|error| error.message()),
                evidence.trace,
            ),
            None => "state=no-runtime".to_string(),
        }
    }

    #[cfg(test)]
    pub(super) fn browser_pid(&self) -> Option<u32> {
        self.scoped
            .resources
            .lifecycle
            .borrow()
            .live()
            .and_then(|runtime| runtime.browser_pid)
    }

    #[cfg(test)]
    pub(super) fn pending_creations(&self) -> usize {
        self.scoped
            .resources
            .lifecycle
            .borrow()
            .live()
            .map_or(0, |runtime| runtime.pending_creations)
    }

    #[cfg(test)]
    pub(super) fn process_open_failures(&self) -> Vec<(u32, String)> {
        let state = self.scoped.resources.lifecycle.borrow();
        let failures = if let Some(runtime) = state.live() {
            &runtime.open_failures
        } else if let Some(evidence) = state.evidence() {
            &evidence.open_failures
        } else {
            return Vec::new();
        };
        failures
            .iter()
            .map(|failure| (failure.pid, failure.error.to_string()))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn process_info_error(&self) -> Option<String> {
        let state = self.scoped.resources.lifecycle.borrow();
        let error = if let Some(runtime) = state.live() {
            runtime.process_info_error.as_ref()
        } else if let Some(evidence) = state.evidence() {
            evidence.process_info_error.as_ref()
        } else {
            None
        };
        error.map(ToString::to_string)
    }

    #[cfg(test)]
    pub(super) fn environment_readiness(&self) -> EnvironmentReadiness {
        match &*self.scoped.resources.lifecycle.borrow() {
            WebViewLifecycle::Creating => EnvironmentReadiness::Creating,
            WebViewLifecycle::Failed(error) => EnvironmentReadiness::Failed(error.to_string()),
            WebViewLifecycle::Live(_)
            | WebViewLifecycle::Draining { .. }
            | WebViewLifecycle::DrainingCreating { .. }
            | WebViewLifecycle::Done { .. } => EnvironmentReadiness::Ready,
        }
    }

    fn try_register_host(
        &mut self,
        id: HostWindowId,
        host: WebViewHost,
    ) -> Result<HostRegistration, HostRegistrationError> {
        let Some(hwnd) = Self::hwnd(&host) else {
            return Err(HostRegistrationError::MissingHwnd);
        };
        let resources = &mut self.scoped.resources;
        if resources
            .hosts
            .get(&id)
            .is_some_and(|existing| existing.hwnd == hwnd)
        {
            return Ok(HostRegistration::Unchanged);
        }
        let device = resources
            .composition_device
            .as_ref()
            .map_err(|error| *error)?
            .clone();
        let composition = HostComposition::new(hwnd, device)
            .map_err(HostRegistrationError::CompositionTargetFailed)?;
        if resources.hosts.insert(id, composition).is_some() {
            Ok(HostRegistration::Replaced)
        } else {
            Ok(HostRegistration::Added)
        }
    }

    fn start_controller_creation(
        &mut self,
        request: PlatformCreateRequest,
        generation: WebViewGeneration,
        host_id: HostWindowId,
    ) -> Result<(), String> {
        let resources = &self.scoped.resources;
        let environment = {
            let mut state = resources.lifecycle.borrow_mut();
            match &mut *state {
                WebViewLifecycle::Live(runtime) => {
                    // A creation in flight may already have launched the
                    // browser; count it before the COM call so shutdown
                    // cannot report Done over it.
                    runtime.pending_creations += 1;
                    match runtime.environment.clone() {
                        Some(environment) => environment,
                        None => {
                            return Err("WebView2 environment was already released".to_owned());
                        }
                    }
                }
                WebViewLifecycle::Creating => {
                    return Err("WebView2 environment is still being created".to_owned());
                }
                WebViewLifecycle::Failed(error) => return Err(error.to_string()),
                WebViewLifecycle::Draining { .. }
                | WebViewLifecycle::DrainingCreating { .. }
                | WebViewLifecycle::Done { .. } => {
                    return Err("WebView2 shutdown is in progress".to_owned());
                }
            }
        };
        let host = resources
            .hosts
            .get(&host_id)
            .ok_or_else(|| format!("host {host_id:?} has no registered HWND"))?;
        let (visual, clip) = host.add_webview_visual().map_err(|e| e.to_string())?;
        let environment10: ICoreWebView2Environment10 = environment.cast().map_err(|error| {
            format!("installed WebView2 runtime lacks controller options: {error}")
        })?;
        let options = unsafe { environment10.CreateCoreWebView2ControllerOptions() }
            .map_err(|error| format!("failed to create WebView2 controller options: {error}"))?;
        let (profile, private) = match request.storage() {
            StoragePartition::Persistent(profile) => (*profile, false),
            StoragePartition::Ephemeral(profile) => (*profile, true),
        };
        unsafe {
            options
                .SetProfileName(&HSTRING::from(format!("neomacs-{}", profile.get())))
                .and_then(|()| options.SetIsInPrivateModeEnabled(private))
                .map_err(|error| format!("failed to configure WebView2 profile: {error}"))?;
        }
        let hwnd = host.hwnd;
        let completions = resources.completions.clone();
        let view_wake = resources.wake.clone();
        let completion_wake = resources.wake.clone();
        let lifecycle = resources.lifecycle.clone();
        let id = request.id();
        let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
            move |status, composition| {
                // This creation is no longer in flight, whatever the result.
                // If shutdown started while it was pending, the composition
                // controller must be released instead of published, or the
                // browser cannot exit.
                let creation_allowed = {
                    let mut state = lifecycle.borrow_mut();
                    match &mut *state {
                        WebViewLifecycle::Live(runtime) => {
                            runtime.pending_creations = runtime.pending_creations.saturating_sub(1);
                            true
                        }
                        WebViewLifecycle::Draining { runtime, .. } => {
                            runtime.pending_creations = runtime.pending_creations.saturating_sub(1);
                            false
                        }
                        _ => false,
                    }
                };
                let result = if !creation_allowed {
                    Err("WebView2 shutdown is in progress".to_owned())
                } else {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        status
                            .map_err(|error| {
                                format!("failed to create WebView2 composition controller: {error}")
                            })
                            .and_then(|()| {
                                composition.ok_or_else(|| {
                                    "WebView2 returned no composition controller".to_owned()
                                })
                            })
                            .and_then(|composition| {
                                WindowsWebView::from_composition_controller(
                                    request,
                                    generation,
                                    host_id,
                                    hwnd,
                                    visual,
                                    clip,
                                    composition,
                                    view_wake,
                                )
                            })
                    }))
                    .unwrap_or_else(|_| {
                        Err("WebView2 controller completion callback panicked".to_owned())
                    });
                    match result {
                        Ok(view) => {
                            let mut state = lifecycle.borrow_mut();
                            match &mut *state {
                                WebViewLifecycle::Live(runtime) => {
                                    let mut pid = 0u32;
                                    if unsafe { view.core.BrowserProcessId(&mut pid) }.is_ok()
                                        && pid > 0
                                    {
                                        runtime.adopt_reported_browser(pid);
                                    }
                                    Ok(view)
                                }
                                WebViewLifecycle::Draining { .. }
                                | WebViewLifecycle::DrainingCreating { .. }
                                | WebViewLifecycle::Done { .. } => {
                                    drop(state);
                                    // Releasing the controller lets the
                                    // browser finish exiting.
                                    drop(view);
                                    Err("WebView2 shutdown is in progress".to_owned())
                                }
                                WebViewLifecycle::Creating | WebViewLifecycle::Failed(_) => {
                                    Ok(view)
                                }
                            }
                        }
                        Err(error) => Err(error),
                    }
                };
                completions.borrow_mut().push(BackendEvent::CreateFinished {
                    id,
                    generation,
                    result,
                });
                completion_wake.notify();
                Ok(())
            },
        ));
        if let Err(error) = unsafe {
            environment10
                .CreateCoreWebView2CompositionControllerWithOptions(hwnd, &options, &handler)
        } {
            // The completion callback will not run; give the pending count back.
            if let Some(runtime) = resources.lifecycle.borrow_mut().live_mut() {
                runtime.pending_creations = runtime.pending_creations.saturating_sub(1);
            }
            return Err(format!(
                "failed to start WebView2 composition controller creation: {error}"
            ));
        }
        Ok(())
    }

    fn hwnd(host: &WebViewHost) -> Option<HWND> {
        let handle = host.window().window_handle().ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return None;
        };
        Some(HWND(handle.hwnd.get() as *mut c_void))
    }
}

impl Platform for WindowsPlatform {
    type Host = WebViewHost;
    type PendingCreate = PendingWindowsView;
    type View = WindowsWebView;

    fn register_host(&mut self, id: HostWindowId, host: Self::Host) -> HostRegistration {
        match self.try_register_host(id, host) {
            Ok(registration) => registration,
            Err(error) => {
                tracing::error!(?id, %error, "WebView2 host registration unavailable");
                HostRegistration::Unavailable
            }
        }
    }

    fn unregister_host(&mut self, host: HostWindowId) {
        self.scoped.resources.hosts.remove(&host);
    }

    fn missing_prerequisites(&self, _request: &PlatformCreateRequest) -> MissingPrerequisites {
        match &*self.scoped.resources.lifecycle.borrow() {
            WebViewLifecycle::Creating => MissingPrerequisites::RUNTIME,
            WebViewLifecycle::Live(_)
            | WebViewLifecycle::Draining { .. }
            | WebViewLifecycle::DrainingCreating { .. }
            | WebViewLifecycle::Done { .. }
            | WebViewLifecycle::Failed(_) => MissingPrerequisites::empty(),
        }
    }

    fn begin_create(
        &mut self,
        request: PlatformCreateRequest,
    ) -> Result<CreateOutcome<Self::View, Self::PendingCreate>, String> {
        match &*self.scoped.resources.lifecycle.borrow() {
            WebViewLifecycle::Creating => {
                return Err("WebView2 environment is still being created".to_owned());
            }
            WebViewLifecycle::Live(_) => {}
            WebViewLifecycle::Draining { .. }
            | WebViewLifecycle::DrainingCreating { .. }
            | WebViewLifecycle::Done { .. } => {
                return Err("WebView2 shutdown is in progress".to_owned());
            }
            WebViewLifecycle::Failed(error) => return Err(error.to_string()),
        }
        match request.relationship() {
            BrowsingRelationship::Independent | BrowsingRelationship::Related(_) => {}
        }
        Ok(CreateOutcome::Pending(
            PendingWindowsView::AwaitingPresentation(request),
        ))
    }

    fn drain_events(&mut self) -> Vec<BackendEvent<Self::View>> {
        if let Some(slot) = self.scoped.resources.profile_slot.as_deref() {
            slot.refresh_heartbeat();
        }
        std::mem::take(&mut *self.scoped.resources.completions.borrow_mut())
    }

    fn activate_pending(
        &mut self,
        generation: WebViewGeneration,
        pending: &mut Self::PendingCreate,
        presentation: PlatformPresentation<'_>,
    ) -> Result<Option<Self::View>, String> {
        match presentation {
            PlatformPresentation::Hidden => Ok(None),
            PlatformPresentation::Visible { host, .. } => {
                let PendingWindowsView::AwaitingPresentation(request) =
                    std::mem::replace(pending, PendingWindowsView::CreatingController)
                else {
                    return Ok(None);
                };
                self.start_controller_creation(request, generation, host)?;
                Ok(None)
            }
        }
    }

    fn service_view(
        &mut self,
        _id: WebViewId,
        _generation: WebViewGeneration,
        view: &mut Self::View,
    ) -> Vec<WebViewEvent> {
        view.service_events()
    }

    fn update(&mut self, view: &mut Self::View, update: PlatformUpdate<'_>) -> Result<(), String> {
        match update {
            PlatformUpdate::ModelSize(size) => view.set_model_size(size),
            PlatformUpdate::Navigation(target) => view.update_navigation(target),
            PlatformUpdate::History(action) => view.history(action),
            PlatformUpdate::StopLoading => view.stop_loading(),
            PlatformUpdate::AdjustZoom(delta) => view.adjust_zoom(delta),
            PlatformUpdate::Find(action) => view.find(action),
            PlatformUpdate::SetCookieStorageFile(path) => {
                // WebView2 manages cookies inside the profile user data directory.
                tracing::debug!(
                    path = %path.display(),
                    "ignoring custom cookie storage file on Windows WebView2"
                );
                Ok(())
            }
            PlatformUpdate::SyntheticKeyPress(key) => view.send_synthetic_key_press(key),
            PlatformUpdate::EvaluateScript(request) => view.evaluate_script(request),
            PlatformUpdate::Focus(FocusIntent::Focus) => view.focus(),
            PlatformUpdate::Focus(FocusIntent::Blur) => {
                if let Some(host) = self.scoped.resources.hosts.get(&view.host) {
                    let _ = unsafe { SetFocus(Some(host.hwnd)) };
                }
                Ok(())
            }
        }
    }

    fn input(
        &mut self,
        _generation: WebViewGeneration,
        view: &mut Self::View,
        input: WebViewInput,
    ) -> Result<(), String> {
        view.send_input(input)
    }

    fn present(
        &mut self,
        _generation: WebViewGeneration,
        view: &mut Self::View,
        presentation: PlatformPresentation<'_>,
    ) -> Result<(), String> {
        let hosts = &self.scoped.resources.hosts;
        match presentation {
            PlatformPresentation::Hidden => {
                let host = hosts
                    .get(&view.host)
                    .ok_or_else(|| format!("host {:?} is no longer registered", view.host))?;
                view.hide(host)
            }
            PlatformPresentation::Visible {
                host: requested,
                placement,
            } => {
                let next = hosts
                    .get(&requested)
                    .ok_or_else(|| format!("host {requested:?} has no registered HWND"))?;
                let logical_host_changed = requested != view.host;
                let native_host_changed = next.hwnd != view.host_hwnd;
                if logical_host_changed || native_host_changed {
                    // When only the native HWND changed, registration already
                    // released the old HostComposition.  A logical host move
                    // can still detach explicitly from the registered old
                    // root before attaching to the next one.
                    if logical_host_changed && let Some(old) = hosts.get(&view.host) {
                        unsafe { old.root.RemoveVisual(&view.visual) }.map_err(|error| {
                            format!("failed to detach WebView2 from its old host: {error}")
                        })?;
                    }
                    unsafe {
                        next.root
                            .AddVisual(&view.visual, true, None::<&IDCompositionVisual>)
                            .and_then(|()| view.controller.SetParentWindow(next.hwnd))
                            .and_then(|()| next.device.Commit())
                            .map_err(|error| {
                                format!("failed to migrate WebView2 to its new host: {error}")
                            })?;
                    }
                    view.host = requested;
                    view.host_hwnd = next.hwnd;
                }
                view.present(next, placement)
            }
        }
    }

    fn close(&mut self, view: Self::View) {
        if let Some(host) = self.scoped.resources.hosts.get(&view.host) {
            let _ = unsafe {
                host.root
                    .RemoveVisual(&view.visual)
                    .and_then(|()| host.device.Commit())
            };
        }
    }

    fn drive_shutdown(&mut self) -> bool {
        // Shutdown has not been requested in `Creating`, `Live`, or a failed
        // environment; `Draining` and `Done` are already in flight.
        let needs_request = !matches!(
            &*self.scoped.resources.lifecycle.borrow(),
            WebViewLifecycle::Draining { .. } | WebViewLifecycle::Done { .. }
        );
        if needs_request && matches!(self.request_shutdown(), ShutdownStatus::Completed { .. }) {
            return true;
        }
        let done = matches!(self.poll_shutdown(), ShutdownStatus::Completed { .. });
        if !done {
            self.ensure_shutdown_waker();
        }
        done
    }

    fn shutdown_deadline(&self) -> Option<std::time::Instant> {
        let state = self.scoped.resources.lifecycle.borrow();
        match &*state {
            WebViewLifecycle::Draining { deadline, .. }
            | WebViewLifecycle::DrainingCreating { deadline, .. } => Some(*deadline),
            WebViewLifecycle::Creating
            | WebViewLifecycle::Live(_)
            | WebViewLifecycle::Done { .. }
            | WebViewLifecycle::Failed(_) => None,
        }
    }
}

fn start_environment_creation(
    user_data_folder: Option<&std::path::Path>,
    lifecycle: Rc<RefCell<WebViewLifecycle>>,
    wake: WebViewWake,
) -> Result<(), EnvironmentInitError> {
    let user_data_folder = user_data_folder.map(std::path::Path::to_path_buf);
    let browser_profile = user_data_folder.clone();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |status, environment| {
            let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                status
                    .map_err(|error| EnvironmentInitError::CreateEnvironmentFailed(error.code()))
                    .and_then(|()| environment.ok_or(EnvironmentInitError::MissingEnvironment))
            }))
            .unwrap_or(Err(EnvironmentInitError::CallbackPanicked));
            match next {
                Ok(environment) => {
                    // Shutdown began while the environment was being created:
                    // mark the creation finished, release the just-created
                    // environment (dropping it is what makes any browser it
                    // launched exit) and let the drain poll conclude.
                    if let WebViewLifecycle::DrainingCreating {
                        creation_finished, ..
                    } = &mut *lifecycle.borrow_mut()
                    {
                        *creation_finished = true;
                        wake.notify();
                        return Ok(());
                    }
                    // Shutdown completed while the environment was being
                    // created: release the environment and stay Done.
                    if matches!(
                        &*lifecycle.borrow(),
                        WebViewLifecycle::Draining { .. }
                            | WebViewLifecycle::Done { .. }
                            | WebViewLifecycle::Failed(_)
                    ) {
                        wake.notify();
                        return Ok(());
                    }
                    let mut runtime =
                        LiveRuntime::new(environment.clone(), browser_profile.clone());
                    if let Ok(env5) = environment.cast::<ICoreWebView2Environment5>() {
                        let exited_lc = lifecycle.clone();
                        let exited_handler = BrowserProcessExitedEventHandler::create(Box::new(
                            move |_sender, args| {
                                // Only the browser we attached, and only a
                                // normal exit, completes graceful shutdown.
                                // An earlier crash must not skip the wait.
                                let Some(args) = args else {
                                    return Ok(());
                                };
                                let mut pid = 0u32;
                                if unsafe { args.BrowserProcessId(&mut pid) }.is_err() {
                                    return Ok(());
                                }
                                let mut kind = COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND::default();
                                if unsafe { args.BrowserProcessExitKind(&mut kind) }.is_err() {
                                    return Ok(());
                                }
                                if kind != COREWEBVIEW2_BROWSER_PROCESS_EXIT_KIND_NORMAL {
                                    return Ok(());
                                }
                                if let Some(runtime) = exited_lc.borrow_mut().live_mut()
                                    && runtime.browser_pid == Some(pid)
                                {
                                    runtime.browser_exited = true;
                                    runtime.browser_exited_at = Some(std::time::Instant::now());
                                }
                                Ok(())
                            },
                        ));
                        let mut token = 0i64;
                        match unsafe { env5.add_BrowserProcessExited(&exited_handler, &mut token) }
                        {
                            Ok(()) => runtime.browser_exited_token = Some(token),
                            Err(error) => {
                                tracing::warn!(%error, "failed to subscribe to WebView2 BrowserProcessExited");
                            }
                        }
                    }
                    if let Ok(env8) = environment.cast::<ICoreWebView2Environment8>() {
                        let infos_lc = lifecycle.clone();
                        let infos_handler = ProcessInfosChangedEventHandler::create(Box::new(
                            move |sender, _args| {
                                if let Some(sender) = sender
                                    && let Ok(env8) = sender.cast::<ICoreWebView2Environment8>()
                                {
                                    let _ = sync_process_infos(&infos_lc);
                                    let _ = env8;
                                }
                                Ok(())
                            },
                        ));
                        let mut token = 0i64;
                        match unsafe { env8.add_ProcessInfosChanged(&infos_handler, &mut token) } {
                            Ok(()) => runtime.process_infos_token = Some(token),
                            Err(error) => {
                                tracing::warn!(%error, "failed to subscribe to WebView2 ProcessInfosChanged");
                            }
                        }
                    }
                    *lifecycle.borrow_mut() = WebViewLifecycle::Live(runtime);
                    let _ = sync_process_infos(&lifecycle);
                }
                Err(error) => {
                    // The creation completed with an error. When the drain is
                    // waiting for it, mark the creation finished so the
                    // tracked processes are waited on and the drain can
                    // conclude; never clobber an already draining or finished
                    // lifecycle with Failed.
                    let mut state = lifecycle.borrow_mut();
                    let transition = match &mut *state {
                        WebViewLifecycle::DrainingCreating {
                            creation_finished, ..
                        } => {
                            *creation_finished = true;
                            None
                        }
                        WebViewLifecycle::Draining { .. }
                        | WebViewLifecycle::Done { .. }
                        | WebViewLifecycle::Failed(_) => None,
                        WebViewLifecycle::Creating | WebViewLifecycle::Live(_) => {
                            Some(WebViewLifecycle::Failed(error))
                        }
                    };
                    if let Some(next) = transition {
                        *state = next;
                    }
                }
            }
            wake.notify();
            Ok(())
        },
    ));
    unsafe {
        match user_data_folder {
            Some(path) => CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(path.as_path()),
                None::<&ICoreWebView2EnvironmentOptions>,
                &handler,
            ),
            None => CreateCoreWebView2Environment(&handler),
        }
        .map_err(|error| EnvironmentInitError::CreateEnvironmentFailed(error.code()))?;
    }
    Ok(())
}

fn mouse_modifiers(modifiers: WebViewModifiers) -> COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS {
    let mut result = COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE;
    if modifiers.contains(WebViewModifiers::CONTROL) {
        result |= COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL;
    }
    if modifiers.contains(WebViewModifiers::SHIFT) {
        result |= COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT;
    }
    result
}

fn mouse_button(
    button: PointerButton,
    state: ButtonState,
) -> Result<
    (
        COREWEBVIEW2_MOUSE_EVENT_KIND,
        u32,
        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS,
    ),
    String,
> {
    let (down, up, data, held) = match button {
        PointerButton::Primary => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN,
            COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP,
            0,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON,
        ),
        PointerButton::Middle => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOWN,
            COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_UP,
            0,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON,
        ),
        PointerButton::Secondary => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN,
            COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_UP,
            0,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON,
        ),
        PointerButton::Back => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN,
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP,
            1 << 16,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON1,
        ),
        PointerButton::Forward => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN,
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP,
            2 << 16,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON2,
        ),
        PointerButton::Other(button) => {
            return Err(format!("WebView2 cannot represent pointer button {button}"));
        }
    };
    Ok((
        match state {
            ButtonState::Pressed => down,
            ButtonState::Released => up,
        },
        data,
        match state {
            ButtonState::Pressed => held,
            ButtonState::Released => COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE,
        },
    ))
}

fn webview_point(point: WebContentPoint, scale: RawPixelScale) -> POINT {
    let (x, y) = scale.point(point);
    POINT { x, y }
}

fn wheel_data(delta: f32) -> u32 {
    let signed = round_i32(delta).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    u32::from(signed as u16) << 16
}

fn round_i32(value: f32) -> i32 {
    value.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

#[cfg(test)]
#[path = "tests/windows_test.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/native_geometry_test.rs"]
mod native_geometry_test;
