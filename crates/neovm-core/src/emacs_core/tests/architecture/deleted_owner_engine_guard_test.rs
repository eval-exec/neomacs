//! Architecture guard: the deleted second owner engine stays deleted (PVM
//! step 4).
//!
//! A parallel owner has one engine, the serial byte-code VM's owner mode. A
//! body that engine cannot run is refused whole to the owner's serial ticket
//! (`OwnerEntryRefusal`). The deleted engine (`VmExec`), its frame arena
//! (`FrameArena`) and the choice between the two engines (`OwnerEngine`)
//! must not come back under those names.
//!
//! Scope: every `.rs` file under `crates/neovm-eval/src`, production and
//! test alike. The scan tokenizes each file and matches Rust identifiers
//! (including those inside macro bodies). Comments are not tokens and doc
//! comments are string literals, so history prose ("the deleted VmExec") is
//! not a match.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use proc_macro2::{TokenStream, TokenTree};

use super::architecture_production_source_roots::production_source_root;

/// The identifiers the deleted engine owned.
const DELETED_ENGINE_IDENTIFIERS: [&str; 3] = ["VmExec", "FrameArena", "OwnerEngine"];

fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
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

#[test]
fn architecture_no_source_names_the_deleted_owner_engine() {
    let root = production_source_root("neovm-eval").src;
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    assert!(
        files.len() > 100,
        "the scan reads the neovm-eval tree: {} files under {}",
        files.len(),
        root.display()
    );
    let mut offenders = BTreeSet::new();
    for path in &files {
        let source = std::fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let hits = scan_source(&source)
            .unwrap_or_else(|error| panic!("tokenize {}: {error}", path.display()));
        for (line, name) in hits {
            let relative = path.strip_prefix(&root).unwrap_or(path);
            offenders.insert(format!("{}:{line}: {name}", relative.display()));
        }
    }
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
