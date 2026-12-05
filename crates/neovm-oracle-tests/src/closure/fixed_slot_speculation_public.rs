//! Public behavioral guards for the Stage3 fixed-slot Op::Call speculation surface.
//!
//! These rows compare the compiled callers with interpreter/forced-slow/stress
//! modes; the witnessed Rust JIT tests separately prove SubrGeneral execution.
//! They are not RED-first evidence. GNU31.1 eval.c:3254-3312 preserves original
//! argc before finite padding; bytecode.c:750-831 records the Bcall frame;
//! lread.c:5150-5169 invokes mapatoms callbacks; eval.c:1947-1985 runs the signal
//! hook before handler search. Expectations were observed on the checked oracle.

use crate::common::return_if_neovm_enable_oracle_proptest_not_set;

// Keep each of the original 39 environments independently scheduled, with its
// own ordinary test deadline and GNU comparison. The form and warmups are shared.
const MAPATOMS_FORM: &str = r###"(progn
 (require 'bytecomp)
 (defvar fixed-spec-seen nil)
 (defalias 'fixed-spec-callback
   (byte-compile (lambda (s) (setq fixed-spec-seen (backtrace-frame 2)))))
 (defalias 'fixed-spec-mapatoms
   (byte-compile (lambda (callback table) (mapatoms callback table))))
 (defalias 'fixed-spec-mapatoms-default
   (byte-compile (lambda (callback) (mapatoms callback))))
 (let* ((table (obarray-make 7))
        (obarray table))
   (intern "only-entry" table)
   (dotimes (_ 4) (fixed-spec-mapatoms-default #'fixed-spec-callback))
   (let ((omitted fixed-spec-seen))
     (dotimes (_ 4) (fixed-spec-mapatoms #'fixed-spec-callback table))
     (list
       (list (car omitted) (cadr omitted) (length (cddr omitted))
             (eq (nth 2 omitted) #'fixed-spec-callback))
       (list (car fixed-spec-seen) (cadr fixed-spec-seen)
             (length (cddr fixed-spec-seen))
             (eq (nth 2 fixed-spec-seen) #'fixed-spec-callback)
             (eq (nth 3 fixed-spec-seen) table))))))"###;

macro_rules! mapatoms_arm {
    ($name:ident, $index:expr) => {
        #[test]
        fn $name() {
            return_if_neovm_enable_oracle_proptest_not_set!();
            crate::inlined_call_semantics::check_arm(
                MAPATOMS_FORM,
                expect_test::expect![[r#""OK ((t mapatoms 1 t) (t mapatoms 2 t t))""#]],
                $index,
            );
        }
    };
}

mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask000_preserves_native_frame,
    0
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask001_preserves_native_frame,
    1
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask010_preserves_native_frame,
    2
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask011_preserves_native_frame,
    3
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask100_preserves_native_frame,
    4
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask101_preserves_native_frame,
    5
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask110_preserves_native_frame,
    6
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_mask111_preserves_native_frame,
    7
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_jit_off_preserves_native_frame,
    8
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_slow_spec_preserves_native_frame,
    9
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_deopt_preserves_native_frame,
    10
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_gc_preserves_native_frame,
    11
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_off_deopt_gc_preserves_native_frame,
    12
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask000_preserves_native_frame,
    13
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask001_preserves_native_frame,
    14
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask010_preserves_native_frame,
    15
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask011_preserves_native_frame,
    16
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask100_preserves_native_frame,
    17
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask101_preserves_native_frame,
    18
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask110_preserves_native_frame,
    19
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_mask111_preserves_native_frame,
    20
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_jit_off_preserves_native_frame,
    21
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_slow_spec_preserves_native_frame,
    22
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_deopt_preserves_native_frame,
    23
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_gc_preserves_native_frame,
    24
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_named_deopt_gc_preserves_native_frame,
    25
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask000_preserves_native_frame,
    26
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask001_preserves_native_frame,
    27
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask010_preserves_native_frame,
    28
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask011_preserves_native_frame,
    29
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask100_preserves_native_frame,
    30
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask101_preserves_native_frame,
    31
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask110_preserves_native_frame,
    32
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_mask111_preserves_native_frame,
    33
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_jit_off_preserves_native_frame,
    34
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_slow_spec_preserves_native_frame,
    35
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_deopt_preserves_native_frame,
    36
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_gc_preserves_native_frame,
    37
);
mapatoms_arm!(
    fixed_slot_speculation_mapatoms_all_deopt_gc_preserves_native_frame,
    38
);

#[test]
fn fixed_slot_speculation_garbage_collect_preserves_residual_heap_payload() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::inlined_call_semantics::check(
        r###"(progn
 (require 'bytecomp)
 (defalias 'fixed-spec-gc
   (byte-compile
    (lambda ()
      (prog1 (list (copy-sequence "live") (vector 71 72))
        (garbage-collect)))))
 (list (fixed-spec-gc) (fixed-spec-gc)))"###,
        expect_test::expect![[r#""OK ((\"live\" [71 72]) (\"live\" [71 72]))""#]],
    );
}

#[test]
fn fixed_slot_speculation_signal_compiled_hook_keeps_original_arguments() {
    return_if_neovm_enable_oracle_proptest_not_set!();
    crate::inlined_call_semantics::check(
        r###"(progn
 (require 'bytecomp)
 (defvar fixed-spec-signal-seen nil)
 (defvar fixed-spec-signal-data nil)
 (defalias 'fixed-spec-signal
   (byte-compile (lambda (data) (signal 'error data))))
 (defalias 'fixed-spec-signal-hook
   (byte-compile (lambda (_kind _data)
     (let ((frame (backtrace-frame 2)))
       (garbage-collect)
       (make-vector 128 nil)
       (setq fixed-spec-signal-seen
             (list (car frame) (cadr frame) (length (cddr frame))
                   (eq (nth 2 frame) 'error)
                   (eq (nth 3 frame) fixed-spec-signal-data)))))))
 (setq fixed-spec-signal-data (list (copy-sequence "heap") (vector 19)))
 (let ((signal-hook-function #'fixed-spec-signal-hook))
   (let ((err (condition-case e (fixed-spec-signal fixed-spec-signal-data)
                (error e))))
     (list (car err) (equal (cdr err) fixed-spec-signal-data)
           fixed-spec-signal-seen
           (equal fixed-spec-signal-data '("heap" [19]))))))"###,
        expect_test::expect![[r#""OK (error t (t signal 2 t t) t)""#]],
    );
}
