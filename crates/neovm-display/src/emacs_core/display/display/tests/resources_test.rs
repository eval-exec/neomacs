use super::*;
use crate::emacs_core::display_host::GuiResourceQuery;

struct ResourceHost(Arc<Mutex<Vec<GuiResourceQuery>>>);

#[test]
fn frame_font_selection_prefers_explicit_then_default_alist_then_resource() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    let queries = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(ResourceHost(queries.clone())));
    for (arguments, expected) in [
        (
            r#"'((font . "Explicit-11") (font . "Older-10"))"#,
            "Explicit-11",
        ),
        ("nil", "Default-12"),
    ] {
        let expression = format!(
            r#"(let ((default-frame-alist '((font . "Default-12") (font . "Older-10")))) (frame-parameter (x-create-frame {arguments}) 'font))"#
        );
        assert_eq!(eval.eval_str(&expression).unwrap(), Value::string(expected));
    }
    assert!(queries.lock().unwrap().is_empty());
    assert_eq!(
        eval.eval_str("(frame-parameter (x-create-frame nil) 'font)")
            .unwrap(),
        Value::string("Mono-13")
    );
    assert_eq!(queries.lock().unwrap().last().unwrap().class, "Emacs.Font");
}

impl DisplayHost for ResourceHost {
    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
    fn gui_resource(&self, query: &GuiResourceQuery) -> Option<String> {
        self.0.lock().unwrap().push(query.clone());
        Some(
            if query.name.ends_with(".empty") {
                ""
            } else {
                "Mono-13"
            }
            .into(),
        )
    }
}

#[test]
fn resource_lookup_uses_dynamic_keys_and_normalizes_empty_native_values() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    let queries = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(ResourceHost(queries.clone())));
    assert_eq!(
        eval.eval_str(r#"(let ((x-resource-name "my.app") (x-resource-class "Custom") (inhibit-x-resources t)) (x-get-resource "font" "Face" "default" "Font"))"#).unwrap(),
        Value::string("Mono-13")
    );
    assert_eq!(
        &*queries.lock().unwrap(),
        &[GuiResourceQuery {
            name: "my_app.default.font".into(),
            class: "Custom.Face.Font".into(),
            inhibit_native: true,
        }]
    );
    assert!(
        eval.eval_str(r#"(x-get-resource "empty" "Empty")"#)
            .unwrap()
            .is_nil()
    );
}

#[test]
fn resource_lookup_validates_optional_pairs_before_querying_host() {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    let queries = Arc::new(Mutex::new(Vec::new()));
    eval.set_display_host(Box::new(ResourceHost(queries.clone())));
    for expression in [
        r#"(x-get-resource nil "Font")"#,
        r#"(x-get-resource "font" 4)"#,
        r#"(x-get-resource "font" "Font" 4 "Face")"#,
        r#"(x-get-resource "font" "Font" "default")"#,
        r#"(x-get-resource "font" "Font" nil "Face")"#,
    ] {
        assert!(eval.eval_str(expression).is_err(), "{expression}");
    }
    assert!(queries.lock().unwrap().is_empty());
    eval.eval_str(
        r#"(let ((x-resource-name ".?") (x-resource-class nil)) (x-get-resource "font" "Font"))"#,
    )
    .unwrap();
    let query = queries.lock().unwrap().last().unwrap().clone();
    assert_eq!(query.name, "emacs.font");
    assert_eq!(query.class, "Emacs.Font");
}

struct WindowsLogicalColorHost {
    calls: Arc<std::sync::atomic::AtomicUsize>,
    colors: Vec<(String, (u8, u8, u8))>,
}

impl DisplayHost for WindowsLogicalColorHost {
    fn graphical_connection_identity(
        &self,
        display: Option<&str>,
    ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
        let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
            neomacs_display_protocol::GraphicalBackend::Windows,
            "w32",
        )
        .unwrap();
        match display {
            None | Some("w32") => Ok(Some(identity)),
            Some(other) => Err(format!("unexpected display {other}")),
        }
    }

    fn platform_logical_colors(&self) -> Vec<(String, (u8, u8, u8))> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.colors.clone()
    }

    fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn windows_logical_system_colors_feed_all_color_queries_and_face_realization() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Windows,
        "w32",
    )
    .unwrap();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(identity));
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    eval.set_variable("window-system", Value::symbol("neo"));
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    eval.set_display_host(Box::new(WindowsLogicalColorHost {
        calls: Arc::clone(&calls),
        colors: vec![
            ("SystemWindowText".into(), (12, 34, 56)),
            ("SystemWindow".into(), (240, 245, 250)),
            ("SystemButtonFace".into(), (200, 190, 180)),
            ("SystemMenuText".into(), (10, 20, 30)),
            ("SystemInfoText".into(), (64, 64, 64)),
        ],
    }));

    assert_eq!(
        builtin_x_open_connection(&mut eval, vec![Value::string("w32")]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "Control Panel\\Colors must be read once per x-open-connection"
    );

    // `w32-color-map` receives System* entries in reverse enumeration order at
    // the front (GNU `add_system_logical_colors_to_map` conses onto the head),
    // followed by `etc/rgb.txt` in reverse file order (GNU `Fx_load_color_file`).
    let w32_map = eval.eval_str("w32-color-map").unwrap();
    let expected_colorref = (56i64 << 16) | (34i64 << 8) | 12i64;
    assert_eq!(
        eval.eval_str(r#"(car (car w32-color-map))"#).unwrap(),
        Value::string("SystemInfoText"),
        "last enumerated system color must be at (car w32-color-map): {w32_map:?}"
    );
    assert_eq!(
        eval.eval_str(r#"(car (nth 4 w32-color-map))"#).unwrap(),
        Value::string("SystemWindowText"),
        "first enumerated system color follows later ones in reverse order"
    );
    let first_rgb_txt = neomacs_display_protocol::X11_COLOR_ENTRIES[0].0;
    assert_eq!(
        eval.eval_str(r#"(car (nth (1- (length w32-color-map)) w32-color-map))"#)
            .unwrap(),
        Value::string(first_rgb_txt),
        "first rgb.txt entry must be at the tail so xw-defined-colors reverses it to the head"
    );
    assert_eq!(
        eval.eval_str(r#"(cdr (assoc "SystemWindowText" w32-color-map))"#)
            .unwrap(),
        Value::fixnum(expected_colorref),
        "w32-color-map={w32_map:?}"
    );
    assert!(
        !eval
            .eval_str(r#"(assoc "white" w32-color-map)"#)
            .unwrap()
            .is_nil(),
        "w32-color-map must retain X11 colors alongside System* entries"
    );
    assert!(
        eval.face_table()
            .platform_colors_ptr_eq(&eval.platform_colors_arc()),
        "FaceTable must share the authoritative FrameManager platform color Arc"
    );

    // Win32 policy: 8-bit truncation of numeric specs, trailing-digit stripping,
    // no leading/trailing whitespace trimming.
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_values_ctx(
            &eval,
            vec![Value::string("#000100020003")],
        )
        .unwrap(),
        Value::list(vec![Value::fixnum(0), Value::fixnum(0), Value::fixnum(0)])
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("red7")],
        )
        .unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("SystemWindow2")],
        )
        .unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string(" red")],
        )
        .unwrap(),
        Value::NIL
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("red ")],
        )
        .unwrap(),
        Value::NIL
    );

    // Second `x-open-connection` returns early without re-reading registry or
    // clobbering user edits to `w32-color-map` (GNU `src/w32fns.c:7173`, UNATTESTED).
    // Live edits to `w32-color-map` are visible immediately to color queries
    // and face realization (GNU `w32_color_map_lookup`, `src/w32fns.c:858`, UNATTESTED).
    eval.eval_str(r#"(setq w32-color-map (cons '("UserCustom" . 255) w32-color-map))"#)
        .unwrap();
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("UserCustom")],
        )
        .unwrap(),
        Value::T,
        "live edit to w32-color-map must be visible to xw-color-defined-p"
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_values_ctx(
            &eval,
            vec![Value::string("usercustom2")],
        )
        .unwrap(),
        Value::list(vec![
            Value::fixnum(65535),
            Value::fixnum(0),
            Value::fixnum(0),
        ]),
        "live edit to w32-color-map must support case-insensitive + trailing-digit lookup"
    );
    assert_eq!(
        builtin_x_open_connection(&mut eval, vec![Value::string("w32")]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "second x-open-connection must not re-query platform logical colors"
    );
    assert_eq!(
        eval.eval_str(r#"(cdr (assoc "UserCustom" w32-color-map))"#)
            .unwrap(),
        Value::fixnum(255),
        "second x-open-connection must not overwrite user edits to w32-color-map"
    );

    // Every Lisp color query resolves through the same authority (case-insensitive, 16-bit v * 257).
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("SystemWindowText")],
        )
        .unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("systemwindowtext")],
        )
        .unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_values_ctx(
            &eval,
            vec![Value::string("systemwindowtext")],
        )
        .unwrap(),
        Value::list(vec![
            Value::fixnum(12 * 257),
            Value::fixnum(34 * 257),
            Value::fixnum(56 * 257),
        ])
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_color_supported_p(
            &eval,
            vec![Value::string("SystemWindowText")],
        )
        .unwrap(),
        Value::T
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_color_gray_p(
            &mut eval,
            vec![Value::string("SystemInfoText")],
        )
        .unwrap(),
        Value::T
    );
    assert!(
        crate::emacs_core::xfaces::builtin_color_distance(
            &mut eval,
            vec![
                Value::string("SystemWindowText"),
                Value::string("SystemWindow"),
            ],
        )
        .unwrap()
        .as_fixnum()
        .is_some_and(|d| d > 0)
    );

    // Face realization resolves System* names across fg/bg/underline/overline/box and inline plists.
    eval.eval_str(
        r#"(progn
             (internal-set-lisp-face-attribute 'default :foreground "SystemWindowText" nil)
             (internal-set-lisp-face-attribute 'default :background "SystemWindow" nil)
             (internal-set-lisp-face-attribute 'default :underline "SystemButtonFace" nil)
             (internal-set-lisp-face-attribute 'default :overline "SystemMenuText" nil)
             (internal-set-lisp-face-attribute 'default :box '(:line-width 1 :color "SystemInfoText") nil))"#,
    )
    .unwrap();
    crate::emacs_core::xfaces::sync_runtime_face_table_from_frame_lisp_faces(&mut eval, frame_id);
    let default_face = eval.face_table().resolve("default");
    assert_eq!(
        default_face.foreground,
        Some(crate::face::Color::rgb(12, 34, 56))
    );
    assert_eq!(
        default_face.background,
        Some(crate::face::Color::rgb(240, 245, 250))
    );
    assert_eq!(
        default_face.underline.enabled().and_then(|u| u.color),
        Some(crate::face::Color::rgb(200, 190, 180))
    );
    assert_eq!(
        default_face.overline_color,
        Some(crate::face::Color::rgb(10, 20, 30))
    );
    assert_eq!(
        default_face.box_border.enabled().and_then(|b| b.color),
        Some(crate::face::Color::rgb(64, 64, 64))
    );

    let inline_plist = eval
        .eval_str(r#"'(:foreground "systemwindowtext" :background "SYSTEMWINDOW")"#)
        .unwrap();
    let inline_face = eval.face_table().resolve_reference(inline_plist);
    assert_eq!(
        inline_face.foreground,
        Some(crate::face::Color::rgb(12, 34, 56))
    );
    assert_eq!(
        inline_face.background,
        Some(crate::face::Color::rgb(240, 245, 250))
    );

    reset_terminal_runtime();
    reset_terminal_thread_locals();
}

#[test]
fn x11_open_connection_skips_platform_logical_color_host_roundtrip_and_invalidation() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };

    struct CountingX11Host {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DisplayHost for CountingX11Host {
        fn graphical_connection_identity(
            &self,
            display: Option<&str>,
        ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
            let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::X11,
                ":77",
            )
            .unwrap();
            match display {
                None | Some(":77") => Ok(Some(identity)),
                Some(other) => Err(format!("unexpected display {other}")),
            }
        }

        fn platform_logical_colors(&self) -> Vec<(String, (u8, u8, u8))> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        }

        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
    }

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::X11,
        ":77",
    )
    .unwrap();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(identity));
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    eval.set_variable("window-system", Value::symbol("neo"));
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    eval.set_display_host(Box::new(CountingX11Host {
        calls: Arc::clone(&calls),
    }));

    let before_table = eval.face_table().clone();
    assert_eq!(
        builtin_x_open_connection(&mut eval, vec![Value::string(":77")]).unwrap(),
        Value::NIL
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "X11 x-open-connection must not query Win32 logical colors"
    );
    assert!(
        eval.face_table().same_snapshot(&before_table),
        "X11 x-open-connection must not clone/invalidate FaceTable"
    );
    assert!(
        eval.face_table()
            .platform_colors_ptr_eq(&eval.platform_colors_arc()),
        "FaceTable and FrameManager must share the canonical empty PlatformColorMap Arc"
    );

    reset_terminal_runtime();
    reset_terminal_thread_locals();
}

#[test]
fn cocoa_open_connection_selects_ns_color_policy_without_logical_color_roundtrip() {
    use crate::emacs_core::terminal::pure::{
        TerminalRuntimeConfig, configure_terminal_runtime, reset_terminal_runtime,
        reset_terminal_thread_locals,
    };

    struct CountingCocoaHost {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl DisplayHost for CountingCocoaHost {
        fn graphical_connection_identity(
            &self,
            display: Option<&str>,
        ) -> Result<Option<neomacs_display_protocol::GraphicalDisplayIdentity>, String> {
            let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
                neomacs_display_protocol::GraphicalBackend::Cocoa,
                "macmini.local",
            )
            .unwrap();
            match display {
                None | Some("macmini.local") => Ok(Some(identity)),
                Some(other) => Err(format!("unexpected display {other}")),
            }
        }

        fn platform_logical_colors(&self) -> Vec<(String, (u8, u8, u8))> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Vec::new()
        }

        fn realize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }
    }

    crate::test_utils::init_test_tracing();
    reset_terminal_thread_locals();
    reset_terminal_runtime();

    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let identity = neomacs_display_protocol::GraphicalDisplayIdentity::named(
        neomacs_display_protocol::GraphicalBackend::Cocoa,
        "macmini.local",
    )
    .unwrap();
    configure_terminal_runtime(TerminalRuntimeConfig::window_system(identity));
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    eval.set_variable("window-system", Value::symbol("neo"));
    let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
    eval.frame_manager_mut()
        .get_mut(frame_id)
        .expect("selected frame")
        .set_window_system(Some(Value::symbol("neo")));

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    eval.set_display_host(Box::new(CountingCocoaHost {
        calls: Arc::clone(&calls),
    }));

    assert_eq!(
        builtin_x_open_connection(&mut eval, vec![Value::string("macmini.local")]).unwrap(),
        Value::NIL
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(
        eval.platform_colors().policy(),
        neomacs_display_protocol::ColorResolutionPolicy::Ns
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_defined_p_ctx(
            &eval,
            vec![Value::string("RGB:ff/00/00")],
        )
        .unwrap(),
        Value::NIL,
        "macOS Ns policy must reject uppercase RGB: prefix (GNU ns_get_color)"
    );
    assert_eq!(
        crate::emacs_core::xfaces::builtin_xw_color_values_ctx(
            &eval,
            vec![Value::string(".5 .5 .5")],
        )
        .unwrap(),
        Value::list(vec![
            Value::fixnum(32768),
            Value::fixnum(32768),
            Value::fixnum(32768),
        ]),
        "macOS Ns policy must accept GNU ns_get_color decimal triples"
    );

    reset_terminal_runtime();
    reset_terminal_thread_locals();
}

#[test]
fn parse_w32_rgb_txt_file_matches_gnu_x_load_color_file_format() {
    let parsed = parse_w32_rgb_txt_file(
        "! comment\n# hash comment\n\n  173 216 230\tlight blue\r\n256 1 255 wrapped\n",
    );
    assert_eq!(
        parsed,
        vec![
            ("light blue".to_string(), (173, 216, 230)),
            ("wrapped".to_string(), (0, 1, 255)),
        ]
    );
}
