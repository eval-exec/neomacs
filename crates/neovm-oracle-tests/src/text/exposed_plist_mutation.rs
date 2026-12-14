//! Oracle parity: a text-property plist handed to Lisp is a live shared spine.
//!
//! GNU `Ftext_properties_at` (src/textprop.c) returns the interval's actual
//! plist, so `setcar`, `setcdr` and an in-place `plist-put` through that spine
//! are visible to later lookups and to `next-single-property-change`. Neomacs
//! journals those cons writes through the exposure summary; the point-read
//! absence proof must never hide them.

use crate::common::assert_oracle_parity;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_exposed_text_property_plist_mutations_are_visible_to_lookups() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"
(with-temp-buffer
  (insert "abcdef")
  (put-text-property 1 4 'alpha 'a)
  (put-text-property 1 4 'beta 'b)
  (let ((plist (text-properties-at 1)))
    ;; setcar on alpha's value cell: the in-place splice is visible.
    (setcar (cdr (memq 'alpha plist)) 'changed)
    ;; plist-put for an existing key mutates the same spine; for a new key it
    ;; returns a new head that is NOT installed in the buffer.
    (plist-put plist 'alpha 'second)
    (plist-put plist 'gamma 'g)
    ;; setcdr truncates beta's pair tail: the pair becomes (beta . nil).
    (setcdr (memq 'beta plist) nil)
    (list (get-text-property 1 'alpha)
          (get-text-property 1 'beta)
          (get-text-property 1 'gamma)
          (next-single-property-change 1 'alpha)
          (next-single-property-change 1 'beta)
          (next-single-property-change 1 'gamma)
          (text-properties-at 1))))
"#;

    assert_oracle_parity(form);
}
