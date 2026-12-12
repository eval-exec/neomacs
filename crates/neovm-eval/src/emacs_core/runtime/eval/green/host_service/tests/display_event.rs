//! S3b.1 class 8: a Green worker that drains a host-affine frontend event
//! from the World queue services it in queue order; only the host half
//! crosses to main over the C4b hop, which main serves while parked.
//!
//! Every row runs under a watchdog: a deadlock fails the row (process exit)
//! instead of hanging it. Events are published before the worker reads, so
//! the rows need no wake timing. The eval unit runtime has no `read-event`
//! (core layer), so the rows read through `class8-read`, a test subr that
//! runs the wait path's own staging and special-event service and returns
//! the next visible key; the full `read-event` twins live in neovm-core.

use super::transport::NativeOutcome;
use crate::emacs_core::eval::host_input::HostInputReceiver;
use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
use crate::emacs_core::eval::protocol::{SystemFontName, SystemFontRole, SystemFonts};
use crate::emacs_core::eval::{Context, ThreadingMode};
use crate::emacs_core::print::print_value;
use neomacs_display_protocol::{
    GraphicalBackend, GraphicalDisplayIdentity, ImageId, ImageStateEvent, SelectionOwner,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::ThreadId;
use std::time::Duration;

#[derive(Default)]
struct Recorded {
    fonts: SystemFonts,
    calls: Vec<(&'static str, ThreadId)>,
}

struct RecordingHost(Rc<RefCell<Recorded>>);

impl RecordingHost {
    fn note(&self, call: &'static str) {
        self.0
            .borrow_mut()
            .calls
            .push((call, std::thread::current().id()));
    }
}

impl crate::emacs_core::eval::protocol::DisplayHost for RecordingHost {
    fn realize_gui_frame(
        &mut self,
        _request: crate::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn resize_gui_frame(
        &mut self,
        _request: crate::emacs_core::eval::GuiFrameHostRequest,
    ) -> Result<(), String> {
        Ok(())
    }
    fn set_clipboard_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn clipboard_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Ok(None)
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(
        &mut self,
    ) -> Result<Option<neomacs_display_protocol::SelectionValue>, String> {
        Ok(None)
    }
    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::None)
    }
    fn update_system_fonts(&mut self, fonts: SystemFonts) {
        self.note("update_system_fonts");
        self.0.borrow_mut().fonts = fonts;
    }
    fn system_font(&self, role: SystemFontRole) -> Option<&SystemFontName> {
        // SAFETY-free leak of a borrow is not possible through RefCell; the
        // rows compare against an empty initial state, so answer None.
        let _ = role;
        None
    }
    fn display_reset(&self) {
        self.note("display_reset");
    }
    fn reconcile_image_catalog_for_media_rebuild(&self, _event: ImageStateEvent) {
        self.note("reconcile_image_catalog");
    }
}

/// Exits the process if the row has not finished in time.
struct Watchdog(Arc<AtomicBool>);

impl Watchdog {
    fn arm(row: &'static str) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        std::thread::spawn(move || {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(100));
                if flag.load(Ordering::Acquire) {
                    return;
                }
            }
            eprintln!("{row}: no progress in 30 s (deadlock)");
            std::process::exit(3);
        });
        Self(done)
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// A hosted Green World: runtime started, recording display host attached
/// (cut-4b activation), host input attached; workers built later adopt it.
fn hosted() -> (
    Context,
    Rc<RefCell<Recorded>>,
    crossbeam_channel::Sender<InputEvent>,
) {
    let mut ctx =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    // Subrs exist before the Green runtime captures the tables.
    ctx.register_subr(crate::emacs_core::subr::world_subr!(
        crate::emacs_core::subr::SubrSpec::fixed0("class8-read", class8_read)
    ));
    ctx.start_green_threads().expect("green runtime starts");
    let recorded = Rc::new(RefCell::new(Recorded::default()));
    ctx.set_display_host(Box::new(RecordingHost(Rc::clone(&recorded))));
    assert!(ctx.in_hosted_green_session());
    ctx.eval_str("(defvar font-use-system-font nil)").unwrap();
    let (tx, rx) = crossbeam_channel::unbounded();
    ctx.attach_input_receiver(HostInputReceiver::from_receiver(rx));
    (ctx, recorded, tx)
}

fn system_fonts_event() -> InputEvent {
    InputEvent::SystemFontsChanged {
        fonts: SystemFonts::new(SystemFontName::new("Class8 Mono 12".into()), None),
        display: GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11),
    }
}

/// Stage the World queue, service its internal and special events through
/// the wait path's own taker (`take_next_wait_request_special_input_event`)
/// and the production handlers, and return the next visible key as a
/// character code, or nil.
fn class8_read(ctx: &mut Context) -> neovm_value::error::EvalResult {
    use crate::emacs_core::eval::keyboard::IdleTransitionPolicy;
    while ctx.stage_next_host_input_event_if_available()? {}
    let mut effects = crate::emacs_core::eval::frontend_events::InternalEventEffects::default();
    while let Some(event) = ctx
        .take_next_wait_request_special_input_event(&mut effects, IdleTransitionPolicy::Preserve)?
    {
        match event {
            InputEvent::SystemFontsChanged { fonts, display } => {
                ctx.handle_system_fonts_input_event(fonts, display)?;
            }
            InputEvent::DisplayReset => ctx.handle_display_reset_input_event()?,
            _ => {}
        }
    }
    let Some(event) = ctx
        .command_loop
        .keyboard
        .pending_input_events
        .pop_visible_front()
    else {
        return Ok(neovm_value::value::Value::NIL);
    };
    let InputEvent::KeyPress { key: pressed, .. } = event else {
        return Ok(neovm_value::value::Value::NIL);
    };
    Ok(('a'..='z')
        .find(|c| pressed == KeyEvent::char(*c))
        .map_or(neovm_value::value::Value::NIL, |c| {
            neovm_value::value::Value::fixnum(c as i64)
        }))
}

fn key(c: char) -> InputEvent {
    InputEvent::key_press(KeyEvent::char(c))
}

fn eval(ctx: &mut Context, form: &str) -> String {
    match ctx.eval_str(form) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

/// The host calls the recording host saw, each with whether it ran on the
/// main (test) thread.
fn calls_on_main(recorded: &Rc<RefCell<Recorded>>) -> Vec<(&'static str, bool)> {
    let main = std::thread::current().id();
    recorded
        .borrow()
        .calls
        .iter()
        .map(|(call, thread)| (*call, *thread == main))
        .collect()
}

#[test]
fn a_worker_services_system_fonts_through_main_while_main_joins_it() {
    let _watchdog = Watchdog::arm("system fonts while main joins");
    let (mut ctx, recorded, tx) = hosted();
    tx.send(system_fonts_event()).unwrap();
    tx.send(key('x')).unwrap();
    assert_eq!(
        eval(
            &mut ctx,
            "(thread-join (make-thread (lambda () (class8-read))))"
        ),
        "120"
    );
    assert_eq!(calls_on_main(&recorded), [("update_system_fonts", true)]);
    assert_eq!(
        recorded
            .borrow()
            .fonts
            .get(SystemFontRole::Monospace)
            .map(SystemFontName::as_str),
        Some("Class8 Mono 12")
    );
}

#[test]
fn keys_behind_a_routed_display_event_keep_their_order() {
    let _watchdog = Watchdog::arm("keys keep their order");
    let (mut ctx, recorded, tx) = hosted();
    tx.send(system_fonts_event()).unwrap();
    tx.send(key('a')).unwrap();
    tx.send(key('b')).unwrap();
    assert_eq!(
        eval(
            &mut ctx,
            "(thread-join (make-thread (lambda () (list (class8-read) (class8-read)))))"
        ),
        "(97 98)"
    );
    assert_eq!(calls_on_main(&recorded), [("update_system_fonts", true)]);
}

#[test]
fn a_worker_services_display_reset_and_image_state_through_main() {
    let _watchdog = Watchdog::arm("display reset and image state");
    let (mut ctx, recorded, tx) = hosted();
    tx.send(InputEvent::DisplayReset).unwrap();
    tx.send(InputEvent::ImageStateChanged {
        event: ImageStateEvent::Evicted(ImageId::new(7)),
    })
    .unwrap();
    tx.send(key('x')).unwrap();
    assert_eq!(
        eval(
            &mut ctx,
            "(thread-join (make-thread (lambda () (class8-read))))"
        ),
        "120"
    );
    assert_eq!(
        calls_on_main(&recorded),
        [("display_reset", true), ("reconcile_image_catalog", true)]
    );
}

/// Lead note (a): when the hop does not complete (here the service answers
/// HostClosed, as it does for a closing session), the worker gets an
/// explicit error and the event stays at the head of the queue: main then
/// services it directly and reads the key behind it.
#[test]
fn a_refused_hop_keeps_the_display_event_and_signals() {
    let _watchdog = Watchdog::arm("refused hop");
    let (mut ctx, recorded, tx) = hosted();
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(|_scope| NativeOutcome::HostClosed);
    });
    tx.send(system_fonts_event()).unwrap();
    tx.send(key('x')).unwrap();
    assert_eq!(
        eval(
            &mut ctx,
            "(thread-join (make-thread (lambda () \
               (condition-case e (class8-read) (error (list 'err (car (cdr e))))))))"
        ),
        "(err \"Display host is closed; the display event was kept for the next reader\")"
    );
    // Nothing ran on the host yet: the refused hop did not service it.
    assert!(calls_on_main(&recorded).is_empty());
    // Main reads next: it services the kept event directly, then the key.
    assert_eq!(eval(&mut ctx, "(class8-read)"), "120");
    assert_eq!(calls_on_main(&recorded), [("update_system_fonts", true)]);
}

/// Identity: main's own read services the event directly; the hop is never
/// used (a fixture driver that would answer it panics).
#[test]
fn main_services_display_events_directly_without_the_hop() {
    let _watchdog = Watchdog::arm("main direct");
    let (mut ctx, recorded, tx) = hosted();
    ctx.with_green_runtime(|runtime| {
        runtime
            .parked
            .borrow_mut()
            .services
            .install_fixture_driver(|_scope| panic!("main must not use the hop"));
    });
    tx.send(system_fonts_event()).unwrap();
    tx.send(InputEvent::DisplayReset).unwrap();
    tx.send(key('x')).unwrap();
    assert_eq!(eval(&mut ctx, "(class8-read)"), "120");
    assert_eq!(
        calls_on_main(&recorded),
        [("update_system_fonts", true), ("display_reset", true)]
    );
}
