//! GNU `icon-type` on a live GUI frame stores the value, then asks the host.
//!
//! `gui_set_frame_parameters_1` (`src/frame.c`) stores before the backend
//! setter. On X11 (`src/xfns.c` `x_set_icon_type`) a file path is handed to
//! the bitmap hook even when the file is not an image, and the same string
//! twice does not ask again. `nil` clears the bitmap. Windows and NS select
//! a different update for `nil`; those Lisp results are source-only here.

use std::cell::RefCell;
use std::rc::Rc;

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::frame_host::FrameIconRequest;
use neovm_eval::emacs_core::print::format_eval_result;
use neovm_value::value::Value;

use crate::test_utils::window_cmds_host::RecordingDisplayHost;
use crate::window::{DisplayFrameExt, DisplayFrameManagerExt, FrameId, FrameParam};

fn gui_icon_host() -> (
    Context,
    Rc<RefCell<Vec<(FrameId, FrameIconRequest)>>>,
    FrameId,
) {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 800, 600, buf);
    assert!(ev.frame_manager_mut().select_frame(root));
    {
        let frame = ev.frame_manager_mut().get_mut(root).expect("frame");
        frame.set_window_system(Some(Value::symbol("x")));
        frame.install_gnu_gui_default_parameters();
    }
    let host = RecordingDisplayHost::new();
    let icons = host.icon_changes.clone();
    ev.set_display_host(Box::new(host));
    (ev, icons, root)
}

fn eval_ok(ev: &mut Context, form: &str) -> String {
    let values = ev.eval_str_each(form);
    format_eval_result(&values[0])
}

#[test]
fn gui_icon_type_file_nil_and_repeat_reach_the_host() {
    let (mut ev, icons, root) = gui_icon_host();
    let default_text = if cfg!(any(target_os = "windows", target_os = "macos")) {
        "nil"
    } else {
        "t"
    };
    assert_eq!(
        eval_ok(&mut ev, "(frame-parameter nil 'icon-type)"),
        format!("OK {default_text}"),
        "a GUI frame reports the platform default before Lisp sets icon-type"
    );
    assert!(
        icons.borrow().is_empty(),
        "reading the default must not touch the native icon"
    );

    assert_eq!(
        eval_ok(
            &mut ev,
            r#"(modify-frame-parameters nil '((icon-type . "/icons/app.png")))"#
        ),
        "OK nil"
    );
    assert_eq!(
        icons.borrow().as_slice(),
        [(root, FrameIconRequest::File("/icons/app.png".to_owned()))]
    );
    assert_eq!(
        ev.frame_manager()
            .get(root)
            .expect("frame")
            .known_parameter(FrameParam::IconType),
        Some(Value::string("/icons/app.png"))
    );

    assert_eq!(
        eval_ok(
            &mut ev,
            r#"(modify-frame-parameters nil '((icon-type . "/icons/app.png")))"#
        ),
        "OK nil"
    );
    // X's `x_set_icon_type` returns early for an equal string
    // (`xfns.c:1619-1621`); NS's `ns_set_icon_type` has no such test and sets the
    // icon again (`nsfns.m:929-960`).
    let expected_requests = if cfg!(target_os = "macos") { 2 } else { 1 };
    assert_eq!(
        icons.borrow().len(),
        expected_requests,
        "a repeated icon-type string follows the port's set_icon_type"
    );

    assert_eq!(
        eval_ok(
            &mut ev,
            r#"(condition-case err
                  (progn
                    (modify-frame-parameters nil '((icon-type . "/no/such/icon.xpm")))
                    'ok)
                  (error err))"#,
        ),
        "OK ok",
        "a missing file is stored and does not signal when the native window exists"
    );
    assert_eq!(
        icons.borrow().last().map(|(_, icon)| icon.clone()),
        Some(FrameIconRequest::File("/no/such/icon.xpm".to_owned()))
    );

    assert_eq!(
        eval_ok(
            &mut ev,
            "(modify-frame-parameters nil '((icon-type . nil)))"
        ),
        "OK nil"
    );
    if cfg!(any(target_os = "windows", target_os = "macos")) {
        assert_eq!(
            icons.borrow().last().map(|(_, icon)| icon.clone()),
            Some(FrameIconRequest::Default)
        );
    } else {
        // Attested on linux-gtk3: X11 `nil` keeps the existing `_NET_WM_ICON`
        // without asking the host to clear it (F1).
        assert_eq!(
            icons.borrow().len(),
            2,
            "X11 nil after a file must keep the previous icon with no host call"
        );
    }
    assert_eq!(
        eval_ok(&mut ev, "(frame-parameter nil 'icon-type)"),
        "OK nil"
    );

    // Restoring `t` after `nil` on X11 asks the host for Default.
    if !cfg!(any(target_os = "windows", target_os = "macos")) {
        assert_eq!(
            eval_ok(&mut ev, "(modify-frame-parameters nil '((icon-type . t)))"),
            "OK nil"
        );
        assert_eq!(
            icons.borrow().last().map(|(_, icon)| icon.clone()),
            Some(FrameIconRequest::Default)
        );
    }
}

#[test]
fn x_create_frame_applies_initial_icon_type_to_host() {
    let (mut ev, icons, _root) = gui_icon_host();
    let res = eval_ok(
        &mut ev,
        r#"(let ((f (x-create-frame '((icon-type . "/icons/new.png")))))
             (frame-parameter f 'icon-type))"#,
    );
    assert_eq!(res, "OK \"/icons/new.png\"");
    assert_eq!(
        icons.borrow().len(),
        1,
        "x-create-frame with icon-type must send the initial icon to the host (F3)"
    );
    assert_eq!(
        icons.borrow()[0].1,
        FrameIconRequest::File("/icons/new.png".to_owned())
    );
}

#[test]
fn tty_icon_type_stores_without_a_host_call() {
    crate::test_utils::init_test_tracing();
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    let buf = ev.edit.buffers.create_buffer("*scratch*");
    ev.edit.buffers.set_current(buf);
    let root = ev.frame_manager_mut().create_frame("Root", 80, 24, buf);
    assert!(ev.frame_manager_mut().select_frame(root));
    let host = RecordingDisplayHost::new();
    let icons = host.icon_changes.clone();
    ev.set_display_host(Box::new(host));

    assert_eq!(
        eval_ok(&mut ev, "(frame-parameter nil 'icon-type)"),
        "OK nil"
    );
    assert_eq!(
        eval_ok(
            &mut ev,
            r#"(progn (modify-frame-parameters nil '((icon-type . "/icons/app.png")))
                      (frame-parameter nil 'icon-type))"#,
        ),
        "OK \"/icons/app.png\""
    );
    assert!(
        icons.borrow().is_empty(),
        "a terminal frame has no icon window to update"
    );
}
