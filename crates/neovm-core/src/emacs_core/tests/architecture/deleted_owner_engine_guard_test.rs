//! Architecture guard: the deleted second owner engine stays deleted (PVM
//! step 4).
//!
//! A parallel owner has one engine, the serial byte-code VM's owner mode. A
//! body that engine cannot run is refused whole to the owner's serial ticket
//! (`OwnerEntryRefusal`). The deleted engine (`VmExec`), its frame arena
//! (`FrameArena`) and the choice between the two engines (`OwnerEngine`)
//! must not come back under those names.
//!
//! Scope: every Rust source every workspace member (the root `Cargo.toml`'s
//! `members`) compiles or tests, production and test alike: the `.rs` files
//! under its `src/`, `tests/`, `benches/`, `examples/` and `build_support/`
//! (the build script's modules), the `.inc` files there (pulled in by
//! `include!`, e.g. the generated effect inventory), and its `build.rs`.
//! `target/` directories (a nested test crate's build output) are skipped.
//! For `neovm-eval`, the engine's former home, each of `src/`, `tests/`,
//! `build_support/` and `build.rs` must exist, so a moved tree fails the
//! guard instead of leaving it blind. The scan tokenizes each file and
//! matches Rust identifiers (including those inside macro bodies). Comments
//! are not tokens and doc comments are string literals, so history prose
//! ("the deleted VmExec") is not a match.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{TokenStream, TokenTree};

use super::architecture_production_source_roots::production_source_root;

/// The identifiers the deleted engine owned.
const DELETED_ENGINE_IDENTIFIERS: [&str; 3] = ["VmExec", "FrameArena", "OwnerEngine"];

/// The extensions of the files the scan reads: Rust modules and the
/// fragments `include!` pastes into them.
const SCANNED_EXTENSIONS: [&str; 2] = ["rs", "inc"];

fn is_scanned(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| SCANNED_EXTENSIONS.contains(&extension))
}

fn source_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            source_files(&path, files);
        } else if is_scanned(&path) {
            files.push(path);
        }
    }
}

/// Every file of the scan's scope under `crate_root`. Each part of the scope
/// must exist, so a moved tree fails the guard instead of leaving it blind.
fn crate_source_files(crate_root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for directory in ["src", "tests", "build_support"] {
        let directory = crate_root.join(directory);
        assert!(
            directory.is_dir(),
            "the scan covers {}",
            directory.display()
        );
        source_files(&directory, &mut files);
    }
    let build_script = crate_root.join("build.rs");
    assert!(
        build_script.is_file(),
        "the scan covers {}",
        build_script.display()
    );
    files.push(build_script);
    files
}

/// Every deleted-engine identifier in `stream`, with its line.
fn deleted_identifiers(stream: TokenStream, hits: &mut Vec<(usize, String)>) {
    for token in stream {
        match token {
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                let name = name.strip_prefix("r#").unwrap_or(&name);
                if DELETED_ENGINE_IDENTIFIERS.contains(&name) {
                    hits.push((ident.span().start().line, name.to_owned()));
                }
            }
            TokenTree::Group(group) => deleted_identifiers(group.stream(), hits),
            TokenTree::Punct(_) | TokenTree::Literal(_) => {}
        }
    }
}

/// The deleted-engine identifiers in one file's source. A file that does not
/// tokenize fails the scan (fail closed): its identifiers cannot be read.
fn scan_source(source: &str) -> Result<Vec<(usize, String)>, String> {
    let stream = TokenStream::from_str(source).map_err(|error| error.to_string())?;
    let mut hits = Vec::new();
    deleted_identifiers(stream, &mut hits);
    Ok(hits)
}

/// Every file of the scan's scope in one workspace member: the parts of
/// the scope it has.
fn member_source_files(crate_root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for directory in ["src", "tests", "benches", "examples", "build_support"] {
        let directory = crate_root.join(directory);
        if directory.is_dir() {
            source_files(&directory, &mut files);
        }
    }
    let build_script = crate_root.join("build.rs");
    if build_script.is_file() {
        files.push(build_script);
    }
    files
}

/// The workspace members the root `Cargo.toml` lists, as directories.
fn workspace_members(workspace_root: &Path) -> Vec<PathBuf> {
    let manifest = std::fs::read_to_string(workspace_root.join("Cargo.toml"))
        .unwrap_or_else(|error| panic!("read the workspace manifest: {error}"));
    let start = manifest
        .find("\nmembers = [")
        .expect("the workspace manifest lists its members");
    let list = &manifest[start..];
    let list = &list[..list.find(']').expect("the members list ends")];
    list.split('"')
        .skip(1)
        .step_by(2)
        .map(|member| workspace_root.join(member))
        .collect()
}

/// The deleted-engine identifiers in every file of the scan's scope under
/// `crate_root`, as `path:line: name` relative to `crate_root`.
fn scan_crate(crate_root: &Path) -> (usize, BTreeSet<String>) {
    scan_files(crate_root, &crate_source_files(crate_root))
}

/// The deleted-engine identifiers in FILES, as `path:line: name` relative to
/// `crate_root`.
fn scan_files(crate_root: &Path, files: &[PathBuf]) -> (usize, BTreeSet<String>) {
    let mut offenders = BTreeSet::new();
    for path in files {
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let hits = scan_source(&source)
            .unwrap_or_else(|error| panic!("tokenize {}: {error}", path.display()));
        for (line, name) in hits {
            let relative = path
                .strip_prefix(crate_root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            offenders.insert(format!("{relative}:{line}: {name}"));
        }
    }
    (files.len(), offenders)
}

#[test]
fn architecture_no_source_names_the_deleted_owner_engine() {
    let src = production_source_root("neovm-eval").src;
    let crate_root = src.parent().expect("src/ lives in the crate directory");
    let files = crate_source_files(crate_root);
    assert!(
        files.len() > 100,
        "the scan reads the neovm-eval tree: {} files under {}",
        files.len(),
        crate_root.display()
    );
    for expected in [
        "src/emacs_core/lisp/native/subr/effect_inventory.inc",
        "build.rs",
    ] {
        assert!(
            files.contains(&crate_root.join(expected)),
            "the scan reads {expected}"
        );
    }
    assert!(
        files
            .iter()
            .any(|path| path.starts_with(crate_root.join("tests"))),
        "the scan reads the crate's tests/ tree"
    );
    let workspace_root = crate_root
        .parent()
        .and_then(Path::parent)
        .expect("the crate lives in crates/ under the workspace root");
    let members = workspace_members(workspace_root);
    assert!(
        members.len() > 20
            && members.contains(&crate_root.to_path_buf())
            && members
                .iter()
                .all(|member| member.join("Cargo.toml").is_file()),
        "the scan reads every workspace member: {members:?}"
    );
    let mut files = files;
    for member in members.iter().filter(|member| *member != crate_root) {
        files.extend(member_source_files(member));
    }
    assert!(
        files
            .iter()
            .any(|path| path.starts_with(workspace_root.join("crates/neovm-core/src"))),
        "the scan reads the other members' trees"
    );
    let (_, offenders) = scan_files(workspace_root, &files);
    assert!(
        offenders.is_empty(),
        "PVM step 4 deleted the second owner engine: a parallel owner runs on the \
         serial VM's owner mode, and a body it cannot run is refused whole to the \
         owner's ticket (`OwnerEntryRefusal`). These sources name the deleted engine \
         again: {offenders:?}"
    );
}

/// The scan sees an identifier in code and in a macro body, and ignores the
/// same word in a line comment, a doc comment and a string literal.
#[test]
fn the_deleted_engine_scan_matches_identifiers_not_prose() {
    let planted = r##"
        //! The deleted VmExec ran here once.
        /// History: `FrameArena` and `OwnerEngine` were deleted.
        fn run() {
            // the deleted VmExec
            let _ = "VmExec FrameArena OwnerEngine";
            let _ = VmExec::new();
            vec![r#FrameArena];
        }
        enum OwnerEngine {}
    "##;
    let hits = scan_source(planted).expect("tokenize the planted source");
    let names: Vec<_> = hits.iter().map(|(_, name)| name.as_str()).collect();
    assert_eq!(names, ["VmExec", "FrameArena", "OwnerEngine"]);
    assert!(scan_source("fn broken() { (").is_err(), "fail closed");
}

/// The scope reaches past `src/*.rs`: a planted crate whose only offenders
/// sit in an `include!`d `.inc` fragment, its `build.rs`, a `build_support/`
/// module and a `tests/` file reports all four, and ignores a file of
/// another extension.
#[test]
fn the_deleted_engine_scan_reads_inc_build_and_tests_files() {
    let scratch = neomacs_test_env::TestScratchDir::new("deleted_engine_scan_scope")
        .expect("create the planted crate's scratch directory");
    let root = scratch.path().to_path_buf();
    for directory in [
        root.join("src"),
        root.join("build_support"),
        root.join("tests"),
    ] {
        std::fs::create_dir_all(&directory)
            .unwrap_or_else(|error| panic!("create {}: {error}", directory.display()));
    }
    let planted = [
        (
            root.join("src").join("lib.rs"),
            "include!(\"table.inc\");\nfn clean() {}\n",
        ),
        (
            root.join("src").join("table.inc"),
            "static TABLE: &[VmExec] = &[];\n",
        ),
        (
            root.join("src").join("notes.txt"),
            "VmExec FrameArena OwnerEngine\n",
        ),
        (root.join("build.rs"), "fn main() { let _ = FrameArena; }\n"),
        (
            root.join("build_support").join("gen.rs"),
            "enum OwnerEngine {}\n",
        ),
        (
            root.join("tests").join("row.rs"),
            "#[test]\nfn row() { VmExec::run(); }\n",
        ),
    ];
    for (path, source) in planted {
        std::fs::write(&path, source)
            .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
    }
    let (files, offenders) = scan_crate(&root);
    assert_eq!(files, 5, "two src files, build.rs, build_support/, tests/");
    assert_eq!(
        offenders.into_iter().collect::<Vec<_>>(),
        [
            "build.rs:1: FrameArena",
            "build_support/gen.rs:1: OwnerEngine",
            "src/table.inc:1: VmExec",
            "tests/row.rs:2: VmExec",
        ]
    );
}
