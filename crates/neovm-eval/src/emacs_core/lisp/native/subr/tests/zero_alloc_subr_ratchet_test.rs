//! Architecture ratchet guarding zero-allocation fixed-arity subr dispatch.
//!
//! 1. Production `SubrSpec` descriptors under `lisp/native/builtins/` must not
//!    reintroduce `NativeFn::ContextVec` or `NativeFn::PureVec` (all 19 legacy
//!    descriptors have been migrated to `SubrSpec::fixed*` or `ContextSlice`).
//! 2. `runtime/eval/subrs.rs` must not grow its legacy `::std::vec![` wrapper
//!    count past the ratcheted ceiling. Lower `EVAL_SUBRS_VEC_RATCHET` as more
//!    builtins migrate to direct fixed-arity or `&[Value]` signatures.

use std::fs;
use std::path::{Path, PathBuf};

const EVAL_SUBRS_VEC_RATCHET: usize = 514;

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn collect_prod_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|err| panic!("read {}: {err}", dir.display()));
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("tests") {
                continue;
            }
            collect_prod_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.ends_with("_test.rs") {
                continue;
            }
            out.push(path);
        }
    }
}

#[test]
fn builtins_production_subr_specs_use_zero_alloc_dispatch() {
    let builtins_dir = crate_root().join("src/emacs_core/lisp/native/builtins");
    let mut files = Vec::new();
    collect_prod_rs_files(&builtins_dir, &mut files);
    files.sort();

    let mut offenders = Vec::new();
    for path in files {
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        for (idx, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("NativeFn::ContextVec") || line.contains("NativeFn::PureVec") {
                offenders.push(format!("{}:{}: {}", path.display(), idx + 1, trimmed));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "production SubrSpecs under lisp/native/builtins/ must use SubrSpec::fixed* or NativeFn::ContextSlice instead of ContextVec/PureVec:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn eval_subrs_fixed_arity_vec_wrapper_ratchet() {
    let subrs_path = crate_root().join("src/emacs_core/runtime/eval/subrs.rs");
    let source = fs::read_to_string(&subrs_path)
        .unwrap_or_else(|err| panic!("read {}: {err}", subrs_path.display()));
    let count = source.matches("::std::vec![").count();

    assert!(
        count <= EVAL_SUBRS_VEC_RATCHET,
        "eval/subrs.rs introduced new `::std::vec![` fixed-arity wrappers: found {count}, ratchet ceiling is {EVAL_SUBRS_VEC_RATCHET}. Use direct fixed-arity or `&[Value]` entry points instead."
    );
    assert_eq!(
        count, EVAL_SUBRS_VEC_RATCHET,
        "eval/subrs.rs reduced `::std::vec![` wrappers to {count}; lower EVAL_SUBRS_VEC_RATCHET to {count} to lock in the gain"
    );
}
