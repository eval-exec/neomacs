//! One-time hook installation and the `EvalError` display strings.
//!
//! `Context::new_inner` and the pdump reconstruction install the value layer's
//! `EvalError` formatter. `TaggedValue` has no `Display` hook.

use crate::emacs_core::Context;
use neovm_value::error::EvalError;
use neovm_value::error::format_hook::eval_error_formatter_installed;
use neovm_value::intern::intern;
use neovm_value::value::Value;
use neovm_value::value::flow_vocab::ShutdownRequest;

#[test]
fn context_new_installs_the_eval_error_formatter() {
    let _context = crate::test_utils::new_context();
    assert!(
        eval_error_formatter_installed(),
        "Context::new_inner must install the EvalError formatter"
    );
    #[cfg(feature = "sqlite")]
    assert!(
        neovm_value::tagged::header::sqlite_obj_finalizer_installed(),
        "Context::new_inner must install the SqliteObj finalizer"
    );
}

#[test]
fn pdump_reconstruction_installs_the_eval_error_formatter() {
    let _context = crate::test_utils::runtime_startup_context();
    assert!(
        eval_error_formatter_installed(),
        "pdump reconstruction must install the EvalError formatter"
    );
    #[cfg(feature = "sqlite")]
    assert!(
        neovm_value::tagged::header::sqlite_obj_finalizer_installed(),
        "pdump reconstruction must install the SqliteObj finalizer"
    );
}

#[test]
fn installed_formatter_renders_the_historical_strings() {
    let _context = crate::test_utils::new_context();
    assert_eq!(
        EvalError::signal(intern("error"), Vec::new(), None).to_string(),
        "signal error nil"
    );
    assert_eq!(
        EvalError::signal(
            intern("wrong-type-argument"),
            vec![Value::symbol("plistp"), Value::NIL],
            None,
        )
        .to_string(),
        "signal wrong-type-argument (plistp nil)"
    );
    assert_eq!(
        EvalError::uncaught_throw(Value::symbol("tag"), Value::symbol("payload")).to_string(),
        "uncaught throw tag=tag value=payload"
    );
    assert_eq!(
        EvalError::Shutdown(ShutdownRequest {
            exit_code: 7,
            restart: false,
        })
        .to_string(),
        "kill-emacs 7"
    );
}
