//! Architecture guard: text that was repaired to be UTF-8 must not become a
//! Lisp string.
//!
//! `from_utf8_lossy` and `to_string_lossy` replace each byte that is not UTF-8
//! by U+FFFD.  Lisp then has a name that opens no file and names no user, and
//! nothing can bring the original back.  Bytes from outside go through
//! `neovm_value::foreign_bytes::ForeignBytes`, which has the ways GNU has to
//! make a Lisp string of a C string, or through the decoders that take bytes.
//!
//! The scan looks at the arguments of the constructors that make a Lisp string
//! of Rust text, and follows a local variable that holds repaired text.  It
//! does not follow such text through a struct or a function.

use quote::ToTokens;
use std::collections::HashSet;
use syn::visit::Visit;

use super::architecture_production_source_roots::production_source_files;

/// The constructors, by their last two path segments.
const CONSTRUCTORS: &[(&str, &str)] = &[
    ("Value", "string"),
    ("Value", "make_string"),
    ("Value", "string_with_text_properties"),
    ("LispString", "from_utf8"),
];

fn mentions(tokens: proc_macro2::TokenStream, wanted: &dyn Fn(&str) -> bool) -> bool {
    tokens.into_iter().any(|tree| match tree {
        proc_macro2::TokenTree::Ident(ident) => wanted(&ident.to_string()),
        proc_macro2::TokenTree::Group(group) => mentions(group.stream(), wanted),
        // `format!("{name}")` names a variable inside the literal.
        proc_macro2::TokenTree::Literal(literal) => literal
            .to_string()
            .split('{')
            .skip(1)
            .filter_map(|rest| rest.split([':', '}']).next())
            .any(wanted),
        proc_macro2::TokenTree::Punct(_) => false,
    })
}

fn repairs_text(name: &str) -> bool {
    matches!(name, "from_utf8_lossy" | "to_string_lossy")
}

/// The local variables of one function whose value is repaired text.
#[derive(Default)]
struct RepairedLocals(HashSet<String>);

impl<'ast> Visit<'ast> for RepairedLocals {
    fn visit_local(&mut self, local: &'ast syn::Local) {
        let pattern = match &local.pat {
            syn::Pat::Type(typed) => &*typed.pat,
            pattern => pattern,
        };
        if let syn::Pat::Ident(name) = pattern
            && let Some(init) = &local.init
            && !matches!(
                *init.expr,
                syn::Expr::Block(_) | syn::Expr::If(_) | syn::Expr::Match(_)
            )
            && mentions(init.expr.to_token_stream(), &repairs_text)
        {
            self.0.insert(name.ident.to_string());
        }
        syn::visit::visit_local(self, local);
    }
}

#[derive(Default)]
struct Finder {
    locals: HashSet<String>,
    hits: Vec<String>,
}

impl Finder {
    fn in_function(&mut self, block: &syn::Block, visit: impl FnOnce(&mut Self)) {
        let mut locals = RepairedLocals::default();
        locals.visit_block(block);
        let outer = std::mem::replace(&mut self.locals, locals.0);
        visit(self);
        self.locals = outer;
    }
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.in_function(&item.block, |finder| {
            syn::visit::visit_item_fn(finder, item)
        });
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.in_function(&item.block, |finder| {
            syn::visit::visit_impl_item_fn(finder, item);
        });
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(function) = &*call.func {
            let names: Vec<String> = function
                .path
                .segments
                .iter()
                .rev()
                .take(2)
                .map(|segment| segment.ident.to_string())
                .collect();
            let constructs = CONSTRUCTORS.iter().any(|(owner, name)| {
                names.first().is_some_and(|last| last == name)
                    && names.get(1).is_some_and(|parent| parent == owner)
            });
            let arguments = call.args.to_token_stream();
            if constructs
                && mentions(arguments.clone(), &|name| {
                    repairs_text(name) || self.locals.contains(name)
                })
            {
                self.hits.push(format!("{}({arguments})", names[0]));
            }
        }
        syn::visit::visit_expr_call(self, call);
    }
}

fn hits_in(source: &str) -> Vec<String> {
    let file = syn::parse_file(source).expect("parse a production source file");
    let mut finder = Finder::default();
    finder.visit_file(&file);
    finder.hits
}

#[test]
fn repaired_text_does_not_become_a_lisp_string() {
    let mut violations = Vec::new();
    for file in production_source_files() {
        if file.is_test_path() {
            continue;
        }
        let source = std::fs::read_to_string(&file.path).expect("read a production source file");
        if !source.contains("_lossy") {
            continue;
        }
        for hit in hits_in(&source) {
            violations.push(format!("{}: {hit}", file.workspace_relative()));
        }
    }
    assert!(
        violations.is_empty(),
        "make the Lisp string from the bytes, with ForeignBytes or a decoder:\n{}",
        violations.join("\n")
    );
}

#[test]
fn the_scan_finds_direct_and_local_repairs() {
    let caught = [
        "fn f() { Value::string(path.to_string_lossy()); }",
        "fn f() { Value::string(format!(\"{}\", String::from_utf8_lossy(bytes))); }",
        "fn f() { names.map(|name| LispString::from_utf8(&name.to_string_lossy())); }",
        "impl S { fn f() { let text = String::from_utf8_lossy(b).into_owned(); g(Value::string(text)); } }",
        "fn f() { let name = path.to_string_lossy(); Value::string(format!(\"no {name}\")); }",
    ];
    for source in caught {
        assert_eq!(hits_in(source).len(), 1, "{source}");
    }
    let fine = [
        "fn f() { Value::string(\"a\"); let n = path.to_string_lossy(); log(n); }",
        "fn f() { let text = path.to_string_lossy(); } fn g(text: &str) { Value::string(text); }",
        "fn f() { bytes.into_value_by_content(); }",
    ];
    for source in fine {
        assert_eq!(hits_in(source), Vec::<String>::new(), "{source}");
    }
}
