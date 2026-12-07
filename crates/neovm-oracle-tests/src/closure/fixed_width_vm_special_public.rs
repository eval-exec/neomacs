//! Public state/default coverage for the ordinary keyboard-macro entries.
//! This is a public Op::Call state/default guard, not a RED-first route test.
//! GNU31.1 macros.c:43-175,178-227: start sets the defining flag; store
//! appends uncommitted events; cancel discards them; end publishes the
//! committed vector and clears the flag. No command loop is needed here.
//! Observed on the checked pinned oracle before this expectation was added.
use crate::common::assert_oracle_parity_expect;

#[test]
fn fixed_width_vm_special_macro_record_cancel_source_and_bytecode() {
    let form = r###"(progn
  (require 'bytecomp)
  (let* ((body
          '(lambda (explicit-nil)
             (let ((last-kbd-macro nil)
                   (defining-kbd-macro nil))
               (list
                (if explicit-nil
                    (start-kbd-macro nil nil)
                  (start-kbd-macro nil))
                defining-kbd-macro
                (store-kbd-macro-event ?a)
                (cancel-kbd-macro-events)
                (if explicit-nil
                    (end-kbd-macro nil nil)
                  (end-kbd-macro))
                defining-kbd-macro
                last-kbd-macro))))
         (compiled (byte-compile body)))
    (list (funcall body nil)
          (funcall body t)
          (funcall compiled nil)
          (funcall compiled t))))
"###;
    assert_oracle_parity_expect(
        form,
        expect_test::expect![[
            r#""OK ((nil t nil nil nil nil []) (nil t nil nil nil nil []) (nil t nil nil nil nil []) (nil t nil nil nil nil []))""#
        ]],
    );
}
