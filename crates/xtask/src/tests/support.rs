#![expect(clippy::disallowed_methods, reason = "test scratch under tempdir")]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::*;
use neomacs_test_env::TestScratchDir;

pub(super) fn parse_options(args: &[&str]) -> FreshBuildOptions {
    // Hermetic: the parser's environment inputs are injected, so an ambient
    // CARGO_TARGET_DIR (the P2 baseline's path-test failure) cannot change
    // the expected `/repo/target/<profile>` result.
    FreshBuildOptions::parse_with_env(
        PathBuf::from("/repo"),
        args.iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap()
}

/// A minimal Lisp tree for `--check`: `lisp/Makefile.in`, `lisp/loadup.el`,
/// and whatever sources the test adds under `lisp/`.
pub(super) fn check_fixture(makefile: &str) -> (TestScratchDir, PathBuf) {
    let root = test_temp_dir();
    let lisp = root.join("lisp");
    fs::create_dir_all(&lisp).unwrap();
    fs::write(lisp.join("Makefile.in"), makefile).unwrap();
    fs::write(lisp.join("loadup.el"), "").unwrap();
    (root, lisp)
}

pub(super) fn check_options(root: &Path) -> FreshBuildOptions {
    FreshBuildOptions::parse_with_env(
        root.to_path_buf(),
        ["--check"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap()
}

pub(super) fn write_fresh_elc(source: &Path) {
    write_elc_newer_than(source, source);
}

pub(super) fn write_file_newer_than(path: &Path, contents: &str, older: &Path) {
    let older_mtime = fs::metadata(older).unwrap().modified().unwrap();
    for attempt in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(path, format!("{contents} {attempt}\n")).unwrap();
        if fs::metadata(path).unwrap().modified().unwrap() > older_mtime {
            return;
        }
    }
    panic!(
        "{} did not become newer than {}",
        path.display(),
        older.display()
    );
}

pub(super) fn test_temp_dir() -> TestScratchDir {
    TestScratchDir::new_in(repository_root().join("tmp"), "xtask-tests")
        .expect("create xtask test scratch")
}

pub(super) fn write_elc_newer_than(source: &Path, older: &Path) {
    let older_mtime = fs::metadata(older).unwrap().modified().unwrap();
    let elc = source.with_extension("elc");
    for attempt in 0..200 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        fs::write(&elc, format!("elc {attempt}\n")).unwrap();
        let elc_mtime = fs::metadata(&elc).unwrap().modified().unwrap();
        if elc_mtime > older_mtime {
            return;
        }
    }
    panic!(
        "{} did not become newer than {}",
        elc.display(),
        older.display()
    );
}

/// Count `.elc` under ROOT whose `.el` sibling is strictly newer -- the same
/// predicate `neovm-core`'s `stale_lisp_bytecode` and GNU's `%.elc: %.el` use.
pub(super) fn stale_bytecode_count(root: &Path) -> usize {
    let mut compiled = Vec::new();
    collect_lisp_bytecode_files(root, &mut compiled).unwrap();
    compiled
        .into_iter()
        .filter(|path| {
            let source = path.with_extension("el");
            let Ok(source_mtime) = fs::metadata(&source).and_then(|meta| meta.modified()) else {
                return false;
            };
            let Ok(compiled_mtime) = fs::metadata(path).and_then(|meta| meta.modified()) else {
                return false;
            };
            source_mtime > compiled_mtime
        })
        .count()
}

pub(super) fn write_matching_bootstrap_stamp(options: &FreshBuildOptions) {
    let paths = pipeline_paths(options);
    fs::create_dir_all(paths.final_bin.parent().unwrap()).unwrap();
    if !paths.final_bin.exists() {
        fs::write(&paths.final_bin, b"fake neomacs binary\n").unwrap();
    }
    let fingerprint = bootstrap_inputs::compute_fingerprint(options, &paths).unwrap();
    neomacs_test_env::fresh_build_stamp::write_stamp_with_bootstrap_inputs(
        &paths.final_bin,
        &paths.lisp_root,
        &fingerprint,
    )
    .unwrap();
}

/// Build a hermetic repo fixture with NO `.git` directory, fresh Lisp bytecode,
/// generated outputs, bootstrap-sensitive Rust/reference inputs, and a matching
/// `v2` fresh-build stamp.
pub(super) fn bootstrap_escalation_fixture()
-> (TestScratchDir, PathBuf, FreshBuildOptions, PipelinePaths) {
    let (root, lisp) = check_fixture("COMPILE_FIRST =\nMAIN_FIRST =\n");
    write_fresh_elc(&lisp.join("loadup.el"));
    fs::write(lisp.join("leaf.el"), "(provide 'leaf)\n").unwrap();
    write_fresh_elc(&lisp.join("leaf.el"));
    fs::write(
        lisp.join("cus-load.el"),
        ";; generated custom -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::write(
        lisp.join("finder-inf.el"),
        ";; generated finder -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::create_dir_all(lisp.join("leim/quail")).unwrap();
    fs::write(lisp.join("leim/quail/Punct.el"), ";; generated leim\n").unwrap();
    write_fresh_elc(&lisp.join("leim/quail/Punct.el"));
    fs::write(
        lisp.join("leim/leim-list.el"),
        ";; generated leim list -*- no-byte-compile: t -*-\n",
    )
    .unwrap();
    fs::create_dir_all(lisp.join("cedet/semantic/bovine")).unwrap();
    fs::write(
        lisp.join("cedet/semantic/bovine/c-by.el"),
        ";; generated semantic\n",
    )
    .unwrap();
    write_fresh_elc(&lisp.join("cedet/semantic/bovine/c-by.el"));

    // Bootstrap-sensitive Rust inputs across xtask, build.rs, pdump, and *generated*.rs.
    let xtask_src = root.join("crates/xtask/src/main.rs");
    fs::create_dir_all(xtask_src.parent().unwrap()).unwrap();
    fs::write(&xtask_src, "// xtask generator v1\n").unwrap();

    let core_build_rs = root.join("crates/neovm-core/build.rs");
    fs::create_dir_all(core_build_rs.parent().unwrap()).unwrap();
    fs::write(&core_build_rs, "// neovm-core build.rs v1\n").unwrap();

    let pdump_src = root.join("crates/neovm-eval/src/emacs_core/runtime/pdump/mod.rs");
    fs::create_dir_all(pdump_src.parent().unwrap()).unwrap();
    fs::write(&pdump_src, "// pdump v1\n").unwrap();

    let generated_rs = root.join("crates/neovm-eval/src/upper_subrs.generated.rs");
    fs::create_dir_all(generated_rs.parent().unwrap()).unwrap();
    fs::write(&generated_rs, "// upper subrs v1\n").unwrap();

    // Reference inputs read by the generators.
    let leim_ext = root.join("leim/leim-ext.el");
    fs::create_dir_all(leim_ext.parent().unwrap()).unwrap();
    fs::write(&leim_ext, ";; leim ext v1\n").unwrap();

    let grammar = root.join("admin/grammars/c.by");
    fs::create_dir_all(grammar.parent().unwrap()).unwrap();
    fs::write(&grammar, ";; c.by v1\n").unwrap();

    let cus_dep = lisp.join("cus-dep.el");
    fs::write(&cus_dep, ";; cus-dep v1\n").unwrap();
    write_fresh_elc(&cus_dep);

    let unidata_src = root.join("admin/unidata/UnicodeData.txt");
    fs::create_dir_all(unidata_src.parent().unwrap()).unwrap();
    fs::write(&unidata_src, "0041;LATIN CAPITAL LETTER A\n").unwrap();

    let options = FreshBuildOptions::parse_with_env(
        root.path().to_path_buf(),
        ["--release"].into_iter().map(OsString::from),
        ParseEnv::default(),
    )
    .unwrap();
    let paths = pipeline_paths(&options);
    assert!(
        !root.join(".git").exists(),
        "escalation must work without a .git directory"
    );
    write_matching_bootstrap_stamp(&options);
    (root, lisp, options, paths)
}
