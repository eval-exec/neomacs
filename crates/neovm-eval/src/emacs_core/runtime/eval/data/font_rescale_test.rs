use super::*;
use neovm_value::intern::intern;
use neovm_value::value::Value;

fn nil() -> Value {
    Value::NIL
}

fn cons(car: Value, cdr: Value) -> Value {
    Value::cons(car, cdr)
}

fn string(text: &str) -> Value {
    Value::string(text)
}

fn font_spec(pairs: &[(&'static str, Value)]) -> Value {
    let mut slots = [Value::NIL; FontSpecSlot::COUNT];
    let mut extra = Value::NIL;
    for (name, value) in pairs {
        if let Some(slot) = FontSpecSlot::from_keyword_name(name) {
            slots[slot.index()] = *value;
        } else {
            extra = Value::cons(Value::cons(Value::keyword(name), *value), extra);
        }
    }
    slots[FontSpecSlot::Extra.index()] = extra;
    Value::make_font_spec(slots)
}

#[test]
fn capture_keeps_string_and_font_spec_keys_and_f64_ratios() {
    crate::test_utils::init_test_tracing();
    let rules = FontRescaleRules::capture(cons(
        cons(string("Noto Sans CJK"), Value::make_float(1.5)),
        cons(
            cons(
                font_spec(&[
                    ("family", string("DejaVu Sans Mono")),
                    ("foundry", string("PfEd")),
                    ("script", Value::symbol("han")),
                ]),
                Value::make_float(1.3),
            ),
            cons(cons(Value::fixnum(42), Value::make_float(3.0)), nil()),
        ),
    ));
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
fn capture_keeps_spec_keys_whose_only_slot_is_an_extra() {
    crate::test_utils::init_test_tracing();
    let adstyle = font_spec(&[("adstyle", string("nosuchstyle"))]);
    let rules = FontRescaleRules::capture(cons(cons(adstyle, Value::make_float(2.0)), nil()));
    assert_eq!(rules.rules().len(), 1, "adstyle spec key");
    let FontRescaleMatcher::Spec(spec) = &rules.rules()[0].matcher else {
        panic!("adstyle font-spec key");
    };
    assert_eq!(spec.adstyle, Some(intern("nosuchstyle")));

    let foundry = font_spec(&[("foundry", string("nosuchfoundry"))]);
    let rules = FontRescaleRules::capture(cons(cons(foundry, Value::make_float(2.0)), nil()));
    let FontRescaleMatcher::Spec(spec) = &rules.rules()[0].matcher else {
        panic!("foundry font-spec key");
    };
    assert_eq!(spec.foundry, Some(intern("nosuchfoundry")));
    assert_eq!(rules.rules()[0].ratio, 2.0);
}

#[test]
fn capture_is_per_binding_not_a_process_global() {
    crate::test_utils::init_test_tracing();
    let outer = FontRescaleRules::capture(cons(
        cons(string("DejaVu Serif"), Value::make_float(2.0)),
        nil(),
    ));
    let inner = FontRescaleRules::capture(cons(
        cons(string("DejaVu Sans Mono"), Value::make_float(1.25)),
        nil(),
    ));
    assert_eq!(outer.rules()[0].ratio, 2.0);
    assert_eq!(inner.rules()[0].ratio, 1.25);
    assert!(!outer.is_empty());
    assert!(FontRescaleRules::default().is_empty());
}

#[test]
fn plain_symbol_extra_does_not_mask_keyword_rescale_constraint() {
    crate::test_utils::init_test_tracing();
    let mut slots = [Value::NIL; FontSpecSlot::COUNT];
    // Extra alist has plain symbol `(lang . nil)` before `(:lang . en)`.
    slots[FontSpecSlot::Extra.index()] = cons(
        cons(Value::symbol("lang"), nil()),
        cons(cons(Value::keyword("lang"), Value::symbol("en")), nil()),
    );
    let spec = Value::make_font_spec(slots);
    let rules = FontRescaleRules::capture(cons(cons(spec, Value::make_float(2.0)), nil()));
    let FontRescaleMatcher::Spec(captured) = &rules.rules()[0].matcher else {
        panic!("expected font-spec matcher");
    };
    assert!(
        captured.lang,
        "plain symbol `lang` must not hide `:lang` rescale constraint"
    );
}
