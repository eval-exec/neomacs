//! Proposed native-panic regression, using the existing Context/Subr seam.
//! This is not a GNU-oracle row: Rust unwinding has no GNU equivalent.
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};
use neovm_text::encoding::{
    FileDecodeTarget, RuntimeCodingSystem, builtin_decode_coding_string_in_context,
    decode_file_bytes_in_context,
};
use neovm_value::error::EvalResult;
use neovm_value::heap_types::LispString;
use neovm_value::intern::intern;
use neovm_value::value::{Value, list_to_vec};

fn panicking_actual_destination_postread(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    assert_eq!(args, vec![Value::fixnum(2)]);
    let destination = eval.edit.buffers.current_buffer_id().expect("destination");
    assert!(
        eval.edit
            .buffers
            .get(destination)
            .expect("destination")
            .get_undo_list()
            .is_t(),
        "post-read disables only its destination undo"
    );
    eval.edit
        .buffers
        .insert_into_buffer(destination, "!")
        .expect("partial hook edit");
    let other = eval
        .edit
        .buffers
        .find_buffer_by_name(" *postread-native-panic-other*")
        .expect("other buffer");
    eval.set_current_buffer_unrecorded(other)
        .expect("hook-selected other buffer");
    panic!("native post-read panic fixture");
}

#[derive(Clone, Copy)]
enum DestinationCase {
    Object,
    FileGap,
}

fn actual_destination_postread_panic_cleanup(case: DestinationCase) {
    let mut eval = crate::test_utils::new_context();
    let caller = eval.edit.buffers.current_buffer_id().expect("caller");
    let destination = eval
        .edit
        .buffers
        .create_buffer(" *postread-native-panic-destination*");
    let other = eval
        .edit
        .buffers
        .create_buffer(" *postread-native-panic-other*");
    eval.edit
        .buffers
        .insert_into_buffer(destination, "PRESUFFIX")
        .expect("seed");
    eval.edit
        .buffers
        .goto_buffer_emacs_byte_pos(destination, neovm_edit::buffer::EmacsBytePos::new(3))
        .expect("insertion point");
    eval.edit
        .buffers
        .configure_buffer_undo_list(destination, Value::cons(Value::fixnum(424242), Value::NIL))
        .expect("destination undo sentinel");
    eval.edit
        .buffers
        .configure_buffer_undo_list(other, Value::NIL)
        .expect("other undo");
    eval.register_subr(SubrSpec::new(
        "postread-native-panic-fixture",
        NativeFn::ContextVec(panicking_actual_destination_postread),
        SubrArity::new(1, Some(1)),
    ));
    eval.eval_str(
        r#"(define-coding-system-internal
      'postread-native-panic-mule ?T 'emacs-mule 'emacs-mule t nil nil
      'postread-native-panic-fixture nil 63 nil nil 'unix)"#,
    )
    .expect("coding fixture");
    let expected_current = match case {
        DestinationCase::Object => caller,
        DestinationCase::FileGap => destination,
    };
    eval.set_current_buffer_unrecorded(expected_current)
        .expect("call entry buffer");
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match case {
        DestinationCase::Object => {
            let _ = builtin_decode_coding_string_in_context(
                &mut eval,
                vec![
                    Value::heap_string(LispString::from_unibyte(b"ab".to_vec())),
                    Value::symbol("postread-native-panic-mule"),
                    Value::NIL,
                    Value::make_buffer(destination),
                ],
            );
        }
        DestinationCase::FileGap => {
            let _ = decode_file_bytes_in_context(
                &mut eval,
                b"ab",
                RuntimeCodingSystem::from_symbol(intern("postread-native-panic-mule")),
                FileDecodeTarget::Visit(destination),
            );
        }
    }))
    .expect_err("the original native panic must propagate");
    assert_eq!(
        panic.downcast_ref::<&str>(),
        Some(&"native post-read panic fixture")
    );
    assert_eq!(
        eval.edit.buffers.current_buffer_id(),
        Some(expected_current)
    );
    let buffer = eval
        .edit
        .buffers
        .get(destination)
        .expect("destination survives");
    assert_eq!(
        buffer.buffer_string(),
        "PRE!abSUFFIX",
        "decoded text and hook edit survive"
    );
    let undo = buffer.get_undo_list();
    assert!(
        !undo.is_t(),
        "post-read panic must restore destination undo"
    );
    assert!(
        list_to_vec(&undo)
            .expect("restored undo list")
            .contains(&Value::fixnum(424242))
    );
    assert!(
        eval.edit
            .buffers
            .get(other)
            .expect("other survives")
            .get_undo_list()
            .is_nil()
    );
}

#[test]
fn object_postread_native_panic_restores_undo_and_caller() {
    actual_destination_postread_panic_cleanup(DestinationCase::Object);
}

#[test]
fn file_gap_postread_native_panic_preserves_destination_cleanup() {
    actual_destination_postread_panic_cleanup(DestinationCase::FileGap);
}
