//! Physical monitor attribute queries shared by `neomacs-display-monitor-attributes-list`
//! and `x-display-monitor-attributes-list`.

use super::desktop::monitor_rect_in_display_pixels;
use neovm_eval::emacs_core::builtins::{NeomacsMonitorInfo, neomacs_monitor_info_snapshot};
use neovm_eval::emacs_core::eval::Context;
use neovm_value::display_vocab::FrameId;
use neovm_value::error::{EvalResult, Flow, expect_args_range};
use neovm_value::value::Value;

fn monitor_rect(monitor: &NeomacsMonitorInfo) -> [i64; 4] {
    monitor_rect_in_display_pixels(monitor).unwrap_or([
        monitor.x as i64,
        monitor.y as i64,
        monitor.width as i64,
        monitor.height as i64,
    ])
}

fn monitor_workarea_rect(monitor: &NeomacsMonitorInfo) -> [i64; 4] {
    if let Some([wx, wy, ww, wh]) = monitor.workarea {
        let work = NeomacsMonitorInfo {
            id: monitor.id,
            x: wx,
            y: wy,
            width: ww,
            height: wh,
            workarea: None,
            scale: monitor.scale,
            width_mm: monitor.width_mm,
            height_mm: monitor.height_mm,
            name: None,
        };
        return monitor_rect_in_display_pixels(&work).unwrap_or([
            i64::from(wx),
            i64::from(wy),
            i64::from(ww),
            i64::from(wh),
        ]);
    }
    monitor_rect(monitor)
}

fn monitor_geometry_value(monitor: &NeomacsMonitorInfo) -> Value {
    Value::list(monitor_rect(monitor).map(Value::fixnum).to_vec())
}

fn monitor_workarea_value(monitor: &NeomacsMonitorInfo) -> Value {
    Value::list(monitor_workarea_rect(monitor).map(Value::fixnum).to_vec())
}

/// Select the monitor containing `frame`, matching GNU's
/// `x_get_monitor_for_frame` (`src/xfns.c:6124-6183`): prefer the monitor
/// with the strictly largest intersection area with the frame rectangle,
/// falling back to the closest monitor by squared rect-to-rect distance when
/// the frame lies outside all monitors.
fn dominating_monitor_index_for_frame(
    frame_rect: [i64; 4],
    monitor_rects: &[[i64; 4]],
) -> Option<usize> {
    if monitor_rects.is_empty() {
        return None;
    }
    let [fx, fy, fw, fh] = frame_rect;
    let fx2 = fx.saturating_add(fw.max(0));
    let fy2 = fy.saturating_add(fh.max(0));

    let mut best_overlap_index = None;
    let mut best_overlap_area: i128 = 0;

    let mut closest_index = 0usize;
    let mut closest_dist_sq: i128 = i128::MAX;

    for (index, &[mx, my, mw, mh]) in monitor_rects.iter().enumerate() {
        let mx2 = mx.saturating_add(mw.max(0));
        let my2 = my.saturating_add(mh.max(0));

        let ix1 = fx.max(mx);
        let iy1 = fy.max(my);
        let ix2 = fx2.min(mx2);
        let iy2 = fy2.min(my2);
        if ix2 > ix1 && iy2 > iy1 {
            let area = i128::from(ix2 - ix1) * i128::from(iy2 - iy1);
            if area > best_overlap_area {
                best_overlap_area = area;
                best_overlap_index = Some(index);
            }
        }

        let dx = if fx2 < mx {
            i128::from(mx) - i128::from(fx2)
        } else if fx > mx2 {
            i128::from(fx) - i128::from(mx2)
        } else {
            0
        };
        let dy = if fy2 < my {
            i128::from(my) - i128::from(fy2)
        } else if fy > my2 {
            i128::from(fy) - i128::from(my2)
        } else {
            0
        };
        let dist_sq = dx * dx + dy * dy;
        if dist_sq < closest_dist_sq {
            closest_dist_sq = dist_sq;
            closest_index = index;
        }
    }

    Some(best_overlap_index.unwrap_or(closest_index))
}

fn monitor_mm_size_value(monitor: &NeomacsMonitorInfo) -> Value {
    Value::list(vec![
        Value::fixnum(monitor.width_mm as i64),
        Value::fixnum(monitor.height_mm as i64),
    ])
}

/// Whether monitor alists carry `scale-factor`. GNU adds it only on PGTK,
/// whose geometry is in device pixels (frame.c, `#ifdef HAVE_PGTK`); NS and
/// X builds omit it. Callers such as `org--get-display-dpi` divide the
/// geometry by it when present.
#[derive(Clone, Copy)]
enum MonitorScaleFactor {
    Omit,
    Report,
}

fn monitor_alist_value(
    monitor: &NeomacsMonitorInfo,
    frames: Value,
    scale_factor: MonitorScaleFactor,
) -> Value {
    let mut attributes = vec![
        Value::cons(Value::symbol("geometry"), monitor_geometry_value(monitor)),
        Value::cons(Value::symbol("workarea"), monitor_workarea_value(monitor)),
        Value::cons(Value::symbol("mm-size"), monitor_mm_size_value(monitor)),
    ];
    // GNU's order: mm-size, scale-factor, frames.
    if let MonitorScaleFactor::Report = scale_factor {
        attributes.push(Value::cons(
            Value::symbol("scale-factor"),
            Value::make_float(monitor.scale),
        ));
    }
    attributes.extend([
        Value::cons(Value::symbol("frames"), frames),
        Value::cons(
            Value::symbol("name"),
            monitor
                .name
                .as_deref()
                .map(Value::string)
                .unwrap_or(Value::NIL),
        ),
        Value::cons(
            Value::symbol("source"),
            Value::string(if cfg!(target_os = "macos") {
                "NS"
            } else {
                "Neomacs"
            }),
        ),
    ]);
    Value::list(attributes)
}

fn frame_root_screen_rect(eval: &Context, fid: FrameId) -> Option<[i64; 4]> {
    let frame = eval.frame_manager().get(fid)?;
    let width = i64::from(frame.width);
    let height = i64::from(frame.height);
    let mut x = 0i64;
    let mut y = 0i64;
    let mut current = Some(fid);
    let mut seen = Vec::new();
    while let Some(id) = current {
        if seen.contains(&id) {
            break;
        }
        seen.push(id);
        let Some(current_frame) = eval.frame_manager().get(id) else {
            break;
        };
        x = x.saturating_add(current_frame.left_pos);
        y = y.saturating_add(current_frame.top_pos);
        current = current_frame.parent_frame.as_frame_id().map(FrameId);
    }
    Some([x, y, width, height])
}

/// The monitors of the graphical frontend, and the one rule for which of them
/// shows a frame.
struct MonitorLayout {
    monitors: Vec<NeomacsMonitorInfo>,
    rects: Vec<[i64; 4]>,
}

impl MonitorLayout {
    /// `None` when the frontend knows no monitor.
    fn new(monitors: Vec<NeomacsMonitorInfo>) -> Option<Self> {
        let rects: Vec<_> = monitors.iter().map(monitor_rect).collect();
        (!monitors.is_empty()).then_some(Self { monitors, rects })
    }

    /// The index of the monitor that shows FID.
    ///
    /// Wayland reports the monitor of a window but not its position; GNU's
    /// pgtk build asks for the monitor too (src/pgtkfns.c:2445-2451).
    fn index_for_frame(&self, eval: &mut Context, fid: FrameId) -> Result<usize, Flow> {
        let root = eval.frame_manager().root_frame_id(fid).unwrap_or(fid);
        let reported = eval
            .gui_frame_monitor_where_hosted(root)?
            .and_then(|id| self.monitors.iter().position(|monitor| monitor.id == id));
        Ok(reported
            .or_else(|| {
                frame_root_screen_rect(eval, fid)
                    .and_then(|rect| dominating_monitor_index_for_frame(rect, &self.rects))
            })
            .unwrap_or(0))
    }
}

fn frame_is_on_wayland(eval: &Context, fid: FrameId) -> bool {
    eval.frame_manager().get(fid).is_some_and(|frame| {
        matches!(
            frame.display_identity(),
            crate::window::FrameDisplayIdentity::Graphical(identity)
                if identity.backend() == neomacs_display_protocol::GraphicalBackend::Wayland
        )
    })
}

/// The scale of the monitor that shows FID, when FID is a Wayland frame.
///
/// GNU's pgtk build answers `frame-scale-factor` from the monitor under the
/// frame's window (`pgtk_frame_scale_factor`, src/pgtkfns.c:2511), by the same
/// function that gives the monitor's `scale-factor` attribute.  So the two never
/// disagree, and Lisp divides one by the other.  The scale that the frame was
/// last resized for arrives as an event, which Lisp may not have read yet.
pub(crate) fn wayland_frame_monitor_scale(
    eval: &mut Context,
    fid: FrameId,
) -> Result<Option<f64>, Flow> {
    if !frame_is_on_wayland(eval, fid) {
        return Ok(None);
    }
    let Some(layout) = MonitorLayout::new(neomacs_monitor_info_snapshot()) else {
        return Ok(None);
    };
    let index = layout.index_for_frame(eval, fid)?;
    let scale = layout.monitors[index].scale;
    Ok((scale.is_finite() && scale > 0.0).then_some(scale))
}

/// Return monitor attributes from the live graphical frontend snapshot.
#[doc(hidden)]
pub fn builtin_neomacs_display_monitor_attributes_list(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    expect_args_range("neomacs-display-monitor-attributes-list", args, 0, 1)?;
    let frame_ids = eval.frame_manager().frame_list();
    let mut monitor_values = neomacs_monitor_info_snapshot();
    eval.refresh_monitor_workareas(&mut monitor_values);
    let Some(layout) = MonitorLayout::new(monitor_values) else {
        return Ok(Value::NIL);
    };

    // The monitor snapshot comes from the one graphical frontend, so its
    // backend decides, whichever frame is selected. Wayland is the PGTK case:
    // device-pixel geometry plus a scale factor.
    let on_wayland = frame_ids.iter().any(|&fid| frame_is_on_wayland(eval, fid));
    let scale_factor = if on_wayland {
        MonitorScaleFactor::Report
    } else {
        MonitorScaleFactor::Omit
    };
    // Asking for a monitor can let another Lisp thread run, which can delete a
    // frame, so no frame object is made until every monitor is known.
    let mut monitor_indexes = Vec::with_capacity(frame_ids.len());
    for fid in &frame_ids {
        monitor_indexes.push(layout.index_for_frame(eval, *fid)?);
    }
    let mut frames_by_monitor: Vec<Vec<Value>> = vec![Vec::new(); layout.monitors.len()];
    for (fid, monitor_index) in frame_ids.iter().zip(monitor_indexes) {
        if eval.frame_manager().get(*fid).is_some() {
            frames_by_monitor[monitor_index].push(Value::make_frame(fid.0));
        }
    }

    let mut alists = Vec::with_capacity(layout.monitors.len());
    for (monitor, monitor_frames) in layout.monitors.iter().zip(frames_by_monitor) {
        let frame_list = if monitor_frames.is_empty() {
            Value::NIL
        } else {
            Value::list(monitor_frames)
        };
        alists.push(monitor_alist_value(monitor, frame_list, scale_factor));
    }
    Ok(Value::list(alists))
}

#[cfg(test)]
mod tests {
    use super::{
        builtin_neomacs_display_monitor_attributes_list, dominating_monitor_index_for_frame,
    };
    use crate::emacs_core::display::builtin_x_display_monitor_attributes_list;
    use crate::window::DisplayFrameExt;
    use neomacs_display_protocol::monitor::MonitorId;
    use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};
    use neovm_eval::emacs_core::builtins::{
        NeomacsMonitorInfo, neomacs_monitor_info_snapshot, set_neomacs_monitor_info,
    };
    use neovm_value::error::{FlowKind, FlowResultExt};
    use neovm_value::value::Value;

    struct MonitorSnapshotGuard {
        previous: Vec<NeomacsMonitorInfo>,
    }

    impl MonitorSnapshotGuard {
        fn install(monitors: Vec<NeomacsMonitorInfo>) -> Self {
            let previous = neomacs_monitor_info_snapshot();
            set_neomacs_monitor_info(monitors);
            Self { previous }
        }
    }

    impl Drop for MonitorSnapshotGuard {
        fn drop(&mut self) {
            set_neomacs_monitor_info(std::mem::take(&mut self.previous));
        }
    }

    #[test]
    fn dominating_monitor_prefers_largest_overlap_then_closest_monitor() {
        // Two monitors: left external at negative X, primary built-in at origin.
        let monitors = [[0, 0, 1440, 900], [-1920, 0, 1920, 1080]];

        // Fully inside primary monitor.
        assert_eq!(
            dominating_monitor_index_for_frame([100, 100, 800, 600], &monitors),
            Some(0)
        );
        // Fully inside left external monitor.
        assert_eq!(
            dominating_monitor_index_for_frame([-1500, 100, 800, 600], &monitors),
            Some(1)
        );
        // Spanning boundary: 700px on left external, 100px on primary -> left external wins.
        assert_eq!(
            dominating_monitor_index_for_frame([-700, 100, 800, 600], &monitors),
            Some(1)
        );
        // Spanning boundary: 100px on left external, 700px on primary -> primary wins.
        assert_eq!(
            dominating_monitor_index_for_frame([-100, 100, 800, 600], &monitors),
            Some(0)
        );
        // Completely off-screen to the far left -> closest monitor is left external.
        assert_eq!(
            dominating_monitor_index_for_frame([-3000, 100, 800, 600], &monitors),
            Some(1)
        );
        // Completely off-screen to the far right -> closest monitor is primary.
        assert_eq!(
            dominating_monitor_index_for_frame([2500, 100, 800, 600], &monitors),
            Some(0)
        );
        assert_eq!(
            dominating_monitor_index_for_frame([0, 0, 800, 600], &[]),
            None
        );
    }

    #[test]
    fn x_display_monitor_attributes_list_dispatches_on_x11_frame_and_preserves_gnu_errors() {
        crate::test_utils::init_test_tracing();
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let _guard = MonitorSnapshotGuard::install(vec![NeomacsMonitorInfo {
            id: neomacs_display_protocol::monitor::MonitorId::new(7),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            workarea: Some([0, 24, 1920, 1056]),
            scale: 1.0,
            width_mm: 527,
            height_mm: 296,
            name: Some("DP-1".to_string()),
        }]);
        let frame_id = crate::emacs_core::window_cmds::ensure_selected_frame_id(&mut eval);
        {
            let frame = eval.frame_manager_mut().get_mut(frame_id).unwrap();
            frame.set_window_system(Some(Value::symbol("x")));
            frame.set_display_identity(crate::window::FrameDisplayIdentity::Graphical(
                GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11),
            ));
        }

        let x_val =
            builtin_x_display_monitor_attributes_list(&mut eval, &[Value::make_frame(frame_id.0)])
                .expect("X11 frame returns live monitor attributes");
        let neo_val = builtin_neomacs_display_monitor_attributes_list(
            &mut eval,
            &[Value::make_frame(frame_id.0)],
        )
        .expect("neomacs monitor attributes");
        assert!(x_val.is_cons());
        assert_eq!(
            neovm_value::value::equal_value(&x_val, &neo_val, 0),
            true,
            "X11 frame monitor attributes must match neomacs-display-monitor-attributes-list"
        );

        // Invalid non-frame designators preserve GNU check_x_display_info errors.
        match builtin_x_display_monitor_attributes_list(&mut eval, &[Value::fixnum(1)]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "wrong-type-argument");
                assert_eq!(
                    sig.data,
                    vec![Value::symbol("frame-live-p"), Value::fixnum(1)]
                );
            }
            other => panic!("expected wrong-type-argument, got {other:?}"),
        }
        match builtin_x_display_monitor_attributes_list(&mut eval, &[Value::string("x")]).kinded() {
            Err(FlowKind::Signal(sig)) => {
                assert_eq!(sig.symbol_name(), "error");
                assert_eq!(
                    sig.data[0].as_utf8_str(),
                    Some("Display x can\u{2019}t be opened")
                );
            }
            other => panic!("expected display open error, got {other:?}"),
        }
    }

    /// A Wayland frame has no known position, so both frames here are at the
    /// origin, which is on the first monitor.
    #[test]
    fn the_monitor_that_the_window_system_reports_wins_over_the_position() {
        use crate::window::DisplayFrameManagerExt;
        crate::test_utils::init_test_tracing();
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let monitor = |native, x| NeomacsMonitorInfo {
            id: MonitorId::new(native),
            x,
            y: 0,
            width: 1280,
            height: 800,
            workarea: None,
            scale: 1.0,
            width_mm: 300,
            height_mm: 200,
            name: Some(format!("M{native}")),
        };
        let _guard = MonitorSnapshotGuard::install(vec![monitor(40, 0), monitor(41, 1280)]);
        let buffer = eval.edit.buffers.create_buffer("*monitors*");
        eval.edit.buffers.set_current(buffer);
        let frames = eval.frame_manager_mut();
        let here = frames.create_frame("here", 800, 600, buffer);
        let there = frames.create_frame("there", 800, 600, buffer);
        let host = crate::test_utils::window_cmds_host::RecordingDisplayHost::new();
        host.gui_frame_monitors
            .borrow_mut()
            .push((there, MonitorId::new(41)));
        eval.set_display_host(Box::new(host));

        let monitors = builtin_neomacs_display_monitor_attributes_list(&mut eval, &[])
            .expect("monitor attributes");
        let shown: Vec<Vec<Value>> = neovm_value::value::list_to_vec(&monitors)
            .expect("list")
            .into_iter()
            .map(|monitor| {
                neovm_value::value::list_to_vec(&monitor)
                    .expect("alist")
                    .into_iter()
                    .find(|entry| entry.cons_car() == Value::symbol("frames"))
                    .and_then(|entry| neovm_value::value::list_to_vec(&entry.cons_cdr()))
                    .expect("frames")
            })
            .collect();
        assert!(shown[0].contains(&Value::make_frame(here.0)));
        assert_eq!(shown[1], vec![Value::make_frame(there.0)]);
    }

    /// A new window first says scale 1, and its real scale comes as a later
    /// event.  The monitor is known at once, and GNU's pgtk build asks it.
    #[test]
    fn a_wayland_frame_has_the_scale_of_its_monitor_before_the_scale_event() {
        use crate::emacs_core::frame::builtin_frame_scale_factor;
        use crate::window::DisplayFrameManagerExt;
        crate::test_utils::init_test_tracing();
        let mut eval =
            neovm_eval::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
        let monitor = |native, x, scale| NeomacsMonitorInfo {
            id: MonitorId::new(native),
            x,
            y: 0,
            width: 1280,
            height: 800,
            workarea: None,
            scale,
            width_mm: 300,
            height_mm: 200,
            name: Some(format!("M{native}")),
        };
        let _guard =
            MonitorSnapshotGuard::install(vec![monitor(40, 0, 1.0), monitor(41, 1280, 1.5)]);
        let buffer = eval.edit.buffers.create_buffer("*scale*");
        eval.edit.buffers.set_current(buffer);
        let frames = eval.frame_manager_mut();
        let plain = frames.create_frame("plain", 800, 600, buffer);
        let scaled = frames.create_frame("scaled", 800, 600, buffer);
        let host = crate::test_utils::window_cmds_host::RecordingDisplayHost::new();
        host.gui_frame_monitors
            .borrow_mut()
            .extend([(plain, MonitorId::new(40)), (scaled, MonitorId::new(41))]);
        eval.set_display_host(Box::new(host));
        let set_backend = |eval: &mut neovm_eval::emacs_core::eval::Context, backend| {
            for fid in [plain, scaled] {
                let frame = eval.frame_manager_mut().get_mut(fid).unwrap();
                frame.device_scale_factor = 1.0;
                frame.set_display_identity(crate::window::FrameDisplayIdentity::Graphical(
                    GraphicalDisplayIdentity::anonymous_connection(backend),
                ));
            }
        };
        let scale = |eval: &mut neovm_eval::emacs_core::eval::Context, fid: super::FrameId| {
            builtin_frame_scale_factor(eval, &[Value::make_frame(fid.0)])
                .expect("frame-scale-factor")
                .as_float()
                .expect("a float")
        };

        set_backend(&mut eval, GraphicalBackend::Wayland);
        assert_eq!(scale(&mut eval, plain), 1.0);
        assert_eq!(scale(&mut eval, scaled), 1.5);

        // Other window systems keep the scale that the window reported.
        set_backend(&mut eval, GraphicalBackend::X11);
        assert_eq!(scale(&mut eval, scaled), 1.0);
    }
}
