//! S3b.1 class 1 (lead note 3): the face registry (`FACE_ATTR_STATE`, a
//! thread-local slot that selects the Context-owned registry handle at
//! activation) is the SAME registry on every Green owner. GNU has one global
//! face table (xfaces.c `Vface_new_frame_defaults`, `lface_id_to_name`):
//! a face defined or changed on any thread is the face every thread sees.
//! A change that gave a worker its own registry fails this row.
//!
//! Why the obvious mutation stays green: skipping
//! `install_font_registry_handle` for a worker in `setup_thread_locals_inner`
//! does not turn this row red, because every owner is seeded with a clone
//! of the SAME handle (`RegistryHandles::of`, construct.rs) and the carrier
//! thread's slot already holds it; splitting the registry needs a fresh
//! `FaceAttrState`, a display type the evaluator cannot construct. The row
//! pins the observable sharing, which is the contract.
use crate::emacs_core::print::print_value;

fn eval(ctx: &mut crate::emacs_core::eval::Context, form: &str) -> String {
    match ctx.eval_str(form) {
        Ok(value) => print_value(&value).into_lisp_text(),
        Err(error) => format!("ERR {error:?}"),
    }
}

#[test]
fn main_and_a_worker_share_one_face_registry() {
    let mut main = crate::test_utils::runtime_startup_context();
    neovm_eval::test_support::authority::start_green_threads_for_test(&mut main)
        .expect("start the Green runtime");
    // Defined and changed on main, read on a worker.
    assert_eq!(
        eval(
            &mut main,
            "(progn (make-face 'r9-main-face) \
                    (set-face-attribute 'r9-main-face nil :weight 'bold) \
                    (let ((on-main (length (face-list)))) \
                      (thread-join (make-thread (lambda () \
                        (list (face-attribute 'r9-main-face :weight) \
                              (and (memq 'r9-main-face (face-list)) t) \
                              (= (length (face-list)) on-main)))))))"
        ),
        "(bold t t)"
    );
    // Defined and changed on a worker, read on main.
    assert_eq!(
        eval(
            &mut main,
            "(progn (thread-join (make-thread (lambda () \
                      (make-face 'r9-worker-face) \
                      (set-face-attribute 'r9-worker-face nil :slant 'italic)))) \
                    (list (face-attribute 'r9-worker-face :slant) \
                          (and (memq 'r9-worker-face (face-list)) t)))"
        ),
        "(italic t)"
    );
    // A worker's change to a main face is the change main sees.
    assert_eq!(
        eval(
            &mut main,
            "(progn (thread-join (make-thread (lambda () \
                      (set-face-attribute 'r9-main-face nil :weight 'light)))) \
                    (face-attribute 'r9-main-face :weight))"
        ),
        "light"
    );
}
