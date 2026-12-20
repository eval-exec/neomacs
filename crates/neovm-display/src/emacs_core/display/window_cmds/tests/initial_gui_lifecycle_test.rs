use super::*;
use crate::emacs_core::display_host::InitialGuiFrameDefaults;
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt};
use crate::window::{FrameDisplayIdentity, FrameId, FrameVisibility};
use neomacs_display_protocol::{GraphicalBackend, GraphicalDisplayIdentity};

fn initial_host() -> RecordingDisplayHost {
    RecordingDisplayHost {
        initial_gui_defaults: Some(InitialGuiFrameDefaults {
            display: GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11),
            font: resolved_frame_font(
                "Initial Mono",
                "InitialMono-Regular",
                130,
                FontPxProbeResult {
                    pixel_size: 17,
                    height: 18,
                    ascent: 14,
                    descent: 4,
                    max_width: 9,
                    space_width: 9,
                    average_width: 9,
                },
            ),
            size: GuiFrameHostSize {
                width: 745,
                height: 680,
            },
        }),
        ..RecordingDisplayHost::default()
    }
}

/// Make FRAME's keyboard current, as GNU does when input arrives from its
/// terminal (`read_char`).  `select-frame` alone moves only the binding
/// owner (`kboard_for_bindings`), not `current_kboard`, whose board the key
/// reader translates with.
fn make_frame_input_current(eval: &mut Context, frame: FrameId) {
    let kb = eval.frame_kboard(frame).expect("live frame");
    eval.set_current_kboard(kb);
}

fn terminal_startup_context() -> Context {
    let mut eval = Context::new(crate::test_utils::unit_runtime());
    let buffer = eval.edit.buffers.create_buffer("*scratch*");
    eval.edit.buffers.set_current(buffer);
    let terminal = eval.frame_manager_mut().create_frame("F1", 80, 25, buffer);
    let frame = eval.frame_manager_mut().get_mut(terminal).unwrap();
    frame.set_window_system(None);
    frame.char_width = 1.0;
    frame.char_height = 1.0;
    frame.displays_chrome = false;
    eval
}

#[test]
fn window_system_variable_follows_initial_frame_selection_and_dynamic_binding() {
    // GNU dispnew.c DEFVAR_KBOARD forwards window-system through the
    // selected frame's keyboard. Initial terminal state must not become a
    // permanent global nil after Lisp selects its first graphical frame.
    let mut eval = terminal_startup_context();
    let terminal = eval.frame_manager().selected_frame().unwrap().id;
    crate::emacs_core::terminal::pure::configure_terminal_runtime(
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::window_system(
            GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11),
        ),
    );
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        1,
        "initial_terminal",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::inactive(),
    );
    eval.frame_manager_mut()
        .get_mut(terminal)
        .unwrap()
        .terminal_id = 1;
    eval.set_variable("window-system", Value::NIL);
    eval.set_variable("initial-window-system", Value::symbol("neo"));
    eval.set_variable("issue417-terminal", Value::make_frame(terminal.0));
    eval.set_display_host(Box::new(initial_host()));
    let graphical = eval
        .eval_str("(x-create-frame '((visibility . nil)))")
        .unwrap();
    eval.set_variable("issue417-graphical", graphical);

    let observed: Vec<_> = eval
        .eval_str_each(
            "(progn
               (select-frame issue417-terminal)
               (list window-system (symbol-value 'window-system) (window-system)))
             (progn
               (select-frame issue417-graphical)
               (list window-system (symbol-value 'window-system) (window-system)))
             (let ((window-system 'w32))
               (select-frame issue417-graphical)
               (list window-system
                     (progn (select-frame issue417-terminal) window-system)
                     (progn (select-frame issue417-graphical) window-system)
                     (symbol-value 'window-system)
                     (window-system)))
             window-system
             (progn
               (select-frame issue417-terminal)
               (list window-system (symbol-value 'window-system) (window-system)))
             (progn
               (select-frame issue417-graphical)
               (list window-system (symbol-value 'window-system) (window-system)))",
        )
        .iter()
        .map(format_eval_result)
        .collect();
    assert_eq!(
        observed,
        [
            "OK (nil nil nil)",
            "OK (x x x)",
            "OK (w32 nil w32 w32 x)",
            "OK x",
            "OK (nil nil nil)",
            "OK (x x x)",
        ]
    );
}

#[test]
fn graphical_terminal_initialization_replaces_cached_tty_keyboard_lifetime() {
    let mut eval = terminal_startup_context();
    let terminal = eval.frame_manager().selected_frame().unwrap().id;
    eval.set_variable("issue417-terminal", Value::make_frame(terminal.0));
    assert_eq!(
        format_eval_result(
            &eval.eval_str("(progn (select-frame issue417-terminal) window-system)")
        ),
        "OK nil",
    );
    let depth = eval.specpdl().len();
    eval.try_specbind(
        neovm_value::intern::intern("window-system"),
        Value::symbol("w32"),
    )
    .unwrap();

    eval.initialize_graphical_terminal(GraphicalDisplayIdentity::anonymous_connection(
        GraphicalBackend::X11,
    ));
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        1,
        "initial_terminal",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::inactive(),
    );
    eval.frame_manager_mut()
        .get_mut(terminal)
        .unwrap()
        .terminal_id = 1;
    // The host reassigned this frame in place. Lisp's same-frame selection
    // is a no-op, so explicitly publish the new terminal ownership.
    eval.sync_keyboard_terminal_owner();
    eval.set_display_host(Box::new(initial_host()));
    eval.eval_str("(select-frame issue417-terminal)").unwrap();
    assert_eq!(
        format_eval_result(&eval.eval_str("window-system")),
        "OK nil"
    );
    let graphical = eval
        .eval_str("(x-create-frame '((visibility . nil)))")
        .unwrap();
    eval.set_variable("issue417-graphical", graphical);
    assert_eq!(
        format_eval_result(
            &eval.eval_str("(progn (select-frame issue417-graphical) window-system)")
        ),
        "OK x",
    );

    // A binding from the cached TTY lifetime must not restore through the
    // same terminal number after the graphical connection replaced it.
    eval.unbind_to(depth);
    assert_eq!(
        format_eval_result(&eval.eval_str("(list window-system (window-system))")),
        "OK (x x)",
    );
}

#[test]
fn first_graphical_frame_uses_opened_host_font_instead_of_terminal_cells() {
    let mut eval = terminal_startup_context();
    let host = initial_host();
    let requests = host.realized.clone();
    eval.set_display_host(Box::new(host));

    let value = eval
        .eval_str("(x-create-frame '((name . \"Initial\")))")
        .unwrap();
    let frame = eval
        .frame_manager()
        .get(FrameId(value.as_frame_id().unwrap()))
        .unwrap();
    assert_eq!(frame.char_width, 9.0);
    assert_eq!(frame.char_height, 18.0);
    assert_eq!(frame.font_pixel_size, 17.0);
    assert_eq!(frame.font_ascent, 14.0);
    assert!(
        matches!(frame.display_identity(), FrameDisplayIdentity::Graphical(display)
        if display.backend() == GraphicalBackend::X11)
    );
    assert_eq!((frame.width, frame.height), (745, 680));
    assert_eq!(
        (requests.borrow()[0].width, requests.borrow()[0].height),
        (745, 680)
    );
    assert!(frame.frame_font.is_some_and(|font| font.is_font_object()));
}

#[test]
fn raw_visible_initial_frame_finishes_without_make_frame_wrapper() {
    let mut eval = terminal_startup_context();
    let host = initial_host();
    let finished = host.finished.clone();
    eval.set_display_host(Box::new(host));

    let value = eval.eval_str("(x-create-frame nil)").unwrap();
    let frame = eval
        .frame_manager()
        .get(FrameId(value.as_frame_id().unwrap()))
        .unwrap();
    let finished = finished.borrow();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].frame_id, frame.id);
    assert_eq!((finished[0].width, finished[0].height), (745, 680));
    assert_eq!(
        finished[0].geometry_hints,
        frame.gui_geometry_hints(Default::default())
    );
    assert_eq!(finished[0].visibility, FrameVisibility::Visible);
    assert!(finished[0].decorated);
    assert_eq!(frame.char_height, 18.0);
}

#[test]
fn raw_invisible_initial_frame_defers_finish_until_lisp_finalization() {
    let mut eval = terminal_startup_context();
    let host = initial_host();
    let finished = host.finished.clone();
    eval.set_display_host(Box::new(host));

    eval.eval_str("(x-create-frame '((visibility . nil)))")
        .unwrap();
    assert!(finished.borrow().is_empty());
}

#[test]
fn initial_gui_default_face_starts_from_its_opened_font_before_lisp_finalization() {
    let mut eval = terminal_startup_context();
    eval.set_display_host(Box::new(initial_host()));
    eval.eval_str("(setq issue417-frame (x-create-frame nil))")
        .unwrap();

    let family = eval
        .eval_str("(internal-get-lisp-face-attribute 'default :family issue417-frame)")
        .unwrap();
    let height = eval
        .eval_str("(internal-get-lisp-face-attribute 'default :height issue417-frame)")
        .unwrap();
    assert_eq!(family.as_utf8_str(), Some("Initial Mono"));
    assert_eq!(height, Value::fixnum(130));
}

#[test]
/// A reopened GUI owns an opened default font independently of terminal faces
/// and of the renderer's one-shot primary-window adoption.
fn reopened_gui_default_face_starts_from_its_opened_font_after_primary_adoption() {
    let mut eval = terminal_startup_context();
    eval.eval_str(
        "(setq issue688-terminal (selected-frame))
         (internal-set-lisp-face-attribute 'default :family \"default\" issue688-terminal)
         (internal-set-lisp-face-attribute 'default :height 1 issue688-terminal)",
    )
    .unwrap();
    let host = initial_host();
    let realized = host.realized.clone();
    eval.set_display_host(Box::new(host));
    eval.eval_str(
        "(setq issue688-first (x-create-frame nil))
         (delete-frame issue688-first t)
         (select-frame issue688-terminal)
         (setq issue688-reopened (x-create-frame nil))",
    )
    .unwrap();
    assert_eq!(realized.borrow().len(), 2);
    let frame_id = FrameId(
        eval.eval_str("issue688-reopened")
            .unwrap()
            .as_frame_id()
            .unwrap(),
    );
    let frame = eval.frame_manager().get(frame_id).unwrap();
    assert_eq!((frame.char_width, frame.char_height), (9.0, 18.0));

    // GNU initializes each new graphical frame's default face from its
    // opened font (xfns.c:init_frame_faces, xfaces.c:realize_default_face).
    // The retained daemon terminal's synthetic default/1 face is unrelated
    // to the GUI font, including after the first native window was adopted.
    let family = eval
        .eval_str("(internal-get-lisp-face-attribute 'default :family issue688-reopened)")
        .unwrap();
    let height = eval
        .eval_str("(internal-get-lisp-face-attribute 'default :height issue688-reopened)")
        .unwrap();
    assert_eq!(family.as_utf8_str(), Some("Initial Mono"));
    assert_eq!(height, Value::fixnum(130));
    assert_eq!(
        eval.eval_str(
            "(fontp (internal-get-lisp-face-attribute 'default :font issue688-reopened))",
        )
        .unwrap(),
        Value::T,
        "a reopened GUI default face must retain its opened font object",
    );
}

#[test]
fn initial_gui_font_seeding_preserves_early_init_new_frame_overrides() {
    let mut eval = terminal_startup_context();
    eval.eval_str("(internal-set-lisp-face-attribute 'default :family \"Configured Mono\" t)")
        .unwrap();
    eval.eval_str("(internal-set-lisp-face-attribute 'default :height 210 t)")
        .unwrap();
    eval.set_display_host(Box::new(initial_host()));
    eval.eval_str("(setq issue417-frame (x-create-frame nil))")
        .unwrap();

    // GNU's faces.el applies new-frame overrides after raw frame creation.
    // Seeding the opened default must not replace that later authority.
    eval.eval_str("(internal-merge-in-global-face 'default issue417-frame)")
        .unwrap();
    for frame in ["t", "issue417-frame"] {
        let family = eval
            .eval_str(&format!(
                "(internal-get-lisp-face-attribute 'default :family {frame})"
            ))
            .unwrap();
        let height = eval
            .eval_str(&format!(
                "(internal-get-lisp-face-attribute 'default :height {frame})"
            ))
            .unwrap();
        assert_eq!(family.as_utf8_str(), Some("Configured Mono"));
        assert_eq!(height, Value::fixnum(210));
    }
}

#[test]
fn initial_default_face_keeps_opened_font_after_user_font_parameter_is_cleared() {
    // GNU xfaces.c:set_lface_from_font stores the opened object in LFACE_FONT.
    // faces.el:x-create-frame-with-faces subsequently clears font-parameter
    // when no user font was requested; that request marker is not font storage.
    let mut eval = terminal_startup_context();
    eval.set_display_host(Box::new(initial_host()));
    eval.eval_str(
        "(setq issue417-frame (x-create-frame '((visibility . nil))))
         (select-frame issue417-frame)
         (setq issue417-opened-font
               (internal-get-lisp-face-attribute 'default :font issue417-frame))
         (setq issue417-opened-font-info (font-info issue417-opened-font))",
    )
    .unwrap();
    assert_eq!(
        eval.eval_str("(fontp issue417-opened-font)").unwrap(),
        Value::T,
        "the raw initial frame must already own an opened font",
    );
    eval.eval_str("(modify-frame-parameters issue417-frame '((font-parameter . nil)))")
        .unwrap();
    assert_eq!(
        eval.eval_str("(fontp (internal-get-lisp-face-attribute 'default :font issue417-frame))")
            .unwrap(),
        Value::T,
        "clearing the user request must preserve the frame-local opened font",
    );
    assert_eq!(
        eval.eval_str(
            "(let ((font (internal-get-lisp-face-attribute 'default :font issue417-frame)))
               (and (eq font issue417-opened-font)
                    (equal (font-info font) issue417-opened-font-info)))"
        )
        .unwrap(),
        Value::T,
        "the opened font and its public metrics must survive Lisp finalization",
    );
}

#[test]
fn daemon_created_gui_frame_translates_function_keys_with_isolated_kboard_maps() {
    // Issue #894 / GNU src/keyboard.c:13108-13134 (init_kboard) and
    // src/data.c:1314-1356 (kboard_for_bindings):
    // input-decode-map and local-function-key-map are DEFVAR_KBOARD slots,
    // each initialized per terminal with local-function-key-map inheriting
    // from function-key-map.  Retiring the unattached initial terminal during
    // daemon startup and later opening a graphical terminal must give the GUI
    // terminal its own initialized translation maps synced to its KBoard.
    let mut eval = terminal_startup_context();
    let initial_frame = eval.frame_manager().selected_frame().unwrap().id;
    crate::emacs_core::terminal::pure::ensure_terminal_runtime_owner(
        1,
        "initial_terminal",
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::inactive(),
    );
    eval.frame_manager_mut()
        .get_mut(initial_frame)
        .unwrap()
        .terminal_id = 1;
    crate::emacs_core::terminal::pure::retire_unattached_initial_terminal(&mut eval)
        .expect("daemon startup retires unattached terminal 0");

    // Seed standard function-key-map entries (matching lisp/simple.el).
    eval.eval_str(
        "(progn
           (define-key function-key-map [return] [13])
           (define-key function-key-map [tab] [9])
           (define-key function-key-map [backspace] [127])
           (define-key function-key-map [M-backspace] [134217855]))",
    )
    .unwrap();

    eval.set_variable("issue894-initial", Value::make_frame(initial_frame.0));
    eval.eval_str(
        "(progn
           (setq issue894-init-lfkm local-function-key-map)
           (setq issue894-init-idm input-decode-map))",
    )
    .unwrap();

    // Simulate client x-open-connection while the daemon's initial frame on
    // terminal 1 is still selected (matching display/mod.rs:3436-3438).
    let identity = GraphicalDisplayIdentity::anonymous_connection(GraphicalBackend::X11);
    crate::emacs_core::terminal::pure::configure_terminal_runtime(
        crate::emacs_core::terminal::pure::TerminalRuntimeConfig::window_system(identity.clone()),
    );
    eval.initialize_graphical_terminal(identity);
    eval.sync_keyboard_terminal_owner();
    eval.set_display_host(Box::new(initial_host()));
    let graphical = eval
        .eval_str("(x-create-frame '((visibility . nil)))")
        .unwrap();
    eval.set_variable("issue894-gui", graphical);
    let gui_frame = FrameId(
        graphical
            .as_frame_id()
            .expect("x-create-frame returns a frame"),
    );

    // Run x-setup-function-keys-style splicing inside a selected GUI frame
    // and verify both per-terminal isolation and KBoard synchronization.
    let setup_check = eval
        .eval_str(
            "(progn
               (select-frame issue894-gui)
               (let ((parent-is-fkm (eq (keymap-parent local-function-key-map) function-key-map))
                     (same-lfkm (eq local-function-key-map issue894-init-lfkm))
                     (same-idm (eq input-decode-map issue894-init-idm))
                     (alt (make-sparse-keymap)))
                 (define-key alt [return] [13])
                 (define-key alt [tab] [9])
                 (define-key alt [backspace] [127])
                 (define-key alt [M-backspace] [134217855])
                 (define-key alt [f24] [?X])
                 (set-keymap-parent alt (keymap-parent local-function-key-map))
                 (set-keymap-parent local-function-key-map alt)
                 (define-key input-decode-map [f23] [?Y])
                 (list parent-is-fkm same-lfkm same-idm)))",
        )
        .unwrap();
    assert_eq!(
        format_eval_result(&Ok(setup_check)),
        "OK (t nil nil)",
        "daemon-created GUI frame must own distinct kboard maps inheriting function-key-map",
    );

    // The active KBoard's translation maps must be the exact same Lisp keymaps
    // as the GUI terminal's Lisp variables (not Value::NIL).
    let gui_lfkm = eval.eval_str("local-function-key-map").unwrap();
    let gui_idm = eval.eval_str("input-decode-map").unwrap();
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        gui_lfkm,
        "GUI KBoard local_function_key_map must match Lisp local-function-key-map",
    );
    assert_eq!(
        eval.command_loop().keyboard.input_decode_map(),
        gui_idm,
        "GUI KBoard input_decode_map must match Lisp input-decode-map",
    );
    eval.set_variable(
        "issue894-kb-lfkm",
        eval.command_loop().keyboard.local_function_key_map(),
    );
    eval.set_variable(
        "issue894-kb-idm",
        eval.command_loop().keyboard.input_decode_map(),
    );
    let kb_lookups = eval
        .eval_str(
            "(list (lookup-key issue894-kb-lfkm [return])
                   (lookup-key issue894-kb-lfkm [tab])
                   (lookup-key issue894-kb-lfkm [backspace])
                   (lookup-key issue894-kb-lfkm [M-backspace])
                   (lookup-key issue894-kb-lfkm [f24])
                   (lookup-key issue894-kb-idm [f23]))",
        )
        .unwrap();
    assert_eq!(
        format_eval_result(&Ok(kb_lookups)),
        "OK ([13] [9] [127] [134217855] [88] [89])",
        "GUI KBoard maps must resolve Return/Tab/Backspace/M-Backspace and GUI-local bindings",
    );

    // The daemon's initial terminal 1 must NOT have received the GUI terminal's
    // f24 / f23 translations, while still inheriting function-key-map.
    eval.eval_str("(select-frame issue894-initial)").unwrap();
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        gui_lfkm,
        "select-frame leaves the GUI terminal's keyboard current",
    );
    make_frame_input_current(&mut eval, initial_frame);
    let init_lfkm = eval.eval_str("local-function-key-map").unwrap();
    let init_idm = eval.eval_str("input-decode-map").unwrap();
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        init_lfkm,
    );
    assert_eq!(eval.command_loop().keyboard.input_decode_map(), init_idm);
    eval.set_variable(
        "issue894-init-kb-lfkm",
        eval.command_loop().keyboard.local_function_key_map(),
    );
    eval.set_variable(
        "issue894-init-kb-idm",
        eval.command_loop().keyboard.input_decode_map(),
    );
    let init_lookups = eval
        .eval_str(
            "(list (lookup-key issue894-init-kb-lfkm [f24])
                   (lookup-key issue894-init-kb-idm [f23])
                   (lookup-key issue894-init-kb-lfkm [return]))",
        )
        .unwrap();
    assert_eq!(
        format_eval_result(&Ok(init_lookups)),
        "OK (nil nil [13])",
        "initial daemon terminal KBoard must stay isolated from GUI terminal bindings",
    );

    // let-binding local-function-key-map on the GUI terminal, switching to the
    // initial terminal, and unwinding while on the initial terminal must restore
    // the GUI terminal's KBoard map.
    eval.eval_str(
        "(progn
           (setq issue894-temp-map (make-sparse-keymap))
           (define-key issue894-temp-map [f22] [?Z])
           (select-frame issue894-gui))",
    )
    .unwrap();
    make_frame_input_current(&mut eval, gui_frame);
    let depth = eval.specpdl().len();
    let temp_map = eval.eval_str("issue894-temp-map").unwrap();
    eval.try_specbind(
        neovm_value::intern::intern("local-function-key-map"),
        temp_map,
    )
    .unwrap();
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        temp_map,
        "let-bound local-function-key-map must update the bound GUI terminal's KBoard",
    );
    eval.eval_str("(select-frame issue894-initial)").unwrap();
    make_frame_input_current(&mut eval, initial_frame);
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        init_lfkm,
        "let-bound local-function-key-map on GUI terminal must not affect initial terminal",
    );
    eval.unbind_to(depth);
    eval.eval_str("(select-frame issue894-gui)").unwrap();
    make_frame_input_current(&mut eval, gui_frame);
    assert_eq!(
        eval.command_loop().keyboard.local_function_key_map(),
        gui_lfkm,
        "unbinding local-function-key-map while another terminal is selected must restore GUI KBoard",
    );
}
