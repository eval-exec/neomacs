//! A compiled source call enters the source evaluator before operand zero.
//! Raw Call bytecode accepts evaluated arguments and resolves its designator
//! too late for GNU eval.c:2452-2458. Keep it out of the ITU source emitter.

use syn::visit::{self, Visit};

struct RawCallPaths(Vec<String>);

impl<'ast> Visit<'ast> for RawCallPaths {
    fn visit_path(&mut self, path: &'ast syn::Path) {
        let segments: Vec<_> = path.segments.iter().map(|part| &part.ident).collect();
        if segments
            .windows(2)
            .any(|pair| *pair[0] == "Op" && (*pair[1] == "Call" || *pair[1] == "CallBuiltin"))
        {
            self.0.push(
                segments
                    .iter()
                    .map(|part| part.to_string())
                    .collect::<Vec<_>>()
                    .join("::"),
            );
        }
        visit::visit_path(self, path);
    }

    fn visit_use_tree(&mut self, tree: &'ast syn::UseTree) {
        if let syn::UseTree::Path(path) = tree
            && path.ident == "Op"
        {
            self.0.push("use Op variants directly".into());
        }
        visit::visit_use_tree(self, tree);
    }
}

#[test]
fn source_calls_do_not_bypass_the_operand_continuation() {
    let source = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../neovm-eval/src/emacs_core/runtime/eval/itu/emit.rs"
    ));
    let syntax = syn::parse_file(source).expect("parse the production ITU emitter");
    let mut paths = RawCallPaths(Vec::new());
    paths.visit_file(&syntax);
    assert!(
        paths.0.is_empty(),
        "source calls must enter the operand continuation: {:?}",
        paths.0,
    );
}
