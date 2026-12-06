//! Review regressions for translated file insertion, callbacks, targets and undo.
//! Pinned GNU a360712c9d27; all cases were observed RED on frozen Neo656.
use crate::common::assert_oracle_parity_expect;
use expect_test::expect;

#[test]
fn emacs_mule_translation_file_open_uses_live_buffer_annotation_coordinates() {
    assert_oracle_parity_expect(
        r###"(progn
(defun neomacs-mule-r2-file-props (text)
  (let ((position 0) runs)
    (while (< position (length text))
      (let ((next (next-property-change position text (length text)))
            (plist (text-properties-at position text)))
        (when plist (push (list position next plist) runs))
        (setq position next)))
    (nreverse runs)))
(defun neomacs-mule-r2-open-at-point (file suffix)
  (with-temp-buffer
    (set-buffer-multibyte t)
    (insert "PRE" suffix)
    (goto-char 4)
    (let* ((result (condition-case err
                       (list 'file (nth 1 (insert-file-contents file)))
                     (error (list 'error err))))
           (text (buffer-substring (point-min) (point-max))))
      (list suffix result (string-to-list text)
            (neomacs-mule-r2-file-props text) (point)))))
(let* ((file (make-temp-file "neomacs-mule-r2-file-open-"))
       (table (make-char-table 'translation-table))
       (enable-character-translation t)
       (coding-system-for-read 'emacs-mule-unix)
       (standard-translation-table-for-decode table))
  (aset table ?a '(([?a ?b] . ?Z)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string ?a ?b #x81 #xe9) nil file nil 'silent))
        (list (list 'physical-file-bytes (nth 7 (file-attributes file)))
              (neomacs-mule-r2-open-at-point file "SUFFIX")
              (neomacs-mule-r2-open-at-point file "")))
    (delete-file file))))"###,
        expect![[
            r###""OK ((physical-file-bytes 4) (\"SUFFIX\" (file 2) (80 82 69 90 233 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) 4) (\"\" (error (args-out-of-range 6 7)) (80 82 69 90 233) nil 4))""###
        ]],
    );
}

const HOOK_UNDO_R2_HELPERS: &str = r###"(defun dispfix-r2-props (s)
  (let ((i 0) (len (length s)) (res nil))
    (while (< i len)
      (let ((next (or (next-property-change i s) len))
            (plist (text-properties-at i s)))
        (when plist (push (list i next plist) res))
        (setq i next)))
    (nreverse res)))
(defun dispfix-r2-table ()
  (let ((tbl (make-char-table 'translation-table)))
    (aset tbl ?a '(([?a] . [?P ?Q]))) tbl))
(defun dispfix-r2-after-change-end (beg end oldlen)
  (put-text-property beg end 'face 'bold)
  (save-excursion (goto-char end) (insert "!")))
(defun dispfix-r2-after-change-start (beg end oldlen)
  (put-text-property beg end 'face 'bold)
  (save-excursion (goto-char beg) (insert "!")))
(defun dispfix-r2-hook-case (region at-start)
  (with-temp-buffer
    (insert "PRE")
    (let* ((from (point))
           (source (concat (unibyte-string #xff) "abc"))
           (enable-character-translation t)
           (standard-translation-table-for-decode (dispfix-r2-table)))
      (when region (insert source))
      (let ((to (point)))
        (insert "SUF")
        (goto-char from)
        (add-hook 'after-change-functions (if at-start #'dispfix-r2-after-change-start #'dispfix-r2-after-change-end) nil t)
        (let ((result (if region
                          (decode-coding-region from to 'emacs-mule-unix)
                        (decode-coding-string source 'emacs-mule-unix nil (current-buffer)))))
          (let ((text (buffer-string)))
            (list (if region 'region 'buffer) result (point)
                  (string-to-list text) (dispfix-r2-props text))))))))
(defun dispfix-r2-undo (entries)
  (mapcar (lambda (entry)
            (if (and (consp entry) (eq (car entry) t))
                '(t . TIME) entry))
          entries))
(defun dispfix-r2-undo-case ()
  (with-temp-buffer
    (insert "OLD")
    (set-buffer-modified-p nil)
    (buffer-enable-undo)
    (setq buffer-undo-list nil)
    (goto-char 4)
    (undo-boundary)
    (goto-char 1)
    (let* ((enable-character-translation t)
           (standard-translation-table-for-decode (dispfix-r2-table))
           (result (decode-coding-string (concat (unibyte-string #xff) "abc")
                                         'emacs-mule-unix nil (current-buffer))))
      (list 'undo result (point) (string-to-list (buffer-string))
            (dispfix-r2-undo buffer-undo-list)))))
"###;

#[test]
fn emacs_mule_translation_region_after_change_properties_and_end_insert_survive() {
    let form = format!("(progn\n{HOOK_UNDO_R2_HELPERS}\n(dispfix-r2-hook-case t nil)\n)");
    assert_oracle_parity_expect(
        &form,
        expect![[
            r###""OK (region 5 4 (80 82 69 4194303 80 81 98 99 33 83 85 70) ((3 8 (face bold))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_buffer_after_change_properties_and_end_insert_survive() {
    let form = format!("(progn\n{HOOK_UNDO_R2_HELPERS}\n(dispfix-r2-hook-case nil nil)\n)");
    assert_oracle_parity_expect(
        &form,
        expect![[
            r###""OK (buffer 5 4 (80 82 69 4194303 80 81 98 99 33 83 85 70) ((3 8 (face bold))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_region_after_change_interior_edit_survives() {
    let form = format!("(progn\n{HOOK_UNDO_R2_HELPERS}\n(dispfix-r2-hook-case t t)\n)");
    assert_oracle_parity_expect(
        &form,
        expect![[
            r###""OK (region 5 4 (80 82 69 33 4194303 80 81 98 99 83 85 70) ((4 9 (face bold))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_buffer_after_change_interior_edit_survives() {
    let form = format!("(progn\n{HOOK_UNDO_R2_HELPERS}\n(dispfix-r2-hook-case nil t)\n)");
    assert_oracle_parity_expect(
        &form,
        expect![[
            r###""OK (buffer 5 4 (80 82 69 33 4194303 80 81 98 99 83 85 70) ((4 9 (face bold))))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_buffer_undo_boundary_does_not_add_point() {
    let form = format!("(progn\n{HOOK_UNDO_R2_HELPERS}\n(dispfix-r2-undo-case)\n)");
    assert_oracle_parity_expect(
        &form,
        expect![[r###""OK (undo 5 1 (4194303 80 81 98 99 79 76 68) ((1 . 6) (t . TIME)))""###]],
    );
}

#[test]
fn emacs_mule_translation_non_character_targets_keep_matched_consumption() {
    assert_oracle_parity_expect(
        r###"(mapcar
  (lambda (target)
    (let ((table (make-char-table 'translation-table)))
      (aset table ?a (list (cons [?a ?b] target)))
      (let ((standard-translation-table-for-decode table)
            (enable-character-translation t))
        (list target
              (string-to-list
               (decode-coding-string (concat (unibyte-string #xff) "abcd")
                                     'emacs-mule-unix))
              (string-to-list
               (decode-coding-string (concat (unibyte-string #xc3 #xa9) "abcd")
                                     'utf-8-unix))))))
  '("Q" non-character-target t (?X ?Y)))"###,
        expect![[
            r###""OK ((\"Q\" (4194303 97 99 100) (233 97 99 100)) (non-character-target (4194303 97 99 100) (233 97 99 100)) (t (4194303 97 99 100) (233 97 99 100)) ((88 89) (4194303 97 99 100) (233 97 99 100)))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_preparation_observes_binding_and_source_changes() {
    crate::common::assert_oracle_parity_expect(
        r###"(progn
(defvar neomacs-mule-r2-next-table nil)
(defvar neomacs-mule-r2-before-called nil)
(defun neomacs-mule-r2-before-table (_beg _end)
  (setq neomacs-mule-r2-before-called t
        standard-translation-table-for-decode neomacs-mule-r2-next-table))
(defun neomacs-mule-r2-before-source (beg _end)
  (setq neomacs-mule-r2-before-called t)
  (let ((inhibit-modification-hooks t))
    (subst-char-in-region beg (1+ beg) ?a ?c)))
(defun neomacs-mule-r2-prep-props (text)
  (let ((position 0) runs)
    (while (< position (length text))
      (let ((next (next-property-change position text (length text)))
            (plist (text-properties-at position text)))
        (when plist (push (list position next plist) runs))
        (setq position next)))
    (nreverse runs)))
(let ((enable-character-translation t))
  (list
   (with-temp-buffer
     (insert "PRE" "SUFFIX")
     (goto-char 4)
     (let* ((neomacs-mule-r2-next-table (make-char-table 'translation-table))
            (neomacs-mule-r2-before-called nil)
            (standard-translation-table-for-decode nil))
       (aset neomacs-mule-r2-next-table ?a ?Z)
       (add-hook 'before-change-functions #'neomacs-mule-r2-before-table nil t)
       (let* ((result (decode-coding-string
                       (concat "a" (unibyte-string #x81 #xe9) "---")
                       'emacs-mule-unix nil (current-buffer)))
              (text (buffer-substring (point-min) (point-max))))
         (list 'binding-after-prepare result neomacs-mule-r2-before-called
               (eq standard-translation-table-for-decode neomacs-mule-r2-next-table)
               (string-to-list text) (neomacs-mule-r2-prep-props text) (point)))))
   (with-temp-buffer
     (insert "PRE")
     (let ((from (point)))
       (insert "a" (unibyte-string #x81 #xe9) "---")
       (let ((to (point)))
         (insert "SUFFIX")
         (let ((standard-translation-table-for-decode (make-char-table 'translation-table))
               (neomacs-mule-r2-before-called nil))
           (aset standard-translation-table-for-decode ?a ?Z)
           (add-hook 'before-change-functions #'neomacs-mule-r2-before-source nil t)
           (let* ((result (decode-coding-region from to 'emacs-mule-unix))
                  (text (buffer-substring (point-min) (point-max))))
             (list 'source-after-prepare result neomacs-mule-r2-before-called
                   (string-to-list text) (neomacs-mule-r2-prep-props text) (point))))))))))"###,
        expect_test::expect![[
            r###""OK ((binding-after-prepare 5 t t (80 82 69 90 233 45 45 45 83 85 70 70 73 88) ((4 5 (charset latin-iso8859-1))) 4) (source-after-prepare 5 t (80 82 69 99 233 45 45 45 83 85 70 70 73 88) ((4 5 (charset latin-iso8859-1))) 15))""###
        ]],
    );
}

#[test]
fn emacs_mule_translation_file_post_read_precedes_after_change_and_keeps_point() {
    crate::common::assert_oracle_parity_expect(
        r###"(progn
(defvar neomacs-mule-r2-file-events nil)
(defun neomacs-mule-r2-file-after (beg end oldlen)
  (push (list 'after beg end oldlen) neomacs-mule-r2-file-events))
(defun neomacs-mule-r2-file-post (len)
  (push (list 'post len (point)) neomacs-mule-r2-file-events)
  (let ((inhibit-modification-hooks t)) (insert "H"))
  len)
(defun neomacs-mule-r2-file-props (text)
  (let ((position 0) runs)
    (while (< position (length text))
      (let ((next (next-property-change position text (length text)))
            (plist (text-properties-at position text)))
        (when plist (push (list position next plist) runs))
        (setq position next)))
    (nreverse runs)))
(let* ((file (make-temp-file "neomacs-mule-r2-file-controls-"))
       (standard-translation-table-for-decode (make-char-table 'translation-table))
       (enable-character-translation t))
  (aset standard-translation-table-for-decode ?a ?Z)
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string ?a #x81 #xe9 ?- ?-) nil file nil 'silent))
        (define-coding-system 'neomacs-mule-r2-file-post-coding "File destination hook"
          :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
          :post-read-conversion #'neomacs-mule-r2-file-post)
        (list
         (mapcar
          (lambda (suffix)
            (with-temp-buffer
              (set-buffer-multibyte nil)
              (insert "PRE" suffix)
              (goto-char 4)
              (let* ((coding-system-for-read 'emacs-mule-unix)
                     (result (insert-file-contents file))
                     (text (buffer-substring (point-min) (point-max))))
                (list 'unibyte suffix (nth 1 result) (string-to-list text)
                      (neomacs-mule-r2-file-props text) (point)))))
          '("SUFFIX" ""))
         (with-temp-buffer
           (insert "PRE" "SUFFIX")
           (goto-char 4)
           (let ((coding-system-for-read 'neomacs-mule-r2-file-post-coding)
                 (neomacs-mule-r2-file-events nil))
             (add-hook 'after-change-functions #'neomacs-mule-r2-file-after nil t)
             (let* ((result (insert-file-contents file))
                    (text (buffer-substring (point-min) (point-max))))
               (list 'post-before-after (nth 1 result) (string-to-list text)
                     (neomacs-mule-r2-file-props text) (point)
                     (nreverse neomacs-mule-r2-file-events)))))))
    (delete-file file))))"###,
        expect_test::expect![[
            r###""OK (((unibyte \"SUFFIX\" 5 (80 82 69 97 129 233 45 45 83 85 70 70 73 88) nil 4) (unibyte \"\" 5 (80 82 69 97 129 233 45 45) nil 4)) (post-before-after 5 (80 82 69 72 90 233 45 45 83 85 70 70 73 88) ((5 6 (charset latin-iso8859-1))) 5 ((post 4 4) (after 5 10 0))))""###
        ]],
    );
}

// Additional preparation-mode RED observed on frozen 2f5db400f8.
#[test]
fn emacs_mule_translation_destination_mode_follows_before_change() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-mode-target nil)
(defvar df-mode-called nil)
(defun df-mode-before (_beg _end)
  (setq df-mode-called t)
  (set-buffer-multibyte df-mode-target))
(defun df-mode-case (initial target active hook)
  (with-temp-buffer
    (set-buffer-multibyte initial)
    (insert "PRESUFFIX")
    (goto-char 4)
    (let ((df-mode-called nil)
          (df-mode-target target)
          (enable-character-translation t)
          (standard-translation-table-for-decode
           (when active (let ((table (make-char-table 'translation-table)))
                          (aset table ?a ?Z) table))))
      (when hook (add-hook 'before-change-functions #'df-mode-before nil t))
      (let ((result (condition-case err
                        (decode-coding-string (concat "a" (unibyte-string #x81 #xe9) "---")
                                              'emacs-mule-unix nil (current-buffer))
                      (error (list 'error err)))))
        (list initial target active hook result df-mode-called
              enable-multibyte-characters (string-to-list (buffer-string)) (point))))))
(list
 (df-mode-case nil t nil t)
 (df-mode-case nil t t t)
 (df-mode-case t nil nil t)
 (df-mode-case t nil t t)
 (df-mode-case nil nil nil nil)
 (df-mode-case nil nil t nil)
 (df-mode-case t t nil nil)
 (df-mode-case t t t nil)))"###,
        expect![[
            r###""OK ((nil t nil t 5 t t (80 82 69 97 233 45 45 45 83 85 70 70 73 88) 4) (nil t t t 5 t t (80 82 69 90 233 45 45 45 83 85 70 70 73 88) 4) (t nil nil t 5 t nil (80 82 69 97 195 169 45 45 45 83 85 70 70 73 88) 4) (t nil t t 5 t nil (80 82 69 90 195 169 45 45 45 83 85 70 70 73 88) 4) (nil nil nil nil 5 nil nil (80 82 69 97 195 169 45 45 45 83 85 70 70 73 88) 4) (nil nil t nil 5 nil nil (80 82 69 90 195 169 45 45 45 83 85 70 70 73 88) 4) (t t nil nil 5 nil t (80 82 69 97 233 45 45 45 83 85 70 70 73 88) 4) (t t t nil 5 nil t (80 82 69 90 233 45 45 45 83 85 70 70 73 88) 4))""###
        ]],
    );
}

// Negative post-read RED observed on frozen f0c58d1aaf.
#[test]
fn emacs_mule_translation_post_read_negative_count_reaches_caller() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-post-negative-whole nil)
(defun df-post-negative-hook (len)
  (if df-post-negative-whole
      (delete-region (point-min) (point-max))
    (delete-region (point) (+ (point) len)))
  len)
(define-coding-system 'df-post-negative-mule "Negative produced review"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-post-negative-hook)
(defun df-post-negative-case (file whole)
  (with-temp-buffer
    (insert "PRE" "SUFFIX")
    (goto-char 4)
    (let* ((df-post-negative-whole whole)
           (coding-system-for-read 'df-post-negative-mule)
           (result (condition-case err
                       (if file
                           (nth 1 (insert-file-contents file))
                         (decode-coding-string (unibyte-string ?a #x81 #xe9 ?- ?-)
                                               'df-post-negative-mule nil (current-buffer)))
                     (error (list 'error err)))))
      (list (if file 'file 'string) whole result
            (string-to-list (buffer-string)) (point)))))
(let* ((file (make-temp-file "df-post-negative-"))
       (enable-character-translation t)
       (standard-translation-table-for-decode (make-char-table 'translation-table)))
  (aset standard-translation-table-for-decode ?a ?Z)
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string ?a #x81 #xe9 ?- ?-) nil file nil 'silent))
        (list (df-post-negative-case nil t)
              (df-post-negative-case file t)
              (df-post-negative-case nil nil)
              (df-post-negative-case file nil)))
    (delete-file file))))"###,
        expect![[
            r###""OK ((string t -9 nil 1) (file t (error (wrong-type-argument inserted-chars -9)) nil 1) (string nil 0 (80 82 69 83 85 70 70 73 88) 4) (file nil 0 (80 82 69 83 85 70 70 73 88) 4))""###
        ]],
    );
}

// ASCII file undo RED observed on frozen f0c58d1aaf.
#[test]
fn emacs_mule_translation_file_ascii_nil_table_keeps_ordinary_undo_point() {
    assert_oracle_parity_expect(
        r###"(progn
(defun df-file-undo-normalize (entries)
  (mapcar (lambda (entry)
            (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry)) entries))
(defun df-file-undo-case (source coding kind)
  (let ((file (make-temp-file "df-file-undo-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region source nil file nil 'silent))
          (with-temp-buffer
            (insert "OLD")
            (set-buffer-modified-p nil)
            (buffer-enable-undo)
            (setq buffer-undo-list nil)
            (goto-char 4)
            (undo-boundary)
            (goto-char 1)
            (let ((coding-system-for-read coding)
                  (enable-character-translation t)
                  (standard-translation-table-for-decode
                   (when kind
                     (let ((table (make-char-table 'translation-table)))
                       (if (eq kind 'active) (aset table ?a ?Z) (aset table ?x ?X))
                       table))))
              (let ((result (condition-case err (nth 1 (insert-file-contents file))
                              (error (list 'error err)))))
                (list (string-to-list source) coding kind result
                      (string-to-list (buffer-string)) (point)
                      (df-file-undo-normalize buffer-undo-list))))))
      (delete-file file))))
(list
 (df-file-undo-case (unibyte-string ?a ?b ?c) 'emacs-mule-unix nil)
 (df-file-undo-case (unibyte-string #x81 #xe9) 'emacs-mule-unix nil)
 (df-file-undo-case (unibyte-string ?a ?b ?c) 'emacs-mule-unix 'active)
 (df-file-undo-case (unibyte-string ?a ?b ?c) 'emacs-mule-unix 'unused)
 (df-file-undo-case (unibyte-string ?a ?b ?c) 'utf-8-unix nil)))"###,
        expect![[
            r###""OK (((97 98 99) emacs-mule-unix nil 3 (97 98 99 79 76 68) 1 ((1 . 4) 4 (t . TIME))) ((129 233) emacs-mule-unix nil 1 (233 79 76 68) 1 ((1 . 2) (t . TIME))) ((97 98 99) emacs-mule-unix active 3 (90 98 99 79 76 68) 1 ((1 . 4) (t . TIME))) ((97 98 99) emacs-mule-unix unused 3 (97 98 99 79 76 68) 1 ((1 . 4) (t . TIME))) ((97 98 99) utf-8-unix nil 3 (97 98 99 79 76 68) 1 ((1 . 4) 4 (t . TIME))))""###
        ]],
    );
}

// ASCII shortcut EOL/post-read controls observed on frozen f0c58d1aaf.
#[test]
fn emacs_mule_translation_file_ascii_undo_eol_and_post_read_controls() {
    assert_oracle_parity_expect(
        r###"(progn
(defun df-file-undo-normalize (entries)
  (mapcar (lambda (entry)
            (if (and (consp entry) (eq (car entry) t)) '(t . TIME) entry)) entries))
(defun df-file-undo-case (source coding kind)
  (let ((file (make-temp-file "df-file-undo-")))
    (unwind-protect
        (progn
          (let ((coding-system-for-write 'no-conversion))
            (write-region source nil file nil 'silent))
          (with-temp-buffer
            (insert "OLD")
            (set-buffer-modified-p nil)
            (buffer-enable-undo)
            (setq buffer-undo-list nil)
            (goto-char 4)
            (undo-boundary)
            (goto-char 1)
            (let ((coding-system-for-read coding)
                  (enable-character-translation t)
                  (standard-translation-table-for-decode
                   (when kind
                     (let ((table (make-char-table 'translation-table)))
                       (if (eq kind 'active) (aset table ?a ?Z) (aset table ?x ?X))
                       table))))
              (let ((result (condition-case err (nth 1 (insert-file-contents file))
                              (error (list 'error err)))))
                (list (string-to-list source) coding kind result
                      (string-to-list (buffer-string)) (point)
                      (df-file-undo-normalize buffer-undo-list))))))
      (delete-file file))))
(defun df-file-undo-noop (len) len)
(define-coding-system 'df-file-undo-post "No-op postread forces full decode"
  :coding-type 'emacs-mule :charset-list 'emacs-mule :mnemonic ?T :eol-type 'unix
  :post-read-conversion #'df-file-undo-noop)
(list
 (df-file-undo-case (unibyte-string ?a 13) 'emacs-mule-dos nil)
 (df-file-undo-case (unibyte-string ?a 13 10) 'emacs-mule-dos nil)
 (df-file-undo-case (unibyte-string ?a 13) 'emacs-mule-mac nil)
 (df-file-undo-case (unibyte-string ?a ?b ?c) 'df-file-undo-post nil)))"###,
        expect![[
            r###""OK (((97 13) emacs-mule-dos nil 2 (97 13 79 76 68) 1 ((1 . 3) 4 (t . TIME))) ((97 13 10) emacs-mule-dos nil 2 (97 10 79 76 68) 1 ((1 . 3) 4 (t . TIME))) ((97 13) emacs-mule-mac nil 2 (97 10 79 76 68) 1 ((1 . 3) 4 (t . TIME))) ((97 98 99) df-file-undo-post nil 3 (97 98 99 79 76 68) 1 ((1 . 4) (t . TIME))))""###
        ]],
    );
}

// Shared callback count protocol RED observed on frozen 864e2b29a7.
#[test]
fn emacs_mule_translation_file_callback_count_uses_live_inserted_chars_protocol() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-count-return nil)
(defvar df-count-move nil)
(defun df-count-after-coding (_inserted &optional _visit)
  (when df-count-move (goto-char (point-max)))
  df-count-return)
(defun df-count-case (file value move)
  (with-temp-buffer
    (insert "PREOLD")
    (goto-char 4)
    (let* ((coding-system-for-read 'utf-8-unix)
           (standard-translation-table-for-decode nil)
           (df-count-return value)
           (df-count-move move)
           (result (condition-case err
                       (list 'count (nth 1 (insert-file-contents file)))
                     (error (list 'error err)))))
      (list value move result (string-to-list (buffer-string)) (point)))))
(let ((file (make-temp-file "df-file-count-protocol-"))
      (saved (symbol-function 'after-insert-file-set-coding)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region "abc" nil file nil 'silent))
        (fset 'after-insert-file-set-coding #'df-count-after-coding)
        (list
         (mapcar (lambda (value) (df-count-case file value nil))
                 '(0 3 6 -1 7 1.5 t 1000000000000000000000))
         (df-count-case file 1 t)
         (df-count-case file 0 t)))
    (fset 'after-insert-file-set-coding saved)
    (delete-file file))))"###,
        expect![[
            r###""OK (((0 nil (count 0) (80 82 69 97 98 99 79 76 68) 4) (3 nil (count 3) (80 82 69 97 98 99 79 76 68) 4) (6 nil (count 6) (80 82 69 97 98 99 79 76 68) 4) (-1 nil (error (wrong-type-argument inserted-chars -1)) (80 82 69 97 98 99 79 76 68) 4) (7 nil (error (wrong-type-argument inserted-chars 7)) (80 82 69 97 98 99 79 76 68) 4) (1.5 nil (error (wrong-type-argument inserted-chars 1.5)) (80 82 69 97 98 99 79 76 68) 4) (t nil (error (wrong-type-argument inserted-chars t)) (80 82 69 97 98 99 79 76 68) 4) (1000000000000000000000 nil (error (wrong-type-argument inserted-chars 1000000000000000000000)) (80 82 69 97 98 99 79 76 68) 4)) (1 t (error (wrong-type-argument inserted-chars 1)) (80 82 69 97 98 99 79 76 68) 10) (0 t (count 0) (80 82 69 97 98 99 79 76 68) 10))""###
        ]],
    );
}

// Replacement callback point/unwind RED observed on frozen 163974504d.
#[test]
fn emacs_mule_translation_file_replace_defers_point_restore_until_pipeline_exit() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-replace-original nil)
(defvar df-replace-events nil)
(defvar df-replace-mode nil)
(defun df-replace-after (inserted &optional visit)
  (push (list 'before inserted visit (point) (point-min) (point-max)) df-replace-events)
  (when (memq df-replace-mode '(move-end)) (goto-char (point-max)))
  (when (memq df-replace-mode '(move-start float-move-start)) (goto-char (point-min)))
  (let ((result (funcall df-replace-original inserted visit)))
    (push (list 'after result (point) (point-min) (point-max)) df-replace-events)
    (cond ((eq df-replace-mode 'zero) 0)
          ((eq df-replace-mode 'invalid) 7)
          ((memq df-replace-mode '(float float-move-start)) 1.5)
          (t result))))
(defun df-replace-case (file label prefix visit replace &optional mode)
  (with-temp-buffer
    (set-buffer-multibyte nil)
    (when prefix (insert prefix))
    (let* ((coding-system-for-read 'utf-8-dos)
           (set-auto-coding-function nil)
           (file-coding-system-alist nil)
           (df-replace-events nil)
           (df-replace-mode mode)
           (result (condition-case err
                       (list 'count (nth 1 (insert-file-contents file visit nil nil replace)))
                     (error (list 'error err)))))
      (list label result (string-to-list (buffer-string)) (point)
            (and buffer-file-name t) (nreverse df-replace-events)))))
(let ((file (make-temp-file "df-file-replace-point-"))
      (df-replace-original (symbol-function 'after-insert-file-set-coding)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string #xff 13 10) nil file nil 'silent))
        (fset 'after-insert-file-set-coding #'df-replace-after)
        (list (df-replace-case file 'visit nil t nil)
              (df-replace-case file 'replace "old" nil t)
              (df-replace-case file 'visit-replace "old" t t)
              (df-replace-case file 'identical (unibyte-string #xff 10) nil t)
              (df-replace-case file 'ordinary "PRE" nil nil)
              (mapcar (lambda (mode) (df-replace-case file mode "old" nil t mode))
                      '(zero invalid float move-end move-start float-move-start))))
    (fset 'after-insert-file-set-coding df-replace-original)
    (delete-file file))))"###,
        expect![[
            r###""OK ((visit (count 2) (255 10) 1 t ((before 2 t 1 1 3) (after 2 1 1 3))) (replace (count 2) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3))) (visit-replace (count 2) (255 10) 3 t ((before 2 t 1 1 3) (after 2 1 1 3))) (identical (count 0) (255 10) 3 nil ((before 0 nil 3 1 3) (after 0 3 1 3))) (ordinary (count 2) (80 82 69 255 10) 4 nil ((before 2 nil 4 1 6) (after 2 4 1 6))) ((zero (count 0) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3))) (invalid (error (wrong-type-argument inserted-chars 7)) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3))) (float (error (wrong-type-argument inserted-chars 1.5)) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3))) (move-end (error (wrong-type-argument inserted-chars 2)) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 3 1 3))) (move-start (count 2) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3))) (float-move-start (error (wrong-type-argument inserted-chars 1.5)) (255 10) 3 nil ((before 2 nil 1 1 3) (after 2 1 1 3)))))""###
        ]],
    );
}

// Replacement callback point/unwind RED observed on frozen 163974504d.
#[test]
fn emacs_mule_translation_file_replace_unwind_restores_marker_in_current_buffer() {
    assert_oracle_parity_expect(
        r###"(progn
(defvar df-replace-switch-target nil)
(defvar df-replace-switch-mode nil)
(defun df-replace-switch-after (_inserted &optional _visit)
  (set-buffer df-replace-switch-target)
  (if (eq df-replace-switch-mode 'signal) (error "replace-phase-test") 1.5))
(defun df-replace-switch-case (file mode)
  (let ((origin (generate-new-buffer " *df-replace-origin*"))
        (other (generate-new-buffer " *df-replace-other*")))
    (unwind-protect
        (progn
          (with-current-buffer other (insert "0123456789") (goto-char 8))
          (with-current-buffer origin
            (set-buffer-multibyte nil)
            (insert "old")
            (let* ((coding-system-for-read 'utf-8-dos)
                   (df-replace-switch-target other)
                   (df-replace-switch-mode mode)
                   (result (condition-case err
                               (insert-file-contents file nil nil nil t)
                             (error (list 'error err)))))
              (list mode result (eq (current-buffer) other) (point)
                    (with-current-buffer origin (point))
                    (with-current-buffer origin (string-to-list (buffer-string)))))))
      (kill-buffer origin)
      (kill-buffer other))))
(let ((file (make-temp-file "df-replace-switch-"))
      (saved (symbol-function 'after-insert-file-set-coding)))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region (unibyte-string #xff 13 10) nil file nil 'silent))
        (fset 'after-insert-file-set-coding #'df-replace-switch-after)
        (list (df-replace-switch-case file 'signal)
              (df-replace-switch-case file 'float)))
    (fset 'after-insert-file-set-coding saved)
    (delete-file file))))"###,
        expect![[
            r###""OK ((signal (error (error \"replace-phase-test\")) t 3 1 (255 10)) (float (error (wrong-type-argument inserted-chars 1.5)) t 3 1 (255 10)))""###
        ]],
    );
}

// Attested contract for the corrected text/enriched unit fixture.
#[test]
fn emacs_mule_translation_enriched_format_stub_preserves_decoded_point_origin() {
    assert_oracle_parity_expect(
        r###"(progn
(defun df-enriched-stub-case (file valid)
  (with-temp-buffer
    (let ((enriched-mode nil))
      (if valid
          (defalias 'format-decode
            (lambda (_format len _visit)
              (delete-region (point-min) (point-max))
              (insert "hello\n")
              (setq buffer-file-format '(text/enriched))
              (goto-char (point-min))
              6))
        (defalias 'format-decode
          (lambda (_format len _visit)
            (delete-region (point-min) (point-max))
            (insert "hello\n")
            (setq buffer-file-format '(text/enriched))
            6)))
      (setq after-insert-file-functions
            (list (lambda (len)
                    (setq enriched-mode t)
                    len)))
      (let ((result (condition-case err
                        (list 'count (nth 1 (insert-file-contents file t)))
                      (error (list 'error err)))))
        (list valid result (string-to-list (buffer-string))
              buffer-file-format enriched-mode (point)
              (and buffer-file-name t))))))
(let ((file (make-temp-file "df-enriched-stub-" nil ".enriched"))
      (saved-format (symbol-function 'format-decode))
      (saved-after after-insert-file-functions))
  (unwind-protect
      (progn
        (let ((coding-system-for-write 'no-conversion))
          (write-region
           "Content-Type: text/enriched\n\n<x-color><param>orange red</param>hello</x-color>\n"
           nil file nil 'silent))
        (df-enriched-stub-case file t))
    (fset 'format-decode saved-format)
    (setq after-insert-file-functions saved-after)
    (delete-file file))))"###,
        expect![[r###""OK (t (count 6) (104 101 108 108 111 10) (text/enriched) t 1 t)""###]],
    );
}
