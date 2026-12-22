//! GNU Emacs 31.1 parity for `memory-info`.
//!
//! Source contract (`src/alloc.c:7118-7172`, mirror
//! `a360712c9d272d950d8d8255ef74570f7e90b7d9`):
//! `Fmemory_info` first checks `find-file-name-handler` for `memory-info` on
//! `default-directory`, and otherwise returns `(TOTAL-RAM FREE-RAM TOTAL-SWAP
//! FREE-SWAP)` in Kbytes (or `nil` on unsupported platforms).

use crate::common::assert_oracle_parity_expect;
use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

#[test]
fn oracle_memory_info_reports_system_ram_in_kbytes_and_honors_handlers() {
    return_if_neovm_enable_oracle_proptest_not_set!();

    // Portable structural parity + file-name-handler dispatch:
    let form = r#"(let* ((info (memory-info))
       (handler-result
        (let ((default-directory "/fake-remote:/tmp/")
              (file-name-handler-alist
               (list (cons "\\`/fake-remote:"
                           (lambda (op &rest _args)
                             (if (eq op 'memory-info)
                                 '(1024 512 256 128)
                               nil))))))
          (memory-info)))
       (nil-dir-err
        (condition-case err
            (let ((default-directory nil)
                  (file-name-handler-alist nil))
              (memory-info))
          (error err))))
  (list (consp info)
        (= (length info) 4)
        (and (integerp (nth 0 info)) (> (nth 0 info) 0))
        (and (integerp (nth 1 info))
             (>= (nth 1 info) 0)
             (<= (nth 1 info) (nth 0 info)))
        (and (integerp (nth 2 info)) (>= (nth 2 info) 0))
        (and (integerp (nth 3 info))
             (>= (nth 3 info) 0)
             (<= (nth 3 info) (nth 2 info)))
        handler-result
        nil-dir-err))"#;

    #[cfg(any(target_os = "linux", windows))]
    let expect = expect_test::expect![[
        r#""OK (t t t t t t (1024 512 256 128) (wrong-type-argument stringp nil))""#
    ]];
    #[cfg(not(any(target_os = "linux", windows)))]
    let expect = expect_test::expect![[
        r#""OK (nil nil nil nil nil nil (1024 512 256 128) (wrong-type-argument stringp nil))""#
    ]];
    assert_oracle_parity_expect(form, expect);
}
