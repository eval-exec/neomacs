//! Windows backend using WebView2's composition controller.
//!
//! A composition controller does not create a child HWND. Its WebView visual
//! is inserted into a DirectComposition tree above the wgpu surface, while
//! pointer input is forwarded explicitly through `SendMouseInput`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    BrowserProcessExitedEventHandler, CoTaskMemPWSTR,
    CreateCoreWebView2CompositionControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    FocusChangedEventHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    ProcessFailedEventHandler, ProcessInfosChangedEventHandler,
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
    BackendEvent, CreateOutcome, HostRegistration, MissingPrerequisites, NavigationMilestone,
    Platform, PlatformCreateRequest, PlatformPresentation, PlatformUpdate,
};
use crate::{
    BrowsingRelationship, ButtonState, FocusIntent, HistoryAction, HostWindowId, NavigationTarget,
    PointerButton, ScriptError, ScriptWorld, StoragePartition, WebContentPoint, WebProcessFailure,
    WebValue, WebViewEvent, WebViewGeneration, WebViewHost, WebViewId, WebViewInput,
    WebViewModifiers, WebViewScrollDelta, WebViewSystemConfig, WebViewWake,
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

#[derive(Debug, Clone, Copy)]
pub(super) enum EnvironmentInitError {
    ComInitFailed(HRESULT),
    CreateEnvironmentFailed(HRESULT),
    MissingEnvironment,
    CallbackPanicked,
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
            Self::CallbackPanicked => {
                write!(f, "WebView2 environment completion callback panicked")
            }
        }
    }
}

enum WindowsEnvironmentState {
    Creating,
    Ready(ICoreWebView2Environment),
    Failed(EnvironmentInitError),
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
    navigation_starting_token: i64,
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
            navigation_starting_token: 0,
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

    fn update_navigation(&self, target: &NavigationTarget) -> Result<(), String> {
        match target {
            NavigationTarget::Uri(uri) => unsafe {
                self.core.Navigate(&HSTRING::from(uri))
            },
            NavigationTarget::Html { contents, base_uri } => {
                if base_uri.is_some() {
                    return Err(
                        "WebView2 NavigateToString cannot assign an HTML base URI; use a URI or file target"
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

    fn history(&self, action: HistoryAction) -> Result<(), String> {
        unsafe {
            match action {
                HistoryAction::Back => self.core.GoBack(),
                HistoryAction::Forward => self.core.GoForward(),
                HistoryAction::Reload => self.core.Reload(),
            }
        }
        .map_err(|error| format!("WebView2 history operation failed: {error}"))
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
        let id = self.id;
        let generation = self.generation;
        let navigation_starting =
            NavigationStartingEventHandler::create(Box::new(move |_sender, _args| {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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

        let navigation_events = self.events.clone();
        let navigation_wake = self.wake.clone();
        let navigation =
            NavigationCompletedEventHandler::create(Box::new(move |_sender, _args| {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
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
                title,
            });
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
/// `E_ACCESSDENIED`, and crashpad is omitted from `GetProcessInfos`, so a Job
/// Object cannot cover the WebView2 tree. Instead we open `SYNCHRONIZE` handles
/// to every observed runtime PID (from `BrowserProcessId`, `GetProcessInfos`,
/// `ProcessInfosChanged`, and `CreateToolhelp32Snapshot` child scan) so
/// teardown can verify real handle signaling (`WAIT_OBJECT_0`) and fall back to
/// terminating the browser handle + bounded handle wait if `BrowserProcessExited`
/// does not arrive before the deadline.
struct TrackedProcess {
    pid: u32,
    handle: windows::Win32::Foundation::HANDLE,
    can_terminate: bool,
}

impl TrackedProcess {
    fn open(pid: u32, can_terminate: bool) -> windows_core::Result<Self> {
        use windows::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        };

        let access = if can_terminate {
            PROCESS_SYNCHRONIZE | PROCESS_TERMINATE
        } else {
            PROCESS_SYNCHRONIZE
        };
        // SAFETY: `pid` is a process identifier; we open only the minimal
        // synchronization (and browser termination) rights and close on Drop.
        let handle = unsafe { OpenProcess(access, false, pid) }?;
        Ok(Self {
            pid,
            handle,
            can_terminate,
        })
    }

    fn is_signaled(&self) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;

        // SAFETY: `self.handle` is a live process handle with `PROCESS_SYNCHRONIZE`.
        unsafe { WaitForSingleObject(self.handle, 0) == WAIT_OBJECT_0 }
    }

    fn wait_bounded(&self, timeout_ms: u32) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;

        // SAFETY: `self.handle` is a live process handle with `PROCESS_SYNCHRONIZE`.
        unsafe { WaitForSingleObject(self.handle, timeout_ms) == WAIT_OBJECT_0 }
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

fn collect_child_pids(parent_pid: u32) -> Vec<u32> {
    use std::mem::size_of;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let mut out = Vec::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok() {
        loop {
            if entry.th32ParentProcessID == parent_pid && entry.th32ProcessID != 0 {
                out.push(entry.th32ProcessID);
            }
            if unsafe { Process32NextW(snapshot, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snapshot) };
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShutdownStatus {
    Draining,
    Completed {
        graceful: bool,
        elapsed: std::time::Duration,
    },
}

#[derive(Default)]
enum ShutdownState {
    #[default]
    Running,
    Draining {
        started: std::time::Instant,
    },
    Completed {
        graceful: bool,
        elapsed: std::time::Duration,
    },
}

#[derive(Default)]
struct WebViewLifecycle {
    browser_pid: Option<u32>,
    browser_exited: bool,
    browser_exited_token: Option<i64>,
    process_infos_token: Option<i64>,
    tracked: Vec<TrackedProcess>,
    shutdown: ShutdownState,
}

impl WebViewLifecycle {
    fn track_pid(&mut self, pid: u32, is_browser: bool) {
        if pid == 0 {
            return;
        }
        if is_browser {
            self.browser_pid = Some(pid);
        }
        if let Some(existing) = self.tracked.iter().find(|p| p.pid == pid)
            && (!is_browser || existing.can_terminate)
        {
            return;
        }
        match TrackedProcess::open(pid, is_browser) {
            Ok(proc) => {
                self.tracked.retain(|p| p.pid != pid);
                self.tracked.push(proc);
            }
            Err(error) => {
                tracing::warn!(pid, is_browser, %error, "failed to open WebView2 process handle");
            }
        }
    }

    fn track_browser_and_children(&mut self, browser_pid: u32) {
        self.track_pid(browser_pid, true);
        for child_pid in collect_child_pids(browser_pid) {
            self.track_pid(child_pid, false);
        }
    }

    fn terminate_browser_and_wait_handles(&self, budget: std::time::Duration) {
        use std::time::Instant;

        if let Some(browser_pid) = self.browser_pid
            && let Some(browser) = self.tracked.iter().find(|p| p.pid == browser_pid)
        {
            browser.terminate();
        }
        let deadline = Instant::now() + budget;
        for proc in &self.tracked {
            if proc.is_signaled() {
                continue;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
                .unwrap_or(0);
            if remaining > 0 {
                let _ = proc.wait_bounded(remaining);
            }
        }
    }
}

fn sync_process_infos(env8: &ICoreWebView2Environment8, lifecycle: &Rc<RefCell<WebViewLifecycle>>) {
    let collection = match unsafe { env8.GetProcessInfos() } {
        Ok(collection) => collection,
        Err(error) => {
            tracing::warn!(%error, "ICoreWebView2Environment8::GetProcessInfos failed");
            return;
        }
    };
    let mut count = 0u32;
    if let Err(error) = unsafe { collection.Count(&mut count) } {
        tracing::warn!(%error, "ICoreWebView2ProcessInfoCollection::Count failed");
        return;
    }
    let mut lc = lifecycle.borrow_mut();
    for i in 0..count {
        let Ok(info) = (unsafe { collection.GetValueAtIndex(i) }) else {
            continue;
        };
        let mut pid = 0i32;
        if unsafe { info.ProcessId(&mut pid) }.is_ok() && pid > 0 {
            lc.track_pid(pid as u32, false);
        }
    }
}

fn detach_environment_handlers(
    environment: &Rc<RefCell<WindowsEnvironmentState>>,
    lifecycle: &Rc<RefCell<WebViewLifecycle>>,
) {
    let env_opt = match &*environment.borrow() {
        WindowsEnvironmentState::Ready(env) => Some(env.clone()),
        _ => None,
    };
    if let Some(env) = env_opt {
        let mut lc = lifecycle.borrow_mut();
        if let Some(token) = lc.browser_exited_token.take()
            && let Ok(env5) = env.cast::<ICoreWebView2Environment5>()
        {
            let _ = unsafe { env5.remove_BrowserProcessExited(token) };
        }
        if let Some(token) = lc.process_infos_token.take()
            && let Ok(env8) = env.cast::<ICoreWebView2Environment8>()
        {
            let _ = unsafe { env8.remove_ProcessInfosChanged(token) };
        }
    }
}

struct WindowsPlatformResources {
    // Field order is significant: queued WebView2 completions and host
    // DirectComposition trees drop before the shared composition device and
    // WebView2 environment.
    completions: Rc<RefCell<Vec<BackendEvent<WindowsWebView>>>>,
    hosts: HashMap<HostWindowId, HostComposition>,
    composition_device: Result<IDCompositionDevice, HostRegistrationError>,
    environment: Rc<RefCell<WindowsEnvironmentState>>,
    lifecycle: Rc<RefCell<WebViewLifecycle>>,
    wake: WebViewWake,
}

impl Drop for WindowsPlatformResources {
    fn drop(&mut self) {
        use std::time::Duration;

        // No-pump backstop: never run a nested PeekMessageW loop in Drop.
        // Event-loop callers drive `request_shutdown()` + `poll_shutdown()`.
        detach_environment_handlers(&self.environment, &self.lifecycle);
        self.completions.borrow_mut().clear();
        self.hosts.clear();
        *self.environment.borrow_mut() = WindowsEnvironmentState::Creating;

        let lc = self.lifecycle.borrow();
        let needs_backstop = !matches!(lc.shutdown, ShutdownState::Completed { .. })
            && lc.browser_pid.is_some()
            && !lc.browser_exited;
        if needs_backstop {
            lc.terminate_browser_and_wait_handles(Duration::from_secs(2));
        }
    }
}

pub(crate) struct WindowsPlatform {
    // Keeps all COM, DirectComposition, and WebView2 resources strictly ahead
    // of `ComApartment` so future fields cannot land after `CoUninitialize`.
    scoped: ApartmentScoped<WindowsPlatformResources, Option<ComApartment>>,
}

impl WindowsPlatform {
    pub(crate) fn new(config: WebViewSystemConfig, wake: WebViewWake) -> Self {
        let lifecycle = Rc::new(RefCell::new(WebViewLifecycle::default()));
        match ComApartment::initialize() {
            Ok(apartment) => {
                let environment = Rc::new(RefCell::new(WindowsEnvironmentState::Creating));
                if let Err(error) = start_environment_creation(
                    config.profile_root.as_deref(),
                    environment.clone(),
                    lifecycle.clone(),
                    wake.clone(),
                ) {
                    *environment.borrow_mut() = WindowsEnvironmentState::Failed(error);
                }
                // A software-independent DComp device is sufficient because
                // WebView2 owns the content supplied to each child visual.
                let composition_device = unsafe { DCompositionCreateDevice2(None::<&IUnknown>) }
                    .map_err(|error| {
                        HostRegistrationError::CompositionDeviceUnavailable(error.code())
                    });
                Self {
                    scoped: ApartmentScoped::new(
                        WindowsPlatformResources {
                            completions: Rc::new(RefCell::new(Vec::new())),
                            hosts: HashMap::new(),
                            composition_device,
                            environment,
                            lifecycle,
                            wake,
                        },
                        Some(apartment),
                    ),
                }
            }
            Err(hresult) => {
                let environment = Rc::new(RefCell::new(WindowsEnvironmentState::Failed(
                    EnvironmentInitError::ComInitFailed(hresult),
                )));
                Self {
                    scoped: ApartmentScoped::new(
                        WindowsPlatformResources {
                            completions: Rc::new(RefCell::new(Vec::new())),
                            hosts: HashMap::new(),
                            composition_device: Err(HostRegistrationError::ComInitFailed(hresult)),
                            environment,
                            lifecycle,
                            wake,
                        },
                        None,
                    ),
                }
            }
        }
    }

    /// Begin event-loop-driven graceful WebView2 shutdown.
    ///
    /// Releases all host composition trees and queued completions while keeping
    /// `ICoreWebView2Environment` alive so `BrowserProcessExited` can fire.
    /// If no view was ever created, completes immediately without waiting.
    pub(super) fn request_shutdown(&mut self) -> ShutdownStatus {
        use std::time::{Duration, Instant};

        let resources = &mut self.scoped.resources;
        resources.completions.borrow_mut().clear();
        resources.hosts.clear();

        let has_browser = {
            let mut lc = resources.lifecycle.borrow_mut();
            if let Some(pid) = lc.browser_pid {
                lc.track_browser_and_children(pid);
            }
            lc.browser_pid.is_some()
        };

        if !has_browser {
            detach_environment_handlers(&resources.environment, &resources.lifecycle);
            *resources.environment.borrow_mut() = WindowsEnvironmentState::Creating;
            let status = ShutdownStatus::Completed {
                graceful: true,
                elapsed: Duration::ZERO,
            };
            resources.lifecycle.borrow_mut().shutdown = ShutdownState::Completed {
                graceful: true,
                elapsed: Duration::ZERO,
            };
            return status;
        }

        let mut lc = resources.lifecycle.borrow_mut();
        match lc.shutdown {
            ShutdownState::Completed { graceful, elapsed } => {
                ShutdownStatus::Completed { graceful, elapsed }
            }
            ShutdownState::Draining { .. } => ShutdownStatus::Draining,
            ShutdownState::Running => {
                lc.shutdown = ShutdownState::Draining {
                    started: Instant::now(),
                };
                ShutdownStatus::Draining
            }
        }
    }

    /// Advance event-loop-driven shutdown without running a nested message pump.
    pub(super) fn poll_shutdown(&mut self) -> ShutdownStatus {
        use std::time::Duration;

        let resources = &mut self.scoped.resources;
        let (started, browser_exited) = {
            let lc = resources.lifecycle.borrow();
            match lc.shutdown {
                ShutdownState::Completed { graceful, elapsed } => {
                    return ShutdownStatus::Completed { graceful, elapsed };
                }
                ShutdownState::Running => {
                    return ShutdownStatus::Completed {
                        graceful: true,
                        elapsed: Duration::ZERO,
                    };
                }
                ShutdownState::Draining { started } => (started, lc.browser_exited),
            }
        };

        let elapsed = started.elapsed();
        if browser_exited {
            detach_environment_handlers(&resources.environment, &resources.lifecycle);
            *resources.environment.borrow_mut() = WindowsEnvironmentState::Creating;
            resources.lifecycle.borrow_mut().shutdown = ShutdownState::Completed {
                graceful: true,
                elapsed,
            };
            return ShutdownStatus::Completed {
                graceful: true,
                elapsed,
            };
        }

        if elapsed >= Duration::from_secs(5) {
            tracing::warn!(
                ?elapsed,
                "WebView2 BrowserProcessExited did not fire within 5s; terminating browser and waiting on tracked handles"
            );
            detach_environment_handlers(&resources.environment, &resources.lifecycle);
            *resources.environment.borrow_mut() = WindowsEnvironmentState::Creating;
            let mut lc = resources.lifecycle.borrow_mut();
            lc.terminate_browser_and_wait_handles(Duration::from_secs(2));
            lc.shutdown = ShutdownState::Completed {
                graceful: false,
                elapsed,
            };
            return ShutdownStatus::Completed {
                graceful: false,
                elapsed,
            };
        }

        ShutdownStatus::Draining
    }

    #[cfg(test)]
    pub(super) fn tracked_handle_count(&self) -> usize {
        self.scoped.resources.lifecycle.borrow().tracked.len()
    }

    #[cfg(test)]
    pub(super) fn all_tracked_handles_signaled(&self) -> bool {
        self.scoped
            .resources
            .lifecycle
            .borrow()
            .tracked
            .iter()
            .all(TrackedProcess::is_signaled)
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
        let environment = match &*resources.environment.borrow() {
            WindowsEnvironmentState::Ready(environment) => environment.clone(),
            WindowsEnvironmentState::Creating => {
                return Err("WebView2 environment is still being created".to_owned());
            }
            WindowsEnvironmentState::Failed(error) => return Err(error.to_string()),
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
                            let view = WindowsWebView::from_composition_controller(
                                request,
                                generation,
                                host_id,
                                hwnd,
                                visual,
                                clip,
                                composition,
                                view_wake,
                            )?;
                            let mut pid = 0u32;
                            if unsafe { view.core.BrowserProcessId(&mut pid) }.is_ok() && pid > 0 {
                                lifecycle.borrow_mut().track_browser_and_children(pid);
                            }
                            Ok(view)
                        })
                }))
                .unwrap_or_else(|_| {
                    Err("WebView2 controller completion callback panicked".to_owned())
                });
                completions.borrow_mut().push(BackendEvent::CreateFinished {
                    id,
                    generation,
                    result,
                });
                completion_wake.notify();
                Ok(())
            },
        ));
        unsafe {
            environment10
                .CreateCoreWebView2CompositionControllerWithOptions(hwnd, &options, &handler)
                .map_err(|error| {
                    format!("failed to start WebView2 composition controller creation: {error}")
                })?;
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
        match &*self.scoped.resources.environment.borrow() {
            WindowsEnvironmentState::Creating => MissingPrerequisites::RUNTIME,
            WindowsEnvironmentState::Ready(_) | WindowsEnvironmentState::Failed(_) => {
                MissingPrerequisites::empty()
            }
        }
    }

    fn begin_create(
        &mut self,
        request: PlatformCreateRequest,
    ) -> Result<CreateOutcome<Self::View, Self::PendingCreate>, String> {
        match &*self.scoped.resources.environment.borrow() {
            WindowsEnvironmentState::Creating => {
                return Err("WebView2 environment is still being created".to_owned());
            }
            WindowsEnvironmentState::Ready(_) => {}
            WindowsEnvironmentState::Failed(error) => return Err(error.to_string()),
        }
        match request.relationship() {
            BrowsingRelationship::Independent | BrowsingRelationship::Related(_) => {}
        }
        Ok(CreateOutcome::Pending(
            PendingWindowsView::AwaitingPresentation(request),
        ))
    }

    fn drain_events(&mut self) -> Vec<BackendEvent<Self::View>> {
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
}

fn start_environment_creation(
    user_data_folder: Option<&std::path::Path>,
    state: Rc<RefCell<WindowsEnvironmentState>>,
    lifecycle: Rc<RefCell<WebViewLifecycle>>,
    wake: WebViewWake,
) -> Result<(), EnvironmentInitError> {
    let user_data_folder = user_data_folder.map(std::path::Path::to_path_buf);
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |status, environment| {
            let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                status
                    .map_err(|error| EnvironmentInitError::CreateEnvironmentFailed(error.code()))
                    .and_then(|()| environment.ok_or(EnvironmentInitError::MissingEnvironment))
            }))
            .unwrap_or(Err(EnvironmentInitError::CallbackPanicked));
            *state.borrow_mut() = match next {
                Ok(environment) => {
                    if let Ok(env5) = environment.cast::<ICoreWebView2Environment5>() {
                        let exited_lc = lifecycle.clone();
                        let exited_handler = BrowserProcessExitedEventHandler::create(Box::new(
                            move |_sender, args| {
                                let mut lc = exited_lc.borrow_mut();
                                let matches_pid = args
                                    .as_ref()
                                    .and_then(|a| {
                                        let mut pid = 0u32;
                                        unsafe { a.BrowserProcessId(&mut pid) }.ok().map(|()| pid)
                                    })
                                    .is_none_or(|pid| {
                                        lc.browser_pid.is_none_or(|expected| expected == pid)
                                    });
                                if matches_pid {
                                    lc.browser_exited = true;
                                }
                                Ok(())
                            },
                        ));
                        let mut token = 0i64;
                        match unsafe { env5.add_BrowserProcessExited(&exited_handler, &mut token) }
                        {
                            Ok(()) => lifecycle.borrow_mut().browser_exited_token = Some(token),
                            Err(error) => {
                                tracing::warn!(%error, "failed to subscribe to WebView2 BrowserProcessExited");
                            }
                        }
                    }
                    if let Ok(env8) = environment.cast::<ICoreWebView2Environment8>() {
                        sync_process_infos(&env8, &lifecycle);
                        let infos_lc = lifecycle.clone();
                        let infos_handler = ProcessInfosChangedEventHandler::create(Box::new(
                            move |sender, _args| {
                                if let Some(sender) = sender
                                    && let Ok(env8) = sender.cast::<ICoreWebView2Environment8>()
                                {
                                    sync_process_infos(&env8, &infos_lc);
                                }
                                Ok(())
                            },
                        ));
                        let mut token = 0i64;
                        match unsafe { env8.add_ProcessInfosChanged(&infos_handler, &mut token) } {
                            Ok(()) => lifecycle.borrow_mut().process_infos_token = Some(token),
                            Err(error) => {
                                tracing::warn!(%error, "failed to subscribe to WebView2 ProcessInfosChanged");
                            }
                        }
                    }
                    WindowsEnvironmentState::Ready(environment)
                }
                Err(error) => WindowsEnvironmentState::Failed(error),
            };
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
