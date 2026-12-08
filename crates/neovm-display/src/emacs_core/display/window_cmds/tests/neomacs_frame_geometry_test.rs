//! `neomacs-frame-geometry` / `neomacs-frame-edges` on a GUI frame.
//!
//! GNU's `frame-geometry` doc and `Fx_frame_geometry` (src/xfns.c:6778-6958)
//! define three nested rectangles: `outer` includes the window-manager
//! decorations and the external menu/tool bars, `native` excludes those bars,
//! and `inner` additionally excludes the internal border and the tab bar.
//! Neomacs draws the bars inside its own window, so these primitives derive
//! the same rectangles from the stored physical size and realized bar heights.

use neovm_value::error::{FlowKind, FlowResultExt as _};
use neovm_value::value::Value;

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::print::print_value;

use crate::emacs_core::display::{builtin_x_frame_edges, builtin_x_frame_geometry};
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
use neovm_eval::emacs_core::builtins::builtin_neomacs_frame_geometry;

fn gui_frame_context() -> (Context, neovm_value::display_vocab::FrameId) {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let buffer = ctx.edit.buffers.create_buffer("*frame-geometry*");
    ctx.edit.buffers.set_current(buffer);
    let frame_id = ctx.frame_manager_mut().create_frame("F1", 832, 692, buffer);
    let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
    frame.set_window_system(Some(Value::symbol("neo")));
    frame.displays_chrome = true;
    frame
        .parameters
        .insert(Value::symbol("internal-border-width"), Value::fixnum(2));
    // Realized geometry after the parameter write: 17 + 34 external bars, a
    // 20 px tab bar inside the native frame, and a 2 px internal border.
    frame.menu_bar_height = 17;
    frame.tool_bar_height = 34;
    frame.tab_bar_height = 20;
    (ctx, frame_id)
}

fn answer(ctx: &mut Context, form: &str) -> String {
    print_value(&ctx.eval_str(form).expect("frame geometry form"))
}

#[test]
fn frame_edges_nest_outer_native_and_inner_like_gnu() {
    let (mut ctx, frame_id) = gui_frame_context();
    let frame = ctx.frame_manager().get(frame_id).expect("frame");
    assert_eq!(
        (
            frame.menu_bar_height,
            frame.tool_bar_height,
            frame.tab_bar_height
        ),
        (17, 34, 20),
        "setup keeps the realized bars"
    );
    // 692 = 17 menu + 34 tool + 20 tab + 2*2 border + 617 text area.
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(0 0 832 692)"
    );
    // Native edges start below the external bar band: 51 on GTK/NS (menu + tool)
    // and 17 on Windows w32 (menu only; internal tool bar stays inside native).
    let expected_native_edges = if cfg!(target_os = "windows") {
        "(0 17 832 692)"
    } else {
        "(0 51 832 692)"
    };
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        expected_native_edges
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges)"),
        expected_native_edges,
        "an absent TYPE means native edges, like Fx_frame_edges"
    );
    // Inner edges skip menu, tool (external or internal), border, and tab bar.
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(2 73 830 690)"
    );
}

#[test]
fn frame_geometry_counts_the_external_bar_band_without_moving_it() {
    let (mut ctx, _frame_id) = gui_frame_context();
    // The alist is GNU's: outer-size includes the bars, and menu-bar-size /
    // tool-bar-size are the frame's realized heights.
    assert_eq!(
        answer(&mut ctx, "(assq 'outer-size (neomacs-frame-geometry))"),
        "(outer-size 832 . 692)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'menu-bar-size (neomacs-frame-geometry))"),
        "(menu-bar-size 832 . 17)"
    );
    let expected_tool_bar_size = if cfg!(target_os = "macos") {
        // Top-level macOS frames source `tool-bar-size` from `native_frame_insets.tool_bar_height()`,
        // which is 0 here because no native AppKit NSToolbar inset was attached.
        "(tool-bar-size 0 . 0)"
    } else if cfg!(target_os = "windows") {
        // GNU `src/w32fns.c:9465-9470`: internal tool bar width excludes both
        // internal borders (832 - 2*2 = 828).
        "(tool-bar-size 828 . 34)"
    } else {
        "(tool-bar-size 832 . 34)"
    };
    assert_eq!(
        answer(&mut ctx, "(assq 'tool-bar-size (neomacs-frame-geometry))"),
        expected_tool_bar_size
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'tab-bar-size (neomacs-frame-geometry))"),
        "(tab-bar-size 828 . 20)"
    );
    assert_eq!(
        answer(
            &mut ctx,
            "(assq 'internal-border-width (neomacs-frame-geometry))"
        ),
        "(internal-border-width . 2)"
    );
    let expected_bars = if cfg!(target_os = "macos") {
        // `tool-bar-lines` was not set on this synthetic frame, so GNU NS
        // `FRAME_EXTERNAL_TOOL_BAR(f)` is nil (`(tool-bar-external)`).
        "((menu-bar-external) (tool-bar-external) (tool-bar-position . top))"
    } else if cfg!(target_os = "windows") {
        // GNU `src/w32fns.c:9449, 9461-9464`: external menu bar, internal tool bar.
        "((menu-bar-external . t) (tool-bar-external) (tool-bar-position . top))"
    } else {
        "((menu-bar-external . t) (tool-bar-external . t) (tool-bar-position . top))"
    };
    assert_eq!(
        answer(
            &mut ctx,
            "(list (assq 'menu-bar-external (neomacs-frame-geometry))
                   (assq 'tool-bar-external (neomacs-frame-geometry))
                   (assq 'tool-bar-position (neomacs-frame-geometry)))"
        ),
        expected_bars
    );
    // The native frame is the physical frame without the external band.
    let expected_native_height = if cfg!(target_os = "windows") {
        "675"
    } else {
        "641"
    };
    assert_eq!(
        answer(&mut ctx, "(frame-native-height)"),
        expected_native_height,
        "692 physical minus external bars (51 on GTK/NS, 17 menu-only on w32)"
    );
    // GNU's `frame-geometry` dispatches to `x-frame-geometry` on an X frame
    // (lisp/frame.el:2164-2214), so the two names answer one alist.  Drive
    // the primitives directly: this display unit runtime binds
    // `x-frame-geometry` to the absent-layer upper stand-in, so a Lisp form
    // would panic instead of exercising the builtin.
    let x_geometry = builtin_x_frame_geometry(&mut ctx, vec![]).expect("x-frame-geometry");
    let neomacs_geometry =
        builtin_neomacs_frame_geometry(&mut ctx, vec![]).expect("neomacs-frame-geometry");
    assert_eq!(
        print_value(&x_geometry),
        print_value(&neomacs_geometry),
        "x-frame-geometry must report the same geometry as frame-geometry"
    );
}

/// GNU's `allocate_frame` initializes `tool-bar-position` to `top`
/// (src/frame.c:1167 `fset_tool_bar_position (f, Qtop)`), and GTK frame
/// creation passes that initialized value through
/// `gui_default_parameter (... Qtool_bar_position, FRAME_TOOL_BAR_POSITION (f),
/// ...)` (src/xfns.c:5298-5299), whether or not the bar is enabled; Neo draws
/// the bar at the top and must report the same parameter.
#[test]
fn gui_frame_defaults_seed_tool_bar_position_top() {
    let (mut ctx, frame_id) = gui_frame_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .install_gnu_gui_default_parameters();
    assert_eq!(
        answer(&mut ctx, "(frame-parameter nil 'tool-bar-position)"),
        "top"
    );
}

/// A frame outside a window system has no rectangle to report; both names
/// keep the existing nil answer for that state.
#[test]
fn x_frame_geometry_is_nil_without_a_window_system() {
    let (mut ctx, frame_id) = gui_frame_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .set_window_system(None);
    assert!(
        builtin_x_frame_geometry(&mut ctx, vec![])
            .expect("x-frame-geometry")
            .is_nil()
    );
    assert!(
        builtin_neomacs_frame_geometry(&mut ctx, vec![])
            .expect("neomacs-frame-geometry")
            .is_nil()
    );
}

/// GNU's `Fx_frame_edges` and `Fx_frame_geometry` share `frame_geometry`,
/// with the edges type as the attribute (src/xfns.c:7008-7027).  The X name
/// must answer exactly what `neomacs-frame-edges` answers on the same GUI
/// frame, including the native default for nil and unknown TYPE values.
#[test]
fn x_frame_edges_share_the_gui_edges_builder() {
    let (mut ctx, _frame_id) = gui_frame_context();
    let edges = |ctx: &mut Context, args: Vec<Value>| {
        print_value(&builtin_x_frame_edges(ctx, args).expect("x-frame-edges"))
    };
    let expected_native_edges = if cfg!(target_os = "windows") {
        "(0 17 832 692)"
    } else {
        "(0 51 832 692)"
    };
    assert_eq!(
        edges(&mut ctx, vec![]),
        expected_native_edges,
        "nil FRAME selects the live GUI frame; nil TYPE means native edges"
    );
    assert_eq!(
        edges(&mut ctx, vec![Value::NIL, Value::symbol("outer-edges")]),
        "(0 0 832 692)"
    );
    assert_eq!(
        edges(&mut ctx, vec![Value::NIL, Value::symbol("native-edges")]),
        expected_native_edges
    );
    assert_eq!(
        edges(&mut ctx, vec![Value::NIL, Value::symbol("inner-edges")]),
        "(2 73 830 690)"
    );
    assert_eq!(
        edges(
            &mut ctx,
            vec![Value::NIL, Value::symbol("not-an-edge-type")]
        ),
        expected_native_edges,
        "GNU maps every TYPE other than outer-edges/inner-edges to native"
    );
}

/// `frame_geometry` starts with `decode_live_frame (frame)` (src/xfns.c:6783),
/// so the X edges name signals for a dead frame instead of answering nil.
#[test]
fn x_frame_edges_signal_on_a_dead_frame() {
    let (mut ctx, _frame_id) = gui_frame_context();
    let dead = Value::mint_frame(999_999);
    match builtin_x_frame_edges(&mut ctx, vec![dead]).kinded() {
        Err(FlowKind::Signal(sig)) => {
            assert_eq!(sig.symbol_name(), "wrong-type-argument");
            assert_eq!(sig.data, vec![Value::symbol("frame-live-p"), dead]);
        }
        other => panic!("expected wrong-type-argument signal, got {other:?}"),
    }
}

#[test]
fn frame_geometry_and_edges_are_nil_without_a_window_system() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let buffer = ctx.edit.buffers.create_buffer("*frame-geometry-tty*");
    ctx.edit.buffers.set_current(buffer);
    ctx.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    assert!(ctx.eval_str("(neomacs-frame-geometry)").unwrap().is_nil());
    assert!(
        ctx.eval_str("(neomacs-frame-edges nil 'outer-edges)")
            .unwrap()
            .is_nil()
    );
}

/// Native OS title-bar insets (e.g. macOS 32 px overlay title bar) expand
/// `outer-size` and `outer-edges`, populate `title-bar-size`, shift `native`
/// and `inner` edges downward, and shift child-frame `frame-edges` without
/// altering surface-content-relative `frame_origin_in_root`.
#[test]
fn frame_geometry_and_edges_include_native_titlebar_insets() {
    let (mut ctx, frame_id) = gui_frame_context();
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.left_pos = 180;
        frame.top_pos = 140;
        frame.native_frame_insets = crate::window::NativeFrameInsets::new(0, 32, 0, 0);
    }
    assert_eq!(
        answer(&mut ctx, "(assq 'title-bar-size (neomacs-frame-geometry))"),
        "(title-bar-size 0 . 32)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'outer-size (neomacs-frame-geometry))"),
        "(outer-size 832 . 724)",
        "692 content + 32 native titlebar"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(180 140 1012 864)"
    );
    let expected_native_edges = if cfg!(target_os = "windows") {
        "(180 189 1012 864)"
    } else {
        "(180 223 1012 864)"
    };
    let expected_native_height = if cfg!(target_os = "windows") {
        "675"
    } else {
        "641"
    };
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        expected_native_edges,
        "140 outer top + 32 titlebar + external bars (51 on GTK/NS, 17 on w32)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(182 245 1010 862)",
        "140 outer top + 32 titlebar + 17 menu + 34 tool + 20 tab + 2 border = 245"
    );
    assert_eq!(
        answer(&mut ctx, "(frame-native-height)"),
        expected_native_height,
        "native height stays 692 minus external bars (51 on GTK/NS, 17 on w32)"
    );

    // Child frame placed at (20, 30) inside the decorated parent.
    let child_buf = ctx.edit.buffers.create_buffer("*child-geom*");
    let child_id = ctx
        .frame_manager_mut()
        .create_frame("child", 200, 120, child_buf);
    {
        let child = ctx.frame_manager_mut().get_mut(child_id).expect("child");
        child.set_window_system(Some(Value::symbol("neo")));
        child.parent_frame = Value::make_frame(frame_id.0);
        child.left_pos = 20;
        child.top_pos = 30;
    }
    // Rendering origin remains content-relative
    // (parent 140 + 51 external bars + 20 tab bar + 30 child = 241).
    assert_eq!(
        ctx.frame_manager().frame_origin_in_root(child_id),
        Some((200.0, 241.0))
    );
    // Display-relative child edges add the parent's 32 px native titlebar
    // (241 + 32 = 273).
    let child_val = Value::make_frame(child_id.0);
    let child_outer = crate::emacs_core::display::builtin_x_frame_edges(
        &mut ctx,
        vec![child_val, Value::symbol("outer-edges")],
    )
    .expect("child outer-edges");
    assert_eq!(print_value(&child_outer), "(200 273 400 393)");
    let child_geom = builtin_neomacs_frame_geometry(&mut ctx, vec![child_val]).expect("child geom");
    assert!(
        print_value(&child_geom).contains("(title-bar-size 0 . 0)"),
        "child frame must report 0 titlebar: {}",
        print_value(&child_geom)
    );
}

#[test]
fn native_tool_bar_dispatch_table_enforces_generations_enablement_and_two_frame_isolation() {
    use neomacs_display_protocol::ui_types::{ToolBarImageSource, ToolBarItemType};
    use neovm_eval::emacs_core::eval::keyboard::{
        NativeMenuBarEventKey, NativeToolBarDispatchTable, NativeToolBarItemSignature,
    };
    use neovm_value::intern::intern;

    let mut table = NativeToolBarDispatchTable::default();
    let item = |key: &str, enabled: bool| NativeToolBarItemSignature {
        key: key.to_string(),
        event_key: NativeMenuBarEventKey::Symbol(intern(key)),
        label: key.to_string(),
        help: format!("{key} help"),
        image: Some(ToolBarImageSource::GnuRaster {
            path: format!("/tmp/{key}.xpm"),
        }),
        enabled,
        selected: false,
        item_type: ToolBarItemType::Button,
    };

    let items_a1 = vec![item("open", true), item("disabled-btn", false)];
    let snap_a1 = table
        .publish_if_changed(10, true, false, &items_a1)
        .expect("initial frame A publish");
    assert_eq!(snap_a1.generation, 1);
    assert_eq!(snap_a1.frame_id, 10);
    assert!(snap_a1.visible);
    assert_eq!(snap_a1.items.len(), 2);

    // Steady-state unchanged publish produces None (zero AppKit traffic).
    assert!(
        table
            .publish_if_changed(10, true, false, &items_a1)
            .is_none()
    );

    // Enabled item dispatches; disabled item is rejected even with valid generation.
    assert_eq!(
        table.lookup(1, 10, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("open")))
    );
    assert_eq!(table.lookup(1, 10, 2), None);
    assert_eq!(table.lookup(0, 10, 1), None);
    assert_eq!(table.lookup(1, 10, 0), None);

    // Frame B publishes independently with a higher global generation without
    // invalidating Frame A's active generation.
    let items_b1 = vec![item("save", true)];
    let snap_b1 = table
        .publish_if_changed(20, true, false, &items_b1)
        .expect("frame B publish");
    assert_eq!(snap_b1.generation, 2);
    assert_eq!(
        table.lookup(1, 10, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("open")))
    );
    assert_eq!(
        table.lookup(2, 20, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("save")))
    );
    // Cross-frame generation/id mismatches are rejected.
    assert_eq!(table.lookup(2, 10, 1), None);
    assert_eq!(table.lookup(1, 20, 1), None);

    // Rebuilding Frame A bumps its generation and invalidates its stale generation.
    let items_a2 = vec![item("new", true)];
    let snap_a2 = table
        .publish_if_changed(10, true, false, &items_a2)
        .expect("frame A rebuild");
    assert_eq!(snap_a2.generation, 3);
    assert_eq!(table.lookup(1, 10, 1), None);
    assert_eq!(
        table.lookup(3, 10, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("new")))
    );

    // Hiding Frame A clears its dispatch entries.
    let snap_a_off = table
        .publish_if_changed(10, false, false, &items_a2)
        .expect("frame A hide");
    assert!(!snap_a_off.visible);
    assert!(snap_a_off.items.is_empty());
    assert_eq!(table.lookup(3, 10, 1), None);

    // Destroying Frame B removes all entries for Frame B.
    table.remove_frame(20);
    assert_eq!(table.lookup(2, 20, 1), None);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_native_tool_bar_geometry_and_edges_match_gnu_ns() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let buffer = ctx.edit.buffers.create_buffer("*macos-tb-geom*");
    ctx.edit.buffers.set_current(buffer);
    // Match GNU 31.1 macos-ns default frame: 597x508 native content, 2px ibw,
    // 32px native title bar + 20px native NSToolbar = 52px top inset -> 560px outer.
    let frame_id = ctx.frame_manager_mut().create_frame("F1", 597, 508, buffer);
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.displays_chrome = true;
        frame.left_pos = 661;
        frame.top_pos = 130;
        frame
            .parameters
            .insert(Value::symbol("internal-border-width"), Value::fixnum(2));
        frame
            .parameters
            .insert(Value::symbol("tool-bar-lines"), Value::fixnum(1));
        frame.sync_bar_heights_from_parameters();
        frame.native_frame_insets = neovm_value::display_vocab::NativeFrameInsets::new(0, 52, 0, 0)
            .with_tool_bar_height(20);
    }
    let frame = ctx.frame_manager().get(frame_id).expect("frame");
    assert_eq!(
        frame.tool_bar_height, 0,
        "macOS top-level frame reserves zero in-window GPU tool-bar pixels"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'outer-size (neomacs-frame-geometry))"),
        "(outer-size 597 . 560)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'title-bar-size (neomacs-frame-geometry))"),
        "(title-bar-size 0 . 32)"
    );
    assert_eq!(
        answer(
            &mut ctx,
            "(assq 'tool-bar-external (neomacs-frame-geometry))"
        ),
        "(tool-bar-external . t)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'tool-bar-size (neomacs-frame-geometry))"),
        "(tool-bar-size 593 . 20)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(661 130 1258 690)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        "(661 162 1258 690)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(663 184 1256 688)"
    );

    // Turning tool-bar-lines to 0 drops tool-bar-external to nil and size to (0 . 0).
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame
            .parameters
            .insert(Value::symbol("tool-bar-lines"), Value::fixnum(0));
        frame.native_frame_insets = neovm_value::display_vocab::NativeFrameInsets::new(0, 32, 0, 0);
    }
    assert_eq!(
        answer(
            &mut ctx,
            "(assq 'tool-bar-external (neomacs-frame-geometry))"
        ),
        "(tool-bar-external)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'tool-bar-size (neomacs-frame-geometry))"),
        "(tool-bar-size 0 . 0)"
    );
    assert_eq!(
        answer(&mut ctx, "(assq 'title-bar-size (neomacs-frame-geometry))"),
        "(title-bar-size 0 . 32)"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_tool_bar_position_rejects_non_top_with_quoting_styles() {
    let (mut ctx, frame_id) = gui_frame_context();
    ctx.frame_manager_mut()
        .get_mut(frame_id)
        .expect("frame")
        .install_gnu_gui_default_parameters();
    let before = answer(&mut ctx, "(neomacs-frame-geometry)");
    for (style, expected) in [
        ("curve", "Tool bar position must be ‘top’"),
        ("grave", "Tool bar position must be `top'"),
        ("straight", "Tool bar position must be 'top'"),
    ] {
        for pos in ["bottom", "left", "right"] {
            let form = format!(
                "(let ((text-quoting-style '{style}))
                   (condition-case err
                       (progn (modify-frame-parameters nil '((tool-bar-position . {pos}))) 'ok)
                     (error (car (cdr err)))))"
            );
            assert_eq!(
                answer(&mut ctx, &form),
                format!("\"{expected}\""),
                "style={style} pos={pos}"
            );
            assert_eq!(
                answer(&mut ctx, "(frame-parameter nil 'tool-bar-position)"),
                "top"
            );
        }
    }
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-geometry)"),
        before,
        "rejected tool-bar-position must leave frame geometry unchanged"
    );
    // Setting `'top` succeeds cleanly.
    ctx.eval_str("(modify-frame-parameters nil '((tool-bar-position . top)))")
        .expect("setting tool-bar-position to top succeeds");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_child_frame_tool_bar_lines_reports_external_and_zero_gpu_bar() {
    let (mut ctx, parent_id) = gui_frame_context();
    let buffer_id = ctx
        .frame_manager()
        .get(parent_id)
        .expect("parent")
        .selected_window()
        .and_then(|w| w.buffer_id())
        .expect("buffer");
    let child_id = ctx
        .frame_manager_mut()
        .create_frame("child-tb1", 240, 144, buffer_id);
    {
        let child = ctx.frame_manager_mut().get_mut(child_id).expect("child");
        child.set_window_system(Some(Value::symbol("neo")));
        child.displays_chrome = true;
        child.parent_frame = Value::make_frame(parent_id.0);
        child
            .parameters
            .insert(Value::symbol("tool-bar-lines"), Value::fixnum(1));
        child.sync_bar_heights_from_parameters();
    }
    let child = ctx.frame_manager().get(child_id).expect("child");
    assert_eq!(
        child.tool_bar_height, 0,
        "macOS child frame with tool-bar-lines 1 must reserve zero in-window GPU tool-bar pixels"
    );
    assert!(child.has_external_macos_tool_bar());
    let child_val = Value::make_frame(child_id.0);
    let geom =
        neovm_eval::emacs_core::builtins::neomacs_frame_geometry_value(&ctx, Some(&child_val))
            .expect("child geometry");
    let printed = neovm_eval::emacs_core::print::print_value(&geom);
    assert!(
        printed.contains("(tool-bar-external . t)"),
        "macOS child frame with tool-bar-lines 1 must report tool-bar-external t: {printed}"
    );
    assert!(
        printed.contains("(tool-bar-size 0 . 0)"),
        "macOS GPU-overlay child frame reports tool-bar-size (0 . 0): {printed}"
    );
}

#[test]
fn native_tool_bar_dispatch_preserves_generation_on_enable_update_and_applies_modifiers() {
    use neomacs_display_protocol::ui_types::ToolBarItemType;
    use neovm_eval::emacs_core::eval::keyboard::{
        NativeMenuBarEventKey, NativeToolBarDispatchTable, NativeToolBarItemSignature,
        RENDER_CTRL_MASK, RENDER_SHIFT_MASK, apply_tool_bar_event_key_modifiers,
        apply_tool_bar_event_modifiers,
    };
    use neovm_value::intern::intern;

    let mut table = NativeToolBarDispatchTable::default();
    let item_a = |enabled: bool| NativeToolBarItemSignature {
        key: "tb-a".to_string(),
        event_key: NativeMenuBarEventKey::Symbol(intern("tb-a")),
        label: "A".to_string(),
        help: "Help A".to_string(),
        image: None,
        enabled,
        selected: false,
        item_type: ToolBarItemType::Button,
    };
    let item_b = |enabled: bool| NativeToolBarItemSignature {
        key: "tb-b".to_string(),
        event_key: NativeMenuBarEventKey::Symbol(intern("tb-b")),
        label: "B".to_string(),
        help: "Help B".to_string(),
        image: None,
        enabled,
        selected: false,
        item_type: ToolBarItemType::Button,
    };

    let snap1 = table
        .publish_if_changed(1, true, false, &[item_a(true), item_b(true)])
        .expect("initial snapshot");
    let gen1 = snap1.generation;
    assert_eq!(
        table.lookup(gen1, 1, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("tb-a")))
    );
    assert_eq!(
        table.lookup(gen1, 1, 2),
        Some(NativeMenuBarEventKey::Symbol(intern("tb-b")))
    );

    // Updating `:enable` in place preserves generation so in-flight clicks on
    // unchanged item_a survive, while newly-disabled item_b is rejected.
    let snap2 = table
        .publish_if_changed(1, true, false, &[item_a(true), item_b(false)])
        .expect("enable update snapshot");
    assert_eq!(snap2.generation, gen1);
    assert_eq!(
        table.lookup(gen1, 1, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("tb-a")))
    );
    assert_eq!(table.lookup(gen1, 1, 2), None);

    // Changing the item key layout bumps generation and rejects old-gen clicks.
    let snap3 = table
        .publish_if_changed(1, true, false, &[item_b(true)])
        .expect("layout change snapshot");
    assert!(snap3.generation > gen1);
    assert_eq!(table.lookup(gen1, 1, 1), None);
    assert_eq!(
        table.lookup(snap3.generation, 1, 1),
        Some(NativeMenuBarEventKey::Symbol(intern("tb-b")))
    );

    // Modifier order matches GNU `apply_modifiers_uncached` (`A-C-H-M-S-s-`).
    assert_eq!(apply_tool_bar_event_modifiers("tb-xpm", 0), "tb-xpm");
    assert_eq!(
        apply_tool_bar_event_modifiers("tb-xpm", RENDER_SHIFT_MASK),
        "S-tb-xpm"
    );
    assert_eq!(
        apply_tool_bar_event_modifiers("tb-xpm", RENDER_SHIFT_MASK | RENDER_CTRL_MASK),
        "C-S-tb-xpm"
    );
    // GNU keyboard.c:7247: non-symbol keys (e.g. integers) pass through unmodified.
    assert_eq!(
        apply_tool_bar_event_key_modifiers(
            NativeMenuBarEventKey::Fixnum(65),
            RENDER_SHIFT_MASK | RENDER_CTRL_MASK
        ),
        Value::fixnum(65)
    );
    assert_eq!(
        apply_tool_bar_event_key_modifiers(
            NativeMenuBarEventKey::Symbol(intern("tb-xpm")),
            RENDER_SHIFT_MASK
        ),
        Value::symbol("S-tb-xpm")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_minibuffer_only_frame_never_enables_external_tool_bar() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let buffer = ctx.edit.buffers.create_buffer(" *Minibuf-0*");
    ctx.edit.buffers.set_current(buffer);
    let fid = ctx.frame_manager_mut().create_frame("M1", 640, 24, buffer);
    {
        let frame = ctx.frame_manager_mut().get_mut(fid).expect("frame");
        frame.set_window_system(Some(Value::symbol("neo")));
        frame.displays_chrome = true;
        let root_id = frame.root_window().id();
        frame.minibuffer_window = Some(root_id);
        frame.minibuffer_leaf = None;
        frame
            .parameters
            .insert(Value::symbol("tool-bar-lines"), Value::fixnum(1));
        frame.sync_bar_heights_from_parameters();
    }
    let frame = ctx.frame_manager().get(fid).expect("frame");
    assert!(frame.is_minibuffer_only());
    assert!(
        !frame.has_external_macos_tool_bar(),
        "GNU ns_set_tool_bar_lines (nsfns.m:734) returns early on minibuffer-only frames"
    );
    assert_eq!(frame.tool_bar_height, 0);
}

/// Cross-platform verification of `GuiChromeModel::W32InternalToolBar` against
/// GNU Emacs 31.1's `w32` source contract (`src/w32fns.c:1700-1718, 1927-1960,
/// 9370-9565`, `src/frame.c:4401-4428`, `src/frame.h:1106-1143`,
/// `src/window.c:5064-5095`):
/// - Menu bar is external (`menu-bar-external = t`, excluded from native).
/// - Tool bar is internal (`tool-bar-external = nil`, included in
///   `frame-native-height` and `native-edges`, excluded from `inner-edges`,
///   and included in `window-pixel-top` via `FRAME_TOP_MARGIN_HEIGHT`).
/// - `tool-bar-size` spans `native_width - 2 * internal_border_width`, and
///   `tool-bar-position` becomes `nil` when `tool_bar_height == 0`.
#[test]
fn w32_chrome_model_includes_internal_tool_bar_in_native_height_edges_and_geometry() {
    use crate::window::GuiChromeModel;
    use neovm_eval::emacs_core::eval::data::window_state::InternalBorderPart;

    let expected_host_default = if cfg!(target_os = "macos") {
        GuiChromeModel::MacosNsGlobalMenuNativeToolBar
    } else if cfg!(target_os = "windows") {
        GuiChromeModel::W32InternalToolBar
    } else {
        GuiChromeModel::GtkExternalBars
    };
    assert_eq!(GuiChromeModel::host_default(), expected_host_default);

    let (mut ctx, frame_id) = gui_frame_context();
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.gui_chrome_model = GuiChromeModel::W32InternalToolBar;
        frame.sync_window_area_bounds();
    }

    // 692 physical = 17 external menu + 34 internal tool + 20 tab + 2*2 border + 617 text.
    assert_eq!(answer(&mut ctx, "(frame-native-height)"), "675");
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(0 0 832 692)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        "(0 17 832 692)",
        "native-edges starts below external menu bar (17) and includes internal tool bar (34)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(2 73 830 690)",
        "inner-edges excludes external menu (17), internal tool (34), tab (20), and border (2)"
    );
    assert_eq!(
        answer(
            &mut ctx,
            "(list (assq 'menu-bar-external (neomacs-frame-geometry))
                   (assq 'menu-bar-size (neomacs-frame-geometry))
                   (assq 'tool-bar-external (neomacs-frame-geometry))
                   (assq 'tool-bar-position (neomacs-frame-geometry))
                   (assq 'tool-bar-size (neomacs-frame-geometry))
                   (assq 'tab-bar-size (neomacs-frame-geometry)))"
        ),
        "((menu-bar-external . t) (menu-bar-size 832 . 17) (tool-bar-external) (tool-bar-position . top) (tool-bar-size 828 . 34) (tab-bar-size 828 . 20))"
    );
    // GNU `src/window.c:5077, 5093` + `src/frame.h:1139-1142`:
    // root `pixel_top` = `FRAME_TOP_MARGIN_HEIGHT` = tool_bar (34) + tab_bar (20) = 54.
    assert_eq!(
        answer(&mut ctx, "(window-pixel-top (frame-root-window))"),
        "54",
        "w32 root window-pixel-top includes internal tool bar (34) + tab bar (20)"
    );
    // Internal border starts immediately below the external menu bar (y = 17..19).
    {
        let frame = ctx.frame_manager().get(frame_id).expect("frame");
        assert_eq!(
            frame.internal_border_part(400, 18),
            InternalBorderPart::TopEdge
        );
        assert_eq!(
            frame.internal_border_part(400, 691),
            InternalBorderPart::BottomEdge
        );
    }

    // Contrast with GTK external-bars model on the exact same frame state.
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.gui_chrome_model = GuiChromeModel::GtkExternalBars;
    }
    assert_eq!(answer(&mut ctx, "(frame-native-height)"), "641");
    assert_eq!(
        answer(&mut ctx, "(window-pixel-top (frame-root-window))"),
        "20",
        "GTK root window-pixel-top includes only tab bar (20)"
    );

    // Switch back to W32InternalToolBar and verify native Win32 frame insets
    // (8 px external borders + 32 px title bar) and zero-height tool bar.
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.gui_chrome_model = GuiChromeModel::W32InternalToolBar;
        frame.left_pos = 100;
        frame.top_pos = 50;
        frame.native_frame_insets = crate::window::NativeFrameInsets::new(8, 40, 8, 8);
    }
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(100 50 948 790)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        "(108 107 940 782)",
        "50 outer top + 40 top inset + 17 external menu = 107"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(110 163 938 780)",
        "107 native top + 34 internal tool + 20 tab + 2 border = 163"
    );
    assert_eq!(answer(&mut ctx, "(frame-native-height)"), "675");
    assert_eq!(
        answer(&mut ctx, "(assq 'tool-bar-size (neomacs-frame-geometry))"),
        "(tool-bar-size 828 . 34)",
        "tool-bar width matches native width minus 2*border (832 - 4 = 828), not outer width"
    );

    // Zero-height internal tool bar reports nil `tool-bar-position` and (0 . 0) size
    // (`src/w32fns.c:9462-9471`).
    {
        let frame = ctx.frame_manager_mut().get_mut(frame_id).expect("frame");
        frame.tool_bar_height = 0;
    }
    assert_eq!(
        answer(
            &mut ctx,
            "(list (assq 'tool-bar-external (neomacs-frame-geometry))
                   (assq 'tool-bar-position (neomacs-frame-geometry))
                   (assq 'tool-bar-size (neomacs-frame-geometry)))"
        ),
        "((tool-bar-external) (tool-bar-position) (tool-bar-size 0 . 0))"
    );
}
