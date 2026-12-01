//! C4c entry-condition rows: hosted Green start is refused for a display
//! host, an input receiver, or both. The refusal stays in C4b; these rows pin
//! its three shapes so C4c removes exactly one behavior.

use super::GreenStartError;
use crate::emacs_core::eval::host_input::HostInputReceiver;
use crate::emacs_core::eval::{Context, ThreadingMode};
use neomacs_display_protocol::SelectionOwner;

struct NullDisplayHost;

impl crate::emacs_core::eval::protocol::DisplayHost for NullDisplayHost {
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
}

fn green_context() -> Context {
    Context::new_with_threading(ThreadingMode::Green, crate::test_utils::unit_runtime())
}

fn detached_input() -> HostInputReceiver {
    let (_publisher, receiver) = crossbeam_channel::unbounded();
    HostInputReceiver::from_receiver(receiver)
}

#[test]
fn hosted_green_start_refuses_display_input_or_both() {
    // Construct every Context before any Green runtime captures the subr
    // tables (bootstrap's debug assertion).
    let mut display_only = green_context();
    display_only.set_display_host(Box::new(NullDisplayHost));
    let parked_display_only = display_only.park_for_test();
    let mut input_only = green_context();
    input_only.attach_input_receiver(detached_input());
    let parked_input_only = input_only.park_for_test();
    let mut both = green_context();
    both.set_display_host(Box::new(NullDisplayHost));
    both.attach_input_receiver(detached_input());

    let parked_both = both.park_for_test();

    for (name, parked) in [
        ("display-only", parked_display_only),
        ("input-only", parked_input_only),
        ("display-and-input", parked_both),
    ] {
        let mut ctx = parked.resume_for_test().expect("resume hosted context");
        match ctx.start_green_runtime() {
            Err(GreenStartError::ThreadAffineHost) => {}
            Err(other) => panic!("{name}: wrong refusal: {other:?}"),
            Ok(_) => panic!("{name}: hosted Green start was admitted"),
        }
    }
}

/// Evaluate SRC and print the result (or the signalled error) the way the
/// thread rows above expect to see it.
fn eval_printed(ctx: &mut Context, src: &str) -> String {
    let value = ctx
        .eval_str(src)
        .unwrap_or_else(|error| panic!("eval failed for `{src}`: {error:?}"));
    crate::emacs_core::print::print_value(&value)
}

/// S3a dormancy (#16805/#16806): the flipped default dispatch is Green, but a
/// hosted world cannot start the Green runtime until S2 cut 4c lifts the
/// ThreadAffineHost refusal. `make-thread` must therefore keep the SIMULATED
/// dispatch in hosted worlds instead of signalling that refusal.
const HOSTED_MAKE_THREAD_FORM: &str = r#"(condition-case e
                 (let ((th (make-thread (lambda () 42) "hosted-default")))
                   (thread-join th)
                   (list :ok (neomacs-thread-parallel-p th)))
               (error (list :err e)))"#;

#[test]
fn hosted_display_default_world_keeps_the_simulated_make_thread_dispatch() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_display_host(Box::new(NullDisplayHost));
    assert_eq!(eval_printed(&mut ctx, HOSTED_MAKE_THREAD_FORM), "(:ok nil)");
}

#[test]
fn hosted_input_default_world_keeps_the_simulated_make_thread_dispatch() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.attach_input_receiver(detached_input());
    assert_eq!(eval_printed(&mut ctx, HOSTED_MAKE_THREAD_FORM), "(:ok nil)");
}

/// Same dormancy for the opt-in creator: in a hosted world it must fall back
/// to an ordinary Baton thread with the hint nil, not signal.
#[test]
fn hosted_default_world_opt_in_creator_falls_back_to_baton() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_display_host(Box::new(NullDisplayHost));
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(condition-case e
                 (let ((th (neomacs-make-parallel-thread (lambda () 42))))
                   (list (thread-join th) (neomacs-thread-parallel-p th)))
               (error (list :err e)))"#
        ),
        "(42 nil)"
    );
}
