//! Architecture guard for the `SizedChromeMetrics` / `AcceptedWindowChromeMetrics`
//! seal in `neomacs-layout-engine` (GitHub #982 r4, N5).
//!
//! Enforces with `syn` AST inspection across all production source files in
//! `crates/neomacs-layout-engine/src/`:
//! 1. `SizedChromeMetrics` has no `accepted` constructor and no `pub`/`pub(crate)`
//!    constructors (`publish` and `exhaustion` stay private/`pub(super)` inside
//!    `window_layout.rs`, and `publish` takes typed enums rather than `bool`).
//! 2. No production file outside `window_layout.rs` calls any `SizedChromeMetrics::*`
//!    constructor.
//! 3. `AcceptedWindowChromeMetrics` has no `from_retained` raw-map constructor and
//!    no `insert*` method taking raw `WindowChromeMetrics`; no production code
//!    bypasses it via `window_chrome_metrics.0.insert(...)` or
//!    `retained_window_chrome_metrics.0.insert(...)`.
//! 4. `WindowLayoutOutcome::exhaustion(..)` has at most one production call site,
//!    confined to `engine.rs` and directly guarded by
//!    `FrameAttemptMode::ExhaustionSnapshot`.

use std::path::{Path, PathBuf};

use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprCall, ExprIf, ExprMethodCall, FnArg, ImplItem, ImplItemFn, Item, ItemImpl,
    ItemMod, ReturnType, Type, Visibility,
};

fn is_cfg_test_attr(attr: &Attribute) -> bool {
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
}

fn has_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(is_cfg_test_attr)
}

fn type_contains_ident(ty: &Type, target: &str) -> bool {
    match ty {
        Type::Path(tp) => tp.path.segments.iter().any(|seg| {
            if seg.ident == target {
                return true;
            }
            match &seg.arguments {
                syn::PathArguments::AngleBracketed(args) => args.args.iter().any(|arg| match arg {
                    syn::GenericArgument::Type(inner) => type_contains_ident(inner, target),
                    _ => false,
                }),
                _ => false,
            }
        }),
        Type::Reference(r) => type_contains_ident(&r.elem, target),
        Type::Tuple(t) => t.elems.iter().any(|elem| type_contains_ident(elem, target)),
        _ => false,
    }
}

fn is_wide_visibility(vis: &Visibility) -> bool {
    match vis {
        Visibility::Public(_) => true,
        Visibility::Restricted(r) => {
            let path = r
                .path
                .segments
                .iter()
                .map(|seg| seg.ident.to_string())
                .collect::<Vec<_>>()
                .join("::");
            path == "crate"
        }
        Visibility::Inherited => false,
    }
}

fn impl_self_type_name(item_impl: &ItemImpl) -> Option<String> {
    if let Type::Path(tp) = item_impl.self_ty.as_ref() {
        tp.path.segments.last().map(|seg| seg.ident.to_string())
    } else {
        None
    }
}

fn receiver_mentions_chrome_map(expr: &Expr) -> bool {
    match expr {
        Expr::Field(field) => receiver_mentions_chrome_map(&field.base),
        Expr::Path(path) => path.path.segments.last().is_some_and(|seg| {
            let name = seg.ident.to_string();
            name == "window_chrome_metrics" || name == "retained_window_chrome_metrics"
        }),
        Expr::Reference(r) => receiver_mentions_chrome_map(&r.expr),
        Expr::Paren(p) => receiver_mentions_chrome_map(&p.expr),
        _ => false,
    }
}

fn expr_guards_exhaustion_snapshot(expr: &Expr) -> bool {
    match expr {
        Expr::Binary(bin) => {
            matches!(bin.op, syn::BinOp::Eq(_))
                && (expr_is_exhaustion_snapshot_variant(&bin.left)
                    || expr_is_exhaustion_snapshot_variant(&bin.right))
                || (matches!(bin.op, syn::BinOp::And(_))
                    && (expr_guards_exhaustion_snapshot(&bin.left)
                        || expr_guards_exhaustion_snapshot(&bin.right)))
        }
        Expr::Paren(p) => expr_guards_exhaustion_snapshot(&p.expr),
        _ => false,
    }
}

fn expr_is_exhaustion_snapshot_variant(expr: &Expr) -> bool {
    match expr {
        Expr::Path(path) => {
            let segs: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|seg| seg.ident.to_string())
                .collect();
            segs.len() >= 2
                && segs[segs.len() - 2] == "FrameAttemptMode"
                && segs[segs.len() - 1] == "ExhaustionSnapshot"
        }
        Expr::Paren(p) => expr_is_exhaustion_snapshot_variant(&p.expr),
        _ => false,
    }
}

struct ChromeSealAuditor<'a> {
    rel_path: &'a str,
    is_window_layout: bool,
    is_engine: bool,
    in_accepted_impl: bool,
    exhaustion_branch_depth: usize,
    exhaustion_call_count: usize,
    violations: Vec<String>,
}

impl<'a> ChromeSealAuditor<'a> {
    fn new(rel_path: &'a str) -> Self {
        Self {
            rel_path,
            is_window_layout: rel_path == "window_layout.rs",
            is_engine: rel_path == "engine.rs",
            in_accepted_impl: false,
            exhaustion_branch_depth: 0,
            exhaustion_call_count: 0,
            violations: Vec::new(),
        }
    }

    fn audit_sized_chrome_impl_fn(&mut self, func: &ImplItemFn) {
        if has_cfg_test(&func.attrs) {
            return;
        }
        let name = func.sig.ident.to_string();
        let returns_self = match &func.sig.output {
            ReturnType::Default => false,
            ReturnType::Type(_, ty) => {
                type_contains_ident(ty, "Self") || type_contains_ident(ty, "SizedChromeMetrics")
            }
        };
        if !returns_self {
            return;
        }
        if !self.is_window_layout {
            self.violations.push(format!(
                "{}: `SizedChromeMetrics::{name}` constructor defined outside window_layout.rs",
                self.rel_path
            ));
        }
        if name == "accepted" {
            self.violations.push(format!(
                "{}: raw `SizedChromeMetrics::accepted` constructor is forbidden",
                self.rel_path
            ));
        }
        if !matches!(name.as_str(), "publish" | "exhaustion") {
            self.violations.push(format!(
                "{}: unexpected `SizedChromeMetrics::{name}` constructor (only `publish` and `exhaustion` are allowed)",
                self.rel_path
            ));
        }
        if is_wide_visibility(&func.vis) {
            self.violations.push(format!(
                "{}: `SizedChromeMetrics::{name}` must be module-private (not `pub` or `pub(crate)`)",
                self.rel_path
            ));
        }
        if name == "publish" {
            for input in &func.sig.inputs {
                if let FnArg::Typed(pat_ty) = input
                    && type_contains_ident(&pat_ty.ty, "bool")
                {
                    self.violations.push(format!(
                        "{}: `SizedChromeMetrics::publish` must use typed enums instead of `bool`",
                        self.rel_path
                    ));
                }
            }
        }
    }

    fn audit_accepted_map_impl_fn(&mut self, func: &ImplItemFn) {
        if has_cfg_test(&func.attrs) {
            return;
        }
        let name = func.sig.ident.to_string();
        if name == "from_retained" {
            self.violations.push(format!(
                "{}: raw `AcceptedWindowChromeMetrics::from_retained` constructor is forbidden",
                self.rel_path
            ));
        }
        if name.starts_with("insert") {
            for input in &func.sig.inputs {
                if let FnArg::Typed(pat_ty) = input
                    && type_contains_ident(&pat_ty.ty, "WindowChromeMetrics")
                {
                    self.violations.push(format!(
                        "{}: `AcceptedWindowChromeMetrics::{name}` must accept `SizedChromeMetrics`, not raw `WindowChromeMetrics`",
                        self.rel_path
                    ));
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for ChromeSealAuditor<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        visit::visit_item_mod(self, node);
    }

    fn visit_item(&mut self, node: &'ast Item) {
        match node {
            Item::Fn(f) if has_cfg_test(&f.attrs) => return,
            Item::Struct(s) if has_cfg_test(&s.attrs) => return,
            Item::Enum(e) if has_cfg_test(&e.attrs) => return,
            Item::Impl(i) if has_cfg_test(&i.attrs) => return,
            Item::Mod(m) if has_cfg_test(&m.attrs) => return,
            _ => {}
        }
        visit::visit_item(self, node);
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        let self_ty = impl_self_type_name(node);
        let prev_accepted = self.in_accepted_impl;
        if self_ty.as_deref() == Some("SizedChromeMetrics") {
            for item in &node.items {
                if let ImplItem::Fn(func) = item {
                    self.audit_sized_chrome_impl_fn(func);
                }
            }
        } else if self_ty.as_deref() == Some("AcceptedWindowChromeMetrics") {
            self.in_accepted_impl = true;
            for item in &node.items {
                if let ImplItem::Fn(func) = item {
                    self.audit_accepted_map_impl_fn(func);
                }
            }
        }
        visit::visit_item_impl(self, node);
        self.in_accepted_impl = prev_accepted;
    }

    fn visit_impl_item_fn(&mut self, node: &'ast ImplItemFn) {
        if has_cfg_test(&node.attrs) {
            return;
        }
        visit::visit_impl_item_fn(self, node);
    }

    fn visit_expr_if(&mut self, node: &'ast ExprIf) {
        self.visit_expr(&node.cond);
        let guards_exhaustion = expr_guards_exhaustion_snapshot(&node.cond);
        if guards_exhaustion {
            self.exhaustion_branch_depth += 1;
        }
        self.visit_block(&node.then_branch);
        if guards_exhaustion {
            self.exhaustion_branch_depth -= 1;
        }
        if let Some((_, else_branch)) = &node.else_branch {
            self.visit_expr(else_branch);
        }
    }

    fn visit_expr_call(&mut self, node: &'ast ExprCall) {
        if let Expr::Path(expr_path) = node.func.as_ref() {
            let segs: Vec<String> = expr_path
                .path
                .segments
                .iter()
                .map(|seg| seg.ident.to_string())
                .collect();
            if segs.len() >= 2 {
                let ty_name = &segs[segs.len() - 2];
                let fn_name = &segs[segs.len() - 1];
                if ty_name == "SizedChromeMetrics" && !self.is_window_layout {
                    self.violations.push(format!(
                        "{}: direct `SizedChromeMetrics::{fn_name}(..)` call outside window_layout.rs",
                        self.rel_path
                    ));
                }
                if ty_name == "AcceptedWindowChromeMetrics" && fn_name == "from_retained" {
                    self.violations.push(format!(
                        "{}: forbidden `AcceptedWindowChromeMetrics::from_retained(..)` call",
                        self.rel_path
                    ));
                }
                if ty_name == "WindowLayoutOutcome" && fn_name == "exhaustion" {
                    self.exhaustion_call_count += 1;
                    if !self.is_engine {
                        self.violations.push(format!(
                            "{}: `WindowLayoutOutcome::exhaustion(..)` called outside engine.rs",
                            self.rel_path
                        ));
                    } else if self.exhaustion_branch_depth == 0 {
                        self.violations.push(format!(
                            "{}: `WindowLayoutOutcome::exhaustion(..)` must be guarded by `FrameAttemptMode::ExhaustionSnapshot`",
                            self.rel_path
                        ));
                    } else if self.exhaustion_call_count > 1 {
                        self.violations.push(format!(
                            "{}: duplicate `WindowLayoutOutcome::exhaustion(..)` call site in engine.rs",
                            self.rel_path
                        ));
                    }
                }
            }
        }
        visit::visit_expr_call(self, node);
    }

    fn visit_expr_method_call(&mut self, node: &'ast ExprMethodCall) {
        if !self.in_accepted_impl
            && node.method == "insert"
            && let Expr::Field(field) = node.receiver.as_ref()
            && matches!(&field.member, syn::Member::Unnamed(idx) if idx.index == 0)
            && receiver_mentions_chrome_map(&field.base)
        {
            self.violations.push(format!(
                "{}: direct `.0.insert(..)` bypass on accepted chrome metrics map",
                self.rel_path
            ));
        }
        visit::visit_expr_method_call(self, node);
    }
}

fn audit_source(rel_path: &str, source: &str) -> Vec<String> {
    let syntax =
        syn::parse_file(source).unwrap_or_else(|err| panic!("failed to parse {rel_path}: {err}"));
    let mut auditor = ChromeSealAuditor::new(rel_path);
    auditor.visit_file(&syntax);
    auditor.violations
}

fn collect_layout_engine_production_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()));
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "tests") {
                continue;
            }
            collect_layout_engine_production_files(root, &path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let rel = path
                .strip_prefix(root)
                .expect("relative path")
                .to_string_lossy()
                .replace('\\', "/");
            if rel.ends_with("_test.rs") {
                continue;
            }
            out.push((rel, path));
        }
    }
}

#[test]
fn architecture_sized_chrome_metrics_seal_holds_across_layout_engine() {
    let layout_src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/neovm-core has parent crates/")
        .join("neomacs-layout-engine")
        .join("src");
    assert!(
        layout_src.is_dir(),
        "missing layout engine source tree at {}",
        layout_src.display()
    );
    let mut files = Vec::new();
    collect_layout_engine_production_files(&layout_src, &layout_src, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut violations = Vec::new();
    for (rel, path) in files {
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()));
        violations.extend(audit_source(&rel, &source));
    }
    assert!(
        violations.is_empty(),
        "SizedChromeMetrics / AcceptedWindowChromeMetrics seal violated:\n  {}",
        violations.join("\n  ")
    );
}

#[test]
fn architecture_chrome_metrics_seal_negative_rejects_raw_constructors_and_bypass() {
    // Negative case 1: raw `SizedChromeMetrics::accepted` and `pub(crate) publish(..., bool)`
    let raw_ctor_src = r#"
        struct SizedChromeMetrics { metrics: WindowChromeMetrics }
        impl SizedChromeMetrics {
            pub(crate) const fn accepted(metrics: WindowChromeMetrics) -> Self { Self { metrics } }
            pub(crate) fn publish(metrics: WindowChromeMetrics, settled: bool) -> Option<Self> {
                settled.then_some(Self { metrics })
            }
            pub(crate) const fn exhaustion(metrics: WindowChromeMetrics) -> Self { Self { metrics } }
        }
    "#;
    let hits = audit_source("window_layout.rs", raw_ctor_src);
    assert!(
        hits.iter().any(|h| h.contains("accepted")),
        "must reject raw `accepted` constructor, got {hits:?}"
    );
    assert!(
        hits.iter().any(|h| h.contains("module-private")),
        "must reject `pub(crate)` constructors, got {hits:?}"
    );
    assert!(
        hits.iter()
            .any(|h| h.contains("typed enums instead of `bool`")),
        "must reject `bool` parameter on `publish`, got {hits:?}"
    );

    // Negative case 2: outside file calling `SizedChromeMetrics::publish` or `.0.insert`
    let bypass_src = r#"
        fn forge(window_chrome_metrics: &mut AcceptedWindowChromeMetrics, raw: WindowChromeMetrics) {
            let _ = SizedChromeMetrics::publish(raw, pass, settled);
            window_chrome_metrics.0.insert(wid, raw);
        }
    "#;
    let hits = audit_source("engine.rs", bypass_src);
    assert!(
        hits.iter()
            .any(|h| h.contains("SizedChromeMetrics::publish")),
        "must reject outside `SizedChromeMetrics::*` call, got {hits:?}"
    );
    assert!(
        hits.iter().any(|h| h.contains(".0.insert")),
        "must reject raw `.0.insert` bypass, got {hits:?}"
    );

    // Negative case 3: `AcceptedWindowChromeMetrics::from_retained` or raw `insert`
    let map_bypass_src = r#"
        impl AcceptedWindowChromeMetrics {
            fn from_retained(map: FxHashMap<DisplayWindowId, WindowChromeMetrics>) -> Self { Self(map) }
            fn insert_raw(&mut self, w: DisplayWindowId, m: WindowChromeMetrics) { self.0.insert(w, m); }
        }
    "#;
    let hits = audit_source("engine.rs", map_bypass_src);
    assert!(
        hits.iter().any(|h| h.contains("from_retained")),
        "must reject `from_retained` raw map constructor, got {hits:?}"
    );
    assert!(
        hits.iter().any(|h| h.contains("insert_raw")),
        "must reject raw `WindowChromeMetrics` insert, got {hits:?}"
    );

    // Negative case 4: `WindowLayoutOutcome::exhaustion` called outside engine.rs,
    // unguarded in engine.rs, or duplicated in engine.rs.
    let outside_exhaustion_src = r#"
        fn sneak(layout_box: WindowLayoutBox, face: EffectiveWindowDefaultFace) -> WindowLayoutOutcome {
            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                WindowLayoutOutcome::exhaustion(layout_box, face)
            } else {
                WindowLayoutOutcome::Skipped
            }
        }
    "#;
    let hits = audit_source("incremental_layout.rs", outside_exhaustion_src);
    assert!(
        hits.iter().any(|h| h.contains("called outside engine.rs")),
        "must reject `WindowLayoutOutcome::exhaustion` outside engine.rs, got {hits:?}"
    );

    let unguarded_exhaustion_src = r#"
        fn sneak(layout_box: WindowLayoutBox, face: EffectiveWindowDefaultFace) -> WindowLayoutOutcome {
            WindowLayoutOutcome::exhaustion(layout_box, face)
        }
    "#;
    let hits = audit_source("engine.rs", unguarded_exhaustion_src);
    assert!(
        hits.iter()
            .any(|h| h.contains("FrameAttemptMode::ExhaustionSnapshot")),
        "must reject unguarded `WindowLayoutOutcome::exhaustion` in engine.rs, got {hits:?}"
    );

    let duplicate_exhaustion_src = r#"
        fn two_sites(layout_box: WindowLayoutBox, face: EffectiveWindowDefaultFace) {
            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                let _ = WindowLayoutOutcome::exhaustion(layout_box, face);
            }
            if attempt_mode == FrameAttemptMode::ExhaustionSnapshot {
                let _ = WindowLayoutOutcome::exhaustion(layout_box, face);
            }
        }
    "#;
    let hits = audit_source("engine.rs", duplicate_exhaustion_src);
    assert!(
        hits.iter().any(|h| h.contains("duplicate")),
        "must reject duplicate `WindowLayoutOutcome::exhaustion` call site in engine.rs, got {hits:?}"
    );
}
