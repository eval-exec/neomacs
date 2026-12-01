//! Worker keyboard input routing (CUT4C §1.7, INPUT-ROUTING-PLAN r2).
//!
//! GNU contract (source a360712c9d): any thread may wait for keyboard
//! input; `read_char` (keyboard.c:2555) and `kbd_buffer_get_event`
//! (keyboard.c:4025) have no thread test, and events land in the one global
//! kbd_buffer, served to whichever thread reads first. Recorded on the
//! attested gtk3 oracle (tmp/v10x/r5-gnu-oracle/forms/input-*.el): exactly
//! one reader receives a key, main included, and either may win; on C-g
//! main quits every run and a waiting worker's `read-event` returns 7 or
//! nil; `unread-command-events` set by main is consumed by a waiting worker.
//!
//! These rows assert exactly-once delivery, never which reader wins. The
//! key is published from another OS thread through the real host input
//! publisher, as the GUI/TTY input bridges do.
use crate::emacs_core::eval::Context;
use crate::emacs_core::eval::keyboard::{InputEvent, KeyEvent, Modifiers};
use crate::emacs_core::print::print_value;
use crate::host_input::HostInputPublisher;
use std::time::{Duration, Instant};

/// A started Green World (full bootstrap) with the host input attached
/// after the runtime started, as the hosted harness does.
fn green_with_host_input() -> (Context, HostInputPublisher) {
    crate::test_utils::init_test_tracing();
    let mut main = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut main)
        .expect("start the Green runtime");
    let publisher = HostInputPublisher::install(&mut main);
    (main, publisher)
}

/// Publish KEY from another OS thread after DELAY.
fn publish_after(
    publisher: &HostInputPublisher,
    delay: Duration,
    key: KeyEvent,
) -> std::thread::JoinHandle<()> {
    let publisher = publisher.clone();
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        publisher
            .send(InputEvent::key_press(key))
            .expect("publish the key");
    })
}

fn eval_printed(main: &mut Context, form: &str) -> String {
    match main.eval_str(form) {
        Ok(value) => print_value(&value),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn a_waiting_worker_reads_the_key_while_main_joins_it() {
    let (mut main, publisher) = green_with_host_input();
    let sender = publish_after(&publisher, Duration::from_millis(300), KeyEvent::char('x'));
    let start = Instant::now();
    let worker = eval_printed(
        &mut main,
        "(thread-join (make-thread (lambda () (read-event nil nil 3))))",
    );
    let waited = start.elapsed();
    sender.join().unwrap();
    // Main is not reading: the worker takes the key, at once.
    assert_eq!(worker, "120");
    assert!(waited < Duration::from_secs(2), "worker waited {waited:?}");
    // Exactly once: nothing is left for main.
    assert_eq!(eval_printed(&mut main, "(read-event nil nil 0.2)"), "nil");
}

#[test]
fn two_waiting_workers_and_one_key_exactly_one_reads_it() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..6 {
        let sender = publish_after(&publisher, Duration::from_millis(200), KeyEvent::char('x'));
        let values = eval_printed(
            &mut main,
            "(let ((a (make-thread (lambda () (read-event nil nil 1)))) \
                   (b (make-thread (lambda () (read-event nil nil 1))))) \
               (list (thread-join a) (thread-join b)))",
        );
        sender.join().unwrap();
        eprintln!("run {run}: {values}");
        assert!(
            values == "(120 nil)" || values == "(nil 120)",
            "run {run}: exactly one reader, got {values}"
        );
        assert_eq!(
            eval_printed(&mut main, "(read-event nil nil 0.1)"),
            "nil",
            "run {run}: the key was delivered once"
        );
    }
}

/// GNU (1b): main in `sit-for`, a worker in `read-event`: 6/8 the worker
/// (`sit-for` t), 2/8 main (`sit-for` nil, the key pushed back on
/// `unread-command-events`). Either way the key arrives once.
#[test]
fn main_in_sit_for_and_a_waiting_worker_deliver_the_key_once() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..4 {
        let sender = publish_after(&publisher, Duration::from_millis(300), KeyEvent::char('x'));
        let values = eval_printed(
            &mut main,
            "(let* ((w (make-thread (lambda () (read-event nil nil 2)))) \
                    (s (sit-for 1))) \
               (prog1 (list s (thread-join w) unread-command-events) \
                 (setq unread-command-events nil)))",
        );
        sender.join().unwrap();
        eprintln!("run {run}: {values}");
        assert!(
            values == "(t 120 nil)" || values == "(nil nil (120))",
            "run {run}: exactly one reader, got {values}"
        );
    }
}

#[test]
fn a_waiting_worker_without_a_key_times_out_with_nil() {
    let (mut main, _publisher) = green_with_host_input();
    let start = Instant::now();
    let worker = eval_printed(
        &mut main,
        "(thread-join (make-thread (lambda () (read-event nil nil 0.3))))",
    );
    let waited = start.elapsed();
    assert_eq!(worker, "nil");
    assert!(
        waited >= Duration::from_millis(300),
        "returned after {waited:?}"
    );
}

/// GNU (3): main sets `unread-command-events`; the waiting worker consumes
/// it (122) and the variable is empty.
#[test]
fn a_waiting_worker_consumes_mains_unread_command_events() {
    let (mut main, _publisher) = green_with_host_input();
    assert_eq!(
        eval_printed(
            &mut main,
            "(let ((w (make-thread (lambda () (read-event nil nil 2))))) \
               (thread-yield) \
               (setq unread-command-events (list ?z)) \
               (list (thread-join w) unread-command-events))",
        ),
        "(122 nil)"
    );
}

/// GNU (2): C-g while a worker waits. In every run main quits; the
/// worker's `read-event` returns 7 (the C-g as a plain event) or nil. The
/// input bridge raises main's quit request and publishes the key, as here.
#[test]
fn c_g_while_a_worker_waits_quits_main_and_the_worker_sees_7_or_nil() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..4 {
        let quit = main.quit_requested.clone();
        let publisher = publisher.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            quit.request();
            publisher
                .send(InputEvent::key_press(KeyEvent::char_with_mods(
                    'g',
                    Modifiers::ctrl(),
                )))
                .expect("publish C-g");
        });
        let values = eval_printed(
            &mut main,
            "(let* ((w (make-thread (lambda () (read-event nil nil 1)))) \
                    (m (condition-case nil (progn (sleep-for 2) 'no-quit) \
                         (quit 'main-quit)))) \
               (list m (thread-join w)))",
        );
        sender.join().unwrap();
        eprintln!("run {run}: {values}");
        assert!(
            values == "(main-quit 7)" || values == "(main-quit nil)",
            "run {run}: main quits, worker 7 or nil; got {values}"
        );
        // Drain a C-g the worker did not take so the next run starts clean.
        let _ = eval_printed(&mut main, "(read-event nil nil 0.1)");
    }
}

// The two while-no-input rows below cover both ways a key reaches
// throw-on-input: the woken wait loop's staging (parked) and the
// `maybe_quit` poll (busy). `interrupt_for_input_event_if_requested` is not
// covered here on purpose: it handles only special events taken off the
// wait's special-event path, and a key press never reaches it.

/// GNU (CUT4C §1.7 row c, attested gtk3 oracle, 14 runs): a worker's
/// `while-no-input` returns t or `done`, and the key it may notice is never
/// consumed: main reads it every run. Here the worker holds a host receiver
/// (77bx), so its throw-on-input poll may take the key off the channel; the
/// key must still reach the World queue for main.
#[test]
fn a_workers_while_no_input_never_consumes_the_key() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..4 {
        let sender = publish_after(&publisher, Duration::from_millis(300), KeyEvent::char('x'));
        let worker = eval_printed(
            &mut main,
            "(thread-join (make-thread (lambda () (while-no-input (sleep-for 2) 'done))))",
        );
        sender.join().unwrap();
        let main_reads = eval_printed(&mut main, "(read-event nil nil 0.5)");
        eprintln!("run {run}: worker {worker} main {main_reads}");
        assert!(
            worker == "t" || worker == "done",
            "run {run}: while-no-input is t or done, got {worker}"
        );
        assert_eq!(main_reads, "120", "run {run}: main reads the key");
    }
}

/// The BUSY path of row c: the worker computes inside `while-no-input`
/// (no wait), so the Baton keeps main out and the worker's own
/// throw-on-input poll (`poll_pending_input_for_throw_on_input`, reached
/// from `maybe_quit`) is the only reader of the key. It stages the key into
/// the World queue and only sets `quit-flag`; GNU never loses the key, and
/// main reads it.
#[test]
fn a_busy_workers_while_no_input_never_consumes_the_key() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..8 {
        let sender = publish_after(&publisher, Duration::from_millis(300), KeyEvent::char('x'));
        let start = Instant::now();
        let worker = eval_printed(
            &mut main,
            "(thread-join (make-thread (lambda () \
               (while-no-input (let ((i 0)) (while (< i 30000000) (setq i (1+ i)))) 'done))))",
        );
        let took = start.elapsed();
        sender.join().unwrap();
        let main_reads = eval_printed(&mut main, "(read-event nil nil 0.5)");
        eprintln!("run {run}: worker {worker} main {main_reads} took {took:?}");
        assert!(
            worker == "t" || worker == "done",
            "run {run}: while-no-input is t or done, got {worker}"
        );
        assert_eq!(main_reads, "120", "run {run}: main reads the key");
    }
}

// S3b.1 class 8, the full `read-event` path: a worker drains a host-affine
// frontend event and services it in queue order; only its host half
// crosses to main, which serves it while parked in `thread-join`. The
// routing, refusal and identity rows are in neovm-eval
// (`green/host_service/tests/display_event.rs`).

#[derive(Default)]
struct RecordedFonts {
    calls: Vec<std::thread::ThreadId>,
}

struct FontsHost(std::rc::Rc<std::cell::RefCell<RecordedFonts>>);

impl crate::emacs_core::eval::DisplayHost for FontsHost {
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
    fn primary_selection_owner(
        &mut self,
    ) -> Result<neomacs_display_protocol::SelectionOwner, String> {
        Ok(neomacs_display_protocol::SelectionOwner::None)
    }
    fn update_system_fonts(&mut self, _fonts: crate::emacs_core::eval::protocol::SystemFonts) {
        self.0.borrow_mut().calls.push(std::thread::current().id());
    }
}

#[test]
fn a_worker_read_event_services_system_fonts_through_main_while_main_joins_it() {
    use crate::emacs_core::eval::protocol::{SystemFontName, SystemFonts};
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watchdog = {
        let done = std::sync::Arc::clone(&done);
        std::thread::spawn(move || {
            for _ in 0..300 {
                std::thread::sleep(Duration::from_millis(100));
                if done.load(std::sync::atomic::Ordering::Acquire) {
                    return;
                }
            }
            eprintln!("class 8 read-event row: no progress in 30 s (deadlock)");
            std::process::exit(3);
        })
    };
    let (mut main, publisher) = green_with_host_input();
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(RecordedFonts::default()));
    main.set_display_host(Box::new(FontsHost(std::rc::Rc::clone(&recorded))));
    publisher
        .send(InputEvent::SystemFontsChanged {
            fonts: SystemFonts::new(SystemFontName::new("Class8 Mono 12".into()), None),
            display: neomacs_display_protocol::GraphicalDisplayIdentity::anonymous_connection(
                neomacs_display_protocol::GraphicalBackend::X11,
            ),
        })
        .unwrap();
    for c in ['a', 'b'] {
        publisher
            .send(InputEvent::key_press(KeyEvent::char(c)))
            .unwrap();
    }
    let values = eval_printed(
        &mut main,
        "(thread-join (make-thread (lambda () \
           (list (read-event nil nil 2) (read-event nil nil 2)))))",
    );
    done.store(true, std::sync::atomic::Ordering::Release);
    watchdog.join().unwrap();
    // Keys behind the event in order; the host half ran once, on main.
    assert_eq!(values, "(97 98)");
    assert_eq!(recorded.borrow().calls, [std::thread::current().id()]);
}

/// A key already queued on the host is pending for a worker: its
/// `input-pending-p` is t and its `read-event` takes the key, so none is left
/// for main.  GNU's kbd_buffer is process-wide and `get_input_pending` has
/// no thread test (keyboard.c).  Attested GNU 31.1 (tty in a pty, the key
/// typed while main sleeps, then a worker checks): `(t 120)` and main's
/// `read-event` nil, 4 of 4 runs.
#[test]
fn a_workers_input_pending_p_sees_a_queued_key() {
    let (mut main, publisher) = green_with_host_input();
    publisher
        .send(InputEvent::key_press(KeyEvent::char('x')))
        .expect("publish the key");
    let worker = eval_printed(
        &mut main,
        "(thread-join (make-thread (lambda () (list (input-pending-p) (read-event nil nil 1)))))",
    );
    assert_eq!(worker, "(t 120)");
    assert_eq!(eval_printed(&mut main, "(read-event nil nil 0.3)"), "nil");
}

/// A daemon starts unhosted, so a worker made at startup exists before
/// `emacsclient` attaches the host.  That worker still reads the host's
/// input: GNU has one kbd_buffer for every terminal and thread.  Attested
/// GNU 31.1: `--fg-daemon` makes a worker that sleeps 4 s, `emacsclient -t`
/// attaches, main joins the worker from `server-after-make-frame-hook`, and
/// a key typed at 2 s gives the worker `(t 120)`, 3 of 3 runs.
#[test]
fn a_worker_made_before_the_host_attaches_reads_the_hosts_input() {
    crate::test_utils::init_test_tracing();
    let mut main = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut main)
        .expect("start the Green runtime");
    // The worker runs, then parks in its sleep before the host exists.
    assert_eq!(
        eval_printed(
            &mut main,
            "(progn
               (setq early-input-worker
                     (make-thread (lambda ()
                                    (sleep-for 1)
                                    (list (input-pending-p) (read-event nil nil 2)))))
               (sleep-for 0.2)
               (thread-live-p early-input-worker))"
        ),
        "t"
    );
    let publisher = HostInputPublisher::install(&mut main);
    publisher
        .send(InputEvent::key_press(KeyEvent::char('x')))
        .expect("publish the key");
    assert_eq!(
        eval_printed(&mut main, "(thread-join early-input-worker)"),
        "(t 120)"
    );
}
