//! GNU ordered handler operands and count-sensitive forwarding controls.
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

fn check(form: &str, expected: expect_test::Expect) {
    crate::common::assert_oracle_parity_under_envs_expect(
        form,
        &[
            &[
                ("NEOVM_ITU", "off"),
                ("NEOVM_JIT", "off"),
                ("NEOVM_JIT_THRESHOLD", "1"),
            ],
            &[
                ("NEOVM_ITU", "off"),
                ("NEOVM_JIT", "on"),
                ("NEOVM_JIT_THRESHOLD", "1"),
            ],
        ],
        expected,
    );
}

// Pinned GNU fileio.c:2935-2938
#[test]
fn optional_handler_make_symbolic_link() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((make-symbolic-link \"target\" \"/itu-optional:link\" nil) (make-symbolic-link \"target\" \"/itu-optional:link\" nil) (make-symbolic-link \"other-target\" \"/itu-optional:other-link\" 17))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (make-symbolic-link "target" "/itu-optional:link")
    (make-symbolic-link "target" "/itu-optional:link" nil)
    (make-symbolic-link "other-target" "/itu-optional:other-link" 17)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:2871-2881
#[test]
fn optional_handler_add_name_to_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((add-name-to-file \"/itu-optional:source\" \"/itu-optional:link\" nil) (add-name-to-file \"/itu-optional:source\" \"/itu-optional:link\" nil) (add-name-to-file \"/itu-optional:other-source\" \"/itu-optional:other-link\" 19))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (add-name-to-file "/itu-optional:source" "/itu-optional:link")
    (add-name-to-file "/itu-optional:source" "/itu-optional:link" nil)
    (add-name-to-file "/itu-optional:other-source" "/itu-optional:other-link" 19)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU lread.c:1136-1139
#[test]
fn optional_handler_load() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((load \"/itu-optional:file\" nil nil nil nil) (load \"/itu-optional:file\" nil nil nil nil) (load \"/itu-optional:other-file\" noerror nomessage nosuffix mustsuffix))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (load "/itu-optional:file")
    (load "/itu-optional:file" nil nil nil nil)
    (load "/itu-optional:other-file" 'noerror 'nomessage 'nosuffix 'mustsuffix)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:2762-2768
#[test]
fn optional_handler_rename_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((rename-file \"/itu-optional:a\" \"/itu-optional:b\" nil) (rename-file \"/itu-optional:a\" \"/itu-optional:b\" nil) (rename-file \"/itu-optional:c\" \"/itu-optional:d\" 23))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (rename-file "/itu-optional:a" "/itu-optional:b")
    (rename-file "/itu-optional:a" "/itu-optional:b" nil)
    (rename-file "/itu-optional:c" "/itu-optional:d" 23)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU files.el:6761-6780
#[test]
fn optional_handler_delete_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((delete-file \"/itu-optional:file\" nil) (delete-file \"/itu-optional:file\" nil) (delete-file \"/itu-optional:other-file\" trash))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (delete-file "/itu-optional:file")
    (delete-file "/itu-optional:file" nil)
    (delete-file "/itu-optional:other-file" 'trash)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:2309-2316
#[test]
fn optional_handler_copy_file() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((copy-file \"/itu-optional:a\" \"/itu-optional:b\" nil nil nil nil) (copy-file \"/itu-optional:a\" \"/itu-optional:b\" nil nil nil nil) (copy-file \"/itu-optional:c\" \"/itu-optional:d\" 29 keep-time preserve-uid preserve-permissions))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (copy-file "/itu-optional:a" "/itu-optional:b")
    (copy-file "/itu-optional:a" "/itu-optional:b" nil nil nil nil)
    (copy-file "/itu-optional:c" "/itu-optional:d" 29 'keep-time 'preserve-uid 'preserve-permissions)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:3656-3658
#[test]
fn optional_handler_file_modes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((file-modes \"/itu-optional:file\" nil) (file-modes \"/itu-optional:file\" nil) (file-modes \"/itu-optional:other-file\" nofollow))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (file-modes "/itu-optional:file")
    (file-modes "/itu-optional:file" nil)
    (file-modes "/itu-optional:other-file" 'nofollow)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:3687-3689
#[test]
fn optional_handler_set_file_modes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((set-file-modes \"/itu-optional:file\" 420 nil) (set-file-modes \"/itu-optional:file\" 420 nil) (set-file-modes \"/itu-optional:other-file\" 385 nofollow))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (set-file-modes "/itu-optional:file" 420)
    (set-file-modes "/itu-optional:file" 420 nil)
    (set-file-modes "/itu-optional:other-file" 385 'nofollow)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:3761-3763
#[test]
fn optional_handler_set_file_times() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((set-file-times \"/itu-optional:file\" nil nil) (set-file-times \"/itu-optional:file\" nil nil) (set-file-times \"/itu-optional:other-file\" (1 2 3 4) nofollow))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (set-file-times "/itu-optional:file")
    (set-file-times "/itu-optional:file" nil nil)
    (set-file-times "/itu-optional:other-file" '(1 2 3 4) 'nofollow)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU dired.c:398-402
#[test]
fn optional_handler_directory_files() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((directory-files \"/itu-optional:dir\" nil nil nil nil) (directory-files \"/itu-optional:dir\" nil nil nil nil) (directory-files \"/itu-optional:other-dir\" full \"match\" nosort 7))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (directory-files "/itu-optional:dir")
    (directory-files "/itu-optional:dir" nil nil nil nil)
    (directory-files "/itu-optional:other-dir" 'full "match" 'nosort 7)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU dired.c:438-442
#[test]
fn optional_handler_directory_files_and_attributes() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((directory-files-and-attributes \"/itu-optional:dir\" nil nil nil nil nil) (directory-files-and-attributes \"/itu-optional:dir\" nil nil nil nil nil) (directory-files-and-attributes \"/itu-optional:other-dir\" full \"match\" nosort integer 9))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (directory-files-and-attributes "/itu-optional:dir")
    (directory-files-and-attributes "/itu-optional:dir" nil nil nil nil nil)
    (directory-files-and-attributes "/itu-optional:other-dir" 'full "match" 'nosort 'integer 9)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU dired.c:473-481
#[test]
fn optional_handler_file_name_completion() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((file-name-completion \"\" \"/itu-optional:dir\" nil) (file-name-completion \"\" \"/itu-optional:dir\" nil) (file-name-completion \"prefix\" \"/itu-optional:other-dir\" file-readable-p))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (file-name-completion "" "/itu-optional:dir")
    (file-name-completion "" "/itu-optional:dir" nil)
    (file-name-completion "prefix" "/itu-optional:other-dir" 'file-readable-p)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:4163-4168
#[test]
fn optional_handler_insert_file_contents() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((insert-file-contents \"/itu-optional:file\" nil nil nil nil) (insert-file-contents \"/itu-optional:file\" nil nil nil nil) (insert-file-contents \"/itu-optional:other-file\" visit 1 3 replace))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (insert-file-contents "/itu-optional:file")
    (insert-file-contents "/itu-optional:file" nil nil nil nil)
    (insert-file-contents "/itu-optional:other-file" 'visit 1 3 'replace)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:5561-5571
#[test]
fn optional_handler_write_region() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((write-region \"text\" nil \"/itu-optional:file\" nil nil \"/itu-optional:file\" nil) (write-region \"text\" nil \"/itu-optional:file\" nil nil \"/itu-optional:file\" nil) (write-region \"other-text\" nil \"/itu-optional:other-file\" 11 quiet \"/itu-optional:lock\" excl))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (write-region "text" nil "/itu-optional:file")
    (write-region "text" nil "/itu-optional:file" nil nil nil nil)
    (write-region "other-text" nil "/itu-optional:other-file" 11 'quiet "/itu-optional:lock" 'excl)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU dired.c:1010-1018
#[test]
fn optional_handler_file_attributes_nil_gate() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((file-attributes \"/itu-optional:file\") (file-attributes \"/itu-optional:file\") (file-attributes \"/itu-optional:file\" integer))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (file-attributes "/itu-optional:file")
    (file-attributes "/itu-optional:file" nil)
    (file-attributes "/itu-optional:file" 'integer)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU files.el:6811-6814
#[test]
fn optional_handler_delete_directory_wrapper() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((delete-directory \"/itu-optional:dir\" nil nil) (delete-directory \"/itu-optional:dir\" nil nil) (delete-directory \"/itu-optional:other-dir\" recursive trash))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (delete-directory "/itu-optional:dir")
    (delete-directory "/itu-optional:dir" nil nil)
    (delete-directory "/itu-optional:other-dir" 'recursive 'trash)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU files.el:1607-1612
#[test]
fn optional_handler_file_truename_wrapper() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((file-truename \"/itu-optional:file\") (file-truename \"/itu-optional:file\"))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (file-truename "/itu-optional:file")
    (file-truename "/itu-optional:file" nil nil)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU files.el:6708-6711
#[test]
fn optional_handler_make_directory_wrapper() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((make-directory \"/itu-optional:dir\" nil) (make-directory \"/itu-optional:dir\" nil) (make-directory \"/itu-optional:other-dir\" parents))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:" (lambda (operation &rest args)
           (cond ((memq operation '(expand-file-name directory-file-name)) (car args))
                 ((memq operation '(file-directory-p file-exists-p)) nil)
                 (t (push (cons operation args) seen) nil)))))))
    (make-directory "/itu-optional:dir")
    (make-directory "/itu-optional:dir" nil)
    (make-directory "/itu-optional:other-dir" 'parents)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU minibuf.c:1575-1583
#[test]
fn optional_handler_read_buffer_predicate_nil_gate() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((\"Prompt: \" nil nil) (\"Prompt: \" nil nil) (\"Prompt: \" nil nil bufferp) (\"Other: \" \"preset\" confirm bufferp))""###
    ]];
    check(
        r##"(let* ((seen nil)
      (read-buffer-function
       (lambda (&rest args)
         (push args seen)
         "chosen")))
  (read-buffer "Prompt: " nil nil)
  (read-buffer "Prompt: " nil nil nil)
  (read-buffer "Prompt: " nil nil 'bufferp)
  (read-buffer "Other: " "preset" 'confirm 'bufferp)
  (nreverse seen))"##,
        expect,
    );
}

// Pinned GNU process.c:1835-1847,8523-8526,8591-8594
#[test]
fn optional_handler_process_handler_fixed_and_keyword_protocol() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    let expect = expect_test::expect![[
        r###""OK ((list-system-processes) (process-attributes 12345) (make-process :file-handler t :name \"ignored\") (make-process :file-handler t :name \"ignored\" :buffer nil) (make-process :file-handler t :name \"third\" :buffer \"handler-buffer\" :coding utf-8))""###
    ]];
    check(
        r##"(let ((seen nil))
  (let ((default-directory "/itu-optional:dir/")
        (file-name-handler-alist
         (list (cons "\\`/itu-optional:"
                     (lambda (operation &rest args)
                       (push (cons operation args) seen)
                       nil)))))
    (list-system-processes)
    (process-attributes 12345)
    (make-process :file-handler t :name "ignored")
    (make-process :file-handler t :name "ignored" :buffer nil)
    (make-process :file-handler t :name "third" :buffer "handler-buffer" :coding 'utf-8)
    (nreverse seen)))"##,
        expect,
    );
}

// Pinned GNU fileio.c:2871-2881,2935-2938; lread.c:1136-1139.
// Preservation control: GNU and unchanged C0 both passed before 0b.
#[test]
fn optional_handler_nonnil_slots_preserve_identity_order_and_return() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    check(
        r###"(let* ((overwrite (list 'overwrite)) (reply (list 'handler-reply))
       (flags (list 'noerror 'nomessage 'nosuffix 'mustsuffix)) (seen nil))
  (let ((file-name-handler-alist
         (list (cons "\\`/itu-optional:"
                     (lambda (op &rest args)
                       (cond ((memq op '(expand-file-name directory-file-name)) (car args))
                             ((memq op '(file-directory-p file-exists-p)) nil)
                             (t (push (list op args) seen) reply)))))))
    (list
     (eq (make-symbolic-link "target" "/itu-optional:link" overwrite) reply)
     (eq (add-name-to-file "/itu-optional:source" "/itu-optional:link" overwrite) reply)
     (eq (apply 'load "/itu-optional:file" flags) reply)
     (mapcar (lambda (call)
               (list (car call) (cadr call)
                     (if (eq (car call) 'load)
                         (equal (cdr (cadr call)) flags)
                       (eq (nth 2 (cadr call)) overwrite))))
             (nreverse seen)))))"###,
        expect_test::expect![[
            r###""OK (t t t ((make-symbolic-link (\"target\" \"/itu-optional:link\" (overwrite)) t) (add-name-to-file (\"/itu-optional:source\" \"/itu-optional:link\" (overwrite)) t) (load (\"/itu-optional:file\" noerror nomessage nosuffix mustsuffix) t)))""###
        ]],
    );
}
