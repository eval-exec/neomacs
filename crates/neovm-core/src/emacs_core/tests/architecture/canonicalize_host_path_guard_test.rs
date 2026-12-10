//! Architecture guard: a production `canonicalize` ident is forbidden outside
//! `neovm-value`'s `host_path` seam.
//!
//! On Windows, `std::fs::canonicalize` returns verbatim `\\?\` paths that leak
//! into Lisp variables (`data-directory`, `exec-directory`, `shell-file-name`,
//! `load-path`, `pdumper-stats`) as `//?/C:/...` unless simplified under the
//! round-trip rules in `canonicalize_host_path`. Routing every production
//! canonicalization through that seam closes the leak.
//!
//! This scanner does not use the shared `LOWER_CRATES` list in
//! `production_source_roots.rs`. Widening that list would make every other
//! architecture scanner walk the new trees. The list below is this guard's
//! own product-crate walk: every `crates/<crate>/src` except the named
//! harness and tooling crates.

use std::path::Path;

use syn::visit::Visit;

use super::architecture_production_source_roots::{ProductionSourceFile, crates_dir};

const SEAM_OWNER_SUFFIX: &str = "neovm-value/src/system_vocab/host_path.rs";

/// Harness and tooling crates. Their `src/` is not editor product code.
/// `neovm-oracle-tests` is an oracle harness; it is not in the shared
/// production-root exclusion comment because that comment predates this walk.
const EXCLUDED_CRATES: &[&str] = &[
    "xtask",
    "neomacs-perf",
    "neomacs-diagnostics",
    "neomacs-gui-tests",
    "neomacs-tui-tests",
    "neomacs-melpa-tests",
    "neomacs-melpa-test-support",
    "neomacs-test-env",
    "neomacs-test-oracle",
    "neomacs-parity-reference",
    "neovm-oracle-tests",
];

/// Named production files that contain a `canonicalize` ident which is not
/// `std::fs::canonicalize` / `Path::canonicalize`, or that cannot take the
/// seam without pulling `neovm-value` into a fixture crate.
///
/// Each reason must stay true. The guard reads the file and requires the
/// finder to still report a hit, so a deleted call fails the exemption.
const ALLOWED_EXCEPTIONS: &[(&str, &str)] = &[
    (
        "neomacs-display-runtime/src/backend/wgpu/drm_device.rs",
        "Linux-only DRM sysfs resolver (`#[cfg(target_os = \"linux\")]` on the module). It reads only the node's file_name and never returns that path to Lisp",
    ),
    (
        "neomacs-infra/src/config_env/package_state.rs",
        "Straight-build fixture discovery. Both sides of the prefix compare are canonicalized, and only a repository directory name is kept. neomacs-infra does not depend on neovm-value",
    ),
    (
        "neomacs-renderer-wgpu/src/svg.rs",
        "SVG href confinement. The base directory and the candidate are both canonicalized before starts_with, then the file is read as bytes and the path is not returned to Lisp. neomacs-renderer-wgpu does not depend on neovm-value",
    ),
    (
        "neomacs-display-protocol/src/tty_palette.rs",
        "TtyPalette::canonicalize is tty-color-canonicalize (case-fold a color name). It does not touch the filesystem",
    ),
];

fn has_cfg_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let mut is_test = false;
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("test") {
                is_test = true;
            }
            Ok(())
        });
        is_test
    })
}

fn token_stream_has_canonicalize(stream: &proc_macro2::TokenStream) -> bool {
    stream.clone().into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => ident == "canonicalize",
        proc_macro2::TokenTree::Group(group) => token_stream_has_canonicalize(&group.stream()),
        proc_macro2::TokenTree::Punct(_) | proc_macro2::TokenTree::Literal(_) => false,
    })
}

struct CanonicalizeFinder {
    violations: Vec<String>,
}

impl<'ast> Visit<'ast> for CanonicalizeFinder {
    fn visit_item_mod(&mut self, node: &'ast syn::ItemMod) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_mod(self, node);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        syn::visit::visit_item_fn(self, node);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "canonicalize")
        {
            let rendered = path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            self.violations.push(rendered);
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_use_name(&mut self, node: &'ast syn::UseName) {
        if node.ident == "canonicalize" {
            self.violations.push("use canonicalize".to_string());
        }
        syn::visit::visit_use_name(self, node);
    }

    fn visit_use_rename(&mut self, node: &'ast syn::UseRename) {
        if node.ident == "canonicalize" {
            self.violations
                .push(format!("use canonicalize as {}", node.rename));
        }
        syn::visit::visit_use_rename(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if node.method == "canonicalize" {
            self.violations.push(".canonicalize()".to_string());
        }
        syn::visit::visit_expr_method_call(self, node);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if token_stream_has_canonicalize(&mac.tokens) {
            let name = mac
                .path
                .segments
                .last()
                .map(|segment| segment.ident.to_string())
                .unwrap_or_else(|| "macro".to_string());
            self.violations.push(format!("{name}!(...canonicalize...)"));
        }
        syn::visit::visit_macro(self, mac);
    }
}

/// Parse `source` and return every raw `canonicalize` hit the finder reports.
pub(super) fn raw_canonicalize_violations(source: &str) -> syn::Result<Vec<String>> {
    let parsed = syn::parse_file(source)?;
    let mut finder = CanonicalizeFinder {
        violations: Vec::new(),
    };
    finder.visit_file(&parsed);
    Ok(finder.violations)
}

fn collect_rs_files(
    files: &mut Vec<ProductionSourceFile>,
    crate_dir: &str,
    src: &Path,
    dir: &Path,
) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|error| {
        panic!("read {}: {error}", dir.display());
    });
    for entry in entries {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            collect_rs_files(files, crate_dir, src, &path);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path
                .strip_prefix(src)
                .unwrap_or_else(|_| panic!("{} lives under {}", path.display(), src.display()))
                .to_string_lossy()
                .replace('\\', "/");
            files.push(ProductionSourceFile {
                crate_dir: crate_dir.to_owned(),
                path,
                relative,
            });
        }
    }
}

/// Every `*.rs` file under `crates/<product>/src`, skipping harness crates.
fn canonicalize_guard_files() -> Vec<ProductionSourceFile> {
    let crates = crates_dir();
    for name in EXCLUDED_CRATES {
        assert!(
            crates.join(name).is_dir(),
            "excluded crate {name} is missing under crates/; the exclusion is stale"
        );
    }
    let mut files = Vec::new();
    let entries = std::fs::read_dir(&crates).unwrap_or_else(|error| {
        panic!("read {}: {error}", crates.display());
    });
    for entry in entries {
        let path = entry.expect("crate entry").path();
        if !path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("crate directory name")
            .to_owned();
        if EXCLUDED_CRATES.contains(&name.as_str()) {
            continue;
        }
        let src = path.join("src");
        if src.is_dir() {
            collect_rs_files(&mut files, &name, &src, &src);
        }
    }
    files.sort_by_key(ProductionSourceFile::workspace_relative);
    files
}

#[test]
fn architecture_canonicalize_host_path_guard() {
    let files = canonicalize_guard_files();
    for (relative, reason) in ALLOWED_EXCEPTIONS {
        assert!(
            !reason.is_empty(),
            "{relative} exemption has an empty reason"
        );
        assert!(
            files
                .iter()
                .any(|file| file.workspace_relative() == *relative),
            "exemption {relative} is outside the product-crate walk"
        );
        let path = crates_dir().join(relative);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read exempted {relative}: {error}"));
        let hits = raw_canonicalize_violations(&source)
            .unwrap_or_else(|error| panic!("parse exempted {relative}: {error}"));
        assert!(
            !hits.is_empty(),
            "stale exemption {relative}: finder found no canonicalize hit ({reason})"
        );
    }

    let mut saw_seam_owner = false;
    let mut unexpected = Vec::new();

    for file in files {
        if file.is_test_path() {
            continue;
        }
        let relative = file.workspace_relative();
        if relative == SEAM_OWNER_SUFFIX {
            saw_seam_owner = true;
            continue;
        }
        if ALLOWED_EXCEPTIONS
            .iter()
            .any(|(allowed, _)| relative == *allowed)
        {
            continue;
        }

        let source = std::fs::read_to_string(&file.path).unwrap_or_else(|error| {
            panic!("read {}: {error}", file.path.display());
        });
        if !source.contains("canonicalize") {
            continue;
        }
        let hits = raw_canonicalize_violations(&source).unwrap_or_else(|error| {
            panic!("parse {relative}: {error}");
        });
        for hit in hits {
            unexpected.push(format!("{relative}: {hit}"));
        }
    }

    assert!(
        saw_seam_owner,
        "guard did not visit seam owner {SEAM_OWNER_SUFFIX}"
    );
    assert!(
        unexpected.is_empty(),
        "production code must call neovm_value::system_vocab::host_path::canonicalize_host_path instead of raw canonicalize:\n{}",
        unexpected.join("\n")
    );
}
