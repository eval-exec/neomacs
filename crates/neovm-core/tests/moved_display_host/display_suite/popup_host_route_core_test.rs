//! S3b.1 class 5: interactive `x-popup-menu`, `x-popup-dialog`, help-echo
//! tooltip generation via menu help, and parked-worker non-blocking redisplay
//! route rows on the full `neovm-core` runtime.
//!
//! GNU Emacs 31.1 (`a360712c9d`) contract:
//! - `Fx_popup_menu` / `x_popup_menu_1` / `Fx_popup_dialog` (`src/menu.c:1110-1560`)
//!   have no thread check.
//! - Cancel semantics (`src/menu.c:1132-1153`, `src/xmenu.c:2154-2159`,
//!   `2426-2429`, `2863-2870`, `src/term.c:4193-4194`): cancelling `x-popup-menu`
//!   signals `(quit)` unless POSITION is a mouse/touch event (`MENU_FOR_CLICK`);
//!   cancelling `x-popup-dialog` always signals `(quit)`.

use super::*;
use crate::host_input::HostInputPublisher;
use neomacs_display_protocol::menu::MenuToken;
use neomacs_display_protocol::tooltip::TooltipGeneration;
use neovm_eval::emacs_core::eval::keyboard::{InputEvent, KeyEvent};
use neovm_eval::emacs_core::print::print_value;
use neovm_value::display_vocab::FrameId;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

#[derive(Default)]
struct CorePopupHostState {
    tooltip_generation: Cell<Option<u64>>,
    owns_native_menu_tooltips: Cell<bool>,
    owns_native_menu_tooltips_queries: Cell<u32>,
    visible_rows_queries: RefCell<Vec<(f32, f32, usize)>>,
    visible_rows_override: Cell<Option<usize>>,
    shown_popups: RefCell<Vec<PopupMenuRequest>>,
    hidden_popups: RefCell<Vec<MenuToken>>,
    fail_show_popup: Cell<bool>,
}

struct CoreRecordingPopupHost {
    state: Rc<CorePopupHostState>,
}

impl DisplayHost for CoreRecordingPopupHost {
    fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
        Ok(())
    }

    fn show_popup_menu(&mut self, menu: PopupMenuRequest) -> Result<(), String> {
        if self.state.fail_show_popup.get() {
            return Err("popup host refused".to_owned());
        }
        self.state.shown_popups.borrow_mut().push(menu);
        Ok(())
    }

    fn hide_popup_menu(&mut self, token: MenuToken) -> Result<(), String> {
        self.state.hidden_popups.borrow_mut().push(token);
        Ok(())
    }

    fn popup_menu_visible_rows(&self, x: f32, y: f32, entry_count: usize) -> Option<usize> {
        self.state
            .visible_rows_queries
            .borrow_mut()
            .push((x, y, entry_count));
        self.state.visible_rows_override.get()
    }

    fn owns_native_menu_tooltips(&self) -> bool {
        self.state
            .owns_native_menu_tooltips_queries
            .set(self.state.owns_native_menu_tooltips_queries.get() + 1);
        self.state.owns_native_menu_tooltips.get()
    }

    fn tooltip_generation(&self) -> Option<TooltipGeneration> {
        self.state
            .tooltip_generation
            .get()
            .map(TooltipGeneration::from_raw)
    }
}

fn hosted() -> (Context, Rc<CorePopupHostState>, HostInputPublisher, FrameId) {
    let mut ev = crate::test_utils::new_context();
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    ev.frame_manager_mut().select_frame(root);
    ev.frame_manager_mut()
        .get_mut(root)
        .unwrap()
        .set_window_system(Some(Value::symbol("neo")));
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut ev)
        .expect("green runtime starts");
    let tx = HostInputPublisher::install(&mut ev);
    let state = Rc::new(CorePopupHostState::default());
    ev.set_display_host(Box::new(CoreRecordingPopupHost {
        state: Rc::clone(&state),
    }));
    (ev, state, tx, root)
}

fn send_input(tx: &HostInputPublisher, event: InputEvent) {
    tx.send(event).expect("send test host input");
}

fn eval(ev: &mut Context, form: &str) -> String {
    match ev.eval_str(form) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn on_worker(form: &str) -> String {
    format!(
        "(thread-join (make-thread (lambda () \
           (condition-case e {form} \
             (error (list 'err (car (cdr e)))) \
             (quit (list 'quit e))))))"
    )
}

/// A worker's `x-popup-menu` selection queries `popup_menu_visible_rows`,
/// checks `owns_native_menu_tooltips`, presents the exact same popup request as
/// main, returns the selected entry, and hides the popup on teardown.
#[test]
fn a_worker_x_popup_menu_selection_matches_main() {
    let form = "(progn \
                  (setq tooltip-mode t) \
                  (x-popup-menu (list '(10 10) (selected-window)) \
                                '(\"R7\" (\"Pane\" (\"Alpha\" . alpha) (\"Beta\" . beta)))))";

    let (mut main_ev, main_state, main_tx, _main_root) = hosted();
    main_state.owns_native_menu_tooltips.set(true);
    main_state.visible_rows_override.set(Some(4));
    // Entries: [0] "R7" (label), [1] "Pane" (label), [2] "Alpha", [3] "Beta".
    send_input(
        &main_tx,
        InputEvent::MenuSelection {
            index: 2,
            token: None,
        },
    );
    let main_out = eval(&mut main_ev, form);
    assert_eq!(main_out, "alpha");
    let main_shown = main_state.shown_popups.borrow().clone();
    let main_visible_rows = main_state.visible_rows_queries.borrow().clone();
    let main_owns_queries = main_state.owns_native_menu_tooltips_queries.get();
    let main_hidden_len = main_state.hidden_popups.borrow().len();
    assert_eq!(main_shown.len(), 1);
    assert!(
        main_shown[0].tooltips.is_some(),
        "main builds menu tooltips when host owns native menu tooltips"
    );
    assert_eq!(main_hidden_len, 1);
    drop(main_ev);

    let (mut worker_ev, worker_state, worker_tx, _worker_root) = hosted();
    worker_state.owns_native_menu_tooltips.set(true);
    worker_state.visible_rows_override.set(Some(4));
    send_input(
        &worker_tx,
        InputEvent::MenuSelection {
            index: 2,
            token: None,
        },
    );
    let worker_out = eval(&mut worker_ev, &on_worker(form));
    assert_eq!(worker_out, main_out);
    let worker_shown = worker_state.shown_popups.borrow().clone();
    assert_eq!(worker_shown.len(), 1);
    assert_eq!(worker_shown[0].frame_id, main_shown[0].frame_id);
    assert_eq!(worker_shown[0].placement, main_shown[0].placement);
    assert_eq!(worker_shown[0].title, main_shown[0].title);
    assert_eq!(worker_shown[0].entries, main_shown[0].entries);
    assert_eq!(worker_shown[0].selected, main_shown[0].selected);
    assert_eq!(worker_shown[0].tooltips, main_shown[0].tooltips);
    assert_eq!(
        *worker_state.visible_rows_queries.borrow(),
        main_visible_rows
    );
    assert_eq!(
        worker_state.owns_native_menu_tooltips_queries.get(),
        main_owns_queries
    );
    assert_eq!(worker_state.hidden_popups.borrow().len(), main_hidden_len);
    assert_eq!(
        worker_state.hidden_popups.borrow()[0],
        worker_shown[0].token,
        "teardown hides the exact popup token that was shown"
    );
}

/// GNU `x-popup-menu` cancel semantics (`src/menu.c:1132-1153`,
/// `src/xmenu.c:2154-2159`, `src/term.c:4193-4194`):
/// - Non-click POSITION (`in-popup-worker.el`'s `'((10 10) WINDOW)`):
///   Escape / cancel signals `(quit)` on both main and worker.
/// - Click POSITION (`MENU_FOR_CLICK`, e.g. `(down-mouse-3 ...)`):
///   cancel returns `nil` on both main and worker.
#[test]
fn a_worker_x_popup_menu_escape_signals_quit_for_non_click_and_nil_for_click() {
    let non_click_form = "(x-popup-menu (list '(10 10) (selected-window)) \
                                        '(\"R7\" (\"Pane\" (\"Alpha\" . alpha) (\"Beta\" . beta))))";
    let click_form = "(x-popup-menu (list 'down-mouse-3 (list (selected-window) 1 '(10 . 10) 0)) \
                                    '(\"R7\" (\"Pane\" (\"Alpha\" . alpha) (\"Beta\" . beta))))";

    // Non-click + Escape key on main vs worker -> (quit (quit)).
    let (mut main_ev, _main_state, main_tx, main_root) = hosted();
    send_input(
        &main_tx,
        InputEvent::KeyPress {
            key: KeyEvent::char('\u{1b}'),
            emacs_frame_id: main_root.0,
        },
    );
    let main_non_click = eval(
        &mut main_ev,
        &format!("(condition-case e {non_click_form} (quit (list 'quit e)))"),
    );
    assert_eq!(main_non_click, "(quit (quit))");
    drop(main_ev);

    let (mut worker_ev, worker_state, worker_tx, worker_root) = hosted();
    send_input(
        &worker_tx,
        InputEvent::KeyPress {
            key: KeyEvent::char('\u{1b}'),
            emacs_frame_id: worker_root.0,
        },
    );
    assert_eq!(
        eval(&mut worker_ev, &on_worker(non_click_form)),
        main_non_click
    );
    assert_eq!(worker_state.hidden_popups.borrow().len(), 1);
    drop(worker_ev);

    // Non-click + native Cancelled (index -1) on worker -> (quit (quit)).
    let (mut cancel_ev, cancel_state, cancel_tx, _cancel_root) = hosted();
    send_input(
        &cancel_tx,
        InputEvent::MenuSelection {
            index: -1,
            token: None,
        },
    );
    assert_eq!(
        eval(&mut cancel_ev, &on_worker(non_click_form)),
        "(quit (quit))"
    );
    assert_eq!(cancel_state.hidden_popups.borrow().len(), 1);
    drop(cancel_ev);

    // Click event + Cancelled on main vs worker -> nil (no quit).
    let (mut click_main_ev, _s, click_main_tx, _r) = hosted();
    send_input(
        &click_main_tx,
        InputEvent::MenuSelection {
            index: -1,
            token: None,
        },
    );
    let main_click = eval(
        &mut click_main_ev,
        &format!("(condition-case e {click_form} (quit (list 'quit e)))"),
    );
    assert_eq!(main_click, "nil");
    drop(click_main_ev);

    let (mut click_worker_ev, click_worker_state, click_worker_tx, _r) = hosted();
    send_input(
        &click_worker_tx,
        InputEvent::MenuSelection {
            index: -1,
            token: None,
        },
    );
    assert_eq!(eval(&mut click_worker_ev, &on_worker(click_form)), "nil");
    assert_eq!(click_worker_state.hidden_popups.borrow().len(), 1);
}

/// Host refusal and quit-during-hop on `x-popup-menu` match main / deliver quit.
#[test]
fn a_worker_x_popup_menu_sees_host_error_and_quit_during_hop() {
    use neovm_eval::test_support::authority::{
        HostInterruptionForTest, interrupt_next_host_call_for_test,
    };

    let form = "(x-popup-menu (list '(10 10) (selected-window)) \
                              '(\"R7\" (\"Pane\" (\"Alpha\" . alpha))))";

    let (mut ev, state, tx, _root) = hosted();
    state.fail_show_popup.set(true);
    let main_err = eval(
        &mut ev,
        &format!("(condition-case e {form} (error (car (cdr e))))"),
    );
    assert_eq!(main_err, "\"popup host refused\"");
    assert_eq!(eval(&mut ev, &on_worker(form)), format!("(err {main_err})"));
    state.fail_show_popup.set(false);

    // Quit during the initial host hop of `x-popup-menu`.
    interrupt_next_host_call_for_test(&ev, HostInterruptionForTest::Quit);
    assert_eq!(eval(&mut ev, &on_worker(form)), "(quit (quit))");

    // Subsequent call works cleanly.
    send_input(
        &tx,
        InputEvent::MenuSelection {
            index: 2,
            token: None,
        },
    );
    assert_eq!(eval(&mut ev, &on_worker(form)), "alpha");
}

/// A worker's `x-popup-dialog` (the dialog path of `yes-or-no-p`) matches main
/// on selection, cancel (signals `(quit)` per GNU `src/xmenu.c:2426-2429`),
/// and host refusal.
#[test]
fn a_worker_x_popup_dialog_selection_cancel_and_error_match_main() {
    let form = "(x-popup-dialog t '(\"Confirm?\" (\"Yes\" . t) (\"No\" . declined)))";

    let (mut main_ev, main_state, main_tx, _r) = hosted();
    send_input(
        &main_tx,
        InputEvent::MenuSelection {
            index: 1,
            token: None,
        },
    );
    let main_sel = eval(&mut main_ev, form);
    assert_eq!(main_sel, "declined");
    let main_shown = main_state.shown_popups.borrow().clone();
    assert_eq!(main_shown.len(), 1);
    drop(main_ev);

    let (mut worker_ev, worker_state, worker_tx, _r) = hosted();
    send_input(
        &worker_tx,
        InputEvent::MenuSelection {
            index: 1,
            token: None,
        },
    );
    assert_eq!(eval(&mut worker_ev, &on_worker(form)), main_sel);
    let worker_shown = worker_state.shown_popups.borrow().clone();
    assert_eq!(worker_shown.len(), 1);
    assert_eq!(worker_shown[0].title, main_shown[0].title);
    assert_eq!(worker_shown[0].entries, main_shown[0].entries);
    assert_eq!(worker_shown[0].placement, main_shown[0].placement);
    assert_eq!(worker_state.hidden_popups.borrow().len(), 1);

    // Cancel signals (quit) on both main and worker.
    send_input(
        &worker_tx,
        InputEvent::MenuSelection {
            index: -1,
            token: None,
        },
    );
    let main_cancel = eval(
        &mut worker_ev,
        &format!("(condition-case e {form} (quit (list 'quit e)))"),
    );
    assert_eq!(main_cancel, "(quit (quit))");

    send_input(
        &worker_tx,
        InputEvent::MenuSelection {
            index: -1,
            token: None,
        },
    );
    assert_eq!(eval(&mut worker_ev, &on_worker(form)), main_cancel);

    // Host refusal matches main's error.
    worker_state.fail_show_popup.set(true);
    let main_err = eval(
        &mut worker_ev,
        &format!("(condition-case e {form} (error (car (cdr e))))"),
    );
    assert_eq!(main_err, "\"popup host refused\"");
    assert_eq!(
        eval(&mut worker_ev, &on_worker(form)),
        format!("(err {main_err})")
    );
}

/// Menu help published on selection stamps `neomacs-tooltip-generation` from
/// main's host identically on a worker.
#[test]
fn a_worker_show_help_echo_via_popup_menu_carries_tooltip_generation_like_main() {
    let setup = "(progn \
                   (defvar captured-gen 'unset) \
                   (setq tooltip-mode nil \
                         show-help-function \
                         (lambda (help) \
                           (setq captured-gen \
                                 (and (stringp help) \
                                      (get-text-property 0 'neomacs-tooltip-generation help))))))";
    let menu_form = "(progn \
                       (setq captured-gen 'unset) \
                       (let ((map (make-sparse-keymap))) \
                         (define-key map [open] '(menu-item \"Open\" ignore :help \"Open doc\")) \
                         (x-popup-menu (list 'down-mouse-3 (list (selected-window) 1 '(0 . 0) 0)) map)) \
                       captured-gen)";

    let (mut main_ev, main_state, main_tx, _r) = hosted();
    main_state.tooltip_generation.set(Some(42));
    main_ev.eval_str(setup).expect("setup");
    send_input(
        &main_tx,
        InputEvent::MenuSelection {
            index: 0,
            token: None,
        },
    );
    let main_gen = eval(&mut main_ev, menu_form);
    assert_eq!(main_gen, "42");
    drop(main_ev);

    let (mut worker_ev, worker_state, worker_tx, _r) = hosted();
    worker_state.tooltip_generation.set(Some(42));
    worker_ev.eval_str(setup).expect("setup");
    send_input(
        &worker_tx,
        InputEvent::MenuSelection {
            index: 0,
            token: None,
        },
    );
    assert_eq!(eval(&mut worker_ev, &on_worker(menu_form)), main_gen);
}

/// CUT4C §1.7 "popup": while a worker is parked waiting for input inside
/// `x-popup-menu`, main's `inhibit-redisplay` stays nil and main's redisplay
/// runs unblocked; sending Escape unwinds the popup with `(quit (quit))` and
/// hides the popup on main's host.
#[test]
fn a_worker_parked_in_x_popup_menu_does_not_block_mains_redisplay() {
    let (mut ev, state, tx, root) = hosted();
    let redisplays = Rc::new(Cell::new(0u32));
    let counter = Rc::clone(&redisplays);
    ev.redisplay_fn = Some(neovm_eval::emacs_core::eval::redisplay_painting(
        move |ctx| {
            counter.set(counter.get() + 1);
            crate::test_utils::mock_redisplay::accept_all_frames(ctx);
        },
    ));

    ev.eval_str(
        "(progn \
           (defvar r7-w nil) \
           (setq r7-w (make-thread \
                        (lambda () \
                          (condition-case e \
                              (x-popup-menu (list '(10 10) (selected-window)) \
                                            '(\"R7\" (\"Pane\" (\"Alpha\" . alpha) (\"Beta\" . beta)))) \
                            (error (list 'error e)) \
                            (quit (list 'quit e)))) \
                        \"popup-w\")) \
           (thread-yield))",
    )
    .expect("spawn and yield to popup worker");

    assert_eq!(
        state.shown_popups.borrow().len(),
        1,
        "worker opened the popup on main's host before parking"
    );
    assert_eq!(
        state.hidden_popups.borrow().len(),
        0,
        "popup is still open while the worker is parked"
    );
    assert_eq!(
        eval(&mut ev, "inhibit-redisplay"),
        "nil",
        "worker's specbound inhibit-redisplay must be swapped out while parked"
    );

    let before = redisplays.get();
    ev.eval_str("(redisplay t)")
        .expect("main redisplay runs while worker popup is open");
    assert!(
        redisplays.get() > before,
        "main's redisplay must not be blocked while the worker's popup is open"
    );

    send_input(
        &tx,
        InputEvent::KeyPress {
            key: KeyEvent::char('\u{1b}'),
            emacs_frame_id: root.0,
        },
    );
    assert_eq!(eval(&mut ev, "(thread-join r7-w)"), "(quit (quit))");
    assert_eq!(
        state.hidden_popups.borrow().len(),
        1,
        "teardown hides the popup after Escape"
    );
}

/// S3b.1 hop-roots: `x_popup_menu_interactive` resolves `menu` into
/// `resolved.events()` before hopping to `popup_menu_visible_rows_host`, prior
/// to `NativePopupSession::run` pushing them onto `specpdl`. If another thread
/// detaches a list-menu item value (or GC reclaims freshly allocated keymap
/// event lists) while parked at that hop, the resolved event must stay rooted.
#[test]
fn a_workers_x_popup_menu_keeps_resolved_events_rooted_across_visible_rows_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;

    let (mut ev, state, tx, _root) = hosted();
    assert_eq!(
        eval(
            &mut ev,
            "(progn (setq menu-src (list \"R7\" (list \"Pane\" (cons \"Alpha\" (copy-sequence \"alpha-val\"))))) 'ok)"
        ),
        "ok"
    );
    let form = "(x-popup-menu (list '(10 10) (selected-window)) menu-src)";
    park_worker_at_next_host_call_return_for_test(&mut ev, "menu-gc-worker", form);
    assert_eq!(state.visible_rows_queries.borrow().len(), 1);
    assert_eq!(state.shown_popups.borrow().len(), 0);
    assert_eq!(
        eval(&mut ev, "(setcdr (car (cdr (car (cdr menu-src)))) nil)"),
        "nil"
    );
    ev.gc_collect_exact();
    eval(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (make-string 12 ?x) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    // Entries: [0] "R7" (label), [1] "Pane" (label), [2] "Alpha".
    send_input(
        &tx,
        InputEvent::MenuSelection {
            index: 2,
            token: None,
        },
    );
    assert_eq!(
        eval(&mut ev, "(thread-join menu-gc-worker)"),
        "\"alpha-val\""
    );
}

/// S3b.1 hop-roots: `builtin_x_popup_dialog` extracts button result `Value`s
/// from `contents` before hopping to `popup_menu_visible_rows_host`, prior to
/// `NativePopupSession::run` pushing them onto `specpdl`. If another thread
/// mutates `contents` and collects while the worker is parked at that hop, the
/// extracted value must survive.
#[test]
fn a_workers_x_popup_dialog_keeps_extracted_values_rooted_across_visible_rows_hop_gc() {
    use neovm_eval::test_support::authority::park_worker_at_next_host_call_return_for_test;

    let (mut ev, state, tx, _root) = hosted();
    assert_eq!(
        eval(
            &mut ev,
            "(progn (setq dlg-contents (list \"Confirm?\" (cons \"Yes\" (copy-sequence \"picked-yes\")))) 'ok)"
        ),
        "ok"
    );
    let form = "(x-popup-dialog t dlg-contents)";
    park_worker_at_next_host_call_return_for_test(&mut ev, "dlg-gc-worker", form);
    assert_eq!(state.visible_rows_queries.borrow().len(), 1);
    assert_eq!(state.shown_popups.borrow().len(), 0);
    assert_eq!(
        eval(&mut ev, "(setcdr (car (cdr dlg-contents)) nil)"),
        "nil"
    );
    ev.gc_collect_exact();
    eval(
        &mut ev,
        "(let ((i 0) (acc nil)) \
           (while (< i 4096) (setq acc (cons (make-string 12 ?x) acc) i (1+ i))) nil)",
    );
    ev.gc_collect_exact();
    send_input(
        &tx,
        InputEvent::MenuSelection {
            index: 0,
            token: None,
        },
    );
    assert_eq!(
        eval(&mut ev, "(thread-join dlg-gc-worker)"),
        "\"picked-yes\""
    );
}
