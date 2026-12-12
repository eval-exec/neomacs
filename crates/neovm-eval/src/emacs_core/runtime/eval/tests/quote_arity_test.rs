//! GNU `Fquote` names `quote` when the argument list is too long.
//!
//! `eval_sub` signals the surface symbol only when the count is below the
//! subr minimum (`eval.c:2645-2649`). Quote's minimum is 1 and its maximum
//! is `UNEVALLED`, so a longer list reaches `Fquote`, which signals `Qquote`
//! (`eval.c:520-521`). An alias of the quote subr therefore names `quote`
//! for `(cf-qa a b)` and names itself for `(cf-qa)`.
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn an_alias_of_quote_names_quote_when_given_extra_arguments() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(
        eval(&mut ev, "(condition-case err (quote a b) (error err))"),
        "(wrong-number-of-arguments quote 2)"
    );
    assert_eq!(
        eval(&mut ev, "(condition-case err (quote) (error err))"),
        "(wrong-number-of-arguments quote 0)"
    );
    eval(&mut ev, "(fset 'cf-qa (symbol-function 'quote))");
    assert_eq!(
        eval(&mut ev, "(condition-case err (cf-qa a b) (error err))"),
        "(wrong-number-of-arguments quote 2)"
    );
    assert_eq!(
        eval(&mut ev, "(condition-case err (cf-qa) (error err))"),
        "(wrong-number-of-arguments cf-qa 0)"
    );
    assert_eq!(
        eval(&mut ev, "(condition-case err (cf-qa a b c) (error err))"),
        "(wrong-number-of-arguments quote 3)"
    );
    assert_eq!(eval(&mut ev, "(cf-qa 7)"), "7");
}
