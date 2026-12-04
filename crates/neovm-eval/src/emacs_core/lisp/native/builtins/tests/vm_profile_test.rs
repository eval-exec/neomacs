use super::{Value, vm_profile_label};

#[test]
fn vm_profile_nil_and_omission_use_the_default_report_label() {
    let _ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for args in [vec![], vec![Value::NIL], vec![Value::string("")]] {
        let label = vm_profile_label(&args);
        assert_eq!(label, "batch");
        let report = crate::emacs_core::bytecode::vm::vm_profile::report(&label);
        assert!(report.starts_with("=== OP-MIX [batch]:"), "{report}");
    }
    assert_eq!(vm_profile_label(&[Value::string("workload")]), "workload");
    // Keep the diagnostic's existing permissive formatting for non-NIL values.
    assert_eq!(vm_profile_label(&[Value::fixnum(7)]), "7");
}

#[test]
fn vm_profile_dump_accepts_nil_through_public_call_paths() {
    let mut ctx = crate::emacs_core::eval::Context::new(crate::test_utils::unit_runtime());
    for form in [
        "(neovm--vm-profile-dump)",
        "(neovm--vm-profile-dump nil)",
        "(funcall #'neovm--vm-profile-dump nil)",
        "(apply #'neovm--vm-profile-dump '(nil))",
    ] {
        let result = ctx.eval_str(form).expect("public VM profile dump call");
        assert_eq!(result, Value::NIL, "{form}");
    }
}
