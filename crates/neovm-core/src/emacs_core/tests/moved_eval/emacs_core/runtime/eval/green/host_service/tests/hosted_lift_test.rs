//! C4c, the hosted Green lift (CUT4C §0 and §2.3). A world with a display or
//! input host now starts Green threads, and its workers reach the host over
//! the C4b host-service hop. Before the lift `make-thread` in such a world
//! fell back to the simulated engine. That engine also runs workers in a
//! `read-event` wait, so each row asserts the Green runtime is what ran: the
//! rows pin the Green park path (Green select, the input latch), which the
//! simulated engine never reaches.

use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use neovm_eval::test_support::authority::served_host_calls_for_test;
use neovm_value::error::EvalResult;
use neovm_value::value::Value;

use crate::emacs_core::display_host::{AvailableFontFamilyName, SelectionOwner};
use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
use crate::emacs_core::print::print_value;
use crate::emacs_core::subr::{SubrSpec, world_subr};
use crate::host_input::HostInputPublisher;

/// A display host whose only catalog is two font families.
struct FamiliesHost;

impl crate::emacs_core::DisplayHost for FamiliesHost {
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
    fn clipboard_text(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn set_primary_selection_text(&mut self, _text: Option<&str>) -> Result<(), String> {
        Ok(())
    }
    fn primary_selection_text(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn primary_selection_owner(&mut self) -> Result<SelectionOwner, String> {
        Ok(SelectionOwner::None)
    }
    fn list_font_families(
        &mut self,
        _frame_id: neovm_value::display_vocab::FrameId,
    ) -> Result<Vec<AvailableFontFamilyName>, String> {
        Ok(["Neo Mono", "Neo Sans"]
            .into_iter()
            .filter_map(AvailableFontFamilyName::from_utf8)
            .collect())
    }
}

static PUBLISHER: OnceLock<Mutex<Option<HostInputPublisher>>> = OnceLock::new();

/// `(lift-publish-key)`: the host's input producer sends the key `x`.
fn publish_key(_context: &mut crate::Context) -> EvalResult {
    let publisher = PUBLISHER.get().expect("installed").lock().unwrap();
    publisher
        .as_ref()
        .expect("installed")
        .send(InputEvent::key_press(KeyEvent::char('x')))
        .expect("the receiver is attached");
    Ok(Value::NIL)
}

/// A Green-mode world with the host input producer attached BEFORE any
/// thread exists (a TUI/GUI session at startup), Green not yet started.
fn hosted_input_world() -> crate::Context {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    let mut context = crate::test_utils::new_context();
    context.set_green_threading_mode_at_construction_for_test();
    context.register_subr(world_subr!(SubrSpec::fixed0(
        "lift-publish-key",
        publish_key
    )));
    let publisher = HostInputPublisher::install(&mut context);
    PUBLISHER
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap()
        .replace(publisher);
    assert!(!context.green_runtime_started());
    context
}

fn eval(context: &mut crate::Context, form: &str) -> String {
    match context.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

/// §2.3: the host is attached before the first `make-thread`. That
/// `make-thread` starts the Green runtime, seats main, and installs the host
/// pump, so the worker's catalog query crosses the hop to main's host.
#[test]
fn hosted_before_start_seats_main() {
    crate::test_utils::init_test_tracing();
    #[cfg(feature = "jit")]
    crate::emacs_core::jit::force_jit_off_for_test(true);
    let mut context = crate::test_utils::new_context();
    context.set_green_threading_mode_at_construction_for_test();
    context.set_display_host(Box::new(FamiliesHost));
    assert!(!context.green_runtime_started());
    assert_eq!(
        eval(
            &mut context,
            "(thread-join (make-thread (lambda () (font-family-list))))"
        ),
        "(\"Neo Mono\" \"Neo Sans\")"
    );
    assert!(context.green_runtime_started(), "make-thread started Green");
    // The runtime started with that make-thread, so every served call is
    // the worker's.
    assert!(
        served_host_calls_for_test(&context) > 0,
        "the worker's query crossed the hop"
    );
}

/// §0 (1): a worker runnable when main enters `read-event` (input attached)
/// runs during main's wait.
#[test]
fn a_worker_runnable_at_entry_runs_while_main_reads_input() {
    let mut context = hosted_input_world();
    eval(
        &mut context,
        "(setq lift-ran nil lift-worker (make-thread (lambda () (setq lift-ran t))))",
    );
    assert_eq!(
        eval(&mut context, "lift-ran"),
        "nil",
        "not run before the wait"
    );
    assert_eq!(eval(&mut context, "(read-event nil nil 0.5)"), "nil");
    assert_eq!(
        eval(&mut context, "lift-ran"),
        "t",
        "ran during main's wait"
    );
    assert!(context.green_runtime_started());
}

/// §0 (2): a worker that becomes runnable during main's wait (its
/// `sleep-for` expires) runs without any host input.
#[test]
fn a_worker_made_runnable_during_mains_wait_runs_without_input() {
    let mut context = hosted_input_world();
    eval(
        &mut context,
        "(setq lift-ran nil \
               lift-worker (make-thread (lambda () (sleep-for 0.2) (setq lift-ran t))))",
    );
    // Let the worker reach its sleep: it is parked, not runnable, when the
    // wait starts.
    eval(&mut context, "(thread-yield)");
    assert_eq!(eval(&mut context, "lift-ran"), "nil");
    assert_eq!(eval(&mut context, "(read-event nil nil 1.5)"), "nil");
    assert_eq!(
        eval(&mut context, "lift-ran"),
        "t",
        "woke and ran during the wait"
    );
    assert!(context.green_runtime_started(), "on the Green park path");
}

/// §0 (3): a host key that arrives while main is Green-parked in
/// `read-event`, with a live worker, is read promptly. The producer must
/// wake main's wait latch, not wait out the timeout.
#[test]
fn a_host_key_is_read_promptly_while_main_is_green_parked_with_a_live_worker() {
    let mut context = hosted_input_world();
    // The worker publishes only once main is waiting: a key queued before
    // the wait would prove nothing about waking it.
    eval(
        &mut context,
        "(setq lift-waiting nil lift-too-early nil \
               lift-worker (make-thread (lambda () \
                             (if lift-waiting (lift-publish-key) (setq lift-too-early t)) \
                             (sleep-for 0.3))))",
    );
    let started = Instant::now();
    assert_eq!(
        eval(
            &mut context,
            "(progn (setq lift-waiting t) (read-event nil nil 10))"
        ),
        ('x' as i64).to_string()
    );
    assert_eq!(eval(&mut context, "lift-too-early"), "nil");
    assert!(context.green_runtime_started(), "on the Green park path");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "read promptly, not at the timeout: {:?}",
        started.elapsed()
    );
    eval(&mut context, "(thread-join lift-worker)");
}
