//! Linux WPE WebKit backend using WPEPlatform loaded dynamically at runtime.
//!
//! Architecture:
//! - WPE Platform API: Modern display/view/buffer abstraction (2.50.x & 2.52.x)
//! - wpe-webkit: WebKit engine (`libWPEWebKit-2.0.so.1` via `dlopen`)
//! - lazy dedicated GLib reactor: spawned on first WebView creation so hosts
//!   that never open a WebView or lack WPE WebKit pay zero startup cost
//! - dma-buf: leased GPU buffer transfer into renderer-owned storage

// The WPE submodules are FFI-heavy: `sys` resolves raw C symbols and
// `engine`/`view`/`native` wrap raw WPE/GObject C calls whose `unsafe fn`
// bodies call into C without an inner `unsafe {}` block. Scoped here instead
// of crate-wide.
#![allow(unsafe_op_in_unsafe_fn)]

use std::collections::HashMap;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

pub(crate) mod sys;

mod display;

mod engine;

mod glib_error;

mod native;

mod reactor;

mod view;

use reactor::{ReactorEvent, WpeReactorHandle};

pub(crate) use reactor::configure_before_threads;

use self::sys::WebKitNetworkSession;

use crate::backend::{
    BackendEvent, CreateOutcome, HostRegistration, MissingPrerequisites, Platform,
    PlatformCreateRequest, PlatformPresentation, PlatformUpdate,
};
use crate::{
    BrowsingRelationship, HostWindowId, StoragePartition, WebProfileId, WebViewEvent, WebViewFrame,
    WebViewGeneration, WebViewHost, WebViewId, WebViewRuntimeAvailability, WebViewSystemConfig,
    WebViewWake,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LinuxProfileKey {
    Persistent(WebProfileId),
    Ephemeral(WebProfileId),
}

impl From<&StoragePartition> for LinuxProfileKey {
    fn from(storage: &StoragePartition) -> Self {
        match *storage {
            StoragePartition::Persistent(id) => Self::Persistent(id),
            StoragePartition::Ephemeral(id) => Self::Ephemeral(id),
        }
    }
}

pub(super) struct NetworkSession(NonNull<WebKitNetworkSession>);

impl NetworkSession {
    pub(super) fn create(
        storage: &StoragePartition,
        profile_root: Option<&Path>,
    ) -> Result<Self, String> {
        let api = sys::api().map_err(|err| err.to_string())?;
        let raw = match *storage {
            StoragePartition::Ephemeral(_) => unsafe {
                (api.webkit_network_session_new_ephemeral)()
            },
            StoragePartition::Persistent(profile) => {
                let root = profile_root.ok_or_else(|| {
                    "persistent WebView storage requires WebViewSystemConfig::profile_root"
                        .to_owned()
                })?;
                let profile_path = root.join(format!("profile-{}", profile.get()));
                let data = profile_path.join("data");
                let cache = profile_path.join("cache");
                std::fs::create_dir_all(&data)
                    .and_then(|()| std::fs::create_dir_all(&cache))
                    .map_err(|error| {
                        format!(
                            "failed to create persistent WebView profile {profile_path:?}: {error}"
                        )
                    })?;
                let data = path_c_string(&data)?;
                let cache = path_c_string(&cache)?;
                unsafe { (api.webkit_network_session_new)(data.as_ptr(), cache.as_ptr()) }
            }
        };
        NonNull::new(raw)
            .map(Self)
            .ok_or_else(|| "WebKit failed to create a network session".to_owned())
    }

    pub(super) fn raw(&self) -> NonNull<WebKitNetworkSession> {
        self.0
    }
}

impl Drop for NetworkSession {
    fn drop(&mut self) {
        unsafe { (sys::loaded_api().g_object_unref)(self.0.as_ptr().cast()) };
    }
}

fn path_c_string(path: &Path) -> Result<CString, String> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("WebView profile path contains a NUL byte: {path:?}"))
}

pub(super) fn file_navigation_uri(path: &Path) -> Result<String, String> {
    url::Url::from_file_path(path)
        .map(String::from)
        .map_err(|()| format!("cannot convert file path {path:?} to a URI"))
}

/// Lifecycle of the Linux WPE reactor thread.
///
/// Stays [`Idle`](Self::Idle) until the first WebView creation request so
/// startup never `dlopen`s `libWPEWebKit-2.0.so.1`, spawns sandbox checks, or
/// opens an EGL context when the user does not use WebViews (or when WPE
/// WebKit is not installed on the host).
enum ReactorState {
    Idle {
        config: WebViewSystemConfig,
        wake: WebViewWake,
    },
    Running(WpeReactorHandle),
}

impl ReactorState {
    fn ensure_running(&mut self) -> &WpeReactorHandle {
        if let Self::Idle { .. } = self {
            let Self::Idle { config, wake } = std::mem::replace(
                self,
                Self::Idle {
                    config: WebViewSystemConfig::default(),
                    wake: WebViewWake::noop(),
                },
            ) else {
                unreachable!()
            };
            *self = Self::Running(WpeReactorHandle::spawn(config, wake));
        }
        match self {
            Self::Running(reactor) => reactor,
            Self::Idle { .. } => unreachable!(),
        }
    }

    fn running(&self) -> Option<&WpeReactorHandle> {
        match self {
            Self::Running(reactor) => Some(reactor),
            Self::Idle { .. } => None,
        }
    }
}

pub(crate) struct LinuxPlatform {
    reactor: ReactorState,
    ready_generations: HashMap<WebViewId, WebViewGeneration>,
    pending_events: HashMap<(WebViewId, WebViewGeneration), Vec<WebViewEvent>>,
}

impl LinuxPlatform {
    /// WPE hands the renderer a leased GPU buffer, which the host draws as an
    /// ordinary scene layer.
    pub(crate) const fn capabilities() -> crate::WebViewCapabilities {
        crate::WebViewCapabilities::available(
            crate::WebViewEngineId::Wpe,
            crate::WebViewPresentationModel::SampledBuffer,
            crate::WebViewInputRouting::HostForwarded,
        )
    }

    /// Probe whether `libWPEWebKit-2.0.so.1` is present and ABI-compatible on
    /// this host.
    pub(crate) fn runtime_availability() -> WebViewRuntimeAvailability {
        match sys::api() {
            Ok(_) => WebViewRuntimeAvailability::Available(Self::capabilities()),
            Err(err) => WebViewRuntimeAvailability::Unavailable {
                compiled: Self::capabilities(),
                reason: err.to_string(),
            },
        }
    }

    pub(crate) fn new(config: WebViewSystemConfig, wake: WebViewWake) -> Self {
        Self {
            reactor: ReactorState::Idle { config, wake },
            ready_generations: HashMap::new(),
            pending_events: HashMap::new(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct LinuxView {
    id: WebViewId,
    generation: WebViewGeneration,
    last_scale: Option<neomacs_display_protocol::DeviceScale>,
}

impl Platform for LinuxPlatform {
    fn set_dma_buf_import_formats(
        &mut self,
        formats: neomacs_display_protocol::DmaBufImportFormats,
    ) -> Result<(), String> {
        match &mut self.reactor {
            ReactorState::Idle { config, .. } => {
                config.dma_buf_import_formats = formats;
                Ok(())
            }
            ReactorState::Running(reactor) => reactor.set_dma_buf_import_formats(formats),
        }
    }

    type Host = WebViewHost;
    type PendingCreate = ();
    type View = LinuxView;

    fn register_host(&mut self, _id: HostWindowId, host: Self::Host) -> HostRegistration {
        let _ = host.window();
        // WPE is composited into renderer textures and does not attach native
        // objects to the window capability.
        HostRegistration::Unchanged
    }

    fn unregister_host(&mut self, _host: HostWindowId) {}

    fn missing_prerequisites(&self, request: &PlatformCreateRequest) -> MissingPrerequisites {
        match request.relationship() {
            BrowsingRelationship::Independent => MissingPrerequisites::empty(),
            BrowsingRelationship::Related(id) if self.ready_generations.contains_key(id) => {
                MissingPrerequisites::empty()
            }
            BrowsingRelationship::Related(_) => MissingPrerequisites::RELATED_VIEW,
        }
    }

    fn begin_create(
        &mut self,
        request: PlatformCreateRequest,
    ) -> Result<CreateOutcome<Self::View, Self::PendingCreate>, String> {
        self.reactor.ensure_running().create(request)?;
        Ok(CreateOutcome::Pending(()))
    }

    fn drain_events(&mut self) -> Vec<BackendEvent<Self::View>> {
        let Some(reactor) = self.reactor.running() else {
            return Vec::new();
        };
        let mut lifecycle = Vec::new();
        for event in reactor.drain_events() {
            match event {
                ReactorEvent::CreateFinished {
                    id,
                    generation,
                    result,
                } => {
                    if result.is_ok() {
                        self.ready_generations.insert(id, generation);
                    }
                    lifecycle.push(BackendEvent::CreateFinished {
                        id,
                        generation,
                        result: result.map(|()| LinuxView {
                            id,
                            generation,
                            last_scale: None,
                        }),
                    });
                }
                ReactorEvent::View(event) => {
                    self.pending_events
                        .entry(event.identity())
                        .or_default()
                        .push(event);
                }
            }
        }
        lifecycle
    }

    fn service_view(
        &mut self,
        id: crate::WebViewId,
        generation: WebViewGeneration,
        _view: &mut Self::View,
    ) -> Vec<WebViewEvent> {
        self.pending_events
            .remove(&(id, generation))
            .unwrap_or_default()
    }

    fn take_frame(&mut self, view: &mut Self::View) -> Option<WebViewFrame> {
        self.reactor.running()?.take_frame(view.id, view.generation)
    }

    fn has_pending_frame(&self, view: &Self::View) -> bool {
        self.reactor
            .running()
            .is_some_and(|reactor| reactor.has_frame(view.id, view.generation))
    }

    fn update(&mut self, view: &mut Self::View, update: PlatformUpdate<'_>) -> Result<(), String> {
        self.reactor
            .ensure_running()
            .update(view.id, view.generation, update)
    }

    fn present(
        &mut self,
        generation: WebViewGeneration,
        view: &mut Self::View,
        presentation: PlatformPresentation<'_>,
    ) -> Result<(), String> {
        debug_assert_eq!(generation, view.generation);
        match presentation {
            PlatformPresentation::Visible { placement, .. } => {
                let scale = placement.device_scale();
                if view.last_scale != Some(scale) {
                    self.reactor
                        .ensure_running()
                        .set_scale(view.id, generation, scale)?;
                    view.last_scale = Some(scale);
                }
            }
            PlatformPresentation::Hidden => {
                // WPE preserves the toplevel scale across hide/show, so retain
                // `last_scale` to avoid redundant wakeups when re-shown.
            }
        }
        Ok(())
    }

    fn input(
        &mut self,
        generation: WebViewGeneration,
        view: &mut Self::View,
        input: crate::WebViewInput,
    ) -> Result<(), String> {
        debug_assert_eq!(generation, view.generation);
        self.reactor
            .ensure_running()
            .input(view.id, generation, input)
    }

    fn close(&mut self, view: Self::View) {
        if self.ready_generations.get(&view.id) == Some(&view.generation) {
            self.ready_generations.remove(&view.id);
        }
        self.pending_events.remove(&(view.id, view.generation));
        if let Some(reactor) = self.reactor.running()
            && let Err(error) = reactor.close(view.id, view.generation)
        {
            tracing::warn!(view = ?view.id, %error, "failed to close WPE reactor view");
        }
    }
}

mod error {
    pub(crate) type DisplayResult<T> = Result<T, DisplayError>;

    #[derive(Debug, thiserror::Error)]
    pub(crate) enum DisplayError {
        #[error("{0}")]
        WebKit(String),
    }
}

#[cfg(test)]
#[path = "tests/linux_test.rs"]
mod tests;
