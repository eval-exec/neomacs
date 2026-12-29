#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

//! File completion compares decoded characters through the buffer case table.

use super::super::*;
use crate::emacs_core::casetab_entries;
use crate::emacs_core::chartable;

fn context_with_mapping(mapped: u32, multibyte: bool) -> Context {
    crate::test_utils::init_test_tracing();
    let mut ctx = crate::test_utils::new_context();
    let standard = casetab_entries::builtin_standard_case_table(&mut ctx, &[]).unwrap();
    let table = chartable::copy_char_table(standard).unwrap();
    let up = chartable::copy_char_table(table.as_char_table_obj().unwrap().extras.as_slice()[0])
        .unwrap();
    chartable::ct_set_single(&up, b'a' as i64, Value::fixnum(mapped as i64));
    table.with_char_table_mut(|obj| obj.set_extra(0, up));
    casetab_entries::builtin_set_case_table(&mut ctx, &[table]).unwrap();
    let id = ctx.edit.buffers.current_buffer_id().unwrap();
    ctx.edit
        .buffers
        .set_buffer_multibyte_flag(id, multibyte)
        .unwrap();
    ctx
}

fn directory_with(names: &[&str]) -> (tempfile::TempDir, Value) {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        let name =
            ::neomacs_test_env::RelativeTestPath::new(name).expect("relative test fixture path");
        std::fs::write(dir.path().join(name), b"x").unwrap();
    }
    let path = Value::string(dir.path().to_str().unwrap());
    (dir, path)
}

#[test]
fn file_completion_case_table_collects_decoded_custom_prefix() {
    let mut ctx = context_with_mapping(b'X' as u32, true);
    ctx.set_variable("completion-ignore-case", Value::T);
    let (_dir, directory) = directory_with(&["a-long", "X-long", "b-long"]);
    let names =
        builtin_file_name_all_completions(&mut ctx, &[Value::string("X"), directory]).unwrap();
    let mut names: Vec<_> = list_to_vec(&names)
        .unwrap()
        .iter()
        .map(|name| name.as_utf8_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["X-long", "a-long"]);
}

#[test]
fn file_completion_case_table_unibyte_common_prefix_preserves_input_case() {
    let mut ctx = context_with_mapping(0x130, false);
    ctx.set_variable("completion-ignore-case", Value::T);
    let (_dir, directory) = directory_with(&["a-one", "0-other"]);
    let result = builtin_file_name_completion(&mut ctx, &[Value::string("0"), directory]).unwrap();
    assert_eq!(result.as_utf8_str(), Some("0-o"));
}
