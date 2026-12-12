//! Oracle tests for `icon-type` frame-parameter storage in batch mode.
//!
//! GNU Emacs 31.1 (`a360712c9d`): terminal/batch frames have no `FRAME_RIF`
//! icon setter, so `icon-type` defaults to `nil`, is absent from
//! `frame-parameters` until set, and stores any value without signaling.

use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn icon_type_batch_store_read_back_and_membership() {
    let form = r#"(let ((out nil))
  (push (list 'default
              (frame-parameter nil 'icon-type)
              (and (assq 'icon-type (frame-parameters)) t))
        out)
  (dolist (val (list "/tmp/red.png"
                     "/tmp/ok.xbm"
                     "/no/such/icon.png"
                     nil
                     nil
                     t
                     t
                     'question
                     ""
                     1
                     1
                     "~/icon.png"
                     "relative.png"))
    (let ((err (condition-case e
                   (progn
                     (modify-frame-parameters nil (list (cons 'icon-type val)))
                     nil)
                 (error e))))
      (push (list val
                  err
                  (frame-parameter nil 'icon-type)
                  (and (assq 'icon-type (frame-parameters)) t))
            out)))
  (nreverse out))"#;
    assert_oracle_parity_expect(
        form,
        expect![[
            r#""OK ((default nil nil) (\"/tmp/red.png\" nil \"/tmp/red.png\" t) (\"/tmp/ok.xbm\" nil \"/tmp/ok.xbm\" t) (\"/no/such/icon.png\" nil \"/no/such/icon.png\" t) (nil nil nil t) (nil nil nil t) (t nil t t) (t nil t t) (question nil question t) (\"\" nil \"\" t) (1 nil 1 t) (1 nil 1 t) (\"~/icon.png\" nil \"~/icon.png\" t) (\"relative.png\" nil \"relative.png\" t))""#
        ]],
    );
}
