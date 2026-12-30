//! GNU Emacs 31.1 parity for `treesit-languages-require-line-column-tracking`.
//!
//! Source contract (`src/treesit.c:5444-5453`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! the default value is `(haskell)`.

use crate::common::assert_oracle_parity_expect;

#[test]
fn oracle_treesit_line_column_tracking_defaults_to_haskell() {
    let form = "treesit-languages-require-line-column-tracking";

    let expect = expect_test::expect![[r#""OK (haskell)""#]];
    assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_treesit_linecol_cache_and_linecol_at_parity() {
    // GNU `Ftreesit__linecol_cache`, `Ftreesit__linecol_cache_set`, and
    // `Ftreesit__linecol_at` (`src/treesit.c:1080-1176, 5187-5243`).
    let form = r#"(with-temp-buffer
  (insert "a\nbc\ndef")
  (let* ((init-cache (treesit--linecol-cache))
         (init-track (treesit-tracking-line-column-p))
         (init-at (list (treesit--linecol-at 1)
                        (treesit--linecol-at 2)
                        (treesit--linecol-at 3)
                        (treesit--linecol-at 5)
                        (treesit--linecol-at 6)
                        (treesit--linecol-at 9)))
         (_ (treesit--linecol-cache-set 1 0 1))
         (after-set-cache (treesit--linecol-cache))
         (after-set-track (treesit-tracking-line-column-p))
         (has-pos (plist-member after-set-cache :pos))
         (fwd-at (list (treesit--linecol-at 1)
                       (treesit--linecol-at 2)
                       (treesit--linecol-at 3)
                       (treesit--linecol-at 6)
                       (treesit--linecol-at 9)))
         (_ (treesit--linecol-cache-set 3 3 9))
         (bwd-at (list (treesit--linecol-at 9)
                       (treesit--linecol-at 6)
                       (treesit--linecol-at 5)
                       (treesit--linecol-at 3)
                       (treesit--linecol-at 2)
                       (treesit--linecol-at 1)))
         (at-marker (treesit--linecol-at (copy-marker 6)))
         (at-oob (condition-case e (treesit--linecol-at 0) (error e)))
         (at-bad (condition-case e (treesit--linecol-at "1") (error e))))
    (list init-cache init-track init-at
          after-set-cache after-set-track has-pos
          fwd-at bwd-at at-marker at-oob at-bad)))"#;

    let expect = expect_test::expect![[
        r#""OK ((:line 0 :col 0 :bytepos 0) nil ((0 . 1) (0 . 2) (1 . 0) (1 . 2) (2 . 0) (2 . 3)) (:line 1 :col 0 :bytepos 1) nil nil ((1 . 0) (1 . 1) (2 . 0) (3 . 0) (3 . 3)) ((3 . 3) (3 . 0) (2 . 5) (2 . 3) (1 . 1) (1 . 0)) (3 . 0) (args-out-of-range 0) (wrong-type-argument integer-or-marker-p \"1\"))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
