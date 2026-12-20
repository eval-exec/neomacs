//! The production catalogs must expose the agreed fixed-entry ABI.
//!
//! This is a calling-convention migration guard, not a GNU behavior RED.
//! GNU's finite arities are independently declared in window.c:485,
//! xdisp.c:12136, and font.c:3999/4210. The terminal arity is the existing
//! Neo declaration. Synthetic functions are type witnesses and never run.

use neovm_eval::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin4, NativeFn, SubrArity, SubrBatch, SubrSpec,
};
use neovm_value::value::Value;
use std::mem::discriminant;

fn named_spec(batch: SubrBatch, name: &str) -> SubrSpec {
    batch
        .specs()
        .iter()
        .copied()
        .find(|spec| spec.name() == name)
        .unwrap_or_else(|| panic!("the production catalog must declare {name}"))
}

fn assert_entry_abi(actual: SubrSpec, expected: SubrSpec) {
    assert_eq!(actual.name(), expected.name());
    assert_eq!(
        (actual.arity().min(), actual.arity().max()),
        (expected.arity().min(), expected.arity().max()),
        "{} must retain its declared Lisp arity",
        actual.name(),
    );
    // Keep the function type inferred: its defining module is private.
    // Comparing enum classes avoids function addresses and a new accessor.
    assert_eq!(
        discriminant(&actual.function().expect("a native production entry")),
        discriminant(&expected.function().expect("an ABI type witness")),
        "{} must expose its declared fixed Rust argument width",
        actual.name(),
    );
}

#[test]
fn finite_display_catalogs_use_the_declared_fixed_entry_abi() {
    let font = crate::emacs_core::font::SUBRS;
    let terminal = crate::emacs_core::neo::terminal::SUBRS;
    let cases = [
        (
            super::SPEC_SELECTED_WINDOW_00,
            SubrSpec::fixed0("selected-window", |_ctx| Ok(Value::NIL)),
        ),
        (
            super::SPEC_BUFFER_TEXT_PIXEL_SIZE_00,
            SubrSpec::fixed4(
                "buffer-text-pixel-size",
                |_ctx, _buffer, _window, _x_limit, _y_limit| Ok(Value::NIL),
                FixedMin4::Zero,
            ),
        ),
        (
            named_spec(font, "fontp"),
            SubrSpec::fixed2(
                "fontp",
                |_ctx, _object, _extra_type| Ok(Value::NIL),
                FixedMin2::One,
            ),
        ),
        (
            named_spec(font, "font-get"),
            SubrSpec::fixed2(
                "font-get",
                |_ctx, _font, _property| Ok(Value::NIL),
                FixedMin2::Two,
            ),
        ),
        (
            named_spec(terminal, "neomacs-terminal-create"),
            SubrSpec::fixed4(
                "neomacs-terminal-create",
                |_ctx, _buffer, _width, _height, _float| Ok(Value::NIL),
                FixedMin4::Three,
            ),
        ),
    ];
    for (actual, expected) in cases {
        assert_entry_abi(actual, expected);
    }
}

#[test]
fn existing_typed_display_and_many_font_entries_keep_their_abi() {
    assert_entry_abi(
        super::SPEC_HANDLE_SWITCH_FRAME_00,
        SubrSpec::fixed1(
            "handle-switch-frame",
            |_ctx, _event| Ok(Value::NIL),
            FixedMin1::One,
        ),
    );
    assert_entry_abi(
        named_spec(crate::emacs_core::font::SUBRS, "font-spec"),
        SubrSpec::new(
            "font-spec",
            NativeFn::NoContextVec(|_arguments| Ok(Value::NIL)),
            SubrArity::new(0, None),
        ),
    );
}

#[test]
fn display_subrs_registrar_has_zero_vec_wrappers_and_zero_context_vec_specs() {
    let source = include_str!("../mod.rs");
    let vec_wrappers: Vec<(usize, &str)> = source
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("//") && line.contains("::std::vec![")
        })
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        vec_wrappers.is_empty(),
        "display_subrs/mod.rs must not allocate temporary `::std::vec![` argument buffers in fixed-arity wrappers; pass `&[...]` to a slice entry point instead:\n{vec_wrappers:#?}"
    );

    let vec_native_fns: Vec<(usize, &str)> = source
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("//")
                && (line.contains("NativeFn::ContextVec")
                    || line.contains("NativeFn::PureVec")
                    || line.contains("NativeFn::NoContextVec"))
        })
        .map(|(idx, line)| (idx + 1, line.trim()))
        .collect();
    assert!(
        vec_native_fns.is_empty(),
        "display_subrs/mod.rs must not register `NativeFn::*Vec` specs; use `SubrSpec::fixed*` or `NativeFn::ContextSlice` instead:\n{vec_native_fns:#?}"
    );
}
