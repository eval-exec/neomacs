//! Architecture guard: every production `match` over enums in
//! `neovm-eval/src/emacs_core/runtime/pdump/` must be exhaustive — no `_ =>`,
//! no catch-all binding `other =>`, and no guarded catch-all `x if ... =>`.
//!
//! GNU source contract (`a360712c9d`):
//! - `src/pdumper.c:3005-3092` (`dump_vectorlike`): GNU pins `enum pvec_type`
//!   via compile-time `#if CHECK_STRUCTS && !defined HASH_pvec_type_99104541E2`
//!   (`:3009-3011`) and switches exhaustively over every `PVEC_*` tag so adding
//!   a new heap object type forces an explicit dump decision.
//!
//! CI note: `.github/workflows/linux.yml` runs `cargo clippy` only on the five
//! frontend crates (`--no-deps`), not on `neovm-eval`. This fail-closed `syn`
//! AST guard is therefore the CI-enforced gate for `pdump/` (alongside the
//! module-level `#[cfg_attr(not(test), deny(clippy::wildcard_enum_match_arm))]`
//! attribute on `pdump/mod.rs` for local/ratchet clippy runs).

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{ExprMatch, Item, ItemMod, Pat};

use super::architecture_production_source_roots::production_source_files;
use super::architecture_transmute_guard_test::{item_attributes, test_only};

const PDUMP_PREFIX: &str = "neovm-eval/src/emacs_core/runtime/pdump/";

#[derive(Clone, Debug, PartialEq, Eq)]
enum CatchAllKind {
    Wildcard,
    Binding(String),
    GuardedBinding(String),
    GuardedWildcard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NonCatchAllClass {
    /// Numeric/char/byte/bool/str literal, range, slice of literals/bindings,
    /// or `SCREAMING_SNAKE_CASE` wire-tag constant.
    PrimitiveOrConst,
    /// At least one enum variant pattern (`Enum::Variant`, `Some(..)`, `None`,
    /// `Ok(..)`, `Err(..)`, PascalCase unit variant, or tuple containing one).
    EnumVariant,
    /// Pattern the guard cannot positively prove is a primitive/const match.
    Unclassifiable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MatchViolation {
    file: String,
    line: usize,
    reason: String,
}

fn is_screaming_const(name: &str) -> bool {
    !name.is_empty()
        && name.chars().any(|c| c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn is_pascal_variant_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_uppercase() && chars.any(|c| c.is_ascii_lowercase())
}

fn classify_catch_all(pat: &Pat, has_guard: bool) -> Option<CatchAllKind> {
    match pat {
        Pat::Guard(g) => classify_catch_all(&g.pat, true),
        Pat::Wild(_) => Some(if has_guard {
            CatchAllKind::GuardedWildcard
        } else {
            CatchAllKind::Wildcard
        }),
        Pat::Reference(r) => classify_catch_all(&r.pat, has_guard),
        Pat::Paren(p) => classify_catch_all(&p.pat, has_guard),
        Pat::Or(or) => or
            .cases
            .iter()
            .find_map(|case| classify_catch_all(case, has_guard)),
        Pat::Ident(ident) => {
            if let Some((_, subpat)) = &ident.subpat {
                return classify_catch_all(subpat, has_guard);
            }
            let name = ident.ident.to_string();
            if is_screaming_const(&name) || is_pascal_variant_ident(&name) {
                None
            } else if has_guard {
                Some(CatchAllKind::GuardedBinding(name))
            } else {
                Some(CatchAllKind::Binding(name))
            }
        }
        _ => None,
    }
}

fn combine_classes(a: NonCatchAllClass, b: NonCatchAllClass) -> NonCatchAllClass {
    match (a, b) {
        (NonCatchAllClass::EnumVariant, _) | (_, NonCatchAllClass::EnumVariant) => {
            NonCatchAllClass::EnumVariant
        }
        (NonCatchAllClass::Unclassifiable, _) | (_, NonCatchAllClass::Unclassifiable) => {
            NonCatchAllClass::Unclassifiable
        }
        (NonCatchAllClass::PrimitiveOrConst, NonCatchAllClass::PrimitiveOrConst) => {
            NonCatchAllClass::PrimitiveOrConst
        }
    }
}

fn classify_non_catch_all_pat(pat: &Pat) -> NonCatchAllClass {
    match pat {
        Pat::Guard(g) => classify_non_catch_all_pat(&g.pat),
        Pat::Lit(_) | Pat::Range(_) => NonCatchAllClass::PrimitiveOrConst,
        Pat::Reference(r) => classify_non_catch_all_pat(&r.pat),
        Pat::Paren(p) => classify_non_catch_all_pat(&p.pat),
        Pat::Or(or) => or
            .cases
            .iter()
            .map(classify_non_catch_all_pat)
            .reduce(combine_classes)
            .unwrap_or(NonCatchAllClass::Unclassifiable),
        Pat::Tuple(tuple) => {
            let mut saw_enum = false;
            let mut saw_primitive = false;
            for elem in &tuple.elems {
                match elem {
                    Pat::Wild(_) | Pat::Rest(_) => {}
                    Pat::Ident(id)
                        if id.subpat.is_none()
                            && !is_screaming_const(&id.ident.to_string())
                            && !is_pascal_variant_ident(&id.ident.to_string()) => {}
                    other => match classify_non_catch_all_pat(other) {
                        NonCatchAllClass::EnumVariant => saw_enum = true,
                        NonCatchAllClass::PrimitiveOrConst => saw_primitive = true,
                        NonCatchAllClass::Unclassifiable => {
                            return NonCatchAllClass::Unclassifiable;
                        }
                    },
                }
            }
            if saw_enum {
                NonCatchAllClass::EnumVariant
            } else if saw_primitive {
                NonCatchAllClass::PrimitiveOrConst
            } else {
                NonCatchAllClass::Unclassifiable
            }
        }
        Pat::Slice(slice) => {
            let mut saw_enum = false;
            for elem in &slice.elems {
                match elem {
                    Pat::Wild(_) | Pat::Rest(_) => {}
                    Pat::Ident(id)
                        if id.subpat.is_none()
                            && !is_screaming_const(&id.ident.to_string())
                            && !is_pascal_variant_ident(&id.ident.to_string()) => {}
                    other => match classify_non_catch_all_pat(other) {
                        NonCatchAllClass::EnumVariant => saw_enum = true,
                        NonCatchAllClass::PrimitiveOrConst => {}
                        NonCatchAllClass::Unclassifiable => {
                            return NonCatchAllClass::Unclassifiable;
                        }
                    },
                }
            }
            if saw_enum {
                NonCatchAllClass::EnumVariant
            } else {
                NonCatchAllClass::PrimitiveOrConst
            }
        }
        Pat::TupleStruct(_) => NonCatchAllClass::EnumVariant,
        Pat::Struct(s) => {
            if s.path.segments.len() >= 2 {
                NonCatchAllClass::EnumVariant
            } else {
                NonCatchAllClass::Unclassifiable
            }
        }
        Pat::Path(p) => {
            let last = p
                .path
                .segments
                .last()
                .map(|seg| seg.ident.to_string())
                .unwrap_or_default();
            if p.path.segments.len() >= 2 {
                if is_screaming_const(&last) {
                    NonCatchAllClass::PrimitiveOrConst
                } else {
                    NonCatchAllClass::EnumVariant
                }
            } else if is_screaming_const(&last) {
                NonCatchAllClass::PrimitiveOrConst
            } else if is_pascal_variant_ident(&last) {
                NonCatchAllClass::EnumVariant
            } else {
                NonCatchAllClass::Unclassifiable
            }
        }
        Pat::Ident(ident) => {
            if let Some((_, subpat)) = &ident.subpat {
                return classify_non_catch_all_pat(subpat);
            }
            let name = ident.ident.to_string();
            if is_screaming_const(&name) {
                NonCatchAllClass::PrimitiveOrConst
            } else if is_pascal_variant_ident(&name) {
                NonCatchAllClass::EnumVariant
            } else {
                NonCatchAllClass::Unclassifiable
            }
        }
        _ => NonCatchAllClass::Unclassifiable,
    }
}

struct PdumpMatchVisitor<'a> {
    file: &'a str,
    violations: Vec<MatchViolation>,
}

impl<'ast> Visit<'ast> for PdumpMatchVisitor<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        if test_only(item_attributes(item)) {
            return;
        }
        visit::visit_item(self, item);
    }

    fn visit_item_mod(&mut self, item: &'ast ItemMod) {
        if test_only(&item.attrs) {
            return;
        }
        visit::visit_item_mod(self, item);
    }

    fn visit_expr_match(&mut self, expr: &'ast ExprMatch) {
        let mut catch_alls: Vec<(usize, CatchAllKind)> = Vec::new();
        let mut non_catch_all_classes: Vec<NonCatchAllClass> = Vec::new();

        for arm in &expr.arms {
            if let Some(kind) = classify_catch_all(&arm.pat, false) {
                catch_alls.push((arm.pat.span().start().line, kind));
            } else {
                non_catch_all_classes.push(classify_non_catch_all_pat(&arm.pat));
            }
        }

        if !catch_alls.is_empty() {
            let has_enum = non_catch_all_classes
                .iter()
                .any(|c| *c == NonCatchAllClass::EnumVariant);
            let all_primitive = !non_catch_all_classes.is_empty()
                && non_catch_all_classes
                    .iter()
                    .all(|c| *c == NonCatchAllClass::PrimitiveOrConst);

            if has_enum {
                for (line, kind) in catch_alls {
                    self.violations.push(MatchViolation {
                        file: self.file.to_string(),
                        line,
                        reason: format!("non-exhaustive enum match arm ({kind:?})"),
                    });
                }
            } else if !all_primitive {
                // Fail closed: any match with a catch-all arm that cannot be
                // positively proven to dispatch purely on primitive literals or
                // wire-tag constants fails this guard.
                for (line, kind) in catch_alls {
                    self.violations.push(MatchViolation {
                        file: self.file.to_string(),
                        line,
                        reason: format!("unclassifiable match with catch-all arm ({kind:?})"),
                    });
                }
            }
        }

        visit::visit_expr_match(self, expr);
    }
}

fn scan_source(file: &str, source: &str) -> Result<Vec<MatchViolation>, String> {
    let parsed = syn::parse_file(source).map_err(|err| format!("{file}: parse failure: {err}"))?;
    let mut visitor = PdumpMatchVisitor {
        file,
        violations: Vec::new(),
    };
    visitor.visit_file(&parsed);
    Ok(visitor.violations)
}

#[test]
fn pdump_production_matches_over_enums_are_exhaustive() {
    let mut files_checked = 0usize;
    let mut violations = Vec::new();

    for file in production_source_files() {
        if file.is_test_path() {
            continue;
        }
        let relative = file.workspace_relative();
        if !relative.starts_with(PDUMP_PREFIX) {
            continue;
        }
        files_checked += 1;
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|err| panic!("failed to read {relative}: {err}"));
        match scan_source(&relative, &source) {
            Ok(file_violations) => violations.extend(file_violations),
            Err(parse_err) => panic!("fail-closed guard parse error: {parse_err}"),
        }
    }

    assert!(
        files_checked >= 10,
        "expected >= 10 pdump production files under {PDUMP_PREFIX}, scanned {files_checked}"
    );
    assert!(
        violations.is_empty(),
        "pdump exhaustive-match guard found {} violation(s):\n{}",
        violations.len(),
        violations
            .iter()
            .map(|v| format!("  {}:{}: {}", v.file, v.line, v.reason))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

#[test]
fn pdump_mod_denies_wildcard_enum_match_arm_in_production() {
    let mod_path = production_source_files()
        .into_iter()
        .find(|file| file.workspace_relative() == "neovm-eval/src/emacs_core/runtime/pdump/mod.rs")
        .map(|file| file.path)
        .expect("pdump/mod.rs must exist in production_source_files");
    let source = std::fs::read_to_string(&mod_path).expect("read pdump/mod.rs");
    assert!(
        source.contains("#![cfg_attr(not(test), deny(clippy::wildcard_enum_match_arm))]"),
        "pdump/mod.rs must carry #![cfg_attr(not(test), deny(clippy::wildcard_enum_match_arm))]"
    );
}

#[test]
fn pdump_guard_rejects_wildcard_arm_in_enum_match() {
    let src = r#"
        fn f(obj: DumpHeapObject) -> bool {
            match obj {
                DumpHeapObject::Vector(_) => true,
                _ => false,
            }
        }
    "#;
    let violations = scan_source("neg_wildcard.rs", src).expect("parses");
    assert_eq!(violations.len(), 1);
    assert!(violations[0].reason.contains("Wildcard"));
}

#[test]
fn pdump_guard_rejects_named_catch_all_binding_in_enum_match() {
    let src = r#"
        fn f(ty: VecLikeType) -> Result<(), ()> {
            match ty {
                VecLikeType::Vector => Ok(()),
                other => Err(()),
            }
        }
    "#;
    let violations = scan_source("neg_binding.rs", src).expect("parses");
    assert_eq!(violations.len(), 1);
    assert!(violations[0].reason.contains("Binding(\"other\")"));
}

#[test]
fn pdump_guard_rejects_guarded_binding_in_enum_match() {
    let src = r#"
        fn f(span: LoadedObjectSpan, flag: bool) -> bool {
            match span {
                LoadedObjectSpan::Cons(_) => true,
                x if flag => { let _ = x; false }
                LoadedObjectSpan::Float(_) => true,
            }
        }
    "#;
    let violations = scan_source("neg_guarded.rs", src).expect("parses");
    assert_eq!(violations.len(), 1);
    assert!(violations[0].reason.contains("GuardedBinding(\"x\")"));
}

#[test]
fn pdump_guard_fails_closed_on_parse_error() {
    let src = "fn broken( { match x { _ => }";
    let err = scan_source("neg_parse.rs", src).expect_err("malformed file must fail closed");
    assert!(err.contains("parse failure"));
}

#[test]
fn pdump_guard_fails_closed_on_unclassifiable_match_with_catch_all() {
    let src = r#"
        fn f(x: Mystery, p: fn(&Mystery) -> bool) -> usize {
            match x {
                a if p(&a) => 1,
                _ => 2,
            }
        }
    "#;
    let violations = scan_source("neg_unclassifiable.rs", src).expect("parses");
    assert!(!violations.is_empty());
    assert!(
        violations
            .iter()
            .all(|v| v.reason.contains("unclassifiable"))
    );
}

#[test]
fn pdump_guard_allows_primitive_wire_tag_and_exhaustive_enum_matches() {
    let src = r#"
        const EXTRA_STRING: u8 = 1;
        fn decode(tag: u8, span: LoadedObjectSpan) -> usize {
            let a = match tag {
                EXTRA_STRING => 1,
                2 | 3 => 2,
                other => other as usize,
            };
            let b = match span {
                LoadedObjectSpan::None
                | LoadedObjectSpan::Unmapped
                | LoadedObjectSpan::Cons(_)
                | LoadedObjectSpan::Float(_)
                | LoadedObjectSpan::String { .. }
                | LoadedObjectSpan::Vectorlike { .. }
                | LoadedObjectSpan::SlotsOnly(_) => 0,
            };
            a + b
        }
    "#;
    let violations = scan_source("pos.rs", src).expect("parses");
    assert!(
        violations.is_empty(),
        "unexpected violations: {violations:?}"
    );
}
