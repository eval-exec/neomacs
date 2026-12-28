#[cfg(target_os = "linux")]
use super::wayland_display_socket_reachable;
use super::{
    DaemonGuiHostingPlan, ExplicitDisplayRequest, LateDaemonDisplayPlan, LinuxDisplayBackend,
    LinuxDisplayEnv, LinuxEventLoopPlan, ResolvedLinuxBackend, classify_explicit_display,
    is_x11_display_name, plan_late_daemon_display, plan_linux_daemon_gui_hosting,
    plan_linux_event_loop, resolve_linux_event_loop_backend,
};

#[test]
fn x11_display_syntax_classification() {
    for x11 in [
        ":0",
        ":0.0",
        ":99",
        "localhost:10",
        "localhost:10.0",
        "unix:0",
        "tcp/127.0.0.1:0.1",
        "[::1]:0",
        "[::1]:12.3",
        "/tmp/launch-abc123/org.xquartz:0",
    ] {
        assert!(
            is_x11_display_name(x11),
            "expected {x11:?} to classify as X11 display syntax"
        );
        assert_eq!(
            classify_explicit_display(x11),
            Some(ExplicitDisplayRequest {
                backend: LinuxDisplayBackend::X11,
                display: x11.to_owned(),
            })
        );
    }

    for wayland in [
        "wayland-0",
        "wayland-1",
        "neomacs-infra-weston-12345-0",
        "/run/user/1000/wayland-0",
        "/tmp/dir:withcolon/wayland-0",
        "custom-socket",
    ] {
        assert!(
            !is_x11_display_name(wayland),
            "expected {wayland:?} NOT to classify as X11 display syntax"
        );
        assert_eq!(
            classify_explicit_display(wayland),
            Some(ExplicitDisplayRequest {
                backend: LinuxDisplayBackend::Wayland,
                display: wayland.to_owned(),
            })
        );
    }

    assert!(!is_x11_display_name(""));
    assert!(!is_x11_display_name(":"));
    assert!(!is_x11_display_name(":0."));
    assert!(!is_x11_display_name(":.0"));
    assert!(!is_x11_display_name(":abc"));
    assert!(!is_x11_display_name(":0\0"));
    assert_eq!(classify_explicit_display(""), None);
    assert_eq!(classify_explicit_display("wayland-0\0"), None);
}

#[test]
fn explicit_x11_display_forces_x11_even_when_wayland_env_is_set() {
    let env = LinuxDisplayEnv {
        wayland_display: Some("wayland-0".to_owned()),
        wayland_socket: Some("5".to_owned()),
        x11_display: Some(":1".to_owned()),
    };
    let explicit = classify_explicit_display(":0").unwrap();
    let plan = plan_linux_event_loop(Some(&explicit), &env);
    assert_eq!(plan, LinuxEventLoopPlan::Forced(explicit));

    let mut probed_x11 = None;
    let resolved = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || panic!("explicit X11 must not probe Wayland"),
        |display| {
            probed_x11 = Some(display.to_owned());
            Ok(())
        },
    )
    .expect("explicit X11 should succeed");
    assert_eq!(probed_x11.as_deref(), Some(":0"));
    assert_eq!(
        resolved,
        ResolvedLinuxBackend {
            backend: LinuxDisplayBackend::X11,
            fallback_from_wayland: None,
        }
    );
}

#[test]
fn explicit_x11_display_failure_does_not_fall_back_to_wayland() {
    let env = LinuxDisplayEnv {
        wayland_display: Some("wayland-0".to_owned()),
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    let explicit = classify_explicit_display(":99").unwrap();
    let plan = plan_linux_event_loop(Some(&explicit), &env);
    let err = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || panic!("explicit X11 failure must not probe Wayland"),
        |display| Err(format!("Cannot open X display {display}")),
    )
    .expect_err("explicit X11 failure must fail");
    assert!(err.contains(":99"), "unexpected error: {err}");
}

#[test]
fn explicit_wayland_display_forces_wayland_without_x11_fallback() {
    let env = LinuxDisplayEnv {
        wayland_display: None,
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    let explicit = classify_explicit_display("neomacs-infra-weston-42-0").unwrap();
    let plan = plan_linux_event_loop(Some(&explicit), &env);
    assert_eq!(plan, LinuxEventLoopPlan::Forced(explicit));

    let resolved = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || panic!("forced Wayland defers directly to winit without redundant probe"),
        |_| panic!("forced Wayland must not probe X11"),
    )
    .expect("forced Wayland resolves to Wayland");
    assert_eq!(
        resolved,
        ResolvedLinuxBackend {
            backend: LinuxDisplayBackend::Wayland,
            fallback_from_wayland: None,
        }
    );
}

#[test]
fn auto_mode_prefers_wayland_when_both_displays_are_healthy() {
    let env = LinuxDisplayEnv {
        wayland_display: Some("wayland-0".to_owned()),
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    let plan = plan_linux_event_loop(None, &env);
    assert_eq!(plan, LinuxEventLoopPlan::WaylandThenX11);

    let resolved = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || Ok(()),
        |_| panic!("healthy Wayland must not probe X11"),
    )
    .expect("healthy Wayland should be selected");
    assert_eq!(
        resolved,
        ResolvedLinuxBackend {
            backend: LinuxDisplayBackend::Wayland,
            fallback_from_wayland: None,
        }
    );
}

#[test]
fn auto_mode_falls_back_to_x11_when_wayland_connection_fails() {
    let env = LinuxDisplayEnv {
        wayland_display: Some("wayland-broken".to_owned()),
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    let plan = plan_linux_event_loop(None, &env);
    let mut probed_x11 = None;
    let resolved = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || Err("NoCompositor".to_owned()),
        |display| {
            probed_x11 = Some(display.to_owned());
            Ok(())
        },
    )
    .expect("broken Wayland with live X11 should fall back to X11");
    assert_eq!(probed_x11.as_deref(), Some(":0"));
    assert_eq!(
        resolved,
        ResolvedLinuxBackend {
            backend: LinuxDisplayBackend::X11,
            fallback_from_wayland: Some("NoCompositor".to_owned()),
        }
    );
}

#[test]
fn auto_mode_reports_both_errors_when_wayland_and_x11_fallback_both_fail() {
    let env = LinuxDisplayEnv {
        wayland_display: Some("wayland-broken".to_owned()),
        wayland_socket: None,
        x11_display: Some(":99".to_owned()),
    };
    let plan = plan_linux_event_loop(None, &env);
    let err = resolve_linux_event_loop_backend(
        &plan,
        &env,
        || Err("NoCompositor".to_owned()),
        |display| Err(format!("Cannot open X display {display}")),
    )
    .expect_err("both Wayland and X11 failing must return an error");
    assert!(err.contains("NoCompositor"), "missing Wayland error: {err}");
    assert!(err.contains(":99"), "missing X11 error: {err}");
}

#[test]
fn auto_mode_handles_wayland_socket_only_and_x11_only_and_none() {
    let socket_only = LinuxDisplayEnv {
        wayland_display: None,
        wayland_socket: Some("7".to_owned()),
        x11_display: None,
    };
    assert_eq!(
        plan_linux_event_loop(None, &socket_only),
        LinuxEventLoopPlan::WaylandOnly
    );

    let x11_only = LinuxDisplayEnv {
        wayland_display: None,
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    let x11_plan = plan_linux_event_loop(None, &x11_only);
    assert_eq!(x11_plan, LinuxEventLoopPlan::X11Only);
    let resolved = resolve_linux_event_loop_backend(
        &x11_plan,
        &x11_only,
        || panic!("X11-only must not probe Wayland"),
        |d| {
            assert_eq!(d, ":0");
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(resolved.backend, LinuxDisplayBackend::X11);
    assert_eq!(resolved.fallback_from_wayland, None);

    let none_env = LinuxDisplayEnv::default();
    let none_plan = plan_linux_event_loop(None, &none_env);
    assert_eq!(none_plan, LinuxEventLoopPlan::NoneConfigured);
    let err = resolve_linux_event_loop_backend(
        &none_plan,
        &none_env,
        || panic!("none must not probe Wayland"),
        |_| panic!("none must not probe X11"),
    )
    .expect_err("no display configured must fail");
    assert!(
        err.contains("--display"),
        "error should hint --display: {err}"
    );
    assert!(err.contains("-nw"), "error should hint -nw: {err}");
}

#[cfg(target_os = "linux")]
#[test]
fn mark_wayland_socket_cloexec_sets_flag_on_open_unix_socket() {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let (sock, _peer) = UnixStream::pair().expect("create unix socket pair");
    let fd = sock.as_raw_fd();
    // Clear FD_CLOEXEC to mirror an inherited WAYLAND_SOCKET descriptor.
    // SAFETY: `fd` is owned by `sock` for the duration of this test.
    unsafe {
        assert_ne!(libc::fcntl(fd, libc::F_SETFD, 0), -1);
    }
    assert!(super::mark_wayland_socket_cloexec(&fd.to_string()));
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    assert_ne!(flags, -1);
    assert_ne!(
        flags & libc::FD_CLOEXEC,
        0,
        "FD_CLOEXEC must be set after dropping WAYLAND_SOCKET"
    );
    assert!(!super::mark_wayland_socket_cloexec("not-a-fd"));
}

#[cfg(target_os = "linux")]
#[test]
fn wayland_display_socket_reachable_distinguishes_missing_live_and_stale_sockets() {
    let runtime = tempfile::tempdir().expect("runtime dir");
    let socket = runtime.path().join("wayland-late");
    let runtime_dir = Some(runtime.path().as_os_str());
    // Neither form names a socket before the compositor creates it.
    assert!(!wayland_display_socket_reachable(
        "wayland-late",
        runtime_dir
    ));
    assert!(!wayland_display_socket_reachable(
        socket.to_str().unwrap(),
        None
    ));

    let listener =
        std::os::unix::net::UnixListener::bind(&socket).expect("bind the compositor socket");
    assert!(wayland_display_socket_reachable(
        "wayland-late",
        runtime_dir
    ));
    assert!(wayland_display_socket_reachable(
        socket.to_str().unwrap(),
        None
    ));
    // A relative name needs XDG_RUNTIME_DIR to resolve against.
    assert!(!wayland_display_socket_reachable("wayland-late", None));

    // Once the compositor exits, the stale socket file still exists on disk
    // but must NOT be treated as reachable.
    drop(listener);
    assert!(socket.exists(), "stale socket file remains on disk");
    assert!(!wayland_display_socket_reachable(
        "wayland-late",
        runtime_dir
    ));
    assert!(!wayland_display_socket_reachable(
        socket.to_str().unwrap(),
        None
    ));
}

#[test]
fn plan_late_daemon_display_validates_explicit_names_before_opening_winit() {
    let wl_env = LinuxDisplayEnv {
        wayland_display: Some("wayland-late".to_owned()),
        wayland_socket: None,
        x11_display: None,
    };
    assert_eq!(
        plan_late_daemon_display(None, &wl_env, false),
        LateDaemonDisplayPlan::NoDisplayAvailable
    );
    assert_eq!(
        plan_late_daemon_display(Some("wayland-99"), &wl_env, false),
        LateDaemonDisplayPlan::NoDisplayAvailable
    );
    assert_eq!(
        plan_late_daemon_display(None, &wl_env, true),
        LateDaemonDisplayPlan::Ready(None)
    );
    assert_eq!(
        plan_late_daemon_display(Some("wayland-late"), &wl_env, true),
        LateDaemonDisplayPlan::Ready(Some(ExplicitDisplayRequest {
            backend: LinuxDisplayBackend::Wayland,
            display: "wayland-late".to_owned(),
        }))
    );
    assert!(matches!(
        plan_late_daemon_display(Some("wayland-99"), &wl_env, true),
        LateDaemonDisplayPlan::MismatchedDisplay(_)
    ));
    assert!(matches!(
        plan_late_daemon_display(Some(""), &wl_env, true),
        LateDaemonDisplayPlan::MismatchedDisplay(_)
    ));

    let dual_env = LinuxDisplayEnv {
        wayland_display: Some("wayland-late".to_owned()),
        wayland_socket: None,
        x11_display: Some(":42".to_owned()),
    };
    assert_eq!(
        plan_late_daemon_display(Some(":42"), &dual_env, true),
        LateDaemonDisplayPlan::Ready(Some(ExplicitDisplayRequest {
            backend: LinuxDisplayBackend::X11,
            display: ":42".to_owned(),
        }))
    );

    let inherited_socket = LinuxDisplayEnv {
        wayland_display: Some("wayland-late".to_owned()),
        wayland_socket: Some("7".to_owned()),
        x11_display: None,
    };
    assert_eq!(
        plan_late_daemon_display(None, &inherited_socket, true),
        LateDaemonDisplayPlan::NoDisplayAvailable
    );
}

#[test]
fn plan_linux_daemon_gui_hosting_separates_startup_deferred_and_headless_modes() {
    let no_displays = LinuxDisplayEnv::default();
    assert_eq!(
        plan_linux_daemon_gui_hosting(&no_displays, false),
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    );
    assert_eq!(
        plan_linux_daemon_gui_hosting(&no_displays, true),
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    );

    let desktop_env = LinuxDisplayEnv {
        wayland_display: Some("wayland-0".to_owned()),
        wayland_socket: None,
        x11_display: Some(":0".to_owned()),
    };
    assert_eq!(
        plan_linux_daemon_gui_hosting(&desktop_env, false),
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    );
    assert_eq!(
        plan_linux_daemon_gui_hosting(&desktop_env, true),
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    );

    let inherited_socket = LinuxDisplayEnv {
        wayland_display: Some("wayland-0".to_owned()),
        wayland_socket: Some("7".to_owned()),
        x11_display: Some(":0".to_owned()),
    };
    assert_eq!(
        plan_linux_daemon_gui_hosting(&inherited_socket, true),
        DaemonGuiHostingPlan::OpenAtStartup
    );
    assert_eq!(
        plan_linux_daemon_gui_hosting(&inherited_socket, false),
        DaemonGuiHostingPlan::HeadlessOnly
    );

    let socket_only = LinuxDisplayEnv {
        wayland_display: None,
        wayland_socket: Some("9".to_owned()),
        x11_display: None,
    };
    assert_eq!(
        plan_linux_daemon_gui_hosting(&socket_only, true),
        DaemonGuiHostingPlan::OpenAtStartup
    );
    assert_eq!(
        plan_linux_daemon_gui_hosting(&socket_only, false),
        DaemonGuiHostingPlan::HeadlessOnly
    );
}

#[cfg(feature = "neo-term")]
#[test]
fn render_loop_terminals_clone_preserves_shared_registry_identity() {
    let id = crate::terminal::TerminalId::new(1).expect("nonzero terminal id");
    let host_side = crate::render_thread::RenderLoopTerminals::new().into_shared();
    let render_side = crate::render_thread::RenderLoopTerminals::new();
    let render_clone = render_side.clone().into_shared();
    let render_orig = render_side.into_shared();

    let _reservation = render_orig
        .reserve(id)
        .expect("initial reservation on original RenderLoopTerminals");
    assert!(
        render_clone.reserve(id).is_err(),
        "cloning RenderLoopTerminals for host and render loop must share one registry"
    );
    assert!(
        host_side.reserve(id).is_ok(),
        "distinct RenderLoopTerminals instances stay isolated"
    );
}

/// macOS needs no environment to reach its window server, and has only one.
#[cfg(target_os = "macos")]
#[test]
fn macos_daemon_opens_its_display_on_demand_under_any_name() {
    assert_eq!(
        super::plan_daemon_gui_hosting(),
        DaemonGuiHostingPlan::OpenOnFirstGraphicalFrame
    );
    for requested in [None, Some("ns"), Some(":0")] {
        assert_eq!(
            super::plan_late_daemon_display_from_env(requested),
            LateDaemonDisplayPlan::Ready(None)
        );
    }
}
