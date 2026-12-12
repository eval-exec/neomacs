//! Workspace-wide fail-closed syn source guard: forbid direct
//! `NamedTempFile::persist` / `persist_noclobber` (both method and function
//! call forms) and direct `fs::rename` calls in production sources across every
//! workspace member outside `neomacs-atomic-publish` and an explicit,
//! documented non-publication exception list.

use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

/// Non-publication `fs::rename` call sites that are intentionally excluded from
/// `neomacs-atomic-publish`, each with its reason.
const ALLOWED_RENAME_FILES: &[(&str, &str)] = &[
    (
        "crates/neovm-system/src/emacs_core/system/fileio/mod.rs",
        "Elisp `rename-file` primitive (user-level file move, not atomic artifact publication)",
    ),
    (
        "crates/neomacs-infra/src/config_env/spacemacs.rs",
        "moves generated Spacemacs state entries into the state directory",
    ),
    (
        "crates/neomacs-infra/src/pinned.rs",
        "directory-tree atomic swap helper (not a staged file)",
    ),
    (
        "crates/xtask/src/info_manuals.rs",
        "directory backup/restore (`output -> old` / `old -> output`) and inline test assertions",
    ),
];

struct PublishGuardVisitor {
    allow_rename: bool,
    hits: Vec<String>,
}

impl<'ast> Visit<'ast> for PublishGuardVisitor {
    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        let name = node.method.to_string();
        if matches!(name.as_str(), "persist" | "persist_noclobber") && node.args.len() == 1 {
            self.hits.push(format!("direct `.{name}(...)` call"));
        }
        visit::visit_expr_method_call(self, node);
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(expr_path) = &*node.func {
            let segs: Vec<String> = expr_path
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            let last = segs.last().map(String::as_str).unwrap_or("");
            if matches!(last, "persist" | "persist_noclobber") {
                self.hits.push(format!("direct `{}` call", segs.join("::")));
            } else if !self.allow_rename
                && last == "rename"
                && segs.len() >= 2
                && segs[segs.len() - 2] == "fs"
            {
                self.hits.push(format!("direct `{}` call", segs.join("::")));
            }
        }
        visit::visit_expr_call(self, node);
    }
}

fn workspace_members(workspace_root: &Path) -> Vec<String> {
    let manifest = workspace_root.join("Cargo.toml");
    let content = std::fs::read_to_string(&manifest)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", manifest.display()));
    let mut members = Vec::new();
    let mut in_members = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("members = [") {
            in_members = true;
            continue;
        }
        if in_members {
            if trimmed.starts_with(']') {
                break;
            }
            if let Some(rest) = trimmed.strip_prefix('"')
                && let Some((member, _)) = rest.split_once('"')
            {
                members.push(member.to_owned());
            }
        }
    }
    assert!(
        !members.is_empty(),
        "failed to parse workspace members from {}",
        manifest.display()
    );
    members
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("failed to read directory {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("dir entry error in {}: {e}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n == "tests" || n == "fixtures")
            {
                continue;
            }
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.ends_with("_test.rs") || name == "tests.rs" {
                continue;
            }
            out.push(path);
        }
    }
}

#[test]
fn no_direct_tempfile_persist_or_staged_rename_outside_atomic_publish_seam() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");

    let members = workspace_members(workspace_root);
    let mut violations = Vec::new();
    let mut checked_crates = 0usize;
    for member in members {
        if member == "crates/neomacs-atomic-publish" {
            continue;
        }
        let src_dir = workspace_root.join(&member).join("src");
        assert!(
            src_dir.is_dir(),
            "workspace member {member} is missing expected src directory {}",
            src_dir.display()
        );
        checked_crates += 1;
        let mut files = Vec::new();
        collect_rs_files(&src_dir, &mut files);
        for file in files {
            let rel = file
                .strip_prefix(workspace_root)
                .expect("under workspace root")
                .to_string_lossy()
                .replace('\\', "/");
            let allow_rename = ALLOWED_RENAME_FILES.iter().any(|(p, _)| *p == rel);
            let content = std::fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            let parsed = syn::parse_file(&content)
                .unwrap_or_else(|e| panic!("parse {}: {e}", file.display()));
            let mut visitor = PublishGuardVisitor {
                allow_rename,
                hits: Vec::new(),
            };
            visitor.visit_file(&parsed);
            for hit in visitor.hits {
                violations.push(format!("{rel}: {hit}"));
            }
        }
    }

    assert!(
        checked_crates >= 25,
        "expected >= 25 workspace members checked, got {checked_crates}"
    );
    assert!(
        violations.is_empty(),
        "found unguarded persist/rename calls outside neomacs-atomic-publish:\n{}",
        violations.join("\n")
    );
}
