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
//! of Rust text, also inside a macro call, and follows a local variable that
//! holds repaired text, by its scope.  It does not follow such text through a
//! struct or a function.

use quote::ToTokens;
use std::collections::HashMap;
use syn::parse::Parser;
use syn::visit::Visit;

use super::architecture_production_source_roots::production_source_files;

/// The constructors that take Rust text, by their last two path segments.
/// `heap_string`, `from_unibyte` and `from_emacs_bytes` take bytes.
const CONSTRUCTORS: &[(&str, &str)] = &[
    ("Value", "string"),
    ("Value", "make_string"),
    ("Value", "from_str"),
    ("Value", "multibyte_string"),
    ("Value", "unibyte_string"),
    ("Value", "string_with_text_properties"),
    ("LispString", "from_utf8"),
    ("LispString", "new"),
];

/// Places that still repair text.  An entry that finds nothing fails the test.
const KNOWN: &[&str] = &[
    // The HTML parser works on a Rust string from start to end.
    "neovm-text/src/emacs_core/text/xml/mod.rs: string(val_str . as_ref ())",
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

/// Whether a variable of one scope holds repaired text.
type Scope = HashMap<String, bool>;

#[derive(Default)]
struct Finder {
    scopes: Vec<Scope>,
    hits: Vec<String>,
}

/// Collects the names a pattern binds.
#[derive(Default)]
struct Bindings(Vec<String>);

impl<'ast> Visit<'ast> for Bindings {
    fn visit_pat_ident(&mut self, pattern: &'ast syn::PatIdent) {
        self.0.push(pattern.ident.to_string());
        syn::visit::visit_pat_ident(self, pattern);
    }
}

impl Finder {
    fn in_scope<T>(&mut self, visit: impl FnOnce(&mut Self) -> T) -> T {
        self.scopes.push(Scope::new());
        let result = visit(self);
        self.scopes.pop();
        result
    }

    fn holds_repaired(&self, name: &str) -> bool {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).copied())
            .unwrap_or(false)
    }

    /// Bind the names of PATTERN.  A pattern that takes a value apart binds
    /// text that the scan does not follow.
    fn bind(&mut self, pattern: &syn::Pat, repaired: bool) {
        let mut names = Bindings::default();
        names.visit_pat(pattern);
        let whole = match pattern {
            syn::Pat::Type(typed) => matches!(*typed.pat, syn::Pat::Ident(_)),
            pattern => matches!(pattern, syn::Pat::Ident(_)),
        };
        let scope = self.scopes.last_mut().expect("a binding is in a scope");
        for name in names.0 {
            scope.insert(name, whole && repaired);
        }
    }

    /// Whether the value of EXPRESSION is, or is made of, repaired text.
    fn is_repaired(&mut self, expression: &syn::Expr) -> bool {
        match expression {
            syn::Expr::Block(block) => self.block_is_repaired(&block.block),
            syn::Expr::Unsafe(block) => self.block_is_repaired(&block.block),
            syn::Expr::If(branches) => {
                self.block_is_repaired(&branches.then_branch)
                    || branches
                        .else_branch
                        .as_ref()
                        .is_some_and(|(_, other)| self.is_repaired(other))
            }
            syn::Expr::Match(branches) => branches.arms.iter().any(|arm| {
                self.in_scope(|finder| {
                    finder.bind(&arm.pat, false);
                    finder.is_repaired(&arm.body)
                })
            }),
            expression => mentions(expression.to_token_stream(), &|name| {
                repairs_text(name) || self.holds_repaired(name)
            }),
        }
    }

    fn block_is_repaired(&mut self, block: &syn::Block) -> bool {
        self.in_scope(|finder| {
            for statement in &block.stmts {
                if let syn::Stmt::Local(local) = statement {
                    finder.bind_local(local);
                }
            }
            match block.stmts.last() {
                Some(syn::Stmt::Expr(value, None)) => finder.is_repaired(value),
                _ => false,
            }
        })
    }

    fn bind_local(&mut self, local: &syn::Local) {
        let repaired = local
            .init
            .as_ref()
            .is_some_and(|init| self.is_repaired(&init.expr));
        self.bind(&local.pat, repaired);
    }

    /// Text that was repaired on one path counts as repaired from there on, so
    /// an assignment never makes a variable clean again.
    fn note_assignment(&mut self, assignment: &syn::ExprAssign) {
        let syn::Expr::Path(target) = &*assignment.left else {
            return;
        };
        let Some(name) = target.path.get_ident().map(ToString::to_string) else {
            return;
        };
        if self.is_repaired(&assignment.right)
            && let Some(repaired) = self
                .scopes
                .iter_mut()
                .rev()
                .find_map(|scope| scope.get_mut(&name))
        {
            *repaired = true;
        }
    }

    /// The arguments of a macro are not parsed.  Read what parses as an
    /// expression, and what stands in braces as statements.
    fn visit_macro_tokens(&mut self, tokens: proc_macro2::TokenStream) {
        let mut part = proc_macro2::TokenStream::new();
        for tree in tokens {
            match &tree {
                proc_macro2::TokenTree::Punct(punct) if matches!(punct.as_char(), ',' | ';') => {
                    self.visit_macro_part(std::mem::take(&mut part));
                }
                _ => part.extend([tree]),
            }
        }
        self.visit_macro_part(part);
    }

    fn visit_macro_part(&mut self, part: proc_macro2::TokenStream) {
        if let Ok(expression) = syn::parse2::<syn::Expr>(part.clone()) {
            self.visit_expr(&expression);
            return;
        }
        for tree in part {
            let proc_macro2::TokenTree::Group(group) = tree else {
                continue;
            };
            match syn::Block::parse_within.parse2(group.stream()) {
                Ok(statements) if group.delimiter() == proc_macro2::Delimiter::Brace => self
                    .in_scope(|finder| {
                        for statement in &statements {
                            finder.visit_stmt(statement);
                        }
                    }),
                _ => self.visit_macro_tokens(group.stream()),
            }
        }
    }
}

impl<'ast> Visit<'ast> for Finder {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        // A function does not see the variables around it.
        let outer = std::mem::take(&mut self.scopes);
        syn::visit::visit_item_fn(self, item);
        self.scopes = outer;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let outer = std::mem::take(&mut self.scopes);
        syn::visit::visit_impl_item_fn(self, item);
        self.scopes = outer;
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        let outer = std::mem::take(&mut self.scopes);
        syn::visit::visit_trait_item_fn(self, item);
        self.scopes = outer;
    }

    fn visit_expr_assign(&mut self, assignment: &'ast syn::ExprAssign) {
        syn::visit::visit_expr_assign(self, assignment);
        self.note_assignment(assignment);
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        self.visit_expr(&each.expr);
        self.in_scope(|finder| {
            finder.bind(&each.pat, false);
            finder.visit_block(&each.body);
        });
    }

    // What `if let` and `while let` bind is in scope up to the end of the
    // block, but not in the `else` branch.
    fn visit_expr_if(&mut self, branches: &'ast syn::ExprIf) {
        self.in_scope(|finder| {
            finder.visit_expr(&branches.cond);
            finder.visit_block(&branches.then_branch);
        });
        if let Some((_, other)) = &branches.else_branch {
            self.visit_expr(other);
        }
    }

    fn visit_expr_while(&mut self, repeated: &'ast syn::ExprWhile) {
        self.in_scope(|finder| syn::visit::visit_expr_while(finder, repeated));
    }

    fn visit_expr_let(&mut self, condition: &'ast syn::ExprLet) {
        syn::visit::visit_expr_let(self, condition);
        if !self.scopes.is_empty() {
            self.bind(&condition.pat, false);
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.in_scope(|finder| syn::visit::visit_block(finder, block));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        syn::visit::visit_local(self, local);
        self.bind_local(local);
    }

    fn visit_expr_closure(&mut self, closure: &'ast syn::ExprClosure) {
        self.in_scope(|finder| {
            for input in &closure.inputs {
                finder.bind(input, false);
            }
            syn::visit::visit_expr_closure(finder, closure);
        });
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.in_scope(|finder| {
            finder.bind(&arm.pat, false);
            syn::visit::visit_arm(finder, arm);
        });
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.visit_macro_tokens(call.tokens.clone());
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
            if constructs && call.args.iter().any(|argument| self.is_repaired(argument)) {
                let arguments = call.args.to_token_stream();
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
    assert_eq!(
        violations, KNOWN,
        "make the Lisp string from the bytes, with ForeignBytes or a decoder"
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
        "fn f() { Value::multibyte_string(String::from_utf8_lossy(b).into_owned()); }",
        "fn f() { Value::unibyte_string(String::from_utf8_lossy(b)); }",
        "fn f() { Value::from_str(String::from_utf8_lossy(b)); }",
        "fn f() { LispString::new(String::from_utf8_lossy(b).into_owned(), true); }",
        "fn f() { Value::list(vec![Value::NIL, Value::string(path.to_string_lossy())]); }",
        "fn f() { vec![Value::string(path.to_string_lossy()); 2]; }",
        "fn f() { cfg_select! { unix => { Value::string(path.to_string_lossy()) } _ => { 1 } } }",
        "fn f() { let t = if c { String::from_utf8_lossy(b) } else { x }; Value::string(t); }",
        "fn f() { let t = match c { 1 => x, _ => p.to_string_lossy() }; Value::string(t); }",
        "fn f() { let t = { let u = p.to_string_lossy(); u.into_owned() }; Value::string(t); }",
        "fn f() { let t = p.to_string_lossy(); if c { let t = 1; } Value::string(t); }",
        "fn f() { let mut t = String::new(); t = p.to_string_lossy(); Value::string(t); }",
        "fn f() { let t; if c { t = p.to_string_lossy(); } else { t = x; } Value::string(t); }",
        "fn f() { let mut t = p.to_string_lossy(); if c { t = x; } Value::string(t); }",
        "fn f() { let t = p.to_string_lossy(); if let Some(t) = o { } else { Value::string(t); } }",
        "trait T { fn f() { let t = p.to_string_lossy(); Value::string(t); } }",
    ];
    for source in caught {
        assert_eq!(hits_in(source).len(), 1, "{source}");
    }
    let fine = [
        "fn f() { Value::string(\"a\"); let n = path.to_string_lossy(); log(n); }",
        "fn f() { let text = path.to_string_lossy(); } fn g(text: &str) { Value::string(text); }",
        "fn f() { bytes.into_value_by_content(); }",
        "fn f() { let t = p.to_string_lossy(); drop(t); let t = \"safe\"; Value::string(t); }",
        "fn f() { if c { let t = p.to_string_lossy(); } Value::string(t); }",
        "fn f() { let t = p.to_string_lossy(); impl S { fn g(t: &str) { Value::string(t); } } }",
        "fn f() { let t = p.to_string_lossy(); for t in [\"a\"] { Value::string(t); } }",
        "fn f() { let t = p.to_string_lossy(); if let Some(t) = o { Value::string(t); } }",
        "fn f() { let t = p.to_string_lossy(); while let Some(t) = o { Value::string(t); } }",
        "fn f() { let t = p.to_string_lossy(); g(|t| Value::string(t)); }",
        "fn f() { let t = if p.to_string_lossy() == \"a\" { 1 } else { 2 }; Value::string(t); }",
    ];
    for source in fine {
        assert_eq!(hits_in(source), Vec::<String>::new(), "{source}");
    }
}
