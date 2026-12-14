//! Architecture guard: `ProcessHostError` carries an errno, never
//! `std::io::Error`.
//!
//! GNU's Lisp boundary renders an OS failure from `emacs_strerror`
//! (`src/emacs.c:3254`); Rust's `io::Error` Display appends "(os error N)",
//! which GNU never emits. Keeping `io::Error` out of the process host's error
//! type is what makes that suffix structurally unable to reach Lisp: the
//! condition comes from `Errno::condition` (`src/fileio.c:265-290`) and the
//! text from `emacs_strerror`.
//!
//! The guard parses the defining file and fails closed when the enum is
//! missing, when any variant field mentions `io::Error` (directly, behind a
//! reference, in a tuple/slice/array, or inside generic arguments), and when
//! the enum is defined more than once in that file.

use std::path::PathBuf;

/// Every type shape that can smuggle `io::Error` into a variant field.
fn mentions_io_error(ty: &syn::Type) -> bool {
    match ty {
        syn::Type::Path(path) => {
            let segments: Vec<String> = path
                .path
                .segments
                .iter()
                .map(|segment| segment.ident.to_string())
                .collect();
            let direct = segments.last().is_some_and(|last| last == "Error")
                && segments.iter().any(|segment| segment == "io");
            direct
                || path.path.segments.iter().any(|segment| {
                    matches!(
                        &segment.arguments,
                        syn::PathArguments::AngleBracketed(args)
                            if args.args.iter().any(|arg| match arg {
                                syn::GenericArgument::Type(inner) => mentions_io_error(inner),
                                _ => false,
                            })
                    )
                })
        }
        syn::Type::Reference(reference) => mentions_io_error(&reference.elem),
        syn::Type::Tuple(tuple) => tuple.elems.iter().any(mentions_io_error),
        syn::Type::Slice(slice) => mentions_io_error(&slice.elem),
        syn::Type::Array(array) => mentions_io_error(&array.elem),
        syn::Type::Group(group) => mentions_io_error(&group.elem),
        syn::Type::Paren(paren) => mentions_io_error(&paren.elem),
        _ => false,
    }
}

fn process_types_path() -> PathBuf {
    super::architecture_production_source_roots::crates_dir()
        .join("neovm-system/src/emacs_core/system/process/types.rs")
}

/// Parse the defining file (the test fails if it cannot be read or parsed, so
/// moving the enum leaves a red guard rather than a silent pass).
#[test]
fn process_host_error_carries_errno_not_io_error() {
    let path = process_types_path();
    let source = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let file = syn::parse_file(&source)
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()));

    let mut definitions = 0;
    let mut violations = Vec::new();
    for item in &file.items {
        let syn::Item::Enum(item_enum) = item else {
            continue;
        };
        if item_enum.ident != "ProcessHostError" {
            continue;
        }
        definitions += 1;
        for variant in &item_enum.variants {
            for field in &variant.fields {
                if mentions_io_error(&field.ty) {
                    violations.push(format!("{}::{}", item_enum.ident, variant.ident));
                }
            }
        }
    }

    assert_eq!(
        definitions,
        1,
        "expected exactly one ProcessHostError in {}",
        path.display()
    );
    assert!(
        violations.is_empty(),
        "ProcessHostError must carry Errno, not io::Error: {violations:?}"
    );
}

/// Negative control: the scanner must recognize each smuggling shape.
#[test]
fn mention_scanner_rejects_every_io_error_shape() {
    for source in [
        "struct S { e: std::io::Error }",
        "struct S { e: io::Error }",
        "struct S { e: &'static std::io::Error }",
        "struct S { e: (u8, std::io::Error) }",
        "struct S { e: [std::io::Error; 1] }",
        "struct S { e: Option<std::io::Error> }",
        "struct S { e: Result<(), std::io::Error> }",
    ] {
        let item: syn::Item = syn::parse_str(source).expect("test input parses");
        let syn::Item::Struct(item_struct) = item else {
            panic!("test input must be a struct");
        };
        let field = item_struct.fields.iter().next().expect("one field");
        assert!(
            mentions_io_error(&field.ty),
            "scanner missed io::Error in {source}"
        );
    }
    let item: syn::Item = syn::parse_str("struct S { e: Errno }").expect("test input parses");
    let syn::Item::Struct(item_struct) = item else {
        panic!("test input must be a struct");
    };
    let field = item_struct.fields.iter().next().expect("one field");
    assert!(!mentions_io_error(&field.ty), "Errno must be accepted");
}
