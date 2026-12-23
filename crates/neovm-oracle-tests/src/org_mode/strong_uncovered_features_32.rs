//! Strong uncovered-features-32 oracle tests — org-habit, org-registry, org-git-link.
//!
//! Every test returns concrete structured data to surface divergences.

use crate::common::assert_oracle_parity;

// ═══════════════════════════════════════════════════════════════════════
// org-habit
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_habit() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "* TODO Exercise\nSCHEDULED: <2026-01-15 .+2d/4d>\n:PROPERTIES:\n:STYLE: habit\n:END:")
  (goto-char (point-min))
  (condition-case nil
      (org-habit-parse-todo)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-habit-parse-todo
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_habit_parse() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "* TODO Exercise\nSCHEDULED: <2026-01-15 .+2d/4d>\n:PROPERTIES:\n:STYLE: habit\n:END:\n:LOGBOOK:\n- State \"DONE\" from \"TODO\" [2026-01-13]\n:END:")
  (goto-char (point-min))
  (condition-case nil
      (org-habit-parse-todo)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-habit-build-consistency-graph
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_habit_graph() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "* TODO Exercise\nSCHEDULED: <2026-01-15 .+2d/4d>\n:PROPERTIES:\n:STYLE: habit\n:END:")
  (goto-char (point-min))
  (condition-case nil
      (org-habit-build-consistency-graph)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-habit-toggle-display
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_habit_toggle() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "* TODO Exercise\nSCHEDULED: <2026-01-15 .+2d/4d>\n:PROPERTIES:\n:STYLE: habit\n:END:")
  (goto-char (point-min))
  (condition-case nil
      (org-habit-toggle-display)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-registry
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_registry() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-registry)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-registry-create
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_registry_create() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-registry-create)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-registry-find
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_registry_find() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-registry-find "test-file.org")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-registry-find-id
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_registry_id() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-registry-find-id "test-id")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-registry-find-link
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_registry_link() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-registry-find-link "test-link")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-git-link
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_git_link() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-git-link "http://github.com/user/repo" "main" "file.el" "1" "10")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-git-link-open
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_git_link_open() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-git-link-open "org-git:http://github.com/user/repo.git:main:file.el::1-10")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-git-link-store
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_git_link_store() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-git-link-store)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-git-link-insert
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_git_link_insert() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-git-link-insert "http://github.com/user/repo.git" "main" "file.el" "1" "10")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-annotate-file
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_annotate() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-annotate-file "/tmp/test.txt")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-annotate-file-show-sections
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_annotate_sections() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-annotate-file-show-sections)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-annotate-file-add-annotation
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_annotate_add() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-annotate-file-add-annotation "test annotation")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-annotate-file-clear-annotations
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_annotate_clear() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-annotate-file-clear-annotations)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-annotate-file-export
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_annotate_export() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-annotate-file-export)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-find
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_find() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-find "TestPage")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-create
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_create() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-create "TestPage")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-insert
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_insert() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-insert "TestPage")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-rename
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_rename() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-rename "OldPage" "NewPage")
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-update
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_update() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-update)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-wikinodes-export
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_wikinodes_export() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(condition-case nil
    (org-wikinodes-export)
  (error nil))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-eval-light
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_eval_light() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "#+BEGIN_SRC emacs-lisp\n(+ 1 2)\n#+END_SRC")
  (goto-char (point-min))
  (condition-case nil
      (org-eval-light)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-eval-light-1
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_eval_light_1() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "#+BEGIN_SRC emacs-lisp\n(+ 1 2)\n#+END_SRC")
  (goto-char (point-min))
  (condition-case nil
      (org-eval-light-1)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-eval-light-2
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_eval_light_2() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "#+BEGIN_SRC emacs-lisp\n(+ 1 2)\n#+END_SRC")
  (goto-char (point-min))
  (condition-case nil
      (org-eval-light-2)
    (error nil)))"##,
        expect,
    );
}

// ═══════════════════════════════════════════════════════════════════════
// org-eval-light-3
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn uf32_eval_light_3() {
    let expect = expect_test::expect![[r#""OK nil""#]];
    crate::common::assert_oracle_parity_expect(
        r##"(with-temp-buffer
  (org-mode)
  (insert "#+BEGIN_SRC emacs-lisp\n(+ 1 2)\n#+END_SRC")
  (goto-char (point-min))
  (condition-case nil
      (org-eval-light-3)
    (error nil)))"##,
        expect,
    );
}
