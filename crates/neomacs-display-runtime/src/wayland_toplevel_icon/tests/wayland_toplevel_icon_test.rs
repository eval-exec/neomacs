use super::*;
use winit::event_loop::EventLoop;
use winit::platform::wayland::EventLoopBuilderExtWayland;

#[test]
fn private_wayland_compositor_accepts_native_toplevel_icon() {
    let _compositor = crate::wayland_live_test_compositor::PrivateWaylandCompositor::start_labwc(
        "wayland-toplevel-icon",
    );
    let mut builder = EventLoop::builder();
    EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
    let event_loop = builder
        .build()
        .expect("connect to private Wayland compositor");
    struct IconTest;
    impl winit::application::ApplicationHandler for IconTest {
        fn can_create_surfaces(&mut self, event_loop: &dyn winit::event_loop::ActiveEventLoop) {
            let window = event_loop
                .create_window(crate::window_identity::apply_platform_window_identity(
                    winit::window::WindowAttributes::default(),
                    event_loop,
                    &crate::window_identity::WindowIdentity::default(),
                    false,
                    winit::window::ImeEnableRequest::new(
                        winit::window::ImeCapabilities::new(),
                        winit::window::ImeRequestData::default(),
                    )
                    .expect("no capability needs an initial value"),
                ))
                .expect("create private Wayland window");
            let pixels = crate::window_icon::load_window_icon().expect("decode canonical icon");
            let mut service = WaylandToplevelIconService::new();
            service
                .apply(
                    window.as_ref(),
                    event_loop.owned_display_handle(),
                    WaylandIconSource::Default(&pixels),
                )
                .expect("apply native Wayland toplevel icon");
            assert!(matches!(
                service.backend,
                Some(WaylandIconBackend::Protocol(_))
            ));
            service.shutdown();
            event_loop.exit();
        }
        fn window_event(
            &mut self,
            _: &dyn winit::event_loop::ActiveEventLoop,
            _: winit::window::WindowId,
            _: winit::event::WindowEvent,
        ) {
        }
    }
    event_loop
        .run_app(Box::new(IconTest))
        .expect("run private Wayland icon test");
}
