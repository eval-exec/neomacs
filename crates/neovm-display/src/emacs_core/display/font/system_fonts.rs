//! GNU xsettings.c's Lisp queries, delegated to the current display host.

use super::{EvalResult, Value, expect_args};
use crate::emacs_core::display_host::SystemFontRole;
use neovm_eval::emacs_core::eval::Context;

/// Where the display host is: main directly, a hosted worker over the
/// host-service hop (S3b.1 class 1a).
fn system_font(eval: &mut Context, role: SystemFontRole) -> EvalResult {
    use neovm_eval::emacs_core::eval::font_host::{
        FontHostOutcome, FontHostReply, FontHostRequest,
    };
    let request = FontHostRequest::SystemFont {
        monospace: matches!(role, SystemFontRole::Monospace),
    };
    Ok(match eval.font_host(request)? {
        FontHostOutcome::Ran(FontHostReply::SystemFont(Some(font))) => Value::string(font),
        FontHostOutcome::Ran(_) | FontHostOutcome::NoHost => Value::NIL,
    })
}

#[doc(hidden)]
pub fn builtin_font_get_system_font(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_args("font-get-system-font", &args, 0)?;
    system_font(eval, SystemFontRole::Monospace)
}

#[doc(hidden)]
pub fn builtin_font_get_system_normal_font(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_args("font-get-system-normal-font", &args, 0)?;
    system_font(eval, SystemFontRole::Application)
}
