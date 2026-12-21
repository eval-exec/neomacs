//! Explicit architecture-gate/xtask inventory of parallel-entry declarations.
//!
//! This does not generate or modify serial dispatch code. Unknown registration
//! syntax fails the architecture gate; installed-catalog tests also check the
//! active configuration against this all-configuration source inventory.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Expr, Fields, Item, Token};

#[path = "../../neovm-eval/src/emacs_core/lisp/native/subr/effect_parallel.rs"]
mod effect_parallel;
#[allow(dead_code)] // Shared with neovm-eval; xtask only emits DispatchSlot as generated source.
#[path = "../../neovm-eval/src/emacs_core/lisp/native/subr/effect_schema.rs"]
mod effect_schema;

use effect_parallel::{ADMITTED, CatalogRow, canonical_parallel_error};
use effect_schema as schema;
use schema::{
    ArithOperands, Authority, CatalogKind, Classification, FastPathReentry, INLINED_NATIVE_OPS,
    ParallelArm, ParallelClass, ParallelVariant, PlainVarAccess, ReturnDisposition, SchemaEntry,
    SchemaError, SealedAuthority, WorldSplit, dispatch_arm,
};

#[derive(Clone, Copy)]
enum DeclarationMark {
    Unmarked,
    World,
}

#[derive(Clone, Copy)]
enum ScanContext {
    Production,
    PureTemplate,
}

struct Record {
    kind: CatalogKind,
    name: String,
    source: String,
    classification: Classification,
    class: ParallelClass,
    variant: Option<ParallelVariant>,
    /// The green-guard fast-path re-entry axis, folded into the same
    /// generated dispatch row as the class and typed variant.
    reentry: FastPathReentry,
    target: Option<String>,
}

struct Variant {
    name: String,
    pattern: String,
}

struct Scanner<'records> {
    records: &'records mut Vec<Record>,
    source: String,
    mark: DeclarationMark,
    pure_template: DeclarationMark,
    context: ScanContext,
    template_constructors: usize,
    evaluator_templates: usize,
    errors: Vec<String>,
}

impl Scanner<'_> {
    fn record(&mut self, kind: CatalogKind, name: String, mark: DeclarationMark) {
        let classification = match mark {
            DeclarationMark::Unmarked => Classification::Unclassified,
            DeclarationMark::World => Classification::Classified(Authority::World),
        };
        self.records.push(Record {
            kind,
            name,
            source: self.source.clone(),
            classification,
            class: ParallelClass::World,
            variant: None,
            reentry: FastPathReentry::MayReenter,
            target: None,
        });
    }

    fn expressions(&mut self, tokens: TokenStream, mark: DeclarationMark) {
        match Punctuated::<Expr, Token![,]>::parse_terminated.parse2(tokens) {
            Ok(expressions) => {
                let previous = std::mem::replace(&mut self.mark, mark);
                for expression in &expressions {
                    self.visit_expr(expression);
                }
                self.mark = previous;
            }
            Err(error) => self.errors.push(format!(
                "{}: cannot parse classified subr declarations: {error}",
                self.source
            )),
        }
    }

    fn cfg_select(&mut self, tokens: TokenStream) {
        // cfg_select's branch bodies are ordinary Rust items. Parse every
        // branch: this is deliberately the all-configuration inventory.
        let mut branches = 0;
        for token in tokens {
            if let TokenTree::Group(group) = token
                && group.delimiter() == Delimiter::Brace
            {
                branches += 1;
                match syn::parse2::<syn::File>(group.stream()) {
                    Ok(file) => self.visit_file(&file),
                    Err(error) => self.errors.push(format!(
                        "{}: cannot parse cfg_select branch: {error}",
                        self.source
                    )),
                }
            }
        }
        if branches == 0 {
            self.errors
                .push(format!("{}: cfg_select has no branch bodies", self.source));
        }
    }

    fn pure_template(&mut self, tokens: TokenStream) {
        let expansions = match macro_expansions(tokens) {
            Ok(expansions) => expansions,
            Err(error) => {
                self.errors.push(format!("{}: {error}", self.source));
                return;
            }
        };
        for expansion in expansions {
            let block = match syn::parse2::<syn::Block>(expansion) {
                Ok(block) => block,
                Err(error) => {
                    self.errors.push(format!(
                        "{}: cannot parse register_pure_subr expansion: {error}",
                        self.source
                    ));
                    return;
                }
            };
            let mut template_records = Vec::new();
            let mut scanner = Scanner {
                records: &mut template_records,
                source: self.source.clone(),
                mark: DeclarationMark::Unmarked,
                pure_template: DeclarationMark::Unmarked,
                context: ScanContext::PureTemplate,
                template_constructors: 0,
                evaluator_templates: 0,
                errors: Vec::new(),
            };
            scanner.visit_block(&block);
            if scanner.template_constructors != 1 {
                scanner.errors.push(format!(
                    "{}: register_pure_subr expansion must contain exactly one explicitly World-classified SubrSpec::variadic constructor",
                    self.source
                ));
            }
            if !scanner.errors.is_empty() {
                self.errors.extend(scanner.errors);
                return;
            }
        }
        self.pure_template = DeclarationMark::World;
    }
}

fn replace_metavariables(tokens: TokenStream) -> Result<TokenStream, String> {
    let mut result = TokenStream::new();
    let mut tokens = tokens.into_iter();
    while let Some(token) = tokens.next() {
        match token {
            TokenTree::Punct(punct) if punct.as_char() == '$' => match tokens.next() {
                Some(TokenTree::Ident(name)) => result.extend([TokenTree::Ident(
                    proc_macro2::Ident::new(&format!("__pentry_meta_{name}"), name.span()),
                )]),
                _ => return Err("unsupported repetition in register_pure_subr expansion".into()),
            },
            TokenTree::Group(group) => {
                let mut replaced = proc_macro2::Group::new(
                    group.delimiter(),
                    replace_metavariables(group.stream())?,
                );
                replaced.set_span(group.span());
                result.extend([TokenTree::Group(replaced)]);
            }
            token => result.extend([token]),
        }
    }
    Ok(result)
}

fn macro_expansions(tokens: TokenStream) -> Result<Vec<TokenStream>, String> {
    let mut tokens = tokens.into_iter().peekable();
    let mut expansions = Vec::new();
    while let Some(token) = tokens.next() {
        if let TokenTree::Punct(punct) = token
            && punct.as_char() == '='
        {
            if !matches!(tokens.next(), Some(TokenTree::Punct(punct)) if punct.as_char() == '>') {
                return Err("invalid register_pure_subr macro rule".into());
            }
            let Some(TokenTree::Group(group)) = tokens.next() else {
                return Err("register_pure_subr expansion must be a block".into());
            };
            if group.delimiter() != Delimiter::Brace {
                return Err("register_pure_subr expansion must be a block".into());
            }
            expansions.push(replace_metavariables(TokenStream::from(TokenTree::Group(
                group,
            )))?);
        }
    }
    if expansions.is_empty() {
        return Err("register_pure_subr has no expansion rules".into());
    }
    Ok(expansions)
}

fn last_ident(path: &syn::Path) -> Option<String> {
    path.segments
        .last()
        .map(|segment| segment.ident.to_string())
}

fn path_pair(path: &syn::Path) -> Option<(String, String)> {
    let mut segments = path.segments.iter().rev();
    let method = segments.next()?.ident.to_string();
    let owner = segments.next()?.ident.to_string();
    Some((owner, method))
}

/// The `SubrSpec` constructors a primitive registration may use. Anything
/// else fails closed, so a new constructor must be classified here first.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SubrConstructor {
    /// `SubrSpec::variadic`: the `&[Value]` ABI, the only constructor a
    /// name-parameter template may use.
    Variadic,
    /// `SubrSpec::fixed0` .. `SubrSpec::fixed8`.
    Fixed,
    /// `SubrSpec::evaluator`.
    Evaluator,
}

impl SubrConstructor {
    fn parse(method: &str) -> Option<Self> {
        Some(match method {
            "variadic" => Self::Variadic,
            "fixed0" | "fixed1" | "fixed2" | "fixed3" | "fixed4" | "fixed5" | "fixed6"
            | "fixed7" | "fixed8" => Self::Fixed,
            "evaluator" => Self::Evaluator,
            _ => return None,
        })
    }
}

fn literal_name(expression: &Expr) -> Option<String> {
    if let Expr::Lit(literal) = expression
        && let syn::Lit::Str(name) = &literal.lit
    {
        return Some(name.value());
    }
    None
}

fn contains_ident(tokens: TokenStream, expected: &str) -> bool {
    tokens.into_iter().any(|token| match token {
        TokenTree::Ident(ident) => ident == expected,
        TokenTree::Group(group) => contains_ident(group.stream(), expected),
        TokenTree::Punct(_) | TokenTree::Literal(_) => false,
    })
}

/// The Cargo feature that exposes test support to dependent crates' test
/// builds. No production build enables it.
const TEST_SUPPORT_FEATURE: &str = "test-support";

/// What a `cfg` predicate is in the production build this inventory
/// describes: `test` is off and so is [`TEST_SUPPORT_FEATURE`]. Every other
/// configuration option (target, other features) can go either way, since
/// the inventory covers all production configurations.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ProductionCfg {
    Enabled,
    Disabled,
    Either,
}

impl ProductionCfg {
    fn of(predicate: &syn::Meta) -> Self {
        match predicate {
            syn::Meta::Path(path) if path.is_ident("test") => Self::Disabled,
            syn::Meta::NameValue(option) if option.path.is_ident("feature") => {
                match &option.value {
                    Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(feature),
                        ..
                    }) if feature.value() == TEST_SUPPORT_FEATURE => Self::Disabled,
                    _ => Self::Either,
                }
            }
            syn::Meta::List(list) => {
                let Ok(operands) =
                    list.parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
                else {
                    return Self::Either;
                };
                let mut operands = operands.iter().map(Self::of);
                if list.path.is_ident("not") {
                    match (operands.next(), operands.next()) {
                        (Some(operand), None) => operand.not(),
                        _ => Self::Either,
                    }
                } else if list.path.is_ident("all") {
                    operands.fold(Self::Enabled, Self::and)
                } else if list.path.is_ident("any") {
                    operands.fold(Self::Disabled, Self::or)
                } else {
                    Self::Either
                }
            }
            syn::Meta::Path(_) | syn::Meta::NameValue(_) => Self::Either,
        }
    }

    fn not(self) -> Self {
        match self {
            Self::Enabled => Self::Disabled,
            Self::Disabled => Self::Enabled,
            Self::Either => Self::Either,
        }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Disabled, _) | (_, Self::Disabled) => Self::Disabled,
            (Self::Enabled, Self::Enabled) => Self::Enabled,
            (Self::Either, _) | (_, Self::Either) => Self::Either,
        }
    }

    fn or(self, other: Self) -> Self {
        self.not().and(other.not()).not()
    }
}

/// Whether the item these attributes decorate is compiled out of every
/// production build: `#[cfg(test)]`, `#[cfg(any(test, feature =
/// "test-support"))]` and the like.
fn test_only(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Meta>()
                .is_ok_and(|predicate| ProductionCfg::of(&predicate) == ProductionCfg::Disabled)
    })
}

fn item_attributes(item: &Item) -> &[syn::Attribute] {
    match item {
        Item::Const(item) => &item.attrs,
        Item::Enum(item) => &item.attrs,
        Item::ExternCrate(item) => &item.attrs,
        Item::Fn(item) => &item.attrs,
        Item::ForeignMod(item) => &item.attrs,
        Item::Impl(item) => &item.attrs,
        Item::Macro(item) => &item.attrs,
        Item::Mod(item) => &item.attrs,
        Item::Static(item) => &item.attrs,
        Item::Struct(item) => &item.attrs,
        Item::Trait(item) => &item.attrs,
        Item::TraitAlias(item) => &item.attrs,
        Item::Type(item) => &item.attrs,
        Item::Union(item) => &item.attrs,
        Item::Use(item) => &item.attrs,
        // syn's non-exhaustive syntax enum permits future Rust item kinds.
        _ => &[],
    }
}

/// The file that defines `SubrSpec`. Its fields are private, so a struct
/// literal can compile only here and in descendant modules.
const SUBR_SPEC_DEFINITION: &str = "src/emacs_core/lisp/native/subr/mod.rs";
/// The shared body of the classified native constructors (`variadic`,
/// `fixed0` .. `fixed8`): the one place a `SubrSpec` literal is the
/// constructor itself rather than a registration that bypasses one.
const SUBR_SPEC_CONSTRUCTOR_BODY: &str = "make_native_subr_spec";

impl<'ast> Visit<'ast> for Scanner<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if self.source == SUBR_SPEC_DEFINITION && item.sig.ident == SUBR_SPEC_CONSTRUCTOR_BODY {
            return;
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_item(&mut self, item: &'ast Item) {
        if !test_only(item_attributes(item)) {
            visit::visit_item(self, item);
        }
    }

    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if item
            .ident
            .as_ref()
            .is_some_and(|name| name == "register_pure_subr")
        {
            self.pure_template(item.mac.tokens.clone());
            return;
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_macro(&mut self, declaration: &'ast syn::Macro) {
        match last_ident(&declaration.path).as_deref() {
            Some("world_subr") => {
                self.expressions(declaration.tokens.clone(), DeclarationMark::World);
            }
            Some("define_subrs") => self.expressions(declaration.tokens.clone(), self.mark),
            Some("cfg_select") => {
                if [
                    "SubrSpec",
                    "define_subrs",
                    "register_pure_subr",
                    "WorldSubr",
                    "EvaluatorSubr",
                    "world_registry",
                ]
                .iter()
                .any(|name| contains_ident(declaration.tokens.clone(), name))
                {
                    self.cfg_select(declaration.tokens.clone());
                }
            }
            Some("register_pure_subr") => {
                match Punctuated::<Expr, Token![,]>::parse_terminated
                    .parse2(declaration.tokens.clone())
                {
                    Ok(arguments) => match arguments.iter().nth(1).and_then(literal_name) {
                        Some(name) => self.record(CatalogKind::Primitive, name, self.pure_template),
                        None => self.errors.push(format!(
                            "{}: register_pure_subr needs a literal Lisp name",
                            self.source
                        )),
                    },
                    Err(error) => self.errors.push(format!(
                        "{}: cannot parse register_pure_subr invocation: {error}",
                        self.source
                    )),
                }
            }
            _ => {
                if contains_ident(declaration.tokens.clone(), "SubrSpec") {
                    self.errors.push(format!(
                        "{}: unknown registration macro {} contains SubrSpec",
                        self.source,
                        last_ident(&declaration.path).unwrap_or_default()
                    ));
                }
            }
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(function) = call.func.as_ref()
            && let Some((owner, method)) = path_pair(&function.path)
        {
            if owner == "WorldSubr" && method == "new" {
                let previous = std::mem::replace(&mut self.mark, DeclarationMark::World);
                for argument in &call.args {
                    self.visit_expr(argument);
                }
                self.mark = previous;
                return;
            }
            if owner == "SubrSpec" {
                let Some(constructor) = SubrConstructor::parse(&method) else {
                    self.errors.push(format!(
                        "{}: unsupported SubrSpec constructor: {method}",
                        self.source
                    ));
                    return;
                };
                if matches!(self.context, ScanContext::PureTemplate) {
                    if constructor == SubrConstructor::Variadic
                        && call.args.first().and_then(literal_name).is_none()
                        && matches!(self.mark, DeclarationMark::World)
                    {
                        self.template_constructors += 1;
                    } else {
                        self.errors.push(format!(
                            "{}: register_pure_subr template lacks an explicitly World-classified name-parameter constructor",
                            self.source
                        ));
                    }
                    visit::visit_expr_call(self, call);
                    return;
                }
                match call.args.first().and_then(literal_name) {
                    Some(name) => self.record(CatalogKind::Primitive, name, self.mark),
                    None if constructor == SubrConstructor::Evaluator
                        && self.source == "src/emacs_core/runtime/eval/subrs.rs" =>
                    {
                        match self.mark {
                            DeclarationMark::World => self.evaluator_templates += 1,
                            DeclarationMark::Unmarked => self.errors.push(format!(
                                "{}: evaluator template lacks explicit WorldSubr classification",
                                self.source
                            )),
                        }
                    }
                    None => self.errors.push(format!(
                        "{}: unsupported nonliteral SubrSpec::{method} registration",
                        self.source
                    )),
                }
            }
            if owner == "EvaluatorSubr" && matches!(method.as_str(), "special" | "callable") {
                match call.args.first().and_then(literal_name) {
                    Some(name) => self.record(CatalogKind::Primitive, name, DeclarationMark::World),
                    None => self.errors.push(format!(
                        "{}: evaluator declaration needs a literal Lisp name",
                        self.source
                    )),
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_struct(&mut self, expression: &'ast syn::ExprStruct) {
        if last_ident(&expression.path).as_deref() == Some("SubrSpec") {
            self.errors.push(format!(
                "{}: unsupported SubrSpec struct literal; use an explicitly classified constructor",
                self.source
            ));
            return;
        }
        visit::visit_expr_struct(self, expression);
    }
}

/// Removes `.` and `..` components without touching the file system, so a
/// `#[path]` target compares equal to the path the directory walk produced.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// The value of a `#[path = "..."]` attribute, if the item carries one.
fn path_attribute(attributes: &[syn::Attribute]) -> Option<String> {
    attributes
        .iter()
        .find_map(|attribute| match &attribute.meta {
            syn::Meta::NameValue(option) if option.path.is_ident("path") => match &option.value {
                Expr::Lit(syn::ExprLit {
                    lit: syn::Lit::Str(path),
                    ..
                }) => Some(path.value()),
                _ => None,
            },
            _ => None,
        })
}

/// The source files compiled only into test builds. The directory walk finds
/// every `.rs` file, so without this a module such as `src/test_utils.rs`
/// (declared `#[cfg(any(test, feature = "test-support"))] pub mod
/// test_utils;`) and the generated file it `include!`s would be scanned as
/// production registrations.
///
/// A file is test-only when test-only code reaches it: an out-of-line `mod`
/// or an `include!` inside a test-gated item, or anywhere in a file that is
/// itself test-only. [`Self::of`] runs that rule to a fixpoint.
#[derive(Default)]
struct TestOnlyFiles {
    files: BTreeSet<PathBuf>,
    /// The directories of test-only modules' own out-of-line children.
    directories: BTreeSet<PathBuf>,
}

impl TestOnlyFiles {
    fn of<'a>(sources: impl Iterator<Item = (&'a Path, &'a syn::File)> + Clone) -> Self {
        let mut test_only = Self::default();
        loop {
            let known = test_only.files.len() + test_only.directories.len();
            for (path, file) in sources.clone() {
                let in_test_file = test_only.contains(path);
                TestOnlyReach::new(&mut test_only, path, in_test_file).visit_file(file);
            }
            if test_only.files.len() + test_only.directories.len() == known {
                return test_only;
            }
        }
    }

    /// Records a test-only module file and the directory its own `mod`
    /// children live in.
    fn module_file(&mut self, target: PathBuf) {
        let children = if target.file_name().is_some_and(|name| name == "mod.rs") {
            target.parent().map(Path::to_path_buf)
        } else {
            target
                .parent()
                .map(|parent| parent.join(target.file_stem().unwrap_or_default()))
        };
        self.directories.extend(children);
        self.files.insert(target);
    }

    fn contains(&self, path: &Path) -> bool {
        let path = lexically_normal(path);
        self.files.contains(&path)
            || self
                .directories
                .iter()
                .any(|directory| path.starts_with(directory))
    }
}

/// Walks one file and records what its test-only code reaches, following the
/// Rust reference's module-path rules.
struct TestOnlyReach<'a> {
    found: &'a mut TestOnlyFiles,
    /// The directory of the scanned file: `include!` and a top-level
    /// `#[path]` resolve against it.
    file_directory: PathBuf,
    /// Where a `#[path]` resolves at the current inline-module depth.
    path_base: PathBuf,
    /// Where a plain `mod name;` looks for `name.rs` at the current depth.
    children: PathBuf,
    test_scope: bool,
}

impl<'a> TestOnlyReach<'a> {
    fn new(found: &'a mut TestOnlyFiles, path: &Path, test_scope: bool) -> Self {
        let file_directory = path.parent().unwrap_or(Path::new("")).to_path_buf();
        let mod_rs = path
            .file_name()
            .is_some_and(|name| name == "mod.rs" || name == "lib.rs" || name == "main.rs");
        let children = if mod_rs {
            file_directory.clone()
        } else {
            file_directory.join(path.file_stem().unwrap_or_default())
        };
        Self {
            found,
            path_base: file_directory.clone(),
            file_directory,
            children,
            test_scope,
        }
    }
}

impl<'ast> Visit<'ast> for TestOnlyReach<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let outer = self.test_scope;
        self.test_scope |= test_only(item_attributes(item));
        visit::visit_item(self, item);
        self.test_scope = outer;
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let name = module.ident.to_string();
        if module.content.is_some() {
            let nested = self.children.join(&name);
            let outer_path_base = std::mem::replace(&mut self.path_base, nested.clone());
            let outer_children = std::mem::replace(&mut self.children, nested);
            visit::visit_item_mod(self, module);
            self.path_base = outer_path_base;
            self.children = outer_children;
        } else if self.test_scope {
            match path_attribute(&module.attrs) {
                Some(target) => self
                    .found
                    .module_file(lexically_normal(&self.path_base.join(target))),
                None => {
                    self.found
                        .files
                        .insert(lexically_normal(&self.children.join(format!("{name}.rs"))));
                    self.found
                        .directories
                        .insert(lexically_normal(&self.children.join(&name)));
                }
            }
        }
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if self.test_scope && mac.path.is_ident("include") {
            if let Ok(target) = mac.parse_body::<syn::LitStr>() {
                self.found
                    .files
                    .insert(lexically_normal(&self.file_directory.join(target.value())));
            }
        }
        visit::visit_macro(self, mac);
    }
}

fn source_files(directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries =
        fs::read_dir(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    for entry in entries {
        let path = entry.map_err(|error| error.to_string())?.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                source_files(&path, files)?;
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if name != "tests.rs" && !name.ends_with("_test.rs") && !name.ends_with("_tests.rs") {
                files.push(path);
            }
        }
    }
    Ok(())
}

/// The workspace crate that owns a registry source file.
#[derive(Clone, Copy)]
pub enum SourceCrate {
    /// The crate whose sources this inventory scans (neovm-eval, which owns
    /// the subr machinery and the generated inventory). Its files are named
    /// relative to its manifest and imported through `crate::`.
    Scanned,
    /// Another workspace crate. Its files are named relative to the
    /// workspace root and imported through its library name.
    #[allow(dead_code)] // Fixture-tested; the neovm-value move names the first production one.
    Workspace {
        /// The library name a `use` path starts with, e.g. `neovm_value`.
        library: &'static str,
        /// The crate's manifest directory relative to the workspace root.
        manifest: &'static str,
    },
}

/// A source file named by its owning crate and its path inside that crate.
#[derive(Clone, Copy)]
pub struct CrateSource {
    pub owner: SourceCrate,
    /// Relative to the owning crate's manifest directory, e.g. `src/lib.rs`.
    pub path: &'static str,
}

impl CrateSource {
    pub const fn scanned(path: &'static str) -> Self {
        Self {
            owner: SourceCrate::Scanned,
            path,
        }
    }

    pub fn file(self, manifest: &Path, project_root: &Path) -> PathBuf {
        match self.owner {
            SourceCrate::Scanned => manifest.join(self.path),
            SourceCrate::Workspace {
                manifest: crate_manifest,
                ..
            } => project_root.join(crate_manifest).join(self.path),
        }
    }

    /// The inventory's `source`: manifest-relative inside the scanned crate,
    /// workspace-relative for every other crate.
    pub fn name(self) -> String {
        match self.owner {
            SourceCrate::Scanned => self.path.to_string(),
            SourceCrate::Workspace { manifest, .. } => format!("{manifest}/{}", self.path),
        }
    }

    /// The module path a `use` in the scanned crate names this file by.
    pub fn module(self) -> Result<Vec<String>, String> {
        let relative = self
            .path
            .strip_prefix("src/")
            .and_then(|relative| relative.strip_suffix(".rs"))
            .ok_or_else(|| {
                format!(
                    "{}: registry definition is not a crate source file",
                    self.name()
                )
            })?;
        let root = match self.owner {
            SourceCrate::Scanned => "crate",
            SourceCrate::Workspace { library, .. } => library,
        };
        let mut segments = vec![root.to_string()];
        if relative != "lib" {
            segments.extend(relative.split('/').map(str::to_string));
        }
        if segments.last().is_some_and(|segment| segment == "mod") {
            segments.pop();
        }
        Ok(segments)
    }
}

/// Where a closed registry enum's variants are defined and where its
/// `world_registry!` classification is declared.
#[derive(Clone, Copy)]
pub enum RegistrySite {
    /// The enum and its classification marker share one module of the
    /// scanned crate.
    Colocated(&'static str),
    /// The neovm-core split moved the enum below `emacs_core`, possibly into
    /// another crate, where the `emacs_core` marker may not follow it. The
    /// marker stays in the scanned crate's upper module that imports the
    /// enum, so that registry site must name exactly the defining enum.
    Lowered {
        definition: CrateSource,
        registry: &'static str,
    },
}

impl RegistrySite {
    /// The module whose variants become catalog entries.
    fn definition(self) -> CrateSource {
        match self {
            RegistrySite::Colocated(path) => CrateSource::scanned(path),
            RegistrySite::Lowered { definition, .. } => definition,
        }
    }
}

/// The closed registries the inventory enumerates.
#[derive(Clone, Copy)]
pub struct RegistrySites {
    pub opcode: RegistrySite,
    pub leaf: RegistrySite,
}

/// The scanned crate's (neovm-eval) registry sites. A definition that moves
/// into another workspace crate becomes a `SourceCrate::Workspace` source,
/// and its registry site imports it through that crate's library name.
pub const REGISTRY_SITES: RegistrySites = RegistrySites {
    opcode: RegistrySite::Lowered {
        definition: CrateSource {
            owner: SourceCrate::Workspace {
                library: "neovm_value",
                manifest: "crates/neovm-value",
            },
            path: "src/tagged/bytecode/opcode.rs",
        },
        registry: "src/emacs_core/runtime/bytecode/opcode.rs",
    },
    leaf: RegistrySite::Colocated("src/emacs_core/lisp/native/subr/leaf.rs"),
};

/// Workspace crates outside the scanned crate that still declare subrs. They
/// are scanned in the production inventory only (fixtures stay self-contained)
/// and their inventory `source` names are workspace-relative, as for every
/// `SourceCrate::Workspace` file.
const WORKSPACE_SCAN_ROOTS: &[&str] = &[
    "crates/neovm-core",
    "crates/neovm-display",
    "crates/neovm-system",
];

fn parse_source(path: &Path) -> Result<syn::File, String> {
    let source =
        fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    syn::parse_file(&source).map_err(|error| format!("{}: {error}", path.display()))
}

/// Whether `tree` imports `module::name` under its own name.
fn use_tree_imports(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    module: &[String],
    name: &str,
) -> bool {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            let imports = use_tree_imports(&path.tree, prefix, module, name);
            prefix.pop();
            imports
        }
        syn::UseTree::Name(leaf) => leaf.ident == name && prefix.as_slice() == module,
        syn::UseTree::Rename(leaf) => {
            leaf.ident == name && leaf.rename == name && prefix.as_slice() == module
        }
        syn::UseTree::Group(group) => group
            .items
            .iter()
            .any(|tree| use_tree_imports(tree, prefix, module, name)),
        // A glob does not name the registry it would classify.
        syn::UseTree::Glob(_) => false,
    }
}

fn registry_variants(
    manifest: &Path,
    project_root: &Path,
    site: RegistrySite,
    expected: &str,
) -> Result<(Vec<Variant>, DeclarationMark), String> {
    match site {
        RegistrySite::Colocated(source) => {
            let path = manifest.join(source);
            let file = parse_source(&path)?;
            Ok((
                enum_variants(&path, &file, expected)?,
                registry_mark(&path, &file, expected)?,
            ))
        }
        RegistrySite::Lowered {
            definition,
            registry,
        } => {
            let definition_path = definition.file(manifest, project_root);
            let definition_file = parse_source(&definition_path)?;
            let variants = enum_variants(&definition_path, &definition_file, expected)?;
            match registry_mark(&definition_path, &definition_file, expected)? {
                DeclarationMark::Unmarked => {}
                DeclarationMark::World => {
                    return Err(format!(
                        "{}: world_registry!({expected}) belongs at its registry site {registry}",
                        definition_path.display()
                    ));
                }
            }
            let registry_path = manifest.join(registry);
            let registry_file = parse_source(&registry_path)?;
            let module = definition.module()?;
            let imported = registry_file.items.iter().any(|item| match item {
                Item::Use(item) if item.leading_colon.is_none() && !test_only(&item.attrs) => {
                    use_tree_imports(&item.tree, &mut Vec::new(), &module, expected)
                }
                _ => false,
            });
            if !imported {
                return Err(format!(
                    "{}: registry site does not import the {expected} defined in {}; expected `use {}::{expected};`",
                    registry_path.display(),
                    definition.name(),
                    module.join("::")
                ));
            }
            Ok((
                variants,
                registry_mark(&registry_path, &registry_file, expected)?,
            ))
        }
    }
}

fn registry_mark(path: &Path, file: &syn::File, expected: &str) -> Result<DeclarationMark, String> {
    let mut mark = DeclarationMark::Unmarked;
    for item in &file.items {
        if let Item::Macro(item) = item
            && last_ident(&item.mac.path).as_deref() == Some("world_registry")
        {
            let registry = syn::parse2::<syn::Ident>(item.mac.tokens.clone()).map_err(|error| {
                format!("{}: invalid world_registry marker: {error}", path.display())
            })?;
            if registry == expected {
                match mark {
                    DeclarationMark::Unmarked => mark = DeclarationMark::World,
                    DeclarationMark::World => {
                        return Err(format!(
                            "{}: duplicate authority classification for registry {expected}",
                            path.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(mark)
}

fn enum_variants(path: &Path, file: &syn::File, expected: &str) -> Result<Vec<Variant>, String> {
    let declaration = file
        .items
        .iter()
        .find_map(|item| match item {
            Item::Enum(item) if item.ident == expected => Some(item),
            _ => None,
        })
        .ok_or_else(|| format!("{}: missing enum {expected}", path.display()))?;
    Ok(declaration
        .variants
        .iter()
        .map(|variant| {
            let name = variant.ident.to_string();
            let pattern = match &variant.fields {
                Fields::Unit => name.clone(),
                Fields::Unnamed(_) => format!("{name}(..)"),
                Fields::Named(_) => format!("{name} {{ .. }}"),
            };
            Variant { name, pattern }
        })
        .collect())
}

fn kind_name(kind: CatalogKind) -> &'static str {
    match kind {
        CatalogKind::Primitive => "Primitive",
        CatalogKind::Opcode => "Opcode",
        CatalogKind::Leaf => "Leaf",
        CatalogKind::Alias => "Alias",
    }
}

fn authority_name(classification: Classification) -> Result<&'static str, String> {
    match classification {
        Classification::Unclassified => {
            Err("primitive inventory: missing authority classification".into())
        }
        Classification::Classified(Authority::Scalar) => Ok("Scalar"),
        Classification::Classified(Authority::Sealed) => Ok("Sealed"),
        Classification::Classified(Authority::World) => Ok("World"),
    }
}

fn sealed_authority_name(authority: SealedAuthority) -> &'static str {
    match authority {
        SealedAuthority::ConsFieldRead => "ConsFieldRead",
        SealedAuthority::ConsFieldWrite => "ConsFieldWrite",
        SealedAuthority::ConsAllocation => "ConsAllocation",
        SealedAuthority::HashRead => "HashRead",
        SealedAuthority::CanonicalSymbol => "CanonicalSymbol",
        SealedAuthority::HeaderWord => "HeaderWord",
    }
}

fn return_disposition_name(disposition: ReturnDisposition) -> &'static str {
    match disposition {
        ReturnDisposition::OwnerLocal => "OwnerLocal",
        ReturnDisposition::NeedsSerialCleanup => "NeedsSerialCleanup",
    }
}

fn plain_var_access_name(access: PlainVarAccess) -> &'static str {
    match access {
        PlainVarAccess::Ref => "Ref",
        PlainVarAccess::Set => "Set",
        PlainVarAccess::Bind => "Bind",
        PlainVarAccess::Unbind => "Unbind",
    }
}

fn arith_operands_name(operands: ArithOperands) -> &'static str {
    match operands {
        ArithOperands::Numeric => "Numeric",
        ArithOperands::MarkerInvolved => "MarkerInvolved",
    }
}

fn class_expr(class: ParallelClass) -> String {
    match class {
        ParallelClass::World => "ParallelClass::World".into(),
        ParallelClass::Scalar => "ParallelClass::Scalar".into(),
        ParallelClass::Sealed(authority) => format!(
            "ParallelClass::Sealed(SealedAuthority::{})",
            sealed_authority_name(authority)
        ),
    }
}

fn variant_expr(variant: Option<ParallelVariant>) -> String {
    match variant {
        None => "None".into(),
        Some(ParallelVariant::Return(disposition)) => format!(
            "Some(ParallelVariant::Return(ReturnDisposition::{}))",
            return_disposition_name(disposition)
        ),
        Some(ParallelVariant::PlainVar(access)) => format!(
            "Some(ParallelVariant::PlainVar(PlainVarAccess::{}))",
            plain_var_access_name(access)
        ),
        Some(ParallelVariant::Arith(operands)) => format!(
            "Some(ParallelVariant::Arith(ArithOperands::{}))",
            arith_operands_name(operands)
        ),
    }
}

fn reentry_expr(reentry: FastPathReentry) -> &'static str {
    match reentry {
        FastPathReentry::CannotReenter => "FastPathReentry::CannotReenter",
        FastPathReentry::MayReenter => "FastPathReentry::MayReenter",
    }
}

/// The generated expression for one executor arm. The exhaustive match over
/// the three closed vocabularies is the compile-time guard: a new authority,
/// split or operand kind cannot be generated without naming its arm.
fn arm_expr(
    class: ParallelClass,
    variant: Option<ParallelVariant>,
) -> Result<&'static str, String> {
    let arm = dispatch_arm(class, variant).map_err(|error| {
        format!("dispatch row for class {class:?} variant {variant:?} is malformed: {error:?}")
    })?;
    Ok(match arm {
        ParallelArm::Scalar => "ParallelArm::Scalar",
        ParallelArm::Sealed(SealedAuthority::ConsFieldRead) => {
            "ParallelArm::Sealed(SealedAuthority::ConsFieldRead)"
        }
        ParallelArm::Sealed(SealedAuthority::ConsFieldWrite) => {
            "ParallelArm::Sealed(SealedAuthority::ConsFieldWrite)"
        }
        ParallelArm::Sealed(SealedAuthority::ConsAllocation) => {
            "ParallelArm::Sealed(SealedAuthority::ConsAllocation)"
        }
        ParallelArm::Sealed(SealedAuthority::HashRead) => {
            "ParallelArm::Sealed(SealedAuthority::HashRead)"
        }
        ParallelArm::Sealed(SealedAuthority::CanonicalSymbol) => {
            "ParallelArm::Sealed(SealedAuthority::CanonicalSymbol)"
        }
        ParallelArm::Sealed(SealedAuthority::HeaderWord) => {
            "ParallelArm::Sealed(SealedAuthority::HeaderWord)"
        }
        ParallelArm::World(WorldSplit::Escape) => "ParallelArm::World(WorldSplit::Escape)",
        ParallelArm::World(WorldSplit::Return(ReturnDisposition::OwnerLocal)) => {
            "ParallelArm::World(WorldSplit::Return(ReturnDisposition::OwnerLocal))"
        }
        ParallelArm::World(WorldSplit::Return(ReturnDisposition::NeedsSerialCleanup)) => {
            "ParallelArm::World(WorldSplit::Return(ReturnDisposition::NeedsSerialCleanup))"
        }
        ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Ref)) => {
            "ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Ref))"
        }
        ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Set)) => {
            "ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Set))"
        }
        ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Bind)) => {
            "ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Bind))"
        }
        ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Unbind)) => {
            "ParallelArm::World(WorldSplit::PlainVar(PlainVarAccess::Unbind))"
        }
        ParallelArm::World(WorldSplit::Arith(ArithOperands::Numeric)) => {
            "ParallelArm::World(WorldSplit::Arith(ArithOperands::Numeric))"
        }
        ParallelArm::World(WorldSplit::Arith(ArithOperands::MarkerInvolved)) => {
            "ParallelArm::World(WorldSplit::Arith(ArithOperands::MarkerInvolved))"
        }
    })
}

fn class_text(class: ParallelClass) -> String {
    match class {
        ParallelClass::World => "World".into(),
        ParallelClass::Scalar => "Scalar".into(),
        ParallelClass::Sealed(authority) => {
            format!("Sealed({})", sealed_authority_name(authority))
        }
    }
}

fn variant_text(variant: Option<ParallelVariant>) -> Option<String> {
    match variant {
        None => None,
        Some(ParallelVariant::Return(disposition)) => {
            Some(format!("Return({})", return_disposition_name(disposition)))
        }
        Some(ParallelVariant::PlainVar(access)) => {
            Some(format!("PlainVar({})", plain_var_access_name(access)))
        }
        Some(ParallelVariant::Arith(operands)) => {
            Some(format!("Arith({})", arith_operands_name(operands)))
        }
    }
}

// Only top-level literal-name defalias forms are part of this shipped source
// registry. Nonliteral target expressions stay World-only, with no claimed
// symbol target; runtime alias resolution remains authoritative.
fn alias_records(source: &str, records: &mut Vec<Record>) -> Result<(), String> {
    for line in source.lines() {
        let Some(tail) = line.strip_prefix("(defalias '") else {
            continue;
        };
        let name_end = tail
            .find(char::is_whitespace)
            .ok_or_else(|| "lisp/subr.el: cannot parse literal defalias declaration".to_string())?;
        let name = &tail[..name_end];
        let definition = tail[name_end..].trim_start();
        let quoted = definition
            .strip_prefix("#'")
            .or_else(|| definition.strip_prefix('\''));
        let target = quoted.map(|definition| {
            definition
                .split(|character: char| character.is_whitespace() || character == ')')
                .next()
                .unwrap_or_default()
                .to_string()
        });
        if name.is_empty() || target.as_ref().is_some_and(String::is_empty) {
            return Err("lisp/subr.el: empty literal defalias name or target".into());
        }
        records.push(Record {
            kind: CatalogKind::Alias,
            name: name.into(),
            source: "lisp/subr.el".into(),
            classification: Classification::Classified(Authority::World),
            class: ParallelClass::World,
            variant: None,
            reentry: FastPathReentry::MayReenter,
            target,
        });
    }
    Ok(())
}

/// Apply the evidence-bearing P3 declarations to the scanned registrations,
/// let source aliases inherit their resolved primitive target, then run the
/// same closed-world gate the catalog tests run over the generated table.
/// No declaration may name a missing registration, and nothing outside the
/// canonical declarations may leave the World default.
fn apply_parallel_catalog(records: &mut Vec<Record>) -> Result<(), String> {
    for declaration in ADMITTED {
        let Some(record) = records
            .iter_mut()
            .find(|record| record.kind == declaration.kind && record.name == declaration.name)
        else {
            return Err(format!(
                "parallel catalog: {} {:?} declaration has no registration in the scanned source (evidence: {})",
                kind_name(declaration.kind),
                declaration.name,
                declaration.evidence
            ));
        };
        record.class = declaration.class;
        record.variant = declaration.variant;
    }
    let primitives = records
        .iter()
        .filter(|record| record.kind == CatalogKind::Primitive)
        .map(|record| (record.name.clone(), record.class, record.variant))
        .collect::<Vec<_>>();
    for record in records.iter_mut() {
        if record.kind != CatalogKind::Alias {
            continue;
        }
        let inherited = record
            .target
            .as_ref()
            .and_then(|target| primitives.iter().find(|(name, _, _)| name == target))
            .map(|(_, class, variant)| (*class, *variant))
            .unwrap_or((ParallelClass::World, None));
        record.class = inherited.0;
        record.variant = inherited.1;
    }
    let rows = records
        .iter()
        .map(|record| CatalogRow {
            kind: record.kind,
            name: &record.name,
            class: record.class,
            variant: record.variant,
            alias_target: record.target.as_deref(),
        })
        .collect::<Vec<_>>();
    canonical_parallel_error(&rows, ADMITTED)
        .map_err(|error| format!("parallel catalog architecture gate: {error}"))
}

/// Fold the green-guard fast-path re-entry axis into the same records the
/// generated dispatch table is built from. The one source is
/// `INLINED_NATIVE_OPS`: every declared call-free name must resolve to
/// exactly one registered Primitive, so a rename or removal fails generation
/// instead of silently classifying no dispatch row.
fn apply_reentry_catalog(records: &mut [Record]) -> Result<(), String> {
    for name in INLINED_NATIVE_OPS {
        let mut found = 0;
        for record in records.iter_mut() {
            if record.kind == CatalogKind::Primitive && record.name == name {
                record.reentry = FastPathReentry::CannotReenter;
                found += 1;
            }
        }
        if found != 1 {
            return Err(format!(
                "reentry catalog: call-free name {name:?} has {found} registered primitive rows (expected exactly 1)"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ParallelGate {
    /// Production source: P3 declarations must match the scanned
    /// registrations and the canonical totals exactly.
    Canonical,
    /// Mock syntax fixtures carry no production catalog.
    Syntactic,
}

pub fn generate(manifest: &Path, project_root: &Path, out: &Path) -> Result<(), String> {
    generate_inner(
        manifest,
        project_root,
        out,
        ParallelGate::Canonical,
        REGISTRY_SITES,
    )
}

/// Mock-syntax fixtures validate their registration grammar only.
#[allow(dead_code)]
pub fn generate_fixture(
    manifest: &Path,
    project_root: &Path,
    out: &Path,
    sites: RegistrySites,
) -> Result<(), String> {
    generate_inner(manifest, project_root, out, ParallelGate::Syntactic, sites)
}

fn generate_inner(
    manifest: &Path,
    project_root: &Path,
    out: &Path,
    parallel_gate: ParallelGate,
    sites: RegistrySites,
) -> Result<(), String> {
    // `(sort key, inventory source name, path)`. The sort key is the file's
    // path relative to its OWN crate root, so the generated order keeps the
    // pre-split relative order across crates instead of grouping by crate.
    let mut files: Vec<(String, String, PathBuf)> = Vec::new();
    let mut primary = Vec::new();
    source_files(&manifest.join("src"), &mut primary)?;
    for path in primary {
        let relative = path
            .strip_prefix(manifest)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        files.push((relative.clone(), relative, path));
    }
    if parallel_gate == ParallelGate::Canonical {
        for root in WORKSPACE_SCAN_ROOTS {
            let root = project_root.join(root);
            let mut extra = Vec::new();
            source_files(&root.join("src"), &mut extra)?;
            for path in extra {
                let name = path
                    .strip_prefix(project_root)
                    .map_err(|error| error.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                let key = path
                    .strip_prefix(&root)
                    .map_err(|error| error.to_string())?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.push((key, name, path));
            }
        }
    }
    files.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let mut parsed = Vec::with_capacity(files.len());
    for (_, relative, path) in files {
        let file = parse_source(&path)?;
        parsed.push((relative, path, file));
    }
    let test_only_files =
        TestOnlyFiles::of(parsed.iter().map(|(_, path, file)| (path.as_path(), file)));
    let mut records = Vec::new();
    for (relative, path, file) in parsed {
        if test_only_files.contains(&path) {
            continue;
        }
        let mut scanner = Scanner {
            records: &mut records,
            source: relative,
            mark: DeclarationMark::Unmarked,
            pure_template: DeclarationMark::Unmarked,
            context: ScanContext::Production,
            template_constructors: 0,
            evaluator_templates: 0,
            errors: Vec::new(),
        };
        scanner.visit_file(&file);
        if scanner.source == "src/emacs_core/runtime/eval/subrs.rs"
            && scanner.evaluator_templates != 2
        {
            scanner.errors.push(format!(
                "{}: expected exactly two explicitly World-classified evaluator templates, found {}",
                scanner.source, scanner.evaluator_templates
            ));
        }
        if !scanner.errors.is_empty() {
            return Err(scanner.errors.join("\n"));
        }
    }
    let (opcodes, opcode_mark) = registry_variants(manifest, project_root, sites.opcode, "Op")?;
    let (leaves, leaf_mark) = registry_variants(manifest, project_root, sites.leaf, "LeafId")?;
    for (kind, site, variants, mark) in [
        (CatalogKind::Opcode, sites.opcode, &opcodes, opcode_mark),
        (CatalogKind::Leaf, sites.leaf, &leaves, leaf_mark),
    ] {
        let source = site.definition().name();
        let classification = match mark {
            DeclarationMark::Unmarked => Classification::Unclassified,
            DeclarationMark::World => Classification::Classified(Authority::World),
        };
        for variant in variants {
            records.push(Record {
                kind,
                name: variant.name.clone(),
                source: source.clone(),
                classification,
                class: ParallelClass::World,
                variant: None,
                reentry: FastPathReentry::MayReenter,
                target: None,
            });
        }
    }
    let aliases_path = project_root.join("lisp/subr.el");
    let aliases_source = fs::read_to_string(&aliases_path)
        .map_err(|error| format!("{}: {error}", aliases_path.display()))?;
    alias_records(&aliases_source, &mut records)?;
    if parallel_gate == ParallelGate::Canonical {
        apply_parallel_catalog(&mut records)?;
        apply_reentry_catalog(&mut records)?;
    }

    let schema_entries = records
        .iter()
        .map(|record| SchemaEntry {
            kind: record.kind,
            name: &record.name,
            classification: record.classification,
        })
        .collect::<Vec<_>>();
    if let Err(error) = schema::validate(&schema_entries) {
        let detail = match error {
            SchemaError::UnclassifiedPrimitive => records
                .iter()
                .find(|record| record.classification == Classification::Unclassified)
                .map(|record| format!("{} ({})", record.name, record.source))
                .unwrap_or_default(),
            SchemaError::DuplicateRegistration => {
                let mut detail = String::new();
                for (index, record) in records.iter().enumerate() {
                    if records[..index]
                        .iter()
                        .any(|earlier| earlier.kind == record.kind && earlier.name == record.name)
                    {
                        detail = format!("{} ({})", record.name, record.source);
                        break;
                    }
                }
                detail
            }
        };
        let message = match error {
            SchemaError::UnclassifiedPrimitive => {
                "primitive inventory: missing authority classification"
            }
            SchemaError::DuplicateRegistration => "primitive inventory: duplicate registration",
        };
        return Err(format!("{message}: {detail}"));
    }

    let mut generated = String::from("// Generated by build_support/pentry_inventory.rs.\n");
    generated.push_str("#[allow(dead_code)] // E1 cold inventory has no production consumer.\n");
    generated.push_str("pub(super) static INVENTORY: &[InventoryEntry] = &[\n");
    let mut json_entries = Vec::new();
    for record in &records {
        let kind = kind_name(record.kind);
        let authority = authority_name(record.classification)?;
        let class = class_expr(record.class);
        let variant = variant_expr(record.variant);
        let target = match &record.target {
            Some(target) => format!("Some({target:?})"),
            None => "None".into(),
        };
        generated.push_str(&format!(
            "    InventoryEntry {{ kind: CatalogKind::{kind}, name: {:?}, source: {:?}, authority: Authority::{authority}, class: {class}, variant: {variant}, target: {target} }},\n",
            record.name, record.source
        ));
        json_entries.push(serde_json::json!({
            "kind": kind,
            "name": record.name,
            "source": record.source,
            "authority": authority,
            "class": class_text(record.class),
            "variant": variant_text(record.variant),
            "target": record.target,
        }));
    }
    generated.push_str("];\n");
    // Dense cold P8/E4-T admission tables, indexed by the E1 registration
    // index (the exact order of INVENTORY). No serial dispatcher reads them.
    generated.push_str("/// Dense cold P3 admission table indexed by the E1 registration index.\n");
    generated.push_str("/// E4-T is dormant: no serial dispatcher reads this table.\n");
    generated.push_str("#[allow(dead_code)]\n");
    generated.push_str("pub(crate) static PARALLEL_CLASSES: &[ParallelClass] = &[\n");
    for record in &records {
        generated.push_str(&format!("    {},\n", class_expr(record.class)));
    }
    generated.push_str("];\n");
    generated
        .push_str("/// Dense cold E4 typed-variant table indexed by the E1 registration index.\n");
    generated.push_str("/// E4-T is dormant: no serial dispatcher reads this table.\n");
    generated.push_str("#[allow(dead_code)]\n");
    generated.push_str("pub(crate) static PARALLEL_VARIANTS: &[Option<ParallelVariant>] = &[\n");
    for record in &records {
        generated.push_str(&format!("    {},\n", variant_expr(record.variant)));
    }
    generated.push_str("];\n");
    // The E4-S0 dispatch row: one Scalar/Sealed/World arm and the folded
    // green-guard re-entry axis per E1 entry. This is the single generated
    // classification source; no serial dispatcher reads it.
    generated.push_str(
        "/// Dense cold E4 dispatch rows indexed by the E1 registration index:\n\
         /// the executor arm plus the folded FastPathReentry axis.\n\
         /// E4-S0 is dormant: no serial dispatcher reads this table.\n",
    );
    generated.push_str("#[allow(dead_code)]\n");
    generated.push_str("pub(crate) static PARALLEL_DISPATCH: &[DispatchSlot] = &[\n");
    for record in &records {
        let arm = arm_expr(record.class, record.variant)?;
        generated.push_str(&format!(
            "    DispatchSlot {{ arm: {arm}, reentry: {} }},\n",
            reentry_expr(record.reentry)
        ));
    }
    generated.push_str("];\n");
    // The lowering-facing query over the same axis. Only non-default
    // (CannotReenter) names are stored; ascending so the runtime lookup is a
    // binary search and a drift from INLINED_NATIVE_OPS is visible here.
    let mut reentry_names = records
        .iter()
        .filter(|record| {
            record.kind == CatalogKind::Primitive
                && record.reentry == FastPathReentry::CannotReenter
        })
        .map(|record| (record.name.as_str(), record.reentry))
        .collect::<Vec<_>>();
    reentry_names.sort_by(|left, right| left.0.cmp(right.0));
    generated.push_str(
        "/// Ascending call-free names (the generated projection of\n\
         /// INLINED_NATIVE_OPS). The lowering queries this; no serial\n\
         /// dispatcher reads it.\n",
    );
    generated.push_str("#[allow(dead_code)]\n");
    generated.push_str("pub(super) static REENTRY_NAMES: &[(&str, FastPathReentry)] = &[\n");
    for (name, reentry) in &reentry_names {
        generated.push_str(&format!("    ({name:?}, {}),\n", reentry_expr(*reentry)));
    }
    generated.push_str("];\n");
    generated.push_str(
        "#[allow(dead_code)] // The lowering-facing query; no serial dispatcher reads it.\n\
         pub(super) fn reentry_of_primitive_name(name: &str) -> FastPathReentry {\n\
         \x20   match REENTRY_NAMES.binary_search_by(|(entry, _)| (*entry).cmp(name)) {\n\
         \x20       Ok(index) => REENTRY_NAMES[index].1,\n\
         \x20       Err(_) => FastPathReentry::MayReenter,\n\
         \x20   }\n\
         }\n",
    );
    for (table, function, dispatch_function, argument, variants, kind) in [
        (
            "OPCODES",
            "opcode_class",
            "opcode_dispatch",
            "crate::emacs_core::bytecode::Op",
            &opcodes,
            CatalogKind::Opcode,
        ),
        (
            "LEAVES",
            "leaf_class",
            "leaf_dispatch",
            "crate::emacs_core::subr::leaf::LeafId",
            &leaves,
            CatalogKind::Leaf,
        ),
    ] {
        let slots = variants
            .iter()
            .map(|variant| {
                records
                    .iter()
                    .find(|record| record.kind == kind && record.name == variant.name)
                    .map(|record| (record.class, record.variant, record.reentry))
                    .unwrap_or((ParallelClass::World, None, FastPathReentry::MayReenter))
            })
            .collect::<Vec<_>>();
        let classes = slots.iter().map(|(class, _, _)| *class).collect::<Vec<_>>();
        generated.push_str("#[allow(dead_code)] // E1 cold registry has no production consumer.\n");
        generated.push_str(&format!(
            "pub(super) static {table}: &[(&str, ParallelClass)] = &[\n"
        ));
        for (variant, class) in variants.iter().zip(&classes) {
            generated.push_str(&format!(
                "    ({:?}, {}),\n",
                variant.name,
                class_expr(*class)
            ));
        }
        generated.push_str("];\n");
        let reference = if table == "OPCODES" { "&" } else { "" };
        generated.push_str(
            "#[allow(dead_code)] // E1 exhaustive projection is not installed in dispatch.\n",
        );
        generated.push_str(&format!(
            "pub(super) fn {function}(entry: {reference}{argument}) -> ParallelClass {{\n    match entry {{\n"
        ));
        for (variant, class) in variants.iter().zip(&classes) {
            generated.push_str(&format!(
                "        {argument}::{} => {},\n",
                variant.pattern,
                class_expr(*class)
            ));
        }
        generated.push_str("    }\n}\n");
        // The E4 arm projection over the same site, including the typed
        // variant and the re-entry axis, so an opcode site needs one match.
        generated.push_str(
            "#[allow(dead_code)] // E1 exhaustive dispatch projection; E4 consumes it cold.\n",
        );
        generated.push_str(&format!(
            "pub(super) fn {dispatch_function}(entry: {reference}{argument}) -> DispatchSlot {{\n    match entry {{\n"
        ));
        for (variant, (class, variant_opt, reentry)) in variants.iter().zip(&slots) {
            let arm = arm_expr(*class, *variant_opt)?;
            generated.push_str(&format!(
                "        {argument}::{} => DispatchSlot {{ arm: {arm}, reentry: {} }},\n",
                variant.pattern,
                reentry_expr(*reentry)
            ));
        }
        generated.push_str("    }\n}\n");
    }
    let json = serde_json::json!({
        "schema_version": 1,
        "scope": "all source configurations; installed coverage is checked separately",
        "entries": json_entries,
    });
    #[expect(
        clippy::disallowed_methods,
        reason = "build-script output in generate_inner: this build writes generated sources into its own OUT_DIR; no other process publishes them."
    )]
    fs::write(out.join("pentry_inventory.rs"), generated)
        .map_err(|error| format!("write generated Rust inventory: {error}"))?;
    #[expect(
        clippy::disallowed_methods,
        reason = "build-script output in generate_inner: this build writes generated sources into its own OUT_DIR; no other process publishes them."
    )]
    fs::write(
        out.join("pentry-inventory.json"),
        serde_json::to_vec_pretty(&json)
            .map_err(|error| format!("encode inventory JSON: {error}"))?,
    )
    .map_err(|error| format!("write inventory JSON: {error}"))?;
    Ok(())
}
