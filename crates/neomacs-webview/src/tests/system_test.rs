use std::collections::{BTreeMap, BTreeSet};

use crate::backend::{
    BackendEvent, CreateOutcome, HostRegistration, MissingPrerequisites, Platform,
    PlatformCreateRequest, PlatformPresentation,
};
use crate::system::WebViewSystemImpl;
use crate::{
    BrowsingRelationship, ButtonState, HistoryAction, HostWindowId, NavigationTarget,
    PointerButton, ResolvedWebViewPlacement, ResolvedWebViewScene, StoragePartition,
    WebContentPoint, WebContentSize, WebProfileId, WebViewCommand, WebViewCommandError,
    WebViewCreate, WebViewEvent, WebViewFrame, WebViewGeneration, WebViewId, WebViewInput,
    WebViewModifiers, WebViewOccurrenceId, WebViewPolicy, WebViewSceneRevision, WebViewState,
};
use neomacs_display_protocol::{DeviceScale, DisplayWindowId, RootSurfaceRect};

#[derive(Debug, Default)]
struct FakePlatform {
    hosts: BTreeSet<HostWindowId>,
    host_identities: BTreeMap<HostWindowId, u64>,
    creates: Vec<PlatformCreateRequest>,
    asynchronous: bool,
    activate_on_presentation: bool,
    runtime_pending: bool,
    events: Vec<BackendEvent<FakeView>>,
    closed: Vec<WebViewGeneration>,
    inputs: Vec<(WebViewGeneration, WebViewInput)>,
    presentations: Vec<(WebViewGeneration, Option<WebViewOccurrenceId>)>,
    presented_host_identities: Vec<u64>,
    updates: Vec<FakeUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FakeUpdate {
    ModelSize(WebContentSize),
    Navigation(NavigationTarget),
    CookieStorageFile(std::path::PathBuf),
    StopLoading,
    AdjustZoom(crate::ZoomDelta),
    Find(crate::FindAction),
    SyntheticKeyPress(crate::SyntheticKeyPress),
}

#[derive(Debug)]
struct FakeView {
    generation: WebViewGeneration,
}

impl Platform for FakePlatform {
    type Host = u64;
    type PendingCreate = ();
    type View = FakeView;

    fn register_host(&mut self, id: HostWindowId, identity: Self::Host) -> HostRegistration {
        self.hosts.insert(id);
        match self.host_identities.insert(id, identity) {
            None => HostRegistration::Added,
            Some(previous) if previous == identity => HostRegistration::Unchanged,
            Some(_) => HostRegistration::Replaced,
        }
    }

    fn unregister_host(&mut self, host: HostWindowId) {
        self.hosts.remove(&host);
        self.host_identities.remove(&host);
    }

    fn missing_prerequisites(&self, _request: &PlatformCreateRequest) -> MissingPrerequisites {
        let mut missing = MissingPrerequisites::empty();
        if self.hosts.is_empty() {
            missing |= MissingPrerequisites::HOST;
        }
        if self.runtime_pending {
            missing |= MissingPrerequisites::RUNTIME;
        }
        missing
    }

    fn begin_create(
        &mut self,
        request: PlatformCreateRequest,
    ) -> Result<CreateOutcome<Self::View, Self::PendingCreate>, String> {
        let generation = request.generation();
        self.creates.push(request);
        if self.asynchronous {
            Ok(CreateOutcome::Pending(()))
        } else {
            Ok(CreateOutcome::Ready(FakeView { generation }))
        }
    }

    fn drain_events(&mut self) -> Vec<BackendEvent<Self::View>> {
        std::mem::take(&mut self.events)
    }

    fn activate_pending(
        &mut self,
        generation: WebViewGeneration,
        _pending: &mut Self::PendingCreate,
        presentation: PlatformPresentation<'_>,
    ) -> Result<Option<Self::View>, String> {
        if self.activate_on_presentation
            && matches!(presentation, PlatformPresentation::Visible { .. })
        {
            Ok(Some(FakeView { generation }))
        } else {
            Ok(None)
        }
    }

    fn input(
        &mut self,
        generation: WebViewGeneration,
        _view: &mut Self::View,
        input: WebViewInput,
    ) -> Result<(), String> {
        self.inputs.push((generation, input));
        Ok(())
    }

    fn update(
        &mut self,
        _view: &mut Self::View,
        update: crate::backend::PlatformUpdate<'_>,
    ) -> Result<(), String> {
        match update {
            crate::backend::PlatformUpdate::ModelSize(size) => {
                self.updates.push(FakeUpdate::ModelSize(size));
            }
            crate::backend::PlatformUpdate::Navigation(target) => {
                self.updates.push(FakeUpdate::Navigation(target.clone()));
            }
            crate::backend::PlatformUpdate::SetCookieStorageFile(path) => {
                self.updates
                    .push(FakeUpdate::CookieStorageFile(path.to_path_buf()));
            }
            crate::backend::PlatformUpdate::StopLoading => {
                self.updates.push(FakeUpdate::StopLoading);
            }
            crate::backend::PlatformUpdate::AdjustZoom(delta) => {
                self.updates.push(FakeUpdate::AdjustZoom(delta));
            }
            crate::backend::PlatformUpdate::Find(action) => {
                self.updates.push(FakeUpdate::Find(action.clone()));
            }
            crate::backend::PlatformUpdate::SyntheticKeyPress(key) => {
                self.updates.push(FakeUpdate::SyntheticKeyPress(key));
            }
            crate::backend::PlatformUpdate::History(_)
            | crate::backend::PlatformUpdate::EvaluateScript(_)
            | crate::backend::PlatformUpdate::Focus(_) => {}
        }
        Ok(())
    }

    fn present(
        &mut self,
        generation: WebViewGeneration,
        _view: &mut Self::View,
        presentation: PlatformPresentation<'_>,
    ) -> Result<(), String> {
        if let PlatformPresentation::Visible { host, .. } = presentation
            && let Some(identity) = self.host_identities.get(&host)
        {
            self.presented_host_identities.push(*identity);
        }
        self.presentations.push((
            generation,
            match presentation {
                PlatformPresentation::Hidden => None,
                PlatformPresentation::Visible { placement, .. } => Some(placement.occurrence()),
            },
        ));
        Ok(())
    }

    fn close(&mut self, view: Self::View) {
        self.closed.push(view.generation);
    }
}

impl FakePlatform {
    fn complete(&mut self, id: WebViewId, generation: WebViewGeneration) {
        self.events.push(BackendEvent::CreateFinished {
            id,
            generation,
            result: Ok(FakeView { generation }),
        });
    }
}

fn create(id: WebViewId) -> WebViewCreate {
    WebViewCreate {
        id,
        storage: StoragePartition::Ephemeral(WebProfileId::new(1)),
        relationship: BrowsingRelationship::Independent,
        initial_size: WebContentSize::new(320, 200).unwrap(),
        policy: WebViewPolicy::default(),
        initial_navigation: Some(NavigationTarget::Uri("https://first.invalid/".into())),
    }
}

#[test]
fn webview_service_never_forces_a_periodic_event_loop_deadline() {
    let host = HostWindowId::new(1);
    let mut callback_platform = FakePlatform::default();
    callback_platform.hosts.insert(host);
    let mut callback_system = WebViewSystemImpl::new(callback_platform);
    callback_system
        .command(WebViewCommand::Create(create(WebViewId::new(6))))
        .unwrap();
    // This is a compile-time API assertion: neither `Platform` nor
    // `WebViewSystemImpl` exposes a polling deadline. Backends can only make
    // progress by publishing a wake and being serviced in response.
    callback_system.service();
    assert_eq!(
        callback_system.state(WebViewId::new(6)),
        Some(WebViewState::Ready)
    );
}

#[test]
fn native_runtime_completion_retries_waiting_creates_without_a_nested_loop() {
    let id = WebViewId::new(8);
    let host = HostWindowId::new(1);
    let mut platform = FakePlatform {
        runtime_pending: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);

    system.command(WebViewCommand::Create(create(id))).unwrap();
    assert_eq!(system.state(id), Some(WebViewState::Waiting));
    assert!(system.platform().creates.is_empty());

    system.platform_mut().runtime_pending = false;
    system.service();

    assert_eq!(system.state(id), Some(WebViewState::Ready));
    assert_eq!(system.platform().creates.len(), 1);
}

#[test]
fn runtime_completion_activates_a_view_whose_scene_arrived_while_waiting() {
    let id = WebViewId::new(9);
    let host = HostWindowId::new(2);
    let mut platform = FakePlatform {
        asynchronous: true,
        activate_on_presentation: true,
        runtime_pending: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();
    let placement = ResolvedWebViewPlacement::new(
        id,
        WebViewOccurrenceId::new(1),
        DisplayWindowId::new(1),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        DeviceScale::ONE,
    )
    .unwrap();
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(1), vec![placement])
                .unwrap(),
        )
        .unwrap();

    system.platform_mut().runtime_pending = false;
    system.service();

    assert_eq!(system.state(id), Some(WebViewState::Ready));
}

#[test]
fn pre_ready_state_converges_before_native_creation() {
    let id = WebViewId::new(17);
    let mut system = WebViewSystemImpl::new(FakePlatform::default());

    system.command(WebViewCommand::Create(create(id))).unwrap();
    system
        .command(WebViewCommand::SetModelSize {
            id,
            size: WebContentSize::new(800, 600).unwrap(),
        })
        .unwrap();
    system
        .command(WebViewCommand::Navigate {
            id,
            target: NavigationTarget::Uri("https://latest.invalid/".into()),
        })
        .unwrap();

    assert_eq!(system.state(id), Some(WebViewState::Waiting));
    assert!(system.platform().creates.is_empty());

    system.register_host(HostWindowId::new(9), 1);

    assert_eq!(system.state(id), Some(WebViewState::Ready));
    let [request] = system.platform().creates.as_slice() else {
        panic!("native creation must occur exactly once")
    };
    assert_eq!(request.size(), WebContentSize::new(800, 600).unwrap());
    assert_eq!(
        request.navigation(),
        Some(&NavigationTarget::Uri("https://latest.invalid/".into()))
    );
    assert_eq!(
        system.drain_events(),
        vec![WebViewEvent::Ready {
            id,
            generation: WebViewGeneration::new(1),
        }]
    );
}

#[test]
fn desired_state_changed_during_native_creation_converges_before_ready() {
    let id = WebViewId::new(19);
    let host = HostWindowId::new(1);
    let mut platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);

    system.command(WebViewCommand::Create(create(id))).unwrap();
    system
        .command(WebViewCommand::SetModelSize {
            id,
            size: WebContentSize::new(800, 600).unwrap(),
        })
        .unwrap();
    system
        .command(WebViewCommand::Navigate {
            id,
            target: NavigationTarget::Uri("https://latest.invalid/".into()),
        })
        .unwrap();

    system
        .platform_mut()
        .complete(id, WebViewGeneration::new(1));
    system.service();

    assert_eq!(system.state(id), Some(WebViewState::Ready));
    assert_eq!(
        system.platform().updates,
        vec![
            FakeUpdate::ModelSize(WebContentSize::new(800, 600).unwrap()),
            FakeUpdate::Navigation(NavigationTarget::Uri("https://latest.invalid/".into())),
        ],
        "a view must observe the latest declarative state before Ready"
    );
}

#[test]
fn history_is_rejected_until_the_native_view_is_ready() {
    let id = WebViewId::new(18);
    let mut system = WebViewSystemImpl::new(FakePlatform::default());
    system.command(WebViewCommand::Create(create(id))).unwrap();

    assert_eq!(
        system.command(WebViewCommand::History {
            id,
            action: HistoryAction::Back,
        }),
        Err(WebViewCommandError::NotReady(id))
    );
}

#[test]
fn command_and_event_protocol_is_shareable_but_system_is_thread_affine() {
    static_assertions::assert_impl_all!(WebViewCommand: Send, Sync);
    static_assertions::assert_impl_all!(WebViewEvent: Send, Sync);
    static_assertions::assert_impl_all!(WebViewFrame: Send);
    static_assertions::assert_impl_all!(WebViewInput: Send, Sync);
    static_assertions::assert_not_impl_any!(WebViewSystemImpl<FakePlatform>: Send, Sync);
}

#[test]
fn input_is_typed_and_only_reaches_a_ready_generation() {
    let id = WebViewId::new(19);
    let host = HostWindowId::new(1);
    let occurrence = WebViewOccurrenceId::new(9);
    let input = WebViewInput::PointerButton {
        position: WebContentPoint::new(12.5, 8.0),
        button: PointerButton::Primary,
        state: ButtonState::Pressed,
        modifiers: WebViewModifiers::CONTROL | WebViewModifiers::SHIFT,
    };
    let mut system = WebViewSystemImpl::new(FakePlatform::default());

    system.command(WebViewCommand::Create(create(id))).unwrap();
    assert_eq!(system.presented_target(id), None);

    system.register_host(host, 1);
    assert_eq!(system.presented_target(id), None);
    let rect = RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap();
    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(1),
        rect,
        rect,
        DeviceScale::ONE,
    )
    .unwrap();
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(
                host,
                WebViewSceneRevision::new(1),
                vec![placement.clone()],
            )
            .unwrap(),
        )
        .unwrap();

    let target = system.presented_target(id).unwrap();
    system.input(target, input).unwrap();

    assert_eq!(
        system.platform().inputs,
        vec![(WebViewGeneration::new(1), input)]
    );

    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(2), vec![placement])
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        system.input(target, input),
        Err(WebViewCommandError::StaleInputScene {
            view: id,
            current: WebViewSceneRevision::new(2),
            received: WebViewSceneRevision::new(1),
        })
    );
}

#[test]
fn presentation_sync_attaches_and_hides_one_typed_occurrence() {
    let id = WebViewId::new(20);
    let host = HostWindowId::new(3);
    let occurrence = WebViewOccurrenceId::new(44);
    let mut platform = FakePlatform::default();
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();

    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(5),
        RootSurfaceRect::new(10.0, 20.0, 320.0, 200.0).unwrap(),
        RootSurfaceRect::new(10.0, 20.0, 320.0, 200.0).unwrap(),
        DeviceScale::ONE,
    )
    .unwrap();
    let visible =
        ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(7), vec![placement]).unwrap();

    assert!(system.synchronize_presentation(visible).unwrap().changed());
    assert_eq!(
        system.platform().presentations,
        vec![(WebViewGeneration::new(1), Some(occurrence))]
    );

    let hidden =
        ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(8), Vec::new()).unwrap();
    assert!(system.synchronize_presentation(hidden).unwrap().changed());
    assert_eq!(
        system.platform().presentations,
        vec![
            (WebViewGeneration::new(1), Some(occurrence)),
            (WebViewGeneration::new(1), None),
        ]
    );
}

/// A logical frame id can survive replacement of the native window behind
/// it.  The current placement must be applied to that replacement even when
/// redisplay produced no new scene revision.
#[test]
fn replacing_a_native_host_reapplies_the_current_scene() {
    let id = WebViewId::new(25);
    let host = HostWindowId::new(8);
    let occurrence = WebViewOccurrenceId::new(50);
    let mut system = WebViewSystemImpl::new(FakePlatform::default());
    system.register_host(host, 1);
    system.command(WebViewCommand::Create(create(id))).unwrap();

    let rect = RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap();
    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(10),
        rect,
        rect,
        DeviceScale::ONE,
    )
    .unwrap();
    let scene = || {
        ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(14), vec![placement.clone()])
            .unwrap()
    };

    system.synchronize_presentation(scene()).unwrap();
    system.register_host(host, 2);
    system.synchronize_presentation(scene()).unwrap();

    assert_eq!(
        system.platform().presented_host_identities,
        vec![1, 2],
        "an unchanged logical scene must be rebound to the replacement native host"
    );
}

#[test]
fn unregistering_a_host_hides_its_views_and_releases_the_attachment() {
    let id = WebViewId::new(24);
    let first_host = HostWindowId::new(6);
    let second_host = HostWindowId::new(7);
    let mut platform = FakePlatform::default();
    platform.hosts.insert(first_host);
    platform.hosts.insert(second_host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();

    let placement = |occurrence| {
        ResolvedWebViewPlacement::new(
            id,
            WebViewOccurrenceId::new(occurrence),
            DisplayWindowId::new(8),
            RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
            RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
            DeviceScale::ONE,
        )
        .unwrap()
    };
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(
                first_host,
                WebViewSceneRevision::new(11),
                vec![placement(47)],
            )
            .unwrap(),
        )
        .unwrap();

    system.unregister_host(first_host);
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(
                second_host,
                WebViewSceneRevision::new(12),
                vec![placement(48)],
            )
            .unwrap(),
        )
        .unwrap();

    assert_eq!(
        system.platform().presentations,
        vec![
            (
                WebViewGeneration::new(1),
                Some(WebViewOccurrenceId::new(47))
            ),
            (WebViewGeneration::new(1), None),
            (
                WebViewGeneration::new(1),
                Some(WebViewOccurrenceId::new(48))
            ),
        ]
    );
}

#[test]
fn presentation_arriving_during_async_creation_converges_when_ready() {
    let id = WebViewId::new(21);
    let host = HostWindowId::new(4);
    let occurrence = WebViewOccurrenceId::new(45);
    let mut platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();
    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(6),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        DeviceScale::ONE,
    )
    .unwrap();
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(9), vec![placement])
                .unwrap(),
        )
        .unwrap();
    assert!(system.platform().presentations.is_empty());

    system
        .platform_mut()
        .complete(id, WebViewGeneration::new(1));
    system.service();

    assert_eq!(
        system.platform().presentations,
        vec![(WebViewGeneration::new(1), Some(occurrence))]
    );
}

#[test]
fn recreated_view_converges_to_the_existing_presentation() {
    let id = WebViewId::new(34);
    let host = HostWindowId::new(8);
    let occurrence = WebViewOccurrenceId::new(49);
    let mut platform = FakePlatform::default();
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();
    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(9),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        DeviceScale::ONE,
    )
    .unwrap();
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(13), vec![placement])
                .unwrap(),
        )
        .unwrap();

    system.command(WebViewCommand::Close { id }).unwrap();
    system.command(WebViewCommand::Create(create(id))).unwrap();

    assert_eq!(
        system.platform().presentations,
        vec![
            (WebViewGeneration::new(1), Some(occurrence)),
            (WebViewGeneration::new(2), Some(occurrence)),
        ]
    );
}

#[test]
fn a_visible_presentation_can_activate_a_host_bound_pending_view() {
    let id = WebViewId::new(22);
    let host = HostWindowId::new(5);
    let occurrence = WebViewOccurrenceId::new(46);
    let mut platform = FakePlatform {
        asynchronous: true,
        activate_on_presentation: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(host);
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();

    let placement = ResolvedWebViewPlacement::new(
        id,
        occurrence,
        DisplayWindowId::new(7),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        RootSurfaceRect::new(0.0, 0.0, 320.0, 200.0).unwrap(),
        DeviceScale::ONE,
    )
    .unwrap();
    system
        .synchronize_presentation(
            ResolvedWebViewScene::try_new(host, WebViewSceneRevision::new(10), vec![placement])
                .unwrap(),
        )
        .unwrap();

    assert_eq!(system.state(id), Some(WebViewState::Ready));
    assert_eq!(
        system.drain_events(),
        vec![WebViewEvent::Ready {
            id,
            generation: WebViewGeneration::new(1),
        }]
    );
}

#[test]
fn stale_async_create_completion_cannot_replace_a_new_generation() {
    let id = WebViewId::new(23);
    let mut platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(HostWindowId::new(1));
    let mut system = WebViewSystemImpl::new(platform);

    system.command(WebViewCommand::Create(create(id))).unwrap();
    assert_eq!(system.state(id), Some(WebViewState::Creating));
    system.command(WebViewCommand::Close { id }).unwrap();
    assert_eq!(
        system.drain_events(),
        vec![WebViewEvent::Closed {
            id,
            generation: WebViewGeneration::new(1),
        }]
    );

    system.command(WebViewCommand::Create(create(id))).unwrap();
    system
        .platform_mut()
        .complete(id, WebViewGeneration::new(1));
    system
        .platform_mut()
        .complete(id, WebViewGeneration::new(2));
    system.service();

    assert_eq!(system.state(id), Some(WebViewState::Ready));
    assert_eq!(
        system.drain_events(),
        vec![WebViewEvent::Ready {
            id,
            generation: WebViewGeneration::new(2),
        }]
    );
    assert_eq!(system.platform().closed, vec![WebViewGeneration::new(1)]);
}

#[test]
fn related_view_must_already_exist_and_use_the_same_storage_partition() {
    let parent = WebViewId::new(30);
    let child = WebViewId::new(31);
    let mut platform = FakePlatform::default();
    platform.hosts.insert(HostWindowId::new(1));
    let mut system = WebViewSystemImpl::new(platform);
    let mut related = create(child);
    related.relationship = BrowsingRelationship::Related(parent);

    assert_eq!(
        system.command(WebViewCommand::Create(related.clone())),
        Err(WebViewCommandError::MissingRelatedView {
            view: child,
            related: parent,
        })
    );
    assert_eq!(system.state(child), None);

    system
        .command(WebViewCommand::Create(create(parent)))
        .unwrap();
    related.storage = StoragePartition::Persistent(WebProfileId::new(1));
    assert_eq!(
        system.command(WebViewCommand::Create(related)),
        Err(WebViewCommandError::IncompatibleRelatedStorage {
            view: child,
            related: parent,
        })
    );
    assert_eq!(system.state(child), None);
}

#[test]
fn related_view_waits_for_its_parent_generation_to_be_ready() {
    let parent = WebViewId::new(32);
    let child = WebViewId::new(33);
    let mut platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(HostWindowId::new(1));
    let mut system = WebViewSystemImpl::new(platform);
    system
        .command(WebViewCommand::Create(create(parent)))
        .unwrap();
    let mut related = create(child);
    related.relationship = BrowsingRelationship::Related(parent);

    system.command(WebViewCommand::Create(related)).unwrap();

    assert_eq!(system.state(parent), Some(WebViewState::Creating));
    assert_eq!(system.state(child), Some(WebViewState::Waiting));
    assert_eq!(system.platform().creates.len(), 1);

    system
        .platform_mut()
        .complete(parent, WebViewGeneration::new(1));
    system.service();

    assert_eq!(system.state(parent), Some(WebViewState::Ready));
    assert_eq!(system.state(child), Some(WebViewState::Creating));
    assert_eq!(system.platform().creates.len(), 2);
}

#[test]
fn cookie_storage_file_converges_when_queued_before_ready() {
    let id = WebViewId::new(40);
    let mut platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    platform.hosts.insert(HostWindowId::new(1));
    let mut system = WebViewSystemImpl::new(platform);
    system.command(WebViewCommand::Create(create(id))).unwrap();
    assert_eq!(system.state(id), Some(WebViewState::Creating));

    let cookie_file = std::path::PathBuf::from("/tmp/neomacs-cookies.txt");
    system
        .command(WebViewCommand::SetCookieStorageFile {
            id,
            path: cookie_file.clone(),
        })
        .expect("cookie storage file may be set before view reaches Ready");
    assert!(system.platform().updates.is_empty());

    system
        .platform_mut()
        .complete(id, WebViewGeneration::new(1));
    system.service();
    assert_eq!(system.state(id), Some(WebViewState::Ready));
    assert_eq!(
        system.platform().updates,
        vec![FakeUpdate::CookieStorageFile(cookie_file)]
    );

    // When both a cookie storage file and an initial navigation are queued while
    // `Waiting`, native creation must defer navigation so cookie storage is
    // configured before the first navigation begins.
    let waiting_id = WebViewId::new(43);
    let mut waiting_system = WebViewSystemImpl::new(FakePlatform::default());
    let mut spec = create(waiting_id);
    let nav = NavigationTarget::Uri("https://cookies-first.example/".to_owned());
    spec.initial_navigation = Some(nav.clone());
    waiting_system
        .command(WebViewCommand::Create(spec))
        .unwrap();
    assert_eq!(
        waiting_system.state(waiting_id),
        Some(WebViewState::Waiting)
    );

    let waiting_cookie = std::path::PathBuf::from("/tmp/waiting-cookies.txt");
    waiting_system
        .command(WebViewCommand::SetCookieStorageFile {
            id: waiting_id,
            path: waiting_cookie.clone(),
        })
        .unwrap();
    waiting_system.register_host(HostWindowId::new(1), 1);
    assert_eq!(waiting_system.state(waiting_id), Some(WebViewState::Ready));
    assert_eq!(waiting_system.platform().creates[0].navigation(), None);
    assert_eq!(
        waiting_system.platform().updates,
        vec![
            FakeUpdate::CookieStorageFile(waiting_cookie),
            FakeUpdate::Navigation(nav),
        ]
    );
}

#[test]
fn zoom_delta_history_snapshot_and_js_helpers_enforce_invariants() {
    use std::num::NonZeroI32;

    use crate::backend::{build_js_synthetic_key, build_js_window_find};
    use crate::{SyntheticKeyPress, WebFindOptions, WebHistoryItem, WebHistorySnapshot, ZoomDelta};

    assert_eq!(ZoomDelta::new(f64::NAN), None);
    assert_eq!(ZoomDelta::new(f64::INFINITY), None);
    assert_eq!(ZoomDelta::new(f64::NEG_INFINITY), None);
    assert_eq!(ZoomDelta::new(-0.0), ZoomDelta::new(0.0));
    assert_eq!(ZoomDelta::new(0.1).unwrap().get(), 0.1);

    let history = WebHistorySnapshot {
        back: vec![WebHistoryItem {
            title: "Prev".to_owned(),
            uri: "https://prev.example".to_owned(),
        }],
        current: Some(WebHistoryItem {
            title: "Now".to_owned(),
            uri: "https://now.example".to_owned(),
        }),
        forward: vec![
            WebHistoryItem {
                title: "Next1".to_owned(),
                uri: "https://next1.example".to_owned(),
            },
            WebHistoryItem {
                title: "Next2".to_owned(),
                uri: "https://next2.example".to_owned(),
            },
        ],
    };
    assert!(history.contains_relative(NonZeroI32::new(-1).unwrap()));
    assert!(!history.contains_relative(NonZeroI32::new(-2).unwrap()));
    assert!(history.contains_relative(NonZeroI32::new(1).unwrap()));
    assert!(history.contains_relative(NonZeroI32::new(2).unwrap()));
    assert!(!history.contains_relative(NonZeroI32::new(3).unwrap()));

    let find_js = build_js_window_find(
        "he\"llo",
        WebFindOptions::CASE_INSENSITIVE | WebFindOptions::WRAP_AROUND,
        None,
    );
    assert_eq!(find_js, r#"window.find("he\"llo", false, false, true);"#);
    let rev_js = build_js_window_find("needle", WebFindOptions::WRAP_AROUND, Some(true));
    assert_eq!(rev_js, r#"window.find("needle", true, true, true);"#);

    let key_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: b'a' as u32,
        modifiers: WebViewModifiers::CONTROL,
    });
    assert!(key_js.contains(r#"var k="a""#));
    assert!(key_js.contains("ct=true"));

    let arrow_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: 0xff51,
        modifiers: WebViewModifiers::empty(),
    });
    assert!(arrow_js.contains(r#"var k="ArrowLeft""#));
    assert!(arrow_js.contains("setSelectionRange"));
    assert!(arrow_js.contains("sel.modify"));
    assert!(arrow_js.contains("prevChar("));

    let f1_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: 0xffbe,
        modifiers: WebViewModifiers::empty(),
    });
    assert!(f1_js.contains(r#"var k="F1""#));
    assert!(f1_js.contains("var txt=null;"));

    let f12_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: 0xffc9,
        modifiers: WebViewModifiers::empty(),
    });
    assert!(f12_js.contains(r#"var k="F12""#));
    assert!(f12_js.contains("var txt=null;"));

    let tab_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: 0xff09,
        modifiers: WebViewModifiers::empty(),
    });
    assert!(tab_js.contains(r#"var k="Tab""#));
    assert!(tab_js.contains("var txt=null;"));
    assert!(tab_js.contains("document.activeElement===cand"));

    let enter_js = build_js_synthetic_key(SyntheticKeyPress {
        key_value: 0xff0d,
        modifiers: WebViewModifiers::empty(),
    });
    assert!(enter_js.contains(r#"var k="Enter""#));
    assert!(enter_js.contains("requestSubmit"));
    assert!(enter_js.contains("it==='button'"));
    assert!(enter_js.contains("el.readOnly||el.disabled"));
    assert!(enter_js.contains("else if(isTA){if(!locked){"));
}

#[test]
fn early_stop_zoom_and_find_converge_when_view_becomes_ready() {
    use crate::{FindAction, SyntheticKeyPress, WebFindOptions, ZoomDelta};

    // Case 1: StopLoading while Waiting cancels the saved initial navigation before creation begins.
    let waiting_id = WebViewId::new(41);
    let mut system = WebViewSystemImpl::new(FakePlatform::default());
    let mut spec = create(waiting_id);
    spec.initial_navigation = Some(NavigationTarget::Uri(
        "https://cancelled.example/".to_owned(),
    ));
    system.command(WebViewCommand::Create(spec)).unwrap();
    assert_eq!(system.state(waiting_id), Some(WebViewState::Waiting));

    system
        .command(WebViewCommand::StopLoading { id: waiting_id })
        .expect("stop while waiting cancels pending navigation");
    system
        .command(WebViewCommand::AdjustZoom {
            id: waiting_id,
            delta: ZoomDelta::new(0.25).unwrap(),
        })
        .unwrap();
    system
        .command(WebViewCommand::AdjustZoom {
            id: waiting_id,
            delta: ZoomDelta::new(0.25).unwrap(),
        })
        .unwrap();
    system
        .command(WebViewCommand::Find {
            id: waiting_id,
            action: FindAction::Search {
                query: "hello".to_owned(),
                options: WebFindOptions::CASE_INSENSITIVE,
            },
        })
        .unwrap();
    let queued_key = SyntheticKeyPress {
        key_value: 0xff51,
        modifiers: WebViewModifiers::empty(),
    };
    system
        .command(WebViewCommand::SyntheticKeyPress {
            id: waiting_id,
            key: queued_key,
        })
        .unwrap();
    system
        .command(WebViewCommand::Find {
            id: waiting_id,
            action: FindAction::Next,
        })
        .unwrap();

    system.register_host(HostWindowId::new(1), 1);
    assert_eq!(system.state(waiting_id), Some(WebViewState::Ready));
    assert_eq!(system.platform().creates[0].navigation(), None);
    assert_eq!(
        system.platform().updates,
        vec![
            FakeUpdate::AdjustZoom(ZoomDelta::new(0.25).unwrap()),
            FakeUpdate::AdjustZoom(ZoomDelta::new(0.25).unwrap()),
            FakeUpdate::Find(FindAction::Search {
                query: "hello".to_owned(),
                options: WebFindOptions::CASE_INSENSITIVE,
            }),
            FakeUpdate::SyntheticKeyPress(queued_key),
            FakeUpdate::Find(FindAction::Next),
        ]
    );

    // Case 2: StopLoading while Creating stops the submitted navigation once Ready.
    let creating_id = WebViewId::new(42);
    let mut async_platform = FakePlatform {
        asynchronous: true,
        ..FakePlatform::default()
    };
    async_platform.hosts.insert(HostWindowId::new(1));
    let mut async_system = WebViewSystemImpl::new(async_platform);
    let mut spec2 = create(creating_id);
    spec2.initial_navigation = Some(NavigationTarget::Uri("https://slow.example/".to_owned()));
    async_system.command(WebViewCommand::Create(spec2)).unwrap();
    assert_eq!(
        async_system.state(creating_id),
        Some(WebViewState::Creating)
    );

    async_system
        .command(WebViewCommand::StopLoading { id: creating_id })
        .expect("stop while creating queues stop_loading for ready convergence");
    async_system
        .command(WebViewCommand::AdjustZoom {
            id: creating_id,
            delta: ZoomDelta::new(-0.1).unwrap(),
        })
        .unwrap();
    async_system
        .platform_mut()
        .complete(creating_id, WebViewGeneration::new(1));
    async_system.service();
    assert_eq!(async_system.state(creating_id), Some(WebViewState::Ready));
    assert_eq!(
        async_system.platform().updates,
        vec![
            FakeUpdate::StopLoading,
            FakeUpdate::AdjustZoom(ZoomDelta::new(-0.1).unwrap()),
        ]
    );
}

#[test]
fn session_history_tracker_tracks_commits_back_forward_truncation_and_titles() {
    use crate::backend::{HistoryBounds, NavigationCommitKind, SessionHistoryTracker};
    use crate::{WebHistoryItem, WebHistorySnapshot};

    let no_bounds = HistoryBounds::default();
    let mut tracker = SessionHistoryTracker::default();
    assert_eq!(tracker.snapshot(), WebHistorySnapshot::default());

    tracker.record_navigation_commit(
        "https://one.example/".to_owned(),
        "One".to_owned(),
        NavigationCommitKind::NewDocument,
        None,
        no_bounds,
    );
    tracker.record_navigation_commit(
        "https://two.example/".to_owned(),
        "Two".to_owned(),
        NavigationCommitKind::NewDocument,
        None,
        no_bounds,
    );
    tracker.record_navigation_commit(
        "https://three.example/".to_owned(),
        "".to_owned(),
        NavigationCommitKind::NewDocument,
        None,
        no_bounds,
    );
    tracker.record_title_change("Three".to_owned());
    assert_eq!(
        tracker.snapshot(),
        WebHistorySnapshot {
            back: vec![
                WebHistoryItem {
                    title: "Two".to_owned(),
                    uri: "https://two.example/".to_owned(),
                },
                WebHistoryItem {
                    title: "One".to_owned(),
                    uri: "https://one.example/".to_owned(),
                },
            ],
            current: Some(WebHistoryItem {
                title: "Three".to_owned(),
                uri: "https://three.example/".to_owned(),
            }),
            forward: Vec::new(),
        }
    );

    // Jump back by -2 to "One" with bound relative offset.
    tracker.record_navigation_commit(
        "https://one.example/".to_owned(),
        "One".to_owned(),
        NavigationCommitKind::BackOrForward,
        Some(-2),
        no_bounds,
    );
    assert_eq!(
        tracker.snapshot(),
        WebHistorySnapshot {
            back: Vec::new(),
            current: Some(WebHistoryItem {
                title: "One".to_owned(),
                uri: "https://one.example/".to_owned(),
            }),
            forward: vec![
                WebHistoryItem {
                    title: "Two".to_owned(),
                    uri: "https://two.example/".to_owned(),
                },
                WebHistoryItem {
                    title: "Three".to_owned(),
                    uri: "https://three.example/".to_owned(),
                },
            ],
        }
    );

    // Navigating to a fresh page truncates forward history.
    tracker.record_navigation_commit(
        "https://four.example/".to_owned(),
        "Four".to_owned(),
        NavigationCommitKind::NewDocument,
        None,
        no_bounds,
    );
    assert_eq!(
        tracker.snapshot(),
        WebHistorySnapshot {
            back: vec![WebHistoryItem {
                title: "One".to_owned(),
                uri: "https://one.example/".to_owned(),
            }],
            current: Some(WebHistoryItem {
                title: "Four".to_owned(),
                uri: "https://four.example/".to_owned(),
            }),
            forward: Vec::new(),
        }
    );

    // Navigating via a normal link back to an earlier URL (A -> B -> A) records
    // a fresh visit rather than moving the cursor backward.
    tracker.record_navigation_commit(
        "https://one.example/".to_owned(),
        "One again".to_owned(),
        NavigationCommitKind::NewDocument,
        None,
        no_bounds,
    );
    assert_eq!(
        tracker.snapshot(),
        WebHistorySnapshot {
            back: vec![
                WebHistoryItem {
                    title: "Four".to_owned(),
                    uri: "https://four.example/".to_owned(),
                },
                WebHistoryItem {
                    title: "One".to_owned(),
                    uri: "https://one.example/".to_owned(),
                },
            ],
            current: Some(WebHistoryItem {
                title: "One again".to_owned(),
                uri: "https://one.example/".to_owned(),
            }),
            forward: Vec::new(),
        }
    );

    // A NewDocument commit never applies a bound offset even if one were passed.
    tracker.record_navigation_commit(
        "https://five.example/".to_owned(),
        "Five".to_owned(),
        NavigationCommitKind::NewDocument,
        Some(-1),
        no_bounds,
    );
    assert_eq!(
        tracker.snapshot().current.as_ref().unwrap().uri,
        "https://five.example/"
    );
    assert_eq!(tracker.snapshot().back.len(), 3);

    // Page-initiated `history.go(-3)` to the first "One" with `can_go_back=false`
    // lands on index 0 rather than the repeated second "One".
    tracker.record_navigation_commit(
        "https://one.example/".to_owned(),
        "One".to_owned(),
        NavigationCommitKind::BackOrForward,
        None,
        HistoryBounds {
            can_go_back: Some(false),
            can_go_forward: Some(true),
        },
    );
    assert!(tracker.snapshot().back.is_empty());
    assert_eq!(tracker.snapshot().forward.len(), 3);

    // Reloading updates the current entry without altering back/forward lists.
    tracker.record_navigation_commit(
        "https://one.example/".to_owned(),
        "One reloaded".to_owned(),
        NavigationCommitKind::Reload,
        Some(-1),
        no_bounds,
    );
    assert_eq!(
        tracker.snapshot().current,
        Some(WebHistoryItem {
            title: "One reloaded".to_owned(),
            uri: "https://one.example/".to_owned(),
        })
    );
    assert!(tracker.snapshot().back.is_empty());
    assert_eq!(tracker.snapshot().forward.len(), 3);
}
