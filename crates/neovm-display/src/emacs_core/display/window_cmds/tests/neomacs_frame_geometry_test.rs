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
    // 692 = 51 external + 20 tab + 2*2 border + 617 text area.
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'outer-edges)"),
        "(0 0 832 692)"
    );
    // Native edges start below the external menu/tool band but keep the tab
    // bar and the internal border.
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        "(0 51 832 692)"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges)"),
        "(0 51 832 692)",
        "an absent TYPE means native edges, like Fx_frame_edges"
    );
    // Inner edges skip the band, the internal border and the tab bar.
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(2 73 830 690)"
    );
}

/// The absolute pointer is the frame-local snapshot plus native-edge origin.
///
/// GNU `Fx_mouse_absolute_pixel_position` (`src/xfns.c:7205-7228`) returns
/// root coordinates. `Fset_mouse_pixel_position` (`src/frame.c:3457-3461`)
/// places the pointer in frame pixels. On this fixture the native origin is
/// `(0, 51)`, so frame point `(40, 50)` is display point `(40, 101)`.
#[test]
fn mouse_absolute_pixel_position_adds_the_native_origin() {
    let (mut ctx, _frame_id) = gui_frame_context();
    assert_eq!(
        answer(&mut ctx, "(neomacs-mouse-absolute-pixel-position)"),
        "(0 . 0)",
        "no pointer sample stays at the origin"
    );
    // `set-mouse-pixel-position` is a core subr. This display unit runtime
    // leaves that name as an absent-layer stand-in, so the row writes the
    // same snapshot the core builtin writes.
    let frame_id = ctx
        .frame_manager()
        .selected_frame()
        .expect("selected frame")
        .id;
    ctx.command_loop_mut()
        .keyboard
        .set_mouse_pixel_position(Some(frame_id), 40, 50);
    assert_eq!(
        answer(&mut ctx, "(neomacs-mouse-absolute-pixel-position)"),
        "(40 . 101)"
    );
    assert_eq!(
        answer(
            &mut ctx,
            "(let ((abs (neomacs-mouse-absolute-pixel-position))
                   (native (neomacs-frame-edges nil 'native-edges)))
               (cons (- (car abs) (nth 0 native))
                     (- (cdr abs) (nth 1 native))))"
        ),
        "(40 . 50)"
    );
    assert_eq!(
        answer(
            &mut ctx,
            "(neomacs-set-mouse-absolute-pixel-position 10 61)"
        ),
        "nil"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-mouse-absolute-pixel-position)"),
        "(10 . 61)",
        "an absolute write stores display coordinates minus the native origin"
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
    // The native frame is the physical frame without the external band, so it
    // keeps counting exactly that band as a difference.
    assert_eq!(
        answer(&mut ctx, "(frame-native-height)"),
        "641",
        "692 physical - 51 external bars; the tab bar and border stay inside"
    );
    // GNU's `frame-geometry` dispatches to `x-frame-geometry` on an X frame
    // (lisp/frame.el:2164-2214), so the two names answer one alist.  Drive
    // the primitives directly: this display unit runtime binds
    // `x-frame-geometry` to the absent-layer upper stand-in, so a Lisp form
    // would panic instead of exercising the builtin.
    let x_geometry = builtin_x_frame_geometry(&mut ctx, &[]).expect("x-frame-geometry");
    let neomacs_geometry =
        builtin_neomacs_frame_geometry(&mut ctx, &[]).expect("neomacs-frame-geometry");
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
        builtin_x_frame_geometry(&mut ctx, &[])
            .expect("x-frame-geometry")
            .is_nil()
    );
    assert!(
        builtin_neomacs_frame_geometry(&mut ctx, &[])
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
        print_value(&builtin_x_frame_edges(ctx, &args).expect("x-frame-edges"))
    };
    assert_eq!(
        edges(&mut ctx, vec![]),
        "(0 51 832 692)",
        "nil FRAME selects the live GUI frame; nil TYPE means native edges"
    );
    assert_eq!(
        edges(&mut ctx, vec![Value::NIL, Value::symbol("outer-edges")]),
        "(0 0 832 692)"
    );
    assert_eq!(
        edges(&mut ctx, vec![Value::NIL, Value::symbol("native-edges")]),
        "(0 51 832 692)"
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
        "(0 51 832 692)",
        "GNU maps every TYPE other than outer-edges/inner-edges to native"
    );
}

/// `frame_geometry` starts with `decode_live_frame (frame)` (src/xfns.c:6783),
/// so the X edges name signals for a dead frame instead of answering nil.
#[test]
fn x_frame_edges_signal_on_a_dead_frame() {
    let (mut ctx, _frame_id) = gui_frame_context();
    let dead = Value::mint_frame(999_999);
    match builtin_x_frame_edges(&mut ctx, &[dead]).kinded() {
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
        assert!(
            frame
                .apply_host_native_frame_insets(crate::window::NativeFrameInsets::new(0, 32, 0, 0))
        );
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
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'native-edges)"),
        "(180 223 1012 864)",
        "140 outer top + 32 titlebar + 51 external bars = 223"
    );
    assert_eq!(
        answer(&mut ctx, "(neomacs-frame-edges nil 'inner-edges)"),
        "(182 245 1010 862)",
        "223 native top + 20 tab bar + 2 internal border = 245"
    );
    assert_eq!(
        answer(&mut ctx, "(frame-native-height)"),
        "641",
        "native height stays 692 - 51 = 641"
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
    // Rendering origin stays surface-content-relative in the parent's native
    // coordinate space (parent 140 + 51 external bars + 30 child = 221; the
    // 20 px tab bar is inside the parent's native frame and does not shift
    // child frames, matching GNU `src/xfns.c:6814-6900`).
    assert_eq!(
        ctx.frame_manager().frame_origin_in_root(child_id),
        Some((200.0, 221.0))
    );
    // Display-relative child edges add the parent's 32 px native titlebar
    // (221 + 32 = 253 == parent native top 223 + child top 30).
    let child_val = Value::make_frame(child_id.0);
    let child_outer = crate::emacs_core::display::builtin_x_frame_edges(
        &mut ctx,
        &[child_val, Value::symbol("outer-edges")],
    )
    .expect("child outer-edges");
    assert_eq!(print_value(&child_outer), "(200 253 400 373)");
    let child_geom = builtin_neomacs_frame_geometry(&mut ctx, &[child_val]).expect("child geom");
    let child_geom_str = print_value(&child_geom);
    assert!(
        child_geom_str.contains("(outer-position 200 . 253)"),
        "child frame-geometry outer-position must match outer-edges top-left: {child_geom_str}"
    );
    assert!(
        child_geom_str.contains("(title-bar-size 0 . 0)"),
        "child frame must report 0 titlebar: {child_geom_str}"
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
        assert!(
            frame.apply_host_native_frame_insets(
                neovm_value::display_vocab::NativeFrameInsets::new(0, 52, 0, 0)
                    .with_tool_bar_height(20),
            )
        );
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
        assert!(frame.apply_host_native_frame_insets(
            neovm_value::display_vocab::NativeFrameInsets::new(0, 32, 0, 0)
        ));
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
        neovm_eval::emacs_core::builtins::neomacs_frame_geometry_value(&mut ctx, Some(&child_val))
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

#[test]
fn child_frame_border_width_modify_frame_parameters_resizes_outer_size_and_validates() {
    crate::test_utils::init_test_tracing();
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let parent_buf = ctx.edit.buffers.create_buffer("*parent-border-resize*");
    ctx.edit.buffers.set_current(parent_buf);
    let parent_id = ctx
        .frame_manager_mut()
        .create_frame("parent", 800, 600, parent_buf);
    {
        let parent = ctx.frame_manager_mut().get_mut(parent_id).expect("parent");
        parent.set_window_system(Some(Value::symbol("neo")));
        parent.displays_chrome = true;
    }

    let child_buf = ctx.edit.buffers.create_buffer("*child-border-resize*");
    let child_id = ctx
        .frame_manager_mut()
        .create_frame("child", 204, 155, child_buf);
    {
        let child = ctx.frame_manager_mut().get_mut(child_id).expect("child");
        child.set_window_system(Some(Value::symbol("neo")));
        child.displays_chrome = true;
        child.parent_frame = Value::make_frame(parent_id.0);
        child.minibuffer_leaf = None;
        child.minibuffer_window = None;
        child.char_width = 8.0;
        child.char_height = 17.0;
        child.set_parameter(Value::symbol("internal-border-width"), Value::fixnum(2));
        child.set_parameter(Value::symbol("child-frame-border-width"), Value::fixnum(6));
        child.set_parameter(Value::symbol("left-fringe"), Value::fixnum(8));
        child.set_parameter(Value::symbol("right-fringe"), Value::fixnum(8));
        child.set_parameter(
            Value::symbol("vertical-scroll-bars"),
            Value::symbol("right"),
        );
        child.set_parameter(Value::symbol("scroll-bar-width"), Value::fixnum(16));
        child.set_parameter(Value::symbol("menu-bar-lines"), Value::fixnum(0));
        child.set_parameter(Value::symbol("tool-bar-lines"), Value::fixnum(0));
        child.set_parameter(Value::symbol("tab-bar-lines"), Value::fixnum(0));
        child.sync_bar_heights_from_parameters();
        child.sync_tab_bar_height_from_parameters();
    }
    let child_val = Value::make_frame(child_id.0);

    let outer_size = |ctx: &mut Context| -> (i64, i64) {
        let geom = builtin_neomacs_frame_geometry(ctx, &[child_val]).expect("frame-geometry");
        let items = neovm_value::value::list_to_vec(&geom).expect("alist");
        for entry in items {
            if entry.cons_car() == Value::symbol("outer-size") {
                let sz = entry.cons_cdr();
                return (
                    sz.cons_car().as_int().expect("outer-size width"),
                    sz.cons_cdr().as_int().expect("outer-size height"),
                );
            }
        }
        panic!("outer-size missing from frame-geometry");
    };

    assert_eq!(outer_size(&mut ctx), (204, 155));

    // Growing child-frame-border-width from 6 to 10 adds +8px to both outer axes
    // while keeping text size constant (GNU x_set_child_frame_border_width).
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ctx,
        &[
            child_val,
            Value::list(vec![Value::cons(
                Value::symbol("child-frame-border-width"),
                Value::fixnum(10),
            )]),
        ],
    )
    .expect("grow child-frame-border-width");
    assert_eq!(outer_size(&mut ctx), (212, 163));
    assert_eq!(
        ctx.frame_manager()
            .get(child_id)
            .unwrap()
            .internal_border_width(),
        10
    );

    // Inhibiting via `(child-frame-border-width)` preserves outer-size.
    ctx.set_variable(
        "frame-inhibit-implied-resize",
        Value::list(vec![Value::symbol("child-frame-border-width")]),
    );
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ctx,
        &[
            child_val,
            Value::list(vec![Value::cons(
                Value::symbol("child-frame-border-width"),
                Value::fixnum(14),
            )]),
        ],
    )
    .expect("inhibited grow child-frame-border-width");
    assert_eq!(outer_size(&mut ctx), (212, 163));
    ctx.set_variable("frame-inhibit-implied-resize", Value::NIL);

    // Clearing to nil falls back to internal-border-width (2), shrinking by 24px each axis.
    crate::emacs_core::frame::builtin_modify_frame_parameters(
        &mut ctx,
        &[
            child_val,
            Value::list(vec![Value::cons(
                Value::symbol("child-frame-border-width"),
                Value::NIL,
            )]),
        ],
    )
    .expect("clear child-frame-border-width");
    assert_eq!(outer_size(&mut ctx), (188, 139));
    assert_eq!(
        ctx.frame_manager()
            .get(child_id)
            .unwrap()
            .internal_border_width(),
        2
    );

    // Invalid GUI values signal `"Invalid child frame border width"` without mutating.
    for invalid in [Value::fixnum(-1), Value::symbol("foo")] {
        let err = crate::emacs_core::frame::builtin_modify_frame_parameters(
            &mut ctx,
            &[
                child_val,
                Value::list(vec![Value::cons(
                    Value::symbol("child-frame-border-width"),
                    invalid,
                )]),
            ],
        )
        .expect_err("invalid child-frame-border-width must signal");
        let sig = err.as_signal().expect("signal error");
        assert_eq!(sig.symbol_name(), "error");
        assert_eq!(
            sig.data,
            vec![Value::string("Invalid child frame border width"), invalid]
        );
    }
    assert_eq!(outer_size(&mut ctx), (188, 139));
}
