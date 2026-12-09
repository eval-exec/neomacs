//! C4c (the hosted Green lift): a world with a display host, an input
//! receiver, or both starts Green threads, and `make-thread` dispatches to
//! them. Before C4c these rows pinned the ThreadAffineHost refusal in its
//! three shapes; the lift removed exactly that behaviour.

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
fn hosted_green_start_is_admitted_for_display_input_or_both() {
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
        if let Err(error) = ctx.start_green_runtime() {
            panic!("{name}: hosted Green start was refused: {error:?}");
        }
        assert!(ctx.green_runtime_started(), "{name}: the runtime is seated");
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

/// The default dispatch is Green (S3a), and since C4c a hosted world starts
/// the Green runtime at its first `make-thread` instead of keeping the
/// simulated dispatch (S3a dormancy, #16805/#16806, ended here).
const HOSTED_MAKE_THREAD_FORM: &str = r#"(condition-case e
                 (let ((th (make-thread (lambda () 42) "hosted-default")))
                   (thread-join th)
                   (list :ok (neomacs-thread-parallel-p th)))
               (error (list :err e)))"#;

#[test]
fn hosted_display_default_world_dispatches_make_thread_to_green() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.set_display_host(Box::new(NullDisplayHost));
    assert!(!ctx.green_runtime_started());
    assert_eq!(eval_printed(&mut ctx, HOSTED_MAKE_THREAD_FORM), "(:ok nil)");
    assert!(ctx.green_runtime_started(), "make-thread started Green");
}

#[test]
fn hosted_input_default_world_dispatches_make_thread_to_green() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    ctx.attach_input_receiver(detached_input());
    assert!(!ctx.green_runtime_started());
    assert_eq!(eval_printed(&mut ctx, HOSTED_MAKE_THREAD_FORM), "(:ok nil)");
    assert!(ctx.green_runtime_started(), "make-thread started Green");
}

/// Step 11 P3 lifts `HostedSession`: in a hosted world (display-only,
/// input-only, or display+input), the opt-in creator
/// `neomacs-make-parallel-thread` admits a real parallel owner by default
/// without any env var or toggle, while `hosts_native_session()` remains a
/// host fact.
#[test]
fn hosted_default_world_opt_in_creator_admits_parallel_thread() {
    let mut display_only = Context::new(crate::test_utils::unit_runtime());
    display_only.set_display_host(Box::new(NullDisplayHost));
    let parked_display = display_only.park_for_test();

    let mut input_only = Context::new(crate::test_utils::unit_runtime());
    input_only.attach_input_receiver(detached_input());
    let parked_input = input_only.park_for_test();

    let mut both = Context::new(crate::test_utils::unit_runtime());
    both.set_display_host(Box::new(NullDisplayHost));
    both.attach_input_receiver(detached_input());

    for (name, parked) in [
        ("display-only", parked_display),
        ("input-only", parked_input),
        ("display+input", both.park_for_test()),
    ] {
        let mut ctx = parked.resume_for_test().expect("resume hosted context");
        assert!(ctx.hosts_native_session(), "{name}: host fact is true");
        assert_eq!(
            eval_printed(
                &mut ctx,
                r#"(condition-case e
                     (let ((th (neomacs-make-parallel-thread (lambda () 42))))
                       (list (thread-join th) (neomacs-thread-parallel-p th)))
                   (error (list :err e)))"#
            ),
            "(42 t)",
            "{name}: opt-in creator must admit parallel owner in hosted session"
        );
        ctx.green_teardown();
    }
}

/// Step 11 P3 Condition 2 (zero-opt-in identity): a hosted world that never
/// calls `neomacs-make-parallel-thread` (even when running `make-thread`) must
/// stay `Inactive` with zero keeper threads (`!era_is_open()`),
/// `!parallel_activation_fast_for_test()`, and legacy JIT intact. Once
/// `ensure_live_parallel_era()` is explicitly requested on a hosted world, it
/// succeeds cleanly.
#[test]
fn hosted_world_stays_inactive_without_opt_in_and_opens_era_on_request() {
    use crate::emacs_core::eval::parallel_entry::between_commands::ParallelActivationTag;

    let mut display_only = Context::new(crate::test_utils::unit_runtime());
    display_only.set_display_host(Box::new(NullDisplayHost));
    let parked_display_only = display_only.park_for_test();
    let mut input_only = Context::new(crate::test_utils::unit_runtime());
    input_only.attach_input_receiver(detached_input());
    let parked_input_only = input_only.park_for_test();
    let mut both = Context::new(crate::test_utils::unit_runtime());
    both.set_display_host(Box::new(NullDisplayHost));
    both.attach_input_receiver(detached_input());
    for (name, parked) in [
        ("display-only", parked_display_only),
        ("input-only", parked_input_only),
        ("display+input", both.park_for_test()),
    ] {
        let mut ctx = parked.resume_for_test().expect("resume hosted context");
        assert!(ctx.hosts_native_session(), "{name}: host fact is true");
        assert_eq!(eval_printed(&mut ctx, HOSTED_MAKE_THREAD_FORM), "(:ok nil)");
        assert_eq!(
            ctx.parallel_activation_tag_for_test(),
            ParallelActivationTag::Inactive,
            "{name}: make-thread-only hosted session must remain Inactive"
        );
        assert!(
            !ctx.parallel_activation_fast_for_test(),
            "{name}: make-thread-only hosted session keeps fast byte false"
        );
        assert!(
            !ctx.green_control().era_is_open(),
            "{name}: zero keeper threads spawned without opt-in"
        );
        assert!(
            !ctx.legacy_jit_withdrawn_for_test(),
            "{name}: legacy JIT stays intact without opt-in"
        );
        assert_eq!(
            eval_printed(&mut ctx, "(neomacs-parallel-stats)"),
            "nil",
            "{name}: no parallel era open"
        );

        ctx.ensure_live_parallel_era()
            .unwrap_or_else(|err| panic!("{name}: hosted era open must succeed: {err:?}"));
        assert!(
            ctx.green_control().era_is_open(),
            "{name}: hosted parallel era is open"
        );
        ctx.green_teardown();
    }
}

/// Step 11 P3 Condition 3: `(documentation 'neomacs-make-parallel-thread)`
/// exposes the user-visible hosted-session admission behavior and the legacy
/// serial JIT withdrawal caveat.
#[test]
fn neomacs_make_parallel_thread_docstring_documents_hosted_jit_caveat() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    let doc_val = ctx
        .eval_str("(documentation 'neomacs-make-parallel-thread t)")
        .expect("documentation query succeeds");
    let doc = doc_val
        .as_utf8_str()
        .expect("neomacs-make-parallel-thread has a string docstring");
    assert!(
        doc.contains("hosted"),
        "docstring must document hosted-session support: {doc:?}"
    );
    assert!(
        doc.contains("withdraws") && doc.contains("legacy serial JIT"),
        "docstring must document legacy serial JIT withdrawal caveat: {doc:?}"
    );
    assert!(
        doc.contains("zero keeper"),
        "docstring must document zero-opt-in preservation: {doc:?}"
    );
}

/// An unhosted world (batch, no display or input host) keeps parallel
/// admission exactly as before the lift.
#[test]
fn unhosted_world_keeps_parallel_admission() {
    let mut ctx = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval_printed(
            &mut ctx,
            r#"(condition-case e
                 (let ((th (neomacs-make-parallel-thread (lambda () 42))))
                   (list (thread-join th) (neomacs-thread-parallel-p th)))
               (error (list :err e)))"#
        ),
        "(42 t)"
    );
}
