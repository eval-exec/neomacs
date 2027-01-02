//! `current-time-list` selects the form of every timestamp that a primitive
//! makes (GNU `src/timefns.c`), not only that of `current-time`.

/// The same calls while `current-time-list` is t and nil.
#[test]
fn time_arithmetic_and_encoding_follow_current_time_list() {
    let expect = expect_test::expect![[
        r#""OK (((27448 15872) (27448 15872) (3597696001 . 2) (0 2 500000 0) 3 (0 3 750000 0) (3 . 2) (0 0 0 0) (0 1 500000 0)) (1798848000 1798848000 (3597696001 . 2) (5 . 2) 3 (3750000 . 1000000) (3 . 2) (0 . 1000000000) (1500000 . 1000000)))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r##"(mapcar
 (lambda (flag)
   (let ((current-time-list flag) (same '(0 1)))
     (list (encode-time '(0 0 0 2 1 2027 nil -1 0))
           (encode-time 0 0 0 2 1 2027 0)
           (encode-time '((1 . 2) 0 0 2 1 2027 nil -1 0))
           (time-add '(0 1 500000 0) 1)
           (time-subtract '(0 5) 2)
           (time-add '(0 1 500000) '(0 2 250000))
           (time-add '(1 . 2) 1)
           (time-subtract same same)
           (time-convert '(0 1 500000)))))
 '(t nil))"##,
        expect,
    );
}

#[test]
fn recorded_times_follow_current_time_list() {
    let expect = expect_test::expect![[
        r#""OK (((0 1 2 0) 4 t t) ((1000002000 . 1000000000) 1000000000 t t))""#
    ]];
    crate::common::assert_oracle_parity_expect(
        r##"(mapcar
 (lambda (flag)
   (with-temp-buffer
     (let ((current-time-list flag)
           (buffer (current-buffer)))
       (set-visited-file-modtime '(0 1 2 3))
       (save-window-excursion
         (set-window-buffer nil buffer)
         (let ((attributes (process-attributes (emacs-pid)))
               (form (if flag #'proper-list-p (lambda (time) (integerp (cdr time))))))
           (list (visited-file-modtime)
                 (if flag (length buffer-display-time) (cdr buffer-display-time))
                 (and (funcall form (alist-get 'start attributes)) t)
                 (and (funcall form (alist-get 'etime attributes)) t)))))))
 '(t nil))"##,
        expect,
    );
}
