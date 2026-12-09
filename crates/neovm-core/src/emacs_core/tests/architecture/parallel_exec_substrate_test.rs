//! Source gate for the parallel owner's shared execution pieces
//! (`eval/parallel_exec`).
//!
//! Rule: the owner publishes its values under the canonical E3 root-group
//! roster only, and the module stays free of TLS and mutable statics. PVM
//! step 4 deleted the frame arena whose detachable frame kinds this gate
//! also enumerated (`FrameKind`); the serial owner's frames are its
//! `Context`.

use crate::emacs_core::eval::parallel_exec::frames::RootGroup;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::architecture_production_source_roots::production_dir_in;

fn module_dir() -> PathBuf {
    production_dir_in("neovm-eval", "emacs_core/runtime/eval/parallel_exec")
}

fn source_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("read substrate directory") {
        let path = entry.expect("substrate entry").path();
        if path.is_dir() {
            source_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

#[test]
fn architecture_root_groups_are_the_canonical_roster() {
    let canonical = RootGroup::ALL
        .iter()
        .map(|group| group.name())
        .collect::<BTreeSet<_>>();
    assert_eq!(canonical.len(), RootGroup::ALL.len(), "unique group names");
}

#[test]
fn architecture_substrate_stays_dormant() {
    let mut files = Vec::new();
    source_files(&module_dir(), &mut files);
    assert!(!files.is_empty());
    for path in files {
        let source = std::fs::read_to_string(&path).expect("read substrate source");
        assert!(
            !source.contains("thread_local!"),
            "{} must not allocate TLS",
            path.display()
        );
        assert!(
            !source.contains("static mut "),
            "{} must not declare mutable statics",
            path.display()
        );
    }
}
