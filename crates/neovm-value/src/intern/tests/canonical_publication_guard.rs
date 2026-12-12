//! Source backstop for the slot spine's type boundary.
//!
//! `SymbolSlots` owns the `Vec<SymbolSlot>` and hands out read-only views
//! plus id-addressed setters only: no `&mut SymbolSlot`, no
//! `&mut [SymbolSlot]`, no by-value slot. Relocation and id/slot re-basing
//! are therefore unrepresentable, and `SlotCanonical`/`SymbolSlot` are
//! neither `Copy` nor `Clone`, so a whole-slot copy does not compile.
//!
//! This guard is the backstop for the newtype's own module boundary: if a
//! mutable view ever leaks back into `intern`, these source spellings would
//! reappear. The negative fixture pins every shape the scanner knows.

use std::collections::HashSet;
use std::path::Path;

use syn::visit::{self, Visit};

struct Hits {
    found: Vec<String>,
    in_symbol_slot_impl: bool,
    fresh_slots: HashSet<String>,
    canonical_places: HashSet<String>,
}

impl Hits {
    fn new() -> Self {
        Self {
            found: Vec::new(),
            in_symbol_slot_impl: false,
            fresh_slots: HashSet::new(),
            canonical_places: HashSet::new(),
        }
    }
}

impl<'ast> Visit<'ast> for Hits {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let was = self.in_symbol_slot_impl;
        self.in_symbol_slot_impl = type_is_symbol_slot(&item.self_ty);
        visit::visit_item_impl(self, item);
        self.in_symbol_slot_impl = was;
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        // `TokenStream`'s display keeps nested groups. Naming `proc_macro2`
        // would require a direct dependency; the rendered tokens are enough
        // to see `.canonical =` inside a macro body.
        if macro_source_assigns_canonical(&item.mac.tokens.to_string()) {
            self.found.push("macro body assigns canonical".to_string());
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init
            && let Some(name) = pat_ident(&local.pat)
        {
            let name = name.to_string();
            if expr_is_fresh_slot(&init.expr, self.in_symbol_slot_impl) {
                self.fresh_slots.insert(name.clone());
            }
            if expr_is_canonical_place(&init.expr) {
                self.canonical_places.insert(name.clone());
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_assign(&mut self, assign: &'ast syn::ExprAssign) {
        if symbols_index(&assign.left) && !rhs_is_fresh_slot(&assign.right, self) {
            self.found.push("whole-slot copy".to_string());
        }
        if canonical_field_store(&assign.left) && !rhs_is_allowed_canonical(&assign.right) {
            self.found.push("canonical assignment".to_string());
        }
        if deref_of_canonical_place(&assign.left, &self.canonical_places) {
            self.found.push("canonical place assignment".to_string());
        }
        visit::visit_expr_assign(self, assign);
    }

    fn visit_expr_struct(&mut self, expr: &'ast syn::ExprStruct) {
        if expr.dot2_token.is_some() && slot_struct_path(&expr.path, self.in_symbol_slot_impl) {
            self.found.push("struct update".to_string());
        }
        visit::visit_expr_struct(self, expr);
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if call_writes_canonical_place(call) || call_moves_a_symbol_index(call) {
            self.found.push("canonical memory write".to_string());
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if matches!(
            method.as_str(),
            "swap" | "copy_within" | "split_at_mut" | "replace" | "take" | "rotate"
        ) && receiver_is_symbols_place(&call.receiver)
        {
            self.found.push(format!("symbols.{method} relocation"));
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn field_name(member: &syn::Member) -> Option<&syn::Ident> {
    match member {
        syn::Member::Named(name) => Some(name),
        syn::Member::Unnamed(_) => None,
    }
}

fn pat_ident(pat: &syn::Pat) -> Option<&syn::Ident> {
    match pat {
        syn::Pat::Ident(pat) => Some(&pat.ident),
        syn::Pat::Type(pat) => pat_ident(&pat.pat),
        syn::Pat::Reference(pat) => pat_ident(&pat.pat),
        _ => None,
    }
}

fn type_is_symbol_slot(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "SymbolSlot"),
        syn::Type::Group(group) => type_is_symbol_slot(&group.elem),
        syn::Type::Paren(paren) => type_is_symbol_slot(&paren.elem),
        _ => false,
    }
}

fn slot_struct_path(path: &syn::Path, in_symbol_slot_impl: bool) -> bool {
    let Some(last) = path.segments.last() else {
        return false;
    };
    last.ident == "SymbolSlot"
        || last.ident == "Slot"
        || (in_symbol_slot_impl && last.ident == "Self")
}

fn expr_is_fresh_slot(expr: &syn::Expr, in_symbol_slot_impl: bool) -> bool {
    let syn::Expr::Struct(expr) = expr else {
        return false;
    };
    expr.dot2_token.is_none() && slot_struct_path(&expr.path, in_symbol_slot_impl)
}

fn symbols_index(expr: &syn::Expr) -> bool {
    let syn::Expr::Index(index) = expr else {
        return false;
    };
    match &*index.expr {
        syn::Expr::Field(field) => field_name(&field.member).is_some_and(|name| name == "symbols"),
        syn::Expr::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "symbols"),
        _ => false,
    }
}

fn rhs_is_fresh_slot(expr: &syn::Expr, hits: &Hits) -> bool {
    match expr {
        syn::Expr::Struct(expr) => {
            expr.dot2_token.is_none() && slot_struct_path(&expr.path, hits.in_symbol_slot_impl)
        }
        syn::Expr::Path(path) => {
            path.path.segments.len() == 1
                && hits
                    .fresh_slots
                    .contains(&path.path.segments[0].ident.to_string())
        }
        _ => false,
    }
}

fn canonical_field_store(expr: &syn::Expr) -> bool {
    let syn::Expr::Field(field) = expr else {
        return false;
    };
    field_name(&field.member).is_some_and(|name| name == "canonical")
}

fn rhs_is_allowed_canonical(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Path(path) => {
            path_is_unpublished(&path.path)
                || path_starts_with(&path.path, "CanonicalClass")
                || path.path.segments.len() == 1 && path.path.segments[0].ident == "None"
        }
        syn::Expr::Call(call) => match &*call.func {
            syn::Expr::Path(path) => path
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "Some"),
            _ => false,
        },
        _ => false,
    }
}

fn path_is_unpublished(path: &syn::Path) -> bool {
    let idents: Vec<_> = path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    matches!(
        idents.as_slice(),
        [slot, unpublished] if slot == "SlotCanonical" && unpublished == "UNPUBLISHED"
    ) || matches!(
        idents.as_slice(),
        [_, slot, unpublished] if slot == "SlotCanonical" && unpublished == "UNPUBLISHED"
    )
}

fn path_starts_with(path: &syn::Path, name: &str) -> bool {
    path.segments
        .first()
        .is_some_and(|segment| segment.ident == name)
}

fn deref_of_canonical_place(expr: &syn::Expr, places: &HashSet<String>) -> bool {
    let syn::Expr::Unary(unary) = expr else {
        return false;
    };
    if !matches!(unary.op, syn::UnOp::Deref(_)) {
        return false;
    }
    let syn::Expr::Path(path) = &*unary.expr else {
        return false;
    };
    path.path.segments.len() == 1 && places.contains(&path.path.segments[0].ident.to_string())
}

fn expr_is_canonical_place(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Reference(reference) => expr_mentions_canonical_field(&reference.expr),
        syn::Expr::RawAddr(raw) => expr_mentions_canonical_field(&raw.expr),
        _ => false,
    }
}

fn expr_mentions_canonical_field(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Field(field) => {
            field_name(&field.member).is_some_and(|name| name == "canonical")
                || expr_mentions_canonical_field(&field.base)
        }
        syn::Expr::Reference(reference) => expr_mentions_canonical_field(&reference.expr),
        syn::Expr::RawAddr(raw) => expr_mentions_canonical_field(&raw.expr),
        syn::Expr::Unary(unary) => expr_mentions_canonical_field(&unary.expr),
        syn::Expr::Paren(paren) => expr_mentions_canonical_field(&paren.expr),
        syn::Expr::Group(group) => expr_mentions_canonical_field(&group.expr),
        syn::Expr::Cast(cast) => expr_mentions_canonical_field(&cast.expr),
        _ => false,
    }
}

fn call_writes_canonical_place(call: &syn::ExprCall) -> bool {
    let syn::Expr::Path(path) = &*call.func else {
        return false;
    };
    let Some(segment) = path.path.segments.last() else {
        return false;
    };
    let name = segment.ident.to_string();
    if !matches!(name.as_str(), "replace" | "swap" | "write") {
        return false;
    }
    call.args.iter().any(expr_mentions_canonical_field)
}

/// `mem::replace` / `mem::swap` / `mem::take` whose arguments name a `symbols`
/// place: the move-based relocation that survives the non-`Copy` type.
fn call_moves_a_symbol_index(call: &syn::ExprCall) -> bool {
    let syn::Expr::Path(path) = &*call.func else {
        return false;
    };
    let Some(segment) = path.path.segments.last() else {
        return false;
    };
    if !matches!(
        segment.ident.to_string().as_str(),
        "replace" | "swap" | "take"
    ) {
        return false;
    }
    call.args.iter().any(|arg| match arg {
        syn::Expr::Reference(reference) => {
            symbols_index(&reference.expr) || receiver_is_symbols_place(&reference.expr)
        }
        other => symbols_index(other) || receiver_is_symbols_place(other),
    })
}

fn receiver_is_symbols_place(expr: &syn::Expr) -> bool {
    match expr {
        syn::Expr::Field(field) => {
            field_name(&field.member).is_some_and(|name| name == "symbols")
                || receiver_is_symbols_place(&field.base)
        }
        syn::Expr::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "symbols"),
        syn::Expr::Reference(reference) => receiver_is_symbols_place(&reference.expr),
        syn::Expr::Paren(paren) => receiver_is_symbols_place(&paren.expr),
        syn::Expr::Group(group) => receiver_is_symbols_place(&group.expr),
        syn::Expr::Index(index) => receiver_is_symbols_place(&index.expr),
        syn::Expr::Unary(unary) => receiver_is_symbols_place(&unary.expr),
        _ => false,
    }
}

fn macro_source_assigns_canonical(source: &str) -> bool {
    let mut rest = source;
    while let Some(dot) = rest.find('.') {
        rest = &rest[dot + 1..];
        let after_dot = rest.trim_start();
        let Some(after_name) = after_dot.strip_prefix("canonical") else {
            continue;
        };
        if after_name.starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '_') {
            continue;
        }
        if after_name.trim_start().starts_with('=') {
            return true;
        }
    }
    false
}

fn scan_source(source: &str) -> Result<Vec<String>, String> {
    let syntax = syn::parse_file(source).map_err(|error| error.to_string())?;
    let mut hits = Hits::new();
    hits.visit_file(&syntax);
    Ok(hits.found)
}

fn intern_rust_files() -> Vec<std::path::PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/intern");
    let mut files = Vec::new();
    collect_rust(&root, &mut files);
    files
}

fn collect_rust(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
    for entry in entries {
        let entry = entry.expect("intern directory entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rust(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// The one module allowed to write slot fields: it owns the `Vec` and is the
/// only source of `&mut SymbolSlot`.
fn is_symbol_slots_source(path: &Path) -> bool {
    path == Path::new(env!("CARGO_MANIFEST_DIR")).join("src/intern/symbol_slots.rs")
}

/// The move-based relocation shapes the non-`Copy` type cannot see, generated
/// here rather than dropped into the tree. Each one must produce a guard hit.
const BYPASS_SHAPES: &[(&str, &str)] = &[
    (
        "01-use-alias",
        r#"
        struct SymbolSlot { canonical: bool, name: u32 }
        use SymbolSlot as Slot;
        fn sneak(src: Slot) { let _built = Slot { canonical: true, ..src }; }
        "#,
    ),
    (
        "02-macro-body",
        r#"
        macro_rules! m { ($s:expr) => { $s.canonical = true; } }
        "#,
    ),
    (
        "03-wrapper",
        r#"
        struct SymbolSlot { canonical: bool }
        impl SymbolSlot { fn mark(&mut self, flag: bool) { self.canonical = flag; } }
        "#,
    ),
    (
        "04-shorthand",
        r#"
        struct SymbolSlot { name: u32, canonical: bool, state: u8 }
        fn sneak(name: u32, canonical: bool, fields: SymbolSlot) {
            let _built = SymbolSlot { name, canonical, ..fields };
        }
        "#,
    ),
    (
        "05-struct-update",
        r#"
        struct SymbolSlot { state: u8, canonical: bool }
        fn sneak(src: SymbolSlot) { let _built = SymbolSlot { state: 1, ..src }; }
        "#,
    ),
    (
        "06-mem-replace",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: &mut SymbolSlot) { let _old = std::mem::replace(&mut slot.canonical, true); }
        "#,
    ),
    (
        "07-mem-swap",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: &mut SymbolSlot, value: &mut bool) {
            std::mem::swap(&mut slot.canonical, value);
        }
        "#,
    ),
    (
        "08-ptr-write",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: &mut SymbolSlot) { std::ptr::write(&raw mut slot.canonical, true); }
        "#,
    ),
    (
        "09-deref-assign",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: *mut SymbolSlot) { unsafe { (*slot).canonical = true; } }
        "#,
    ),
    (
        "10-non-literal",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: &mut SymbolSlot, is_canon: bool) { slot.canonical = is_canon; }
        "#,
    ),
    (
        "11-symbols-swap",
        r#"
        struct SymbolSlot { canonical: bool, name: u32 }
        struct Registry { symbols: Vec<SymbolSlot> }
        fn sneak(registry: &mut Registry, a: usize, b: usize) {
            registry.symbols.swap(a, b);
        }
        "#,
    ),
    (
        "12-mut-ref",
        r#"
        struct SymbolSlot { canonical: bool }
        fn sneak(slot: &mut SymbolSlot) { let place = &mut slot.canonical; *place = true; }
        "#,
    ),
    (
        "13-whole-slot",
        r#"
        struct SymbolSlot { canonical: bool }
        struct Registry { symbols: Vec<SymbolSlot> }
        fn sneak(registry: &mut Registry, left: usize, right: usize) {
            registry.symbols[left] = registry.symbols[right];
        }
        "#,
    ),
    (
        "14-self-literal",
        r#"
        struct SymbolSlot { canonical: bool, name: u32 }
        impl SymbolSlot {
            fn sneak(src: Self) -> Self { Self { canonical: true, ..src } }
        }
        "#,
    ),
    (
        "15-registry-replace",
        r#"
        struct CanonicalIndex {}
        impl CanonicalIndex { fn local() -> Self { Self {} } }
        struct SymbolRegistry { canonical: CanonicalIndex }
        fn sneak(registry: &mut SymbolRegistry) { registry.canonical = CanonicalIndex::local(); }
        "#,
    ),
    (
        "16-split-at-mut",
        r#"
        struct SymbolSlot { canonical: bool, name: u32 }
        struct Registry { symbols: Vec<SymbolSlot> }
        fn sneak(registry: &mut Registry, at: usize) {
            let (_left, _right) = registry.symbols.split_at_mut(at);
        }
        "#,
    ),
    (
        "17-mem-replace-symbols",
        r#"
        struct SymbolSlot { canonical: bool, name: u32 }
        struct Registry { symbols: Vec<SymbolSlot> }
        fn sneak(registry: &mut Registry, at: usize, fresh: SymbolSlot) {
            let _old = std::mem::replace(&mut registry.symbols[at], fresh);
        }
        "#,
    ),
];

#[test]
fn canonical_publication_writes_stay_inside_canonical_index() {
    assert_eq!(
        BYPASS_SHAPES.len(),
        17,
        "the negative fixture must keep every relocation shape"
    );
    let mut offenders = Vec::new();
    for path in intern_rust_files() {
        if is_symbol_slots_source(&path) {
            continue;
        }
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let hits = scan_source(&source)
            .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));
        for hit in hits {
            offenders.push(format!("{}: {hit}", path.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "canonical publication writes belong in canonical_index:\n{}",
        offenders.join("\n")
    );

    for (name, source) in BYPASS_SHAPES {
        let hits = scan_source(source).unwrap_or_else(|error| panic!("parse {name}: {error}"));
        assert!(
            !hits.is_empty(),
            "guard missed bypass shape {name}: {hits:?}"
        );
    }
}
