//! Lisp window geometry may read a redisplay publication only from
//! `chrome_height_pixels`. The display engine's own snapshot readers are
//! allowlisted by path and function. A field read, a destructure, or the
//! same function name in another file is a miss the old token scan allowed.

use std::fs;
use std::path::Path;

use syn::visit::{self, Visit};
use syn::{Expr, Member, Pat};

const LIVE_GEOMETRY: &str = "window_cmds/live_geometry.rs";
const DISPLAY_EXT: &str = "window/display_ext.rs";

#[test]
fn architecture_window_cmds_publication_reads_stay_inside_chrome_height() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/emacs_core/display/window_cmds");
    let violations = scan_production_tree(&root).expect("publication guard");
    assert!(
        violations.is_empty(),
        "publication reads outside the path allowlist:\n{}",
        violations.join("\n")
    );
}

#[test]
fn architecture_publication_guard_rejects_a_synthetic_mutation() {
    let allowed = r#"
        fn chrome_height_pixels() {
            fn published_window_regions() {
                frame.redisplay_snapshot(wid);
                let _ = &snapshot.regions;
            }
            frame.redisplay_snapshot(wid);
            published_window_regions();
        }
        fn other() {
            frame.shared_redisplay_snapshot(wid);
        }
    "#;
    assert!(
        publication_violations(LIVE_GEOMETRY, allowed)
            .expect("allowed sample")
            .is_empty(),
        "chrome and shared_redisplay_snapshot must stay legal"
    );

    for sample in [
        "fn other() { frame.redisplay_snapshot(wid); }",
        "fn other() { published_window_regions(frames, fid, wid); }",
        "fn other() { let _ = snapshot.regions.text_body; }",
        "fn chrome_height_pixels() {} fn extra() { frame.redisplay_snapshot(wid); }",
    ] {
        let violations = publication_violations(LIVE_GEOMETRY, sample).expect("mutation");
        assert!(!violations.is_empty(), "mutation was accepted:\n{sample}");
    }

    // A trait method and a semicolon prototype have no body. The scan must
    // not steal the next `{` or the enclosing `}`, and must not let the
    // prototype's name shield a later read.
    for sample in [
        "trait T { fn frame_of(self); }\nfn extra() { frame.redisplay_snapshot(wid); }",
        "fn chrome_height_pixels();\nfn extra() { frame.redisplay_snapshot(wid); }",
        "fn declared();\nfn extra() { published_window_regions(); }",
    ] {
        let violations = publication_violations(LIVE_GEOMETRY, sample).expect("declaration");
        assert!(
            !violations.is_empty(),
            "bodiless fn hid a later read:\n{sample}"
        );
    }
    assert!(
        publication_violations(LIVE_GEOMETRY, "trait T { fn frame_of(self); }")
            .expect("clean trait")
            .is_empty()
    );

    assert!(publication_violations(LIVE_GEOMETRY, "fn chrome_height_pixels() {").is_err());
    assert!(
        publication_violations(LIVE_GEOMETRY, "")
            .expect("empty")
            .is_empty()
    );
}

#[test]
fn architecture_publication_guard_rejects_alias_path_and_destructure() {
    let alias =
        "fn other() { let cache = &frame.redisplay_cache; cache.get(&wid).map(|s| &s.regions)?; }";
    assert!(
        !publication_violations(LIVE_GEOMETRY, alias)
            .expect("alias")
            .is_empty(),
        "a field alias of redisplay_cache was accepted"
    );

    let other_file = "fn chrome_height_pixels() { frame.redisplay_snapshot(wid); }";
    assert!(
        !publication_violations("window_cmds/sneaky.rs", other_file)
            .expect("other file")
            .is_empty(),
        "the function name alone was enough to allow a read"
    );

    let multiline = "fn other() {\n    let _ = snapshot\n        .regions\n        .text_body;\n    frame.shared_redisplay_snapshot(wid);\n}\n";
    assert!(
        !publication_violations(LIVE_GEOMETRY, multiline)
            .expect("multiline")
            .is_empty(),
        "a multiline regions chain was accepted"
    );
    assert!(
        publication_violations(
            LIVE_GEOMETRY,
            "fn other() { frame.shared_redisplay_snapshot(wid); }"
        )
        .expect("shared")
        .is_empty(),
        "shared_redisplay_snapshot must stay legal"
    );

    let destructure = "fn other() { let WindowDisplaySnapshot { regions, .. } = &**s; }";
    assert!(
        !publication_violations(LIVE_GEOMETRY, destructure)
            .expect("destructure")
            .is_empty(),
        "destructuring regions was accepted"
    );

    assert!(
        publication_violations(
            DISPLAY_EXT,
            "fn compute() { let _ = snapshot.regions.text_body; frame.redisplay_snapshot(id); }"
        )
        .expect("display engine reader")
        .is_empty(),
        "the display engine's own reader must stay legal"
    );
    assert!(
        !publication_violations(
            DISPLAY_EXT,
            "fn prepare_display_presentation() { frame.redisplay_snapshot(id); }"
        )
        .expect("unlisted display reader")
        .is_empty(),
        "a display_ext function outside the allowlist was accepted"
    );
}

fn scan_production_tree(root: &Path) -> Result<Vec<String>, String> {
    if !root.is_dir() {
        return Err(format!("missing window_cmds root {}", root.display()));
    }
    let mut violations = Vec::new();
    let mut files = Vec::new();
    collect_rs(root, &mut files)?;
    if files.is_empty() {
        return Err(format!("no production sources under {}", root.display()));
    }
    let display_ext = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/window/display_ext.rs");
    files.push(display_ext);
    for path in files {
        let source = fs::read_to_string(&path)
            .map_err(|error| format!("unreadable {}: {error}", path.display()))?;
        let normalized = path.to_string_lossy().replace('\\', "/");
        let found = publication_violations(&normalized, &source)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        for violation in found {
            violations.push(format!("{}: {violation}", path.display()));
        }
    }
    Ok(violations)
}

fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(dir).map_err(|error| format!("unreadable {}: {error}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("unreadable entry under {}: {error}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|name| name.to_str()) == Some("tests") {
                continue;
            }
            collect_rs(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            out.push(path);
        }
    }
    Ok(())
}

fn publication_violations(path: &str, source: &str) -> Result<Vec<String>, String> {
    let file = match syn::parse_file(source) {
        Ok(file) => file,
        Err(error) => {
            let recovered = recover_bodiless_fns(source);
            if recovered == source {
                return Err(error.to_string());
            }
            syn::parse_file(&recovered).map_err(|retry| retry.to_string())?
        }
    };
    let mut guard = PublicationGuard {
        path,
        stack: Vec::new(),
        violations: Vec::new(),
    };
    guard.visit_file(&file);
    Ok(guard.violations)
}

/// `fn name();` is not a Rust item, but the guard's contract is that a
/// prototype does not shield the next function and does not count as an
/// unclosed body. Blank those lines and parse what remains. An unclosed `{`
/// has no semicolon and still fails the parse.
fn recover_bodiless_fns(source: &str) -> String {
    let mut out = String::new();
    let mut changed = false;
    for line in source.split_inclusive('\n') {
        let body = line.trim().trim_end_matches(['\n', '\r']);
        if body.starts_with("fn ") && body.ends_with(';') && !body.contains('{') {
            changed = true;
            if line.ends_with('\n') {
                out.push('\n');
            }
        } else {
            out.push_str(line);
        }
    }
    if changed { out } else { source.to_string() }
}

struct PublicationGuard<'a> {
    path: &'a str,
    stack: Vec<String>,
    violations: Vec<String>,
}

impl PublicationGuard<'_> {
    fn allowlisted(&self) -> bool {
        let named = |name: &str| self.stack.iter().any(|got| got == name);
        if self.path.ends_with(LIVE_GEOMETRY) && named("chrome_height_pixels") {
            return true;
        }
        self.path.ends_with(DISPLAY_EXT)
            && (named("retained_tty_posn_extent")
                || named("window_part_geometry")
                || named("changed")
                || named("compute"))
    }

    fn record(&mut self, span: proc_macro2::Span, token: &str) {
        if self.allowlisted() {
            return;
        }
        self.violations
            .push(format!("line {}: {token}", span.start().line));
    }
}

impl<'ast> Visit<'ast> for PublicationGuard<'_> {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.stack.push(node.sig.ident.to_string());
        visit::visit_item_fn(self, node);
        self.stack.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.stack.push(node.sig.ident.to_string());
        visit::visit_impl_item_fn(self, node);
        self.stack.pop();
    }

    fn visit_trait_item_fn(&mut self, node: &'ast syn::TraitItemFn) {
        self.stack.push(node.sig.ident.to_string());
        visit::visit_trait_item_fn(self, node);
        self.stack.pop();
    }

    fn visit_expr(&mut self, expr: &'ast Expr) {
        match expr {
            Expr::MethodCall(call) => {
                let name = call.method.to_string();
                if name == "redisplay_snapshot" || name == "published_window_regions" {
                    self.record(call.method.span(), &name);
                }
            }
            Expr::Path(path) => {
                if let Some(segment) = path.path.segments.last() {
                    let name = segment.ident.to_string();
                    if name == "redisplay_snapshot" || name == "published_window_regions" {
                        self.record(segment.ident.span(), &name);
                    }
                }
            }
            Expr::Field(field) => {
                if let Member::Named(name) = &field.member
                    && (name == "regions" || name == "redisplay_cache")
                {
                    self.record(name.span(), &name.to_string());
                }
            }
            _ => {}
        }
        visit::visit_expr(self, expr);
    }

    fn visit_pat(&mut self, pat: &'ast Pat) {
        if let Pat::Struct(pat) = pat {
            for field in &pat.fields {
                if let Member::Named(name) = &field.member
                    && name == "regions"
                {
                    self.record(name.span(), &name.to_string());
                }
            }
        }
        visit::visit_pat(self, pat);
    }
}
