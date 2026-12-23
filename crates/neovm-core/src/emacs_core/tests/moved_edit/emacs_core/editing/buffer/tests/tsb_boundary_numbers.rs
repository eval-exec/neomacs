//! Expectations captured from GNU Emacs 31.1 through sandbox-run.sh.

use neovm_value::value::Value;

#[test]
fn tsb_constrain_to_field_validates_lazy_property_probe_positions() {
    let form = r#"(with-temp-buffer
      (insert "héllo")
      (list (condition-case e (constrain-to-field most-positive-fixnum 1) (error e))
            (condition-case e (constrain-to-field 1 most-positive-fixnum) (error e))
            (constrain-to-field most-positive-fixnum most-positive-fixnum)
            (let ((inhibit-field-text-motion t)) (constrain-to-field most-positive-fixnum 1))
            (constrain-to-field 6 1)
            (progn (narrow-to-region 2 5)
                   (condition-case e (constrain-to-field 1 6) (error e)))))"#;
    assert_eq!(
        crate::test_utils::runtime_startup_eval_one(form),
        "OK ".to_owned() + include_str!("tsb-constrain-to-field.expect").trim_end()
    );
}

#[test]
fn tsb_constrain_to_field_checks_exposed_property_names_together() {
    let mut eval = crate::test_utils::new_context();
    eval.eval_str(
        r#"(progn
          (set-buffer (get-buffer-create " *live-field*"))
          (setq char-property-alias-alist nil
                default-text-properties nil
                inhibit-field-text-motion nil)
          (insert "abcdef")
          (put 'live-field-category 'field 'live-field)
          (put-text-property 2 4 'face 'live-field-category)
          (setq live-field-plist (text-properties-at 3)))"#,
    )
    .expect("set up an exposed plist with no field or category");

    let constrain = |eval: &mut crate::emacs_core::Context| {
        eval.eval_str("(constrain-to-field 6 3)")
            .expect("constrain-to-field succeeds")
    };
    let exposed_inspections = |eval: &crate::emacs_core::Context| {
        eval.edit
            .buffers
            .current_buffer()
            .expect("live field buffer")
            .text_props_exposed_name_inspections_for_test()
    };
    assert_eq!(constrain(&mut eval), Value::fixnum(6));
    // An exposed plist unwritten since it was exposed is covered by the
    // property-name index (#1130): no exposed-name inspection at all.
    let before = exposed_inspections(&eval);
    assert_eq!(constrain(&mut eval), Value::fixnum(6));
    assert_eq!(
        exposed_inspections(&eval) - before,
        0,
        "a clean exposure is answered by the index"
    );
    // A write through the exposed plist makes the index stale for it, so
    // the next query inspects the exposed names, once for both.
    eval.eval_str("(setcar live-field-plist 'mouse-face)")
        .expect("rename the exposed property to a neutral name");
    let before = exposed_inspections(&eval);
    assert_eq!(constrain(&mut eval), Value::fixnum(6));
    let inspections = exposed_inspections(&eval) - before;

    for name in ["field", "category"] {
        eval.eval_str(&format!("(setcar live-field-plist '{name})"))
            .expect("rename the live property");
        assert_eq!(constrain(&mut eval), Value::fixnum(4), "{name}");
    }
    assert_eq!(inspections, 1, "field and category share one absence proof");
}
