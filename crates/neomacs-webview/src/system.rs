use std::collections::HashMap;
use std::marker::PhantomData;
use std::path::PathBuf;
use std::rc::Rc;

use neomacs_display_protocol::WebViewId;

use crate::backend::{
    BackendEvent, CreateOutcome, HostRegistration, MissingPrerequisites, Platform,
    PlatformCreateRequest, PlatformPresentation, PlatformUpdate,
};
use crate::platform::CurrentPlatform;
use crate::{
    BrowsingRelationship, FindAction, FocusIntent, HistoryAction, HostWindowId, NavigationTarget,
    ResolvedWebViewPlacement, ResolvedWebViewScene, ScriptRequest, SyntheticKeyPress,
    WebContentSize, WebViewCommand, WebViewCommandError, WebViewCreate, WebViewEvent,
    WebViewGeneration, WebViewHost, WebViewInitError, WebViewInput, WebViewInputTarget,
    WebViewPresentationEffects, WebViewPresentationError, WebViewState, WebViewSystemConfig,
    WebViewWake, ZoomDelta,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum PendingReadyAction {
    AdjustZoom(ZoomDelta),
    Find(FindAction),
    SyntheticKeyPress(SyntheticKeyPress),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PendingReadyActions {
    /// Whether `StopLoading` was requested while native creation was in flight
    /// for a submitted initial navigation.
    stop_submitted_navigation: bool,
    /// Ordered page actions (zoom, find, synthetic keys) queued before the
    /// view reached `Ready`, replayed in exact issue order.
    actions: Vec<PendingReadyAction>,
}

impl PendingReadyActions {
    fn clear(&mut self) {
        self.stop_submitted_navigation = false;
        self.actions.clear();
    }

    fn queue_zoom_delta(&mut self, delta: ZoomDelta) {
        self.actions.push(PendingReadyAction::AdjustZoom(delta));
    }

    fn queue_find(&mut self, action: FindAction) {
        match action {
            FindAction::Search { .. } => {
                self.actions
                    .retain(|queued| !matches!(queued, PendingReadyAction::Find(_)));
                self.actions.push(PendingReadyAction::Find(action));
            }
            FindAction::Finish => {
                self.actions
                    .retain(|queued| !matches!(queued, PendingReadyAction::Find(_)));
            }
            FindAction::Next | FindAction::Previous => {
                self.actions.push(PendingReadyAction::Find(action));
            }
        }
    }

    fn queue_synthetic_key(&mut self, key: SyntheticKeyPress) {
        self.actions
            .push(PendingReadyAction::SyntheticKeyPress(key));
    }
}

#[derive(Clone, Debug)]
struct DesiredWebView {
    create: WebViewCreate,
    cookie_storage_file: Option<PathBuf>,
    pending: PendingReadyActions,
}

impl DesiredWebView {
    fn request(&self, generation: WebViewGeneration) -> PlatformCreateRequest {
        // When a custom cookie storage file was queued before native creation
        // begins (e.g. while `Waiting`), defer the initial navigation to
        // `converge_created_view` so persistent cookie storage is configured
        // before the first request goes out.
        let initial_navigation = if self.cookie_storage_file.is_some() {
            None
        } else {
            self.create.initial_navigation.clone()
        };
        PlatformCreateRequest::new(
            self.create.id,
            generation,
            self.create.storage.clone(),
            self.create.relationship.clone(),
            self.create.initial_size,
            self.create.policy.clone(),
            initial_navigation,
        )
    }

    fn set_size(&mut self, size: WebContentSize) {
        self.create.initial_size = size;
    }

    fn set_navigation(&mut self, navigation: NavigationTarget) {
        self.create.initial_navigation = Some(navigation);
        self.pending.stop_submitted_navigation = false;
    }

    fn clear_navigation(&mut self) {
        self.create.initial_navigation = None;
    }

    fn mark_stop_submitted_navigation(&mut self) {
        self.pending.stop_submitted_navigation = true;
    }

    fn queue_zoom_delta(&mut self, delta: ZoomDelta) {
        self.pending.queue_zoom_delta(delta);
    }

    fn queue_find(&mut self, action: FindAction) {
        self.pending.queue_find(action);
    }

    fn queue_synthetic_key(&mut self, key: SyntheticKeyPress) {
        self.pending.queue_synthetic_key(key);
    }

    fn clear_pending_ready_actions(&mut self) {
        self.pending.clear();
    }

    fn set_cookie_storage_file(&mut self, path: PathBuf) {
        self.cookie_storage_file = Some(path);
    }

    fn mutable_state(&self) -> MutableWebViewState {
        MutableWebViewState {
            model_size: self.create.initial_size,
            navigation: self.create.initial_navigation.clone(),
            cookie_storage_file: self.cookie_storage_file.clone(),
            pending: self.pending.clone(),
        }
    }
}

/// The declarative fields that may change while native creation is in flight.
///
/// Native creation receives a snapshot of this state. Keeping that snapshot
/// beside the pending handle lets completion converge to the latest desired
/// state before clients can observe `Ready`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct MutableWebViewState {
    model_size: WebContentSize,
    navigation: Option<NavigationTarget>,
    cookie_storage_file: Option<PathBuf>,
    pending: PendingReadyActions,
}

impl MutableWebViewState {
    fn submitted(request: &PlatformCreateRequest) -> Self {
        Self {
            model_size: request.size(),
            navigation: request.navigation().cloned(),
            cookie_storage_file: None,
            pending: PendingReadyActions::default(),
        }
    }
}

struct PendingViewCreate<C> {
    handle: C,
    submitted: MutableWebViewState,
}

#[derive(Clone, Copy)]
enum CreationPresentationState {
    NeedsConvergence,
    AppliedByActivation,
}

enum Lifecycle<P: Platform> {
    Waiting(MissingPrerequisites),
    Creating(PendingViewCreate<P::PendingCreate>),
    Ready(P::View),
    Failed(String),
    Closing,
}

struct ViewRecord<P: Platform> {
    generation: WebViewGeneration,
    desired: DesiredWebView,
    lifecycle: Lifecycle<P>,
}

/// Public platform-erased WebView service.
pub struct WebViewSystem {
    inner: WebViewSystemImpl<CurrentPlatform>,
}

impl WebViewSystem {
    /// What the compiled backend can present and how it stacks.
    ///
    /// This is a property of the build, not of an instance: it answers before
    /// any view exists, so callers can decide whether host-drawn overlays may
    /// cover web content. Runtime failures are reported separately: `new`
    /// returns `WebViewInitError`, and a view that fails later reports
    /// `WebViewEvent::Failed`.
    #[must_use]
    pub const fn compiled_capabilities() -> crate::WebViewCapabilities {
        CurrentPlatform::capabilities()
    }

    /// Probe whether the compiled backend's runtime libraries are available on
    /// the current host (for example `libWPEWebKit-2.0.so.1` on Linux).
    #[must_use]
    pub fn runtime_availability() -> crate::WebViewRuntimeAvailability {
        CurrentPlatform::runtime_availability()
    }

    /// True when the compiled WebView backend is usable on the current host.
    #[must_use]
    pub fn is_runtime_available() -> bool {
        Self::runtime_availability().is_available()
    }

    /// Update transport support after the receiving GPU device is replaced.
    pub fn set_dma_buf_import_formats(
        &mut self,
        formats: neomacs_display_protocol::DmaBufImportFormats,
    ) -> Result<(), String> {
        self.inner.platform.set_dma_buf_import_formats(formats)
    }

    pub fn new(config: WebViewSystemConfig, wake: WebViewWake) -> Result<Self, WebViewInitError> {
        Ok(Self {
            inner: WebViewSystemImpl::new(CurrentPlatform::new(config, wake)),
        })
    }

    pub fn command(&mut self, command: WebViewCommand) -> Result<(), WebViewCommandError> {
        self.inner.command(command)
    }

    pub fn input(
        &mut self,
        target: WebViewInputTarget,
        input: WebViewInput,
    ) -> Result<(), WebViewCommandError> {
        self.inner.input(target, input)
    }

    #[must_use]
    pub fn presented_target(&self, id: WebViewId) -> Option<WebViewInputTarget> {
        self.inner.presented_target(id)
    }

    pub fn synchronize_presentation(
        &mut self,
        scene: ResolvedWebViewScene,
    ) -> Result<WebViewPresentationEffects, WebViewPresentationError> {
        self.inner.synchronize_presentation(scene)
    }

    /// Adopt the evaluator's answer to "may a page keep keys right now"
    /// (GNU reads `isearch-mode` in `keyDown:`, `src/nsxwidget.m:246-253`).
    pub fn set_key_policy(&mut self, policy: neomacs_display_protocol::WebViewKeyPolicy) {
        self.inner.platform.set_key_policy(policy);
    }

    pub fn register_host(&mut self, id: HostWindowId, host: WebViewHost) {
        self.inner.register_host(id, host);
    }

    pub fn unregister_host(&mut self, id: HostWindowId) {
        self.inner.unregister_host(id);
    }

    #[must_use]
    pub fn presented_host_ids(&self) -> Vec<HostWindowId> {
        self.inner.presented_host_ids()
    }

    #[must_use]
    pub fn state(&self, id: WebViewId) -> Option<WebViewState> {
        self.inner.state(id)
    }

    pub fn service(&mut self) {
        self.inner.service();
    }

    /// Release views and poll native teardown. `true` means the system may be dropped.
    ///
    /// The owner event loop must keep pumping until this returns `true`. Drop
    /// is only the no-pump backstop.
    pub fn drive_shutdown(&mut self) -> bool {
        self.inner.drive_shutdown()
    }

    /// The instant shutdown completes without another owner event.
    ///
    /// `Some` means the platform is waiting on native process handles: the
    /// owner event loop blocks until a platform wake or this deadline instead
    /// of polling. `None` means no owner wait is pending.
    #[must_use]
    pub fn shutdown_deadline(&self) -> Option<std::time::Instant> {
        self.inner.shutdown_deadline()
    }

    /// Take the newest composited frame for `id`, if this platform presents
    /// web content through renderer-owned textures.
    pub fn take_frame(&mut self, id: WebViewId) -> Option<crate::WebViewFrame> {
        self.inner.take_frame(id)
    }

    pub fn drain_events(&mut self) -> Vec<WebViewEvent> {
        self.inner.drain_events()
    }

    #[must_use]
    pub fn view_ids(&self) -> Vec<WebViewId> {
        self.inner.view_ids()
    }

    #[must_use]
    pub fn has_pending_frame(&self) -> bool {
        self.inner.has_pending_frame()
    }
}

pub(crate) struct WebViewSystemImpl<P: Platform> {
    views: HashMap<WebViewId, ViewRecord<P>>,
    generations: HashMap<WebViewId, u64>,
    scenes: HashMap<HostWindowId, ResolvedWebViewScene>,
    events: Vec<WebViewEvent>,
    // Declared after `views` so native views are dropped before the platform
    // context/display they borrow during teardown.
    platform: P,
    _thread_affine: PhantomData<Rc<()>>,
}

impl<P: Platform> WebViewSystemImpl<P> {
    pub(crate) fn new(platform: P) -> Self {
        Self {
            views: HashMap::new(),
            generations: HashMap::new(),
            scenes: HashMap::new(),
            events: Vec::new(),
            platform,
            _thread_affine: PhantomData,
        }
    }

    pub(crate) fn command(&mut self, command: WebViewCommand) -> Result<(), WebViewCommandError> {
        match command {
            WebViewCommand::Create(create) => self.create(create),
            WebViewCommand::Close { id } => self.close(id),
            WebViewCommand::SetModelSize { id, size } => self.set_size(id, size),
            WebViewCommand::Navigate { id, target } => self.navigate(id, target),
            WebViewCommand::History { id, action } => self.history(id, action),
            WebViewCommand::StopLoading { id } => self.stop_loading(id),
            WebViewCommand::AdjustZoom { id, delta } => self.adjust_zoom(id, delta),
            WebViewCommand::Find { id, action } => self.find(id, action),
            WebViewCommand::SetCookieStorageFile { id, path } => {
                self.set_cookie_storage_file(id, path)
            }
            WebViewCommand::SyntheticKeyPress { id, key } => self.synthetic_key_press(id, key),
            WebViewCommand::EvaluateScript(request) => self.evaluate_script(request),
            WebViewCommand::Focus { id, intent } => self.focus(id, intent),
        }
    }

    fn create(&mut self, create: WebViewCreate) -> Result<(), WebViewCommandError> {
        let id = create.id;
        if self.views.contains_key(&id) {
            return Err(WebViewCommandError::AlreadyExists(id));
        }
        self.validate_relationship(&create)?;
        let next = self
            .generations
            .get(&id)
            .copied()
            .unwrap_or(0)
            .saturating_add(1);
        self.generations.insert(id, next);
        let generation = WebViewGeneration::new(next);
        let mut desired = DesiredWebView {
            create,
            cookie_storage_file: None,
            pending: PendingReadyActions::default(),
        };
        let request = desired.request(generation);
        let missing = self.missing_prerequisites(&request);
        let lifecycle = if missing.is_empty() {
            let desired_state = desired.mutable_state();
            let lifecycle = self.begin_create(id, generation, request, desired_state);
            if matches!(lifecycle, Lifecycle::Ready(_)) {
                desired.clear_pending_ready_actions();
            }
            lifecycle
        } else {
            Lifecycle::Waiting(missing)
        };
        self.views.insert(
            id,
            ViewRecord {
                generation,
                desired,
                lifecycle,
            },
        );
        Ok(())
    }

    fn validate_relationship(&self, create: &WebViewCreate) -> Result<(), WebViewCommandError> {
        let BrowsingRelationship::Related(related) = create.relationship else {
            return Ok(());
        };
        let Some(parent) = self.views.get(&related) else {
            return Err(WebViewCommandError::MissingRelatedView {
                view: create.id,
                related,
            });
        };
        if parent.desired.create.storage != create.storage {
            return Err(WebViewCommandError::IncompatibleRelatedStorage {
                view: create.id,
                related,
            });
        }
        Ok(())
    }

    fn missing_prerequisites(&self, request: &PlatformCreateRequest) -> MissingPrerequisites {
        let mut missing = self.platform.missing_prerequisites(request);
        if let BrowsingRelationship::Related(related) = request.relationship()
            && !self
                .views
                .get(related)
                .is_some_and(|record| matches!(record.lifecycle, Lifecycle::Ready(_)))
        {
            missing |= MissingPrerequisites::RELATED_VIEW;
        }
        missing
    }

    fn begin_create(
        &mut self,
        id: WebViewId,
        generation: WebViewGeneration,
        request: PlatformCreateRequest,
        desired: MutableWebViewState,
    ) -> Lifecycle<P> {
        let submitted = MutableWebViewState::submitted(&request);
        match self.platform.begin_create(request) {
            Ok(CreateOutcome::Ready(view)) => self.accept_created_view(
                id,
                generation,
                view,
                submitted,
                desired,
                CreationPresentationState::NeedsConvergence,
            ),
            Ok(CreateOutcome::Pending(mut pending)) => {
                let Some((host, placement)) = self.active_placement(id) else {
                    return Lifecycle::Creating(PendingViewCreate {
                        handle: pending,
                        submitted,
                    });
                };
                match self.platform.activate_pending(
                    generation,
                    &mut pending,
                    PlatformPresentation::Visible {
                        host,
                        placement: &placement,
                    },
                ) {
                    Ok(Some(view)) => self.accept_created_view(
                        id,
                        generation,
                        view,
                        submitted,
                        desired,
                        CreationPresentationState::AppliedByActivation,
                    ),
                    Ok(None) => Lifecycle::Creating(PendingViewCreate {
                        handle: pending,
                        submitted,
                    }),
                    Err(error) => self.failed_lifecycle(id, generation, error),
                }
            }
            Err(error) => self.failed_lifecycle(id, generation, error),
        }
    }

    fn active_placement(&self, id: WebViewId) -> Option<(HostWindowId, ResolvedWebViewPlacement)> {
        self.scenes.iter().find_map(|(host, scene)| {
            scene
                .placements()
                .iter()
                .find(|placement| placement.view() == id)
                .cloned()
                .map(|placement| (*host, placement))
        })
    }

    /// Complete the single `Creating -> Ready | Failed` transition shared by
    /// synchronous and asynchronous platform creation. A logical scene may
    /// outlive a closed native generation, so the replacement must converge
    /// to that scene before clients can observe `Ready`.
    fn accept_created_view(
        &mut self,
        id: WebViewId,
        generation: WebViewGeneration,
        mut view: P::View,
        submitted: MutableWebViewState,
        desired: MutableWebViewState,
        presentation: CreationPresentationState,
    ) -> Lifecycle<P> {
        if let Err(error) = self.converge_created_view(id, &mut view, &submitted, &desired) {
            self.platform.close(view);
            return self.failed_lifecycle(id, generation, error);
        }
        if matches!(presentation, CreationPresentationState::NeedsConvergence)
            && let Some((host, placement)) = self.active_placement(id)
            && let Err(error) = self.platform.present(
                generation,
                &mut view,
                PlatformPresentation::Visible {
                    host,
                    placement: &placement,
                },
            )
        {
            self.platform.close(view);
            return self.failed_lifecycle(id, generation, error);
        }
        self.events.push(WebViewEvent::Ready { id, generation });
        Lifecycle::Ready(view)
    }

    fn converge_created_view(
        &mut self,
        id: WebViewId,
        view: &mut P::View,
        submitted: &MutableWebViewState,
        desired: &MutableWebViewState,
    ) -> Result<(), String> {
        if desired.model_size != submitted.model_size {
            self.platform
                .update(view, PlatformUpdate::ModelSize(desired.model_size))
                .map_err(|error| format!("failed to apply latest model size to {id:?}: {error}"))?;
        }
        if desired.cookie_storage_file != submitted.cookie_storage_file
            && let Some(path) = desired.cookie_storage_file.as_deref()
        {
            self.platform
                .update(view, PlatformUpdate::SetCookieStorageFile(path))
                .map_err(|error| {
                    format!("failed to apply cookie storage file to {id:?}: {error}")
                })?;
        }
        if desired.pending.stop_submitted_navigation && submitted.navigation.is_some() {
            self.platform
                .update(view, PlatformUpdate::StopLoading)
                .map_err(|error| {
                    format!("failed to stop initial navigation for {id:?}: {error}")
                })?;
        }
        if desired.navigation != submitted.navigation
            && let Some(target) = desired.navigation.as_ref()
        {
            self.platform
                .update(view, PlatformUpdate::Navigation(target))
                .map_err(|error| format!("failed to apply latest navigation to {id:?}: {error}"))?;
        }
        for action in &desired.pending.actions {
            match action {
                PendingReadyAction::AdjustZoom(delta) => {
                    self.platform
                        .update(view, PlatformUpdate::AdjustZoom(*delta))
                        .map_err(|error| {
                            format!("failed to apply pending zoom to {id:?}: {error}")
                        })?;
                }
                PendingReadyAction::Find(find) => {
                    self.platform
                        .update(view, PlatformUpdate::Find(find))
                        .map_err(|error| {
                            format!("failed to apply pending find to {id:?}: {error}")
                        })?;
                }
                PendingReadyAction::SyntheticKeyPress(key) => {
                    self.platform
                        .update(view, PlatformUpdate::SyntheticKeyPress(*key))
                        .map_err(|error| {
                            format!(
                                "failed to apply pending synthetic key press to {id:?}: {error}"
                            )
                        })?;
                }
            }
        }
        Ok(())
    }

    fn failed_lifecycle(
        &mut self,
        id: WebViewId,
        generation: WebViewGeneration,
        error: String,
    ) -> Lifecycle<P> {
        self.events.push(WebViewEvent::Failed {
            id,
            generation,
            error: error.clone(),
        });
        Lifecycle::Failed(error)
    }

    fn set_size(&mut self, id: WebViewId, size: WebContentSize) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        record.desired.set_size(size);
        if let Lifecycle::Ready(view) = &mut record.lifecycle {
            self.platform
                .update(view, PlatformUpdate::ModelSize(size))
                .map_err(|error| WebViewCommandError::Backend { id, error })?;
        }
        Ok(())
    }

    fn navigate(
        &mut self,
        id: WebViewId,
        target: NavigationTarget,
    ) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        record.desired.set_navigation(target.clone());
        if let Lifecycle::Ready(view) = &mut record.lifecycle {
            self.platform
                .update(view, PlatformUpdate::Navigation(&target))
                .map_err(|error| WebViewCommandError::Backend { id, error })?;
        }
        Ok(())
    }

    fn update_ready(
        &mut self,
        id: WebViewId,
        update: PlatformUpdate<'_>,
    ) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        let Lifecycle::Ready(view) = &mut record.lifecycle else {
            return Err(WebViewCommandError::NotReady(id));
        };
        self.platform
            .update(view, update)
            .map_err(|error| WebViewCommandError::Backend { id, error })
    }

    fn history(&mut self, id: WebViewId, action: HistoryAction) -> Result<(), WebViewCommandError> {
        self.update_ready(id, PlatformUpdate::History(action))
    }

    fn stop_loading(&mut self, id: WebViewId) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        match &mut record.lifecycle {
            Lifecycle::Ready(view) => self
                .platform
                .update(view, PlatformUpdate::StopLoading)
                .map_err(|error| WebViewCommandError::Backend { id, error }),
            Lifecycle::Waiting(_) => {
                record.desired.clear_navigation();
                Ok(())
            }
            Lifecycle::Creating(creating) => {
                record.desired.clear_navigation();
                if creating.submitted.navigation.is_some() {
                    record.desired.mark_stop_submitted_navigation();
                }
                Ok(())
            }
            Lifecycle::Failed(_) | Lifecycle::Closing => Err(WebViewCommandError::NotReady(id)),
        }
    }

    fn adjust_zoom(&mut self, id: WebViewId, delta: ZoomDelta) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        match &mut record.lifecycle {
            Lifecycle::Ready(view) => self
                .platform
                .update(view, PlatformUpdate::AdjustZoom(delta))
                .map_err(|error| WebViewCommandError::Backend { id, error }),
            Lifecycle::Waiting(_) | Lifecycle::Creating(_) => {
                record.desired.queue_zoom_delta(delta);
                Ok(())
            }
            Lifecycle::Failed(_) | Lifecycle::Closing => Err(WebViewCommandError::NotReady(id)),
        }
    }

    fn find(&mut self, id: WebViewId, action: FindAction) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        match &mut record.lifecycle {
            Lifecycle::Ready(view) => self
                .platform
                .update(view, PlatformUpdate::Find(&action))
                .map_err(|error| WebViewCommandError::Backend { id, error }),
            Lifecycle::Waiting(_) | Lifecycle::Creating(_) => {
                record.desired.queue_find(action);
                Ok(())
            }
            Lifecycle::Failed(_) | Lifecycle::Closing => Err(WebViewCommandError::NotReady(id)),
        }
    }

    fn set_cookie_storage_file(
        &mut self,
        id: WebViewId,
        path: PathBuf,
    ) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        record.desired.set_cookie_storage_file(path.clone());
        if let Lifecycle::Ready(view) = &mut record.lifecycle {
            self.platform
                .update(view, PlatformUpdate::SetCookieStorageFile(&path))
                .map_err(|error| WebViewCommandError::Backend { id, error })?;
        }
        Ok(())
    }

    fn synthetic_key_press(
        &mut self,
        id: WebViewId,
        key: SyntheticKeyPress,
    ) -> Result<(), WebViewCommandError> {
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        match &mut record.lifecycle {
            Lifecycle::Ready(view) => self
                .platform
                .update(view, PlatformUpdate::SyntheticKeyPress(key))
                .map_err(|error| WebViewCommandError::Backend { id, error }),
            Lifecycle::Waiting(_) | Lifecycle::Creating(_) => {
                record.desired.queue_synthetic_key(key);
                Ok(())
            }
            Lifecycle::Failed(_) | Lifecycle::Closing => Err(WebViewCommandError::NotReady(id)),
        }
    }

    fn evaluate_script(&mut self, request: ScriptRequest) -> Result<(), WebViewCommandError> {
        let id = request.view;
        self.update_ready(id, PlatformUpdate::EvaluateScript(&request))
    }

    fn focus(&mut self, id: WebViewId, intent: FocusIntent) -> Result<(), WebViewCommandError> {
        self.update_ready(id, PlatformUpdate::Focus(intent))
    }

    pub(crate) fn input(
        &mut self,
        target: WebViewInputTarget,
        input: WebViewInput,
    ) -> Result<(), WebViewCommandError> {
        let id = target.view();
        let scene = self
            .scenes
            .get(&target.host())
            .ok_or(WebViewCommandError::NotPresented(id))?;
        if scene.revision() != target.revision() {
            return Err(WebViewCommandError::StaleInputScene {
                view: id,
                current: scene.revision(),
                received: target.revision(),
            });
        }
        if !scene.placements().iter().any(|placement| {
            placement.view() == id && placement.occurrence() == target.occurrence()
        }) {
            return Err(WebViewCommandError::StaleInputOccurrence {
                view: id,
                occurrence: target.occurrence(),
            });
        }
        let record = self
            .views
            .get_mut(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        let Lifecycle::Ready(view) = &mut record.lifecycle else {
            return Err(WebViewCommandError::NotReady(id));
        };
        self.platform
            .input(record.generation, view, input)
            .map_err(|error| WebViewCommandError::Backend { id, error })
    }

    pub(crate) fn presented_target(&self, id: WebViewId) -> Option<WebViewInputTarget> {
        self.scenes.iter().find_map(|(host, scene)| {
            scene
                .placements()
                .iter()
                .find(|placement| placement.view() == id)
                .map(|placement| {
                    WebViewInputTarget::new(*host, scene.revision(), id, placement.occurrence())
                })
        })
    }

    pub(crate) fn synchronize_presentation(
        &mut self,
        scene: ResolvedWebViewScene,
    ) -> Result<WebViewPresentationEffects, WebViewPresentationError> {
        let host = scene.host();
        if let Some(current) = self.scenes.get(&host) {
            if scene.revision().get() < current.revision().get() {
                return Err(WebViewPresentationError::Stale {
                    host,
                    current: current.revision(),
                    received: scene.revision(),
                });
            }
            if scene.revision() == current.revision() {
                return if *current == scene {
                    Ok(WebViewPresentationEffects::new(false))
                } else {
                    Err(WebViewPresentationError::ConflictingRevision {
                        host,
                        presentation: scene.revision(),
                    })
                };
            }
        }

        for placement in scene.placements() {
            if !self.views.contains_key(&placement.view()) {
                return Err(WebViewPresentationError::UnknownView(placement.view()));
            }
            if let Some((current, _)) = self.scenes.iter().find(|(other_host, other_scene)| {
                **other_host != host
                    && other_scene
                        .placements()
                        .iter()
                        .any(|other| other.view() == placement.view())
            }) {
                return Err(WebViewPresentationError::AttachedToAnotherHost {
                    view: placement.view(),
                    current: *current,
                    requested: host,
                });
            }
        }

        let old = self.scenes.get(&host).cloned();
        let mut changes: HashMap<WebViewId, Option<ResolvedWebViewPlacement>> = HashMap::new();
        if let Some(old) = &old {
            for placement in old.placements() {
                changes.insert(placement.view(), None);
            }
        }
        for placement in scene.placements() {
            let unchanged = old.as_ref().is_some_and(|old| {
                old.placements()
                    .iter()
                    .any(|previous| previous == placement)
            });
            if unchanged {
                changes.remove(&placement.view());
            } else {
                changes.insert(placement.view(), Some(placement.clone()));
            }
        }

        for (view_id, placement) in &changes {
            let Some(record) = self.views.get_mut(view_id) else {
                continue;
            };
            let presentation = placement
                .as_ref()
                .map_or(PlatformPresentation::Hidden, |placement| {
                    PlatformPresentation::Visible { host, placement }
                });
            match &mut record.lifecycle {
                Lifecycle::Ready(view) => self
                    .platform
                    .present(record.generation, view, presentation)
                    .map_err(|error| WebViewPresentationError::Backend {
                        host,
                        view: *view_id,
                        error,
                    })?,
                Lifecycle::Creating(creating) => match self.platform.activate_pending(
                    record.generation,
                    &mut creating.handle,
                    presentation,
                ) {
                    Ok(Some(view)) => {
                        let generation = record.generation;
                        let submitted = creating.submitted.clone();
                        let desired = record.desired.mutable_state();
                        let _ = record;
                        let lifecycle = self.accept_created_view(
                            *view_id,
                            generation,
                            view,
                            submitted,
                            desired,
                            CreationPresentationState::AppliedByActivation,
                        );
                        let failure = match &lifecycle {
                            Lifecycle::Failed(error) => Some(error.clone()),
                            _ => None,
                        };
                        let record = self
                            .views
                            .get_mut(view_id)
                            .expect("the activated create is still current");
                        if matches!(lifecycle, Lifecycle::Ready(_)) {
                            record.desired.clear_pending_ready_actions();
                        }
                        record.lifecycle = lifecycle;
                        if let Some(error) = failure {
                            return Err(WebViewPresentationError::Backend {
                                host,
                                view: *view_id,
                                error,
                            });
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        record.lifecycle = Lifecycle::Failed(error.clone());
                        self.events.push(WebViewEvent::Failed {
                            id: *view_id,
                            generation: record.generation,
                            error: error.clone(),
                        });
                        return Err(WebViewPresentationError::Backend {
                            host,
                            view: *view_id,
                            error,
                        });
                    }
                },
                Lifecycle::Waiting(_) | Lifecycle::Failed(_) | Lifecycle::Closing => {}
            }
        }

        self.scenes.insert(host, scene);
        Ok(WebViewPresentationEffects::new(true))
    }

    fn close(&mut self, id: WebViewId) -> Result<(), WebViewCommandError> {
        let mut record = self
            .views
            .remove(&id)
            .ok_or(WebViewCommandError::UnknownView(id))?;
        if let Lifecycle::Ready(view) = std::mem::replace(&mut record.lifecycle, Lifecycle::Closing)
        {
            self.platform.close(view);
        }
        self.events.push(WebViewEvent::Closed {
            id,
            generation: record.generation,
        });
        Ok(())
    }

    pub(crate) fn register_host(&mut self, id: HostWindowId, host: P::Host) {
        let registration = self.platform.register_host(id, host);
        if registration == HostRegistration::Replaced {
            self.reapply_host_scene(id);
        }
        let waiting: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, record)| {
                matches!(record.lifecycle, Lifecycle::Waiting(_)).then_some(*id)
            })
            .collect();
        for id in waiting {
            self.retry_waiting(id);
        }
    }

    /// Rebind every active native overlay after the platform reports that the
    /// native capability behind a stable logical host was replaced.
    fn reapply_host_scene(&mut self, host: HostWindowId) {
        let Some(scene) = self.scenes.get(&host).cloned() else {
            return;
        };
        for placement in scene.placements() {
            let Some(record) = self.views.get_mut(&placement.view()) else {
                continue;
            };
            if let Lifecycle::Ready(view) = &mut record.lifecycle
                && let Err(error) = self.platform.present(
                    record.generation,
                    view,
                    PlatformPresentation::Visible { host, placement },
                )
            {
                tracing::warn!(
                    ?host,
                    view = ?placement.view(),
                    %error,
                    "failed to rebind WebView to replacement native host"
                );
            }
        }
    }

    pub(crate) fn unregister_host(&mut self, host: HostWindowId) {
        // Hide while the native host capability is still valid. Removing the
        // scene also releases the one-host attachment invariant, so the same
        // logical WebView may later be presented in a replacement window.
        if let Some(scene) = self.scenes.remove(&host) {
            for placement in scene.placements() {
                let Some(record) = self.views.get_mut(&placement.view()) else {
                    continue;
                };
                if let Lifecycle::Ready(view) = &mut record.lifecycle
                    && let Err(error) =
                        self.platform
                            .present(record.generation, view, PlatformPresentation::Hidden)
                {
                    tracing::warn!(
                        ?host,
                        view = ?placement.view(),
                        %error,
                        "failed to hide WebView before host removal"
                    );
                }
            }
        }
        self.platform.unregister_host(host);
    }

    fn retry_waiting(&mut self, id: WebViewId) {
        let Some(record) = self.views.get(&id) else {
            return;
        };
        let generation = record.generation;
        let request = record.desired.request(generation);
        let missing = self.missing_prerequisites(&request);
        if !missing.is_empty() {
            if let Some(record) = self.views.get_mut(&id) {
                record.lifecycle = Lifecycle::Waiting(missing);
            }
            return;
        }
        let desired_state = record.desired.mutable_state();
        let lifecycle = self.begin_create(id, generation, request, desired_state);
        if let Some(record) = self.views.get_mut(&id) {
            if matches!(lifecycle, Lifecycle::Ready(_)) {
                record.desired.clear_pending_ready_actions();
            }
            record.lifecycle = lifecycle;
        }
    }

    pub(crate) fn drive_shutdown(&mut self) -> bool {
        let ids: Vec<_> = self.views.keys().copied().collect();
        for id in ids {
            let _ = self.close(id);
        }
        self.platform.drive_shutdown()
    }

    pub(crate) fn shutdown_deadline(&self) -> Option<std::time::Instant> {
        self.platform.shutdown_deadline()
    }

    pub(crate) fn service(&mut self) {
        for event in self.platform.drain_events() {
            match event {
                BackendEvent::CreateFinished {
                    id,
                    generation,
                    result,
                } => self.finish_create(id, generation, result),
            }
        }

        // Related views are a creation dependency. A parent can become ready
        // asynchronously without any host registration, so retry all waiting
        // records after consuming native completion events.
        let waiting: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, record)| {
                matches!(record.lifecycle, Lifecycle::Waiting(_)).then_some(*id)
            })
            .collect();
        for id in waiting {
            self.retry_waiting(id);
        }

        let ready: Vec<_> = self
            .views
            .iter()
            .filter_map(|(id, record)| {
                matches!(record.lifecycle, Lifecycle::Ready(_)).then_some((*id, record.generation))
            })
            .collect();
        for (id, generation) in ready {
            let Some(record) = self.views.get_mut(&id) else {
                continue;
            };
            let Lifecycle::Ready(view) = &mut record.lifecycle else {
                continue;
            };
            self.events
                .extend(self.platform.service_view(id, generation, view));
        }
    }

    pub(crate) fn take_frame(&mut self, id: WebViewId) -> Option<crate::WebViewFrame> {
        let record = self.views.get_mut(&id)?;
        let Lifecycle::Ready(view) = &mut record.lifecycle else {
            return None;
        };
        self.platform.take_frame(view)
    }

    fn finish_create(
        &mut self,
        id: WebViewId,
        generation: WebViewGeneration,
        result: Result<P::View, String>,
    ) {
        let Some((submitted, desired)) = self.views.get(&id).and_then(|record| {
            if record.generation != generation {
                return None;
            }
            let Lifecycle::Creating(creating) = &record.lifecycle else {
                return None;
            };
            Some((creating.submitted.clone(), record.desired.mutable_state()))
        }) else {
            if let Ok(view) = result {
                self.platform.close(view);
            }
            return;
        };

        let lifecycle = match result {
            Ok(view) => self.accept_created_view(
                id,
                generation,
                view,
                submitted,
                desired,
                CreationPresentationState::NeedsConvergence,
            ),
            Err(error) => self.failed_lifecycle(id, generation, error),
        };
        let record = self
            .views
            .get_mut(&id)
            .expect("the current create was checked above");
        if matches!(lifecycle, Lifecycle::Ready(_)) {
            record.desired.clear_pending_ready_actions();
        }
        record.lifecycle = lifecycle;
    }

    pub(crate) fn state(&self, id: WebViewId) -> Option<WebViewState> {
        self.views.get(&id).map(|record| match &record.lifecycle {
            Lifecycle::Waiting(missing) => {
                debug_assert!(!missing.is_empty());
                WebViewState::Waiting
            }
            Lifecycle::Creating(_pending) => WebViewState::Creating,
            Lifecycle::Ready(_view) => WebViewState::Ready,
            Lifecycle::Failed(_error) => WebViewState::Failed,
            Lifecycle::Closing => WebViewState::Closing,
        })
    }

    pub(crate) fn drain_events(&mut self) -> Vec<WebViewEvent> {
        std::mem::take(&mut self.events)
    }

    pub(crate) fn view_ids(&self) -> Vec<WebViewId> {
        self.views.keys().copied().collect()
    }

    pub(crate) fn presented_host_ids(&self) -> Vec<HostWindowId> {
        self.scenes.keys().copied().collect()
    }

    pub(crate) fn has_pending_frame(&self) -> bool {
        self.views.values().any(|record| match &record.lifecycle {
            Lifecycle::Ready(view) => self.platform.has_pending_frame(view),
            _ => false,
        })
    }

    #[cfg(test)]
    pub(crate) const fn platform(&self) -> &P {
        &self.platform
    }

    #[cfg(test)]
    pub(crate) const fn platform_mut(&mut self) -> &mut P {
        &mut self.platform
    }
}
