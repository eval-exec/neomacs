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

#[test]
fn a_worker_read_event_services_system_fonts_when_font_use_system_font_is_unbound() {
    use crate::emacs_core::eval::protocol::{SystemFontName, SystemFonts};
    let (mut main, publisher) = green_with_host_input();
    let recorded = std::rc::Rc::new(std::cell::RefCell::new(RecordedFonts::default()));
    main.set_display_host(Box::new(FontsHost(std::rc::Rc::clone(&recorded))));
    // Reproduces the macOS NS surface (where `font-use-system-font' is unbound
    // like GNU 31.1 macos-ns) on every platform.
    let _ = eval_printed(&mut main, "(makunbound 'font-use-system-font)");
    publisher
        .send(InputEvent::SystemFontsChanged {
            fonts: SystemFonts::new(SystemFontName::new("Unbound Mono 12".into()), None),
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

/// Option A single representation across Green threads (S3b 7(b)):
/// a busy Green worker shares the World's single `QuitRequest`, so one
/// `quit_requested.request()` + `notify_wake()` interrupts the worker once and
/// leaves nothing for main's subsequent `read-event` (no double delivery).
#[test]
fn green_busy_worker_consumes_single_quit_without_double_delivery_to_main() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..4 {
        let quit = main.quit_requested.clone();
        let publisher = publisher.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            quit.request();
            publisher.notify_wake().expect("wake evaluator for quit");
        });
        let values = eval_printed(
            &mut main,
            "(let* ((w (make-thread \
                         (lambda () \
                           (condition-case e \
                               (let ((n 0)) (while t (setq n (1+ n)))) \
                             (quit (list 'worker-quit e)))))) \
                    (m (let ((inhibit-quit t)) (read-event nil nil 0.4)))) \
               (list (thread-join w) m))",
        );
        sender.join().unwrap();
        assert!(
            values == "((worker-quit (quit)) nil)",
            "run {run}: busy Green worker must consume the sole C-g without double delivery to main; got {values}"
        );
    }
}

/// Option A single representation across Green threads (reverse direction):
/// a worker parked in `(let ((inhibit-quit t)) (read-event nil nil 0.8))` while
/// main is busy in a loop receives a single `C-g` (`quit_requested` +
/// `notify_wake`). Exactly ONE effect occurs ("first QUIT check wins"):
/// never both `main-quit` AND worker returning `7`.
#[test]
fn green_worker_in_read_event_while_main_busy_gives_exactly_one_effect() {
    let (mut main, publisher) = green_with_host_input();
    for run in 0..4 {
        let quit = main.quit_requested.clone();
        let publisher = publisher.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            quit.request();
            publisher.notify_wake().expect("wake evaluator for quit");
        });
        let values = eval_printed(
            &mut main,
            "(let* ((w (make-thread \
                         (lambda () \
                           (let ((inhibit-quit t)) (read-event nil nil 0.5))))) \
                    (_ (thread-yield)) \
                    (wt0 (float-time)) \
                    (m (condition-case nil \
                           (let ((n 0)) \
                             (while (< (- (float-time) wt0) 0.6) \
                               (setq n (1+ n))) \
                             'main-done) \
                         (quit 'main-quit)))) \
               (list m (thread-join w)))",
        );
        sender.join().unwrap();
        assert!(
            values == "(main-quit nil)" || values == "(main-done 7)",
            "run {run}: single C-g must have exactly one effect (first QUIT check wins); got {values}"
        );
    }
}

/// Review point 1 (#17674): 2 busy Green workers + main idle in `read-event`,
/// repeated 20x. One physical `C-g` (`quit_requested.request()` +
/// `notify_wake()`) must be consumed atomically by EXACTLY ONE owner across
/// `{w1, w2, main}` on every run — never 0 and never >= 2.
#[test]
fn two_busy_green_workers_plus_main_single_cg_interrupts_exactly_one_20x() {
    let (mut main, publisher) = green_with_host_input();
    let mut w1_wins = 0usize;
    let mut w2_wins = 0usize;
    let mut main_wins = 0usize;
    for run in 0..20 {
        let quit = main.quit_requested.clone();
        let publisher = publisher.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            quit.request();
            publisher.notify_wake().expect("wake evaluator for quit");
        });
        let values = eval_printed(
            &mut main,
            "(let* ((stop nil) \
                    (w1 (make-thread \
                          (lambda () \
                            (condition-case nil \
                                (let ((n 0)) \
                                  (while (not stop) \
                                    (setq n (1+ n)) \
                                    (when (= (logand n 1023) 0) (thread-yield))) \
                                  'stopped) \
                              (quit (setq stop t) 'quit))) \
                          \"busy-w1\")) \
                    (w2 (make-thread \
                          (lambda () \
                            (condition-case nil \
                                (let ((n 0)) \
                                  (while (not stop) \
                                    (setq n (1+ n)) \
                                    (when (= (logand n 1023) 0) (thread-yield))) \
                                  'stopped) \
                              (quit (setq stop t) 'quit))) \
                          \"busy-w2\")) \
                    (m (let ((inhibit-quit t)) (read-event nil nil 0.25)))) \
               (setq stop t) \
               (list (thread-join w1) (thread-join w2) m))",
        );
        sender.join().unwrap();
        match values.as_str() {
            "(quit stopped nil)" => w1_wins += 1,
            "(stopped quit nil)" => w2_wins += 1,
            "(stopped stopped 7)" => main_wins += 1,
            other => panic!(
                "run {run}: expected exactly one of {{w1, w2, main}} to consume the single C-g, got {other}"
            ),
        }
    }
    eprintln!(
        "20x distribution (2 busy workers + main idle): w1={w1_wins} w2={w2_wins} main={main_wins}"
    );
    assert_eq!(w1_wins + w2_wins + main_wins, 20);
}

/// Deterministic in-process twin of S3b lift-gate row 7(b) yielding variant
/// (#17765): when a busy Green worker is runnable (`thread-yield`) and main is
/// idle in `read_char` (`inhibit-quit nil`), a single `C-g` must interrupt the
/// yielding worker rather than being stolen by main's `read_char`.
#[test]
fn green_yielding_worker_receives_cg_instead_of_idle_main_read_char() {
    let (mut main, publisher) = green_with_host_input();

    // 1. Deterministic worst-case race window: worker has already started,
    //    installed its `condition-case` handler, and yielded back to main
    //    (worker is `Wait::Runnable`), and `C-g` is raised right as main
    //    enters idle `read_char` (`inhibit-quit nil`).
    main.eval_str(
        "(progn \
           (setq w7b-stop nil w7b-ready nil) \
           (setq w7b-worker \
             (make-thread \
               (lambda () \
                 (condition-case e \
                     (let ((n 0)) \
                       (setq w7b-ready t) \
                       (while (and (not w7b-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'worker-quit e)))) \
               \"yielding-w\")) \
           (while (not w7b-ready) (thread-yield)))",
    )
    .expect("spawn yielding worker and wait for condition-case entry");

    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit");
    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(120)))
        .expect("idle read_char must not error");
    let saved_quit_flag = main.quit_flag_value();
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w7b-stop t)").expect("stop fallback");
    let worker_val = eval_printed(&mut main, "(thread-join w7b-worker)");
    assert_eq!(
        read_res, None,
        "idle main read_char must hand C-g to the runnable yielding worker instead of synthesizing 7 (worker={worker_val})"
    );
    assert_eq!(
        worker_val, "(worker-quit (quit))",
        "yielding worker must catch (quit)"
    );
    assert!(!main.quit_requested.is_requested());
    assert!(saved_quit_flag.is_nil());

    // Follow-up key is delivered cleanly to main.
    publisher
        .send(InputEvent::key_press(KeyEvent::char('y')))
        .expect("queue follow-up y");
    assert_eq!(
        main.read_char_with_timeout(Some(Duration::from_millis(200)))
            .expect("read follow-up y"),
        Some(neovm_value::value::Value::fixnum(b'y' as i64))
    );

    // 2. 20x async cross-thread C-g while worker yields every 4096 iterations
    //    (matching `s3b_7b_cg_interrupts_busy_green_worker_yielding`).
    //    Synchronize on `w7b-ready` set inside `condition-case` before
    //    spawning the sender so `C-g` never races thread startup (a quit
    //    delivered before the worker installs its handler terminates the
    //    worker via `record_thread_error`, leaving `thread-join` = nil per
    //    GNU `src/thread.c:747-758,818,1134-1143`).
    for run in 0..20 {
        let quit = main.quit_requested.clone();
        let publisher = publisher.clone();
        main.eval_str(
            "(progn \
               (setq w7b-stop nil w7b-ready nil) \
               (setq w7b-worker \
                 (make-thread \
                   (lambda () \
                     (condition-case e \
                         (let ((n 0) (wt0 (float-time))) \
                           (setq w7b-ready t) \
                           (while (and (not w7b-stop) (< (- (float-time) wt0) 2.0)) \
                             (setq n (1+ n)) \
                             (when (= (logand n 4095) 0) (thread-yield))) \
                           'completed) \
                       (quit (list 'worker-quit e)))) \
                   \"yielding-w-4096\")) \
               (while (not w7b-ready) (thread-yield)))",
        )
        .expect("spawn 4096-yielding worker and wait for condition-case entry");
        let sender = std::thread::spawn(move || {
            quit.request();
            publisher.notify_wake().expect("wake evaluator for quit");
        });
        let mut read_res = main
            .read_char_with_timeout(Some(Duration::from_millis(120)))
            .expect("idle read_char");
        sender.join().unwrap();
        // On a loaded host the read can time out before the sender or the
        // worker has run. Main stays idle until the worker has taken the C-g;
        // otherwise the evaluation below, on main, would take it.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while read_res.is_none()
            && main.quit_requested.is_requested()
            && std::time::Instant::now() < deadline
        {
            read_res = main
                .read_char_with_timeout(Some(Duration::from_millis(20)))
                .expect("idle read_char");
        }
        main.eval_str("(setq w7b-stop t)").expect("stop fallback");
        let worker_val = eval_printed(&mut main, "(thread-join w7b-worker)");
        assert_eq!(
            read_res, None,
            "run {run}: idle main read_char stole C-g from yielding worker (worker={worker_val})"
        );
        assert_eq!(
            worker_val, "(worker-quit (quit))",
            "run {run}: yielding worker must catch (quit)"
        );
    }
}

/// Direct repro of the traced 7(b) yielding failure backtrace (`wait/mod.rs:1467`):
/// when `command_loop_1` binds `inhibit-quit = t` around `read_key_sequence`
/// and Main enters `wait_for_command_input` (GNU `read_kbd < 0`,
/// `src/process.c:5396-5402`), `wait_reading_process_output` must NOT call
/// `maybe_quit()` and drain `quit_requested` into `Vquit_flag` — it must
/// preserve `quit_requested` for `try_synthesize_quit_char_for_read_char`'s
/// atomic `QuitClaim`.
#[test]
fn green_wait_for_command_input_read_kbd_neg_does_not_drain_quit_requested() {
    use neovm_eval::emacs_core::eval::input_hooks::CommandInputWaitOutcome;
    use neovm_system::emacs_core::wait::WaitContextExt;

    let (mut main, publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq w5-stop nil) \
           (setq w5-worker \
             (make-thread \
               (lambda () \
                 (condition-case e \
                     (let ((n 0)) \
                       (while (and (not w5-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'worker-quit e)))) \
               \"w5-wait-preserve\")) \
           (thread-yield))",
    )
    .expect("spawn yielding worker and park it runnable");

    // Mirror `command_loop_1` (`command_loop.rs:636`): bind `inhibit-quit` to t
    // around the command-loop input wait.
    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit");

    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit");
    let outcome = main
        .wait_for_command_input(Some(Instant::now() + Duration::from_millis(80)))
        .expect("wait_for_command_input must return InputPending, not signal");
    let still_requested = main.quit_requested.is_requested();
    let quit_flag_still_nil = main.raw_quit_flag_value().is_nil();

    main.unbind_to(specpdl_count);
    main.quit_requested.clear();
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-stop t)").expect("stop worker");
    let _ = eval_printed(&mut main, "(thread-join w5-worker)");

    assert_eq!(outcome, CommandInputWaitOutcome::InputPending);
    assert!(
        still_requested,
        "read_kbd < 0 wait must preserve quit_requested for read_char's QuitClaim instead of draining it in maybe_quit_slow"
    );
    assert!(
        quit_flag_still_nil,
        "read_kbd < 0 wait must not drain quit_requested into per-Context raw quit_flag before QuitClaim runs"
    );
}

/// Companion to `green_wait_for_command_input_read_kbd_neg_does_not_drain_quit_requested`:
/// `read_char`'s preliminary redisplay/service pass (`service_read_char_preliminary_redisplay`,
/// GNU `keyboard.c:2693-2721`) must likewise preserve `quit_requested` under
/// `command_loop_1`'s `inhibit-quit = t` binding instead of draining it into `Vquit_flag`.
#[test]
fn green_read_char_preliminary_redisplay_does_not_drain_quit_requested() {
    use neovm_eval::emacs_core::eval::keyboard::{IdleTransitionPolicy, ReadCharRedisplayPhase};
    use neovm_system::emacs_core::wait::WaitContextExt;

    let (mut main, _publisher) = green_with_host_input();
    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    main.quit_requested.request();
    main.service_read_char_preliminary_redisplay(
        IdleTransitionPolicy::Manage,
        ReadCharRedisplayPhase::Preliminary,
    )
    .expect("preliminary redisplay must not signal");
    let still_requested = main.quit_requested.is_requested();
    let quit_flag_still_nil = main.raw_quit_flag_value().is_nil();

    main.unbind_to(specpdl_count);
    main.quit_requested.clear();
    main.set_quit_flag_value(neovm_value::value::Value::NIL);

    assert!(
        still_requested,
        "read_char preliminary service must preserve quit_requested for QuitClaim"
    );
    assert!(
        quit_flag_still_nil,
        "read_char preliminary service must not drain quit_requested into per-Context raw quit_flag"
    );
}

/// Direct repro of `command_loop_1`'s `inhibit-quit = t` binding around
/// `read_char`: even with `inhibit-quit = t` on Main (as `command_loop_1`
/// binds at `command_loop.rs:636`), an idle Main in `read_char` must still
/// offer a pending `C-g` to a `Wait::Runnable` yielding worker via `QuitClaim`.
#[test]
fn green_command_loop_inhibit_quit_read_char_offers_cg_to_runnable_peer() {
    let (mut main, publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq w5-inh-stop nil) \
           (setq w5-inh-worker \
             (make-thread \
               (lambda () \
                 (condition-case e \
                     (let ((n 0)) \
                       (while (and (not w5-inh-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'worker-quit e)))) \
               \"w5-inhibit-quit-main\")) \
           (thread-yield))",
    )
    .expect("spawn yielding worker and park it runnable");

    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit");
    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(120)))
        .expect("idle read_char under command_loop inhibit-quit must not error");
    let saved_quit_flag = main.quit_flag_value();
    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-inh-stop t)")
        .expect("stop fallback");
    let worker_val = eval_printed(&mut main, "(thread-join w5-inh-worker)");

    assert_eq!(
        read_res, None,
        "command_loop inhibit-quit read_char must offer C-g to runnable peer instead of synthesizing 7 (worker={worker_val})"
    );
    assert_eq!(
        worker_val, "(worker-quit (quit))",
        "yielding worker must catch (quit)"
    );
    assert!(!main.quit_requested.is_requested());
    assert!(saved_quit_flag.is_nil());
}

/// Seam row (i): `before_quit_claim` raises `request()` at the exact point of
/// r4's gate/take window while a peer is `Wait::Runnable`. On r4, the gate read
/// saw `false`, the hook raised, and `take_count()` synthesized 7 on Main (RED).
/// On r5, `Control::claim_quit_for_idle_reader` atomically observes the raise
/// and runnable peer together (`PeerOwns`) and yields so the peer catches `(quit)`.
#[test]
fn green_before_quit_claim_seam_raises_cg_while_peer_runnable_offers_to_peer() {
    let (mut main, _publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq w5-seam-stop nil) \
           (setq w5-seam-worker \
             (make-thread \
               (lambda () \
                 (condition-case e \
                     (let ((n 0)) \
                       (while (and (not w5-seam-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'worker-quit e)))) \
               \"w5-seam-peer\")) \
           (thread-yield))",
    )
    .expect("spawn yielding worker and park it runnable");

    let producer = main.quit_requested.clone();
    let mut fired = false;
    main.set_before_quit_claim_for_test(Some(Box::new(move || {
        if !fired {
            fired = true;
            producer.request();
        }
    })));
    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(120)))
        .expect("idle read_char must not error");
    main.set_before_quit_claim_for_test(None);

    let saved_quit_flag = main.quit_flag_value();
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-seam-stop t)")
        .expect("stop fallback");
    let worker_val = eval_printed(&mut main, "(thread-join w5-seam-worker)");

    assert_eq!(
        read_res, None,
        "C-g raised at before_quit_claim seam while peer is runnable must be offered to peer, not synthesized on Main (worker={worker_val})"
    );
    assert_eq!(
        worker_val, "(worker-quit (quit))",
        "yielding worker must catch (quit)"
    );
    assert!(!main.quit_requested.is_requested());
    assert!(saved_quit_flag.is_nil());
}

/// Seam row (ii): `before_quit_claim` raises `request()` with NO runnable peer;
/// Main owns the press (`MainOwns { presses: 1 }`) and synthesizes `quit-char` (7).
#[test]
fn green_before_quit_claim_seam_raises_cg_with_no_runnable_peer_main_synthesizes() {
    let (mut main, _publisher) = green_with_host_input();
    let producer = main.quit_requested.clone();
    let mut fired = false;
    main.set_before_quit_claim_for_test(Some(Box::new(move || {
        if !fired {
            fired = true;
            producer.request();
        }
    })));
    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(120)))
        .expect("idle read_char must not error");
    main.set_before_quit_claim_for_test(None);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);

    assert_eq!(
        read_res,
        Some(neovm_value::value::Value::fixnum(7)),
        "with no runnable peer, Main must claim and synthesize quit-char (7)"
    );
    assert!(!main.quit_requested.is_requested());
}

/// Seam row (iii): `PeerOwns` yields to a runnable peer that inhibits quit
/// (`inhibit-quit t`); Main re-enters and terminates cleanly by synthesizing
/// `quit-char` (7) without livelock.
#[test]
fn green_quit_claim_peer_inhibiting_quit_terminates_main_synthesizes() {
    let (mut main, publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq w5-inhibit-stop nil) \
           (setq w5-inhibit-worker \
             (make-thread \
               (lambda () \
                 (let ((inhibit-quit t) (n 0)) \
                   (while (and (not w5-inhibit-stop) (< n 200000)) \
                     (setq n (1+ n)) \
                     (thread-yield)) \
                   'inhibited-done)) \
               \"w5-inhibit-peer\")) \
           (thread-yield))",
    )
    .expect("spawn inhibit-quit yielding worker");

    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit");
    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(200)))
        .expect("read_char must terminate without livelock");
    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-inhibit-stop t)")
        .expect("stop peer");
    let worker_val = eval_printed(&mut main, "(thread-join w5-inhibit-worker)");

    assert_eq!(
        read_res,
        Some(neovm_value::value::Value::fixnum(7)),
        "when runnable peer inhibits quit, Main must synthesize 7 without livelock"
    );
    assert_eq!(worker_val, "inhibited-done");
}

/// Seam row (iv): per-epoch offer, not once-ever. Peer catches quit #1 (epoch E)
/// and resumes yielding; a second `C-g` press (epoch E+1) while Main is idle in
/// `read_char` (with `command_loop_1`'s `inhibit-quit = t`) earns a fresh
/// `PeerOwns` offer and interrupts the peer a second time.
#[test]
fn green_quit_claim_new_press_earns_fresh_offer_to_runnable_peer() {
    let (mut main, publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq w5-epoch-stop nil) \
           (setq w5-epoch-quits 0) \
           (setq w5-epoch-worker \
             (make-thread \
               (lambda () \
                 (while (and (not w5-epoch-stop) (< w5-epoch-quits 2)) \
                   (condition-case _ \
                       (let ((n 0)) \
                         (while (and (not w5-epoch-stop) (< n 200000)) \
                           (setq n (1+ n)) \
                           (thread-yield))) \
                     (quit (setq w5-epoch-quits (1+ w5-epoch-quits)) \
                           (thread-yield)))) \
                 w5-epoch-quits) \
               \"w5-epoch-peer\")) \
           (thread-yield))",
    )
    .expect("spawn two-quit yielding worker");

    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    // Epoch E: first C-g press -> offered to peer.
    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit 1");
    let read_1 = main
        .read_char_with_timeout(Some(Duration::from_millis(100)))
        .expect("read_char 1");
    let quits_after_1 = eval_printed(&mut main, "w5-epoch-quits");

    // Epoch E+1: second C-g press -> fresh offer to peer.
    main.quit_requested.request();
    publisher.notify_wake().expect("wake for quit 2");
    let read_2 = main
        .read_char_with_timeout(Some(Duration::from_millis(100)))
        .expect("read_char 2");

    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-epoch-stop t)").expect("stop peer");
    let worker_val = eval_printed(&mut main, "(thread-join w5-epoch-worker)");

    assert_eq!(read_1, None, "press 1 must go to runnable peer, not Main");
    assert_eq!(quits_after_1, "1", "peer must have caught press 1");
    assert_eq!(
        read_2, None,
        "press 2 (epoch+1) must earn a fresh PeerOwns offer, not be taken by Main"
    );
    assert_eq!(worker_val, "2", "peer must have caught both quit epochs");
}

/// Post-lift follow-up (#17846 / #17863): GNU `wait_reading_process_output`
/// runs `timer_check()` (`src/process.c:5490`) with Main holding the global
/// lock, `waiting_for_input = false`, and `specbind(Qinhibit_quit, Qt)`
/// (`src/keyboard.c:4872`). When a `C-g` arrives while Main is actively
/// executing a timer callback inside `read_char`, Main is the lock holder and
/// owns the quit: the timer's bytecode `maybe_quit()` drains `quit_requested`
/// into `Vquit_flag = t` (without signalling, due to `inhibit-quit`),
/// `read_char` synthesizes `quit-char` (7), and a `Wait::Runnable` yielding
/// worker never sees `(quit)`.
#[test]
fn green_main_timer_callback_owns_cg_instead_of_runnable_peer() {
    let (mut main, publisher) = green_with_host_input();
    let dir = tempfile::tempdir().expect("create tempdir for timer synchronization");
    let entered_path = dir.path().join("timer-entered");
    let entered_lisp = entered_path
        .to_str()
        .expect("utf8 tempdir path")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");

    main.eval_str(&format!(
        "(progn \
           (setq w5-timer-stop nil \
                 w5-timer-saw-qf nil \
                 w5-timer-entered-path \"{entered_lisp}\") \
           (setq w5-timer-worker \
             (make-thread \
               (lambda () \
                 (condition-case e \
                     (let ((n 0)) \
                       (while (and (not w5-timer-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'worker-quit e)))) \
               \"w5-timer-peer\")) \
           (thread-yield) \
           (run-at-time 0 nil \
             (lambda () \
               (write-region \"in\\n\" nil w5-timer-entered-path nil 'silent) \
               (let ((i 0)) \
                 (while (and (not quit-flag) (< i 5000000)) \
                   (setq i (1+ i)))) \
               (setq w5-timer-saw-qf quit-flag))))"
    ))
    .expect("spawn yielding peer and schedule Main timer callback");

    let quit = main.quit_requested.clone();
    let wake_pub = publisher.clone();
    let watch_path = entered_path.clone();
    let producer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !watch_path.exists() {
            assert!(
                Instant::now() < deadline,
                "Main timer callback never wrote entered marker"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        quit.request();
        wake_pub.notify_wake().expect("wake evaluator for quit");
    });

    // Mirror `command_loop_1` (`command_loop.rs:636`): bind `inhibit-quit = t`
    // around `read_char`.
    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    let read_res = main
        .read_char_with_timeout(Some(Duration::from_secs(5)))
        .expect("read_char must return synthesized quit-char (7), not signal");
    producer.join().expect("join quit producer thread");

    let timer_saw_qf = eval_printed(&mut main, "w5-timer-saw-qf");
    let still_requested = main.quit_requested.is_requested();
    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq w5-timer-stop t)")
        .expect("stop yielding peer");
    let worker_val = eval_printed(&mut main, "(thread-join w5-timer-worker)");

    assert_eq!(
        timer_saw_qf, "t",
        "Main's running timer callback must drain quit_requested into Vquit_flag = t"
    );
    assert_eq!(
        read_res,
        Some(neovm_value::value::Value::fixnum(7)),
        "Main must own the C-g raised during its timer callback and synthesize 7 (worker={worker_val})"
    );
    assert!(!still_requested);
    assert_eq!(
        worker_val, "completed",
        "runnable yielding peer must not observe a C-g already owned by Main's timer callback"
    );
}

/// #18052 RED-first: Thread A polling `quit-flag` under `(let ((inhibit-quit t)) ...)`
/// must see `t` WITHOUT draining `quit_requested` out of the shared World into
/// `obarray[quit-flag]` / per-Context `quit_flag`. When Thread A yields, runnable
/// Thread B (without `inhibit-quit`) catches `(quit)` and idle Main in `read_char`
/// never steals `C-g` as `quit-char` (7) — matching attested GNU 31.1 Probe 2.
#[test]
fn green_worker_inhibit_quit_poll_leaves_cg_for_runnable_peer_not_idle_main() {
    let (mut main, publisher) = green_with_host_input();
    let dir = tempfile::tempdir().expect("create tempdir for inhibit-quit peer test");
    let a_in_path = dir.path().join("a-in-inhibit");
    let a_in_lisp = a_in_path
        .to_str()
        .expect("utf8 tempdir path")
        .replace('\\', "\\\\")
        .replace('"', "\\\"");

    let quit = main.quit_requested.clone();
    let wake_pub = publisher.clone();
    let watch_path = a_in_path.clone();
    let producer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !watch_path.exists() {
            assert!(
                Instant::now() < deadline,
                "Thread A never entered inhibit-quit loop"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        quit.request();
        wake_pub.notify_wake().expect("wake evaluator for quit");
    });

    main.eval_str(&format!(
        "(progn \
           (setq p2-a-done nil p2-stop nil p2-a-saw-qf nil \
                 p2-a-in-path \"{a_in_lisp}\") \
           (setq p2-thread-b \
             (make-thread \
               (lambda () \
                 (condition-case err \
                     (progn \
                       (while (and (not p2-a-done) (not p2-stop)) \
                         (thread-yield)) \
                       (let ((n 0)) \
                         (while (and (not p2-stop) (< n 200000)) \
                           (setq n (1+ n)) \
                           (thread-yield))) \
                       'completed) \
                   (quit (list 'caught-quit (car err))))) \
               \"p2-thread-b\")) \
           (setq p2-thread-a \
             (make-thread \
               (lambda () \
                 (let ((inhibit-quit t)) \
                   (write-region \"in\\n\" nil p2-a-in-path nil 'silent) \
                   (let ((n 0)) \
                     (while (and (not quit-flag) (< n 5000000)) \
                       (setq n (1+ n)))) \
                   (setq p2-a-saw-qf (and quit-flag t)) \
                   (setq p2-a-done t) \
                   (while (not p2-stop) (thread-yield))) \
                 'a-done) \
               \"p2-thread-a\")))"
    ))
    .expect("spawn Thread A (inhibit-quit) and Thread B (runnable peer)");

    // Mirror `command_loop_1`: bind `inhibit-quit = t` around `read_char`.
    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(250)))
        .expect("read_char must not signal under inhibit-quit");
    producer.join().expect("join quit producer thread");

    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq p2-stop t)").expect("stop workers");
    let a_saw_qf = eval_printed(&mut main, "p2-a-saw-qf");
    let b_outcome = eval_printed(&mut main, "(thread-join p2-thread-b)");
    let _ = eval_printed(&mut main, "(thread-join p2-thread-a)");

    assert_eq!(
        a_saw_qf, "t",
        "Thread A polling quit-flag under inhibit-quit must observe t"
    );
    assert_eq!(
        read_res, None,
        "idle Main in read_char must NOT steal C-g from runnable Thread B (b_outcome={b_outcome})"
    );
    assert_eq!(
        b_outcome, "(caught-quit quit)",
        "runnable Thread B must catch (quit) once Thread A yields"
    );
}

/// #18052 RED-first: reproduces the exact `s3b_7b` redisplay-theft interleaving
/// on demand. Main is idle in `read_char` (under `inhibit-quit = t`) with a
/// runnable yielding worker; an async non-timer wake runs `maybe_quit()` under
/// `inhibit-quit = t` (as `redisplay()` does after `ImageStateChanged`) while a
/// `C-g` is pending. `maybe_quit()` must NOT drain `quit_requested` into
/// `main.quit_flag`, so `try_synthesize_quit_char_for_read_char` still arbitrates
/// via `Control::claim_quit_for_idle_reader` and yields `C-g` to the worker.
#[test]
fn green_idle_main_inhibit_quit_maybe_quit_does_not_steal_cg_from_runnable_peer() {
    let (mut main, publisher) = green_with_host_input();
    main.eval_str(
        "(progn \
           (setq s3b-rd-stop nil) \
           (setq s3b-rd-worker \
             (make-thread \
               (lambda () \
                 (condition-case err \
                     (let ((n 0)) \
                       (while (and (not s3b-rd-stop) (< n 200000)) \
                         (setq n (1+ n)) \
                         (thread-yield)) \
                       'completed) \
                   (quit (list 'caught-quit (car err))))) \
               \"s3b-rd-worker\")) \
           (thread-yield))",
    )
    .expect("spawn runnable yielding worker");

    let specpdl_count = main.specpdl().len();
    main.try_specbind_or_unwind_to(
        specpdl_count,
        neovm_value::intern::intern("inhibit-quit"),
        neovm_value::value::Value::T,
    )
    .expect("bind inhibit-quit like command_loop_1");

    // Simulate `C-g` landing right before an idle-wake `redisplay()` calls
    // `maybe_quit()` under `inhibit-quit = t` inside `read_char`.
    main.quit_requested.request();
    main.maybe_quit()
        .expect("maybe_quit under inhibit-quit must not signal");
    publisher.notify_wake().expect("wake evaluator");

    let read_res = main
        .read_char_with_timeout(Some(Duration::from_millis(200)))
        .expect("read_char must not signal");

    main.unbind_to(specpdl_count);
    main.set_quit_flag_value(neovm_value::value::Value::NIL);
    main.eval_str("(setq s3b-rd-stop t)")
        .expect("stop yielding worker");
    let worker_outcome = eval_printed(&mut main, "(thread-join s3b-rd-worker)");

    assert_eq!(
        read_res, None,
        "Main must NOT steal C-g after an inhibit-quit maybe_quit() poll (worker={worker_outcome})"
    );
    assert_eq!(
        worker_outcome, "(caught-quit quit)",
        "runnable yielding worker must catch (quit)"
    );
}

/// #18052 SF2: `do-auto-save` running on Main (e.g. from `read_char`'s idle
/// auto-save path) while a `ParallelActive` peer holds a pending `C-g` press
/// must use `save_and_clear_raw_quit_flag` / `restore_raw_quit_flag` so it
/// never steals, moves to Main, or erases the peer's press and never resets
/// `force_quit_count`.
#[test]
fn sf2_do_auto_save_on_main_preserves_parallel_peer_press_and_force_quit_count() {
    let (mut main, _publisher) = green_with_host_input();
    main.register_parallel_peer_for_test(42);
    assert!(main.has_parallel_active_peer());

    // Simulate a prior force_quit_count + a pending C-g press owned by the
    // ParallelActive peer while Main sits idle in read_char.
    main.quit_requested.record_force_quit_press(true);
    main.quit_requested.request();
    let fqc_before = main.quit_requested.force_quit_count_for_test();
    assert_eq!(fqc_before, 1);

    let prev_idle = main.set_read_char_idle_state(true);
    main.run_main_lisp_in_read_char(|ctx| {
        ctx.eval_str(
            r#"(let ((auto-save-hook (list (lambda () (+ 1 2)))))
                 (do-auto-save t))"#,
        )
        .expect("do-auto-save on Main must succeed without stealing peer C-g");
    });
    main.set_read_char_idle_state(prev_idle);

    assert!(
        main.raw_quit_flag_value().is_nil(),
        "SF2: do-auto-save must not copy ParallelActive peer's projected press into Main's raw quit-flag"
    );
    assert_eq!(
        main.quit_requested.observe().pending,
        1,
        "SF2: do-auto-save must leave ParallelActive peer's pending press intact"
    );
    assert_eq!(
        main.quit_requested.force_quit_count_for_test(),
        fqc_before,
        "SF2: do-auto-save must not reset force_quit_count"
    );

    // Peer (non-Main handle) still observes and consumes its pending C-g.
    let peer_req = main.quit_requested.with_non_main_owner(true);
    let _ = main.set_read_char_idle_state(true);
    assert_eq!(peer_req.owned_pending(), 1);
    assert_eq!(peer_req.take_owned_pending(), 1);
    main.unregister_parallel_peer_for_test(42);
}

/// #18052 r5 Finding A: a timer callback running on Main inside
/// `run_main_lisp_in_read_char` while a `ParallelActive` peer holds a pending
/// `C-g` press `P` MUST observe `quit-flag == nil` (matching `maybe_quit()` not
/// quitting), MUST NOT destroy `P` via `(unwind-protect nil (error "x"))`, and
/// MUST NOT destroy `P` via `(setq quit-flag nil)` or `(setq quit-flag t)` —
/// while a brand-new `C-g` press `M` landing during the timer IS visible to and
/// consumed by Main alone without disturbing `P`.
#[test]
fn r5_a_main_timer_unwind_and_setq_preserve_parallel_peer_press() {
    let (mut main, _publisher) = green_with_host_input();
    main.register_parallel_peer_for_test(43);
    assert!(main.has_parallel_active_peer());

    // Peer owns 1 pending press P before Main's timer callback starts.
    main.quit_requested.request();
    let prev_idle = main.set_read_char_idle_state(true);
    main.run_main_lisp_in_read_char(|ctx| {
        // 1. Reader invariant (QUITP): quit-flag reads nil in Lisp (matches maybe_quit).
        assert_eq!(
            eval_printed(ctx, "quit-flag"),
            "nil",
            "Finding A: timer must read quit-flag as nil when only peer press P is pending"
        );
        // 2. Nonlocal unwind-protect cleanup must NOT suspend or destroy P.
        ctx.eval_str(r#"(condition-case nil (unwind-protect nil (error "x")) (error nil))"#)
            .expect("timer condition-case handles cleanup error");
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "Finding A: timer unwind-protect cleanup nonlocal exit must NOT destroy peer press P"
        );
        // 3. Lisp `(setq quit-flag nil)` and `(setq quit-flag t)` under
        //    `inhibit-quit = t` must NOT destroy P.
        ctx.set_inhibit_quit_value(neovm_value::value::Value::T);
        ctx.eval_str("(setq quit-flag nil)").unwrap();
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "Finding A: timer (setq quit-flag nil) must NOT destroy peer press P"
        );
        ctx.eval_str("(setq quit-flag t)").unwrap();
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "Finding A: timer (setq quit-flag t) must NOT destroy peer press P"
        );
        ctx.eval_str("(setq quit-flag nil)").unwrap();
        assert_eq!(ctx.quit_requested.observe().pending, 1);

        // 4. A NEW press M arriving during the timer IS visible to Main and
        //    overwritten by `(setq quit-flag nil)` WITHOUT touching P!
        ctx.quit_requested.request();
        assert_eq!(ctx.quit_requested.observe().pending, 2);
        assert_eq!(
            eval_printed(ctx, "quit-flag"),
            "t",
            "Finding A: new press M landing during timer must project as t on Main"
        );
        ctx.eval_str("(setq quit-flag nil)").unwrap();
        assert_eq!(
            ctx.quit_requested.observe().pending,
            1,
            "Finding A: clearing M in timer must leave peer press P untouched"
        );
        ctx.set_inhibit_quit_value(neovm_value::value::Value::NIL);
    });
    main.set_read_char_idle_state(prev_idle);

    assert_eq!(
        main.quit_requested.observe().pending,
        1,
        "Finding A: peer press P must survive entire timer callback"
    );
    assert!(main.raw_quit_flag_value().is_nil());
    let peer_req = main.quit_requested.with_non_main_owner(true);
    let _ = main.set_read_char_idle_state(true);
    assert_eq!(peer_req.take_owned_pending(), 1);
    main.set_read_char_idle_state(prev_idle);
    main.unregister_parallel_peer_for_test(43);
}

/// #18052 r5 Finding B: `report_command_error` (GNU `cmd_error_internal`,
/// `command_error.rs:44`) running on Main during a read_char callback while a
/// `ParallelActive` peer holds a pending `C-g` press `P` MUST preserve `P` and
/// `force_quit_count` (while on single-thread Main without a peer baseline,
/// `report_command_error` clears Main's own pending `C-g` press).
#[test]
fn r5_b_command_error_on_main_preserves_parallel_peer_press_and_clears_owned_press() {
    let (mut main, _publisher) = green_with_host_input();
    main.register_parallel_peer_for_test(44);
    assert!(main.has_parallel_active_peer());

    // Peer holds 1 press + force_quit_count == 1 while Main runs a callback
    // that hits `report_command_error`.
    main.quit_requested.record_force_quit_press(true);
    main.quit_requested.request();
    let prev_idle = main.set_read_char_idle_state(true);
    main.run_main_lisp_in_read_char(|ctx| {
        ctx.eval_str("(setq command-error-function (lambda (_data _ctx _sig) nil))")
            .unwrap();
        ctx.report_command_error(
            neovm_value::value::Value::symbol("error"),
            "timer",
            neovm_eval::emacs_core::eval::CommandErrorQuitPolicy::RestoreBinding,
        )
        .expect("report_command_error succeeds");
    });
    main.set_read_char_idle_state(prev_idle);

    assert_eq!(
        main.quit_requested.observe().pending,
        1,
        "Finding B: report_command_error during Main callback must NOT erase peer press"
    );
    assert_eq!(
        main.quit_requested.force_quit_count_for_test(),
        1,
        "Finding B: report_command_error must NOT clobber peer force_quit_count"
    );

    // Drain peer press and unregister peer; on single-thread Main (no peer
    // baseline), `report_command_error` DOES clear Main's own pending press.
    assert_eq!(main.quit_requested.take_count(), 1);
    main.unregister_parallel_peer_for_test(44);
    main.quit_requested.request();
    assert_eq!(main.quit_requested.owned_pending(), 1);
    main.report_command_error(
        neovm_value::value::Value::symbol("error"),
        "main",
        neovm_eval::emacs_core::eval::CommandErrorQuitPolicy::ResetTopLevel,
    )
    .expect("single-thread report_command_error succeeds");
    assert_eq!(
        main.quit_requested.observe().pending,
        0,
        "Finding B: single-thread report_command_error must clear Main's owned press"
    );
}

/// #18052 r6 Finding F5: `do-auto-save` (`fileio.c:6355-6356, 6512`) running on
/// single-thread Main when Main owns a pending `C-g` press under `inhibit-quit`
/// MUST make `quit-flag` read `nil` inside `auto-save-hook` and restore
/// `quit-flag = t` on normal return (while SF2 still preserves a peer's press).
#[test]
fn r6_f5_do_auto_save_hides_owned_quit_flag_inside_auto_save_hook() {
    let (mut ctx, _publisher) = green_with_host_input();
    ctx.set_inhibit_quit_value(neovm_value::value::Value::T);
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_flag_value(), neovm_value::value::Value::T);

    let out = ctx
        .eval_str(
            r#"(let ((seen 'unset))
                 (let ((auto-save-hook (list (lambda () (setq seen quit-flag)))))
                   (do-auto-save t))
                 (list seen quit-flag))"#,
        )
        .expect("do-auto-save under inhibit-quit with owned C-g");
    assert_eq!(
        print_value(&out),
        "(nil t)",
        "F5: do-auto-save must present quit-flag == nil inside auto-save-hook and restore t on normal return"
    );
}

/// #18052 r6 Finding F2d: `input-pending-p` (GNU `keyboard.c:8052` checks
/// `Vquit_flag`) MUST return `nil` inside an `unwind-protect` cleanup that
/// suspended an outer `C-g`, AND return `nil` on a non-Main owner whose press
/// is deferred to Main.
#[test]
fn r6_f2d_input_pending_p_respects_unwind_suspension_and_main_deferral() {
    let (mut ctx, _publisher) = green_with_host_input();
    ctx.set_inhibit_quit_value(neovm_value::value::Value::T);

    // 1. Inside unwind-protect cleanup, outer C-g is suspended -> input-pending-p == nil,
    //    and after cleanup returns -> input-pending-p == t.
    ctx.quit_requested.request();
    let res = ctx
        .eval_str(
            r#"(let ((in-cleanup 'unset))
                 (unwind-protect nil
                   (setq in-cleanup (input-pending-p)))
                 (list in-cleanup (input-pending-p)))"#,
        )
        .expect("input-pending-p in unwind-protect cleanup");
    assert_eq!(
        print_value(&res),
        "(nil t)",
        "F2d: input-pending-p must be nil inside unwind cleanup and t after"
    );

    // 2. Non-Main owner while Main owns keyboard quit -> input-pending-p == nil
    //    for an undrained C-g press in QuitRequest (reset raw quit-flag first
    //    so Part 1's drained raw `t` does not carry over; call builtin directly
    //    so `eval_str`'s `setup_thread_locals` does not re-tag Main's GreenSeat).
    ctx.overwrite_owned_quit_flag(neovm_value::value::Value::NIL);
    ctx.quit_requested = ctx.quit_requested.with_non_main_owner(true);
    ctx.quit_requested.set_main_owns_keyboard_quit(true);
    neovm_value::quit::install_quit_requested_tls(ctx.quit_requested.clone());
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 0);
    let deferred = crate::emacs_core::keyboard::builtin_input_pending_p(&mut ctx, &[])
        .expect("input-pending-p on deferred worker");
    assert!(
        deferred.is_nil(),
        "F2d: input-pending-p must be nil on a worker whose C-g is deferred to Main"
    );
    // Once Main yields keyboard-quit ownership, the same non-Main owner sees t.
    ctx.quit_requested.set_main_owns_keyboard_quit(false);
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    let owned = crate::emacs_core::keyboard::builtin_input_pending_p(&mut ctx, &[])
        .expect("input-pending-p once worker owns C-g");
    assert!(
        owned.is_t(),
        "F2d: input-pending-p must be t once the non-Main owner owns the pending C-g"
    );
}

/// #18052 r6 Finding C2 (core throw-on-input writer):
/// `core/commands/keyboard/command_loop.rs:1352` (`interrupt_for_input_event_if_requested`)
/// MUST overwrite Main's undrained `C-g` press when `throw-on-input` fires on
/// incoming input, so no stale `C-g` survives the throw.
#[test]
fn r6_c2_core_interrupt_for_input_event_overwrites_main_owned_cg_press() {
    use crate::emacs_core::keyboard::CommandLoopHost;

    let (mut ctx, _publisher) = green_with_host_input();
    let tag = neovm_value::value::Value::symbol("r6-core-c2-tag");
    ctx.assign("throw-on-input", tag);
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);

    let ev = InputEvent::key_press(KeyEvent::char('a'));
    let flow = ctx
        .interrupt_for_input_event_if_requested(ev)
        .expect_err("interrupt_for_input_event_if_requested must throw throw-on-input tag");
    assert!(matches!(
        flow.kind(),
        neovm_value::error::FlowRef::Throw { .. }
    ));
    assert_eq!(
        ctx.quit_requested.observe().pending,
        0,
        "r6 C2: core interrupt_for_input_event_if_requested must consume Main's pending C-g press"
    );
    // Clear throw-on-input (as exiting `(catch 'tag (let ((throw-on-input 'tag)) ...))` does)
    // so `maybe_quit()` verifies no stale C-g press survived.
    ctx.assign("throw-on-input", neovm_value::value::Value::NIL);
    ctx.maybe_quit()
        .expect("r6 C2: no stale C-g press may survive core throw-on-input");
}

/// #18052 r6 Finding C1 (real `keyboard.rs::read_key_sequence_with_options` path):
/// Drives the real rejected-menu branch (`down-mouse-3` -> `x-popup-menu` -> `nil`
/// -> `last_read_menu_rejected = true` -> `keyboard.rs:4358-4359`) while Main owns
/// 1 undrained `C-g` press under `inhibit-quit = t`. Verifies the real path
/// consumes the undrained press and counts exactly 1 `force_quit_count` (a raw
/// write at `keyboard.rs:4358` would leave `pending == 1` and bump `force_quit_count`
/// to 2 on `maybe_quit()`).
#[test]
fn r6_c1_real_read_key_sequence_rejected_menu_overwrites_owned_cg() {
    let (mut ctx, _publisher) = green_with_host_input();
    neovm_eval::test_support::authority::set_noninteractive_for_test(&mut ctx, false);
    ctx.eval_str(
        r#"(progn
             (setq menu-prompting t)
             (defvar r6-c1-popup-called 0)
             (setq r6-c1-popup-called 0)
             (fset 'x-popup-menu
                   (lambda (_pos _menu)
                     (setq r6-c1-popup-called (1+ r6-c1-popup-called))
                     nil))
             (define-key global-map [down-mouse-3]
               (let ((m (make-sparse-keymap "R6C1")))
                 (define-key m [item] '("Item" . ignore))
                 m))
             t)"#,
    )
    .expect("setup rejected menu keymap");

    ctx.set_inhibit_quit_value(neovm_value::value::Value::T);
    ctx.quit_requested.request();
    assert_eq!(ctx.quit_requested.owned_pending(), 1);
    assert!(ctx.raw_quit_flag_value().is_nil());

    ctx.eval_str(
        "(setq unread-command-events (list (list 'down-mouse-3 (list (selected-window) 1 (cons 0 0) 0))))",
    )
    .expect("queue positional down-mouse-3 event");
    let (keys, _) = ctx
        .read_key_sequence_with_options(
            neovm_value::system_vocab::input::ReadKeySequenceOptions::default(),
        )
        .expect("rejected menu under inhibit-quit must not signal");
    assert!(
        keys.is_empty(),
        "r6 C1: rejected menu must return empty key sequence, got {keys:?}"
    );
    assert_eq!(
        ctx.eval_str("r6-c1-popup-called")
            .expect("read r6-c1-popup-called"),
        neovm_value::value::Value::fixnum(1),
        "r6 C1: test must have traversed keyboard.rs's real x-popup-menu rejected-menu branch"
    );
    assert_eq!(
        ctx.quit_requested.observe().pending,
        0,
        "r6 C1: rejected-menu branch must consume Main's undrained 1st press"
    );
    assert_eq!(ctx.raw_quit_flag_value(), neovm_value::value::Value::T);
    assert_eq!(
        ctx.quit_requested.force_quit_count_for_test(),
        1,
        "r6 C1: 1st C-g + rejected menu must count as 1 press, not 2 (no TTY emergency escape)"
    );
}
