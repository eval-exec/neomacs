//! One resize path for the text size of a frame.
//!
//! GNU sends `set-frame-height`, `set-frame-width` and `set-frame-size` through
//! `adjust_frame_size` with inhibit 1 (`src/frame.c:826`, `:4563-4640`). A
//! caller that sets one dimension passes the frame's current text size for the
//! other, so both axes are always checked against `frame-windows-min-size` and
//! an axis whose inner size stays the same never moves a window.

use super::super::window_cmds::resize_planner::reconcile_root_window_to_bounds;
use super::super::window_cmds::with_frame_resize_host;
use super::*;
use neovm_edit::emacs_core::display_metrics::Rect;
use neovm_eval::emacs_core::eval::Context;

/// The text dimensions a caller sets. The other one keeps its current size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TextSizeChange {
    Width(RequestedTextPixels),
    Height(RequestedTextPixels),
    Both {
        width: RequestedTextPixels,
        height: RequestedTextPixels,
    },
}

/// The unit a caller gave the size in (the PIXELWISE argument).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SizeUnit {
    Cells,
    Pixels,
}

impl SizeUnit {
    pub(super) fn from_pixelwise(pixelwise: Option<&Value>) -> Self {
        if pixelwise.is_some_and(|value| value.is_truthy()) {
            Self::Pixels
        } else {
            Self::Cells
        }
    }

    /// GNU `check_frame_pixels` for a size along AXIS of the frame.
    pub(super) fn check(
        self,
        ctx: &Context,
        fid: FrameId,
        axis: implied_resize::ResizeAxis,
        size: &Value,
    ) -> Result<RequestedTextPixels, Flow> {
        let frame = live_frame(ctx.frame_manager(), fid)?;
        let cell = match axis {
            implied_resize::ResizeAxis::Horizontal => frame.char_width,
            implied_resize::ResizeAxis::Vertical => frame.char_height,
        };
        check_frame_pixels(size, self == Self::Pixels, cell)
    }
}

/// Whether the output device follows the frame (the PRETEND argument).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DeviceSize {
    Follow,
    Keep,
}

impl DeviceSize {
    pub(super) fn from_pretend(pretend: Option<&Value>) -> Self {
        if pretend.is_some_and(|value| value.is_truthy()) {
            Self::Keep
        } else {
            Self::Follow
        }
    }
}

/// What a frame is drawn on, which decides who lays its windows out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResizeTarget {
    /// The window system answers with the size it granted.
    WindowSystem,
    /// A child frame on a terminal.
    TtyChild,
    /// A top-level frame shown on a terminal.
    TtyTopLevel,
    /// The initial frame of a batch session. GNU queues a delayed 80x25 size
    /// for it that never drains without redisplay, so `frame-width` and
    /// `frame-height` keep reporting that while the windows are laid out to
    /// the requested text size.
    Undisplayed,
}

impl ResizeTarget {
    fn of(frame: &crate::window::Frame) -> Self {
        if frame_uses_window_system_pixels(frame) {
            Self::WindowSystem
        } else if frame.parent_frame.as_frame_id().is_some() {
            Self::TtyChild
        } else if frame.displays_chrome {
            Self::TtyTopLevel
        } else {
            Self::Undisplayed
        }
    }
}

/// A text size in pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TextPixels {
    width: u32,
    height: u32,
}

impl TextPixels {
    /// GNU `FRAME_TEXT_WIDTH` and `FRAME_TEXT_HEIGHT`.
    fn current(frame: &crate::window::Frame) -> Self {
        let cells = |cells: i64, cell: f32| {
            let pixels = cells.max(1).saturating_mul(cell.max(1.0).round() as i64);
            pixels.min(i64::from(i32::MAX)) as u32
        };
        match ResizeTarget::of(frame) {
            ResizeTarget::WindowSystem => Self {
                width: frame_text_width_pixels(frame),
                height: frame_text_height_pixels(frame),
            },
            ResizeTarget::TtyTopLevel => Self {
                width: frame.width,
                height: cells(frame_realized_lines(frame), frame.char_height),
            },
            ResizeTarget::TtyChild | ResizeTarget::Undisplayed => Self {
                width: cells(frame_total_cols(frame), frame.char_width),
                height: cells(frame_text_lines(frame), frame.char_height),
            },
        }
    }

    /// The whole columns and lines that fit.
    fn cells(self, frame: &crate::window::Frame) -> (i64, i64) {
        let whole = |pixels: u32, cell: f32| (pixels as f32 / cell.max(1.0)).floor().max(1.0);
        (
            whole(self.width, frame.char_width) as i64,
            whole(self.height, frame.char_height) as i64,
        )
    }
}

fn live_frame(frames: &FrameManager, fid: FrameId) -> Result<&crate::window::Frame, Flow> {
    frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))
}

fn live_frame_mut(
    frames: &mut FrameManager,
    fid: FrameId,
) -> Result<&mut crate::window::Frame, Flow> {
    frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))
}

/// Give FID the text size CHANGE asks for, no smaller than its windows allow.
pub(super) fn adjust_frame_size(
    ctx: &mut Context,
    fid: FrameId,
    change: TextSizeChange,
    unit: SizeUnit,
    device: DeviceSize,
) -> Result<(), Flow> {
    let (current, old_root_bounds) = {
        let frame = live_frame(ctx.frame_manager(), fid)?;
        (TextPixels::current(frame), *frame.root_window().bounds())
    };
    let keep = |pixels: u32| RequestedTextPixels(i32::try_from(pixels).unwrap_or(i32::MAX));
    let (width, height) = match change {
        TextSizeChange::Width(width) => (width, keep(current.height)),
        TextSizeChange::Height(height) => (keep(current.width), height),
        TextSizeChange::Both { width, height } => (width, height),
    };
    let text = TextPixels {
        width: clamp_requested_text_width_pixels(ctx, fid, width)?,
        height: clamp_requested_text_height_pixels(ctx, fid, height)?,
    };
    let (target, (cols, text_lines)) = {
        let frame = live_frame(ctx.frame_manager(), fid)?;
        (ResizeTarget::of(frame), text.cells(frame))
    };
    tracing::debug!(
        "adjust-frame-size: fid={fid:?} target={target:?} change={change:?} text={text:?}"
    );
    match target {
        ResizeTarget::WindowSystem => {
            resize_window_system_frame(ctx, fid, change, unit, device, current, text)?;
        }
        ResizeTarget::TtyChild => {
            set_frame_text_size(
                live_frame_mut(ctx.frame_manager_mut(), fid)?,
                cols,
                text_lines,
            );
        }
        ResizeTarget::TtyTopLevel => {
            resize_live_top_level_tty_frame(ctx, fid, cols, text_lines, device)?;
        }
        ResizeTarget::Undisplayed => {
            resize_undisplayed_frame_windows(ctx, fid, cols, text_lines)?;
            let frame = live_frame_mut(ctx.frame_manager_mut(), fid)?;
            sync_batch_non_window_frame_totals(frame, cols, text_lines);
        }
    }
    if ctx
        .frame_manager()
        .get(fid)
        .is_some_and(|frame| *frame.root_window().bounds() != old_root_bounds)
    {
        adjust_frame_glyph_matrices(ctx, fid);
        ctx.gnu_mark_frame_redisplay(fid);
        ctx.gnu_mark_frame_window_change(fid);
        // A child frame's new size reaches the compositor only through the
        // PARENT's published display state, and a parent's redisplay
        // signature does not carry a child's geometry: under the legacy
        // policy the resize would be skipped and the child would keep its
        // old size on screen (the animation fixture's 12s resize never
        // reached the render thread).  Bump the generation as a move does.
        ctx.invalidate_redisplay();
    }
    Ok(())
}

/// Ask the window system for TEXT, or apply it here when no window answers.
fn resize_window_system_frame(
    ctx: &mut Context,
    fid: FrameId,
    change: TextSizeChange,
    unit: SizeUnit,
    device: DeviceSize,
    current: TextPixels,
    text: TextPixels,
) -> Result<(), Flow> {
    // A width change keeps the outer height, tool bar included, as it is.
    let include_tool_bar = match change {
        TextSizeChange::Width(_) => true,
        TextSizeChange::Height(_) | TextSizeChange::Both { .. } => {
            explicit_outer_includes_tool_bar(ctx, fid)?
        }
    };
    if !ctx.has_frame_host_route() || device == DeviceSize::Keep {
        return with_frame_resize_host(ctx, |frames, buffers, host| {
            request_live_gui_frame_resize(
                frames,
                buffers,
                host,
                fid,
                text.width,
                text.height,
                device == DeviceSize::Keep,
                include_tool_bar,
            )
        });
    }
    let request = {
        let frame = live_frame(ctx.frame_manager(), fid)?;
        let covering = |pixels: u32, cell: f32| (pixels as f32 / cell.max(1.0)).ceil().max(1.0);
        let exact = FrameResizeRequest::TextPixels {
            width: text.width,
            height: text.height,
        };
        match (change, unit) {
            (TextSizeChange::Width(_), _) if text.height == current.height => {
                FrameResizeRequest::TextWidth(text.width)
            }
            (TextSizeChange::Width(_), _) | (_, SizeUnit::Pixels) => exact,
            (TextSizeChange::Height(_), SizeUnit::Cells) if text.width == current.width => {
                FrameResizeRequest::Cells {
                    cols: frame_total_cols(frame),
                    total_lines: covering(text.height, frame.char_height) as i64,
                }
            }
            (TextSizeChange::Height(_) | TextSizeChange::Both { .. }, SizeUnit::Cells) => {
                FrameResizeRequest::Cells {
                    cols: covering(text.width, frame.char_width) as i64,
                    total_lines: covering(text.height, frame.char_height) as i64,
                }
            }
        }
    };
    let sent_deadline = sent_resize_deadline(ctx)?;
    ctx.sync_pending_resize_events();
    with_frame_resize_host(ctx, |frames, buffers, host| {
        request_live_gui_frame_resize_and_keep_pending(
            frames,
            buffers,
            host,
            fid,
            request,
            include_tool_bar,
            sent_deadline,
        )
    })?;
    wait_for_live_gui_resize_after_request(ctx, fid)
}

/// GNU `resize_frame_windows` (`src/window.c:5046`) for both axes: lay the
/// windows of a frame that no terminal shows out to COLS by TEXT_LINES.
///
/// TEXT_LINES includes the minibuffer and excludes the top margin. When the
/// height changes, GNU gives a minibuffer that had grown its single line back.
/// When it does not, neither the root nor the minibuffer moves.
fn resize_undisplayed_frame_windows(
    ctx: &mut Context,
    fid: FrameId,
    cols: i64,
    text_lines: i64,
) -> Result<(), Flow> {
    let (target, minibuffer_height) = {
        let frame = live_frame(ctx.frame_manager(), fid)?;
        let (cell_width, cell_height) = (frame.char_width.max(1.0), frame.char_height.max(1.0));
        let root = *frame.root_window().bounds();
        let (old_minibuffer, one_line) = frame
            .minibuffer_leaf
            .as_ref()
            .map_or((0.0, 0.0), |mini| (mini.bounds().height, cell_height));
        let top = frame.frame_top_margin() as f32 * cell_height;
        let inner_height = text_lines.max(1) as f32 * cell_height;
        let width = cols.max(1) as f32 * cell_width;
        if inner_height == root.height + old_minibuffer && root.y == top {
            (Rect::new(0.0, root.y, width, root.height), old_minibuffer)
        } else {
            let root_height = (inner_height - one_line).max(cell_height);
            (Rect::new(0.0, top, width, root_height), one_line)
        }
    };
    let planned = reconcile_root_window_to_bounds(ctx, fid, target)?;
    let frame = live_frame_mut(ctx.frame_manager_mut(), fid)?;
    if let Some(minibuffer) = frame.minibuffer_leaf.as_mut() {
        let mut bounds = *minibuffer.bounds();
        bounds.height = minibuffer_height;
        minibuffer.set_bounds(bounds);
    }
    if planned {
        frame.clear_pending_delayed_size_change();
        frame.reposition_minibuffer_below_root();
        frame.sync_minibuffer_top_line_after_root_resize();
    } else {
        frame.set_window_layout_root_bounds(target);
    }
    Ok(())
}

/// Resize a live displayed top-level TTY frame (GNU `adjust_frame_size`,
/// `src/frame.c:1045-1101`).
///
/// Updates native frame dimensions (`FRAME_PIXEL_WIDTH`/`HEIGHT`,
/// `FRAME_TOTAL_COLS`/`LINES`, `FRAME_COLS`/`LINES`) and the window tree.
/// With [`DeviceSize::Follow`], also updates `frame.tty_device_size` (GNU
/// `FrameCols(tty)`/`FrameRows(tty)`, `src/frame.c:1053,1088`) on the axis
/// or axes that changed; [`DeviceSize::Keep`] preserves the TTY output device
/// dimensions.
fn resize_live_top_level_tty_frame(
    ctx: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    cols: i64,
    text_lines: i64,
    device: DeviceSize,
) -> Result<(), Flow> {
    let (frames, buffers) = ctx.frame_manager_and_buffer_view_mut();
    let frame = frames
        .get_mut(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    let char_w = frame.char_width.max(1.0).round() as u32;
    let char_h = frame.char_height.max(1.0).round() as u32;
    let top_margin = frame.frame_top_margin();
    let new_native_width = (cols.max(1) as u32).saturating_mul(char_w).max(1);
    let new_native_height = ((text_lines.max(1).saturating_add(top_margin)) as u32)
        .saturating_mul(char_h)
        .max(1);
    let old_width = frame.width;
    let old_height = frame.height;
    let prev_tty_device_size = frame.tty_device_size;
    frame.resize_pixelwise_with_buffer_constraints(&buffers, new_native_width, new_native_height);
    if device == DeviceSize::Keep {
        frame.tty_device_size = prev_tty_device_size;
    } else {
        let mut device = prev_tty_device_size.unwrap_or(crate::window::TtyDeviceSize {
            cols: old_width,
            rows: old_height,
        });
        if new_native_width != old_width {
            device.cols = new_native_width;
        }
        if new_native_height != old_height {
            device.rows = new_native_height;
        }
        frame.tty_device_size = Some(device);
    }
    Ok(())
}

/// GNU `adjust_frame_size` (`src/frame.c:860-861, 910-914`): clamp requested
/// signed text width against `frame-windows-min-size` horizontally.
fn clamp_requested_text_width_pixels(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    requested: RequestedTextPixels,
) -> Result<u32, Flow> {
    let min_inner_w = i64::from(super::super::font::frame_minimum_inner_pixels(
        eval,
        fid,
        implied_resize::ResizeAxis::Horizontal,
    )?);
    let frames = eval.frame_manager();
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame_uses_window_system_pixels(frame) {
        let ibw = frame.internal_border_width().max(0);
        let non_text_w = i64::from(frame_non_text_total_width_pixels_in_state(&frames, fid));
        let new_native_w = (i64::from(requested.0) + non_text_w).max(min_inner_w + 2 * ibw);
        Ok((new_native_w - non_text_w).max(0) as u32)
    } else {
        Ok(i64::from(requested.0).max(min_inner_w).max(1) as u32)
    }
}

/// GNU `adjust_frame_size` (`src/frame.c:862-863, 919-926`): clamp requested
/// signed text height against `frame-windows-min-size` vertically.
fn clamp_requested_text_height_pixels(
    eval: &mut neovm_eval::emacs_core::eval::Context,
    fid: FrameId,
    requested: RequestedTextPixels,
) -> Result<u32, Flow> {
    let min_inner_h = i64::from(super::super::font::frame_minimum_inner_pixels(
        eval,
        fid,
        implied_resize::ResizeAxis::Vertical,
    )?);
    let frames = eval.frame_manager();
    let frame = frames
        .get(fid)
        .ok_or_else(|| signal("error", vec![Value::string("Frame not found")]))?;
    if frame_uses_window_system_pixels(frame) {
        let bottom_divider = frame.effective_divider_width(FrameDivider::Bottom).max(0);
        Ok(i64::from(requested.0)
            .max(min_inner_h - bottom_divider)
            .max(0) as u32)
    } else {
        Ok(i64::from(requested.0).max(min_inner_h).max(1) as u32)
    }
}

/// Update native/text geometry totals on a non-displayed (`--batch`) frame
/// after `adjust_frame_size` (`src/frame.c:1094-1101`): keeps delayed logical
/// `width`/`height` frame parameters intact while `frame-pixel-width`,
/// `frame-pixel-height`, `frame-text-width`, `frame-text-height`,
/// `frame-total-cols`, and `frame-total-lines` reflect the clamped text size
/// plus `FRAME_MARGIN_HEIGHT`.
fn sync_batch_non_window_frame_totals(
    frame: &mut crate::window::Frame,
    cols: i64,
    text_lines: i64,
) {
    let cols = cols.max(1);
    let text_lines = text_lines.max(1);
    let pixels = |cells: i64, cell: f32| (cells as f32 * cell.max(1.0)).round() as u32;
    frame.undisplayed_text_size = Some(crate::window::UndisplayedTextSize {
        width: pixels(cols, frame.char_width),
        height: pixels(text_lines, frame.char_height),
    });
    let total_lines = text_lines
        .saturating_add(frame.frame_top_margin())
        .min(i64::from(u32::MAX));
    frame.set_parameter(Value::symbol(FRAME_TOTAL_COLS_PARAM), Value::fixnum(cols));
    frame.set_parameter(
        Value::symbol(FRAME_TOTAL_LINES_PARAM),
        Value::fixnum(total_lines),
    );
    frame.set_parameter(
        Value::symbol(FRAME_TEXT_LINES_PARAM),
        Value::fixnum(text_lines),
    );
}
