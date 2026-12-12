//! L6.4's suspend half: a detached owner leaves no heap on its OS thread,
//! and reattaching it restores everything its next serial turn reads.

use super::{DetachedWorldCarriers, HostRefusal};
use crate::emacs_core::eval::parallel_entry::serial_turn::{
    OwnerSerialState, SerialTurn, TurnRefusal,
};
use crate::emacs_core::eval::{Context, SpecBinding, ThreadingMode};
use crate::emacs_core::print::print_value;
use neovm_value::intern::{SymId, intern};
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

/// State only this owner has, held where a serial turn reads it through the
/// carrier TLS the detach takes down: its buffer's case table maps ?Q down to
/// ?a, its syntax table makes ?a punctuation, and its match data comes from
/// one match made before the detach.
const OWNER_STATE: &str = "(progn
  (let ((down (copy-sequence (standard-case-table))))
    (aset down ?Q ?a)
    (set-case-table down))
  (let ((table (copy-syntax-table)))
    (modify-syntax-entry ?a \".\" table)
    (set-syntax-table table))
  (string-match \"b+\" \"abbbc\"))";

/// Reads the owner state back without changing it: no form here matches a
/// regexp, so `(match-end 0)` is still the pre-detach match. Also an
/// ordinary global and the signal path.
const PROBE: &str = "(list sd-global (downcase ?Q) (char-syntax ?a) (match-end 0)
                           (condition-case err (signal 'sd-error '(1 2))
                             (sd-error (cdr err))))";

/// The probe's answer for the owner state, not the standard tables':
/// (downcase ?Q) is ?a (97), not ?q, and (char-syntax ?a) is ?. (46), not ?w.
const OWNER_ANSWER: &str = "(42 97 46 4 (1 2))";

fn owner() -> Context {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (defvar sd-global 41) (setq sd-global 42)
                (put 'sd-error 'error-conditions '(sd-error error))
                (get-buffer-create \" sd-other\"))",
    );
    ev
}

fn detach(ev: &mut Context) -> super::DetachedOwner {
    match ev.detach_serial_owner() {
        Ok(detached) => detached,
        Err(refusal) => panic!("this Context's heap is installed: {refusal:?}"),
    }
}

/// This thread names no heap at all. Stricter than the carrier's job-start
/// check, which accepts an armed test fallback heap.
fn names_no_heap() -> bool {
    !neovm_value::tagged::gc::tagged_heap_is_installed()
}

fn reattach(ev: &mut Context, detached: super::DetachedOwner) {
    if ev
        .reattach_serial_owner(detached, super::ReattachKind::FreshTurn)
        .is_err()
    {
        panic!("no other heap is installed on this thread");
    }
    assert!(
        neovm_value::tagged::gc::tagged_heap_is_current(&ev.tagged_heap),
        "reattach installs the owner's own heap"
    );
}

fn reattach_mid_turn(ev: &mut Context, detached: super::DetachedOwner) {
    if ev
        .reattach_serial_owner(detached, super::ReattachKind::MidTurn)
        .is_err()
    {
        panic!("no other heap is installed on this thread");
    }
    assert!(
        neovm_value::tagged::gc::tagged_heap_is_current(&ev.tagged_heap),
        "reattach installs the owner's own heap"
    );
}

/// Inside a turn: the thread allocates into this owner's heap.
fn owns_the_thread(ev: &mut Context) -> bool {
    neovm_value::tagged::gc::tagged_heap_is_current(&ev.tagged_heap)
}

#[test]
fn l64_detach_stows_the_world_carriers_and_reattach_returns_them() {
    let mut ev =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let _baton = ev.start_green_runtime().expect("start the Green runtime");
    assert_eq!(
        ev.serial_world_parked_for_test(),
        Some((false, false)),
        "a started runtime holds placeholders; the thread still has the world"
    );
    let detached = detach(&mut ev);
    assert_eq!(
        ev.serial_world_parked_for_test(),
        Some((true, true)),
        "the same detach stows the carried world and the warm carrier"
    );
    reattach(&mut ev, detached);
    assert_eq!(
        ev.serial_world_parked_for_test(),
        Some((false, false)),
        "reattach puts both back on this thread"
    );
}

/// (b) (c) (d) on the owner that has a warm carrier. A Sim owner skips the
/// stow, so the row above is the carrier half and the begin row is the
/// Sim half. This one runs the same reattach `begin` calls.
#[test]
fn l64_green_reattach_installs_the_heap_and_restores_frame_slab_buffer_and_carrier() {
    let mut ev =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let _baton = ev.start_green_runtime().expect("start the Green runtime");
    eval(
        &mut ev,
        "(progn (defvar sd-global 41) (setq sd-global 42)
                (put 'sd-error 'error-conditions '(sd-error error))
                (get-buffer-create \" sd-other\"))",
    );
    assert_eq!(eval(&mut ev, OWNER_STATE), "1", "the match starts at 1");
    assert_eq!(
        eval(&mut ev, PROBE),
        OWNER_ANSWER,
        "the owner state is set before the detach"
    );
    assert_eq!(eval(&mut ev, "(lossage-size 417)"), "417");
    ev.display_var_change_count = 77;
    ev.face_change_count = 19;
    let buffer = ev.edit.buffers.current_buffer_id();
    let buffer_name = eval(&mut ev, "(buffer-name)");
    let frame = ev.frame_manager().selected;
    let frame_count = ev.frame_manager().frames.len();
    let slab = ev.ensure_owner_slab() as *const _ as usize;
    assert!(buffer.is_some(), "the owner has a current buffer");
    let detached = detach(&mut ev);
    assert_eq!(
        detached.world_carriers(),
        DetachedWorldCarriers::Stowed,
        "detaching the World carrier holder records Stowed"
    );
    assert!(names_no_heap(), "(b) detach takes this owner's heap down");
    assert_eq!(
        ev.serial_world_parked_for_test(),
        Some((true, true)),
        "(d) detach stows the warm carrier"
    );
    assert_eq!(
        ev.display_var_change_count, 0,
        "OwnerCarried::take moved the warm display counter out of the dormant Context"
    );
    assert_eq!(
        ev.face_change_count, 0,
        "OwnerCarried::take moved the warm face counter out of the dormant Context"
    );
    reattach(&mut ev, detached);
    assert_eq!(
        ev.serial_world_parked_for_test(),
        Some((false, false)),
        "(d) reattach restores the warm carrier before resume_owner refreshes the mirrors"
    );
    assert_eq!(
        eval(&mut ev, "(lossage-size)"),
        "417",
        "F5: non-default carried TLS value (lossage-size 417 != 300 placeholder) round-trips across detach and reattach"
    );
    assert_eq!(
        ev.display_var_change_count, 77,
        "F5: warm OwnerCarried display_var_change_count round-trips (drop(warm) would lose it)"
    );
    assert_eq!(
        ev.face_change_count, 19,
        "F5: warm OwnerCarried face_change_count round-trips (drop(warm) would lose it)"
    );
    assert_eq!(
        ev.edit.buffers.current_buffer_id(),
        buffer,
        "(c) the owner's buffer is back"
    );
    assert_eq!(
        eval(&mut ev, "(buffer-name)"),
        buffer_name,
        "(c) the owner's buffer is the one from before the detach"
    );
    assert_eq!(
        ev.frame_manager().selected,
        frame,
        "(c) the owner's frame selection is unchanged"
    );
    assert_eq!(
        ev.frame_manager().frames.len(),
        frame_count,
        "(c) reattach does not add or drop a frame"
    );
    assert_eq!(
        ev.owner.slab().map(|slab| slab as *const _ as usize),
        Some(slab),
        "(c) the owner's slab is back"
    );
    assert_eq!(
        eval(&mut ev, PROBE),
        OWNER_ANSWER,
        "(d) the mirrors show this owner again"
    );
}

#[test]
fn l64_detach_leaves_no_heap_on_this_thread_and_reattach_restores_the_turn() {
    let mut ev = owner();
    assert_eq!(eval(&mut ev, OWNER_STATE), "1", "the match starts at 1");
    assert_eq!(eval(&mut ev, PROBE), OWNER_ANSWER, "the owner state is set");
    let detached = detach(&mut ev);
    assert_eq!(
        detached.world_carriers(),
        DetachedWorldCarriers::NotStowed,
        "a Sim World has no Green runtime, so detach records NotStowed"
    );
    assert!(names_no_heap(), "a detached owner's thread names no heap");
    super::super::super::green::carrier_tls::carrier_tls_idle_state_and_check();
    reattach(&mut ev, detached);
    assert_eq!(
        eval(&mut ev, PROBE),
        OWNER_ANSWER,
        "the next turn reads the owner's own tables and match data"
    );
}

#[test]
fn l64_an_in_place_binding_swaps_out_on_detach_and_back_on_reattach() {
    // `buffer-undo-list` always binds in place: its storage is the buffer's
    // undo state, never an owner cell, so its `let` is a LetLocal entry that
    // the detach swaps with the buffer.
    let mut ev = owner();
    let id: SymId = intern("buffer-undo-list");
    eval(
        &mut ev,
        "(save-current-buffer (set-buffer \" sd-other\") (setq buffer-undo-list nil))",
    );
    let home = eval(&mut ev, "(buffer-name)");
    eval(&mut ev, "(set-buffer \" sd-other\")");
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::T).expect("bind");
    assert_eq!(eval(&mut ev, "buffer-undo-list"), "t");
    eval(&mut ev, &format!("(set-buffer {home})"));
    // The value the binding's LetLocal entry saves.
    let saved = |ev: &Context| {
        ev.specpdl
            .iter()
            .skip(count)
            .find_map(|entry| match entry {
                SpecBinding::LetLocal {
                    sym_id, old_value, ..
                } if *sym_id == id => Some(*old_value),
                _ => None,
            })
            .expect("the binding is a buffer-local let")
    };
    assert_eq!(saved(&ev), Value::NIL, "the let saves the value it hid");

    let detached = detach(&mut ev);
    assert_eq!(
        saved(&ev),
        Value::T,
        "while detached the let saves the owner's binding and the buffer holds nil"
    );
    reattach(&mut ev, detached);
    assert_eq!(saved(&ev), Value::NIL, "the binding is back in the buffer");

    assert_eq!(
        eval(
            &mut ev,
            "(save-current-buffer (set-buffer \" sd-other\") buffer-undo-list)"
        ),
        "t",
        "the owner's binding is back in the buffer's storage"
    );
    ev.unbind_to(count);
    assert_eq!(
        eval(
            &mut ev,
            "(save-current-buffer (set-buffer \" sd-other\") buffer-undo-list)"
        ),
        "nil",
        "unbinding restores the value the binding hid"
    );
}

#[test]
fn l64_two_turns_in_a_row_detach_and_reattach_the_same_owner() {
    let mut ev = owner();
    eval(&mut ev, OWNER_STATE);
    for turn in 0..2 {
        let detached = detach(&mut ev);
        reattach(&mut ev, detached);
        assert_eq!(eval(&mut ev, PROBE), OWNER_ANSWER, "turn {turn}");
    }
}

type State = OwnerSerialState<Context, (u64, &'static str)>;

/// An owner built on this thread and kept dormant: its heap leaves the
/// thread as the state is built.
fn dormant(owner_id: u64) -> State {
    let mut ev = owner();
    eval(&mut ev, OWNER_STATE);
    OwnerSerialState::new(owner_id, Box::new(ev))
        .ok()
        .expect("a freshly built Context detaches")
}

fn ended(turn: SerialTurn<'_, Context, (u64, &'static str)>) -> (u64, &'static str) {
    match turn.end() {
        Ok(ticket) => ticket,
        Err((_, refusal)) => panic!("the turn's own heap is installed: {refusal:?}"),
    }
}

#[test]
fn l64_turns_through_the_owner_state_reattach_and_detach_its_context() {
    let mut state = dormant(7);
    assert!(names_no_heap(), "a dormant owner's thread names no heap");
    for ticket in ["ticket-1", "ticket-2"] {
        let mut turn = state.begin((7, ticket)).ok().expect("own ticket");
        assert!(
            turn.with_world(owns_the_thread),
            "begin installs the owner's heap"
        );
        assert_eq!(turn.with_world(|ev| eval(ev, PROBE)), OWNER_ANSWER);
        assert_eq!(ended(turn), (7, ticket));
        assert!(
            names_no_heap(),
            "an ended turn leaves no heap on this thread"
        );
    }
}

#[test]
fn l64_begin_installs_the_heap_and_reattaches_frame_slab_buffer_and_mirrors() {
    let mut ev = owner();
    eval(&mut ev, OWNER_STATE);
    let buffer = ev.edit.buffers.current_buffer_id();
    let buffer_name = eval(&mut ev, "(buffer-name)");
    // A batch owner has not run window-init. `selected-frame` is the display
    // layer, so this frame manager is empty. Reattach keeps that. It does not
    // synthesize a frame the owner never had.
    let frames = ev.frame_manager();
    let frame = frames.selected;
    let frame_count = frames.frames.len();
    let slab = ev.ensure_owner_slab() as *const _ as usize;
    assert!(buffer.is_some(), "the owner has a current buffer");
    assert!(frame.is_none(), "a batch owner has no selected frame");
    assert_eq!(frame_count, 0, "a batch owner has no frames");
    let mut state = OwnerSerialState::new(7, Box::new(ev))
        .ok()
        .expect("a freshly built Context detaches");
    assert!(
        names_no_heap(),
        "the loan's later install has not happened yet"
    );
    let mut turn = state.begin((7, "ticket")).ok().expect("own ticket");
    assert!(
        turn.with_world(owns_the_thread),
        "(b) begin installs this owner's heap"
    );
    turn.with_world(|ev| {
        assert_eq!(
            ev.edit.buffers.current_buffer_id(),
            buffer,
            "(c) the owner's buffer is back"
        );
        assert_eq!(
            eval(ev, "(buffer-name)"),
            buffer_name,
            "(c) the owner's buffer is the one from before the detach"
        );
        assert_eq!(
            ev.frame_manager().selected,
            frame,
            "(c) the owner's frame selection is unchanged"
        );
        assert_eq!(
            ev.frame_manager().frames.len(),
            frame_count,
            "(c) reattach does not add or drop a frame"
        );
        assert_eq!(
            ev.owner.slab().map(|slab| slab as *const _ as usize),
            Some(slab),
            "(c) the owner's slab is back"
        );
    });
    assert_eq!(
        turn.with_world(|ev| eval(ev, PROBE)),
        OWNER_ANSWER,
        "(d) the mirrors show this owner again"
    );
    assert_eq!(ended(turn), (7, "ticket"));
    assert!(names_no_heap(), "end takes the installed heap back down");
}

#[test]
fn l64_a_second_owner_cannot_begin_while_another_owners_turn_is_live() {
    let mut first = dormant(7);
    let mut second = dormant(8);
    let mut turn = first.begin((7, "ticket-1")).ok().expect("own ticket");
    let refused = second.begin((8, "ticket-2")).err().expect("heap installed");
    assert_eq!(
        refused,
        (
            (8, "ticket-2"),
            TurnRefusal::Host(HostRefusal::HeapInstalled)
        ),
        "the second owner's ticket comes back and its Context stays dormant"
    );
    assert!(
        turn.with_world(owns_the_thread),
        "the refusal left the live turn's TLS alone"
    );
    assert_eq!(turn.with_world(|ev| eval(ev, PROBE)), OWNER_ANSWER);
    assert_eq!(ended(turn), (7, "ticket-1"));
    let mut turn = second.begin((8, "ticket-2")).ok().expect("thread is free");
    assert!(
        turn.with_world(owns_the_thread),
        "the second owner's own heap"
    );
    assert_eq!(turn.with_world(|ev| eval(ev, PROBE)), OWNER_ANSWER);
    assert_eq!(ended(turn), (8, "ticket-2"));
}

#[test]
fn l64_dropping_a_dormant_owner_is_ordinary_teardown() {
    let state = dormant(7);
    drop(state);
    assert!(
        names_no_heap(),
        "teardown of a dormant owner leaves no heap on this thread"
    );
    let mut next = dormant(8);
    let mut turn = next.begin((8, "ticket-1")).ok().expect("own ticket");
    assert_eq!(turn.with_world(|ev| eval(ev, PROBE)), OWNER_ANSWER);
    assert_eq!(ended(turn), (8, "ticket-1"));
}

#[test]
fn l64_detach_refuses_a_context_whose_heap_is_not_installed() {
    let mut first = owner();
    let first_proof = detach(&mut first);
    let mut second = owner();
    assert!(
        owns_the_thread(&mut second),
        "the last Context built is installed"
    );
    match first.detach_serial_owner() {
        Ok(_) => panic!("the first Context's heap is not the installed one"),
        Err(refusal) => assert_eq!(refusal, HostRefusal::NotInstalled),
    }
    assert!(
        owns_the_thread(&mut second),
        "the refusal left the installed Context's TLS alone"
    );
    assert_eq!(eval(&mut second, "(+ 1 2)"), "3");
    drop(second);
    reattach(&mut first, first_proof);
}

#[test]
fn l64_a_turn_whose_context_was_swapped_out_cannot_end() {
    // A Context that is not installed: built, then detached by hand.
    let mut stranger = owner();
    let stranger_proof = detach(&mut stranger);
    let mut state = dormant(7);
    let mut turn = state.begin((7, "ticket-1")).ok().expect("own ticket");
    // The body swaps the stranger in, which `with_world`'s `&mut` allows.
    turn.with_world(|ev| std::mem::swap(ev, &mut stranger));
    let Err((turn, refusal)) = turn.end() else {
        panic!("the swapped-in Context is not installed");
    };
    assert_eq!(refusal, HostRefusal::NotInstalled);
    assert!(
        owns_the_thread(&mut stranger),
        "the owner's Context, now outside the state, still has its TLS"
    );
    let Err((mut turn, wait, refusal)) = turn.park("mutex") else {
        panic!("park refuses the same way");
    };
    assert_eq!((wait, refusal), ("mutex", HostRefusal::NotInstalled));
    // Swapping back lets the turn end.
    turn.with_world(|ev| std::mem::swap(ev, &mut stranger));
    assert_eq!(ended(turn), (7, "ticket-1"));
    assert!(names_no_heap());
    reattach(&mut stranger, stranger_proof);
}

/// A `HostTransition` arrives by value, and a host could forward it to
/// another host. `Context` is the only production host; the other two
/// implement nothing that can forward one.
#[test]
fn l64_context_is_the_only_production_serial_host() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("readable source directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut impls: Vec<(String, String)> = Vec::new();
    for file in files {
        let source = std::fs::read_to_string(&file).expect("readable source");
        for line in source.lines() {
            let line = line.trim();
            if line.starts_with("impl") && line.contains("SerialHost for ") {
                let path = file.strip_prefix(&root).expect("under src");
                impls.push((path.display().to_string(), line.to_owned()));
            }
        }
    }
    impls.sort();
    let dir = "emacs_core/runtime/eval/parallel_entry";
    let expected = [
        (
            format!("{dir}/serial_detach.rs"),
            "impl SerialHost for Context {".to_owned(),
        ),
        (
            // Static assertions only; its methods discard the token.
            format!("{dir}/serial_turn.rs"),
            "impl SerialHost for AssertedHost {".to_owned(),
        ),
        (
            // cfg(test) stand-in.
            format!("{dir}/serial_turn.rs"),
            "impl SerialHost for Counted {".to_owned(),
        ),
    ];
    assert_eq!(impls, expected, "a new SerialHost impl needs review");
}

#[test]
fn l64_owner_serial_state_refuses_a_seated_green_context() {
    let mut ev =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    ev.start_green_threads_for_test().expect("seat main");
    assert!(ev.green_seat().is_some(), "main holds a Green seat");
    let Err((mut returned, refusal)) =
        OwnerSerialState::<Context, (u64, &'static str)>::new(7, Box::new(ev))
    else {
        panic!("F3: a seated Green Context must be refused at the dormant door");
    };
    assert_eq!(
        refusal,
        HostRefusal::Seated,
        "F3: detach_serial_owner returns HostRefusal::Seated before AbortOnPanic"
    );
    assert!(
        owns_the_thread(&mut returned),
        "refusal leaves the seated Context's heap installed"
    );
    assert_eq!(
        eval(&mut returned, "(+ 1 2)"),
        "3",
        "the handed-back seated Context remains usable"
    );
}

#[test]
fn l64_further_green_owner_detaches_without_corrupting_unparked_main() {
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut main, "(lossage-size 417)"), "417");
    main.display_var_change_count = 77;
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let (to_main, from_worker) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        baton.enter();
        let owner = Context::new_green_owner(&baton);
        let mut state: State = OwnerSerialState::new(7, Box::new(owner))
            .ok()
            .expect("a further Green owner detaches cleanly while main is unparked");
        let Err((ticket, refusal)) = state.begin((7, "ticket-1")) else {
            panic!("A-1: begin must refuse while main holds the World carriers");
        };
        assert_eq!(ticket, (7, "ticket-1"));
        assert_eq!(refusal, TurnRefusal::Host(HostRefusal::WorldHeldElsewhere));
        assert!(names_no_heap(), "refusal keeps the worker thread detached");
        super::super::serial_park::drop_shared_owner_state_without_ticket_for_test(state);
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton to main");
    });
    let baton = from_worker.recv().expect("baton returns from worker");
    worker.join().expect("worker thread finishes cleanly");
    baton.enter();
    main.seat_green_main_for_test(baton);
    main.green_park_runnable_for_test()
        .expect("main parks and resumes without two-places abort");
    assert_eq!(
        eval(&mut main, "(lossage-size)"),
        "417",
        "main's non-default carried lossage-size survived the further owner's detach"
    );
    assert_eq!(
        main.display_var_change_count, 77,
        "main's warm redisplay counter survived the further owner's detach"
    );
}

#[test]
fn l64_further_green_owner_acquires_stowed_world_carriers_on_begin() {
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut main, "(lossage-size 417)"), "417");
    main.display_var_change_count = 77;
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let main_detached = detach(&mut main);
    let (to_main, from_worker) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        baton.enter();
        let owner = Context::new_green_owner(&baton);
        let mut state: State = OwnerSerialState::new(7, Box::new(owner))
            .ok()
            .expect("a further Green owner detaches cleanly while world carriers are stowed");
        let mut turn = state.begin((7, "ticket-1")).ok().expect("own ticket");
        turn.with_world(|ev| {
            assert_eq!(
                eval(ev, "(lossage-size)"),
                "417",
                "begin acquired the stowed non-default carried lossage-size"
            );
            assert_eq!(
                ev.display_var_change_count, 77,
                "begin acquired the stowed warm display_var_change_count"
            );
            assert_eq!(eval(ev, "(lossage-size 523)"), "523");
            ev.display_var_change_count = 88;
        });
        assert_eq!(ended(turn), (7, "ticket-1"));
        super::super::serial_park::drop_shared_owner_state_without_ticket_for_test(state);
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton to main");
    });
    let baton = from_worker.recv().expect("baton returns from worker");
    worker.join().expect("worker thread finishes cleanly");
    baton.enter();
    reattach(&mut main, main_detached);
    assert_eq!(
        eval(&mut main, "(lossage-size)"),
        "523",
        "main reattached the worker's updated carried lossage-size"
    );
    assert_eq!(
        main.display_var_change_count, 88,
        "main reattached the worker's updated warm display_var_change_count"
    );
    main.seat_green_main_for_test(baton);
    main.green_park_runnable_for_test()
        .expect("main parks and resumes cleanly after serial handoff");
    assert_eq!(eval(&mut main, "(lossage-size)"), "523");
    assert_eq!(main.display_var_change_count, 88);
}

#[test]
fn l64_reattach_unstows_world_carriers_before_resume_owner_swap_in() {
    let mut ev =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let _baton = ev.start_green_runtime().expect("start the Green runtime");
    let id = intern("tab-width");
    assert!(
        ev.binds_in_place(id),
        "tab-width is a forwarded buffer-obj display variable"
    );
    ev.display_var_change_count = 40;
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::fixnum(4))
        .expect("bind default tab-width");
    let before_detach = ev.display_var_change_count;
    assert!(
        before_detach > 40,
        "specbind bumped display_var_change_count from 40"
    );
    let detached = detach(&mut ev);
    reattach(&mut ev, detached);
    assert_eq!(
        ev.display_var_change_count,
        before_detach + 2,
        "F2: detach swap-out (+1) and reattach swap-in (+1) must both survive warm restore"
    );
    ev.unbind_to(count);
}

#[test]
fn l64_begin_refuses_to_run_against_placeholders_when_world_is_held_elsewhere() {
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut main, "(lossage-size 417)"), "417");
    main.display_var_change_count = 77;
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let (to_worker, worker_rx) = std::sync::mpsc::channel::<super::super::super::world::Baton>();
    let (to_main, from_worker) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        // Phase 1: main has not stowed the World carriers -> begin must refuse
        // with WorldHeldElsewhere rather than run against placeholders.
        baton.enter();
        let owner = Context::new_green_owner(&baton);
        let mut state: State = OwnerSerialState::new(7, Box::new(owner))
            .ok()
            .expect("further owner detaches cleanly while main holds the World");
        let Err((ticket, refusal)) = state.begin((7, "ticket-1")) else {
            panic!("A-1: begin must refuse rather than run against placeholders");
        };
        assert_eq!(ticket, (7, "ticket-1"));
        assert_eq!(
            refusal,
            TurnRefusal::Host(HostRefusal::WorldHeldElsewhere),
            "A-1: refusal names WorldHeldElsewhere before AbortOnPanic"
        );
        assert!(names_no_heap(), "refusal keeps worker TLS down");
        to_main.send(baton).expect("return baton so main can stow");

        // Phase 2: once main stows the World carriers, the same dormant state
        // begins cleanly and observes the World's real carried and warm state.
        let baton = worker_rx.recv().expect("baton returns after main stowed");
        baton.enter();
        let mut turn = state
            .begin((7, "ticket-2"))
            .ok()
            .expect("once stowed, begin acquires the real World carriers");
        turn.with_world(|ev| {
            assert_eq!(
                eval(ev, "(lossage-size)"),
                "417",
                "turn sees the World's real carried value, not the 300 placeholder"
            );
            assert_eq!(
                ev.display_var_change_count, 77,
                "turn sees the World's real warm value, not 0"
            );
            assert_eq!(eval(ev, "(lossage-size 529)"), "529");
            ev.display_var_change_count = 91;
        });
        assert_eq!(ended(turn), (7, "ticket-2"));
        assert!(names_no_heap(), "end detaches worker TLS again");
        super::super::serial_park::drop_shared_owner_state_without_ticket_for_test(state);
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton to main");
    });

    let baton = from_worker.recv().expect("baton returns from phase 1");
    baton.enter();
    let main_detached = detach(&mut main);
    to_worker
        .send(baton)
        .expect("send baton back after stowing");

    let baton = from_worker.recv().expect("baton returns from phase 2");
    worker.join().expect("worker finishes cleanly");
    baton.enter();
    reattach(&mut main, main_detached);
    assert_eq!(eval(&mut main, "(lossage-size)"), "529");
    assert_eq!(main.display_var_change_count, 91);
    main.seat_green_main_for_test(baton);
    main.green_park_runnable_for_test()
        .expect("main parks and resumes cleanly");
    assert_eq!(eval(&mut main, "(lossage-size)"), "529");
    assert_eq!(main.display_var_change_count, 91);
}

/// NIT-1: `ACTIVE_SERIAL_TURN` must key on monotonic `context_instance_id` in
/// addition to `(ctx_addr, HeapIdentity)` so a second `Context` on the same
/// World swapped into the exact same address never falsely appears in-turn or
/// silently inhibits explicit GC.
#[test]
fn l67c_nit1_active_serial_turn_refuses_same_address_same_heap_foreign_context() {
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let main_detached = detach(&mut main);
    let (to_main, from_worker) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        baton.enter();
        let mut owner_b = Context::new_green_owner(&baton);
        let owner_b_proof = detach(&mut owner_b);
        assert!(names_no_heap(), "owner_b detaches cleanly before owner_a");

        let owner_a = Context::new_green_owner(&baton);
        let mut state: State = OwnerSerialState::new(7, Box::new(owner_a))
            .ok()
            .expect("owner_a detaches cleanly");
        let mut turn = state.begin((7, "ticket-nit1")).ok().expect("own ticket");
        turn.with_world(|ctx_slot| {
            let addr_a = std::ptr::from_ref(ctx_slot) as usize;
            let heap_a = ctx_slot.tagged_heap.heap_identity();
            let id_a = ctx_slot.context_instance_id();
            let id_b = owner_b.context_instance_id();
            assert_eq!(
                owner_b.tagged_heap.heap_identity(),
                heap_a,
                "both Contexts share the exact same World HeapIdentity"
            );
            assert_ne!(
                id_b, id_a,
                "monotonic context_instance_id distinguishes the two Contexts"
            );
            assert!(ctx_slot.in_active_serial_turn());
            assert!(ctx_slot.is_explicit_gc_inhibited());

            // Swap a distinct Context from the same World into the exact same
            // memory address as the active SerialTurn's Context.
            std::mem::swap(ctx_slot, &mut owner_b);
            assert_eq!(
                std::ptr::from_ref(ctx_slot) as usize,
                addr_a,
                "foreign Context now occupies the exact same address"
            );
            assert_eq!(
                ctx_slot.tagged_heap.heap_identity(),
                heap_a,
                "foreign Context shares the exact same HeapIdentity"
            );
            assert_eq!(ctx_slot.context_instance_id(), id_b);
            assert!(
                !ctx_slot.in_active_serial_turn(),
                "NIT-1: same-address/same-heap foreign Context (expected context_id={id_a}, got context_id={id_b}) must NOT match ActiveSerialTurn"
            );
            assert!(
                !ctx_slot.is_explicit_gc_inhibited(),
                "NIT-1: same-address/same-heap foreign Context (expected context_id={id_a}, got context_id={id_b}) must NOT falsely inhibit GC"
            );

            // Restore before ending the turn cleanly.
            std::mem::swap(ctx_slot, &mut owner_b);
            assert!(ctx_slot.in_active_serial_turn());
        });
        assert_eq!(ended(turn), (7, "ticket-nit1"));
        assert!(names_no_heap());
        super::super::serial_park::drop_shared_owner_state_without_ticket_for_test((
            state,
            owner_b_proof,
            owner_b,
        ));
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton to main");
    });

    let baton = from_worker.recv().expect("baton returns from worker");
    worker.join().expect("worker thread finishes cleanly");
    baton.enter();
    reattach(&mut main, main_detached);
    main.seat_green_main_for_test(baton);
}

#[test]
fn phase_0c_gc_collect_from_current_roots_panics_inside_heap_mut_closure() {
    // Run inside an active raw `SerialTurn` so `in_active_serial_turn()` returns
    // `Ok(())` early before `mark_sweep::begin_collection_with()`. That isolates
    // revert-sensitivity specifically to `command_loop.rs`'s top-of-function
    // `assert_no_heap_mut_closure()`.
    let mut state: State = OwnerSerialState::new(7, Box::new(owner()))
        .ok()
        .expect("owner detaches cleanly");
    let mut turn = state.begin((7, "ticket-0c")).ok().expect("own ticket");
    turn.with_world(|ev| {
        assert!(ev.in_active_serial_turn());
        let v = ev.eval_str("(vector 1 2)").expect("allocate vector");
        neovm_value::tagged::mutate::with_vector_data_mut(v, |outer| {
            outer[0] = Value::fixnum(10);
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = ev.gc_collect_from_current_roots_impl_flow(true);
            }));
            assert!(
                panicked.is_err(),
                "gc_collect_from_current_roots_impl_flow inside active heap mutation closure must panic"
            );
            assert_eq!(outer[0], Value::fixnum(10));
        })
        .expect("vector mutation succeeded");
        assert!(
            ev.gc_collect_from_current_roots_impl_flow(true).is_ok(),
            "gc_collect_from_current_roots_impl_flow must succeed after outer heap mutation closure exits"
        );
    });
    assert_eq!(ended(turn), (7, "ticket-0c"));
}

#[test]
fn phase_0c_detach_serial_owner_panics_inside_heap_mut_closure() {
    let mut ev = owner();
    let v = ev.eval_str("(vector 1 2)").expect("allocate vector");
    neovm_value::tagged::mutate::with_vector_data_mut(v, |outer| {
        outer[0] = Value::fixnum(20);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = ev.detach_serial_owner();
        }));
        assert!(
            panicked.is_err(),
            "detach_serial_owner inside active heap mutation closure must panic before AbortOnPanic"
        );
        assert!(
            owns_the_thread(&mut ev),
            "rejected detach must leave the Context's heap installed"
        );
        assert_eq!(outer[0], Value::fixnum(20));
    })
    .expect("vector mutation succeeded");
    let detached = detach(&mut ev);
    reattach(&mut ev, detached);
}

/// Regression for #16441 (`reattach_serial_owner` on BOTH Green and Sim owners):
/// detaching and reattaching via `SerialHost` runs `reset_carrier_tls()`, which
/// clears `GLOBAL_SUBR_TABLE`, `INLINE_SUBR_TABLE`, `SUBR_LEAVES`, and
/// `STATIC_SUBR_OBJECTS`. Byte-compiled `Op::CallBuiltinSym` subrs must still
/// dispatch cleanly after reattach.
#[test]
fn l64_reattach_preserves_byte_compiled_subr_tables_for_green_and_sim() {
    let probe = r#"(progn
                     (setq bc-curbuf (make-byte-code 0 "p\207" [] 1))
                     (setq bc-point  (make-byte-code 0 "`\207" [] 1))
                     (setq bc-widen  (make-byte-code 0 "~\207" [] 1))
                     (list (bufferp (funcall bc-curbuf))
                           (integerp (funcall bc-point))
                           (null (funcall bc-widen))
                           (bufferp (funcall (symbol-function 'current-buffer)))))"#;
    let check = r#"(list (bufferp (funcall bc-curbuf))
                         (integerp (funcall bc-point))
                         (null (funcall bc-widen))
                         (bufferp (funcall (symbol-function 'current-buffer))))"#;

    // Sim owner (no GreenRuntime)
    {
        let mut ev = owner();
        assert_eq!(eval(&mut ev, probe), "(t t t t)");
        let detached = detach(&mut ev);
        reattach(&mut ev, detached);
        assert_eq!(
            eval(&mut ev, check),
            "(t t t t)",
            "Sim reattach must restore native subr tables after reset_carrier_tls()"
        );
    }

    // Green owner (with GreenRuntime::bootstrap)
    {
        let mut ev =
            Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
        let _baton = ev.start_green_runtime().expect("start Green runtime");
        assert_eq!(eval(&mut ev, probe), "(t t t t)");
        let detached = detach(&mut ev);
        reattach(&mut ev, detached);
        assert_eq!(
            eval(&mut ev, check),
            "(t t t t)",
            "Green reattach must restore native subr tables after reset_carrier_tls()"
        );
    }
}

/// Regression for GNU `release_global_lock` / `post_acquire_global_lock`
/// (`src/thread.c:105-133`): `detach_serial_owner` must record this owner's
/// current buffer on `ThreadManager`, and `reattach_serial_owner` must adopt a
/// moved live replacement buffer BEFORE `resume_owner` and resync its buffer
/// runtime tables (case/syntax tables).
#[test]
fn l64_detach_records_current_buffer_and_reattach_restores_moved_buffer() {
    let mut ev = owner();
    assert_eq!(
        eval(
            &mut ev,
            r#"(progn
                 (setq sd-b1 (get-buffer-create " sd-moved-b1"))
                 (setq sd-b2 (get-buffer-create " sd-moved-b2"))
                 (save-current-buffer
                   (set-buffer sd-b2)
                   (let ((down (copy-sequence (standard-case-table))))
                     (aset down ?Q ?z)
                     (set-case-table down))
                   (let ((table (copy-syntax-table)))
                     (modify-syntax-entry ?a "." table)
                     (set-syntax-table table))
                   (list (downcase ?Q) (char-syntax ?a))))"#,
        ),
        "(122 46)",
        "precondition: sd-b2 carries its own custom case and syntax tables"
    );
    let b1 = ev
        .edit
        .buffers
        .find_buffer_by_name(" sd-moved-b1")
        .expect("b1 exists");
    let b2 = ev
        .edit
        .buffers
        .find_buffer_by_name(" sd-moved-b2")
        .expect("b2 exists");
    let tid = ev.threads.current_thread_id();

    // Select `b1` directly on `edit.buffers` without calling
    // `sync_current_thread_buffer_state`, proving `detach_serial_owner` itself
    // publishes the owner's current buffer to `ThreadManager`.
    assert!(ev.edit.buffers.switch_current_unrecorded(b1));
    assert_ne!(
        ev.threads.thread_current_buffer(tid),
        Some(b1),
        "precondition: ThreadManager did not yet know about b1"
    );

    let detached = detach(&mut ev);
    assert_eq!(
        ev.threads.thread_current_buffer(tid),
        Some(b1),
        "detach_serial_owner must record the owner's current buffer in ThreadManager"
    );

    // Simulate a peer holding the World heap while `ev` is detached, running
    // `kill-buffer` on `b1` and moving this thread to live replacement buffer
    // `b2`, then parking carrier TLS again before `ev` reattaches.
    ev.tagged_heap.install_tagged_heap();
    assert!(ev.threads.set_thread_current_buffer(tid, Some(b2)));
    // SAFETY: test simulates peer release of carrier TLS before reattach.
    unsafe { super::super::super::green::carrier_tls::park_carrier_tls() };

    reattach(&mut ev, detached);
    assert_eq!(
        ev.edit.buffers.current_buffer_id(),
        Some(b2),
        "reattach_serial_owner must switch to the moved live buffer"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(list (buffer-name) (downcase ?Q) (char-syntax ?a))"
        ),
        "(\" sd-moved-b2\" 122 46)",
        "reattach_serial_owner must sync the moved buffer's case and syntax tables"
    );
}

#[test]
fn fast_reattach_fails_closed_when_foreign_context_touches_carrier_tls() {
    let mut main =
        Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime());
    let baton = main.start_green_runtime().expect("start the Green runtime");
    let main_detached = detach(&mut main);
    let (to_main, from_worker) = std::sync::mpsc::channel();

    let worker = std::thread::spawn(move || {
        baton.enter();
        let mut ev = Context::new_green_owner(&baton);

        // Simulate a mid-turn collect detach on this carrier thread (active
        // SerialTurn armed -> detach -> ParkedFastReattach marker armed).
        super::ACTIVE_SERIAL_TURN.with(|slot| {
            slot.set(Some(super::ActiveSerialTurn::for_context(&ev)));
        });
        assert!(ev.in_active_serial_turn());
        let detached = detach(&mut ev);
        ev.arm_fast_reattach_marker();
        assert!(
            !ev.in_active_serial_turn(),
            "detached owner must not report in_active_serial_turn while parked"
        );

        // Case 1: clean same-OS-thread, same-Context, same-World reattach
        // with no GC and no foreign Context hits the fast path.
        let (hits0, fallbacks0) = super::fast_reattach_counts_for_test();
        reattach_mid_turn(&mut ev, detached);
        let (hits1, fallbacks1) = super::fast_reattach_counts_for_test();
        assert_eq!(
            hits1,
            hits0 + 1,
            "clean same-World reattach must take fast path"
        );
        assert_eq!(
            fallbacks1, fallbacks0,
            "clean same-World reattach must not fall back"
        );
        assert!(ev.in_active_serial_turn());
        assert_eq!(eval(&mut ev, "(+ 20 22)"), "42");

        // Case 2: detach again (arming fast-reattach marker), then attach a
        // distinct Context (`foreign`) on the SAME OS thread. Its
        // `setup_thread_locals` must clear the parked marker and force a
        // fail-closed full reset when `ev` reattaches.
        let detached2 = detach(&mut ev);
        ev.arm_fast_reattach_marker();
        {
            let mut foreign = Context::new_green_owner(&baton);
            foreign.setup_thread_locals();
            assert_eq!(eval(&mut foreign, "(+ 1 2)"), "3");
            let foreign_detached = detach(&mut foreign);
            super::super::serial_park::drop_shared_owner_state_without_ticket_for_test((
                foreign,
                foreign_detached,
            ));
        }
        let (hits2, fallbacks2) = super::fast_reattach_counts_for_test();
        reattach_mid_turn(&mut ev, detached2);
        let (hits3, fallbacks3) = super::fast_reattach_counts_for_test();
        assert_eq!(
            hits3, hits2,
            "foreign Context on the same OS thread must prevent fast reattach"
        );
        assert_eq!(
            fallbacks3,
            fallbacks2 + 1,
            "foreign Context on the same OS thread must fail closed to full reset"
        );
        assert_eq!(eval(&mut ev, "(+ 40 2)"), "42");

        // Case 3 (F3): if a stale foreign PARKED fast-reattach marker occupies
        // `ACTIVE_SERIAL_TURN` during a mid-turn fallback reattach,
        // `restore_active_serial_turn_after_fallback` must overwrite it so
        // `in_active_serial_turn()` stays `true` in both debug and release.
        let detached3 = detach(&mut ev);
        let foreign_parked = super::ActiveSerialTurn {
            ctx_addr: (std::ptr::from_ref(&ev) as usize + 64) | super::FAST_REATTACH_TAG,
            heap: ev.tagged_heap.heap_identity(),
            context_id: ev.context_instance_id().wrapping_add(999),
        };
        super::ACTIVE_SERIAL_TURN.with(|slot| slot.set(Some(foreign_parked)));
        assert!(!ev.in_active_serial_turn());
        reattach_mid_turn(&mut ev, detached3);
        assert!(
            ev.in_active_serial_turn(),
            "stale foreign parked marker must never leave in_active_serial_turn() == false"
        );
        assert_eq!(eval(&mut ev, "(+ 21 21)"), "42");

        super::ACTIVE_SERIAL_TURN.with(|slot| slot.set(None));
        let final_detached = detach(&mut ev);
        super::super::serial_park::drop_shared_owner_state_without_ticket_for_test((
            ev,
            final_detached,
        ));
        crate::emacs_core::eval::green::clear_current_thread_observations_without_ticket();
        to_main.send(baton).expect("return baton to main");
    });

    let baton = from_worker.recv().expect("baton returns from worker");
    worker.join().expect("worker thread finishes cleanly");
    baton.enter();
    reattach(&mut main, main_detached);
    main.seat_green_main_for_test(baton);
}

/// Regression for `serial_detach::AbortOnPanic`: a clean detach + reattach
/// executed during an outer unwind (when `std::thread::panicking() == true`)
/// must disarm cleanly and never falsely call `std::process::abort()`.
#[test]
fn serial_detach_abort_on_panic_does_not_abort_during_outer_unwind() {
    let mut ev = owner();
    assert_eq!(eval(&mut ev, "(+ 40 2)"), "42");
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        struct DetachReattachOnUnwind<'a>(&'a mut Context);
        impl Drop for DetachReattachOnUnwind<'_> {
            fn drop(&mut self) {
                assert!(
                    std::thread::panicking(),
                    "regression guard must run while outer unwind is active"
                );
                let detached = detach(self.0);
                reattach(self.0, detached);
            }
        }
        let _guard = DetachReattachOnUnwind(&mut ev);
        panic!("simulated outer test assertion failure");
    }));
    assert!(
        unwound.is_err(),
        "outer panic must unwind cleanly through detach/reattach without SIGABRT"
    );
    assert_eq!(eval(&mut ev, "(+ 20 22)"), "42");
}
