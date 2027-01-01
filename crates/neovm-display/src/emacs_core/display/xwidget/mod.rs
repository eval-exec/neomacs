//! GNU-shaped xwidget model and view runtime.
//!
//! GNU Emacs stores xwidgets as `PVEC_XWIDGET` pseudovectors and xwidget views
//! as `PVEC_XWIDGET_VIEW` pseudovectors.  This module owns the evaluator-side
//! lists and builtins for that object model; native frontend/embedder state is
//! intentionally kept out of the Lisp heap objects.

#[cfg(feature = "xwidgets")]
mod subrs;
#[cfg(all(feature = "xwidgets", any(test, feature = "test-support")))]
#[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
pub(crate) use subrs::SUBRS;
#[cfg(feature = "xwidgets")]
#[doc(hidden)]
pub use subrs::register_subrs;

use crate::emacs_core::display_host::XwidgetScriptRequestId;
use neomacs_display_protocol::WebViewId;
#[cfg(feature = "xwidgets")]
use neovm_eval::emacs_core::builtins::{
    builtin_get_buffer, builtin_get_buffer_create, expect_wholenump,
};
use neovm_eval::emacs_core::eval::Context;
#[cfg(feature = "xwidgets")]
use neovm_eval::emacs_core::eval::VariableStore;
use neovm_eval::emacs_core::eval::keyboard::{
    FrontendLoadPhase, FrontendWebValue, FrontendWebViewEvent,
};
#[cfg(feature = "xwidgets")]
use neovm_eval::emacs_core::eval::xwidget_host::{
    WebkitHistoryNav, XwidgetFindAction, XwidgetHostRequest, XwidgetSyntheticKey, XwidgetZoomDelta,
};
use neovm_value::error::Flow;
#[cfg(feature = "xwidgets")]
use neovm_value::error::LispCondition;
#[cfg(feature = "xwidgets")]
use neovm_value::error::expect_args_range;
#[cfg(feature = "xwidgets")]
use neovm_value::error::{EvalResult, signal};
#[cfg(feature = "xwidgets")]
use neovm_value::heap_types::LispString;
#[cfg(feature = "xwidgets")]
use neovm_value::list_scan::collect_proper_list_items;
use neovm_value::value::Value;
#[cfg(feature = "xwidgets")]
use neovm_value::value::eq_value;
#[cfg(feature = "xwidgets")]
use strum::IntoStaticStr;

#[cfg(feature = "xwidgets")]
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum XwidgetType {
    Webkit,
}

#[cfg(feature = "xwidgets")]
impl XwidgetType {
    fn is_lisp_value(self, value: Value) -> bool {
        value == self.value()
    }

    fn value(self) -> Value {
        Value::symbol(self.name())
    }

    fn name(self) -> &'static str {
        self.into()
    }
}

pub(crate) enum XwidgetFrontendEffect {
    None,
    Redisplay,
    InvokeScriptCallback {
        function: Value,
        argument: Value,
    },
    /// Store a GNU `xwidget-event` input event -- what
    /// `store_xwidget_event_string` (src/xwidget.c:2284-2296) does with
    /// `kbd_buffer_store_event`, and what `special-event-map`'s
    /// `xwidget-event-handler` in lisp/xwidget.el then dispatches.
    QueueXwidgetEvent {
        event: Value,
        redisplay: bool,
    },
}

impl XwidgetFrontendEffect {
    pub(crate) const fn redisplay_needed(&self) -> bool {
        match self {
            Self::None => false,
            Self::Redisplay | Self::InvokeScriptCallback { .. } => true,
            Self::QueueXwidgetEvent { redisplay, .. } => *redisplay,
        }
    }
}

pub(crate) use neovm_eval::emacs_core::eval::data::xwidget::XwidgetState;

/// Display-side xwidget behaviour: interpreting frontend events binds the
/// keyboard's `FrontendWebViewEvent`/`FrontendLoadPhase` vocabulary, so it
/// stays above the evaluator and drives the moved state (N17 extension shape).
pub(crate) trait XwidgetStateHost {
    fn apply_frontend_event(&mut self, event: &FrontendWebViewEvent) -> XwidgetFrontendEffect;
}

impl XwidgetStateHost for XwidgetState {
    fn apply_frontend_event(&mut self, event: &FrontendWebViewEvent) -> XwidgetFrontendEffect {
        match event {
            FrontendWebViewEvent::Ready { id, generation } => {
                let state = self.webkit_state.entry(*id).or_default();
                if *generation >= state.generation {
                    state.generation = *generation;
                }
                XwidgetFrontendEffect::None
            }
            FrontendWebViewEvent::TitleChanged {
                id,
                generation,
                title,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                self.set_webkit_title(*id, title.clone());
                XwidgetFrontendEffect::Redisplay
            }
            FrontendWebViewEvent::UriChanged {
                id,
                generation,
                uri,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                self.set_webkit_uri(*id, uri.clone());
                XwidgetFrontendEffect::Redisplay
            }
            FrontendWebViewEvent::LoadProgressChanged {
                id,
                generation,
                progress,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                self.set_webkit_load_progress(*id, progress.clamp(0.0, 1.0));
                XwidgetFrontendEffect::Redisplay
            }
            FrontendWebViewEvent::LoadFinished { id, generation, .. }
                if self
                    .webkit_state
                    .get(id)
                    .is_some_and(|state| state.generation == *generation) =>
            {
                self.set_webkit_load_progress(*id, 1.0);
                XwidgetFrontendEffect::Redisplay
            }
            FrontendWebViewEvent::LoadChanged {
                id,
                generation,
                phase,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                // GNU's callback only stores the event; the progress GNU
                // would read at "load-finished" is 1.0, and the frontend's
                // own measurement arrives separately.
                let finished = *phase == FrontendLoadPhase::Finished;
                if finished {
                    self.set_webkit_load_progress(*id, 1.0);
                }
                match xwidget_event(self, *id, "load-changed", &[phase.gnu_name()]) {
                    Some(event) => XwidgetFrontendEffect::QueueXwidgetEvent {
                        event,
                        redisplay: finished,
                    },
                    None => XwidgetFrontendEffect::None,
                }
            }
            FrontendWebViewEvent::DownloadRequested {
                id,
                generation,
                uri,
                mime_type,
                file_name,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                let strings = [uri.as_str(), mime_type, file_name];
                match xwidget_event(self, *id, "download-callback", &strings) {
                    Some(event) => XwidgetFrontendEffect::QueueXwidgetEvent {
                        event,
                        redisplay: false,
                    },
                    None => XwidgetFrontendEffect::None,
                }
            }
            FrontendWebViewEvent::ScriptFinished {
                view,
                generation,
                request,
                result,
            } if self
                .webkit_state
                .get(view)
                .is_some_and(|state| state.generation == *generation) =>
            {
                let request = XwidgetScriptRequestId::new(*request);
                let Some(callback) = self.script_callbacks.get(&request) else {
                    return XwidgetFrontendEffect::None;
                };
                if callback.view != *view {
                    return XwidgetFrontendEffect::None;
                }
                let callback = self
                    .script_callbacks
                    .remove(&request)
                    .expect("the pending script callback was checked");
                match result {
                    Ok(value) => XwidgetFrontendEffect::InvokeScriptCallback {
                        function: callback.function,
                        argument: frontend_web_value_to_lisp(value),
                    },
                    // GNU frees the saved callback and does not invoke FUN
                    // when WebKit reports a JavaScript error.
                    Err(_) => XwidgetFrontendEffect::None,
                }
            }
            FrontendWebViewEvent::Failed { id, generation, .. }
            | FrontendWebViewEvent::Closed { id, generation }
            | FrontendWebViewEvent::ProcessFailed { id, generation, .. }
                if self
                    .webkit_state
                    .get(id)
                    .is_some_and(|state| state.generation == *generation) =>
            {
                self.script_callbacks
                    .retain(|_, callback| callback.view != *id);
                XwidgetFrontendEffect::None
            }
            FrontendWebViewEvent::HistoryChanged {
                id,
                generation,
                history,
            } if self
                .webkit_state
                .get(id)
                .is_some_and(|state| state.generation == *generation) =>
            {
                self.set_webkit_history(*id, history.clone());
                XwidgetFrontendEffect::None
            }
            FrontendWebViewEvent::Failed { .. }
            | FrontendWebViewEvent::FrameDropped { .. }
            | FrontendWebViewEvent::Closed { .. }
            | FrontendWebViewEvent::ProcessFailed { .. }
            | FrontendWebViewEvent::TitleChanged { .. }
            | FrontendWebViewEvent::UriChanged { .. }
            | FrontendWebViewEvent::LoadProgressChanged { .. }
            | FrontendWebViewEvent::LoadChanged { .. }
            | FrontendWebViewEvent::LoadFinished { .. }
            | FrontendWebViewEvent::DownloadRequested { .. }
            | FrontendWebViewEvent::ScriptFinished { .. }
            | FrontendWebViewEvent::FocusChanged { .. }
            | FrontendWebViewEvent::HistoryChanged { .. } => XwidgetFrontendEffect::None,
        }
    }
}

/// GNU's `(xwidget-event KIND XWIDGET STRING...)`, as
/// `store_xwidget_event_string` and `store_xwidget_download_callback_event`
/// make it (src/xwidget.c:2278-2315).
fn xwidget_event(
    state: &XwidgetState,
    id: WebViewId,
    kind: &'static str,
    strings: &[&str],
) -> Option<Value> {
    let mut event = vec![
        Value::symbol("xwidget-event"),
        Value::symbol(kind),
        state.xwidget_for_webview(id)?,
    ];
    event.extend(strings.iter().map(|string| Value::string(*string)));
    Some(Value::list(event))
}

fn frontend_web_value_to_lisp(value: &FrontendWebValue) -> Value {
    match value {
        FrontendWebValue::Null => Value::NIL,
        FrontendWebValue::Bool(value) => Value::bool_val(*value),
        FrontendWebValue::Number(value) => Value::make_float(*value),
        FrontendWebValue::String(value) => Value::string(value),
        FrontendWebValue::Array(values) => {
            Value::vector(values.iter().map(frontend_web_value_to_lisp).collect())
        }
        // GNU's JavaScriptCore conversion represents an object as a vector of
        // (string . value) pairs. BTreeMap preserves deterministic key order.
        FrontendWebValue::Object(values) => Value::vector(
            values
                .iter()
                .map(|(key, value)| {
                    Value::cons(Value::string(key), frontend_web_value_to_lisp(value))
                })
                .collect(),
        ),
    }
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait XwidgetContextExt {
    fn apply_xwidget_frontend_event(&mut self, event: &FrontendWebViewEvent) -> Result<bool, Flow>;
}

impl XwidgetContextExt for Context {
    fn apply_xwidget_frontend_event(&mut self, event: &FrontendWebViewEvent) -> Result<bool, Flow> {
        let effect = self.xwidgets_mut().apply_frontend_event(event);
        let redisplay = effect.redisplay_needed();
        match effect {
            XwidgetFrontendEffect::InvokeScriptCallback { function, argument } => {
                self.funcall_general(function, vec![argument])?;
            }
            XwidgetFrontendEffect::QueueXwidgetEvent { event, .. } => {
                self.queue_special_event(event);
            }
            XwidgetFrontendEffect::None | XwidgetFrontendEffect::Redisplay => {}
        }
        Ok(redisplay)
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.

#[cfg(feature = "xwidgets")]
use subr_impls::*;

#[cfg(feature = "xwidgets")]
mod subr_impls {
    use super::*;

    pub(super) fn delq_from_list(list: Value, target: Value) -> Value {
        let items = collect_proper_list_items(list).expect("xwidget internal list must be proper");
        Value::list(
            items
                .into_iter()
                .filter(|item| !eq_value(item, &target))
                .collect(),
        )
    }

    pub(super) fn expect_xwidget(value: Value) -> Result<Value, Flow> {
        if value.is_xwidget() {
            Ok(value)
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("xwidgetp"), value],
            ))
        }
    }

    pub(super) fn expect_live_xwidget(value: Value) -> Result<Value, Flow> {
        if value
            .as_xwidget()
            .is_some_and(|xwidget| !xwidget.buffer.is_nil())
        {
            Ok(value)
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("xwidget-live-p"), value],
            ))
        }
    }

    pub(super) fn expect_live_webkit_xwidget(value: Value) -> Result<Value, Flow> {
        let value = expect_live_xwidget(value)?;
        let xwidget = value.as_xwidget().unwrap();
        if XwidgetType::Webkit.is_lisp_value(xwidget.type_) {
            Ok(value)
        } else {
            Err(signal("error", vec![Value::string("Not a WebKit widget")]))
        }
    }

    pub(super) fn expect_xwidget_view(value: Value) -> Result<Value, Flow> {
        if value.is_xwidget_view() {
            Ok(value)
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("xwidget-view-p"), value],
            ))
        }
    }

    pub(super) fn expect_buffer(value: Value) -> Result<Value, Flow> {
        if value.is_buffer() {
            Ok(value)
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("bufferp"), value],
            ))
        }
    }

    pub(super) fn expect_symbol(value: Value) -> Result<Value, Flow> {
        if value.is_bare_symbol() {
            Ok(value)
        } else {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("symbolp"), value],
            ))
        }
    }

    pub(super) fn expect_string(value: Value) -> Result<LispString, Flow> {
        value.as_lisp_string().cloned().ok_or_else(|| {
            signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("stringp"), value],
            )
        })
    }

    pub(super) fn expect_i32_wholenump(value: Value) -> Result<i32, Flow> {
        let n = expect_wholenump(&value)?;
        i32::try_from(n).map_err(|_| {
            signal(
                LispCondition::ArgsOutOfRange,
                vec![value, Value::fixnum(0), Value::fixnum(i32::MAX as i64)],
            )
        })
    }

    pub(super) fn ensure_proper_list(value: Value) -> Result<(), Flow> {
        collect_proper_list_items(value).map(|_| ())
    }

    pub(super) fn current_buffer_value(eval: &Context) -> EvalResult {
        let id = eval
            .edit
            .buffers
            .current_buffer_id()
            .ok_or_else(|| signal("error", vec![Value::string("No current buffer")]))?;
        Ok(Value::make_buffer(id))
    }

    pub(super) fn xwidget_live_p_value(value: Value) -> bool {
        value
            .as_xwidget()
            .is_some_and(|xwidget| !xwidget.buffer.is_nil())
    }

    pub(super) fn create(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("make-xwidget", &args, 4, 7)?;
        let type_ = expect_symbol(args[0])?;
        if !XwidgetType::Webkit.is_lisp_value(type_) {
            return Err(signal("error", vec![Value::string("Bad xwidget type")]));
        }
        eval.require_value(Value::symbol("xwidget"), None, None)?;
        let title = args[1];
        let width = expect_i32_wholenump(args[2])?;
        let height = expect_i32_wholenump(args[3])?;
        let buffer_arg = args.get(5).copied().unwrap_or(Value::NIL);
        let buffer = if buffer_arg.is_nil() {
            current_buffer_value(eval)?
        } else {
            builtin_get_buffer_create(eval, &[buffer_arg, Value::NIL])?
        };
        let (xwidget_id, webview_id) = eval.xwidgets_mut().next_ids();
        let xwidget = Value::make_xwidget(
            type_,
            title,
            buffer,
            width,
            height,
            xwidget_id.get(),
            webview_id,
        );
        eval.routed_host_hop(&xwidget, |eval| {
            eval.xwidget_host(
                neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostRequest::CreateWebkit {
                    id: webview_id.get(),
                    width: width.max(1) as u32,
                    height: height.max(1) as u32,
                },
            )
        })?;
        eval.xwidgets_mut().ensure_webkit_state(webview_id);
        eval.xwidgets_mut().internal_xwidget_list =
            Value::cons(xwidget, eval.xwidgets_mut().internal_xwidget_list);
        // SAFETY: publish only stores xwidget-list value cells; host callbacks run
        // outside this noncalling phase, which cannot change canonical dispatch.
        let (xwidgets, owner, obarray) = unsafe { eval.xwidgets_owner_and_obarray_view_mut() };
        unsafe {
            obarray.with_legacy_value_write(|obarray| {
                let mut vars = VariableStore::new(obarray, Some(owner));
                xwidgets.publish(&mut vars)
            });
        }
        Ok(xwidget)
    }

    pub(super) fn is_xwidget(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidgetp", &args, 1, 1)?;
        Ok(Value::bool_val(args[0].is_xwidget()))
    }

    pub(super) fn is_view(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-view-p", &args, 1, 1)?;
        Ok(Value::bool_val(args[0].is_xwidget_view()))
    }

    pub(super) fn is_live(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-live-p", &args, 1, 1)?;
        Ok(Value::bool_val(xwidget_live_p_value(args[0])))
    }

    pub(super) fn info(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-info", &args, 1, 1)?;
        let value = expect_live_xwidget(args[0])?;
        let xwidget = value.as_xwidget().unwrap();
        Ok(Value::vector(vec![
            xwidget.type_,
            xwidget.title,
            Value::fixnum(xwidget.width as i64),
            Value::fixnum(xwidget.height as i64),
        ]))
    }

    pub(super) fn view_info(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-view-info", &args, 1, 1)?;
        let value = expect_xwidget_view(args[0])?;
        let view = value.as_xwidget_view().unwrap();
        Ok(Value::vector(vec![
            Value::fixnum(view.x as i64),
            Value::fixnum(view.y as i64),
            Value::fixnum(view.clip_right as i64),
            Value::fixnum(view.clip_bottom as i64),
            Value::fixnum(view.clip_top as i64),
            Value::fixnum(view.clip_left as i64),
        ]))
    }

    pub(super) fn view_model(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-view-model", &args, 1, 1)?;
        let value = expect_xwidget_view(args[0])?;
        Ok(value.as_xwidget_view().unwrap().model)
    }

    pub(super) fn view_window(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-view-window", &args, 1, 1)?;
        let value = expect_xwidget_view(args[0])?;
        Ok(value.as_xwidget_view().unwrap().window)
    }

    pub(super) fn lookup_view(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-view-lookup", &args, 1, 2)?;
        let model = expect_live_xwidget(args[0])?;
        let window = match args.get(1).copied().filter(|window| !window.is_nil()) {
            None => Value::make_window(super::super::window_cmds::selected_window_id(eval)?.0),
            Some(window) if window.is_window() => window,
            Some(window) => {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("windowp"), window],
                ));
            }
        };
        let items = collect_proper_list_items(eval.xwidgets().internal_xwidget_view_list)?;
        for view_value in items {
            let Some(view) = view_value.as_xwidget_view() else {
                continue;
            };
            if eq_value(&view.model, &model) && eq_value(&view.window, &window) {
                return Ok(view_value);
            }
        }
        Ok(Value::NIL)
    }

    pub(super) fn delete_view(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("delete-xwidget-view", &args, 1, 1)?;
        let value = expect_xwidget_view(args[0])?;
        eval.xwidgets_mut().internal_xwidget_view_list =
            delq_from_list(eval.xwidgets_mut().internal_xwidget_view_list, value);
        // SAFETY: publish only stores xwidget-list value cells; host callbacks run
        // outside this noncalling phase, which cannot change canonical dispatch.
        let (xwidgets, owner, obarray) = unsafe { eval.xwidgets_owner_and_obarray_view_mut() };
        unsafe {
            obarray.with_legacy_value_write(|obarray| {
                let mut vars = VariableStore::new(obarray, Some(owner));
                xwidgets.publish(&mut vars)
            });
        }
        Ok(Value::NIL)
    }

    pub(super) fn plist(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-plist", &args, 1, 1)?;
        let value = expect_live_xwidget(args[0])?;
        Ok(value.as_xwidget().unwrap().plist)
    }

    pub(super) fn set_plist(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("set-xwidget-plist", &args, 2, 2)?;
        let value = expect_live_xwidget(args[0])?;
        let plist = args[1];
        ensure_proper_list(plist)?;
        value.with_xwidget_mut(|xwidget| {
            xwidget.plist = plist;
        });
        Ok(plist)
    }

    pub(super) fn buffer(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-buffer", &args, 1, 1)?;
        let value = expect_xwidget(args[0])?;
        Ok(value.as_xwidget().unwrap().buffer)
    }

    pub(super) fn set_buffer(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("set-xwidget-buffer", &args, 2, 2)?;
        let value = expect_live_xwidget(args[0])?;
        let buffer = expect_buffer(args[1])?;
        value.with_xwidget_mut(|xwidget| {
            xwidget.buffer = buffer;
        });
        Ok(Value::NIL)
    }

    pub(super) fn query_on_exit(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-query-on-exit-flag", &args, 1, 1)?;
        let value = expect_live_xwidget(args[0])?;
        Ok(Value::bool_val(
            !value.as_xwidget().unwrap().kill_without_query,
        ))
    }

    pub(super) fn set_query_on_exit(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("set-xwidget-query-on-exit-flag", &args, 2, 2)?;
        let value = expect_live_xwidget(args[0])?;
        let flag = args[1];
        value.with_xwidget_mut(|xwidget| {
            xwidget.kill_without_query = flag.is_nil();
        });
        Ok(flag)
    }

    pub(super) fn buffer_xwidgets(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("get-buffer-xwidgets", &args, 1, 1)?;
        if args[0].is_nil() {
            return Ok(Value::NIL);
        }
        let buffer = builtin_get_buffer(&mut eval.edit.buffers, &[args[0]])?;
        if buffer.is_nil() {
            return Ok(Value::NIL);
        }
        let items = collect_proper_list_items(eval.xwidgets().internal_xwidget_list)?;
        let mut result = Value::NIL;
        for value in items {
            let Some(xwidget) = value.as_xwidget() else {
                continue;
            };
            if eq_value(&xwidget.buffer, &buffer) {
                result = Value::cons(value, result);
            }
        }
        Ok(result)
    }

    pub(super) fn kill(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("kill-xwidget", &args, 1, 1)?;
        let value = expect_live_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidgets_mut().internal_xwidget_list =
            delq_from_list(eval.xwidgets_mut().internal_xwidget_list, value);
        // SAFETY: publish only stores xwidget-list value cells; host callbacks run
        // outside this noncalling phase, which cannot change canonical dispatch.
        let (xwidgets, owner, obarray) = unsafe { eval.xwidgets_owner_and_obarray_view_mut() };
        unsafe {
            obarray.with_legacy_value_write(|obarray| {
                let mut vars = VariableStore::new(obarray, Some(owner));
                xwidgets.publish(&mut vars)
            });
        }
        eval.routed_host_hop(&value, |eval| {
            eval.xwidget_host(
                neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostRequest::DestroyWebkit {
                    id: id.get(),
                },
            )
        })?;
        eval.xwidgets_mut().remove_webkit_state(id);
        value.with_xwidget_mut(|xwidget| {
            xwidget.buffer = Value::NIL;
        });
        Ok(Value::NIL)
    }

    pub(super) fn resize(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-resize", &args, 3, 3)?;
        let value = expect_live_xwidget(args[0])?;
        let width = expect_i32_wholenump(args[1])?;
        let height = expect_i32_wholenump(args[2])?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.routed_host_hop(&value, |eval| {
            eval.xwidget_host(
                neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostRequest::ResizeWebkit {
                    id: id.get(),
                    width: width.max(1) as u32,
                    height: height.max(1) as u32,
                },
            )
        })?;
        value.with_xwidget_mut(|xwidget| {
            xwidget.width = width;
            xwidget.height = height;
        });
        Ok(Value::NIL)
    }

    pub(super) fn webkit_uri(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-uri", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        Ok(Value::string(_eval.xwidgets().webkit_uri(id)))
    }

    pub(super) fn webkit_title(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-title", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        Ok(Value::string(_eval.xwidgets().webkit_title(id)))
    }

    pub(super) fn navigate_webkit(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-goto-uri", &args, 2, 2)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let uri = expect_string(args[1])?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidget_host(
            neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostRequest::LoadWebkitUri {
                id: id.get(),
                uri: uri.as_bytes().to_vec(),
                uri_multibyte: uri.is_multibyte(),
            },
        )?;
        eval.xwidgets_mut()
            .set_webkit_uri(id, String::from_utf8_lossy(uri.as_bytes()).into_owned());
        // GNU reads WebKitGTK's `estimated-load-progress', which a new load
        // resets; the backend's generation-qualified measurements (KVO on
        // `estimatedProgress' for WKWebView) move it from here, and
        // "load-finished" pins 1.0.
        eval.xwidgets_mut().set_webkit_load_progress(id, 0.0);
        Ok(Value::NIL)
    }

    pub(super) fn execute_script(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-execute-script", &args, 2, 3)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let script = expect_string(args[1])?;
        let id = value.as_xwidget().unwrap().webview_id;
        let callback = args.get(2).copied().filter(|fun| !fun.is_nil());
        if callback.is_some_and(|fun| !eval.function_value_is_callable(&fun)) {
            return Err(signal(
                LispCondition::InvalidFunction,
                vec![callback.expect("the callback was checked")],
            ));
        }
        let request = eval.xwidgets_mut().next_script_request();
        if let Some(function) = callback {
            eval.xwidgets_mut()
                .register_script_callback(request, id, function);
        }
        match eval.xwidget_host(
            neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostRequest::ExecuteWebkitScript {
                id: id.get(),
                request: request.get(),
                script: script.as_bytes().to_vec(),
                script_multibyte: script.is_multibyte(),
            },
        ) {
            Ok(neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostOutcome::Ran) => {}
            Ok(neovm_eval::emacs_core::eval::xwidget_host::XwidgetHostOutcome::NoHost) => {
                eval.xwidgets_mut().remove_script_callback(request);
            }
            Err(error) => {
                eval.xwidgets_mut().remove_script_callback(request);
                return Err(error);
            }
        }
        Ok(Value::NIL)
    }

    pub(super) fn estimated_load_progress(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-estimated-load-progress", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        Ok(Value::make_float(_eval.xwidgets().webkit_load_progress(id)))
    }

    pub(super) fn size_request(_eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-size-request", &args, 1, 1)?;
        let value = expect_live_xwidget(args[0])?;
        let xwidget = value.as_xwidget().unwrap();
        Ok(Value::list(vec![
            Value::fixnum(xwidget.width as i64),
            Value::fixnum(xwidget.height as i64),
        ]))
    }

    fn expect_fixnum_i32(value: Value) -> Result<i32, Flow> {
        let Some(n) = value.as_fixnum() else {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("fixnump"), value],
            ));
        };
        i32::try_from(n).map_err(|_| {
            signal(
                LispCondition::ArgsOutOfRange,
                vec![
                    value,
                    Value::fixnum(i32::MIN as i64),
                    Value::fixnum(i32::MAX as i64),
                ],
            )
        })
    }

    fn check_optional_window_system_frame(eval: &Context, frame: Value) -> Result<(), Flow> {
        let live_frame = if frame.is_nil() {
            let Some(selected) = eval.frame_manager().selected_frame() else {
                return Err(signal(
                    "error",
                    vec![Value::string("Window system frame should be used")],
                ));
            };
            selected
        } else {
            let Some(frame_id) = frame.as_frame_id() else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), frame],
                ));
            };
            let Some(live_frame) = eval.frame_manager().get(crate::window::FrameId(frame_id))
            else {
                return Err(signal(
                    LispCondition::WrongTypeArgument,
                    vec![Value::symbol("frame-live-p"), frame],
                ));
            };
            live_frame
        };
        if !live_frame
            .effective_window_system()
            .is_some_and(crate::emacs_core::display::gui_window_system_active_value)
        {
            return Err(signal(
                "error",
                vec![Value::string("Window system frame should be used")],
            ));
        }
        Ok(())
    }

    /// Look up a GNU `lispy_function_keys` symbol name (`src/keyboard.c:5510`)
    /// to its X11/WPE keysym value (`0xff00 + offset`, plus `iso-lefttab`).
    fn lispy_function_keysym(name: &str) -> Option<u32> {
        const TABLE: &[(&str, u32)] = &[
            ("backspace", 0xff08),
            ("tab", 0xff09),
            ("linefeed", 0xff0a),
            ("clear", 0xff0b),
            ("return", 0xff0d),
            ("pause", 0xff13),
            ("escape", 0xff1b),
            ("kanji", 0xff21),
            ("muhenkan", 0xff22),
            ("henkan", 0xff23),
            ("romaji", 0xff24),
            ("hiragana", 0xff25),
            ("katakana", 0xff26),
            ("hiragana-katakana", 0xff27),
            ("zenkaku", 0xff28),
            ("hankaku", 0xff29),
            ("zenkaku-hankaku", 0xff2a),
            ("touroku", 0xff2b),
            ("massyo", 0xff2c),
            ("kana-lock", 0xff2d),
            ("kana-shift", 0xff2e),
            ("eisu-shift", 0xff2f),
            ("eisu-toggle", 0xff30),
            ("home", 0xff50),
            ("left", 0xff51),
            ("up", 0xff52),
            ("right", 0xff53),
            ("down", 0xff54),
            ("prior", 0xff55),
            ("next", 0xff56),
            ("end", 0xff57),
            ("begin", 0xff58),
            ("select", 0xff60),
            ("print", 0xff61),
            ("execute", 0xff62),
            ("insert", 0xff63),
            ("undo", 0xff65),
            ("redo", 0xff66),
            ("menu", 0xff67),
            ("find", 0xff68),
            ("cancel", 0xff69),
            ("help", 0xff6a),
            ("break", 0xff6b),
            ("backtab", 0xff74),
            ("kp-numlock", 0xff7f),
            ("kp-space", 0xff80),
            ("kp-tab", 0xff89),
            ("kp-enter", 0xff8d),
            ("kp-f1", 0xff91),
            ("kp-f2", 0xff92),
            ("kp-f3", 0xff93),
            ("kp-f4", 0xff94),
            ("kp-home", 0xff95),
            ("kp-left", 0xff96),
            ("kp-up", 0xff97),
            ("kp-right", 0xff98),
            ("kp-down", 0xff99),
            ("kp-prior", 0xff9a),
            ("kp-next", 0xff9b),
            ("kp-end", 0xff9c),
            ("kp-begin", 0xff9d),
            ("kp-insert", 0xff9e),
            ("kp-delete", 0xff9f),
            ("kp-multiply", 0xffaa),
            ("kp-add", 0xffab),
            ("kp-separator", 0xffac),
            ("kp-subtract", 0xffad),
            ("kp-decimal", 0xffae),
            ("kp-divide", 0xffaf),
            ("kp-0", 0xffb0),
            ("kp-1", 0xffb1),
            ("kp-2", 0xffb2),
            ("kp-3", 0xffb3),
            ("kp-4", 0xffb4),
            ("kp-5", 0xffb5),
            ("kp-6", 0xffb6),
            ("kp-7", 0xffb7),
            ("kp-8", 0xffb8),
            ("kp-9", 0xffb9),
            ("kp-equal", 0xffbd),
            ("f1", 0xffbe),
            ("f2", 0xffbf),
            ("f3", 0xffc0),
            ("f4", 0xffc1),
            ("f5", 0xffc2),
            ("f6", 0xffc3),
            ("f7", 0xffc4),
            ("f8", 0xffc5),
            ("f9", 0xffc6),
            ("f10", 0xffc7),
            ("f11", 0xffc8),
            ("f12", 0xffc9),
            ("f13", 0xffca),
            ("f14", 0xffcb),
            ("f15", 0xffcc),
            ("f16", 0xffcd),
            ("f17", 0xffce),
            ("f18", 0xffcf),
            ("f19", 0xffd0),
            ("f20", 0xffd1),
            ("f21", 0xffd2),
            ("f22", 0xffd3),
            ("f23", 0xffd4),
            ("f24", 0xffd5),
            ("f25", 0xffd6),
            ("f26", 0xffd7),
            ("f27", 0xffd8),
            ("f28", 0xffd9),
            ("f29", 0xffda),
            ("f30", 0xffdb),
            ("f31", 0xffdc),
            ("f32", 0xffdd),
            ("f33", 0xffde),
            ("f34", 0xffdf),
            ("f35", 0xffe0),
            ("delete", 0xffff),
            ("iso-lefttab", 0xfe20),
        ];
        TABLE
            .iter()
            .find_map(|(entry, keysym)| (*entry == name).then_some(*keysym))
    }

    fn decode_lispy_event(event: Value) -> Option<XwidgetSyntheticKey> {
        use neovm_value::keyboard_pure::{
            KEY_CHAR_ALT, KEY_CHAR_CODE_MASK, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META,
            KEY_CHAR_SHIFT, KEY_CHAR_SUPER,
        };

        if let Some(code) = event.as_fixnum()
            && (0..=i32::MAX as i64).contains(&code)
        {
            let mut shift = (code & KEY_CHAR_SHIFT) != 0;
            let mut control = (code & KEY_CHAR_CTRL) != 0;
            let alt = (code & KEY_CHAR_ALT) != 0;
            let meta = (code & KEY_CHAR_META) != 0;
            let super_key = (code & KEY_CHAR_SUPER) != 0 || (code & KEY_CHAR_HYPER) != 0;
            let base = (code & KEY_CHAR_CODE_MASK) as u32;
            let key_value = match base {
                0x09 => 0xff09, // Tab
                0x0a => 0xff0a, // Linefeed
                0x0d => 0xff0d, // Return
                0x1b => 0xff1b, // Escape
                0x7f => 0xff08, // DEL -> Backspace
                1..=26 => {
                    control = true;
                    base + 0x60
                }
                0..=31 => {
                    control = true;
                    base + b'@' as u32
                }
                32..=126 => {
                    if (b'A' as u32..=b'Z' as u32).contains(&base) {
                        shift = true;
                    }
                    base
                }
                scalar if char::from_u32(scalar).is_some() => 0x0100_0000 | scalar,
                _ => return None,
            };
            return Some(XwidgetSyntheticKey {
                key_value,
                shift,
                control,
                alt,
                meta,
                super_key,
            });
        }

        if let Some(mut name) = event.as_symbol_name(neovm_value::tagged::SymbolMode::Bare) {
            let mut shift = false;
            let mut control = false;
            let mut alt = false;
            let mut meta = false;
            let mut super_key = false;
            loop {
                if let Some(rest) = name.strip_prefix("C-") {
                    control = true;
                    name = rest;
                } else if let Some(rest) = name.strip_prefix("M-") {
                    meta = true;
                    name = rest;
                } else if let Some(rest) = name.strip_prefix("S-") {
                    shift = true;
                    name = rest;
                } else if let Some(rest) = name.strip_prefix("A-") {
                    alt = true;
                    name = rest;
                } else if let Some(rest) = name.strip_prefix("s-") {
                    super_key = true;
                    name = rest;
                } else if let Some(rest) = name.strip_prefix("H-") {
                    super_key = true;
                    name = rest;
                } else {
                    break;
                }
            }
            let key_value = lispy_function_keysym(name)?;
            return Some(XwidgetSyntheticKey {
                key_value,
                shift,
                control,
                alt,
                meta,
                super_key,
            });
        }

        None
    }

    pub(super) fn perform_lispy_event(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-perform-lispy-event", &args, 2, 3)?;
        let value = expect_live_xwidget(args[0])?;
        let frame = args.get(2).copied().unwrap_or(Value::NIL);
        check_optional_window_system_frame(eval, frame)?;
        let Some(key) = decode_lispy_event(args[1]) else {
            return Ok(Value::NIL);
        };
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidget_host(XwidgetHostRequest::PerformLispyEvent { id: id.get(), key })?;
        Ok(Value::NIL)
    }

    pub(super) fn goto_history(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-goto-history", &args, 2, 2)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let rel_pos = expect_fixnum_i32(args[1])?;
        let id = value.as_xwidget().unwrap().webview_id;
        let nav = match std::num::NonZeroI32::new(rel_pos) {
            None => WebkitHistoryNav::Reload,
            Some(offset) => {
                let exists = eval
                    .xwidgets()
                    .webkit_history(id)
                    .is_some_and(|history| history.contains_relative(offset));
                if !exists {
                    return Err(signal(
                        "error",
                        vec![Value::string("There is no item at this index")],
                    ));
                }
                WebkitHistoryNav::Relative(offset)
            }
        };
        eval.xwidget_host(XwidgetHostRequest::GotoWebkitHistory { id: id.get(), nav })?;
        eval.xwidgets_mut().set_webkit_load_progress(id, 0.0);
        Ok(Value::NIL)
    }

    pub(super) fn zoom(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-zoom", &args, 2, 2)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        if let Some(factor) = args[1].as_float()
            && let Some(delta) = XwidgetZoomDelta::new(factor)
        {
            let id = value.as_xwidget().unwrap().webview_id;
            eval.xwidget_host(XwidgetHostRequest::ZoomWebkit {
                id: id.get(),
                delta,
            })?;
        }
        Ok(Value::NIL)
    }

    pub(super) fn search(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-search", &args, 2, 5)?;
        let query = expect_string(args[0])?;
        let value = expect_live_webkit_xwidget(args[1])?;
        let case_insensitive = !args.get(2).copied().unwrap_or(Value::NIL).is_nil();
        let backwards = !args.get(3).copied().unwrap_or(Value::NIL).is_nil();
        let wrap_around = !args.get(4).copied().unwrap_or(Value::NIL).is_nil();
        let query_text = String::from_utf8_lossy(query.as_bytes()).into_owned();
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidgets_mut()
            .set_webkit_active_search(id, Some(query_text.clone()));
        eval.xwidget_host(XwidgetHostRequest::FindWebkit {
            id: id.get(),
            action: XwidgetFindAction::Search {
                query: query_text,
                case_insensitive,
                backwards,
                wrap_around,
            },
        })?;
        Ok(Value::NIL)
    }

    pub(super) fn next_result(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-next-result", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        if !eval.xwidgets().webkit_has_active_search(id) {
            return Err(signal(
                "error",
                vec![Value::string("Widget has no ongoing search operation")],
            ));
        }
        eval.xwidget_host(XwidgetHostRequest::FindWebkit {
            id: id.get(),
            action: XwidgetFindAction::Next,
        })?;
        Ok(Value::NIL)
    }

    pub(super) fn previous_result(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-previous-result", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        if !eval.xwidgets().webkit_has_active_search(id) {
            return Err(signal(
                "error",
                vec![Value::string("Widget has no ongoing search operation")],
            ));
        }
        eval.xwidget_host(XwidgetHostRequest::FindWebkit {
            id: id.get(),
            action: XwidgetFindAction::Previous,
        })?;
        Ok(Value::NIL)
    }

    pub(super) fn finish_search(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-finish-search", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        if !eval.xwidgets().webkit_has_active_search(id) {
            return Err(signal(
                "error",
                vec![Value::string("Widget has no ongoing search operation")],
            ));
        }
        eval.xwidgets_mut().set_webkit_active_search(id, None);
        eval.xwidget_host(XwidgetHostRequest::FindWebkit {
            id: id.get(),
            action: XwidgetFindAction::Finish,
        })?;
        Ok(Value::NIL)
    }

    pub(super) fn load_html(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-load-html", &args, 2, 3)?;
        let value = expect_live_xwidget(args[0])?;
        let text = expect_string(args[1])?;
        let base_uri = match args.get(2).copied().filter(|arg| !arg.is_nil()) {
            None => LispString::from_utf8("about:blank"),
            Some(arg) => expect_string(arg)?,
        };
        let value = expect_live_webkit_xwidget(value)?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidget_host(XwidgetHostRequest::LoadWebkitHtml {
            id: id.get(),
            html: text.as_bytes().to_vec(),
            html_multibyte: text.is_multibyte(),
            base_uri: base_uri.as_bytes().to_vec(),
            base_uri_multibyte: base_uri.is_multibyte(),
        })?;
        eval.xwidgets_mut().set_webkit_load_progress(id, 0.0);
        Ok(Value::NIL)
    }

    pub(super) fn back_forward_list(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-back-forward-list", &args, 1, 2)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let limit: usize = match args.get(1).copied().filter(|arg| !arg.is_nil()) {
            None => 50,
            Some(arg) => expect_wholenump(&arg)? as usize,
        };
        let id = value.as_xwidget().unwrap().webview_id;
        let Some(history) = eval.xwidgets().webkit_history(id) else {
            return Ok(Value::list(vec![Value::NIL, Value::NIL, Value::NIL]));
        };
        let back = Value::list(
            history
                .back
                .iter()
                .take(limit)
                .enumerate()
                .map(|(idx, item)| {
                    Value::list(vec![
                        Value::fixnum(-((idx + 1) as i64)),
                        Value::string(&item.title),
                        Value::string(&item.uri),
                    ])
                })
                .collect(),
        );
        let here = match &history.current {
            Some(item) => Value::list(vec![
                Value::fixnum(0),
                Value::string(&item.title),
                Value::string(&item.uri),
            ]),
            None => Value::NIL,
        };
        let forward = Value::list(
            history
                .forward
                .iter()
                .take(limit)
                .enumerate()
                .map(|(idx, item)| {
                    Value::list(vec![
                        Value::fixnum((idx + 1) as i64),
                        Value::string(&item.title),
                        Value::string(&item.uri),
                    ])
                })
                .collect(),
        );
        Ok(Value::list(vec![back, here, forward]))
    }

    pub(super) fn set_cookie_storage_file(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-set-cookie-storage-file", &args, 2, 2)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let _ = expect_string(args[1])?;
        let expanded =
            neovm_eval::emacs_core::eval::lifecycle::expand_file_name_entry(eval, &[args[1]])?;
        let file = expect_string(expanded)?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidget_host(XwidgetHostRequest::SetWebkitCookieStorageFile {
            id: id.get(),
            file: file.as_bytes().to_vec(),
            file_multibyte: file.is_multibyte(),
        })?;
        Ok(Value::NIL)
    }

    pub(super) fn stop_loading(eval: &mut Context, args: &[Value]) -> EvalResult {
        expect_args_range("xwidget-webkit-stop-loading", &args, 1, 1)?;
        let value = expect_live_webkit_xwidget(args[0])?;
        let id = value.as_xwidget().unwrap().webview_id;
        eval.xwidget_host(XwidgetHostRequest::StopWebkitLoading { id: id.get() })?;
        Ok(Value::NIL)
    }
}
