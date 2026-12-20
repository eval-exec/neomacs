//! Advanced oracle parity tests for `lookup-key` with ALL parameter combinations:
//! string key sequences, vector key sequences, nil for unbound keys, integer
//! return for too-long sequences, parent keymap inheritance, sparse vs full
//! keymaps, multi-level prefix lookup, and remapped commands.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

use crate::common::{assert_ok_eq, assert_oracle_parity, eval_oracle_and_neovm};

// ---------------------------------------------------------------------------
// lookup-key with string key sequences
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_string_sequences() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Test lookup-key with various string-based (kbd) key sequences
    let form = r#"(let ((m (make-sparse-keymap)))
  ;; Set up a variety of bindings
  (define-key m (kbd "C-a") 'beginning-of-line)
  (define-key m (kbd "C-e") 'end-of-line)
  (define-key m (kbd "C-x C-f") 'find-file)
  (define-key m (kbd "C-x C-s") 'save-buffer)
  (define-key m (kbd "C-x C-b") 'list-buffers)
  (define-key m (kbd "C-c C-c") 'compile)
  (define-key m (kbd "M-x") 'execute-extended-command)
  (define-key m (kbd "M-g g") 'goto-line)
  (define-key m (kbd "C-h f") 'describe-function)
  (define-key m (kbd "C-h v") 'describe-variable)
  (define-key m (kbd "C-h k") 'describe-key)
  (list
    ;; Single key lookups
    (lookup-key m (kbd "C-a"))
    (lookup-key m (kbd "C-e"))
    (lookup-key m (kbd "M-x"))
    ;; Two-key sequences
    (lookup-key m (kbd "C-x C-f"))
    (lookup-key m (kbd "C-x C-s"))
    (lookup-key m (kbd "C-x C-b"))
    (lookup-key m (kbd "C-c C-c"))
    (lookup-key m (kbd "M-g g"))
    ;; Help prefix lookups
    (lookup-key m (kbd "C-h f"))
    (lookup-key m (kbd "C-h v"))
    (lookup-key m (kbd "C-h k"))
    ;; Prefix itself returns a keymap
    (keymapp (lookup-key m (kbd "C-x")))
    (keymapp (lookup-key m (kbd "C-c")))
    (keymapp (lookup-key m (kbd "C-h")))
    (keymapp (lookup-key m (kbd "M-g")))
    ;; Unbound under existing prefix
    (lookup-key m (kbd "C-x C-z"))
    (lookup-key m (kbd "C-h a"))))"#;
    let expect = expect_test::expect![[
        r#""OK (beginning-of-line end-of-line execute-extended-command find-file save-buffer list-buffers compile goto-line describe-function describe-variable describe-key t t t t nil nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// lookup-key with vector key sequences
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_vector_sequences() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Test lookup-key with vector-based key specifications
    let form = r#"(let ((m (make-sparse-keymap)))
  ;; Set up bindings with vectors
  (define-key m [?a] 'cmd-a)
  (define-key m [?b] 'cmd-b)
  (define-key m [f1] 'cmd-f1)
  (define-key m [f2] 'cmd-f2)
  (define-key m [return] 'cmd-ret)
  (define-key m [backspace] 'cmd-bs)
  ;; Multi-element vectors
  (define-key m [?x ?a] 'cmd-xa)
  (define-key m [?x ?b] 'cmd-xb)
  (define-key m [?x ?c ?d] 'cmd-xcd)
  ;; Mixed: function key + char
  (define-key m [f3 ?a] 'cmd-f3a)
  (define-key m [f3 ?b] 'cmd-f3b)
  (list
    ;; Single element
    (lookup-key m [?a])
    (lookup-key m [?b])
    (lookup-key m [f1])
    (lookup-key m [f2])
    (lookup-key m [return])
    (lookup-key m [backspace])
    ;; Multi-element
    (lookup-key m [?x ?a])
    (lookup-key m [?x ?b])
    (lookup-key m [?x ?c ?d])
    ;; Prefix
    (keymapp (lookup-key m [?x]))
    (keymapp (lookup-key m [?x ?c]))
    (keymapp (lookup-key m [f3]))
    ;; Function key prefix
    (lookup-key m [f3 ?a])
    (lookup-key m [f3 ?b])
    ;; Unbound in various forms
    (lookup-key m [?z])
    (lookup-key m [?x ?z])
    (lookup-key m [f4])))"#;
    let expect = expect_test::expect![[
        r#""OK (cmd-a cmd-b cmd-f1 cmd-f2 cmd-ret cmd-bs cmd-xa cmd-xb cmd-xcd t t t cmd-f3a cmd-f3b nil nil nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// lookup-key returning nil for unbound keys
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_nil_unbound() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Exhaustive test of nil returns for various unbound scenarios
    let form = r#"(let ((m (make-sparse-keymap)))
  ;; Only a few bindings
  (define-key m [?a] 'cmd-a)
  (define-key m (kbd "C-x C-f") 'find-file)
  (list
    ;; Completely unbound single keys
    (lookup-key m [?b])
    (lookup-key m [?z])
    (lookup-key m [?A])
    (lookup-key m [f1])
    (lookup-key m [return])
    (lookup-key m [32])
    ;; Unbound under existing prefix
    (lookup-key m (kbd "C-x C-z"))
    (lookup-key m (kbd "C-x C-a"))
    (lookup-key m (kbd "C-x C-b"))
    ;; Unbound prefix entirely
    (lookup-key m (kbd "C-c"))
    (lookup-key m (kbd "M-x"))
    ;; All should be nil
    (null (lookup-key m [?b]))
    (null (lookup-key m [?z]))
    (null (lookup-key m [f1]))
    (null (lookup-key m (kbd "C-c")))
    ;; Empty keymap
    (let ((empty (make-sparse-keymap)))
      (list
        (lookup-key empty [?a])
        (lookup-key empty [f1])
        (lookup-key empty (kbd "C-x C-f"))
        (null (lookup-key empty [?a]))))))"#;
    let expect = expect_test::expect![[
        r#""OK (nil nil nil nil nil nil nil nil nil nil nil t t t t (nil nil 1 t))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// lookup-key returning integer for too-long key sequences (prefix match)
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_integer_too_long() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // When a non-prefix binding is found before all keys are consumed,
    // lookup-key returns the number of keys consumed
    let form = r#"(let ((m (make-sparse-keymap)))
  ;; Simple single-key binding
  (define-key m [?a] 'cmd-a)
  (define-key m [?b] 'cmd-b)
  ;; Two-key binding
  (define-key m (kbd "C-x C-f") 'find-file)
  ;; Three-key binding
  (define-key m (kbd "C-c p r") 'run)
  (list
    ;; ?a is bound to cmd-a (not a prefix), so [?a ?b] is too long
    ;; Returns 1 (consumed 1 key)
    (lookup-key m [?a ?b])
    (numberp (lookup-key m [?a ?b]))
    ;; [?a ?b ?c] also too long, still returns 1
    (lookup-key m [?a ?b ?c])
    ;; C-x C-f is bound, so [C-x C-f C-s] is too long
    ;; Returns 2 (consumed 2 keys)
    (lookup-key m [24 6 19])
    (numberp (lookup-key m [24 6 19]))
    ;; Three extra keys after a single binding
    (lookup-key m [?b ?x ?y ?z])
    ;; C-c p r is bound, so [C-c p r x] is too long
    ;; Returns 3 (consumed 3 keys)
    (lookup-key m [3 ?p ?r ?x])
    ;; Verify the integer value matches consumed prefix length
    (let ((r1 (lookup-key m [?a ?b]))
          (r2 (lookup-key m [24 6 19]))
          (r3 (lookup-key m [3 ?p ?r ?x])))
      (list
        (integerp r1) r1
        (integerp r2) r2
        (integerp r3) r3))))"#;
    let expect = expect_test::expect![[r#""OK (1 t 1 2 t 1 3 (t 1 t 2 t 3))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// lookup-key with parent keymaps (inheritance)
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_parent_keymaps() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Test that lookup-key traverses parent keymap chains
    let form = r#"(let ((grandparent (make-sparse-keymap))
                        (parent (make-sparse-keymap))
                        (child (make-sparse-keymap)))
  ;; Grandparent bindings
  (define-key grandparent [?a] 'gp-a)
  (define-key grandparent [?b] 'gp-b)
  (define-key grandparent [?c] 'gp-c)
  (define-key grandparent (kbd "C-x f") 'gp-cxf)
  (define-key grandparent (kbd "C-x g") 'gp-cxg)

  ;; Parent overrides some, adds new
  (set-keymap-parent parent grandparent)
  (define-key parent [?b] 'p-b)
  (define-key parent [?d] 'p-d)
  (define-key parent (kbd "C-x f") 'p-cxf)
  (define-key parent (kbd "C-c a") 'p-cca)

  ;; Child overrides some more
  (set-keymap-parent child parent)
  (define-key child [?c] 'c-c)
  (define-key child [?e] 'c-e)
  (define-key child (kbd "C-c b") 'c-ccb)

  (list
    ;; Child sees everything with proper shadowing
    (lookup-key child [?a])        ;; gp-a (from grandparent)
    (lookup-key child [?b])        ;; p-b (parent shadows grandparent)
    (lookup-key child [?c])        ;; c-c (child shadows grandparent)
    (lookup-key child [?d])        ;; p-d (from parent)
    (lookup-key child [?e])        ;; c-e (child's own)
    (lookup-key child [?f])        ;; nil (unbound everywhere)
    ;; Prefix key lookups through chain
    (lookup-key child (kbd "C-x f"))   ;; p-cxf (parent shadows grandparent)
    (lookup-key child (kbd "C-x g"))   ;; gp-cxg (from grandparent)
    (lookup-key child (kbd "C-c a"))   ;; p-cca (from parent)
    (lookup-key child (kbd "C-c b"))   ;; c-ccb (child's own)
    ;; Parent doesn't see child
    (lookup-key parent [?c])       ;; gp-c (from grandparent, not child's c-c)
    (lookup-key parent [?e])       ;; nil (child's own)
    (lookup-key parent (kbd "C-c b"))  ;; nil (child's own)
    ;; Grandparent sees only its own
    (lookup-key grandparent [?b])  ;; gp-b (not shadowed at this level)
    (lookup-key grandparent [?d])  ;; nil
    ;; Prefixes are keymaps in child
    (keymapp (lookup-key child (kbd "C-x")))
    (keymapp (lookup-key child (kbd "C-c")))))"#;
    let expect = expect_test::expect![[
        r#""OK (gp-a p-b c-c p-d c-e nil p-cxf gp-cxg p-cca c-ccb gp-c nil nil gp-b nil t t)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// lookup-key with sparse and full keymaps
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_sparse_vs_full() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Compare behavior between sparse keymaps and full keymaps (with char-table)
    let form = r#"(let ((sparse (make-sparse-keymap))
                        (full (make-keymap)))
  ;; Bind the same keys in both
  (define-key sparse [?a] 'cmd-a)
  (define-key sparse [?z] 'cmd-z)
  (define-key sparse [f1] 'cmd-f1)
  (define-key sparse (kbd "C-x f") 'cmd-cxf)

  (define-key full [?a] 'cmd-a)
  (define-key full [?z] 'cmd-z)
  (define-key full [f1] 'cmd-f1)
  (define-key full (kbd "C-x f") 'cmd-cxf)

  (list
    ;; Both should return same results for bound keys
    (eq (lookup-key sparse [?a]) (lookup-key full [?a]))
    (eq (lookup-key sparse [?z]) (lookup-key full [?z]))
    (eq (lookup-key sparse [f1]) (lookup-key full [f1]))
    (eq (lookup-key sparse (kbd "C-x f")) (lookup-key full (kbd "C-x f")))

    ;; Unbound keys: both return nil for characters
    (lookup-key sparse [?m])
    (lookup-key full [?m])

    ;; Structural difference: full has char-table
    (char-table-p (cadr full))
    (not (char-table-p (cadr sparse)))

    ;; Parent keymap works with both types
    (let ((parent-s (make-sparse-keymap))
          (parent-f (make-keymap)))
      (define-key parent-s [?p] 'parent-p)
      (define-key parent-f [?p] 'parent-p)
      (set-keymap-parent sparse parent-s)
      (set-keymap-parent full parent-f)
      (list
        (lookup-key sparse [?p])
        (lookup-key full [?p])
        (eq (lookup-key sparse [?p]) (lookup-key full [?p]))))))"#;
    let expect = expect_test::expect![[r#""OK (t t t t nil nil t t (parent-p parent-p t))""#]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// Complex: multi-level prefix key lookup with mixed depths
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_multi_level_prefix() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Test intricate multi-level prefix key structures with overlapping prefixes
    let form = r#"(let ((m (make-sparse-keymap)))
  ;; Build a complex prefix tree:
  ;; C-c → prefix
  ;;   C-c a → cmd1
  ;;   C-c b → prefix
  ;;     C-c b a → cmd2
  ;;     C-c b b → cmd3
  ;;   C-c c → prefix
  ;;     C-c c a → prefix
  ;;       C-c c a a → cmd4
  ;;       C-c c a b → cmd5
  ;;     C-c c b → cmd6
  ;; C-x → prefix
  ;;   C-x 4 → prefix
  ;;     C-x 4 f → cmd7
  ;;   C-x 5 → prefix
  ;;     C-x 5 f → cmd8
  ;;   C-x r → prefix
  ;;     C-x r s → cmd9
  ;;     C-x r i → cmd10
  (define-key m (kbd "C-c a") 'cmd1)
  (define-key m (kbd "C-c b a") 'cmd2)
  (define-key m (kbd "C-c b b") 'cmd3)
  (define-key m [3 ?c ?a ?a] 'cmd4)
  (define-key m [3 ?c ?a ?b] 'cmd5)
  (define-key m (kbd "C-c c b") 'cmd6)
  (define-key m (kbd "C-x 4 f") 'cmd7)
  (define-key m (kbd "C-x 5 f") 'cmd8)
  (define-key m (kbd "C-x r s") 'cmd9)
  (define-key m (kbd "C-x r i") 'cmd10)

  (list
    ;; Leaf lookups
    (lookup-key m (kbd "C-c a"))
    (lookup-key m (kbd "C-c b a"))
    (lookup-key m (kbd "C-c b b"))
    (lookup-key m [3 ?c ?a ?a])
    (lookup-key m [3 ?c ?a ?b])
    (lookup-key m (kbd "C-c c b"))
    (lookup-key m (kbd "C-x 4 f"))
    (lookup-key m (kbd "C-x 5 f"))
    (lookup-key m (kbd "C-x r s"))
    (lookup-key m (kbd "C-x r i"))

    ;; Prefix lookups all return keymaps
    (keymapp (lookup-key m (kbd "C-c")))
    (keymapp (lookup-key m (kbd "C-c b")))
    (keymapp (lookup-key m (kbd "C-c c")))
    (keymapp (lookup-key m (kbd "C-c c a")))
    (keymapp (lookup-key m (kbd "C-x")))
    (keymapp (lookup-key m (kbd "C-x 4")))
    (keymapp (lookup-key m (kbd "C-x 5")))
    (keymapp (lookup-key m (kbd "C-x r")))

    ;; Unbound under existing prefix
    (lookup-key m (kbd "C-c d"))
    (lookup-key m (kbd "C-c b c"))
    (lookup-key m (kbd "C-x r x"))

    ;; Too-long after leaf
    (numberp (lookup-key m [3 ?a ?x]))      ;; C-c a is leaf, returns 2
    (lookup-key m [3 ?a ?x])

    ;; Unbound prefix entirely
    (lookup-key m (kbd "C-z"))))"#;
    let expect = expect_test::expect![[
        r#""OK (cmd1 cmd2 cmd3 cmd4 cmd5 cmd6 cmd7 cmd8 cmd9 cmd10 t t t t t t t t nil nil nil t 2 nil)""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

// ---------------------------------------------------------------------------
// GH #947: keymap symbols inside composed keymaps (GNU src/keymap.c:387, 415,
// 463-481, 250, 548, 590, 598)
// ---------------------------------------------------------------------------

#[test]
fn oracle_prop_lookup_key_composed_keymap_symbols_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let ((out nil))
  ;; 1. Reporter reproducer (#947)
  (let ((repro-map (make-sparse-keymap)))
    (define-key repro-map "a" 'repro-command)
    (fset 'repro-prefix-947 repro-map)
    (push (list (keymapp 'repro-prefix-947)
                (lookup-key 'repro-prefix-947 "a")
                (lookup-key (make-composed-keymap (list repro-map)) "a")
                (lookup-key (make-composed-keymap (list 'repro-prefix-947)) "a"))
          out))

  ;; 2. Multi-member composed keymap symbols, precedence, nil shadowing, symbol parent
  (let ((m1 (make-sparse-keymap))
        (m2 (make-sparse-keymap))
        (mp (make-sparse-keymap)))
    (define-key m1 "a" 'cmd-1)
    (define-key m1 "n" nil)
    (define-key m1 "s" nil)
    (define-key m2 "a" 'cmd-2)
    (define-key m2 "b" 'cmd-2)
    (define-key m2 "n" 'cmd-2-wins)
    (define-key mp "c" 'cmd-p)
    (define-key mp "n" 'cmd-p-shadowed)
    (define-key mp "s" 'cmd-p-shadowed-by-nil)
    (fset 'sym-m1-947 m1)
    (fset 'sym-m2-947 m2)
    (fset 'sym-mp-947 mp)
    (let ((comp (make-composed-keymap (list 'sym-m1-947 'sym-m2-947) mp))
          (comp-sym-parent (make-composed-keymap (list 'sym-m1-947) 'sym-mp-947)))
      (push (list (lookup-key comp "a")
                  (lookup-key comp "b")
                  (lookup-key comp "c")
                  (lookup-key comp "n")
                  (lookup-key comp "s")
                  (lookup-key comp-sym-parent "a")
                  (lookup-key comp-sym-parent "c"))
            out)))

  ;; 3. Prefix keymap symbols in two composed members merge like GNU access_keymap_1
  (let ((sub1 (make-sparse-keymap))
        (sub2 (make-sparse-keymap))
        (m1 (make-sparse-keymap))
        (m2 (make-sparse-keymap)))
    (define-key sub1 "x" 'sub1-x)
    (define-key sub2 "y" 'sub2-y)
    (fset 'sub1-sym-947 sub1)
    (fset 'sub2-sym-947 sub2)
    (define-key m1 "p" 'sub1-sym-947)
    (define-key m2 "p" 'sub2-sym-947)
    (fset 'm1-sym-947 m1)
    (fset 'm2-sym-947 m2)
    (let ((comp (make-composed-keymap (list 'm1-sym-947 'm2-sym-947))))
      (push (list (lookup-key comp "px")
                  (lookup-key comp "py")
                  (lookup-key comp "pz"))
            out)))

  ;; 4. define-key (1-key on composed map vs 2-key through composed symbol prefix)
  (let ((sub (make-sparse-keymap))
        (m1 (make-sparse-keymap)))
    (define-key sub "x" 'old-x)
    (fset 'dk-sub-sym-947 sub)
    (define-key m1 "p" 'dk-sub-sym-947)
    (fset 'dk-m1-sym-947 m1)
    (let ((comp (make-composed-keymap (list 'dk-m1-sym-947))))
      (define-key comp "b" 'on-comp)
      (define-key comp "py" 'on-sub)
      (push (list (lookup-key comp "b")
                  (lookup-key m1 "b")
                  (lookup-key comp "py")
                  (lookup-key sub "py")
                  (lookup-key sub "y"))
            out)))

  ;; 5. key-binding through overriding-local-map composed with a symbol
  (let ((m1 (make-sparse-keymap)))
    (define-key m1 "k" 'kb-cmd-947)
    (fset 'kb-sym-947 m1)
    (let ((overriding-local-map (make-composed-keymap (list 'kb-sym-947))))
      (push (list (key-binding "k")
                  (key-binding [?k]))
            out)))

  ;; 6. where-is-internal through composed symbol and nested prefix symbol
  (let ((m1 (make-sparse-keymap))
        (sub (make-sparse-keymap)))
    (define-key m1 "w" 'wi-cmd-947)
    (define-key sub "z" 'wi-sub-cmd-947)
    (fset 'wi-sub-sym-947 sub)
    (define-key m1 "q" 'wi-sub-sym-947)
    (fset 'wi-m1-sym-947 m1)
    (let ((comp (make-composed-keymap (list 'wi-m1-sym-947))))
      (push (list (where-is-internal 'wi-cmd-947 comp t)
                  (where-is-internal 'wi-sub-cmd-947 comp t))
            out)))

  ;; 7. map-keymap, keymap-parent, accessible-keymaps with composed/parent symbols
  (let ((m1 (make-sparse-keymap))
        (mp (make-sparse-keymap))
        (acc nil))
    (define-key m1 "a" 'mk-a)
    (define-key mp "b" 'mk-b)
    (fset 'mk-sym-947 m1)
    (fset 'mk-parent-sym-947 mp)
    (let ((comp (make-composed-keymap (list 'mk-sym-947) 'mk-parent-sym-947)))
      (map-keymap (lambda (k v) (push (cons k v) acc)) comp)
      (push (list (nreverse acc)
                  (eq (keymap-parent comp) mp)
                  (length (accessible-keymaps comp)))
            out)))

  ;; 8. Indirect symbol chain inside composed keymap
  (let ((m1 (make-sparse-keymap)))
    (define-key m1 "i" 'ind-cmd-947)
    (fset 'ind-s1-947 m1)
    (fset 'ind-s2-947 'ind-s1-947)
    (let ((comp (make-composed-keymap (list 'ind-s2-947))))
      (push (list (lookup-key comp "i")
                  (where-is-internal 'ind-cmd-947 comp t))
            out)))

  ;; 9. map-keymap-internal, command-remapping, and cyclic set-keymap-parent
  ;;    through composed/dotted symbol keymaps
  (let ((m1 (make-sparse-keymap))
        (m2 (make-sparse-keymap))
        (mp (make-sparse-keymap)))
    (define-key m1 "a" 'fa)
    (define-key m2 "b" 'fb)
    (define-key mp "p" 'fp)
    (define-key m1 [remap forward-char] 'my-fwd-947)
    (define-key mp [remap backward-char] 'my-bwd-947)
    (fset 'mki-s1-947 m1)
    (fset 'mki-sp-947 mp)
    (let* ((comp (make-composed-keymap (list 'mki-s1-947 m2) 'mki-sp-947))
           (acc1 nil)
           (r1 (map-keymap-internal (lambda (k v) (push (cons k v) acc1)) comp))
           (acc2 nil)
           (r2 (map-keymap-internal (lambda (k v) (push (cons k v) acc2))
                                    (cons 'keymap (cons (cons ?x 'fx) 'mki-sp-947))))
           (ca (make-sparse-keymap))
           (cb (make-sparse-keymap)))
      (fset 'cyc-a-947 ca)
      (setcdr cb 'cyc-a-947)
      (push (list (car r1)
                  acc1
                  r2
                  acc2
                  (command-remapping 'forward-char nil comp)
                  (command-remapping 'backward-char nil comp)
                  (command-remapping 'next-line nil comp)
                  (condition-case err (progn (set-keymap-parent ca cb) 'ok) (error (car err))))
            out)))

  ;; 10. M1 deep parent chain (length 100) still detects cyclic inheritance
  (let* ((k0 (make-sparse-keymap))
         (cur k0))
    (dotimes (_ 100)
      (let ((next (make-sparse-keymap)))
        (set-keymap-parent next cur)
        (setq cur next)))
    (push (condition-case err (progn (set-keymap-parent k0 cur) 'ok) (error err)) out))

  ;; 11. L2 uninterned symbol in composed keymap, full char-table `make-keymap`
  ;;     as symbol member, `define-key` noinherit across dotted symbol parent,
  ;;     `t` default inside composed symbol member, and `keymap-prompt` with symbol member
  (let ((unint-map (make-sparse-keymap))
        (unint-sym (make-symbol "unint-947"))
        (full-map (make-keymap))
        (parent-p (make-sparse-keymap))
        (sub-p (make-sparse-keymap))
        (tdef-map (make-sparse-keymap))
        (prompt-map (make-sparse-keymap "Prompt From Sym")))
    (define-key unint-map "u" 'unint-cmd-947)
    (fset unint-sym unint-map)
    (define-key full-map "f" 'full-cmd-947)
    (define-key full-map [(?a . ?c)] 'range-cmd-947)
    (fset 'full-sym-947 full-map)
    (define-key sub-p "x" 'parent-sub-x)
    (define-key parent-p "p" sub-p)
    (fset 'noinh-parent-947 parent-p)
    (define-key tdef-map [t] 'default-cmd-947)
    (fset 'tdef-sym-947 tdef-map)
    (fset 'prompt-sym-947 prompt-map)
    (let* ((comp-unint (make-composed-keymap (list unint-sym)))
           (comp-full (make-composed-keymap (list 'full-sym-947)))
           (comp-noinh (cons 'keymap 'noinh-parent-947))
           (comp-tdef (make-composed-keymap (list 'tdef-sym-947)))
           (comp-prompt (make-composed-keymap (list 'prompt-sym-947))))
      (define-key comp-noinh "py" 'child-own-py)
      (push (list (lookup-key comp-unint "u")
                  (keymapp unint-sym)
                  (lookup-key comp-full "f")
                  (lookup-key comp-full "b")
                  (lookup-key comp-noinh "py")
                  (lookup-key parent-p "py")
                  (lookup-key comp-tdef "q" t)
                  (lookup-key comp-tdef "q" nil)
                  (keymap-prompt comp-prompt))
            out)))

  (nreverse out))"#;
    let expect = expect_test::expect![[
        r#""OK ((t repro-command repro-command repro-command) (cmd-1 cmd-2 cmd-p cmd-2-wins nil cmd-1 cmd-p) (sub1-x sub2-y nil) (on-comp nil on-sub 1 on-sub) (kb-cmd-947 kb-cmd-947) ([119] [113 122]) (((97 . mk-a) (98 . mk-b)) t 1) (ind-cmd-947 [105]) (mki-s1-947 nil mki-sp-947 ((120 . fx)) my-fwd-947 my-bwd-947 nil error) (error \"Cyclic keymap inheritance\") (unint-cmd-947 t full-cmd-947 range-cmd-947 child-own-py nil default-cmd-947 nil \"Prompt From Sym\"))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_autoload_symbol_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
       (f-lk (expand-file-name "auto-lk-947.el" dir))
       (f-wi (expand-file-name "auto-wi-947.el" dir))
       (f-crm (expand-file-name "auto-crm-947.el" dir))
       (f-l1 (expand-file-name "auto-l1-947.el" dir))
       (f-l4 (expand-file-name "auto-l4-947.el" dir))
       (f-l7 (expand-file-name "auto-l7-947.el" dir))
       (f-mp (expand-file-name "auto-mp-947.el" dir))
       (f-mk (expand-file-name "auto-mk-947.el" dir)))
  ;; 1. lookup-key autoloads composed symbol member
  (with-temp-file f-lk
    (insert "(defvar auto-lk-947-real (let ((m (make-sparse-keymap))) (define-key m \"z\" 'auto-lk-cmd) m))\n"
            "(fset 'auto-lk-947 auto-lk-947-real)\n"))
  (autoload 'auto-lk-947 f-lk nil nil 'keymap)

  ;; 2. M2: where-is-internal is FIRST touch on unloaded autoload symbol
  (with-temp-file f-wi
    (insert "(defvar auto-wi-947-real (let ((m (make-sparse-keymap))) (define-key m \"z\" 'auto-wi-cmd) m))\n"
            "(fset 'auto-wi-947 auto-wi-947-real)\n"))
  (autoload 'auto-wi-947 f-wi nil nil 'keymap)

  ;; 3. M2: command-remapping is FIRST touch on unloaded autoload symbol
  (with-temp-file f-crm
    (insert "(defvar auto-crm-947-real (let ((m (make-sparse-keymap))) (define-key m [remap forward-char] 'auto-crm-target) m))\n"
            "(fset 'auto-crm-947 auto-crm-947-real)\n"))
  (autoload 'auto-crm-947 f-crm nil nil 'keymap)

  ;; 4. L1: dotted autoload parent is NOT loaded when plain command found first
  (defvar auto-l1-947-loaded nil)
  (setq auto-l1-947-loaded nil)
  (with-temp-file f-l1
    (insert "(setq auto-l1-947-loaded t)\n(fset 'auto-l1-947 (make-sparse-keymap))\n"))
  (autoload 'auto-l1-947 f-l1 nil nil 'keymap)

  ;; 5. L4: map-keymap invokes callback for earlier bindings BEFORE later autoload signals
  (with-temp-file f-l4
    (insert "(error \"boom-l4-947\")\n"))
  (autoload 'auto-l4-947 f-l4 nil nil 'keymap)

  ;; 6. L7: accessible-keymaps signals wrong-type-argument on unloaded autoload member
  (with-temp-file f-l7
    (insert "(fset 'auto-l7-947 (make-sparse-keymap))\n"))
  (autoload 'auto-l7-947 f-l7 nil nil 'keymap)

  ;; 7. Standalone keymap-parent autoload on dotted symbol tail
  (with-temp-file f-mp
    (insert "(defvar auto-mp-947-real (let ((m (make-sparse-keymap))) (define-key m \"p\" 'auto-mp-cmd) m))\n"
            "(fset 'auto-mp-947 auto-mp-947-real)\n"))
  (autoload 'auto-mp-947 f-mp nil nil 'keymap)

  ;; 8. Standalone map-keymap over FULL-MAP-with-range + autoload symbol (B1 GC stress shape)
  (with-temp-file f-mk
    (insert "(defvar auto-mk-947-real (let ((m (make-sparse-keymap))) (define-key m \"m\" 'auto-mk-cmd) (garbage-collect) m))\n"
            "(fset 'auto-mk-947 auto-mk-947-real)\n"))
  (autoload 'auto-mk-947 f-mk nil nil 'keymap)

  (let* ((r-lk (let* ((before (keymapp 'auto-lk-947))
                      (comp (make-composed-keymap (list 'auto-lk-947))))
                 (list before (lookup-key comp "z"))))
         (r-wi (where-is-internal 'auto-wi-cmd (make-composed-keymap (list 'auto-wi-947)) t))
         (r-crm (command-remapping 'forward-char nil (make-composed-keymap (list 'auto-crm-947))))
         (r-l1 (let* ((inner (make-sparse-keymap)))
                 (define-key inner "a" 'plain-l1-cmd)
                 (setcdr (last inner) 'auto-l1-947)
                 (let ((outer (make-composed-keymap (list inner))))
                   (list (lookup-key outer "a") auto-l1-947-loaded))))
         (r-l4 (let* ((m1 (make-sparse-keymap))
                      (seen nil))
                 (define-key m1 "a" 'before-l4-cmd)
                 (let ((err (condition-case e
                                (map-keymap (lambda (k v) (push (cons k v) seen))
                                            (make-composed-keymap (list m1 'auto-l4-947)))
                              (error e))))
                   (list err seen))))
         (r-l7 (let ((comp (make-composed-keymap (list 'auto-l7-947))))
                 (list (condition-case e (accessible-keymaps comp) (error e))
                       (where-is-internal 'foo comp t nil t))))
         (r-mp (let ((km (cons 'keymap 'auto-mp-947)))
                 (lookup-key (keymap-parent km) "p")))
         (r-mk (let ((full (make-keymap))
                     (ranges nil)
                     (got-m nil))
                 (define-key full [(?a . ?z)] 'range-cmd)
                 (map-keymap (lambda (k v)
                               (when (consp k) (push (list (car k) (cdr k) v) ranges))
                               (when (eq k ?m) (setq got-m v)))
                             (make-composed-keymap (list full 'auto-mk-947)))
                 (list ranges got-m))))
    (list r-lk r-wi r-crm r-l1 r-l4 r-l7 r-mp r-mk)))"#;
    let expect = expect_test::expect![[
        r#""OK ((t auto-lk-cmd) [122] auto-crm-target (plain-l1-cmd nil) ((error \"boom-l4-947\") ((97 . before-l4-cmd))) ((wrong-type-argument keymapp auto-l7-947) nil) auto-mp-cmd (((97 122 range-cmd)) auto-mk-cmd))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_r3_parity_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
       (f-n1 (expand-file-name "auto-n1-947.el" dir))
       (f-n3 (expand-file-name "auto-n3-947.el" dir))
       (f-l8 (expand-file-name "auto-l8-947.el" dir))
       (f-n9 (expand-file-name "auto-n9-947.el" dir))
       (f-n9b (expand-file-name "auto-n9b-947.el" dir))
       (f-n10 (expand-file-name "auto-n10-947.el" dir))
       (f-bad (expand-file-name "auto-bad-947.el" dir)))
  ;; N1: autoload replaces local-map and setcdr's minor-mode-map-alist + GC
  (defvar n1-mode-947 nil)
  (defvar n1-loaded-947 0)
  (setq n1-loaded-947 0)
  (with-temp-file f-n1
    (insert "(setq n1-loaded-947 (1+ n1-loaded-947))\n"
            "(use-local-map (make-sparse-keymap))\n"
            "(let ((cell (assq 'n1-mode-947 minor-mode-map-alist)))\n"
            "  (when cell (setcdr cell (make-sparse-keymap))))\n"
            "(garbage-collect)\n"
            "(fset 'auto-n1-947 (make-sparse-keymap))\n"))
  (autoload 'auto-n1-947 f-n1 nil nil 'keymap)

  ;; N3: unloaded autoload dotted tail for accessible-keymaps
  (defvar n3-loaded-947 nil)
  (setq n3-loaded-947 nil)
  (with-temp-file f-n3
    (insert "(setq n3-loaded-947 t)\n(fset 'auto-n3-947 (make-sparse-keymap))\n"))
  (autoload 'auto-n3-947 f-n3 nil nil 'keymap)

  ;; L8: minor-mode-key-binding with composed autoload symbol
  (defvar l8-mode-947 nil)
  (with-temp-file f-l8
    (insert "(defvar l8-real-947 (let ((m (make-sparse-keymap))) (define-key m \"l\" 'l8-minor-cmd) m))\n"
            "(fset 'auto-l8-947 l8-real-947)\n"))
  (autoload 'auto-l8-947 f-l8 nil nil 'keymap)

  ;; N9: explicit nil and define-key noinherit with dotted autoload tail
  (defvar n9-loaded-947 0)
  (setq n9-loaded-947 0)
  (with-temp-file f-n9
    (insert "(setq n9-loaded-947 (1+ n9-loaded-947))\n(fset 'auto-n9-947 (make-sparse-keymap))\n"))
  (autoload 'auto-n9-947 f-n9 nil nil 'keymap)

  (defvar n9b-loaded-947 0)
  (setq n9b-loaded-947 0)
  (with-temp-file f-n9b
    (insert "(setq n9b-loaded-947 (1+ n9b-loaded-947))\n"
            "(fset 'auto-n9b-947 (let ((m (make-sparse-keymap))) (define-key m \"px\" 'n9b-px) m))\n"))
  (autoload 'auto-n9b-947 f-n9b nil nil 'keymap)

  ;; N10: autoload reached through `remap` value
  (with-temp-file f-n10
    (insert "(defvar n10-real-947 (let ((m (make-sparse-keymap))) (define-key m [forward-char] 'n10-target) m))\n"
            "(fset 'auto-n10-947 n10-real-947)\n"))
  (autoload 'auto-n10-947 f-n10 nil nil 'keymap)

  ;; NIT: non-keymap autoload member in map-keymap
  (with-temp-file f-bad
    (insert "(fset 'auto-bad-947 (lambda () nil))\n"))
  (autoload 'auto-bad-947 f-bad nil nil 'keymap)

  (let ((r-n1
         (with-temp-buffer
           (let* ((local (make-sparse-keymap))
                  (minor (make-composed-keymap (list 'auto-n1-947)))
                  (n1-mode-947 t)
                  (minor-mode-map-alist (cons (cons 'n1-mode-947 minor) minor-mode-map-alist)))
             (define-key local [remap forward-char] 'n1-local-remap)
             (define-key local "k" 'n1-local-cmd)
             (use-local-map local)
             (list (command-remapping 'forward-char)
                   (progn
                     (fmakunbound 'auto-n1-947)
                     (autoload 'auto-n1-947 f-n1 nil nil 'keymap)
                     (use-local-map local)
                     (setcdr (assq 'n1-mode-947 minor-mode-map-alist)
                             (make-composed-keymap (list 'auto-n1-947)))
                     (where-is-internal 'n1-local-cmd nil t))
                   n1-loaded-947))))
        (r-n3
         (let ((m (make-sparse-keymap)))
           (define-key m "a" 'n3-a)
           (let ((comp (make-composed-keymap (list m) 'auto-n3-947)))
             (list (length (accessible-keymaps comp)) n3-loaded-947))))
        (r-p5
         (let ((p (make-sparse-keymap))
               (p-sub (make-sparse-keymap))
               (c (make-sparse-keymap))
               (c-sub (make-sparse-keymap)))
           (define-key p-sub "p" 'p5-parent-p)
           (define-key p "\C-x" p-sub)
           (define-key c-sub "c" 'p5-child-c)
           (fset 'p5-sym-947 c-sub)
           (define-key c "\C-x" 'p5-sym-947)
           (set-keymap-parent c p)
           (let ((gchild (make-sparse-keymap)))
             (set-keymap-parent gchild global-map)
             (define-key gchild "\C-x" 'p5-sym-947)
             (list (eq (lookup-key global-map "\C-x") 'Control-X-prefix)
                   (car (lookup-key c "\C-x"))
                   (cadr (lookup-key c "\C-x"))
                   (lookup-key c "\C-xc")
                   (lookup-key c "\C-xp")
                   (where-is-internal 'p5-child-c c t)
                   (where-is-internal 'p5-parent-p c t)
                   (lookup-key gchild "\C-xc")
                   (lookup-key gchild "\C-x\C-f")))))
        (r-l8
         (with-temp-buffer
           (let* ((lm-sub (make-sparse-keymap))
                  (_ (define-key lm-sub "v" 'l8-local-cmd))
                  (_ (fset 'l8-local-sym-947 lm-sub))
                  (lm (make-composed-keymap (list 'l8-local-sym-947)))
                  (mm (make-composed-keymap (list 'auto-l8-947)))
                  (l8-mode-947 t)
                  (minor-mode-map-alist (cons (cons 'l8-mode-947 mm) minor-mode-map-alist)))
             (use-local-map lm)
             (list (local-key-binding "v")
                   (minor-mode-key-binding "l")))))
        (r-n6
         (let ((pm (make-sparse-keymap "PromptN6")))
           (fset 'n6-sym-947 pm)
           (list (keymap-prompt (make-composed-keymap nil 'n6-sym-947))
                 (keymap-prompt (make-composed-keymap (list 'n6-sym-947))))))
        (r-n9
         (let ((m (make-sparse-keymap))
               (km (cons 'keymap 'auto-n9b-947)))
           (define-key m "a" nil)
           (define-key km "py" 'n9b-py)
           (let ((comp (make-composed-keymap (list m) 'auto-n9-947)))
             (list (lookup-key comp "a")
                   n9-loaded-947
                   n9b-loaded-947
                   (lookup-key km "py")
                   (lookup-key km "px")))))
        (r-n10
         (let ((m (make-sparse-keymap)))
           (define-key m [remap] 'auto-n10-947)
           (list (command-remapping 'forward-char nil m))))
        (r-n8
         (let ((m (make-sparse-keymap))
               (seen nil))
           (define-key m "b" 'n8-b)
           (define-key m "a" 'n8-a)
           (map-keymap (lambda (k v)
                         (push (cons k v) seen)
                         (when (eq k ?a)
                           (setcdr m nil)
                           (garbage-collect)))
                       m)
           (nreverse seen)))
        (r-bad
         (condition-case e
             (progn (map-keymap (lambda (_k _v)) (make-composed-keymap (list 'auto-bad-947))) 'ok)
           (error e))))
    (list r-n1 r-n3 r-p5 r-l8 r-n6 r-n9 r-n10 r-n8 r-bad)))"#;
    let expect = expect_test::expect![[
        r#""OK ((n1-local-remap [107] 2) (1 nil) (t keymap p5-sym-947 p5-child-c p5-parent-p [24 99] [24 112] p5-child-c find-file) (l8-local-cmd ((l8-mode-947 . l8-minor-cmd))) (nil \"PromptN6\") (nil 1 1 n9b-py n9b-px) (n10-target) ((97 . n8-a) (98 . n8-b)) (wrong-type-argument keymapp auto-bad-947))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_r4_parity_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
  (defvar r4-l2-gc-count 0)
  (defvar r4-l3-foo-mode nil)
  (defvar r4-l3-auto-loaded nil)
  (defvar r4-l3-m1-mode nil)
  (defvar r4-l3-m2-mode nil)
  (let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
         (f-l3 (expand-file-name "auto-l3-947.el" dir)))
    (setq r4-l2-gc-count 0
          r4-l3-auto-loaded nil)
    (with-temp-file f-l3
      (insert "(setq r4-l3-auto-loaded t)\n(fset 'r4-l3-auto-map (make-sparse-keymap))\n"))
    (autoload 'r4-l3-auto-map f-l3 nil nil 'keymap)
    (let ((r-n5
           (let ((m1 (make-sparse-keymap))
                 (m2 (make-sparse-keymap)))
             (define-key m1 "x" 'r4-n5-cmd1)
             (define-key m2 "y" 'r4-n5-cmd2)
             (fset 'r4-n5-sym m1)
             (let* ((comp (list 'keymap 'r4-n5-sym))
                    (before (where-is-internal 'r4-n5-cmd1 comp t)))
               (fset 'r4-n5-sym m2)
               (list before
                     (where-is-internal 'r4-n5-cmd1 comp t)
                     (where-is-internal 'r4-n5-cmd2 comp t)))))
          (r-l2
           (let ((m (make-keymap)))
             (define-key m [(?a . ?z)] 'r4-l2-cmd)
             (define-key m "0"
               (list 'menu-item "gc" 'r4-l2-cmd
                     :filter (lambda (cmd)
                               (setq r4-l2-gc-count (1+ r4-l2-gc-count))
                               (dotimes (_ 200) (cons 1 2))
                               (garbage-collect)
                               cmd)))
             (list (where-is-internal 'r4-l2-cmd (list m) nil)
                   (> r4-l2-gc-count 0))))
          (r-l3-override
           (let* ((o (make-sparse-keymap))
                  (r (make-sparse-keymap))
                  (r4-l3-foo-mode t)
                  (minor-mode-overriding-map-alist (list (cons 'r4-l3-foo-mode o)))
                  (minor-mode-map-alist (list (cons 'r4-l3-foo-mode r))))
             (define-key r "k" 'r4-regular-cmd)
             (minor-mode-key-binding "k")))
          (r-l3-autoload
           (let* ((r4-l3-foo-mode t)
                  (minor-mode-map-alist (list (cons 'r4-l3-foo-mode 'r4-l3-auto-map))))
             (list (condition-case err (minor-mode-key-binding "k") (error err))
                   r4-l3-auto-loaded)))
          (r-l3-sym-fn
           (let* ((vmap (make-sparse-keymap))
                  (fmap (make-sparse-keymap))
                  (r4-l3-sym vmap)
                  (r4-l3-foo-mode t))
             (define-key vmap "v" 'r4-var-cmd)
             (define-key fmap "f" 'r4-fn-cmd)
             (fset 'r4-l3-sym fmap)
             (let ((minor-mode-map-alist (list (cons 'r4-l3-foo-mode 'r4-l3-sym))))
               (list (minor-mode-key-binding "v")
                     (minor-mode-key-binding "f")))))
          (r-l3-prefix-default
           (let* ((m1 (make-sparse-keymap))
                  (m2 (make-sparse-keymap))
                  (p1 (make-sparse-keymap))
                  (p2 (make-sparse-keymap))
                  (r4-l3-m1-mode t)
                  (r4-l3-m2-mode t)
                  (minor-mode-map-alist (list (cons 'r4-l3-m1-mode m1)
                                              (cons 'r4-l3-m2-mode m2))))
             (define-key p1 "a" 'r4-p1-a)
             (define-key p2 "b" 'r4-p2-b)
             (define-key m1 "\C-c" p1)
             (define-key m2 "\C-c" p2)
             (define-key m2 [t] 'r4-def-cmd)
             (list (mapcar #'car (minor-mode-key-binding "\C-c"))
                   (minor-mode-key-binding "z" nil)
                   (minor-mode-key-binding "z" t)))))
      (list r-n5 r-l2 r-l3-override r-l3-autoload r-l3-sym-fn r-l3-prefix-default))))"#;
    let expect = expect_test::expect![[
        r#""OK (([120] nil nil) (([48] [(97 . 122)]) t) nil (nil nil) (nil ((r4-l3-foo-mode . r4-fn-cmd))) ((r4-l3-m1-mode r4-l3-m2-mode) nil ((r4-l3-m2-mode . r4-def-cmd))))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_r5_parity_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
  (defvar r5-loaded-1 0)
  (defvar r5-loaded-2 0)
  (defvar r5-gc-seen nil)
  (defvar r5-gc-int-seen nil)
  (setq r5-loaded-1 0 r5-loaded-2 0 r5-gc-seen nil r5-gc-int-seen nil)
  (let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
         (f1 (expand-file-name "auto-r5-1.el" dir))
         (f2 (expand-file-name "auto-r5-2.el" dir))
         (f-gc (expand-file-name "auto-gc-map-947.el" dir)))
    (with-temp-file f1
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r5-loaded-1 (1+ r5-loaded-1))\n"
              "(fset 'auto-r5-1 (let ((m (make-sparse-keymap))) (define-key m \"x\" 'r5-cmd-1) m))\n"))
    (with-temp-file f2
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r5-loaded-2 (1+ r5-loaded-2))\n"
              "(fset 'auto-r5-2 (let ((m (make-sparse-keymap))) (define-key m [r5-cmd-1] 'r5-cmd-2) m))\n"))
    (with-temp-file f-gc
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(dotimes (_ 200) (cons 1 2))\n"
              "(garbage-collect)\n"
              "(fset 'auto-gc-map-947 (let ((m (make-sparse-keymap))) (define-key m \"a\" 'gc-a) (define-key m \"b\" 'gc-b) m))\n"))
    (autoload 'auto-r5-1 f1 nil nil 'keymap)
    (autoload 'auto-r5-2 f2 nil nil 'keymap)
    (autoload 'auto-gc-map-947 f-gc nil nil 'keymap)
    (let* ((base (make-sparse-keymap))
           (comp (make-composed-keymap (list base 'auto-r5-1)))
           (c1 (where-is-internal 'r5-cmd-1 comp t))
           (c2 (where-is-internal 'r5-cmd-1 comp t))
           (_ (define-key base [remap] 'auto-r5-2))
           (c3 (where-is-internal 'r5-cmd-2 comp t))
           (c4 (where-is-internal 'r5-cmd-2 comp t))
           (r-cached (list c1 c2 c3 c4 r5-loaded-1 r5-loaded-2))
           (r-gc-translate
            (let ((m (make-sparse-keymap))
                  (orig (symbol-function 'key-valid-p)))
              (define-key m "\C-ca" 'gc-tr-cmd)
              (unwind-protect
                  (progn
                    (fset 'key-valid-p
                          (lambda (s)
                            (dotimes (_ 200) (cons 1 2))
                            (garbage-collect)
                            (funcall orig s)))
                    (list (lookup-key m (vector (concat "C-c" " a")))
                          (lookup-key m (vector (concat "not-a-" "valid-key")))))
                (fset 'key-valid-p orig))))
           (r-gc-map-fn
            (progn
              (setq r5-gc-seen nil r5-gc-int-seen nil)
              (map-keymap
               (let ((tag (list 'ok-tag)))
                 (lambda (k v)
                   (dotimes (_ 200) (cons 1 2))
                   (garbage-collect)
                   (push (list k v (car tag)) r5-gc-seen)))
               'auto-gc-map-947)
              (map-keymap-internal
               (let ((tag (list 'int-tag)))
                 (lambda (k v)
                   (dotimes (_ 200) (cons 1 2))
                   (garbage-collect)
                   (push (list k v (car tag)) r5-gc-int-seen)))
               'auto-gc-map-947)
              (list (sort r5-gc-seen (lambda (a b) (< (car a) (car b))))
                    (sort r5-gc-int-seen (lambda (a b) (< (car a) (car b))))))))
      (list r-cached r-gc-translate r-gc-map-fn))))"#;
    let expect = expect_test::expect![[
        r#""OK (([120] [120] [120] [120] 1 1) (gc-tr-cmd nil) (((97 gc-a ok-tag) (98 gc-b ok-tag)) ((97 gc-a int-tag) (98 gc-b int-tag))))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_r6_parity_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
  (defvar r6-loaded-r1a 0)
  (defvar r6-loaded-r1ap 0)
  (defvar r6-loaded-r1al 0)
  (defvar r6-loaded-r1b 0)
  (defvar r6-loaded-r2a 0)
  (defvar r6-loaded-r2b 0)
  (defvar r6-loaded-r2c 0)
  (setq r6-loaded-r1a 0 r6-loaded-r1ap 0 r6-loaded-r1al 0 r6-loaded-r1b 0
        r6-loaded-r2a 0 r6-loaded-r2b 0 r6-loaded-r2c 0)
  (let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
         (f-r1a (expand-file-name "auto-r6-r1a.el" dir))
         (f-r1ap (expand-file-name "auto-r6-r1ap.el" dir))
         (f-r1al (expand-file-name "auto-r6-r1al.el" dir))
         (f-r1b (expand-file-name "auto-r6-r1b.el" dir))
         (f-r2a (expand-file-name "auto-r6-r2a.el" dir))
         (f-r2b (expand-file-name "auto-r6-r2b.el" dir))
         (f-r2c (expand-file-name "auto-r6-r2c.el" dir))
         (f-l4 (expand-file-name "auto-r6-l4.el" dir)))
    (with-temp-file f-r1a
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r1a (1+ r6-loaded-r1a))\n"
              "(fset 'auto-r6-r1a (make-sparse-keymap))\n"))
    (with-temp-file f-r1ap
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r1ap (1+ r6-loaded-r1ap))\n"
              "(fset 'auto-r6-r1ap (make-sparse-keymap))\n"))
    (with-temp-file f-r1al
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r1al (1+ r6-loaded-r1al))\n"
              "(fset 'auto-r6-r1al (make-sparse-keymap))\n"))
    (with-temp-file f-r1b
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r1b (1+ r6-loaded-r1b))\n"
              "(fset 'auto-r6-r1b (let ((m (make-sparse-keymap))) (define-key m [r6-sfoo] 'r6-sbar) m))\n"))
    (with-temp-file f-r2a
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r2a (1+ r6-loaded-r2a))\n"
              "(fset 'auto-r6-r2a (let ((m (make-sparse-keymap))) (define-key m \"y\" 'r6-c2) m))\n"))
    (with-temp-file f-r2b
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r2b (1+ r6-loaded-r2b))\n"
              "(fset 'auto-r6-r2b (let ((m (make-sparse-keymap))) (define-key m \"z\" 'r6-c3) m))\n"))
    (with-temp-file f-r2c
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r6-loaded-r2c (1+ r6-loaded-r2c))\n"
              "(fset 'auto-r6-r2c-target (let ((m (make-sparse-keymap))) (define-key m \"w\" 'r6-c4) m))\n"))
    (with-temp-file f-l4
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(fset 'r6-l4-a nil)\n"
              "(dotimes (_ 200) (cons 1 2))\n"
              "(garbage-collect)\n"
              "(fset 'r6-l4-auto (let ((m (make-sparse-keymap))) (define-key m \"b\" 'r6-l4-cmd-b) m))\n"))
    (autoload 'auto-r6-r1a f-r1a nil nil 'keymap)
    (autoload 'auto-r6-r1ap f-r1ap nil nil 'keymap)
    (autoload 'auto-r6-r1al f-r1al nil nil 'keymap)
    (autoload 'auto-r6-r1b f-r1b nil nil 'keymap)
    (autoload 'r6-l4-auto f-l4 nil nil 'keymap)
    (let* ((base (make-sparse-keymap))
           (_ (define-key base [remap r6-foo] 'r6-bar))
           (r1a (list (command-remapping 'r6-foo nil (make-composed-keymap (list base 'auto-r6-r1a)))
                      r6-loaded-r1a))
           (r1ap (list (command-remapping 'r6-foo nil (make-composed-keymap (list base) 'auto-r6-r1ap))
                       r6-loaded-r1ap))
           (r1al (list (command-remapping 'r6-foo nil (list base (make-composed-keymap (list 'auto-r6-r1al))))
                       r6-loaded-r1al))
           (r1b (let ((m (make-sparse-keymap))
                      (sub (make-sparse-keymap)))
                  (define-key m [remap] (make-composed-keymap (list sub 'auto-r6-r1b)))
                  (list (command-remapping 'r6-sfoo nil m) r6-loaded-r1b)))
           (r2a (let ((b (make-sparse-keymap)))
                  (define-key b "x" 'r6-c1)
                  (fmakunbound 'auto-r6-r2a)
                  (let ((comp (make-composed-keymap (list b 'auto-r6-r2a))))
                    (let ((w1 (where-is-internal 'r6-c1 comp t)))
                      (autoload 'auto-r6-r2a f-r2a nil nil 'keymap)
                      (list w1 (where-is-internal 'r6-c2 comp t) r6-loaded-r2a)))))
           (r2b (let ((b (make-sparse-keymap)))
                  (define-key b "x" 'r6-c1)
                  (fmakunbound 'auto-r6-r2b)
                  (let ((comp (make-composed-keymap (list b 'auto-r6-r2b))))
                    (let ((w1 (where-is-internal 'r6-c1 comp t)))
                      (fset 'auto-r6-r2b (list 'autoload f-r2b nil nil 'keymap))
                      (list w1 (where-is-internal 'r6-c3 comp t) r6-loaded-r2b)))))
           (r2c (let ((b (make-sparse-keymap)))
                  (define-key b "x" 'r6-c1)
                  (autoload 'auto-r6-r2c-target f-r2c nil nil 'keymap)
                  (fmakunbound 'auto-r6-r2c-alias)
                  (let ((comp (make-composed-keymap (list b 'auto-r6-r2c-alias))))
                    (let ((w1 (where-is-internal 'r6-c1 comp t)))
                      (defalias 'auto-r6-r2c-alias 'auto-r6-r2c-target)
                      (list w1 (where-is-internal 'r6-c4 comp t) r6-loaded-r2c)))))
           (r-l4 (progn
                   (fset 'r6-l4-a (let ((m (make-sparse-keymap))) (define-key m "a" 'r6-l4-cmd-a) m))
                   (lookup-key (list 'r6-l4-a 'r6-l4-auto) "a"))))
      (list r1a r1ap r1al r1b r2a r2b r2c r-l4))))"#;
    let expect = expect_test::expect![[
        r#""OK ((r6-bar 1) (r6-bar 1) (r6-bar 1) (r6-sbar 1) ([120] [121] 1) ([120] [122] 1) ([120] [119] 1) r6-l4-cmd-a)""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_composed_keymap_r7_parity_947() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Covers r6 review follow-ups (GH947-r6-REVIEW-42669ae322.md):
    // - F1: `fset` installing a *loaded* keymap containing an unloaded autoload
    //   member (direct and via an alias chain) invalidates the cached where-is
    //   `has_unloaded_autoload_member` flag.
    // - Negative no-over-load row: `(make-composed-keymap (list b1 b2))` where
    //   `b1` remaps `r7-neg-foo -> r7-neg-bar` and `b2` holds `(remap . r7-neg-auto)`
    //   must load 0 files, matching GNU `access_keymap_1`.
    // - Inline submap after Found: an unloaded autoload inside an inline submap
    //   later in the same keymap spine (both composed sibling and direct tail)
    //   is still loaded after a `[remap CMD]` hit.
    let form = r#"(progn
  (defvar r7-loaded-f1 0)
  (defvar r7-loaded-f1a 0)
  (defvar r7-loaded-neg 0)
  (defvar r7-loaded-inl 0)
  (defvar r7-loaded-inl2 0)
  (setq r7-loaded-f1 0 r7-loaded-f1a 0 r7-loaded-neg 0 r7-loaded-inl 0 r7-loaded-inl2 0)
  (let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
         (f-f1 (expand-file-name "auto-r7-f1.el" dir))
         (f-f1a (expand-file-name "auto-r7-f1a.el" dir))
         (f-neg (expand-file-name "auto-r7-neg.el" dir))
         (f-inl (expand-file-name "auto-r7-inl.el" dir))
         (f-inl2 (expand-file-name "auto-r7-inl2.el" dir)))
    (with-temp-file f-f1
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r7-loaded-f1 (1+ r7-loaded-f1))\n"
              "(fset 'r7-auto (let ((m (make-sparse-keymap))) (define-key m \"y\" 'r7-cmd2) m))\n"))
    (with-temp-file f-f1a
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r7-loaded-f1a (1+ r7-loaded-f1a))\n"
              "(fset 'r7-auto-a (let ((m (make-sparse-keymap))) (define-key m \"z\" 'r7-cmd3) m))\n"))
    (with-temp-file f-neg
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r7-loaded-neg (1+ r7-loaded-neg))\n"
              "(fset 'r7-neg-auto (make-sparse-keymap))\n"))
    (with-temp-file f-inl
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r7-loaded-inl (1+ r7-loaded-inl))\n"
              "(fset 'r7-inl-auto (make-sparse-keymap))\n"))
    (with-temp-file f-inl2
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq r7-loaded-inl2 (1+ r7-loaded-inl2))\n"
              "(fset 'r7-inl-auto2 (make-sparse-keymap))\n"))
    (autoload 'r7-auto f-f1 nil nil 'keymap)
    (autoload 'r7-auto-a f-f1a nil nil 'keymap)
    (autoload 'r7-neg-auto f-neg nil nil 'keymap)
    (autoload 'r7-inl-auto f-inl nil nil 'keymap)
    (autoload 'r7-inl-auto2 f-inl2 nil nil 'keymap)
    (let* ((r-f1
            (let ((b (make-sparse-keymap)))
              (define-key b "x" 'r7-cmd1)
              (fset 'r7-m (make-sparse-keymap))
              (let* ((comp (make-composed-keymap (list b 'r7-m)))
                     (w1 (where-is-internal 'r7-cmd1 comp t)))
                (fset 'r7-m (make-composed-keymap (list 'r7-auto)))
                (list w1 (where-is-internal 'r7-cmd2 comp t) r7-loaded-f1))))
           (r-f1a
            (let ((b (make-sparse-keymap)))
              (define-key b "x" 'r7-cmd1)
              (fset 'r7-m-target (make-sparse-keymap))
              (defalias 'r7-m-alias 'r7-m-target)
              (let* ((comp (make-composed-keymap (list b 'r7-m-alias)))
                     (w1 (where-is-internal 'r7-cmd1 comp t)))
                (fset 'r7-m-target (make-composed-keymap (list 'r7-auto-a)))
                (list w1 (where-is-internal 'r7-cmd3 comp t) r7-loaded-f1a))))
           (r-neg
            (let ((b1 (make-sparse-keymap))
                  (b2 (make-sparse-keymap)))
              (define-key b1 [remap r7-neg-foo] 'r7-neg-bar)
              (define-key b2 [remap] 'r7-neg-auto)
              (let ((comp (make-composed-keymap (list b1 b2))))
                (list (command-remapping 'r7-neg-foo nil comp) r7-loaded-neg))))
           (r-inl
            (let ((b (make-sparse-keymap))
                  (sub (make-composed-keymap (list 'r7-inl-auto))))
              (define-key b [remap r7-inl-foo] 'r7-inl-bar)
              (let ((comp (make-composed-keymap (list b sub))))
                (list (command-remapping 'r7-inl-foo nil comp) r7-loaded-inl))))
           (r-inl2
            (let ((m (make-sparse-keymap)))
              (define-key m [remap r7-inl2-foo] 'r7-inl2-bar)
              (nconc m (list (make-composed-keymap (list 'r7-inl-auto2))))
              (list (command-remapping 'r7-inl2-foo nil m) r7-loaded-inl2))))
      (list r-f1 r-f1a r-neg r-inl r-inl2))))"#;
    let expect = expect_test::expect![[
        r#""OK (([120] [121] 1) ([120] [122] 1) (r7-neg-bar 0) (r7-inl-bar 1) (r7-inl2-bar 1))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_lookup_key_inherited_t_default_precedence() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
  (defvar km-t-auto-loads 0)
  (let* ((dir (getenv "NEOVM_ORACLE_TEST_TMPDIR"))
         (file (expand-file-name "auto-t-parent.el" dir))
         (parent (make-sparse-keymap))
         (child (make-sparse-keymap))
         (child-nil-t (make-sparse-keymap))
         (parent-nil-a (make-sparse-keymap))
         (child-over-nil-a (make-sparse-keymap))
         (other (make-sparse-keymap))
         (filter-calls 0)
         (child-filter-t (make-sparse-keymap)))
    (with-temp-file file
      (insert ";;; -*- lexical-binding: t; -*-\n"
              "(setq km-t-auto-loads (1+ km-t-auto-loads))\n"
              "(fset 'km-t-auto-parent (let ((m (make-sparse-keymap))) (define-key m \"a\" 'auto-parent-a) m))\n"))
    (define-key parent "a" 'parent-a)
    (define-key parent [t] 'parent-default)
    (set-keymap-parent child parent)
    (define-key child [t] 'child-default)
    (set-keymap-parent child-nil-t parent)
    (define-key child-nil-t [t] nil)
    (define-key parent-nil-a "a" nil)
    (define-key parent-nil-a [t] 'parent-default)
    (set-keymap-parent child-over-nil-a parent-nil-a)
    (define-key child-over-nil-a [t] 'child-default)
    (define-key other "z" 'other-z)
    (set-keymap-parent child-filter-t parent)
    (define-key child-filter-t [t]
      `(menu-item "def" default-cmd :filter ,(lambda (cmd) (setq filter-calls (1+ filter-calls)) cmd)))
    ;; Autoloaded dotted-tail parent: lookup "a" finds parent binding after autoload.
    (setq km-t-auto-loads 0)
    (fmakunbound 'km-t-auto-parent)
    (autoload 'km-t-auto-parent file nil nil 'keymap)
    (let* ((auto-child (cons 'keymap (cons (cons t 'child-default) 'km-t-auto-parent)))
           (r-auto-a (lookup-key auto-child "a" t))
           (loads-after-a km-t-auto-loads)
           (r-auto-z (lookup-key auto-child "z" t)))
      ;; Fresh autoloaded dotted-tail parent: lookup unbound "z" still autoloads tail
      ;; before falling back to child's [t] default.
      (setq km-t-auto-loads 0)
      (fmakunbound 'km-t-auto-parent)
      (autoload 'km-t-auto-parent file nil nil 'keymap)
      (let* ((auto-child2 (cons 'keymap (cons (cons t 'child-default) 'km-t-auto-parent)))
             (r-auto2-z (lookup-key auto-child2 "z" t))
             (loads-after-z km-t-auto-loads)
             (r-filter-a (lookup-key child-filter-t "a" t))
             (fc-after-a filter-calls)
             (r-filter-z (lookup-key child-filter-t "z" t))
             (fc-after-z filter-calls)
             (comp (make-composed-keymap (list child other)))
             ;; Meta/ESC + [t]: child [t] + parent M-x
             (p-meta (make-sparse-keymap))
             (c-meta (make-sparse-keymap))
             ;; Meta/ESC + [t]: child ESC map [t] + parent ESC x
             (p-esc (make-sparse-keymap))
             (c-esc (make-sparse-keymap))
             ;; Parents three deep with [t] in the middle
             (gp3 (make-sparse-keymap))
             (p3 (make-sparse-keymap))
             (c3 (make-sparse-keymap))
             ;; make-keymap (char-table) child with [t]
             (p-ct (make-sparse-keymap))
             (c-ct (make-keymap))
             ;; (keymap (t . outer) SUB-with-[t])
             (sub-t (make-sparse-keymap))
             (outer-t nil)
             ;; Prefix-merge passes updated cur_t_ok into parent lookup (keymap.c:398-412)
             (ck (make-sparse-keymap))
             (pk (make-sparse-keymap))
             (p-pm (make-sparse-keymap))
             (c-pm (make-sparse-keymap))
             (c2-pm (make-sparse-keymap))
             ;; key-binding (accept-default) and read-key-sequence dispatch over parent prefix
             (p-kb (make-sparse-keymap))
             (c-kb (make-sparse-keymap)))
        (define-key p-meta [?\M-x] 'parent-meta-x)
        (set-keymap-parent c-meta p-meta)
        (define-key c-meta [t] 'child-meta-default)
        (define-key p-esc "\ex" 'parent-esc-x)
        (set-keymap-parent c-esc p-esc)
        (define-key c-esc [27 t] 'child-esc-default)
        (define-key gp3 "a" 'gp-a)
        (set-keymap-parent p3 gp3)
        (define-key p3 [t] 'mid-default)
        (set-keymap-parent c3 p3)
        (define-key c3 "c" 'c3-c)
        (define-key p-ct "a" 'p-ct-a)
        (set-keymap-parent c-ct p-ct)
        (define-key c-ct [t] 'ct-default)
        (define-key sub-t "a" 'sub-a)
        (define-key sub-t [t] 'sub-default)
        (setq outer-t (list 'keymap (cons t 'outer-default) sub-t))
        (define-key ck "c" 'ck-c)
        (define-key pk "b" 'pk-b)
        (define-key p-pm [t] pk)
        (set-keymap-parent c-pm p-pm)
        (define-key c-pm [t] 'c-def)
        (define-key c-pm "a" ck)
        (set-keymap-parent c2-pm p-pm)
        (define-key c2-pm "a" ck)
        (define-key p-kb "a" 'parent-a)
        (define-key p-kb "\C-ca" 'parent-cc-a)
        (set-keymap-parent c-kb p-kb)
        (define-key c-kb [t] 'child-default)
        (list
         (list (lookup-key child "a" t) (lookup-key child "z" t))
         (list (lookup-key child-nil-t "a" t) (lookup-key child-nil-t "z" t))
         (list (lookup-key child-over-nil-a "a" t) (lookup-key child-over-nil-a "z" t))
         (list r-auto-a loads-after-a r-auto-z)
         (list r-auto2-z loads-after-z)
         (list r-filter-a fc-after-a r-filter-z fc-after-z)
         (list (lookup-key comp "a" t) (lookup-key comp "z" t))
         (list (lookup-key c-meta [?\M-x] t) (lookup-key c-meta [?\M-z] t) (lookup-key c-meta "z" t))
         (list (lookup-key c-esc [?\M-x] t) (lookup-key c-esc "\ex" t) (lookup-key c-esc "\ez" t))
         (list (lookup-key c3 "a" t) (lookup-key c3 "b" t) (lookup-key c3 "c" t))
         (list (lookup-key c-ct "a" t) (lookup-key c-ct "z" t))
         (list (lookup-key outer-t "a" t) (lookup-key outer-t "z" t))
         (list (lookup-key c-pm "ab" t) (lookup-key c-pm "ac" t)
               (lookup-key c2-pm "ab" t) (lookup-key c2-pm "ac" t))
         (with-temp-buffer
           (use-local-map c-kb)
           (list (key-binding "a")
                 (key-binding "a" t)
                 (key-binding "z")
                 (key-binding "z" t)
                 (key-binding "\C-ca")
                 (key-binding "\C-ca" t)
                 (key-binding "\C-cz" t)
                 (let ((unread-command-events (list ?\C-c ?a)))
                   (key-description (read-key-sequence nil)))
                 (let ((unread-command-events (list ?z)))
                   (key-description (read-key-sequence nil))))))))))"#;
    let expect = expect_test::expect![[
        r#""OK ((parent-a child-default) (parent-a nil) (nil child-default) (auto-parent-a 1 child-default) (child-default 1) (parent-a 0 default-cmd 1) (parent-a child-default) (parent-meta-x nil child-meta-default) (child-esc-default child-esc-default child-esc-default) (gp-a mid-default c3-c) (p-ct-a ct-default) (sub-a outer-default) (nil ck-c pk-b ck-c) (parent-a parent-a self-insert-command child-default parent-cc-a parent-cc-a nil \"C-c a\" \"z\"))""#
    ]];
    crate::common::assert_oracle_parity_with_shared_tempdir_expect(form, expect);
}

#[test]
fn oracle_prop_buffer_local_overriding_local_map_and_meta_prefix_1161() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    let form = r#"(progn
  (defvar repro-1161-shadow-mode t)
  (defvar repro-1161-fired nil)
  (fset 'repro-1161-shadow (lambda () (interactive) (setq repro-1161-fired 'shadow)))
  (fset 'repro-1161-jump (lambda () (interactive) (setq repro-1161-fired 'jump)))
  (fset 'repro-1161-let (lambda () (interactive) (setq repro-1161-fired 'let)))
  (fset 'repro-1161-term (lambda () (interactive) (setq repro-1161-fired 'term)))
  (unwind-protect
      (let* ((minor-map (make-sparse-keymap))
             (local-map (make-sparse-keymap))
             (override (make-sparse-keymap))
             (let-map (make-sparse-keymap))
             (term-map (make-sparse-keymap))
             (global-override (make-sparse-keymap))
             (sym-map (make-sparse-keymap))
             (minor-mode-map-alist (list (cons 'repro-1161-shadow-mode minor-map)))
             (buf1 (generate-new-buffer " *repro-1161-1*"))
             (buf2 (generate-new-buffer " *repro-1161-2*"))
             (buf3 (generate-new-buffer " *repro-1161-3*")))
        (define-key minor-map (kbd "M-1") 'repro-1161-shadow)
        (define-key local-map (kbd "M-1") 'repro-1161-shadow)
        (define-key override (kbd "M-1") 'repro-1161-jump)
        (set-keymap-parent override local-map)
        (define-key let-map (kbd "M-1") 'repro-1161-let)
        (define-key term-map (kbd "M-1") 'repro-1161-term)
        (define-key global-override (kbd "M-1") 'repro-1161-let)
        (define-key sym-map "a" 'repro-1161-jump)
        (fset 'repro-1161-sym-map sym-map)
        (unwind-protect
            (save-window-excursion
              (set-window-buffer (selected-window) buf1)
              (with-current-buffer buf1
                (insert "hello")
                (use-local-map local-map)
                (setq-local overriding-local-map override)
                (let* ((kb-local (key-binding (kbd "M-1")))
                       (_ (progn (setq repro-1161-fired nil) (execute-kbd-macro (kbd "M-1"))))
                       (exec-local repro-1161-fired)
                       (active-t (mapcar (lambda (m) (lookup-key m (kbd "M-1")))
                                         (current-active-maps t)))
                       (active-nil (mapcar (lambda (m) (lookup-key m (kbd "M-1")))
                                           (current-active-maps nil)))
                       (kb-let (let ((overriding-local-map let-map))
                                 (key-binding (kbd "M-1"))))
                       (kb-let-nil (let ((overriding-local-map nil))
                                     (key-binding (kbd "M-1"))))
                       (kb-after-let (key-binding (kbd "M-1")))
                       (kb-term (let ((overriding-terminal-local-map term-map))
                                  (key-binding (kbd "M-1"))))
                       (pos-out-of-range-len (length (current-active-maps t 9999)))
                       (from-buf2
                        (with-current-buffer buf2
                          (use-local-map local-map)
                          (let ((posn (list (selected-window) 1 '(0 . 0) 0)))
                            (list (key-binding (kbd "M-1"))
                                  (key-binding (kbd "M-1") nil nil (selected-window))
                                  (key-binding (kbd "M-1") nil nil posn)
                                  (mapcar (lambda (m) (lookup-key m (kbd "M-1")))
                                          (current-active-maps t (selected-window)))))))
                       (from-buf1-to-buf2
                        (progn
                          (set-window-buffer (selected-window) buf2)
                          (key-binding (kbd "M-1") nil nil (selected-window))))
                       (local-nil-suppresses-global
                        (with-current-buffer buf2
                          (let ((overriding-local-map global-override))
                            (list (key-binding (kbd "M-1"))
                                  (with-current-buffer buf3
                                    (use-local-map local-map)
                                    (setq-local overriding-local-map nil)
                                    (key-binding (kbd "M-1")))))))
                       (raw-values
                        (list (let ((overriding-local-map 'not-a-keymap))
                                (list (car (current-active-maps t))
                                      (length (current-active-maps t))
                                      (key-binding "a")))
                              (let ((overriding-local-map 'repro-1161-sym-map))
                                (list (car (current-active-maps t))
                                      (key-binding "a")))
                              (let ((overriding-terminal-local-map 'not-a-keymap))
                                (list (car (current-active-maps t))
                                      (key-binding "a")))))
                       (local-meta
                        (with-temp-buffer
                          (let ((m (make-sparse-keymap))
                                (sub (make-sparse-keymap)))
                            (define-key sub "z" 'repro-1161-jump)
                            (define-key m [?\C-x ?a] 'repro-1161-jump)
                            (define-key m [?\C-x ?b] sub)
                            (use-local-map m)
                            (setq-local meta-prefix-char ?\C-x)
                            (let ((m2 (make-sparse-keymap)))
                              (define-key m2 [?\M-q] 'repro-1161-let)
                              (list (key-binding [?\M-a])
                                    (lookup-key m2 [?\C-x ?q])
                                    (mapcar #'car (accessible-keymaps m)))))))
                       (short-posn-slot5
                        (let ((prop-map (make-sparse-keymap))
                              (b-posn (generate-new-buffer " *repro-1161-posn*")))
                          (define-key prop-map "a" 'repro-1161-jump)
                          (define-key local-map "a" 'repro-1161-shadow)
                          (unwind-protect
                              (save-window-excursion
                                (set-window-buffer (selected-window) b-posn)
                                (with-current-buffer b-posn
                                  (insert "xy")
                                  (put-text-property 1 2 'local-map prop-map)
                                  (use-local-map local-map)
                                  (goto-char 2)
                                  (list (key-binding "a" nil nil (list (selected-window) 1 '(0 . 0) 0))
                                        (key-binding "a" nil nil (list (selected-window) 1 '(0 . 0) 0 nil nil))
                                        (key-binding "a" nil nil (list (selected-window) 1 '(0 . 0) 0 nil 1)))))
                            (kill-buffer b-posn)))))
                  (list kb-local exec-local active-t active-nil
                        kb-let kb-let-nil kb-after-let kb-term
                        pos-out-of-range-len
                        from-buf2 from-buf1-to-buf2
                        local-nil-suppresses-global
                        raw-values
                        local-meta
                        short-posn-slot5))))
          (kill-buffer buf1)
          (kill-buffer buf2)
          (kill-buffer buf3)
          (fmakunbound 'repro-1161-sym-map)))
    (fmakunbound 'repro-1161-shadow)
    (fmakunbound 'repro-1161-jump)
    (fmakunbound 'repro-1161-let)
    (fmakunbound 'repro-1161-term)))"#;
    let expect = expect_test::expect![[
        r#""OK (repro-1161-jump jump (repro-1161-jump digit-argument) (repro-1161-shadow repro-1161-shadow digit-argument) repro-1161-let repro-1161-shadow repro-1161-jump repro-1161-term 2 (repro-1161-shadow repro-1161-jump repro-1161-jump (repro-1161-jump digit-argument)) repro-1161-shadow (repro-1161-let repro-1161-shadow) ((not-a-keymap 2 self-insert-command) (repro-1161-sym-map repro-1161-jump) (not-a-keymap self-insert-command)) (repro-1161-jump repro-1161-let ([] [24] [134217826])) (repro-1161-shadow repro-1161-shadow repro-1161-jump))""#
    ]];
    crate::common::assert_oracle_parity_expect(form, expect);
}
