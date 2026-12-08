use crate::common;

struct HistoryCase {
    name: &'static str,
    form: &'static str,
}

#[test]
fn compat_window_history_semantics_matches_gnu_emacs() {
    let harness =
        common::CanonicalHarness::new("compat_window_history_semantics_matches_gnu_emacs");
    let cases = [
        HistoryCase {
            name: "window_use_time_matches_gnu_selection_history",
            form: r#"(save-window-excursion
  (delete-other-windows)
  (let* ((w1 (selected-window))
         (w2 (split-window nil nil 'right)))
    (list
     (window-use-time w1)
     (window-use-time w2)
     (window-bump-use-time w2)
     (window-use-time w1)
     (window-use-time w2)
     (window-bump-use-time w1))))"#,
        },
        HistoryCase {
            name: "split_window_starts_new_history_fresh",
            form: r#"(save-window-excursion
  (delete-other-windows)
  (let* ((w1 (selected-window))
         (_ (set-window-prev-buffers w1 '((foo 1 2))))
         (_ (set-window-next-buffers w1 '(foo bar)))
         (w2 (split-window nil nil 'right)))
    (list
     (window-prev-buffers w1)
     (window-next-buffers w1)
     (window-use-time w1)
     (window-prev-buffers w2)
     (window-next-buffers w2)
     (window-use-time w2))))"#,
        },
    ];

    for case in cases {
        let expected = harness
            .run_oracle_eval(case.form)
            .unwrap_or_else(|err| panic!("oracle failed for {}: {err}", case.name));
        let actual = harness
            .run_neovm_eval(case.form)
            .unwrap_or_else(|err| panic!("neovm failed for {}: {err}", case.name));
        assert_eq!(
            actual, expected,
            "history semantics mismatch for {}\nexpected: {}\nactual: {}",
            case.name, expected, actual
        );
    }
}
