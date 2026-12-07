//! Public semantic guard for the Stage 4 fixed-slot display migration.
//!
//! The source and bytecompiled callers run through the existing 39-mode matrix.
//! This guard should pass before and after migration: it is not RED-first
//! evidence or a sole witness of native JIT specialization. The separate
//! declaration-ABI guard covers the registration change.
//!
//! GNU Emacs 31.1 at a360712c9d272d950d8d8255ef74570f7e90b7d9:
//! font.c:3999-4023 declares fontp (1..2, NIL extra-type) and font-spec (MANY);
//! font.c:4210ff reads font properties; font.c:4358-4394 stores arbitrary
//! font-spec properties and returns their value. eval.c:3254-3312 checks the
//! original argument count before finite NIL padding. The expectation below
//! was observed on the checked GNU oracle, separately from these source reads.

#[cfg(test)]
mod fixed_slot_display_fonts_preserve_optional_nil_heap_property_and_arity {
    crate::inlined_call_semantics::matrix_arms!(
        r###"(progn
  (require 'bytecomp)
  (let* ((body '(lambda ()
                 (let ((f (font-spec)))
                   (font-put f 'fixed-slot-payload
                             (list (copy-sequence "heap") (vector 71 72)))
                   (garbage-collect)
                   (list (fontp f) (fontp f nil) (fontp f 'font-spec)
                         (equal (font-get f 'fixed-slot-payload) '("heap" [71 72]))
                         (condition-case e (fontp)
                           (error (list (car e) (nth 2 e))))
                         (condition-case e (font-get f)
                           (error (list (car e) (nth 2 e))))))))
         (compiled (byte-compile body)))
    (list (funcall body) (funcall compiled))))"###,
        expect_test::expect![[
            r#""OK ((t t t t (wrong-number-of-arguments 0) (wrong-number-of-arguments 1)) (t t t t (wrong-number-of-arguments 0) (wrong-number-of-arguments 1)))""#
        ]],
    );
}
