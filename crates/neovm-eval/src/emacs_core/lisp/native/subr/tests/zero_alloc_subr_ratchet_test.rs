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

const EVAL_SUBRS_VEC_RATCHET: usize = 0;
const EVAL_SUBRS_CONTEXT_VEC_RATCHET: usize = 0;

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
fn subr_fn_has_no_legacy_vec_variants_and_variadic_is_unbounded() {
    use crate::emacs_core::eval::subr_abi::SubrFn;
    use crate::emacs_core::subr::SubrSpec;

    // Exhaustive match without a wildcard: re-introducing any `Vec<Value>`
    // variant (`SubrFn::Many`, `SubrFn::ManyNoContext`) fails to compile here.
    fn assert_subr_fn_zero_alloc(f: SubrFn) {
        match f {
            SubrFn::ManySlice(_)
            | SubrFn::A0(_)
            | SubrFn::A1(_)
            | SubrFn::A2(_)
            | SubrFn::A3(_)
            | SubrFn::A4(_)
            | SubrFn::A5(_)
            | SubrFn::A6(_)
            | SubrFn::A7(_)
            | SubrFn::A8(_) => {}
        }
    }

    fn probe(
        _ctx: &mut crate::emacs_core::eval::Context,
        _args: &[neovm_value::value::Value],
    ) -> neovm_value::error::EvalResult {
        Ok(neovm_value::value::Value::NIL)
    }
    let spec = SubrSpec::variadic("probe", probe, 0);
    assert_eq!(spec.arity().max(), None);
    assert_subr_fn_zero_alloc(spec.function().expect("variadic subr has a function"));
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

    let context_vec_count = source
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("//")
                && (line.contains("NativeFn::ContextVec")
                    || line.contains("NativeFn::PureVec")
                    || line.contains("NativeFn::NoContextVec"))
        })
        .count();
    assert!(
        context_vec_count <= EVAL_SUBRS_CONTEXT_VEC_RATCHET,
        "eval/subrs.rs introduced new `NativeFn::*Vec` specs: found {context_vec_count}, ratchet ceiling is {EVAL_SUBRS_CONTEXT_VEC_RATCHET}. Use `SubrSpec::fixed*` or `NativeFn::ContextSlice` instead."
    );
    assert_eq!(
        context_vec_count, EVAL_SUBRS_CONTEXT_VEC_RATCHET,
        "eval/subrs.rs reduced `NativeFn::*Vec` specs to {context_vec_count}; lower EVAL_SUBRS_CONTEXT_VEC_RATCHET to {context_vec_count} to lock in the gain"
    );
}

#[test]
fn eval_batch_subr_registrars_have_zero_vec_wrappers_and_zero_context_vec_specs() {
    let registrars = [
        "src/emacs_core/lisp/native/builtins/file_notify/subrs.rs",
        "src/emacs_core/lisp/native/builtins/lcms/subrs.rs",
        "src/emacs_core/runtime/data/subrs.rs",
    ];
    let mut offenders = Vec::new();
    for rel in registrars {
        let path = crate_root().join(rel);
        let source = fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        for (idx, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            if line.contains("::std::vec![")
                || line.contains("NativeFn::ContextVec")
                || line.contains("NativeFn::PureVec")
                || line.contains("NativeFn::NoContextVec")
            {
                offenders.push(format!("{rel}:{}: {trimmed}", idx + 1));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "neovm-eval batch subr registrars must not allocate temporary `::std::vec![` buffers or register `NativeFn::*Vec` specs:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn workspace_builtins_have_zero_vec_value_arg_signatures() {
    let crates_dir = crate_root()
        .parent()
        .expect("crates/ directory")
        .to_path_buf();
    let target_crates = [
        "neovm-value",
        "neovm-eval",
        "neovm-edit",
        "neovm-text",
        "neovm-display",
        "neovm-system",
        "neovm-core",
    ];
    let mut offenders = Vec::new();
    for krate in target_crates {
        let src_dir = crates_dir.join(krate).join("src");
        let mut files = Vec::new();
        collect_prod_rs_files(&src_dir, &mut files);
        files.sort();
        for path in files {
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
            let lines: Vec<&str> = source.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let trimmed = lines[i].trim_start();
                if trimmed.starts_with("//") {
                    i += 1;
                    continue;
                }
                if let Some(after_fn) = trimmed.split("fn builtin_").nth(1) {
                    let fn_name_end = after_fn
                        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .unwrap_or(after_fn.len());
                    let fn_name = format!("builtin_{}", &after_fn[..fn_name_end]);
                    // Collect the function signature up to the opening `{` or `;`.
                    let mut sig = String::from(trimmed);
                    let mut j = i;
                    while !sig.contains('{') && !sig.contains(';') && j + 1 < lines.len() {
                        j += 1;
                        sig.push(' ');
                        sig.push_str(lines[j].trim());
                    }
                    let params = sig.split('{').next().unwrap_or(&sig);
                    if params.contains("args: Vec<Value>")
                        || params.contains("args: Vec<neovm_value::value::Value>")
                        || params.contains("args: Vec<TaggedValue>")
                    {
                        let rel = path.strip_prefix(&crates_dir).unwrap_or(&path);
                        offenders.push(format!("{}:{}: fn {fn_name}", rel.display(), i + 1));
                    }
                }
                i += 1;
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "production `fn builtin_*` functions across workspace crates must take `&[Value]` or direct typed `Value` parameters, never `args: Vec<Value>`:\n{}",
        offenders.join("\n")
    );
}
