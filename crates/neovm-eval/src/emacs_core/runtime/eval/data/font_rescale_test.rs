use super::*;
use neovm_value::intern::intern;

fn eval_alist(items: &str) -> Value {
    crate::test_utils::init_test_tracing();
    let mut eval = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    eval.eval_str(items).expect("alist")
}

fn capture(items: &str) -> FontRescaleRules {
    FontRescaleRules::capture(eval_alist(items))
}

#[test]
fn capture_keeps_string_and_font_spec_keys_and_f64_ratios() {
    let rules = capture(
        r#"(list (cons "Noto Sans CJK" 1.5)
                 (cons (font-spec :family "DejaVu Sans Mono"
                                  :foundry "PfEd" :script 'han)
                       1.3)
                 (cons 42 3.0))"#,
    );
    assert_eq!(
        rules.rules().len(),
        2,
        "a key that is neither a string nor a font-spec is ignored"
    );
    assert_eq!(rules.rules()[0].ratio, 1.5);
    assert!(matches!(
        rules.rules()[0].matcher,
        FontRescaleMatcher::Pattern { .. }
    ));
    let FontRescaleMatcher::Spec(spec) = &rules.rules()[1].matcher else {
        panic!("font-spec key");
    };
    assert_eq!(spec.foundry, Some(intern("PfEd")));
    assert!(spec.script);
    assert!(!spec.lang);
    assert!(!spec.otf);
    assert_eq!(spec.size, None);
    // 1.3 is one f32 ulp below GNU's double; capturing it as f64 keeps
    // `(10 * 1.3) as int == 13`.
    assert_eq!(rules.rules()[1].ratio, 1.3);
}

#[test]
fn capture_is_per_binding_not_a_process_global() {
    let outer = capture(r#"(list (cons "DejaVu Serif" 2.0))"#);
    let inner = capture(r#"(list (cons "DejaVu Sans Mono" 1.25))"#);
    assert_eq!(outer.rules()[0].ratio, 2.0);
    assert_eq!(inner.rules()[0].ratio, 1.25);
    assert!(!outer.is_empty());
    assert!(FontRescaleRules::default().is_empty());
}
