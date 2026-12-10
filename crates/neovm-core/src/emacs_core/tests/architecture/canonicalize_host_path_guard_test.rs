//! Architecture guard: raw `fs::canonicalize` / `Path::canonicalize` is
//! forbidden in production code outside `neovm-value`'s `host_path` seam.
//!
//! On Windows, `std::fs::canonicalize` returns verbatim `\\?\` paths that leak
//! into Lisp variables (`data-directory`, `exec-directory`, `shell-file-name`,
//! `load-path`, `pdumper-stats`) as `//?/C:/...` unless simplified under the
//! `dunce` round-trip rules. Routing every production canonicalization through
//! `neovm_value::system_vocab::host_path::canonicalize_host_path` closes that
//! recurring bug class by construction.

use syn::visit::Visit;

use super::architecture_production_source_roots::production_source_files;

const SEAM_OWNER_SUFFIX: &str = "neovm-value/src/system_vocab/host_path.rs";

/// Named production exceptions outside `neovm-value`.
///
/// Each entry must carry a concrete reason why `canonicalize_host_path` cannot
/// be used there and why a Windows `\\?\` path cannot escape to Lisp.
const ALLOWED_EXCEPTIONS: &[(&str, &str)] = &[(
    "neomacs-display-runtime/src/backend/wgpu/drm_device.rs",
    "Linux-only DRM /sys/dev/char sysfs resolver; neomacs-display-runtime does not depend on neovm-value and never compiles this path on Windows",
)];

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

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if let syn::Expr::Path(expr_path) = &*node.func {
            let last = expr_path
                .path
                .segments
                .last()
                .map(|seg| seg.ident.to_string());
            if last.as_deref() == Some("canonicalize") {
                let rendered = expr_path
                    .path
                    .segments
                    .iter()
                    .map(|seg| seg.ident.to_string())
                    .collect::<Vec<_>>()
                    .join("::");
                self.violations.push(format!("{rendered}(...)"));
            }
        }
        syn::visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast syn::ExprMethodCall) {
        if node.method == "canonicalize" {
            self.violations.push(".canonicalize()".to_string());
        }
        syn::visit::visit_expr_method_call(self, node);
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

#[test]
fn architecture_canonicalize_host_path_guard() {
    let mut saw_seam_owner = false;
    let mut unexpected = Vec::new();

    for file in production_source_files() {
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
        // Fast pre-filter before syn parsing.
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
