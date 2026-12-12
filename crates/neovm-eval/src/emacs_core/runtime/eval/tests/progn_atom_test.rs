//! `progn` reads the cdr before each form, including when the form is an atom.
use crate::emacs_core::eval::Context;
use crate::emacs_core::print::print_value;

fn eval(ev: &mut Context, src: &str) -> String {
    match ev.eval_str(src) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn progn_keeps_a_cdr_captured_before_a_later_form() {
    let mut ev = Context::new(crate::test_utils::unit_runtime());
    assert_eq!(eval(&mut ev, "(progn 1 2)"), "2");
    assert_eq!(eval(&mut ev, "(progn)"), "nil");
    assert_eq!(eval(&mut ev, "(progn 1)"), "1");
    // `list_length` rejects a dotted progn form before `Fprogn`.
    assert_eq!(
        eval(&mut ev, "(condition-case err (progn 1 2 . 3) (error err))"),
        "(wrong-type-argument listp 3)"
    );
    assert_eq!(eval(&mut ev, "(progn 1 (+ 1 1))"), "2");
    assert_eq!(eval(&mut ev, "(let ((x 8)) (progn x))"), "8");
    assert_eq!(
        eval(
            &mut ev,
            "(let (forms) (setq forms (list 1 '(setcdr forms (list 4)) 3)) (eval (cons 'progn forms)))"
        ),
        "3"
    );
    assert_eq!(
        eval(
            &mut ev,
            "(condition-case err (progn 1 no-such-tw-var) (error err))"
        ),
        "(void-variable no-such-tw-var)"
    );
}
