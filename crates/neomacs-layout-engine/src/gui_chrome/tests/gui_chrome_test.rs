#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use super::*;
use neomacs_display_protocol::frame_chrome::ChromeAction;
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::{AxisSize, DeviceScale, ImageSizeSpec};
use neovm_core::emacs_core::Context;
use neovm_core::emacs_core::load::apply_runtime_startup_state;
use neovm_core::emacs_core::load_boot::create_bootstrap_evaluator_cached_with_features;
use neovm_core::heap_types::LispString;

#[test]
fn parse_tool_bar_item_preserves_raw_unibyte_label_and_help() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let raw = Value::heap_string(LispString::from_unibyte(vec![0xFF]));
    let expected = raw
        .as_runtime_string_owned()
        .expect("runtime string for raw label");
    let def = Value::list(vec![
        Value::symbol("menu-item"),
        raw,
        Value::symbol("ignore"),
        Value::symbol(":help"),
        raw,
    ]);

    let item = parse_tool_bar_item(&mut eval, "raw-item", &def, 0).expect("tool-bar item");
    assert_eq!(item.label, expected);
    assert_eq!(item.help, expected);
}

#[test]
/// GNU `parse_tool_bar_item` stores the `:filter` result as the binding and
/// drops the item when that binding is a keymap (`keyboard.c:9988-9990`).
#[test]
fn parse_tool_bar_item_omits_item_when_filter_returns_keymap() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    eval.eval_str("(fset 'n827-keymap-filter (lambda (_cmd) (make-sparse-keymap)))")
        .expect("keymap filter");
    let def = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Submap"),
        Value::symbol("ignore"),
        Value::symbol(":filter"),
        Value::symbol("n827-keymap-filter"),
    ]);

    assert!(
        parse_tool_bar_item(&mut eval, "submap", &def, 0).is_none(),
        "a keymap binding is not a tool-bar button"
    );
}

/// GNU appends `where-is` of the filtered binding to the tooltip
/// (`keyboard.c:10001-10015`). A missing `:help` uses the caption.
#[test]
fn parse_tool_bar_item_appends_where_is_of_the_filtered_binding_to_help() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    eval.eval_str(
        r#"(progn
            (fset 'n827-help-cmd #'ignore)
            (fset 'n827-help-other #'ignore)
            (fset 'n827-help-filter (lambda (_cmd) 'n827-help-cmd))
            (use-global-map (make-sparse-keymap))
            (define-key (current-global-map) [3 120] 'n827-help-cmd))"#,
    )
    .expect("bind the filtered command");
    let desc = eval
        .eval_str("(key-description (where-is-internal 'n827-help-cmd nil t))")
        .expect("describe the binding")
        .as_runtime_string_owned()
        .expect("key description");
    assert!(!desc.is_empty(), "the filtered command has a key");
    assert!(
        eval.eval_str("(where-is-internal 'n827-help-other nil t)")
            .expect("where-is of the original binding")
            .is_nil(),
        "the unfiltered command has no key"
    );

    let filtered = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Save"),
        Value::symbol("n827-help-other"),
        Value::symbol(":filter"),
        Value::symbol("n827-help-filter"),
        Value::symbol(":help"),
        Value::string("Write the file"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "save", &filtered, 0).expect("filtered item");
    assert_eq!(item.help, format!("Write the file  ({desc})"));

    let caption = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Caption"),
        Value::symbol("n827-help-cmd"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "caption", &caption, 0).expect("caption item");
    assert_eq!(item.help, format!("Caption  ({desc})"));

    let unbound = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Plain"),
        Value::symbol("n827-help-other"),
        Value::symbol(":help"),
        Value::string("No keys"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "plain", &unbound, 0).expect("unbound item");
    assert_eq!(item.help, "No keys");
}

#[test]
fn parse_tool_bar_item_keeps_wrap_separate_from_button_type() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let def = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Wrapped"),
        Value::symbol("ignore"),
        Value::symbol(":button"),
        Value::cons(Value::symbol(":toggle"), Value::T),
        Value::symbol(":wrap"),
        Value::T,
        Value::symbol(":enable"),
        Value::T,
    ]);

    let item = parse_tool_bar_item(&mut eval, "wrapped-toggle", &def, 0).expect("tool-bar item");
    assert_eq!(item.item_type, ToolBarItemType::Toggle);
    assert_eq!(item.item_type.gnu_type_name(), ":toggle");
    assert!(item.selected);
    assert!(item.wrap);
    assert!(!item.enabled);
}

/// GNU `parse_tool_bar_item` (`src/keyboard.c:9935-9978`) lets explicit `:label`
/// win over the menu-item caption, otherwise strips trailing `.`, replaces `-`
/// with space, applies `upcase-initials`, and drops labels longer than
/// `tool-bar-max-label-size` while preserving `caption` verbatim for
/// `nsmenu.m:1183-1185` tooltip fallback.
#[test]
fn parse_tool_bar_item_derives_gnu_label_and_preserves_caption() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();

    let with_dots = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("do-foo..."),
        Value::symbol("ignore"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "foo-key", &with_dots, 0).expect("item");
    assert_eq!(item.caption, "do-foo...");
    assert_eq!(item.label, "Do Foo");

    let explicit = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Long descriptive caption"),
        Value::symbol("ignore"),
        Value::symbol(":label"),
        Value::string("Short"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "explicit-key", &explicit, 0).expect("item");
    assert_eq!(item.caption, "Long descriptive caption");
    assert_eq!(item.label, "Short");

    let empty_caption = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string(""),
        Value::symbol("ignore"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "my-tool-btn", &empty_caption, 0).expect("item");
    assert_eq!(item.caption, "");
    assert_eq!(item.label, "My Tool Btn");

    let too_long = Value::list(vec![
        Value::symbol("menu-item"),
        Value::string("Very Very Long Caption"),
        Value::symbol("ignore"),
    ]);
    let item = parse_tool_bar_item(&mut eval, "long-key", &too_long, 0).expect("item");
    assert_eq!(item.caption, "Very Very Long Caption");
    assert_eq!(item.label, "");
}

#[test]
fn toolbar_image_extensions_use_typed_gnu_image_domain() {
    assert!(is_supported_toolbar_image_file("open.xpm"));
    assert!(is_supported_toolbar_image_file("photo.JPG"));
    assert!(is_supported_toolbar_image_file("diagram.svgz"));
    assert!(!is_supported_toolbar_image_file("unknown.bmp"));
    assert!(toolbar_image_score("open.xpm") < toolbar_image_score("photo.jpg"));
    assert!(toolbar_image_score("open.pbm") < toolbar_image_score("open.svg"));
}

#[test]
fn toolbar_icon_name_keeps_gnu_image_base_name() {
    assert_eq!(
        tool_bar_icon_name_from_path("search.xpm").as_deref(),
        Some("search")
    );
    assert_eq!(
        tool_bar_icon_name_from_path("low-color/search.xpm").as_deref(),
        Some("search")
    );
    assert_eq!(
        tool_bar_icon_name_from_path("/tmp/neomacs/etc/images/mail/compose.xpm").as_deref(),
        Some("mail/compose")
    );
}

#[test]
fn toolbar_theme_resolves_themed_svg_and_preserves_gnu_fallback() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::symbol(":type"),
        Value::symbol("xpm"),
        Value::symbol(":file"),
        Value::string("search.xpm"),
    ]);

    eval.eval_str("(setq neomacs-toolbar-icon-theme 'material)")
        .expect("set toolbar icon theme");
    let themed = tool_bar_image_source(&eval, &spec).expect("themed image source");
    assert!(
        themed
            .file_path()
            .is_some_and(|path| path.ends_with("etc/toolbar-icons/material/search.svg")),
        "material image path: {themed:#?}"
    );

    eval.eval_str("(setq neomacs-toolbar-icon-theme 'gnu)")
        .expect("set GNU toolbar icon theme");
    let gnu = tool_bar_image_source(&eval, &spec).expect("GNU image source");
    assert!(
        gnu.file_path()
            .is_some_and(|path| path.ends_with("search.xpm") && !path.contains("toolbar-icons")),
        "GNU image path: {gnu:#?}"
    );
}

#[test]
fn toolbar_theme_defaults_to_vscode_like() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::symbol(":type"),
        Value::symbol("xpm"),
        Value::symbol(":file"),
        Value::string("search.xpm"),
    ]);

    let themed = tool_bar_image_source(&eval, &spec).expect("default themed image source");
    assert!(
        themed
            .file_path()
            .is_some_and(|path| path.ends_with("etc/toolbar-icons/vscode-like/search.svg")),
        "default image path: {themed:#?}"
    );
}

#[test]
fn toolbar_theme_resolves_gnu_find_image_expression_to_default_theme() {
    let mut eval =
        create_bootstrap_evaluator_cached_with_features(&["neomacs"]).expect("bootstrap evaluator");
    let expression = eval
        .eval_str(
            r#"
            '(find-image
              '((:type xpm :file "search.xpm")
                (:type pbm :file "search.pbm")
                (:type xbm :file "search.xbm")))
            "#,
        )
        .expect("GNU find-image expression");

    let themed = tool_bar_image_source(&eval, &expression).expect("default themed image source");
    assert!(
        themed
            .file_path()
            .is_some_and(|path| path.ends_with("etc/toolbar-icons/vscode-like/search.svg")),
        "default image path from GNU find-image expression: {themed:#?}"
    );
}

#[test]
fn collect_gui_menu_bar_items_runtime_frame_has_help_menu() {
    let mut eval =
        create_bootstrap_evaluator_cached_with_features(&["neomacs"]).expect("bootstrap evaluator");
    apply_runtime_startup_state(&mut eval).expect("runtime startup state");
    let items = collect_gui_menu_bar_items(&eval);
    assert!(!items.is_empty());
    assert!(items.iter().any(|item| item.key == "help-menu"));
}

#[test]
fn collect_gui_tool_bar_items_after_setup_has_search_item_and_separator() {
    let mut eval =
        create_bootstrap_evaluator_cached_with_features(&["neomacs"]).expect("bootstrap evaluator");
    eval.eval_str("(tool-bar-setup)")
        .expect("run GNU tool-bar setup");
    eval.eval_str("(setq neomacs-toolbar-icon-theme 'gnu)")
        .expect("set GNU toolbar icon theme");
    let items = collect_gui_tool_bar_items(&mut eval);
    assert!(
        items.iter().any(|item| item
            .image
            .as_ref()
            .and_then(|image| image.file_path())
            .is_some_and(|path| path.ends_with("/search.xpm") || path == "search.xpm")),
        "tool-bar items: {items:#?}"
    );
    assert!(items.iter().any(|item| item.is_separator()));
}

#[test]
fn collect_gui_tool_bar_items_after_setup_uses_default_theme() {
    let mut eval =
        create_bootstrap_evaluator_cached_with_features(&["neomacs"]).expect("bootstrap evaluator");
    eval.eval_str("(tool-bar-setup)")
        .expect("run GNU tool-bar setup");

    let items = collect_gui_tool_bar_items(&mut eval);
    assert!(
        items.iter().any(|item| item
            .image
            .as_ref()
            .and_then(|image| image.file_path())
            .is_some_and(|path| path.ends_with("etc/toolbar-icons/vscode-like/search.svg"))),
        "tool-bar items: {items:#?}"
    );
}

#[test]
fn collect_gui_tool_bar_items_for_frame_uses_that_frames_selected_buffer() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();

    let primary_buffer = eval.buffer_manager_mut().create_buffer("toolbar-primary");
    let secondary_buffer = eval.buffer_manager_mut().create_buffer("toolbar-secondary");
    assert!(
        eval.buffer_manager_mut()
            .switch_current_unrecorded(primary_buffer)
    );
    let primary_frame =
        eval.frame_manager_mut()
            .create_frame("toolbar-primary", 800, 600, primary_buffer);
    let secondary_frame =
        eval.frame_manager_mut()
            .create_frame("toolbar-secondary", 800, 600, secondary_buffer);
    assert!(eval.frame_manager_mut().select_frame(primary_frame));

    let secondary_map = neovm_core::emacs_core::keymap::make_sparse_list_keymap();
    neovm_core::emacs_core::keymap::list_keymap_define(
        secondary_map,
        Value::symbol("secondary-action"),
        Value::list(vec![
            Value::symbol("menu-item"),
            Value::string("Secondary"),
            Value::symbol("ignore"),
        ]),
        neovm_core::tagged::SymbolMode::Bare,
    );
    eval.buffer_manager_mut()
        .get_mut(secondary_buffer)
        .expect("secondary buffer")
        .set_buffer_local("tool-bar-map", secondary_map);

    let items = BarItemCaches::default().gui_tool_bar_items_for_frame(&mut eval, secondary_frame);
    assert_eq!(
        items
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Secondary"]
    );
    assert_eq!(
        eval.frame_manager().selected_frame().map(|frame| frame.id),
        Some(primary_frame),
        "frame-specific collection must restore the globally selected frame"
    );
    assert_eq!(
        eval.buffer_manager().current_buffer_id(),
        Some(primary_buffer),
        "frame-specific collection must restore the current buffer"
    );
}

#[test]
fn layout_gui_menu_bar_content_assigns_local_bounds_and_actions() {
    let content = layout_gui_menu_bar_content(
        vec![
            MenuBarItem {
                index: 0,
                label: "File".to_string(),
                key: "file".to_string(),
            },
            MenuBarItem {
                index: 1,
                label: "Edit".to_string(),
                key: "edit".to_string(),
            },
        ],
        200.0,
        18.0,
        &mut MenuHeadingMetrics::Cells(8.0),
        8.0,
        Color::WHITE,
        Color::BLACK,
    );

    assert_eq!(
        content.items()[0].local_bounds().raw(),
        neomacs_display_protocol::types::Rect::new(8.0, 0.0, 48.0, 18.0)
    );
    assert_eq!(
        content.items()[0].action(),
        Some(&ChromeAction::OpenMenu {
            index: 0,
            key: "file".to_string(),
        })
    );
    assert_eq!(content.items()[1].local_bounds().raw().x, 56.0);
}

/// Regression: on a terminal frame (char_width == 1 cell) the menu bar must use
/// GNU's `SCHARS + 1` (one-cell) item separation, not the window-system pixel
/// gutter. With the pixel gutter the full `dired` menu overflowed a 160-column
/// frame and the trailing `Immediate`/`Subdir`/`Help` items were dropped; with
/// GNU's one-cell gutter all items fit (total ~74 cells).
#[test]
fn tty_menu_bar_keeps_all_items_with_gnu_one_cell_gutter() {
    // Global + dired-mode menu bar: File Edit Options Buffers Tools Operate Mark
    // Regexp Immediate Subdir Help.
    let labels = [
        "File",
        "Edit",
        "Options",
        "Buffers",
        "Tools",
        "Operate",
        "Mark",
        "Regexp",
        "Immediate",
        "Subdir",
        "Help",
    ];
    let items: Vec<_> = labels
        .iter()
        .enumerate()
        .map(|(index, label)| MenuBarItem {
            index: index as u32,
            label: (*label).to_string(),
            key: label.to_lowercase(),
        })
        .collect();

    // Terminal metrics: 1x1 cells, 160-column frame, half-cell padding per side
    // (== one cell of separation, GNU's SCHARS + 1).
    let content = layout_gui_menu_bar_content(
        items,
        160.0,
        1.0,
        &mut MenuHeadingMetrics::Cells(1.0),
        0.5,
        Color::WHITE,
        Color::BLACK,
    );

    let kept: Vec<&str> = content
        .items()
        .iter()
        .map(|it| it.item().label.as_str())
        .collect();
    assert_eq!(kept, labels, "all menu-bar items must survive TTY layout");
}

#[test]
fn toolbar_layout_publishes_face_and_font_derived_icon_geometry() {
    let fg = Color::rgb(0.2, 0.4, 0.6);
    let bg = Color::rgb(0.6, 0.4, 0.2);
    let normal = layout_gui_tool_bar_content(vec![], 200.0, 34.0, fg, bg);
    let compact = layout_gui_compact_bar_content(
        vec![],
        vec![],
        200.0,
        34.0,
        &mut MenuHeadingMetrics::Cells(8.0),
        Color::BLACK,
        Color::WHITE,
        fg,
        bg,
    );
    assert_eq!(normal.icon_style(), compact.icon_style());
    let source = ToolBarImageSource::ThemedVector {
        path: "open.svg".into(),
    };
    let original = normal
        .icon_style()
        .realize(source.clone(), DeviceScale::ONE);
    assert_eq!(original.colors().foreground().rgb24(), 0x336699);
    assert_eq!(original.colors().background().rgb24(), 0x996633);
    assert_eq!(
        original.size_spec(),
        ImageSizeSpec::new(AxisSize::Exact(24), AxisSize::Exact(24)),
        "a themed vector realizes at the exact slot size"
    );
    let larger_font = layout_gui_tool_bar_content(vec![], 200.0, 50.0, fg, bg);
    assert_ne!(
        original,
        larger_font.icon_style().realize(source, DeviceScale::ONE)
    );
}

#[test]
fn layout_gui_tool_bar_content_uses_one_height_policy() {
    let items = vec![
        ToolBarItem {
            index: 0,
            key: "save".to_string(),
            key_kind: ToolBarKeyKind::Symbol,
            image: None,
            caption: String::new(),
            label: "Save".to_string(),
            help: String::new(),
            has_help: false,
            enabled: true,
            selected: false,
            item_type: ToolBarItemType::Button,
            wrap: false,
        },
        ToolBarItem {
            index: 1,
            key: "separator".to_string(),
            key_kind: ToolBarKeyKind::Symbol,
            image: None,
            caption: String::new(),
            label: String::new(),
            help: String::new(),
            has_help: false,
            enabled: false,
            selected: false,
            item_type: ToolBarItemType::Separator,
            wrap: false,
        },
        ToolBarItem {
            index: 2,
            key: "disabled".to_string(),
            key_kind: ToolBarKeyKind::Symbol,
            image: None,
            caption: String::new(),
            label: "Disabled".to_string(),
            help: String::new(),
            has_help: false,
            enabled: false,
            selected: false,
            item_type: ToolBarItemType::Button,
            wrap: false,
        },
    ];
    let content = layout_gui_tool_bar_content(items, 200.0, 34.0, Color::WHITE, Color::BLACK);

    assert_eq!(content.icon_size(), 24);
    assert_eq!(content.padding(), 5);
    assert_eq!(
        content.items()[0].local_bounds().raw(),
        neomacs_display_protocol::types::Rect::new(5.0, 0.0, 34.0, 34.0)
    );
    assert_eq!(
        content.items()[0].action(),
        Some(&ChromeAction::InvokeToolBarItem { index: 0 })
    );
    assert_eq!(content.items()[1].action(), None);
    assert_eq!(content.items()[2].action(), None);
}

#[test]
fn layout_gui_compact_bar_content_places_tools_after_menu_items() {
    let menu_items = vec![MenuBarItem {
        index: 0,
        label: "File".to_string(),
        key: "file".to_string(),
    }];
    let tool_items = vec![ToolBarItem {
        index: 0,
        key: "save".to_string(),
        key_kind: ToolBarKeyKind::Symbol,
        image: None,
        caption: String::new(),
        label: "Save".to_string(),
        help: String::new(),
        has_help: false,
        enabled: true,
        selected: false,
        item_type: ToolBarItemType::Button,
        wrap: false,
    }];
    let content = layout_gui_compact_bar_content(
        menu_items,
        tool_items,
        240.0,
        34.0,
        &mut MenuHeadingMetrics::Cells(8.0),
        Color::WHITE,
        Color::BLACK,
        Color::WHITE,
        Color::BLACK,
    );

    let menu_right = {
        let bounds = content.menu_items()[0].local_bounds().raw();
        bounds.x + bounds.width
    };
    assert!(content.tool_items()[0].local_bounds().raw().x > menu_right);
}

/// **The stale-bytecode refusal covers this crate's in-process tests.**
///
/// It did not.  Ledger 202 gated the refusal on `cfg!(test)`, which Rust sets
/// only for the crate being compiled as a test -- so it was live for
/// `neovm-core`'s own 482 in-process tests and DARK for the 13 here and the 62
/// in `neomacs-bin`, which link `neovm-core` as an ordinary
/// dependency.  202 recorded that as residual 1; ledger 206 reproduced it.
///
/// The reproduction, on one deliberately staled tree carrying a single stale
/// `lisp/international/emoji-zwj.elc`:
///
/// ```text
/// neovm-core  the_gui_terminal_layer_adds_documentation_and_never_rewrites_it
///             REFUSED in 2.0s, naming the file and both mtimes
/// neomacs     startup::tests::bootstrap_gui_frame_uses_gnu_cursor_and_pointer_color_defaults
///             1 passed in 9.4s, silently
/// ```
///
/// RED before ledger 206: `for_this_process` did not exist, and the policy this
/// process got was `Warn`.  It is now `Refuse` by default in every process that
/// has not announced itself a shipped editor -- and the only one that does is
/// `neomacs`'s own `main`, which is a different program from this test
/// binary and does not link this crate's tests.
///
/// One honest caveat: with `NEOVM_ALLOW_STALE_BYTECODE` set, both arms are
/// `Warn` and this check cannot tell them apart -- which is what that variable
/// is FOR, and why the red above was produced with it unset.  A gate run that
/// exported it globally would make this guard vacuous.
#[test]
fn the_stale_bytecode_refusal_covers_this_crates_tests() {
    use neovm_core::emacs_core::load::{ALLOW_STALE_BYTECODE_ENV, StaleBytecodePolicy};

    let expected = match std::env::var_os(ALLOW_STALE_BYTECODE_ENV) {
        Some(value) if !value.is_empty() => StaleBytecodePolicy::Warn,
        _ => StaleBytecodePolicy::Refuse,
    };
    assert_eq!(
        StaleBytecodePolicy::for_this_process(),
        expected,
        "this crate's tests boot an image in-process, so they must not be \
         allowed to read bytecode that does not implement the checked-out \
         source; `main' announcing itself a shipped editor is a different \
         process from this one"
    );
}

/// GNU `update_tool_bar` (`xdisp.c:15628`) rebuilds the tool bar only when
/// `windows_or_buffers_changed || w->update_mode_line || update_mode_lines
/// || window_buffer_changed (w)`; between those events `f->tool_bar_items`
/// is reused and no item form is re-evaluated. Counts the `:enable`
/// evaluations across each boundary.
#[test]
fn collect_gui_tool_bar_items_for_frame_retains_items_until_gnu_rebuild_predicate() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();

    let buffer = eval.buffer_manager_mut().create_buffer("toolbar-retained");
    assert!(eval.buffer_manager_mut().switch_current_unrecorded(buffer));
    let frame = eval
        .frame_manager_mut()
        .create_frame("toolbar-retained", 800, 600, buffer);
    assert!(eval.frame_manager_mut().select_frame(frame));
    let selected_window = eval
        .frame_manager()
        .get(frame)
        .expect("frame")
        .selected_window;

    eval.set_variable("neo-enable-evals", Value::fixnum(0));
    let map = neovm_core::emacs_core::keymap::make_sparse_list_keymap();
    neovm_core::emacs_core::keymap::list_keymap_define(
        map,
        Value::symbol("probe"),
        Value::list(vec![
            Value::symbol("menu-item"),
            Value::string("Probe"),
            Value::symbol("ignore"),
            Value::symbol(":enable"),
            Value::list(vec![
                Value::symbol("setq"),
                Value::symbol("neo-enable-evals"),
                Value::list(vec![Value::symbol("1+"), Value::symbol("neo-enable-evals")]),
            ]),
        ]),
        neovm_core::tagged::SymbolMode::Bare,
    );
    eval.set_variable("tool-bar-map", map);
    let enable_evals = |eval: &Context| {
        eval.default_value_only_by_name("neo-enable-evals")
            .expect("enable counter")
    };
    // A window that has never generated chrome carries GNU's
    // `w->update_mode_line`; acknowledge it the way a redisplay pass does.
    eval.note_chrome_generated(selected_window);

    // The World-scoped store the presentation engine owns: shared across
    // every collection below, so "retained" means retained by the same store.
    let mut cache = ToolBarItemsCacheStore::default();
    let first = collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(
        first
            .iter()
            .map(|item| item.label.as_str())
            .collect::<Vec<_>>(),
        vec!["Probe"]
    );
    assert_eq!(enable_evals(&eval), Value::fixnum(1));

    // Nothing crossed the predicate: the retained items come back unevaluated.
    let second = collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(second, first);
    assert_eq!(enable_evals(&eval), Value::fixnum(1));

    // `window_buffer_changed (w)`: the selected window's buffer gained its
    // modified star.
    eval.eval_str("(insert \"x\")").expect("modify the buffer");
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(2));
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(2));

    // `update_mode_lines`: `force-mode-line-update` on a displayed buffer.
    // GNU clears that global flag only once redisplay has made a pass, so
    // the tool bar keeps rebuilding until the window's chrome is acknowledged.
    eval.eval_str("(force-mode-line-update)")
        .expect("force-mode-line-update");
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(3));
    eval.note_chrome_generated(selected_window);
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(3));

    // `w->update_mode_line`: set on the selected window, it keeps the tool
    // bar rebuilding until redisplay acknowledges the window's chrome.
    eval.mark_chrome_dirty_window(selected_window);
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(4));
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(5));
    eval.note_chrome_generated(selected_window);
    collect_gui_tool_bar_items_for_frame_cached(&mut eval, frame, &mut cache);
    assert_eq!(enable_evals(&eval), Value::fixnum(5));
}

/// The bar caches are World-scoped, not per-Context: the key is the World's
/// heap identity, so every owner of one World shares the retained items while
/// a second World cannot read the first's entry. This pins the key's source;
/// the cross-OWNER retention row (a real worker pass over the same store)
/// lands with R4, which admits the worker.
#[test]
fn bar_item_cache_key_is_the_world_identity_not_a_context_id() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let buffer = eval.buffer_manager_mut().create_buffer("bar-world-key");
    let frame = eval
        .frame_manager_mut()
        .create_frame("bar-world-key", 800, 600, buffer);
    let key = MenuBarCacheKey::capture(&eval, frame);
    assert_eq!(key.context.get(), eval.world_identity());

    // A second Context is a second World (its own heap), so its key differs
    // and a shared store cannot answer it from the first World's entry. Park
    // the first owner so both heaps may exist and only one Context is active.
    let parked = eval.park_for_test();
    let mut other = neovm_core::emacs_core::eval_hook_installers::new_context();
    other.setup_thread_locals();
    let other_key = MenuBarCacheKey::capture(&other, frame);
    assert_ne!(key.context, other_key.context);
    drop(other);
    let mut eval = parked.resume_for_test().expect("the first World resumes");
    eval.setup_thread_locals();
}

#[test]
fn cjk_heading_bounds_and_popup_anchor_follow_real_font_advances() {
    use neomacs_display_protocol::frame_chrome::{
        ChromeBandRequest, FrameChrome, FrameChromeContent, FrameChromeKind, FramePoint, FrameSize,
    };
    let mut fonts = crate::font::metrics::test_catalog::metrics_service();
    let mut face = crate::neovm_bridge::ResolvedFace::default();
    face.font_size = 16.0;
    face.font_family = "monospace".into();
    let cjk = fonts.char_width('中', &face.font_family, 400, false, 16.0);
    let ascii = fonts.char_width('A', &face.font_family, 400, false, 16.0);
    assert!(cjk > ascii + 2.0, "test needs a real wide CJK font");
    let content = layout_gui_menu_bar_content(
        vec![
            MenuBarItem {
                index: 0,
                label: "中中中中".into(),
                key: "first".into(),
            },
            MenuBarItem {
                index: 1,
                label: "Edit".into(),
                key: "second".into(),
            },
        ],
        300.0,
        24.0,
        &mut MenuHeadingMetrics::Pixels {
            service: &mut fonts,
            face: &face,
        },
        8.0,
        Color::WHITE,
        Color::BLACK,
    );
    let bounds = content.items()[0].local_bounds().raw();
    assert!((bounds.width - (4.0 * cjk + 16.0)).abs() < 0.01);
    assert!((content.items()[1].local_bounds().raw().x - (bounds.x + bounds.width)).abs() < 0.01);
    let chrome = FrameChrome::layout(
        FrameSize::new(300.0, 100.0).unwrap(),
        vec![ChromeBandRequest::new(
            FrameChromeKind::MenuBar,
            24.0,
            FrameChromeContent::MenuBar(content),
        )],
    )
    .unwrap();
    let (action, anchor) = chrome
        .hit_test(FramePoint::new(bounds.x + bounds.width - 1.0, 12.0))
        .unwrap();
    assert_eq!(
        action,
        &ChromeAction::OpenMenu {
            index: 0,
            key: "first".into()
        }
    );
    assert!((anchor.width() - bounds.width).abs() < 0.01);
}

#[test]
fn toolbar_source_carries_gnu_raster_provenance() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::symbol(":type"),
        Value::symbol("xpm"),
        Value::symbol(":file"),
        Value::string("search.xpm"),
    ]);
    eval.eval_str("(setq neomacs-toolbar-icon-theme 'gnu)")
        .expect("set GNU toolbar icon theme");
    let source = tool_bar_image_source(&eval, &spec).expect("GNU image source");
    assert!(
        matches!(source, ToolBarImageSource::GnuRaster { .. }),
        "GNU assets keep compute_image_size semantics: {source:#?}"
    );
    let key = neomacs_display_protocol::ToolBarIconStyle::from_chrome_face(
        24,
        Color::WHITE,
        Color::BLACK,
    )
    .realize(source, DeviceScale::ONE);
    assert_eq!(
        key.size_spec(),
        ImageSizeSpec::new(AxisSize::AtMost(24), AxisSize::AtMost(24))
    );
}

/// Every authored size in a custom icon directory is a chrome vector: the
/// decoder is asked for the slot's exact size, so 16/20/24-authored files all
/// rasterize sharply instead of being stretched.
#[test]
fn custom_toolbar_icon_directory_marks_every_authored_size_as_a_vector() {
    let scratch = neomacs_test_env::TestScratchDir::new(
        "custom_toolbar_icon_directory_marks_every_authored_size_as_a",
    )
    .expect("create owned test scratch");
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    let dir = scratch.path().to_path_buf().join(
        ::neomacs_test_env::RelativeTestPath::new(format!(
            "neomacs-toolbar-custom-{}",
            std::process::id()
        ))
        .expect("relative test fixture path"),
    );
    std::fs::create_dir_all(&dir).expect("create custom icon directory");
    for size in [16, 20, 24] {
        std::fs::write(
            dir.join(::neomacs_test_env::RelativeTestPath::new(format!("open{size}.svg")).expect("relative test fixture path")),
            format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{size}\" height=\"{size}\" viewBox=\"0 0 {size} {size}\"><rect x=\"1\" y=\"1\" width=\"2\" height=\"2\"/></svg>"
            ),
        )
        .expect("write custom icon");
    }
    eval.eval_str(&format!(
        "(setq neomacs-toolbar-icon-directory {:?})",
        dir.to_string_lossy()
    ))
    .expect("set custom icon directory");

    for size in [16, 20, 24] {
        let spec = Value::list(vec![
            Value::symbol("image"),
            Value::symbol(":type"),
            Value::symbol("svg"),
            Value::symbol(":file"),
            Value::string(format!("open{size}.svg")),
        ]);
        let source = tool_bar_image_source(&eval, &spec).expect("custom image source");
        assert!(
            matches!(source, ToolBarImageSource::ThemedVector { .. }),
            "authored {size}px custom SVG must be a themed vector: {source:#?}"
        );
        let key = neomacs_display_protocol::ToolBarIconStyle::from_chrome_face(
            24,
            Color::WHITE,
            Color::BLACK,
        )
        .realize(source, DeviceScale::ONE);
        assert_eq!(
            key.size_spec(),
            ImageSizeSpec::new(AxisSize::Exact(24), AxisSize::Exact(24))
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// A themed theme that has no asset for an icon falls back to the GNU image
/// source, which keeps the clamp and is never upscaled.
#[test]
fn toolbar_theme_falls_back_to_gnu_raster_when_no_theme_asset_exists() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    eval.eval_str("(setq neomacs-toolbar-icon-theme 'vscode-like)")
        .expect("set themed toolbar icon theme");
    let spec = Value::list(vec![
        Value::symbol("image"),
        Value::symbol(":type"),
        Value::symbol("xpm"),
        Value::symbol(":file"),
        Value::string("neomacs-no-such-toolbar-icon-xyz.xpm"),
    ]);
    let source = tool_bar_image_source(&eval, &spec).expect("fallback image source");
    assert!(
        matches!(source, ToolBarImageSource::GnuRaster { .. }),
        "a missing theme asset must fall back to GNU semantics: {source:#?}"
    );
    let key = neomacs_display_protocol::ToolBarIconStyle::from_chrome_face(
        24,
        Color::WHITE,
        Color::BLACK,
    )
    .realize(source, DeviceScale::ONE);
    assert_eq!(
        key.size_spec(),
        ImageSizeSpec::new(AxisSize::AtMost(24), AxisSize::AtMost(24))
    );
}

#[test]
fn parse_tool_bar_item_matches_gnu_label_help_and_non_symbol_key_edges() {
    let mut eval = neovm_core::emacs_core::eval_hook_installers::new_context();
    eval.setup_thread_locals();
    eval.eval_str(
        r#"(progn
             (setq tool-bar-map (make-sparse-keymap))
             (define-key tool-bar-map [garbled]
               '(menu-item "Garbled Caption" ignore :label 123))
             (define-key tool-bar-map [empty-help]
               '(menu-item "Caption Should Not Leak" ignore :help ""))
             (define-key tool-bar-map [nil-help]
               '(menu-item "Caption Fallback" ignore :help nil))
             (define-key tool-bar-map [titlecase]
               '(menu-item "ǆ-ß foo..." ignore))
             (define-key tool-bar-map [65]
               '(menu-item "" ignore)))"#,
    )
    .expect("setup tool-bar-map edges");

    let items = collect_gui_tool_bar_items(&mut eval);
    let by_key = |k: &str| {
        items
            .iter()
            .find(|i| i.key == k)
            .unwrap_or_else(|| panic!("missing item {k} in {items:#?}"))
    };

    // GNU keyboard.c:9886-9891: non-string :label yields "!!?GARBLED ITEM?!!".
    assert_eq!(by_key("garbled").label, "!!?GARBLED ITEM?!!");

    // GNU nsmenu.m:1183-1185: :help "" is non-nil (has_help = true, help = ""),
    // while :help nil has has_help = false so NS falls back to caption.
    let empty_help = by_key("empty-help");
    assert!(
        empty_help.has_help,
        ":help \"\" must not fall back to caption"
    );
    assert_eq!(empty_help.help, "");
    let nil_help = by_key("nil-help");
    assert!(!nil_help.has_help, ":help nil must allow caption fallback");
    assert_eq!(nil_help.caption, "Caption Fallback");

    // GNU keyboard.c:9972: Fupcase_initials uses Unicode titlecase (ǅ, Ss)
    // and replaces '-' with space after stripping trailing '.'.
    assert_eq!(by_key("titlecase").label, "ǅ Ss Foo");

    // GNU keyboard.c:9940 & 7247: non-symbol fixnum key preserves Fixnum(65)
    // and yields an empty derived label when caption is empty.
    let fixnum_item = by_key("fixnum-65");
    assert_eq!(fixnum_item.key_kind, ToolBarKeyKind::Fixnum(65));
    assert_eq!(fixnum_item.label, "");

    // Syntax table word-constituent check: making '_' a word constituent prevents
    // capitalizing the letter after '_', matching GNU Fupcase_initials.
    eval.eval_str(
        r#"(progn
             (modify-syntax-entry ?_ "w")
             (setq tool-bar-map (make-sparse-keymap))
             (define-key tool-bar-map [syn]
               '(menu-item "foo_bar baz" ignore)))"#,
    )
    .expect("setup syntax-table tool-bar-map");
    let syn_items = collect_gui_tool_bar_items(&mut eval);
    assert_eq!(syn_items[0].label, "Foo_bar Baz");
}
