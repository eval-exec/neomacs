//! A local chrome binding must reach an ordinary redisplay within a command.
//! The interactive TTY reproducer also verifies actual terminal output. This
//! renderer spy exercises the redisplay skip gate and records its format.
//!
//! Frame creation is display's `DisplayFrameManagerExt`. Specpdl length and
//! the display-variable counter are the existing copied observers. Assertions
//! are unchanged.

use crate::emacs_core::eval::{Context, RedisplayHookPolicyGuard};
use crate::window::DisplayFrameManagerExt;
use neovm_value::intern::intern;
use neovm_value::value::Value;
use std::cell::RefCell;
use std::rc::Rc;

fn chrome_context(name: &'static str) -> (Context, Rc<RefCell<Vec<String>>>) {
    let mut eval = crate::test_utils::new_context();
    let buffer = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("current buffer");
    eval.frame_manager_mut()
        .create_frame("specpdl-chrome", 80 * 8, 24 * 16, buffer);
    eval.edit
        .buffers
        .get_mut(buffer)
        .unwrap()
        .insert("abc\ndef\n");
    eval.eval_str(&format!("(set (make-local-variable '{name}) \"OLD\")"))
        .expect("initial local format");
    let rendered = Rc::new(RefCell::new(Vec::new()));
    let observed = rendered.clone();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        // Chrome formats are BUFFER_OBJFWD slots. The bufferless variable
        // view deliberately has no value for these forwarded descriptors.
        let format = eval
            .variable_value_in_buffer(eval.edit.buffers.current_buffer(), intern(name))
            .expect("buffer-local chrome format");
        observed
            .borrow_mut()
            .push(crate::emacs_core::print::print_value(&format));
        // Match the renderer's acknowledgement so unchanged content cannot
        // mask the direct binding's responsibility to request redisplay.
        eval.edit
            .buffers
            .current_buffer()
            .unwrap()
            .reset_unchanged_region();
    }));
    (eval, rendered)
}

#[test]
fn local_chrome_binding_repaints_the_bound_format_without_a_force() {
    // This spy acknowledges text, but does not seal a GNU accepted frame.
    let _policy = RedisplayHookPolicyGuard::legacy();
    for name in ["mode-line-format", "header-line-format", "tab-line-format"] {
        let (mut eval, rendered) = chrome_context(name);
        eval.redisplay().expect("initial presentation");
        eval.eval_str(&format!("(let (({name} \"BOUND\")) (redisplay))"))
            .expect("bound presentation");
        assert_eq!(
            &*rendered.borrow(),
            &["\"OLD\"", "\"BOUND\""],
            "the renderer must receive the bound {name} within the command"
        );
    }
}

#[test]
fn local_chrome_unwind_repaints_the_restored_format_without_a_force() {
    let _policy = RedisplayHookPolicyGuard::legacy();
    for name in ["mode-line-format", "header-line-format", "tab-line-format"] {
        let (mut eval, rendered) = chrome_context(name);
        let scope = eval.specpdl_len_for_test();
        eval.try_specbind(intern(name), Value::string("BOUND"))
            .expect("local binding");
        // Present the bound format even before the bind publication fix, so
        // this regression independently requires restoration publication.
        eval.redisplay_with_force(true).expect("bound presentation");
        eval.unbind_to(scope);
        eval.redisplay().expect("restored presentation");
        assert_eq!(
            &*rendered.borrow(),
            &["\"BOUND\"", "\"OLD\""],
            "the renderer must receive restored {name} within the command"
        );
    }
}

#[test]
fn local_chrome_alias_binding_repaints_bound_and_restored_formats() {
    let _policy = RedisplayHookPolicyGuard::legacy();
    for name in ["mode-line-format", "header-line-format", "tab-line-format"] {
        let (mut eval, rendered) = chrome_context(name);
        eval.eval_str(&format!("(defvaralias 'ttykey-chrome-alias '{name})"))
            .expect("alias to the local chrome variable");
        eval.redisplay().expect("initial presentation");
        eval.eval_str("(let ((ttykey-chrome-alias \"BOUND\")) (redisplay))")
            .expect("aliased bound presentation");
        eval.redisplay().expect("restored presentation");
        assert_eq!(
            &*rendered.borrow(),
            &["\"OLD\"", "\"BOUND\"", "\"OLD\""],
            "alias binding and restoration must publish resolved {name}"
        );
    }
}

#[test]
fn non_chrome_local_bindings_do_not_publish_chrome() {
    // `tab-width` is a non-chrome body display-affecting variable: binding and
    // restoring it must bump `display_var_change_count` (dirty hint) and move
    // the buffer's `DisplayVarFingerprint` without invalidating
    // `redisplay_generation` or dirtying chrome (`chrome_dirty`), so transient
    // `let` queries that restore their prior value avoid spurious redisplay.
    // Projected non-display (`frame-alpha-lower-limit`) and unprojected
    // non-display (`case-fold-search`, `ttykey-local-control`) local bindings
    // must leave all counters and fingerprints untouched.
    for (name, projected, affects_display) in [
        ("tab-width", true, true),
        ("frame-alpha-lower-limit", true, false),
        ("case-fold-search", false, false),
        ("ttykey-local-control", false, false),
    ] {
        let mut eval = crate::test_utils::new_context();
        eval.eval_str(&format!("(set (make-local-variable '{name}) 8)"))
            .expect("initial local value");
        let sym = intern(name);
        assert_eq!(eval.runtime_binding_has_projection(sym), projected);
        let buffer = eval
            .edit
            .buffers
            .current_buffer_id()
            .expect("current buffer");
        let old = eval
            .variable_value_in_buffer(eval.edit.buffers.get(buffer), sym)
            .expect("old local value");
        let bound = eval.eval_str("3").expect("bound value");
        let before_fp = eval.buffer_display_var_fingerprint(buffer);
        let before = (
            eval.redisplay_generation(),
            eval.display_var_change_count_for_test(),
        );
        let before_chrome = eval.chrome_dirty().all_generation();
        let scope = eval.specpdl_len_for_test();
        eval.specbind_uncached(sym, bound).expect("local binding");
        assert_eq!(
            eval.variable_value_in_buffer(eval.edit.buffers.get(buffer), sym),
            Some(bound),
            "the actual {name} binding must be installed"
        );
        assert_eq!(
            eval.chrome_dirty().all_generation(),
            before_chrome,
            "binding non-chrome {name} must not dirty chrome"
        );
        let after_bind_fp = eval.buffer_display_var_fingerprint(buffer);
        let after_bind = (
            eval.redisplay_generation(),
            eval.display_var_change_count_for_test(),
        );
        if affects_display {
            assert_eq!(
                after_bind.0, before.0,
                "binding non-chrome body display var {name} must not invalidate redisplay_generation"
            );
            assert!(
                after_bind.1 > before.1,
                "binding display-affecting {name} must bump display_var_change_count hint"
            );
            assert_ne!(
                after_bind_fp, before_fp,
                "binding display-affecting {name} must change buffer DisplayVarFingerprint"
            );
        } else {
            assert_eq!(
                after_bind, before,
                "a conservative mask positive must still reject non-display {name}"
            );
            assert_eq!(after_bind_fp, before_fp);
        }
        eval.unbind_to(scope);
        assert_eq!(
            eval.variable_value_in_buffer(eval.edit.buffers.get(buffer), sym),
            Some(old),
            "the actual {name} binding must be restored"
        );
        assert_eq!(
            eval.chrome_dirty().all_generation(),
            before_chrome,
            "restoring non-chrome {name} must not publish chrome"
        );
        let after_unwind_fp = eval.buffer_display_var_fingerprint(buffer);
        let after_unwind = (
            eval.redisplay_generation(),
            eval.display_var_change_count_for_test(),
        );
        if affects_display {
            assert_eq!(
                after_unwind.0, before.0,
                "restoring non-chrome body display var {name} must not invalidate redisplay_generation"
            );
            assert!(
                after_unwind.1 > after_bind.1,
                "restoring display-affecting {name} must bump display_var_change_count hint"
            );
            assert_eq!(
                after_unwind_fp, before_fp,
                "restoring display-affecting {name} must restore buffer DisplayVarFingerprint"
            );
        } else {
            assert_eq!(
                after_unwind, before,
                "restoring non-display {name} must not invalidate layout caches"
            );
            assert_eq!(after_unwind_fp, before_fp);
        }
    }
}

#[test]
fn f1_non_selected_visible_frame_let_triggers_redisplay() {
    let _policy = RedisplayHookPolicyGuard::legacy();
    let mut eval = crate::test_utils::new_context();
    let b1 = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    let b2 = eval.edit.buffers.create_buffer("*f1-non-selected*");
    eval.edit.buffers.get_mut(b1).unwrap().insert("frame 1\n");
    eval.edit.buffers.get_mut(b2).unwrap().insert("frame 2\n");

    let f1 = eval
        .frame_manager_mut()
        .create_frame("f1-selected", 80 * 8, 24 * 16, b1);
    let f2 = eval
        .frame_manager_mut()
        .create_frame("f2-visible", 80 * 8, 24 * 16, b2);
    if let Some(frame) = eval.frame_manager_mut().get_mut(f1) {
        frame.window_system = Some(Value::symbol("x"));
    }
    if let Some(frame) = eval.frame_manager_mut().get_mut(f2) {
        frame.window_system = Some(Value::symbol("x"));
    }
    eval.frame_manager_mut().select_frame(f1);
    assert!(eval.frame_manager().frame_redisplay_p(f1));
    assert!(eval.frame_manager().frame_redisplay_p(f2));

    let observed = Rc::new(RefCell::new(Vec::new()));
    let observed_spy = observed.clone();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        let trunc = eval
            .variable_value_in_buffer(eval.edit.buffers.get(b2), intern("truncate-lines"))
            .is_some_and(|v| v.is_truthy());
        observed_spy.borrow_mut().push(trunc);
        for bid in [b1, b2] {
            if let Some(buf) = eval.edit.buffers.get(bid) {
                buf.reset_unchanged_region();
            }
        }
    }));

    eval.edit.buffers.set_current(b2);
    eval.eval_str("(set (make-local-variable 'truncate-lines) nil)")
        .expect("init truncate-lines");
    // Initial presentation with current-buffer = b2, selected-frame = f1 (showing b1),
    // and non-selected visible frame f2 (showing b2).
    eval.redisplay().expect("initial redisplay");
    eval.eval_str("(let ((truncate-lines t)) (redisplay))")
        .expect("let-bound redisplay");
    eval.redisplay().expect("post-unwind redisplay");

    assert_eq!(
        &*observed.borrow(),
        &[false, true, false],
        "F1: redisplay inside let on a non-selected visible frame's buffer must not be skipped"
    );
}

#[test]
fn f2_uncacheable_wrap_prefix_preserves_idle_redisplay_skip() {
    let _policy = RedisplayHookPolicyGuard::legacy();
    let mut eval = crate::test_utils::new_context();
    let b1 = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    eval.edit.buffers.get_mut(b1).unwrap().insert("hello\n");
    eval.frame_manager_mut()
        .create_frame("f2-idle-skip", 80 * 8, 24 * 16, b1);

    let paint_count = Rc::new(RefCell::new(0usize));
    let paint_count_spy = paint_count.clone();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        *paint_count_spy.borrow_mut() += 1;
        if let Some(buf) = eval.edit.buffers.get(b1) {
            buf.reset_unchanged_region();
        }
    }));

    // >4 KB wrap-prefix exceeds MAX_STRING_BYTES (4096) -> fail-closed Uncacheable
    // for layout caches, while idle RedisplaySignature must stay reflexive.
    eval.eval_str("(set (make-local-variable 'wrap-prefix) (make-string 5000 ?x))")
        .expect("large wrap-prefix");
    let fp = eval.buffer_display_var_fingerprint(b1);
    assert_ne!(
        fp, fp,
        "layout cache DisplayVarFingerprint must stay fail-closed Uncacheable"
    );

    eval.redisplay().expect("initial paint");
    assert_eq!(*paint_count.borrow(), 1);

    // Record the argument passed to `pre-redisplay-function` during an idle redisplay.
    eval.eval_str(
        "(progn
           (setq f2-pre-args nil)
           (setq pre-redisplay-function
                 (lambda (w) (setq f2-pre-args (cons w f2-pre-args)))))",
    )
    .expect("install pre-redisplay-function spy");

    eval.redisplay().expect("idle redisplay");
    assert_eq!(
        *paint_count.borrow(),
        1,
        "F2: idle redisplay must be skipped even when a buffer has an Uncacheable display var"
    );
    let pre_args = eval.eval_str("f2-pre-args").expect("read f2-pre-args");
    assert_eq!(
        crate::emacs_core::print::print_value(&pre_args),
        "(nil)",
        "F2: pre-redisplay-function must receive nil (unchanged) on idle redisplay"
    );

    // A genuine display-var change while Uncacheable must still trigger a repaint.
    eval.eval_str("(set (make-local-variable 'truncate-lines) t)")
        .expect("mutate truncate-lines");
    eval.redisplay().expect("post-mutation redisplay");
    assert_eq!(
        *paint_count.borrow(),
        2,
        "F2: display-var mutation while Uncacheable must still repaint"
    );
}

#[test]
fn f4_global_chrome_write_scopes_to_current_buffer_like_gnu_set_buffer_redisplay() {
    let _policy = RedisplayHookPolicyGuard::gnu();
    let mut eval = crate::test_utils::new_context();
    let b1 = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    let b2 = eval.edit.buffers.create_buffer("*f4-other-buf*");
    eval.frame_manager_mut()
        .create_frame("f4-frame", 80 * 8, 24 * 16, b1);

    // Give b1 a local header-line-format; leave b2 inheriting the default.
    eval.edit.buffers.set_current(b1);
    eval.eval_str("(set (make-local-variable 'header-line-format) \"LOCAL-A\")")
        .expect("local header-line-format in b1");
    let chrome_all_before = eval.chrome_dirty().all_generation();

    // Attested GNU 31.1 contract (`src/xdisp.c:922-931`, `lisp/frame.el:3774`):
    // `Fset_buffer_redisplay` unconditionally marks `current_buffer` and
    // ignores `where = nil`, so `set-default` from b1 does NOT raise global
    // `chrome_dirty.all_generation()` (unrelated windows on b2 stay untouched
    // until `force-mode-line-update t`).
    eval.eval_str("(set-default 'header-line-format \"GLOBAL-HL\")")
        .expect("set-default header-line-format");
    assert_eq!(
        eval.chrome_dirty().all_generation(),
        chrome_all_before,
        "F4: global set-default on header-line-format must not mark all windows dirty (GNU xdisp.c:928)"
    );
    assert_eq!(
        crate::emacs_core::print::print_value(
            &eval
                .variable_value_in_buffer(eval.edit.buffers.get(b2), intern("header-line-format"))
                .expect("b2 header-line-format")
        ),
        "\"GLOBAL-HL\""
    );

    // `request_mode_line_update(AllBuffers)` (GNU `force-mode-line-update t`)
    // raises both global chrome dirty and GNU mode_lines pending scope.
    eval.request_mode_line_update(crate::emacs_core::eval::ModeLineUpdateTarget::AllBuffers);
    assert!(eval.chrome_dirty().all_generation() > chrome_all_before);
    assert!(eval.gnu_redisplay_refuses_cursor_movement());
}

#[test]
fn n1_window_scroll_functions_in_place_setcdr_invalidates_pass_memo() {
    use crate::emacs_core::xdisp::XdispContextExt as _;
    let _policy = RedisplayHookPolicyGuard::legacy();
    let mut eval = crate::test_utils::new_context();
    let b1 = eval
        .edit
        .buffers
        .current_buffer_id()
        .expect("initial buffer");
    eval.edit
        .buffers
        .get_mut(b1)
        .unwrap()
        .insert("hello\nworld\n");
    let frame_id = eval
        .frame_manager_mut()
        .create_frame("n1-scroll-hook", 80 * 8, 24 * 16, b1);
    let w1 = eval
        .frame_manager()
        .get(frame_id)
        .expect("frame")
        .selected_window;

    eval.eval_str(
        "(progn
           (setq face-remapping-alist (list (cons 'default '(:foreground \"red\"))))
           (setq window-scroll-functions
                 (list (lambda (_win _start)
                         (setcdr (car face-remapping-alist) '(:foreground \"green\"))))))",
    )
    .expect("install window-scroll-functions hook");

    let fp_before_and_after: Rc<
        RefCell<
            Option<(
                crate::window::DisplayVarFingerprint,
                crate::window::DisplayVarFingerprint,
            )>,
        >,
    > = Rc::new(RefCell::new(None));
    let spy = fp_before_and_after.clone();
    eval.redisplay_fn = Some(crate::emacs_core::eval::redisplay_painting(move |eval| {
        // First lookup populates the active per-pass memo for b1.
        let before = eval.buffer_display_var_fingerprint(b1);
        // Simulate layout_effect.rs running `window-scroll-functions` mid-pass.
        eval.run_window_scroll_functions_for_committed_start(w1)
            .expect("run window-scroll-functions");
        // Second lookup in the same pass (e.g., sibling window on b1 or
        // post-pass `redisplay_signature()`) must see the in-place `setcdr`.
        let after = eval.buffer_display_var_fingerprint(b1);
        *spy.borrow_mut() = Some((before, after));
        if let Some(buf) = eval.edit.buffers.get(b1) {
            buf.reset_unchanged_region();
        }
    }));

    eval.redisplay().expect("redisplay pass");
    let (before, after) = fp_before_and_after
        .borrow()
        .expect("redisplay callback ran");
    assert!(matches!(
        before,
        crate::window::DisplayVarFingerprint::Cached(_)
    ));
    assert!(matches!(
        after,
        crate::window::DisplayVarFingerprint::Cached(_)
    ));
    assert_ne!(
        before, after,
        "N1: window-scroll-functions in-place setcdr mid-pass must invalidate memo"
    );
}
