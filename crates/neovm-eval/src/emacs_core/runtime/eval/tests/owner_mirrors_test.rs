//! Phase 0 step 2, round 3b: an owner's host mirrors and its
//! `debug-on-next-call` cell follow what the owner sees.
//!
//! "Another owner's write" is the canonical store an owner without a
//! binding makes (`owner_canonical_store`), as in `owner_bindings_test`.

use super::super::owner_bindings::Channel;
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;
use neovm_value::intern::{SymId, intern};
use neovm_value::value::Value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

fn projected(names: &[&str]) -> Context {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (defvar tom-auto 5) (make-variable-buffer-local 'tom-auto)
                (get-buffer-create \" tom-other\"))",
    );
    for name in names {
        ev.project_thread_variable_for_test(intern(name))
            .unwrap_or_else(|| panic!("{name} projects"));
    }
    ev
}

fn armed(ev: &Context) -> bool {
    ev.debug_on_next_call_is_armed()
}

#[test]
fn refresh_republishes_a_mirror_another_owner_wrote() {
    let mut ev = projected(&["inhibit-quit"]);
    let id = intern("inhibit-quit");
    ev.owner_canonical_store(id, Channel::Default, Value::T);
    // The other owner's write does not reach this Context's mirror.
    ev.inhibit_quit = Value::NIL;
    ev.refresh_owner_mirrors();
    assert_eq!(ev.inhibit_quit, Value::T);
}

#[test]
fn refresh_keeps_the_owner_binding_over_canonical() {
    let mut ev = projected(&["inhibit-quit"]);
    let id = intern("inhibit-quit");
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::T).expect("bind");
    ev.owner_canonical_store(id, Channel::Default, Value::NIL);
    ev.inhibit_quit = Value::NIL;
    ev.refresh_owner_mirrors();
    assert_eq!(ev.inhibit_quit, Value::T, "the owner's binding is its view");
    ev.unbind_to(count);
    assert_eq!(ev.inhibit_quit, Value::NIL);
}

#[test]
fn refresh_installs_the_owner_gc_threshold() {
    let mut ev = projected(&["gc-cons-threshold"]);
    let id = intern("gc-cons-threshold");
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::fixnum(123_456_789))
        .expect("bind");
    ev.owner_canonical_store(id, Channel::Default, Value::fixnum(800_000));
    ev.refresh_owner_mirrors();
    assert_eq!(
        ev.gc_runtime_settings_cache.gc_cons_threshold_bytes,
        123_456_789
    );
    ev.unbind_to(count);
    ev.refresh_owner_mirrors();
    assert_eq!(
        ev.gc_runtime_settings_cache.gc_cons_threshold_bytes,
        800_000
    );
}

#[test]
fn resume_retires_a_binding_whose_buffer_died() {
    let mut ev = projected(&["tom-auto"]);
    let id: SymId = intern("tom-auto");
    let other = ev
        .edit
        .buffers
        .find_buffer_by_name(" tom-other")
        .expect("tom-other");
    eval(
        &mut ev,
        "(save-current-buffer (set-buffer \" tom-other\") (setq tom-auto 6))",
    );
    let home = eval(&mut ev, "(buffer-name)");
    eval(&mut ev, "(set-buffer \" tom-other\")");
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::fixnum(9)).expect("bind");
    assert_eq!(eval(&mut ev, "tom-auto"), "9");
    let slab = ev.owner.slab().expect("slab");
    assert!(
        slab.records_of(id)
            .all(|record| record.channel == Channel::BufferLocal(other)),
        "a let of the local binds its channel"
    );
    eval(&mut ev, &format!("(set-buffer {home})"));
    let parked = ev.park_owner();
    assert!(
        ev.edit.buffers.kill_buffer(other),
        "another owner kills the buffer"
    );
    // The returning continuation validates the owner's local bindings.
    ev.resume_owner(parked);
    let slab = ev.owner.slab().expect("slab");
    assert!(
        slab.records_of(id).all(|record| matches!(
            record.undo,
            super::super::owner_bindings::UndoTarget::Retired
        )),
        "the binding of a dead buffer's local is zapped"
    );
    ev.unbind_to(count);
    assert_eq!(eval(&mut ev, "(default-value 'tom-auto)"), "5");
}

#[test]
fn an_owner_binding_of_debug_on_next_call_arms_only_this_owner() {
    let mut ev = projected(&["debug-on-next-call"]);
    let id = intern("debug-on-next-call");
    assert!(!armed(&ev));
    let count = ev.specpdl.len();
    ev.try_specbind(id, Value::T).expect("bind");
    assert!(armed(&ev), "the header names the owner's cell");
    assert_eq!(
        print_value(&ev.owner_canonical_value(id, Channel::Default)).into_lisp_text(),
        "nil",
        "canonical storage, which other owners read, is unchanged"
    );
    // A canonical function-epoch write retires the header but keeps the
    // cell. (No Lisp runs here: an armed debug-on-next-call would take the
    // arm at the first form.)
    ev.obarray.invalidate_all_function_bindings(
        neovm_value::symbol::FunctionEpochBump::CompilerOverrides,
    );
    assert!(armed(&ev));
    // So does a function-cell write, which retires the function clock only.
    ev.obarray
        .set_symbol_function_id(intern("tom-f"), Value::NIL);
    assert!(armed(&ev));
    // Assignments under the binding move the owner's cell.
    ev.store_variable(id, Value::NIL);
    assert!(!armed(&ev));
    ev.store_variable(id, Value::T);
    assert!(armed(&ev));
    // The debugger's disarm clears the binding too.
    ev.obarray
        .debug_on_next_call_bool_fwd_cached()
        .expect("owner cell")
        .set(false);
    ev.owner_debugger_disarmed();
    assert_eq!(eval(&mut ev, "debug-on-next-call"), "nil");
    ev.unbind_to(count);
    assert!(!armed(&ev));
    assert!(ev.obarray.admission_matches_canonical());
}

#[test]
fn a_canonical_arm_under_no_owner_binding_stays_canonical() {
    let mut ev = projected(&["debug-on-next-call"]);
    let id = intern("debug-on-next-call");
    ev.owner_canonical_store(id, Channel::Default, Value::T);
    ev.refresh_owner_mirrors();
    assert!(
        armed(&ev),
        "with no binding the owner sees canonical storage"
    );
    ev.owner_canonical_store(id, Channel::Default, Value::NIL);
    assert!(!armed(&ev));
}

#[test]
fn undo_list_bindings_swap_with_their_owner() {
    let mut ev = projected(&[]);
    assert!(
        ev.project_thread_variable_for_test(intern("buffer-undo-list"))
            .is_none(),
        "buffer-undo-list's storage is the buffer's undo state, never a cell"
    );
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" tom-u\"))
                (setq buffer-undo-list nil) (insert \"a\"))",
    );
    let outer = eval(&mut ev, "buffer-undo-list");
    let count = ev.specpdl.len();
    ev.try_specbind(intern("buffer-undo-list"), Value::T)
        .expect("bind");
    assert_eq!(eval(&mut ev, "buffer-undo-list"), "t");
    // Another owner runs: it sees, and records into, what the binding hides.
    let parked = ev.park_owner();
    assert_eq!(eval(&mut ev, "buffer-undo-list"), outer);
    eval(&mut ev, "(insert \"b\")");
    let recorded = eval(&mut ev, "buffer-undo-list");
    assert_ne!(recorded, outer, "the other owner's edit is recorded");
    // This owner returns: its binding is back, so its edit is not recorded.
    ev.resume_owner(parked);
    assert_eq!(eval(&mut ev, "buffer-undo-list"), "t");
    eval(&mut ev, "(insert \"c\")");
    ev.unbind_to(count);
    assert_eq!(eval(&mut ev, "buffer-undo-list"), recorded);
}

#[test]
fn a_buffer_slot_binding_lives_in_the_slot_and_parks_in_the_slab() {
    let mut ev = projected(&["fill-column", "mode-name"]);
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" tom-slot\"))
                (setq fill-column 50) (setq mode-name \"outer\"))",
    );
    let buffer = ev.edit.buffers.current_buffer_id().expect("current buffer");
    let fill = intern("fill-column");
    let mode = intern("mode-name");
    let count = ev.specpdl.len();
    ev.try_specbind(fill, Value::fixnum(60))
        .expect("bind fill-column");
    eval(
        &mut ev,
        "(setq tom-name (concat \"inner-\" (number-to-string 7)))",
    );
    let name = ev.default_value_only_by_name("tom-name").expect("tom-name");
    ev.try_specbind(mode, name).expect("bind mode-name");
    // In place: the slot holds the binding, and the slab records nothing.
    assert_eq!(
        print_value(&ev.owner_canonical_value(fill, Channel::BufferLocal(buffer))).into_lisp_text(),
        "60"
    );
    assert!(
        ev.owner
            .slab()
            .is_none_or(|slab| slab.records_of(fill).next().is_none()),
        "a buffer's own slot binding is not a slab binding"
    );
    assert_eq!(
        eval(&mut ev, "(list fill-column mode-name)"),
        "(60 \"inner-7\")"
    );
    // Another owner runs: it sees what the bindings hide, and writes it.
    let parked = ev.park_owner();
    eval(&mut ev, "(makunbound 'tom-name)");
    assert_eq!(
        eval(&mut ev, "(list fill-column mode-name)"),
        "(50 \"outer\")"
    );
    eval(&mut ev, "(setq fill-column 55)");
    // The parked binding values stay rooted through the slab.
    ev.gc_collect_exact();
    ev.resume_owner(parked);
    assert_eq!(
        eval(&mut ev, "(list fill-column mode-name)"),
        "(60 \"inner-7\")"
    );
    ev.unbind_to(count);
    // The other owner's write is what the binding hid when it popped.
    assert_eq!(
        eval(&mut ev, "(list fill-column mode-name)"),
        "(55 \"outer\")"
    );
}

#[test]
fn undo_list_reads_answer_the_shared_state() {
    let mut ev = projected(&["fill-column"]);
    let undo = intern("buffer-undo-list");
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" tom-u2\"))
                (setq buffer-undo-list nil) (insert \"a\"))",
    );
    let shared = eval(&mut ev, "buffer-undo-list");
    let read = |ev: &Context| match ev.find_symbol_value_by_id(undo) {
        Ok(super::super::SymbolValueLookup::Bound(value)) => print_value(&value).into_lisp_text(),
        other => format!("{other:?}"),
    };
    assert_eq!(read(&ev), shared, "the shared undo state, with a slab");
    let count = ev.specpdl.len();
    ev.try_specbind(undo, Value::T).expect("bind");
    assert_eq!(read(&ev), "t");
    ev.unbind_to(count);
    assert_eq!(read(&ev), shared);
}

#[test]
fn root_owner_ns_confirm_quit_bindings_publish_and_restore_host_projection() {
    use crate::emacs_core::eval::{GuiFrameHostRequest, protocol::DisplayHost};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Host(Rc<RefCell<Vec<bool>>>);
    impl DisplayHost for Host {
        fn realize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn resize_gui_frame(&mut self, _request: GuiFrameHostRequest) -> Result<(), String> {
            Ok(())
        }

        fn set_ns_confirm_quit(&mut self, enabled: bool) {
            self.0.borrow_mut().push(enabled);
        }
    }

    let mut ev = projected(&[]);
    // Linux does not seed the NS-only variable. Establish the same initial
    // value explicitly before projecting its canonical cell on every host.
    assert_eq!(
        eval(&mut ev, "(defvar ns-confirm-quit nil)"),
        "ns-confirm-quit"
    );
    let symbol = intern("ns-confirm-quit");
    ev.project_thread_variable_for_test(symbol)
        .expect("NS confirmation variable projects");
    let values = Rc::new(RefCell::new(Vec::new()));
    ev.set_display_host(Box::new(Host(Rc::clone(&values))));
    values.borrow_mut().clear();
    let outer = ev.specpdl.len();
    ev.try_specbind(symbol, Value::T).expect("root owner bind");
    assert_eq!(
        ev.owner.slab().unwrap().records_of(symbol).count(),
        1,
        "exercise the root owner's binding slab, not a canonical-cell let"
    );
    let inner = ev.specpdl.len();
    ev.try_specbind(symbol, Value::NIL)
        .expect("nested owner bind");
    ev.unbind_to(inner);
    ev.unbind_to(outer);
    assert_eq!(&*values.borrow(), &[true, false, true, false]);
    assert_eq!(eval(&mut ev, "ns-confirm-quit"), "nil");
}

/// The host-mirror state a test can compare before and after a sync.
/// Every output a host-mirror sync writes: the Context fields, the
/// attention word, the published global quit bits, the function epoch, the
/// World's frame-alpha cell, and the active terminal's two keymaps. The NS
/// host (`ns-confirm-quit`) has no observer here: the unit runtime has no
/// local display host, so that arm publishes nothing in this test.
fn mirror_snapshot(ev: &Context) -> String {
    format!(
        "{:?} {:?} {:?} {} {} {} {} {} {} {:?} {} {} {:?} {:?}",
        ev.quit_flag,
        ev.inhibit_quit,
        ev.throw_on_input,
        ev.compiler_function_overrides_active,
        ev.noninteractive,
        ev.symbols_with_pos_enabled,
        ev.print_symbols_bare,
        ev.max_depth,
        ev.attention,
        ev.quit_requested.load_global_quit_flags(),
        ev.obarray.function_epoch(),
        ev.world_lease()
            .frame_alpha_lower_limit()
            .load(std::sync::atomic::Ordering::Acquire),
        ev.command_loop.keyboard.input_decode_map(),
        ev.command_loop.keyboard.local_function_key_map(),
    )
}

/// The one mirror table (`HostMirror`) and the runtime projection mask agree:
/// every mirrored variable is projected, so its writers publish it.
#[test]
fn every_host_mirror_is_in_the_runtime_projection_mask() {
    use super::super::HostMirror;
    let ev = Context::new(crate::test_utils::unit_runtime());
    for mirror in HostMirror::ALL {
        let id = ev.host_mirror_symbol(mirror);
        assert!(
            ev.runtime_binding_has_projection(id),
            "{mirror:?} is projected"
        );
        assert_eq!(
            ev.host_mirror_of(id),
            Some(mirror),
            "{mirror:?} maps back to itself"
        );
    }
}

/// The guard for "a resume republishes only the mirror table": every other
/// projected variable is a no-op in both syncs, so not looking it up on a
/// resume loses nothing. A new mirror added to a sync without the table
/// fails here, because the sync dispatches from the table.
#[test]
fn every_other_projected_variable_has_no_mirror_to_sync() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let mask = ev.runtime_projection_mask().to_vec();
    let mut checked = 0;
    for (word_index, &word) in mask.iter().enumerate() {
        let mut word = word;
        while word != 0 {
            let bit = word.trailing_zeros() as usize;
            word &= word - 1;
            // SAFETY: an interned id taken from the projection mask.
            let id = unsafe { SymId::from_raw((word_index * 64 + bit) as u32) };
            if ev.host_mirror_of(id).is_some() {
                continue;
            }
            for value in [Value::T, Value::fixnum(150), Value::NIL] {
                let before = mirror_snapshot(&ev);
                let terminal = ev.command_loop.keyboard.active_terminal_id();
                ev.sync_cached_runtime_binding_by_id(id, value);
                ev.sync_keyboard_runtime_binding_by_id(id, value);
                ev.sync_keyboard_runtime_binding_for_terminal(terminal, id, value);
                assert_eq!(
                    mirror_snapshot(&ev),
                    before,
                    "{} has no mirror",
                    neovm_value::intern::resolve_sym(id)
                );
            }
            checked += 1;
        }
    }
    assert!(
        checked >= 80,
        "the display and GC variables were checked: {checked}"
    );
}

/// The review's deterministic row: another owner's raw quit-flag store (what
/// `set_quit_flag_raw_value` does when it consumes or raises a quit) is seen
/// by the next resume. A resume that trusted a write clock would keep nil.
#[test]
fn a_raw_quit_flag_store_is_seen_by_the_next_refresh() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let id = ev.quit_flag_symbol;
    ev.refresh_owner_mirrors();
    ev.obarray
        .set_canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, id, Value::T);
    ev.refresh_owner_mirrors();
    assert_eq!(ev.quit_flag, Value::T);
    ev.obarray.set_canonical_value_raw(
        neovm_value::symbol::CanonicalAccess::STORAGE,
        id,
        Value::NIL,
    );
    ev.refresh_owner_mirrors();
    assert_eq!(ev.quit_flag, Value::NIL);
}

/// cired2's scenario (#21831): while this thread is parked another thread
/// consumes a C-g raw (sets quit-flag through `set_quit_flag_raw_value`, not
/// `set`), then clears it again. Each resume shows the canonical value.
#[test]
fn a_parked_thread_sees_another_threads_raw_quit_consumption() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let id = ev.quit_flag_symbol;
    ev.refresh_owner_mirrors();
    let parked = ev.park_owner();
    ev.obarray
        .set_canonical_value_raw(neovm_value::symbol::CanonicalAccess::STORAGE, id, Value::T);
    ev.resume_owner(parked);
    assert_eq!(ev.quit_flag, Value::T, "the raised flag is seen at resume");
    let parked = ev.park_owner();
    ev.obarray.set_canonical_value_raw(
        neovm_value::symbol::CanonicalAccess::STORAGE,
        id,
        Value::NIL,
    );
    ev.resume_owner(parked);
    assert_eq!(
        ev.quit_flag,
        Value::NIL,
        "the consumed flag is seen at resume"
    );
}

/// `kill-local-variable` of a mirrored variable publishes the value the
/// current buffer sees now, so its mirror (the depth limit) follows.
#[test]
fn kill_local_variable_of_a_mirrored_variable_publishes_the_default() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(progn (make-local-variable 'max-lisp-eval-depth) (setq max-lisp-eval-depth 300) max-lisp-eval-depth)"
        ),
        "300"
    );
    assert_eq!(ev.max_depth, 300);
    let default = eval(
        &mut ev,
        "(progn (kill-local-variable 'max-lisp-eval-depth) max-lisp-eval-depth)",
    );
    assert_eq!(
        ev.max_depth.to_string(),
        default,
        "the limit is the default again"
    );
}

/// `kill-all-local-variables` republishes the mirrors of the buffer it reset
/// when that buffer is the current one.
#[test]
fn kill_all_local_variables_republishes_the_mirrors() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(progn (make-local-variable 'max-lisp-eval-depth) (setq max-lisp-eval-depth 300) max-lisp-eval-depth)"
        ),
        "300"
    );
    let default = eval(
        &mut ev,
        "(progn (kill-all-local-variables) max-lisp-eval-depth)",
    );
    assert_eq!(
        ev.max_depth.to_string(),
        default,
        "the limit is the default again"
    );
}

/// A buffer switch republishes the mirrors whose variable is buffer-local
/// (GNU `set_buffer_internal_2` swaps forwarded buffer-local bindings,
/// buffer.c:2342-2392): leaving a buffer with a local depth limit restores
/// the default limit, and entering it again shows the local one. RED before:
/// the limit kept whatever the last write published.
#[test]
fn a_buffer_switch_republishes_buffer_local_mirrors() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let default = eval(&mut ev, "max-lisp-eval-depth");
    assert_eq!(
        eval(
            &mut ev,
            "(progn (set-buffer (get-buffer-create \" tom-x\")) (make-local-variable (quote max-lisp-eval-depth)) (setq max-lisp-eval-depth 300) max-lisp-eval-depth)"
        ),
        "300"
    );
    assert_eq!(ev.max_depth, 300);
    eval(&mut ev, "(set-buffer (get-buffer-create \" tom-y\"))");
    assert_eq!(
        ev.max_depth.to_string(),
        default,
        "leaving the buffer restores the default limit"
    );
    eval(&mut ev, "(set-buffer \" tom-x\")");
    assert_eq!(ev.max_depth, 300, "entering it again shows its local limit");
}

/// The switch republishes only the mirrors of variables bound locally in the
/// buffer left or the buffer entered (Option S r2, lead #21940 item 4). A
/// variable made buffer-local somewhere else shows its default on both sides
/// of a switch between two other buffers, so its mirror is not touched: a
/// sentinel written into it survives. RED before, when every switch
/// republished each mirror whose variable was buffer-local anywhere.
#[test]
fn a_switch_between_buffers_without_a_local_republishes_nothing() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" gate-x\")) (make-local-variable (quote max-lisp-eval-depth)) (setq max-lisp-eval-depth 300) (set-buffer (get-buffer-create \" gate-y\")) (get-buffer-create \" gate-z\"))",
    );
    let sentinel = 4242;
    ev.max_depth = sentinel;
    eval(&mut ev, "(set-buffer \" gate-z\")");
    assert_eq!(
        ev.max_depth, sentinel,
        "y -> z holds no local: no republish"
    );
    eval(&mut ev, "(set-buffer \" gate-x\")");
    assert_eq!(ev.max_depth, 300, "z -> x enters the local binding");
}

/// The storage-only restore (the abandon path of a save-current-buffer or
/// save-excursion unwind) goes through the seam too, so the mirrors follow
/// the restored buffer as GNU's unwind `set_buffer_internal` swaps its
/// bindings in. RED before: that restore switched raw and the limit stayed
/// the default.
#[test]
fn the_storage_only_restore_republishes_buffer_local_mirrors() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let default = eval(&mut ev, "max-lisp-eval-depth");
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" restore-x\")) (make-local-variable (quote max-lisp-eval-depth)) (setq max-lisp-eval-depth 300) (set-buffer (get-buffer-create \" restore-y\")))",
    );
    assert_eq!(ev.max_depth.to_string(), default);
    let x = ev
        .edit
        .buffers
        .find_buffer_by_name(" restore-x")
        .expect("restore-x exists");
    ev.restore_current_buffer_storage_if_live(x);
    assert_eq!(ev.max_depth, 300);
}

/// `set-buffer-local-toplevel-value` in the current buffer, with no `let`
/// of the variable active, makes a local and sets it (GNU eval.c:875-876,
/// `Fset (Fmake_local_variable (var), value)`), so the mirror shows the new
/// local at once. RED before (Option S r2, lead #21940 item 5): that
/// fallback stored the value without publishing it, and the limit stayed the
/// default until the next switch.
#[test]
fn set_buffer_local_toplevel_value_in_the_current_buffer_publishes_the_mirror() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (set-buffer (get-buffer-create \" toplevel-x\")) (set-buffer-local-toplevel-value 'max-lisp-eval-depth 300))",
    );
    assert_eq!(eval(&mut ev, "max-lisp-eval-depth"), "300");
    assert_eq!(ev.max_depth, 300);
}

/// A mirrored variable is known by identity, not by name: the Context maps
/// each mirror's canonical symbol back to it, and an uninterned symbol with
/// the same name to nothing, so a write to the namesake publishes no mirror
/// (Option S r4, lead #22248 B1).
#[test]
fn a_host_mirror_is_known_by_identity_not_by_name() {
    use super::super::HostMirror;
    let ev = Context::new(crate::test_utils::unit_runtime());
    for mirror in HostMirror::ALL {
        let name = neovm_value::symbol::HOST_MIRRORED_VARIABLES[mirror as usize];
        assert_eq!(ev.host_mirror_of(intern(name)), Some(mirror), "{name}");
        let namesake = neovm_value::intern::make_uninterned_symbol(name);
        assert_eq!(ev.host_mirror_of(namesake), None, "{name}'s namesake");
    }
}

/// The mirrored locals buffer NAME's mask records, by position.
fn mask_of(ev: &Context, name: &str) -> Vec<usize> {
    let id = ev
        .edit
        .buffers
        .find_buffer_by_name(name)
        .expect("buffer exists");
    ev.edit
        .buffers
        .get(id)
        .expect("live buffer")
        .host_mirror_mask()
        .indices()
        .collect()
}

/// A buffer's host-mirror mask records the mirrored variables it holds a
/// local of: making one local sets its bit in that buffer only, and killing
/// the local (one, or all) clears it. A buffer switch republishes only the
/// two buffers' bits (Option S r3, lead #22094 R1). The automatic local is
/// `an_automatic_local_sets_the_bit_of_the_buffer_it_lands_in`.
#[test]
fn a_buffer_records_the_mirrored_locals_it_holds() {
    use super::super::HostMirror;
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (get-buffer-create \" mask-y\") (set-buffer (get-buffer-create \" mask-x\")) (make-local-variable 'case-fold-search) (make-local-variable 'inhibit-quit))",
    );
    assert_eq!(
        mask_of(&ev, " mask-x"),
        vec![HostMirror::InhibitQuit as usize]
    );
    assert_eq!(
        mask_of(&ev, " mask-y"),
        Vec::<usize>::new(),
        "other buffers"
    );
    eval(&mut ev, "(kill-local-variable 'inhibit-quit)");
    assert_eq!(mask_of(&ev, " mask-x"), Vec::<usize>::new(), "kill-local");
    eval(
        &mut ev,
        "(progn (make-local-variable 'max-lisp-eval-depth) (setq max-lisp-eval-depth 900))",
    );
    assert_eq!(
        mask_of(&ev, " mask-x"),
        vec![HostMirror::MaxLispEvalDepth as usize]
    );
    eval(&mut ev, "(kill-all-local-variables)");
    assert_eq!(mask_of(&ev, " mask-x"), Vec::<usize>::new(), "kill-all");
}

/// The unit twin of the buffer-local `inhibit-quit` VERIFY row: the mirror
/// the quit check reads follows the current buffer.
#[test]
fn a_buffer_local_inhibit_quit_mirror_follows_the_current_buffer() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    eval(
        &mut ev,
        "(progn (get-buffer-create \" iq-y\") (set-buffer (get-buffer-create \" iq-x\")) (make-local-variable 'inhibit-quit) (setq inhibit-quit t))",
    );
    assert!(ev.inhibit_quit.is_truthy(), "in the buffer with the local");
    eval(&mut ev, "(set-buffer \" iq-y\")");
    assert!(ev.inhibit_quit.is_nil(), "left it");
    eval(&mut ev, "(set-buffer \" iq-x\")");
    assert!(ev.inhibit_quit.is_truthy(), "back in it");
}

/// B1 (Option S r4, lead #22248): `kill-local-variable` of an uninterned
/// symbol named `max-lisp-eval-depth` removes only that symbol's local, so
/// the buffer keeps its real local and its bit, and leaving the buffer
/// restores the default limit. RED at b367aaf453: the namesake's kill
/// cleared the bit by name, and the limit stayed 300 in the other buffer.
#[test]
fn an_uninterned_namesake_keeps_the_mirror_bit_of_the_real_local() {
    use super::super::HostMirror;
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let default = eval(&mut ev, "max-lisp-eval-depth");
    assert_eq!(
        eval(
            &mut ev,
            "(progn (get-buffer-create \" un-y\") (set-buffer (get-buffer-create \" un-x\")) (make-local-variable 'max-lisp-eval-depth) (setq max-lisp-eval-depth 300) (let ((s (make-symbol \"max-lisp-eval-depth\"))) (make-local-variable s) (kill-local-variable s)) (list max-lisp-eval-depth (local-variable-p 'max-lisp-eval-depth)))"
        ),
        "(300 t)"
    );
    assert_eq!(
        mask_of(&ev, " un-x"),
        vec![HostMirror::MaxLispEvalDepth as usize]
    );
    eval(&mut ev, "(set-buffer \" un-y\")");
    assert_eq!(ev.max_depth.to_string(), default, "left the local");
    eval(&mut ev, "(set-buffer \" un-x\")");
    assert_eq!(ev.max_depth, 300, "back in it");
}

/// M2: a `setq` of an automatic buffer-local (`make-variable-buffer-local`)
/// makes the local in the buffer it runs in, and that buffer's bit follows
/// (the `replace_alist` prefix walk), so a switch into it shows the local.
#[test]
fn an_automatic_local_sets_the_bit_of_the_buffer_it_lands_in() {
    use super::super::HostMirror;
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(
            &mut ev,
            "(progn (get-buffer-create \" al-y\") (make-variable-buffer-local 'inhibit-quit) (save-current-buffer (set-buffer (get-buffer-create \" al-x\")) (setq inhibit-quit t)) (set-buffer \" al-y\") (list inhibit-quit (local-variable-p 'inhibit-quit (get-buffer \" al-x\"))))"
        ),
        "(nil t)"
    );
    assert_eq!(
        mask_of(&ev, " al-x"),
        vec![HostMirror::InhibitQuit as usize]
    );
    assert_eq!(mask_of(&ev, " al-y"), Vec::<usize>::new());
    assert!(ev.inhibit_quit.is_nil());
    eval(&mut ev, "(set-buffer \" al-x\")");
    assert!(ev.inhibit_quit.is_truthy(), "entered the automatic local");
    eval(&mut ev, "(set-buffer \" al-y\")");
    assert!(ev.inhibit_quit.is_nil(), "left it");
}

/// M3: `kill-all-local-variables` keeps a `permanent-local` mirrored local,
/// and its bit (`retain_bindings` recounts the kept entries), so a switch
/// away and back still shows it.
#[test]
fn kill_all_keeps_the_bit_of_a_permanent_local_mirrored_variable() {
    use super::super::HostMirror;
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let default = eval(&mut ev, "max-lisp-eval-depth");
    assert_eq!(
        eval(
            &mut ev,
            "(progn (get-buffer-create \" pl-y\") (put 'max-lisp-eval-depth 'permanent-local t) (set-buffer (get-buffer-create \" pl-x\")) (set (make-local-variable 'max-lisp-eval-depth) 300) (kill-all-local-variables) (list max-lisp-eval-depth (local-variable-p 'max-lisp-eval-depth)))"
        ),
        "(300 t)"
    );
    assert_eq!(
        mask_of(&ev, " pl-x"),
        vec![HostMirror::MaxLispEvalDepth as usize]
    );
    assert_eq!(ev.max_depth, 300);
    eval(&mut ev, "(set-buffer \" pl-y\")");
    assert_eq!(ev.max_depth.to_string(), default, "left it");
    eval(&mut ev, "(set-buffer \" pl-x\")");
    assert_eq!(ev.max_depth, 300, "back in it");
}

/// M4: an indirect buffer made with CLONE copies its base's locals, and the
/// clone's mask has their bits, so a switch into the clone shows the local.
#[test]
fn an_indirect_clone_carries_the_mirror_bit_of_its_base() {
    use super::super::HostMirror;
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let default = eval(&mut ev, "max-lisp-eval-depth");
    assert_eq!(
        eval(
            &mut ev,
            "(progn (get-buffer-create \" ic-y\") (save-current-buffer (set-buffer (get-buffer-create \" ic-base\")) (set (make-local-variable 'max-lisp-eval-depth) 300)) (list (buffer-local-value 'max-lisp-eval-depth (make-indirect-buffer \" ic-base\" \" ic-clone\" t)) max-lisp-eval-depth))"
        ),
        format!("(300 {default})")
    );
    assert_eq!(
        mask_of(&ev, " ic-clone"),
        vec![HostMirror::MaxLispEvalDepth as usize]
    );
    eval(&mut ev, "(set-buffer \" ic-clone\")");
    assert_eq!(ev.max_depth, 300, "entered the clone");
    eval(&mut ev, "(set-buffer \" ic-y\")");
    assert_eq!(ev.max_depth.to_string(), default, "left it");
}

/// The mask invariant, path by path (review suggestion): after each form,
/// every live buffer's mask holds the bit of every mirrored local it has. A
/// stale-clear fails here at once, without needing a switch to expose it.
/// (`kill-buffer` is an absent layer in this runtime; its reset recounts the
/// mask to EMPTY and is covered by the kill_buffer rows.)
#[test]
fn every_local_path_keeps_each_buffers_mask_a_superset_of_its_mirrored_locals() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let forms = [
        "(set-buffer (get-buffer-create \" inv-x\"))",
        "(set (make-local-variable 'max-lisp-eval-depth) 300)",
        "(let ((s (make-symbol \"max-lisp-eval-depth\"))) (make-local-variable s) (set s 1) (kill-local-variable s))",
        "(let ((s (make-symbol \"inhibit-quit\"))) (set (make-local-variable s) t) (kill-local-variable s))",
        "(set-buffer-local-toplevel-value 'inhibit-quit nil)",
        "(save-current-buffer (set-buffer (get-buffer-create \" inv-y\")) (set (make-local-variable 'throw-on-input) nil))",
        "(make-variable-buffer-local 'quit-flag)",
        "(save-current-buffer (set-buffer \" inv-y\") (setq quit-flag nil))",
        "(put 'max-lisp-eval-depth 'permanent-local t)",
        "(kill-all-local-variables)",
        "(make-indirect-buffer \" inv-x\" \" inv-clone\" t)",
        "(kill-local-variable 'max-lisp-eval-depth)",
        "(save-current-buffer (set-buffer \" inv-clone\") (kill-all-local-variables))",
        "(set-buffer \" inv-y\")",
    ];
    for form in forms {
        let result = eval(&mut ev, form);
        assert!(!result.starts_with("ERR"), "{form}: {result}");
        for id in ev.edit.buffers.buffer_list() {
            let buffer = ev.edit.buffers.get(id).expect("listed buffer is live");
            assert!(
                buffer
                    .host_mirror_mask_counted()
                    .is_subset_of(buffer.host_mirror_mask()),
                "after {form}: a buffer's mask lost the bit of a local it holds"
            );
        }
    }
}
