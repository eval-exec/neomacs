//! Native Lisp declarations and dispatch metadata owned by GNU `src/eval.c`'s mirror.

use crate::emacs_core::eval::subr_abi::SubrValueExt;
use std::sync::OnceLock;

use super::*;
use crate::emacs_core::builtins::*;
use crate::emacs_core::subr::{
    FixedMin1, FixedMin2, FixedMin3, FixedMin4, FixedMin5, FixedMin6, FixedMin7,
};
#[doc(hidden)]
pub use crate::emacs_core::subr::{NativeFn, SubrArity, SubrSpec};

/// Evaluator-owned dispatch attached to a Lisp-visible subroutine declaration.
///
/// Keeping the handler beside the [`SubrSpec`] makes this the only table that
/// maps a Lisp name to evaluator behavior. Dispatch is exhaustive over these
/// enums rather than repeating the names in a second routing table.
#[derive(Clone, Copy)]
pub(super) enum EvaluatorHandler {
    SpecialForm(SpecialFormHandler),
    Callable(CallableHandler),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SpecialFormHandler {
    Quote,
    Function,
    Let,
    LetStar,
    Setq,
    If,
    And,
    Or,
    Cond,
    While,
    Progn,
    Prog1,
    Defvar,
    Defconst,
    Catch,
    UnwindProtect,
    ConditionCase,
    Interactive,
    SaveExcursion,
    SaveRestriction,
    SaveCurrentBuffer,
}

#[derive(Clone, Copy)]
pub(super) enum CallableHandler {
    Throw,
}

#[derive(Clone, Copy)]
struct EvaluatorSubr {
    spec: SubrSpec,
    handler: EvaluatorHandler,
}

impl EvaluatorSubr {
    #[doc(hidden)]
    pub const fn special(
        name: &'static str,
        arity: SubrArity,
        handler: SpecialFormHandler,
    ) -> Self {
        Self {
            spec: crate::emacs_core::subr::WorldSubr::new(SubrSpec::evaluator(
                name,
                arity,
                SubrDispatchKind::SpecialForm,
            ))
            .serial(),
            handler: EvaluatorHandler::SpecialForm(handler),
        }
    }

    #[doc(hidden)]
    pub const fn callable(name: &'static str, arity: SubrArity, handler: CallableHandler) -> Self {
        Self {
            spec: crate::emacs_core::subr::WorldSubr::new(SubrSpec::evaluator(
                name,
                arity,
                SubrDispatchKind::ContextCallable,
            ))
            .serial(),
            handler: EvaluatorHandler::Callable(handler),
        }
    }
}

/// Evaluator-owned callable objects installed in Lisp function cells.
const EVALUATOR_SUBRS: &[EvaluatorSubr] = &[
    EvaluatorSubr::special("quote", SubrArity::new(1, None), SpecialFormHandler::Quote),
    EvaluatorSubr::special(
        "function",
        SubrArity::new(1, None),
        SpecialFormHandler::Function,
    ),
    EvaluatorSubr::special("let", SubrArity::new(1, None), SpecialFormHandler::Let),
    EvaluatorSubr::special("let*", SubrArity::new(1, None), SpecialFormHandler::LetStar),
    EvaluatorSubr::special("setq", SubrArity::new(0, None), SpecialFormHandler::Setq),
    EvaluatorSubr::special("if", SubrArity::new(2, None), SpecialFormHandler::If),
    EvaluatorSubr::special("and", SubrArity::new(0, None), SpecialFormHandler::And),
    EvaluatorSubr::special("or", SubrArity::new(0, None), SpecialFormHandler::Or),
    EvaluatorSubr::special("cond", SubrArity::new(0, None), SpecialFormHandler::Cond),
    EvaluatorSubr::special("while", SubrArity::new(1, None), SpecialFormHandler::While),
    EvaluatorSubr::special("progn", SubrArity::new(0, None), SpecialFormHandler::Progn),
    EvaluatorSubr::special("prog1", SubrArity::new(1, None), SpecialFormHandler::Prog1),
    EvaluatorSubr::special(
        "defvar",
        SubrArity::new(1, None),
        SpecialFormHandler::Defvar,
    ),
    EvaluatorSubr::special(
        "defconst",
        SubrArity::new(2, None),
        SpecialFormHandler::Defconst,
    ),
    EvaluatorSubr::special("catch", SubrArity::new(1, None), SpecialFormHandler::Catch),
    EvaluatorSubr::special(
        "unwind-protect",
        SubrArity::new(1, None),
        SpecialFormHandler::UnwindProtect,
    ),
    EvaluatorSubr::special(
        "condition-case",
        SubrArity::new(2, None),
        SpecialFormHandler::ConditionCase,
    ),
    EvaluatorSubr::special(
        "interactive",
        SubrArity::new(0, None),
        SpecialFormHandler::Interactive,
    ),
    EvaluatorSubr::special(
        "save-excursion",
        SubrArity::new(0, None),
        SpecialFormHandler::SaveExcursion,
    ),
    EvaluatorSubr::special(
        "save-restriction",
        SubrArity::new(0, None),
        SpecialFormHandler::SaveRestriction,
    ),
    EvaluatorSubr::special(
        "save-current-buffer",
        SubrArity::new(0, None),
        SpecialFormHandler::SaveCurrentBuffer,
    ),
    EvaluatorSubr::callable("throw", SubrArity::new(2, Some(2)), CallableHandler::Throw),
];

/// `fboundp`'s C declaration. It moves beside its evaluator implementation
/// with the C14 registrar split (H3a); core's compatibility sequence registers
/// this same spec between the ordinary-eval and public-eval batches.
#[doc(hidden)]
pub const FBOUNDP_SUBR: SubrSpec = crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
    "fboundp",
    builtin_fboundp_1,
    FixedMin1::One
));

/// Cons NAME onto `charset-list', as GNU's charset writers do.
///
/// GNU keeps every charset and alias ever defined in `Vcharset_list', newest
/// first; `describe-character-set', `list-charset-chars' and anything else
/// enumerating charsets reads it.
fn push_onto_charset_list(ctx: &mut Context, name: Value) {
    let current = ctx
        .builtin_var_value_by_name("charset-list")
        .unwrap_or(Value::NIL);
    // Unconditionally, as GNU does: defining the same alias twice leaves two
    // entries in its list, and nothing in a normal session defines a charset
    // twice.
    ctx.store_variable_by_name("charset-list", Value::cons(name, current));
}

crate::emacs_core::subr::define_subrs! {
    // Diagnostics-only VM-profiler control subrs (feature `vm-profile`).
    #[cfg(feature = "vm-profile")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("neovm--vm-profile-reset", |ctx| {
        vm_profile_reset(ctx, ::std::vec![])
    })),
    #[cfg(feature = "vm-profile")]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neovm--vm-profile-dump",
        |ctx, fixed_arg_0| vm_profile_dump(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neovm--internal-panic",
        |ctx, fixed_arg_0| neovm_internal_panic(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "apply",
        NativeFn::ContextSlice(builtin_apply_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "funcall",
        NativeFn::ContextSlice(builtin_funcall_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "funcall-interactively",
        NativeFn::ContextSlice(builtin_funcall_interactively_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "funcall-with-delayed-message",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_funcall_with_delayed_message(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "defalias",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_defalias(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "provide",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_provide(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "require",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_require(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mapcan",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_mapcan(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mapcar",
        builtin_mapcar_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mapc",
        builtin_mapc_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "mapconcat",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_mapconcat(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "sort",
        NativeFn::ContextSlice(builtin_sort_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
            "functionp",
            builtin_functionp_1,
            FixedMin1::One
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "defvaralias",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_defvaralias(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    ))
        .requires_eval_state(),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
                "boundp",
                builtin_boundp_1,
                FixedMin1::One
            ))
            .leaf(&leaves::BOUNDP)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "default-toplevel-value",
        |ctx, fixed_arg_0| default_toplevel_value(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-default-toplevel-value",
        |ctx, fixed_arg_0, fixed_arg_1| {
            set_default_toplevel_value(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-make-var-non-special",
        |ctx, fixed_arg_0| builtin_internal_make_var_non_special(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "indirect-variable",
        |ctx, fixed_arg_0| builtin_indirect_variable(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "handler-bind-1",
            NativeFn::ContextVec(builtin_handler_bind_1),
            SubrArity::new(1, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbol-value",
        builtin_symbol_value_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbol-function",
        builtin_symbol_function_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set",
        builtin_set_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "fset",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_fset(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "makunbound",
        |ctx, fixed_arg_0| builtin_makunbound(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "fmakunbound",
        |ctx, fixed_arg_0| builtin_fmakunbound(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "macroexpand",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_macroexpand(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get",
        builtin_get_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "put",
        builtin_put_3,
        FixedMin3::Three
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "setplist",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_setplist(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbol-plist",
        |ctx, fixed_arg_0| builtin_symbol_plist_fn(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "indirect-function",
        builtin_indirect_function_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "signal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::eval::signal_entry::builtin_signal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "special-variable-p",
        builtin_special_variable_p_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "intern",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_intern_fn(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "intern-soft",
        builtin_intern_soft_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-hook-with-args",
        NativeFn::ContextSlice(builtin_run_hook_with_args),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-hook-with-args-until-success",
        NativeFn::ContextSlice(builtin_run_hook_with_args_until_success),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-hook-with-args-until-failure",
        NativeFn::ContextVec(builtin_run_hook_with_args_until_failure),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-hook-wrapped",
        NativeFn::ContextSlice(builtin_run_hook_wrapped),
        SubrArity::new(2, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "featurep",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_featurep(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("garbage-collect", |ctx| {
        builtin_garbage_collect(ctx, ::std::vec![])
    }))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "eval",
        builtin_eval_2,
        FixedMin2::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "barf-if-buffer-read-only",
        |ctx, fixed_arg_0| builtin_barf_if_buffer_read_only(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bury-buffer-internal",
        |ctx, fixed_arg_0| builtin_bury_buffer_internal(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "rename-buffer",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_rename_buffer(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                rename_buffer_interactive_spec,
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "base64-encode-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::fns::builtin_base64_encode_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "base64-decode-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::fns::builtin_base64_decode_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "base64url-encode-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::fns::builtin_base64url_encode_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "md5",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::fns::builtin_md5(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "secure-hash",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::fns::builtin_secure_hash(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-hash",
        |ctx, fixed_arg_0| {
            crate::emacs_core::fns::builtin_buffer_hash(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "compare-buffer-substrings",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            builtin_compare_buffer_substrings(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5
                ],
            )
        },
        FixedMin6::Six,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "internal--labeled-narrow-to-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_internal_labeled_narrow_to_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    ))
        .placeholder(NoEvalPlaceholder::Nil),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--labeled-widen",
        |ctx, fixed_arg_0| builtin_internal_labeled_widen(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    ))
        .placeholder(NoEvalPlaceholder::Nil),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
                "buffer-local-value",
                crate::emacs_core::eval::builtin_buffer_local_value_2,
                FixedMin2::Two,
            ))
            .leaf(&leaves::BUFFER_LOCAL_VALUE)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "local-variable-if-set-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_local_variable_if_set_p(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "variable-binding-locus",
        |ctx, fixed_arg_0| builtin_variable_binding_locus(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "interactive-form",
        |ctx, fixed_arg_0| builtin_interactive_form(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
            "search-forward",
            builtin_search_forward_4,
            FixedMin4::One
        ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("MSearch: ")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "search-backward",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_search_backward(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("MSearch backward: "),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
            "re-search-forward",
            builtin_re_search_forward_4,
            FixedMin4::One,
        ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("sRE search: "),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "re-search-backward",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_re_search_backward(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("sRE search backward: "),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "looking-at",
        builtin_looking_at_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "posix-looking-at",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_posix_looking_at(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "string-match",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_string_match_slice(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3])
        },
        FixedMin4::Two,
    )),
    // `string-match-p' is NOT here: GNU DEFUNs `string-match'
    // (src/search.c:442) and writes `string-match-p' as a `defsubst' over
    // it (lisp/subr.el:5941), so a compiled caller INLINES
    // `(string-match REGEXP STRING START t)' and never reads the cell
    // (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "posix-string-match",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_posix_string_match(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "match-beginning",
        builtin_match_beginning_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "match-end",
        builtin_match_end_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "match-data",
        builtin_match_data_3,
        FixedMin3::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "match-data--translate",
        |ctx, fixed_arg_0| builtin_match_data_translate(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-match-data",
        builtin_set_match_data_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "replace-match",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_replace_match(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-keymap",
        |ctx, fixed_arg_0| builtin_make_keymap(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-sparse-keymap",
        |ctx, fixed_arg_0| builtin_make_sparse_keymap(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "copy-keymap",
        |ctx, fixed_arg_0| builtin_copy_keymap(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "define-key",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_define_key(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "lookup-key",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_lookup_key(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    // `global-set-key' (lisp/subr.el:1545) and `local-set-key' (:1569) are
    // NOT here: GNU has no C version of either.  Both are Lisp over
    // `define-key' + `current-global-map' / `current-local-map', which ARE
    // registered just above (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "use-local-map",
        |ctx, fixed_arg_0| builtin_use_local_map(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "use-global-map",
        |ctx, fixed_arg_0| builtin_use_global_map(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-local-map", |ctx| {
        builtin_current_local_map(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-global-map", |ctx| {
        builtin_current_global_map(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "current-active-maps",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_current_active_maps(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-minor-mode-maps", |ctx| {
        builtin_current_minor_mode_maps(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "keymap-parent",
        |ctx, fixed_arg_0| builtin_keymap_parent(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-keymap-parent",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_set_keymap_parent(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "keymapp",
        |ctx, fixed_arg_0| builtin_keymapp(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "accessible-keymaps",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_accessible_keymaps(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "map-keymap",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_map_keymap(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "map-keymap-internal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_map_keymap_internal(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    ))
        .requires_eval_state(),
    // Timer functions (run-at-time, run-with-timer, run-with-idle-timer,
    // cancel-timer, timerp, timer-activate) are NOT C primitives in GNU
    // Emacs — they're defined in timer.el as Elisp functions.
    // The C layer only provides timer-check (in keyboard.rs) which reads
    // timer-list / timer-idle-list and calls timer-event-handler.
    // Registering them as Rust builtins would shadow the Elisp definitions
    // and create an incompatible parallel timer system.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "add-variable-watcher",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::advice::builtin_add_variable_watcher(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "remove-variable-watcher",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::advice::builtin_remove_variable_watcher(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-variable-watchers",
        |ctx, fixed_arg_0| {
            crate::emacs_core::advice::builtin_get_variable_watchers(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "get-pos-property",
        builtin_get_pos_property_3,
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "next-single-char-property-change",
        builtin_next_single_char_property_change_4,
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "previous-single-char-property-change",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_previous_single_char_property_change(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "next-char-property-change",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_next_char_property_change(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "previous-property-change",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_previous_property_change(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "previous-char-property-change",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_previous_char_property_change(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "pos-bol",
        builtin_pos_bol_1,
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "pos-eol",
        builtin_pos_eol_1,
        FixedMin1::Zero,
    )),
    // `transient-mark-mode' the FUNCTION is not here: it is a
    // `define-minor-mode' at lisp/simple.el:7614.  Only the VARIABLE is C
    // (DEFVAR_LISP, src/buffer.c:5835), and that stays (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-local-variable",
        |ctx, fixed_arg_0| {
            crate::emacs_core::custom::builtin_make_local_variable(ctx, &[fixed_arg_0])
        },
        FixedMin1::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                "vMake Local Variable: ",
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "local-variable-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::custom::builtin_local_variable_p(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-local-variables",
        |ctx, fixed_arg_0| {
            crate::emacs_core::custom::builtin_buffer_local_variables(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "kill-local-variable",
        |ctx, fixed_arg_0| {
            crate::emacs_core::custom::builtin_kill_local_variable(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                "vKill Local Variable: ",
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "autoload",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::autoload::builtin_autoload(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "autoload-do-load",
        crate::emacs_core::autoload::builtin_autoload_do_load_3,
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-idle-time", |ctx| {
        builtin_current_idle_time(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "format",
        NativeFn::ContextSlice(builtin_format_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "format-message",
        NativeFn::ContextSlice(builtin_format_message_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "message-box",
            NativeFn::ContextVec(builtin_message_box),
            SubrArity::new(1, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "message-or-box",
            NativeFn::ContextVec(builtin_message_or_box),
            SubrArity::new(1, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-message", |ctx| builtin_current_message(ctx, &[]))),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "read-from-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::reader::builtin_read_from_string(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "recent-keys",
        |ctx, fixed_arg_0| builtin_recent_keys(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "princ",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_princ(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "prin1",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_prin1(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "prin1-to-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_prin1_to_string(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "print",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_print(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "terpri",
        |ctx, fixed_arg_0, fixed_arg_1| builtin_terpri(ctx, ::std::vec![fixed_arg_0, fixed_arg_1]),
        FixedMin2::Zero,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "write-char",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_write_char(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "backtrace--locals",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::misc::builtin_backtrace_locals(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "backtrace-debug",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::misc::builtin_backtrace_debug(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "backtrace-eval",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::misc::builtin_backtrace_eval(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "backtrace-frame--internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::misc::builtin_backtrace_frame_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("recursion-depth", |ctx| {
        crate::emacs_core::misc::builtin_recursion_depth(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "kill-emacs",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_kill_emacs(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Zero,
    ))
        .requires_eval_state()
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("P")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "make-thread",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::threads::builtin_make_thread(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "neomacs-make-parallel-thread",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::threads::builtin_neomacs_make_parallel_thread(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "neomacs-thread-parallel-p",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_neomacs_thread_parallel_p(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("neomacs-parallel-stats", |ctx| {
        crate::emacs_core::threads::builtin_neomacs_parallel_stats(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread-join",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_join(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("thread-yield", |ctx| {
        crate::emacs_core::threads::builtin_thread_yield(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread-name",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_name(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread-live-p",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_live_p(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "threadp",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_threadp(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "thread-signal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::threads::builtin_thread_signal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-thread", |ctx| {
        crate::emacs_core::threads::builtin_current_thread(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("all-threads", |ctx| {
        crate::emacs_core::threads::builtin_all_threads(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread-last-error",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_last_error(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-mutex",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_make_mutex(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "mutex-name",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_mutex_name(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "mutex-lock",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_mutex_lock(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "mutex-unlock",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_mutex_unlock(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "mutexp",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_mutexp(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "make-condition-variable",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::threads::builtin_make_condition_variable(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "condition-variable-p",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_condition_variable_p(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "condition-name",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_condition_name(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "condition-mutex",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_condition_mutex(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "condition-wait",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_condition_wait(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "condition-notify",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::threads::builtin_condition_notify(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    // No `undo' and no `buffer-disable-undo' subr: GNU has neither in C.
    // `syms_of_undo' (src/undo.c:423-490) registers only `&Sundo_boundary'
    // (:435); `undo' is (defun undo (&optional arg) ...) at
    // lisp/simple.el:3466 and `buffer-disable-undo' is
    // (defun buffer-disable-undo (&optional buffer) ...) at
    // lisp/simple.el:3591.  Its partner `buffer-enable-undo' IS in C
    // (src/buffer.c:1829) and is registered above -- the pair is asymmetric
    // in GNU, and copying that asymmetry is the point.  DIVERGENCES.md 150.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "maphash",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::maphash::builtin_maphash(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mapatoms",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::symbols::builtin_mapatoms(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    // GNU `Sunintern` is `2, 2, 0`: the OBARRAY argument is mandatory (it may
    // be nil to default to `obarray`, but it must be supplied).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "unintern",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::symbols::builtin_unintern(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "assoc",
                builtin_assoc_3,
                FixedMin3::Two
            ))
            .requires_eval_state()
            .leaf(&leaves::ASSOC)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "plist-member",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_plist_member(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "documentation",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::doc::builtin_documentation(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "documentation-property",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::doc::builtin_documentation_property(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "eval-buffer",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            crate::emacs_core::lread::builtin_eval_buffer(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Zero,
    ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "eval-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::lread::builtin_eval_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    ))
        .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "error-message-string",
        |ctx, fixed_arg_0| {
            crate::emacs_core::print::builtin_error_message_string(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "char-equal",
        builtin_char_equal_2,
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "posix-search-forward",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::builtins::search::builtin_posix_search_forward(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("sPosix search: "),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "posix-search-backward",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::builtins::search::builtin_posix_search_backward(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                "sPosix search backward: ",
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "run-hooks",
        NativeFn::ContextVec(run_hooks_traced),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "load",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            load_traced(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "message",
            NativeFn::ContextSlice(message_traced),
            SubrArity::new(1, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-aliases",
        |ctx, fixed_arg_0| coding_system_aliases(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-plist",
        |ctx, fixed_arg_0| coding_system_plist(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "coding-system-put",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            coding_system_put(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-base",
        |ctx, fixed_arg_0| coding_system_base(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-eol-type",
        |ctx, fixed_arg_0| coding_system_eol_type(ctx, &[fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "detect-coding-string",
        |ctx, fixed_arg_0, fixed_arg_1| {
            detect_coding_string(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "detect-coding-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            detect_coding_region(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "keyboard-coding-system",
        |ctx, fixed_arg_0| keyboard_coding_system(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "terminal-coding-system",
        |ctx, fixed_arg_0| terminal_coding_system(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-priority-list",
        |ctx, fixed_arg_0| coding_system_priority_list(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbol-with-pos-p",
        builtin_symbol_with_pos_p_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbol-with-pos-pos",
        builtin_symbol_with_pos_pos_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sqrt",
        builtin_sqrt_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sin",
        builtin_sin_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "cos",
        builtin_cos_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tan",
        builtin_tan_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "asin",
        builtin_asin_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "acos",
        builtin_acos_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "exp",
        builtin_exp_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "make-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::builtins::strings::builtin_make_string_in_context(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "string-width",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_string_width(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "delete",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_delete_with_ctx(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
                "delq",
                builtin_delq_2,
                FixedMin2::Two
            ))
            .leaf(&leaves::DELQ)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "elt",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_elt_in_state(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "memql",
        builtin_memql_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "nconc",
        NativeFn::ContextSlice(builtin_nconc_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("daemonp", |ctx| builtin_daemonp(ctx, ::std::vec![]))),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("daemon-initialized", |ctx| {
        builtin_daemon_initialized(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "force-mode-line-update",
        |ctx, fixed_arg_0| builtin_force_mode_line_update(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("invocation-directory", |ctx| {
        builtin_invocation_directory(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("invocation-name", |ctx| {
        builtin_invocation_name(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "define-fringe-bitmap",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_define_fringe_bitmap(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "destroy-fringe-bitmap",
        |ctx, fixed_arg_0| builtin_destroy_fringe_bitmap(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    // `make-auto-save-file-name' is not here: it is a `defun' at
    // lisp/files.el:7699 over `auto-save-file-name-transforms'.  GNU's C
    // side only READS the buffer field (src/fileio.c:6406)
    // (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "external-debugging-output",
        |ctx, fixed_arg_0| builtin_external_debugging_output(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "describe-vector",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_describe_vector(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("gap-position", |ctx| {
        builtin_gap_position(ctx, ::std::vec![])
    }))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("gap-size", |ctx| builtin_gap_size(ctx, ::std::vec![])))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "garbage-collect-maybe",
        |ctx, fixed_arg_0| builtin_garbage_collect_maybe(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--track-mouse",
        |ctx, fixed_arg_0| builtin_internal_track_mouse(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "internal-complete-buffer",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_internal_complete_buffer(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-describe-syntax-value",
        |ctx, fixed_arg_0| builtin_internal_describe_syntax_value(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-event-symbol-parse-modifiers",
        |ctx, fixed_arg_0| {
            builtin_internal_event_symbol_parse_modifiers(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-handle-focus-in",
        |ctx, fixed_arg_0| builtin_internal_handle_focus_in(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    // byte-code: mirrors GNU Emacs Fbyte_code (src/bytecode.c).
    // Receives pre-evaluated args (bytestr, vector, maxdepth), decodes
    // the GNU bytecodes, and executes them via the bytecode VM.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "byte-code",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::builtins::builtin_byte_code(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "find-operation-coding-system",
            NativeFn::ContextVec(builtin_find_operation_coding_system),
            SubrArity::new(1, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "keymap-prompt",
        |ctx, fixed_arg_0| builtin_keymap_prompt(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-finalizer",
        |ctx, fixed_arg_0| builtin_make_finalizer(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "map-charset-chars",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_map_charset_chars(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mapbacktrace",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::misc::builtin_mapbacktrace(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "object-intervals",
        |ctx, fixed_arg_0| builtin_object_intervals(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "position-symbol",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_position_symbol(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-cpu-log", |ctx| {
        builtin_profiler_cpu_log(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-cpu-running-p", |ctx| {
        builtin_profiler_cpu_running_p(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "profiler-cpu-start",
        |ctx, fixed_arg_0| builtin_profiler_cpu_start(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-cpu-stop", |ctx| {
        builtin_profiler_cpu_stop(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-memory-log", |ctx| {
        builtin_profiler_memory_log(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-memory-running-p", |ctx| {
        builtin_profiler_memory_running_p(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-memory-start", |ctx| {
        builtin_profiler_memory_start(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("profiler-memory-stop", |ctx| {
        builtin_profiler_memory_stop(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "redisplay",
        |ctx, fixed_arg_0| builtin_redisplay(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "recordp",
        builtin_recordp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set--this-command-keys",
        |ctx, fixed_arg_0| builtin_set_this_command_keys(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-buffer-major-mode",
        |ctx, fixed_arg_0| builtin_set_buffer_major_mode(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "set-buffer-redisplay",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_set_buffer_redisplay(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-fringe-bitmap-face",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_set_fringe_bitmap_face(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-minibuffer-window",
        |ctx, fixed_arg_0| builtin_set_minibuffer_window(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread--blocker",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_blocker(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    ))
        .placeholder(NoEvalPlaceholder::Nil),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "transpose-regions",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_transpose_regions(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Four,
    ))
        .requires_eval_state()
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
                transpose_regions_interactive_spec,
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "value<",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_value_lt(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "treesit-induce-sparse-tree",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_treesit_induce_sparse_tree(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-language-abi-version",
        |ctx, fixed_arg_0| builtin_treesit_language_abi_version(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-language-available-p",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_language_available_p(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-check",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_check(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit-node-child",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_node_child(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-child-by-field-name",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_child_by_field_name(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-child-count",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_child_count(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "treesit-node-descendant-for-range",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_treesit_node_descendant_for_range(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-end",
        |ctx, fixed_arg_0| builtin_treesit_node_end(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-eq",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_eq(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-field-name-for-child",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_field_name_for_child(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit-node-first-child-for-pos",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_node_first_child_for_pos(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit-node-match-p",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_node_match_p(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-next-sibling",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_next_sibling(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-parent",
        |ctx, fixed_arg_0| builtin_treesit_node_parent(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-node-prev-sibling",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_node_prev_sibling(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-start",
        |ctx, fixed_arg_0| builtin_treesit_node_start(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-string",
        |ctx, fixed_arg_0| builtin_treesit_node_string(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-type",
        |ctx, fixed_arg_0| builtin_treesit_node_type(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-parser-add-notifier",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_parser_add_notifier(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-buffer",
        |ctx, fixed_arg_0| builtin_treesit_parser_buffer(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "treesit-parser-create",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_treesit_parser_create(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-delete",
        |ctx, fixed_arg_0| builtin_treesit_parser_delete(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-included-ranges",
        |ctx, fixed_arg_0| builtin_treesit_parser_included_ranges(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-language",
        |ctx, fixed_arg_0| builtin_treesit_parser_language(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit-parser-list",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_parser_list(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-notifiers",
        |ctx, fixed_arg_0| builtin_treesit_parser_notifiers(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-parser-remove-notifier",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_parser_remove_notifier(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-root-node",
        |ctx, fixed_arg_0| builtin_treesit_parser_root_node(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-parser-set-included-ranges",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_parser_set_included_ranges(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-tag",
        |ctx, fixed_arg_0| builtin_treesit_parser_tag(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-pattern-expand",
        |ctx, fixed_arg_0| builtin_treesit_pattern_expand_in_state(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "treesit-query-capture",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            builtin_treesit_query_capture(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5
                ],
            )
        },
        FixedMin6::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit-query-compile",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_query_compile(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-query-expand",
        |ctx, fixed_arg_0| builtin_treesit_query_expand_in_state(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "treesit-search-forward",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_treesit_search_forward(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "treesit-search-subtree",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_treesit_search_subtree(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-subtree-stat",
        |ctx, fixed_arg_0| builtin_treesit_subtree_stat(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-grammar-location",
        |ctx, fixed_arg_0| builtin_treesit_grammar_location(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-tracking-line-column-p",
        |ctx, fixed_arg_0| builtin_treesit_tracking_line_column_p(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-tracking-line-column-p",
        |ctx, fixed_arg_0| {
            builtin_treesit_parser_tracking_line_column_p(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-query-eagerly-compiled-p",
        |ctx, fixed_arg_0| builtin_treesit_query_eagerly_compiled_p(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-embed-level",
        |ctx, fixed_arg_0| builtin_treesit_parser_embed_level(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-parser-set-embed-level",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_parser_set_embed_level(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "treesit-parse-string",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_treesit_parse_string(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-changed-regions",
        |ctx, fixed_arg_0| builtin_treesit_parser_changed_regions(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit--linecol-at",
        |ctx, fixed_arg_0| builtin_treesit_linecol_at(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "treesit--linecol-cache-set",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_treesit_linecol_cache_set(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("treesit--linecol-cache", |ctx| {
        builtin_treesit_linecol_cache(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "define-hash-table-test",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_define_hash_table_test_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-clipboard-set",
        NativeFn::ContextVec(builtin_neomacs_clipboard_set),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-clipboard-get",
        NativeFn::ContextVec(builtin_neomacs_clipboard_get),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-primary-selection-set",
        NativeFn::ContextVec(builtin_neomacs_primary_selection_set),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-primary-selection-get",
        NativeFn::ContextVec(builtin_neomacs_primary_selection_get),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("neomacs-primary-selection-owner", |ctx| {
        builtin_neomacs_primary_selection_owner(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-selection-get",
        NativeFn::ContextVec(builtin_neomacs_selection_get),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-selection-set",
        NativeFn::ContextVec(builtin_neomacs_selection_set),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-selection-exists-p",
        NativeFn::ContextVec(builtin_neomacs_selection_exists_p),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-selection-owner",
        NativeFn::ContextVec(builtin_neomacs_selection_owner),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-buffer-text-backend",
        NativeFn::ContextVec(builtin_neomacs_buffer_text_backend),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-default-buffer-text-backend",
        NativeFn::ContextVec(builtin_neomacs_default_buffer_text_backend),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-set-default-buffer-text-backend",
        NativeFn::ContextVec(builtin_neomacs_set_default_buffer_text_backend),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-set-buffer-text-backend",
        NativeFn::ContextVec(builtin_neomacs_set_buffer_text_backend),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "buffer-local-toplevel-value",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::custom::builtin_buffer_local_toplevel_value(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-buffer-local-toplevel-value",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::custom::builtin_set_buffer_local_toplevel_value(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-delete-indirect-variable",
        |ctx, fixed_arg_0| builtin_internal_delete_indirect_variable(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "thread-buffer-disposition",
        |ctx, fixed_arg_0| {
            crate::emacs_core::threads::builtin_thread_buffer_disposition(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "thread-set-buffer-disposition",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::threads::builtin_thread_set_buffer_disposition(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("cancel-kbd-macro-events", |ctx| {
        builtin_cancel_kbd_macro_events(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal--define-uninitialized-variable",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::symbols::builtin_internal_define_uninitialized_variable(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-variable-buffer-local",
        |ctx, fixed_arg_0| {
            crate::emacs_core::custom::builtin_make_variable_buffer_local(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    ))
        .interactive(
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
                "vMake Variable Buffer Local: ",
            ),
        ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "backtrace--frames-from-thread",
        |ctx, fixed_arg_0| {
            crate::emacs_core::misc::builtin_backtrace_frames_from_thread(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "take",
        |_eval, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            crate::emacs_core::builtins_extra::builtin_take(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "assoc-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::builtins_extra::builtin_assoc_string_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "string-search",
        |_eval, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            crate::emacs_core::builtins_extra::builtin_string_search(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bare-symbol",
        crate::emacs_core::builtins_extra::builtin_bare_symbol_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bare-symbol-p",
        |_eval, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::builtins_extra::builtin_bare_symbol_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("byteorder", |_eval| {
        let args = ::std::vec![];
        crate::emacs_core::builtins_extra::builtin_byteorder(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "car-less-than-car",
        |_eval, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            crate::emacs_core::builtins_extra::builtin_car_less_than_car(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "proper-list-p",
        |_eval, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::builtins_extra::builtin_proper_list_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "byte-code-function-p",
        |_eval, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::builtins_extra::builtin_byte_code_function_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "closurep",
        crate::emacs_core::builtins_extra::builtin_closurep_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "natnump",
        |_eval, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::builtins_extra::builtin_natnump(args)
        },
        FixedMin1::One,
    )),
    // GNU defines `fixnump` and `bignump` in `lisp/subr.el` (not in C),
    // so they must come from the loaded Lisp source — registering Rust
    // subrs here would shadow the elisp definitions and make
    // `(subrp (symbol-function 'fixnump))` return t instead of nil.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "user-login-name",
        |ctx, fixed_arg_0| {
            crate::emacs_core::builtins_extra::builtin_user_login_name(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("user-real-login-name", |ctx| {
        crate::emacs_core::builtins_extra::builtin_user_real_login_name(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "user-full-name",
        |ctx, fixed_arg_0| {
            crate::emacs_core::builtins_extra::builtin_user_full_name(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("system-name", |ctx| {
        crate::emacs_core::builtins_extra::builtin_system_name(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("emacs-pid", |_eval| {
        let args = ::std::vec![];
        crate::emacs_core::builtins_extra::builtin_emacs_pid(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("memory-use-counts", |_eval| {
        let args = ::std::vec![];
        crate::emacs_core::builtins_extra::builtin_memory_use_counts(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("neomacs--heap-layout-stats", |_eval| {
        let args = ::std::vec![];
        crate::emacs_core::builtins_extra::builtin_neomacs_heap_layout_stats(args)
    })),
    // -- Arithmetic --
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "+",
        NativeFn::ContextSlice(crate::emacs_core::builtins::arithmetic::builtin_add_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "-",
        NativeFn::ContextSlice(crate::emacs_core::builtins::arithmetic::builtin_sub_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "%",
        builtin_percent,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "mod",
        builtin_mod,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "1+",
        builtin_add1_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "1-",
        builtin_sub1_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "max",
        NativeFn::ContextSlice(builtin_max_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "min",
        NativeFn::ContextSlice(builtin_min_slice),
        SubrArity::new(1, None),
    )),
    // -- Numeric comparisons --
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "=",
        NativeFn::ContextSlice(builtin_num_eq_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "<",
        NativeFn::ContextSlice(builtin_num_lt_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "<=",
        NativeFn::ContextSlice(builtin_num_le_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        ">",
        NativeFn::ContextSlice(builtin_num_gt_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        ">=",
        NativeFn::ContextSlice(builtin_num_ge_slice),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "/=",
        builtin_num_ne_2,
        FixedMin2::Two
    )),
    // -- Type predicates --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "null",
        builtin_null_1,
        FixedMin1::One
    )),
    // No `not': GNU has no DEFUN of that name.  `(defalias 'not #'null)'
    // (lisp/subr.el:71) puts the SYMBOL `null' in the cell, and a compiled
    // caller emits the Bnot opcode instead -- DIVERGENCES.md 148.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "atom",
        builtin_atom_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "consp",
        builtin_consp_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "listp",
        builtin_listp_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "nlistp",
        builtin_nlistp_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "symbolp",
        builtin_symbolp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "numberp",
        builtin_numberp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "integerp",
        builtin_integerp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "floatp",
        builtin_floatp_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "stringp",
        builtin_stringp_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "vectorp",
        builtin_vectorp_1,
        FixedMin1::One,
    )),
    // No `booleanp', `integer-or-null-p', `string-or-null-p',
    // `list-of-strings-p' or `char-uppercase-p': GNU has no DEFUN for any of
    // the six type predicates.  They are `defun's at lisp/subr.el:4762-4812
    // and lisp/simple.el:6683 over primitives that ARE in C
    // (`stringp', `integerp', `indirect-function',
    // `get-char-code-property') -- DIVERGENCES.md 148.
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
                "keywordp",
                builtin_keywordp_1,
                FixedMin1::One
            ))
            .leaf(&leaves::KEYWORDP)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "type-of",
        crate::emacs_core::builtins::types::builtin_type_of_with_ctx_1,
        FixedMin1::One,
    )),
    // -- Equality --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "eq",
        builtin_eq_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "eql",
        builtin_eql_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "equal",
        builtin_equal_2,
        FixedMin2::Two
    )),
    // -- Cons / List --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "cons",
        builtin_cons_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "car",
        builtin_car_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "cdr",
        builtin_cdr_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "car-safe",
        builtin_car_safe_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "cdr-safe",
        builtin_cdr_safe_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "setcar",
        builtin_setcar_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "setcdr",
        builtin_setcdr_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "list",
        NativeFn::ContextSlice(builtin_list_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "length",
        builtin_length_1,
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "nth",
        builtin_nth_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "nthcdr",
        builtin_nthcdr_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "append",
        NativeFn::ContextSlice(builtin_append_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "nreverse",
        builtin_nreverse_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "member",
        builtin_member_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "memq",
        builtin_memq_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "assq",
        builtin_assq_2,
        FixedMin2::Two
    )),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
                "copy-sequence",
                builtin_copy_sequence_1,
                FixedMin1::One
            ))
            .leaf(&leaves::COPY_SEQUENCE)
        },
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "plist-get",
                builtin_plist_get_3,
                FixedMin3::Two
            ))
            .leaf(&leaves::PLIST_GET)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "plist-put",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            builtin_plist_put_with_ctx(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "rassoc",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::misc::builtin_rassoc_with_ctx(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
                "rassq",
                crate::emacs_core::misc::builtin_rassq_2,
                FixedMin2::Two,
            ))
            .leaf(&leaves::RASSQ)
        },
    // -- String --
    // GNU DEFUNs `string-equal' and `string-lessp' (src/fns.c) and nothing
    // else here: `string=', `string<' and `string>' are `defalias'es at
    // lisp/subr.el:2277-2279, so their cells hold the TARGET SYMBOL, and a
    // compiled caller emits Bstringeqlsign / Bstringlss instead
    // (DIVERGENCES.md 148).  `string-greaterp' is itself Lisp
    // (lisp/subr.el:6283) with a `compiler-macro' (:6287-6290) that swaps
    // its arguments into `string-lessp', so it is not registered either
    // (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "string-equal",
        builtin_string_equal_2,
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "string-lessp",
        builtin_string_lessp_2,
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "string-to-number",
        builtin_string_to_number,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "upcase",
        builtin_upcase_in_state_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "downcase",
        builtin_downcase_in_state_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "compare-strings",
        |ctx,
         fixed_arg_0,
         fixed_arg_1,
         fixed_arg_2,
         fixed_arg_3,
         fixed_arg_4,
         fixed_arg_5,
         fixed_arg_6| {
            crate::emacs_core::fns::builtin_compare_strings_in_state(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5,
                    fixed_arg_6
                ],
            )
        },
        FixedMin7::Six,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "string-version-lessp",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::fns::builtin_string_version_lessp(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "string-collate-lessp",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::fns::builtin_string_collate_lessp(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "string-collate-equalp",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::fns::builtin_string_collate_equalp(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "equal-including-properties",
        crate::emacs_core::fns::builtin_equal_including_properties_2,
        FixedMin2::Two,
    )),
    // -- Text properties (GNU textprop.c; implementations live in neovm-edit) --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "put-text-property",
        neovm_edit::emacs_core::textprop::builtin_put_text_property_5,
        FixedMin5::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "get-text-property",
        neovm_edit::emacs_core::textprop::builtin_get_text_property_3,
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "add-face-text-property",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            neovm_edit::emacs_core::textprop::builtin_add_face_text_property(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "add-text-properties",
        neovm_edit::emacs_core::textprop::builtin_add_text_properties_4,
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "set-text-properties",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_edit::emacs_core::textprop::builtin_set_text_properties(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "remove-text-properties",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_edit::emacs_core::textprop::builtin_remove_text_properties(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "text-properties-at",
        neovm_edit::emacs_core::textprop::builtin_text_properties_at_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "get-display-property",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_edit::emacs_core::textprop::builtin_get_display_property(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "next-property-change",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_edit::emacs_core::textprop::builtin_next_property_change(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "text-property-any",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            neovm_edit::emacs_core::textprop::builtin_text_property_any(
                ctx,
                &[
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                ],
            )
        },
        FixedMin5::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "text-property-not-all",
        neovm_edit::emacs_core::textprop::builtin_text_property_not_all_5,
        FixedMin5::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "remove-list-of-text-properties",
        neovm_edit::emacs_core::textprop::builtin_remove_list_of_text_properties_4,
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "next-single-property-change",
        neovm_edit::emacs_core::textprop::builtin_next_single_property_change_4,
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "previous-single-property-change",
        neovm_edit::emacs_core::textprop::builtin_previous_single_property_change_4,
        FixedMin4::Two,
    )),
    const {
        crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
            "get-char-property",
            crate::emacs_core::eval::data::textprop_entries::builtin_get_char_property_3,
            FixedMin3::Two,
        ))
        .leaf(&leaves::GET_CHAR_PROPERTY)
    },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "get-char-property-and-overlay",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::eval::data::textprop_entries::builtin_get_char_property_and_overlay(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    // -- Vector --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "make-vector",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::collections::builtin_make_vector_in_context(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "vector",
        NativeFn::ContextSlice(builtin_vector_slice),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "aref",
        builtin_aref_2,
        FixedMin2::Two
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "aset",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_aset_args_in_state(ctx, &[fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    // -- Hash table --
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "make-hash-table",
        NativeFn::ContextSlice(builtin_make_hash_table_in_state),
        SubrArity::new(0, None),
    )),
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
                "gethash",
                builtin_gethash_3,
                FixedMin3::Two
            ))
            .leaf(&leaves::GETHASH)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "puthash",
        builtin_puthash_3,
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "remhash",
        builtin_remhash_2,
        FixedMin2::Two,
    )),
    // GNU's rounding functions are fixed 1..2-argument subrs: a missing
    // divisor arrives as nil, which `rounding_driver` treats as omitted, as
    // GNU does. (A `Many` subr materialized an argument vector per call.)
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "truncate",
        builtin_truncate_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "floor",
        builtin_floor_2,
        FixedMin2::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ceiling",
        builtin_ceiling_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "round",
        builtin_round_2,
        FixedMin2::One
    )),
    // -- Symbol --
    const {
            crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
                "symbol-name",
                builtin_symbol_name_1,
                FixedMin1::One
            ))
            .leaf(&leaves::SYMBOL_NAME)
        },
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-symbol",
        builtin_make_symbol_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "clear-face-cache",
        |ctx, fixed_arg_0| builtin_clear_face_cache(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("combine-after-change-execute", |ctx| {
        builtin_combine_after_change_execute(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "command-error-default-function",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            crate::emacs_core::eval::builtin_command_error_default_function(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "subr-arity",
        crate::emacs_core::subr_info::builtin_subr_arity_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "func-arity",
        |ctx, fixed_arg_0| builtin_func_arity(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "make-bool-vector",
        |ctx, fixed_arg_0, fixed_arg_1| {
            crate::emacs_core::builtins::collections::builtin_make_bool_vector_in_context(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    // -- Coding system (eval-dependent via coding_systems field) --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "coding-system-p",
        |ctx, fixed_arg_0| coding_system_p(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "check-coding-system",
        |ctx, fixed_arg_0| check_coding_system(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "check-coding-systems-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            check_coding_systems_region(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
            "define-coding-system-internal",
            NativeFn::ContextVec(define_coding_system_internal),
            SubrArity::new(13, None),
        ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "define-coding-system-alias",
        |ctx, fixed_arg_0, fixed_arg_1| {
            define_coding_system_alias(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-coding-system-priority",
        NativeFn::ContextVec(set_coding_system_priority),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-keyboard-coding-system-internal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            set_keyboard_coding_system_internal(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-safe-terminal-coding-system-internal",
        |ctx, fixed_arg_0| set_safe_terminal_coding_system_internal(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-terminal-coding-system-internal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            set_terminal_coding_system_internal(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    )),
    // -- CCL (eval-dependent) --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ccl-program-p",
        |ctx, fixed_arg_0| builtin_ccl_program_p(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ccl-execute",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_ccl_execute(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "ccl-execute-on-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_ccl_execute_on_string(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "register-ccl-program",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_register_ccl_program(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "register-code-conversion-map",
        |ctx, fixed_arg_0, fixed_arg_1| {
            builtin_register_code_conversion_map(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::Two,
    )),
    // -- Eval builtins (eval-dependent) --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "defconst-1",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_defconst_1(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "defvar-1",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_defvar_1(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::Two,
    ))
        .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "locate-file-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            crate::emacs_core::lread::builtin_locate_file_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    // -- Documentation/help --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "Snarf-documentation",
        |ctx, fixed_arg_0| {
            crate::emacs_core::doc::builtin_snarf_documentation(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    // == Declarations localized from the core compatibility manifest ==
    // Each entry below was declared inline in neovm-core's `register_subrs`
    // although its entry point lives in this crate or in a layer it depends on
    // (neovm-edit, neovm-text, neovm-value). Moved body-identically, in their
    // original relative order; the manifest's section headers come along.
    // -- Composition (GNU composite.c; implementations live in neovm-text) --
    // GNU emacs.c sequences composite.c before window.c/xdisp.c.
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "compose-region-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::composite::compose_region_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "compose-string-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            neovm_text::emacs_core::composite::compose_string(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "find-composition-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::composite::find_composition_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "composition-get-gstring",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::composite::composition_get_gstring(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("clear-composition-cache", |ctx| {
        neovm_text::emacs_core::composite::clear_cache(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "composition-sort-rules",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::composite::sort_rules(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "find-buffer",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_find_buffer(ctx, args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-live-p",
        |ctx, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            builtin_buffer_live_p(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-name",
        |ctx, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            builtin_buffer_name(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-file-name",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_file_name(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-base-buffer",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_base_buffer(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-last-name",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_last_name(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("buffer-string", |ctx| {
        let args = ::std::vec![];
        builtin_buffer_string(ctx, args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "buffer-substring",
        |ctx, start, end| builtin_buffer_substring_2(ctx, start, end),
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "field-beginning",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_field_beginning(ctx, args)
        },
        FixedMin3::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "field-end",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_field_end(ctx, args)
        },
        FixedMin3::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "field-string",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_field_string(ctx, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "field-string-no-properties",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_field_string_no_properties(ctx, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "constrain-to-field",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            let args = ::std::vec![
                fixed_arg_0,
                fixed_arg_1,
                fixed_arg_2,
                fixed_arg_3,
                fixed_arg_4
            ];
            builtin_constrain_to_field(ctx, args)
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "insert-and-inherit",
        NativeFn::ContextVec(|ctx, args| builtin_insert_and_inherit(ctx, args)),
        SubrArity::new(0, None),
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "insert-before-markers-and-inherit",
        NativeFn::ContextVec(|ctx, args| builtin_insert_before_markers_and_inherit(ctx, args)),
        SubrArity::new(0, None),
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "insert-buffer-substring",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_insert_buffer_substring(ctx, args)
        },
        FixedMin3::One,
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "insert-char",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_insert_char(ctx, args)
        },
        FixedMin3::One,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
            insert_char_interactive_spec,
        ),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-swap-text",
        |ctx, fixed_arg_0| builtin_buffer_swap_text(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "delete-and-extract-region",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_edit::emacs_core::editfns::builtin_delete_and_extract_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "subst-char-in-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            builtin_subst_char_in_region(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "delete-field",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_delete_field(ctx, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "delete-all-overlays",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_delete_all_overlays(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-enable-undo",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_enable_undo(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-size",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_size(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-modified-p",
        |ctx, arg| builtin_buffer_modified_p_1(&mut ctx.edit.buffers, arg),
        FixedMin1::Zero
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-buffer-modified-p",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_set_buffer_modified_p(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-modified-tick",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_modified_tick(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "buffer-chars-modified-tick",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_buffer_chars_modified_tick(&mut ctx.edit.buffers, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "generate-new-buffer-name",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_generate_new_buffer_name(ctx, args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-before",
        |ctx, arg| builtin_char_before_1(&mut ctx.edit.buffers, arg),
        FixedMin1::Zero
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "byte-to-position",
        |ctx, arg| builtin_byte_to_position_1(&mut ctx.edit.buffers, arg),
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "position-bytes",
        |ctx, arg| builtin_position_bytes_1(&mut ctx.edit.buffers, arg),
        FixedMin1::One
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get-byte",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_get_byte(ctx, args)
        },
        FixedMin2::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "find-charset-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::charset::builtin_find_charset_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "charset-after",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_charset_after(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    // A coding system's memoized `:ascii-compatible-p`/`:category` are
    // computed from its charsets, so a charset defined, redefined or aliased
    // after the memo filled would leave it stale: both writers drop the
    // coding-system memo too (GNU charset.c Fdefine_charset_internal).
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "define-charset-internal",
        NativeFn::ContextVec(|ctx, args| {
            ctx.coding_systems().invalidate_lookup_cache();
            let name = args.first().copied();
            let defined = neovm_text::emacs_core::charset::builtin_define_charset_internal_in_state(
                ctx, args,
            )?;
            // GNU `Fdefine_charset_internal' ends by consing the name onto
            // `Vcharset_list' (charset.c), newest first. Ours never did, so
            // `charset-list' stayed nil while GNU's held 203 charsets --
            // anything enumerating the defined charsets saw none.
            if let Some(name) = name {
                push_onto_charset_list(ctx, name);
            }
            Ok(defined)
        }),
        SubrArity::new(17, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "define-charset-alias",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            {
                ctx.coding_systems().invalidate_lookup_cache();
                let alias = args.first().copied();
                let defined =
                    neovm_text::emacs_core::charset::builtin_define_charset_alias_in_state(
                        ctx, args,
                    )?;
                // An alias joins `charset-list' too, though not the priority list.
                if let Some(alias) = alias {
                    push_onto_charset_list(ctx, alias);
                }
                Ok(defined)
            }
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "modify-syntax-entry",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::syntax::builtin_modify_syntax_entry(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String(
            "cSet syntax for character: \nsSet syntax for %s to: ",
        ),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "syntax-table",
        neovm_text::emacs_core::syntax::builtin_syntax_table_0,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-syntax",
        neovm_text::emacs_core::syntax::builtin_char_syntax_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "matching-paren",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::syntax::builtin_matching_paren(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "scan-lists",
        neovm_text::emacs_core::syntax::builtin_scan_lists_3,
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "scan-sexps",
        neovm_text::emacs_core::syntax::builtin_scan_sexps_2,
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "parse-partial-sexp",
        neovm_text::emacs_core::syntax::builtin_parse_partial_sexp_6,
        FixedMin6::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "skip-syntax-forward",
        neovm_text::emacs_core::syntax::builtin_skip_syntax_forward_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "skip-syntax-backward",
        neovm_text::emacs_core::syntax::builtin_skip_syntax_backward_2,
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "next-overlay-change",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_next_overlay_change(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "previous-overlay-change",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            {
                neovm_edit::emacs_core::buffer::builtin_previous_overlay_change(
                    &mut ctx.edit.buffers,
                    args,
                )
            }
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "make-overlay",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            let args = ::std::vec![
                fixed_arg_0,
                fixed_arg_1,
                fixed_arg_2,
                fixed_arg_3,
                fixed_arg_4
            ];
            neovm_edit::emacs_core::buffer::builtin_make_overlay(&mut ctx.edit.buffers, args)
        },
        FixedMin5::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "delete-overlay",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_delete_overlay(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "overlay-put",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_edit::emacs_core::buffer::builtin_overlay_put(ctx, args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "overlay-get",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_edit::emacs_core::buffer::builtin_overlay_get(ctx, args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "overlays-at",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_edit::emacs_core::buffer::builtin_overlays_at(ctx, args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "overlays-in",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_edit::emacs_core::buffer::builtin_overlays_in(&mut ctx.edit.buffers, args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "move-overlay",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3];
            neovm_edit::emacs_core::buffer::builtin_move_overlay(ctx, args)
        },
        FixedMin4::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlay-start",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlay_start(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlay-end",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlay_end(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlay-buffer",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlay_buffer(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlay-properties",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlay_properties(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlayp",
        |ctx, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlayp(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "eobp",
        |ctx: &mut crate::emacs_core::eval::Context| {
            neovm_edit::emacs_core::navigation::builtin_eobp_0(&ctx.edit.buffers)
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "eolp",
        |ctx: &mut crate::emacs_core::eval::Context| {
            neovm_edit::emacs_core::navigation::builtin_eolp_0(&ctx.edit.buffers)
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "line-end-position",
        neovm_edit::emacs_core::navigation::builtin_line_end_position_1,
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "line-number-at-pos",
        |ctx: &mut crate::emacs_core::eval::Context, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            {
                neovm_edit::emacs_core::navigation::builtin_line_number_at_pos(
                    &ctx.edit.buffers,
                    args,
                )
            }
        },
        FixedMin2::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "forward-line",
        neovm_edit::emacs_core::navigation::builtin_forward_line_1,
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^p")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "beginning-of-line",
        neovm_edit::emacs_core::navigation::builtin_beginning_of_line_1,
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^p")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "end-of-line",
        neovm_edit::emacs_core::navigation::builtin_end_of_line_1,
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^p")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "backward-char",
        |ctx, fixed_arg_0| {
            neovm_edit::emacs_core::navigation::builtin_backward_char(ctx, ::std::vec![fixed_arg_0])
        },
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("^p")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "skip-chars-forward",
        |ctx: &mut crate::emacs_core::eval::Context, string, lim| {
            neovm_edit::emacs_core::navigation::builtin_skip_chars_forward_2(
                &mut ctx.edit.buffers,
                string,
                lim,
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "skip-chars-backward",
        |ctx: &mut crate::emacs_core::eval::Context, string, lim| {
            neovm_edit::emacs_core::navigation::builtin_skip_chars_backward_2(
                &mut ctx.edit.buffers,
                string,
                lim,
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "mark-marker",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            neovm_edit::emacs_core::marker::builtin_mark_marker(&mut ctx.edit.buffers, args)
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "region-beginning",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            {
                neovm_edit::emacs_core::navigation::builtin_region_beginning(
                    &ctx.edit.buffers,
                    args,
                )
            }
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "region-end",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            neovm_edit::emacs_core::navigation::builtin_region_end(&ctx.edit.buffers, args)
        },
    )),
    // -- Indentation (GNU indent.c; implementations live in neovm-edit) --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-indentation", |ctx| {
        neovm_edit::emacs_core::indent::current_indentation(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "indent-to",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_edit::emacs_core::indent::indent_to(ctx, ::std::vec![fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("NIndent to column: "),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-column", |ctx| {
        neovm_edit::emacs_core::indent::current_column(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "move-to-column",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_edit::emacs_core::indent::move_to_column(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("NMove to column: "),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "line-number-display-width",
        |ctx, fixed_arg_0| {
            neovm_edit::emacs_core::indent::line_number_display_width(ctx, &[fixed_arg_0])
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "vertical-motion",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_edit::emacs_core::indent::vertical_motion(
                ctx,
                &[fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed7(
        "compute-motion",
        |ctx,
         fixed_arg_0,
         fixed_arg_1,
         fixed_arg_2,
         fixed_arg_3,
         fixed_arg_4,
         fixed_arg_5,
         fixed_arg_6| {
            neovm_edit::emacs_core::indent::compute_motion(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4,
                    fixed_arg_5,
                    fixed_arg_6
                ],
            )
        },
        FixedMin7::Seven,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("undo-boundary", |ctx| {
        neovm_edit::emacs_core::undo::builtin_undo_boundary(ctx, &[])
    }))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-marker",
        |ctx: &mut crate::emacs_core::eval::Context, marker, position, buffer| {
            neovm_edit::emacs_core::marker::builtin_set_marker_in_buffers(
                &mut ctx.edit.buffers,
                &[marker, position, buffer],
            )
        },
        FixedMin3::Two,
    )),
    // No `move-marker' here: GNU has no DEFUN of that name.  It is
    // `(defalias 'move-marker #'set-marker)' at lisp/subr.el:2280, so the
    // function cell holds the SYMBOL `set-marker' (DIVERGENCES.md 148).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "marker-position",
        |ctx: &mut crate::emacs_core::eval::Context, marker| {
            neovm_edit::emacs_core::marker::builtin_marker_position_1(&ctx.edit.buffers, marker)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "marker-buffer",
        |ctx: &mut crate::emacs_core::eval::Context, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            {
                neovm_edit::emacs_core::marker::builtin_marker_buffer_in_buffers(
                    &ctx.edit.buffers,
                    args,
                )
            }
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point-marker",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            {
                neovm_edit::emacs_core::marker::builtin_point_marker_in_buffers(
                    &mut ctx.edit.buffers,
                    args,
                )
            }
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point-min-marker",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            {
                neovm_edit::emacs_core::marker::builtin_point_min_marker_in_buffers(
                    &mut ctx.edit.buffers,
                    args,
                )
            }
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0(
        "point-max-marker",
        |ctx: &mut crate::emacs_core::eval::Context| {
            let args = ::std::vec![];
            {
                neovm_edit::emacs_core::marker::builtin_point_max_marker_in_buffers(
                    &mut ctx.edit.buffers,
                    args,
                )
            }
        },
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-case-table", |ctx| {
        crate::emacs_core::eval::case_table_adapter::builtin_current_case_table(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("standard-case-table", |ctx| {
        crate::emacs_core::eval::case_table_adapter::builtin_standard_case_table(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-case-table",
        |ctx, fixed_arg_0| {
            crate::emacs_core::eval::case_table_adapter::builtin_set_case_table(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "define-category",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::category::builtin_define_category(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "category-docstring",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::category::builtin_category_docstring(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "modify-category-entry",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::category::builtin_modify_category_entry(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-category-set",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::category::builtin_char_category_set(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("category-table", |ctx| {
        neovm_text::emacs_core::category::builtin_category_table(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-category-table",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::category::builtin_set_category_table(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "map-char-table",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::chartable::builtin_map_char_table(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "json-parse-buffer",
        NativeFn::ContextVec(neovm_text::emacs_core::json::builtin_json_parse_buffer),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "json-insert",
        NativeFn::ContextVec(neovm_text::emacs_core::json::builtin_json_insert),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "insert-before-markers",
        NativeFn::ContextVec(|ctx, args| builtin_insert_before_markers(ctx, args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "delete-char",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_edit::emacs_core::editfns::builtin_delete_char(ctx, &[fixed_arg_0, fixed_arg_1])
        },
        FixedMin2::One,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("p\nP")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("preceding-char", |eval| {
        let args = ::std::vec![];
        neovm_edit::emacs_core::editfns::builtin_preceding_char(eval, args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "find-coding-systems-region-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::coding::builtin_find_coding_systems_region_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "integer-or-marker-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_integer_or_marker_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "number-or-marker-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_number_or_marker_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "vector-or-char-table-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_vector_or_char_table_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "marker-insertion-type",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::marker::builtin_marker_insertion_type(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("make-marker", |_ctx| {
        let args: &[neovm_value::value::Value] = &[];
        neovm_edit::emacs_core::marker::builtin_make_marker(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bool-vector-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::chartable::builtin_bool_vector_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "make-category-set",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::category::builtin_make_category_set(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "function-equal",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_function_equal(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "module-function-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_module_function_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "user-ptrp",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_user_ptrp(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "length<",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_length_lt(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "length=",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_length_eq(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "length>",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_length_gt(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "substring-no-properties",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_substring_no_properties(args)
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "atan",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_atan(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "log",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_log(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "random",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_random(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "isnan",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_isnan(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "string",
        NativeFn::ContextSlice(|_ctx, args| builtin_string_slice(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "ngettext",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_ngettext(args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("secure-hash-algorithms", |_ctx| {
        let args = ::std::vec![];
        builtin_secure_hash_algorithms(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "prefix-numeric-value",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_prefix_numeric_value(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "charsetp",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_charsetp_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "charset-plist",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_charset_plist_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-to-syntax",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::syntax::builtin_string_to_syntax(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "syntax-class-to-char",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::syntax::builtin_syntax_class_to_char(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "syntax-table-p",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::syntax::builtin_syntax_table_p_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("current-cpu-time", |_ctx| {
        let args = ::std::vec![];
        builtin_current_cpu_time(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("get-internal-run-time", |ctx| {
        builtin_get_internal_run_time(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("flush-standard-output", |_ctx| {
        let args = ::std::vec![];
        builtin_flush_standard_output(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-truename-buffer",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_get_truename_buffer(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "single-key-description",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_single_key_description(args, ctx.symbol_mode())
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "key-description",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_key_description(args, ctx.symbol_mode())
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "event-convert-list",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_event_convert_list(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "text-char-description",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_text_char_description(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "group-name",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::editfns::builtin_group_name(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "load-average",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::editfns::builtin_load_average(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "logcount",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::editfns::builtin_logcount(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("display--line-is-continued-p", |_ctx| {
        let args = ::std::vec![];
        builtin_display_line_is_continued_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "fontset-info",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_fontset_info(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("fontset-list", |_ctx| {
        let args = ::std::vec![];
        builtin_fontset_list(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-fringe-width",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_frame_fringe_width(ctx, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frame-pointer-visible-p",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_frame_pointer_visible_p(ctx, args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("garbage-collect-heapsize", |_ctx| {
        let args = ::std::vec![];
        builtin_garbage_collect_heapsize(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get-unicode-property-internal",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::chartable::builtin_get_unicode_property_internal_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    #[cfg(not(any(windows, target_os = "macos")))]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "handle-save-session",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_handle_save_session(args)
        },
        FixedMin1::One,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("e")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--obarray-buckets",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_internal_obarray_buckets(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "internal--set-buffer-modified-tick",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_internal_set_buffer_modified_tick(&mut ctx.edit.buffers, args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("internal-stack-stats", |_ctx| {
        let args = ::std::vec![];
        builtin_internal_stack_stats(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal-subr-documentation",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_internal_subr_documentation(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "decode-coding-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::encoding::builtin_decode_coding_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r\nzCoding system: "),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "dump-emacs-portable--sort-predicate",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_dump_emacs_portable_sort_predicate(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "dump-emacs-portable--sort-predicate-copied",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_dump_emacs_portable_sort_predicate_copied(args)
        },
        FixedMin2::Two,
    )),
    // `emacs-repository-get-version' (lisp/version.el:183) and
    // `emacs-repository-get-branch' (:231) are not here.  They were
    // registered as "gap-fill stubs for loadup.el", but loadup loads
    // version.el at :128 and only calls them at :429 (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "encode-coding-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::encoding::builtin_encode_coding_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Three,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("r\nzCoding system: "),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "iso-charset",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::charset::builtin_iso_charset(args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "lread--substitute-object-in-subtree",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_lread_substitute_object_in_subtree(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("malloc-info", |_ctx| {
        let args = ::std::vec![];
        builtin_malloc_info(args)
    }))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "malloc-trim",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_malloc_trim(args)
        },
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "make-char",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            charset::builtin_make_char_in_state(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "marker-last-position",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_marker_last_position(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "make-interpreted-closure",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            let args = ::std::vec![
                fixed_arg_0,
                fixed_arg_1,
                fixed_arg_2,
                fixed_arg_3,
                fixed_arg_4
            ];
            builtin_make_interpreted_closure(args)
        },
        FixedMin5::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "make-record",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_make_record(args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("memory-info", |_ctx| {
        let args = ::std::vec![];
        builtin_memory_info(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("menu-or-popup-active-p", |_ctx| {
        let args = ::std::vec![];
        builtin_menu_or_popup_active_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "newline-cache-check",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_newline_cache_check(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("native-comp-available-p", |_ctx| {
        let args = ::std::vec![];
        builtin_native_comp_available_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "obarray-clear",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_obarray_clear(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "open-font",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            builtin_open_font(ctx, ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2])
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "optimize-char-table",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_optimize_char_table(args, ctx.symbol_mode())
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("overlay-lists", |ctx| {
        let args = ::std::vec![];
        neovm_edit::emacs_core::buffer::builtin_overlay_lists(&mut ctx.edit.buffers, args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "overlay-recenter",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_overlay_recenter(&mut ctx.edit.buffers, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("pdumper-stats", |_ctx| {
        let args = ::std::vec![];
        builtin_pdumper_stats(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "put-unicode-property-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::chartable::builtin_put_unicode_property_internal_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "raise-frame",
        |ctx, fixed_arg_0| builtin_raise_frame(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    ))
    .placeholder(NoEvalPlaceholder::Nil)
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "re--describe-compiled",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_re_describe_compiled(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("recent-auto-save-p", |ctx| {
        let args = ::std::vec![];
        neovm_edit::emacs_core::buffer::builtin_recent_auto_save_p(&mut ctx.edit.buffers, args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "remove-pos-from-symbol",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_remove_pos_from_symbol(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "restore-buffer-modified-p",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::buffer::builtin_restore_buffer_modified_p(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("set-buffer-auto-saved", |ctx| {
        let args = ::std::vec![];
        neovm_edit::emacs_core::buffer::builtin_set_buffer_auto_saved(&mut ctx.edit.buffers, args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-charset-plist",
        |ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_set_charset_plist(args, ctx.symbol_mode())
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sort-charsets",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_sort_charsets_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "split-char",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::charset::builtin_split_char(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "string-distance",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_string_distance(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "subr-native-lambda-list",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_subr_native_lambda_list(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "subr-type",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_subr_type(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "suspend-emacs",
        |ctx, fixed_arg_0| builtin_suspend_emacs(ctx, ::std::vec![fixed_arg_0]),
        FixedMin1::Zero,
    ))
    .placeholder(NoEvalPlaceholder::Nil)
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    #[cfg(not(any(windows, target_os = "macos")))]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("tool-bar-get-system-style", |_ctx| {
        let args = ::std::vec![];
        builtin_tool_bar_get_system_style(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "translate-region-internal",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_edit::emacs_core::editfns::builtin_translate_region_internal(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Three,
    ))
    .requires_eval_state(),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty--output-buffer-size",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_tty_output_buffer_size(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "tty--set-output-buffer-size",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_tty_set_output_buffer_size(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "tty-frame-restack",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            builtin_tty_frame_restack(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "tty-suppress-bold-inverse-default-colors",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_tty_suppress_bold_inverse_default_colors(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed5(
        "unencodable-char-position",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4| {
            neovm_text::emacs_core::coding::builtin_unencodable_char_position(
                ctx,
                ::std::vec![
                    fixed_arg_0,
                    fixed_arg_1,
                    fixed_arg_2,
                    fixed_arg_3,
                    fixed_arg_4
                ],
            )
        },
        FixedMin5::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "unify-charset",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::charset::builtin_unify_charset_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("unix-sync", |_ctx| {
        let args = ::std::vec![];
        builtin_unix_sync(args)
    }))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed6(
        "x-begin-drag",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3, fixed_arg_4, fixed_arg_5| {
            let args = ::std::vec![
                fixed_arg_0,
                fixed_arg_1,
                fixed_arg_2,
                fixed_arg_3,
                fixed_arg_4,
                fixed_arg_5
            ];
            builtin_x_begin_drag(args)
        },
        FixedMin6::One,
    )),
    #[cfg(not(any(windows, target_os = "macos")))]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-double-buffered-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_x_double_buffered_p(args)
        },
        FixedMin1::Zero,
    )),
    #[cfg(not(any(windows, target_os = "macos")))]
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "x-menu-bar-open-internal",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_x_menu_bar_open_internal(args)
        },
        FixedMin1::Zero,
    ))
    .interactive(crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::String("i")),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "lossage-size",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_lossage_size(args)
        },
        FixedMin1::Zero,
    ))
    .interactive(
        crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec::Form(
            lossage_size_interactive_spec,
        ),
    ),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("treesit-available-p", |_ctx| {
        let args = ::std::vec![];
        builtin_treesit_available_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-compiled-query-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_compiled_query_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-library-abi-version",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_library_abi_version(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_node_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-node-parser",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_node_parser(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-parser-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_parser_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-query-language",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_query_language(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-query-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_query_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "treesit-query-source",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_treesit_query_source(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "fillarray",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_fillarray(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-test",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_hash_table_test(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-size",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_hash_table_size(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-rehash-size",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_hash_table_rehash_size(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-rehash-threshold",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_hash_table_rehash_threshold(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-weakness",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_hash_table_weakness(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "copy-hash-table",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_copy_hash_table(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sxhash-eq",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_sxhash_eq_with_mode(args, ctx.symbol_mode())
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sxhash-eql",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_sxhash_eql_with_mode(args, ctx.symbol_mode())
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sxhash-equal",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_sxhash_equal_with_mode(args, ctx.symbol_mode())
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sxhash-equal-including-properties",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            {
                neovm_value::hashtab::builtin_sxhash_equal_including_properties_with_mode(
                    args,
                    ctx.symbol_mode(),
                )
            }
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--hash-table-buckets",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            {
                neovm_value::hashtab::builtin_internal_hash_table_buckets(
                    args,
                    crate::emacs_core::print::print_value,
                )
            }
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--hash-table-histogram",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_internal_hash_table_histogram(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "internal--hash-table-index-size",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_value::hashtab::builtin_internal_hash_table_index_size(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-frame-geometry",
        NativeFn::ContextVec(builtin_neomacs_frame_geometry),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-mouse-absolute-pixel-position",
        NativeFn::ContextVec(builtin_neomacs_mouse_absolute_pixel_position),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-set-mouse-absolute-pixel-position",
        NativeFn::ContextVec(builtin_neomacs_set_mouse_absolute_pixel_position),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "neomacs-core-backend",
        NativeFn::ContextVec(|_ctx, args| builtin_neomacs_core_backend(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("debugger-trap", |_ctx| {
        let args = ::std::vec![];
        builtin_debugger_trap(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "frame-windows-min-size",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3];
            builtin_frame_windows_min_size(args)
        },
        FixedMin4::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "obarrayp",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_obarrayp(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "documentation-stringp",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_documentation_stringp(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "line-beginning-position",
        neovm_edit::emacs_core::navigation::builtin_line_beginning_position_1,
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-marker-insertion-type",
        |ctx: &mut crate::emacs_core::eval::Context, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            {
                neovm_edit::emacs_core::marker::builtin_set_marker_insertion_type_in_buffers(
                    &mut ctx.edit.buffers,
                    args,
                )
            }
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "set-standard-case-table",
        |ctx, fixed_arg_0| {
            crate::emacs_core::eval::case_table_adapter::builtin_set_standard_case_table(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "get-unused-category",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::category::builtin_get_unused_category(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("standard-category-table", |ctx| {
        neovm_text::emacs_core::category::builtin_standard_category_table(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "buffer-substring-no-properties",
        |eval, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_edit::emacs_core::editfns::builtin_buffer_substring_no_properties(eval, args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "abs",
        |_ctx, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            builtin_abs(args)
        },
        FixedMin1::One,
    )),
    // -- Logical / bitwise --
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "logior",
        NativeFn::ContextSlice(|_ctx, args| builtin_logior_slice(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "logxor",
        NativeFn::ContextSlice(|_ctx, args| builtin_logxor_slice(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "lognot",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_lognot(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "characterp",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            builtin_characterp(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "hash-table-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_hash_table_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "sequencep",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_sequencep(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "arrayp",
        |_ctx, fixed_arg_0| {
            let args: &[neovm_value::value::Value] = &[fixed_arg_0];
            builtin_arrayp(args)
        },
        FixedMin1::One,
    )),
    // `ignore' is not here: it is a `defun' at lisp/subr.el:501, and the
    // byte compiler names it itself -- `(byte-defop-compiler-1 ignore)',
    // lisp/emacs-lisp/bytecomp.el:4429 -- so a compiled `(ignore X)' emits
    // Bconstant nil and never reads the cell (DIVERGENCES.md 152).
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "cl-type-of",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_cl_type_of(&args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "copy-alist",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_copy_alist(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "safe-length",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_safe_length(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-to-string",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_char_to_string(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-to-char",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_string_to_char(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "clear-string",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_clear_string(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-make-multibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::fns::builtin_string_make_multibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-make-unibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::fns::builtin_string_make_unibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-as-unibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_string_as_unibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-as-multibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_string_as_multibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "unibyte-char-to-multibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_unibyte_char_to_multibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "multibyte-char-to-unibyte",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_multibyte_char_to_unibyte(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "vconcat",
        NativeFn::ContextSlice(|_ctx, args| builtin_vconcat_slice(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "clrhash",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_clrhash(args)
        },
        FixedMin1::One,
    )),
    // -- Float / math / conversion --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "copysign",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            crate::emacs_core::floatfns::builtin_copysign(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "frexp",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_frexp(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "ldexp",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            crate::emacs_core::floatfns::builtin_ldexp(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "logb",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_logb(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "fceiling",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_fceiling(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ffloor",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_ffloor(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "fround",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_fround(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "ftruncate",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::floatfns::builtin_ftruncate(args)
        },
        FixedMin1::One,
    )),
    // -- Misc pure --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bitmap-spec-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_bitmap_spec_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "byte-to-string",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            builtin_byte_to_string(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("clear-buffer-auto-save-failure", |ctx| {
        builtin_clear_buffer_auto_save_failure(ctx, ::std::vec![])
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "locale-info",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::misc::builtin_locale_info(args)
        },
        FixedMin1::One,
    )),
    // -- Subr introspection --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "subr-name",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::subr_info::builtin_subr_name(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "native-comp-function-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::subr_info::builtin_native_comp_function_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "interpreted-function-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            crate::emacs_core::subr_info::builtin_interpreted_function_p(args)
        },
        FixedMin1::One,
    )),
    // -- Character encoding --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-width",
        |ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::encoding::builtin_char_width_in_context(ctx, args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "string-bytes",
        neovm_text::encoding::builtin_string_bytes_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "multibyte-string-p",
        neovm_text::encoding::builtin_multibyte_string_p_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "encode-coding-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::encoding::builtin_encode_coding_string_in_context(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "decode-coding-string",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::encoding::builtin_decode_coding_string_in_context(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-or-string-p",
        neovm_text::encoding::builtin_char_or_string_p_1,
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "max-char",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::encoding::builtin_max_char(args)
        },
        FixedMin1::Zero,
    )),
    // -- Search --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "regexp-quote",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::search::builtin_regexp_quote(args)
        },
        FixedMin1::One,
    )),
    // -- Case/char --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-resolve-modifiers",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::casefiddle::builtin_char_resolve_modifiers(args)
        },
        FixedMin1::One,
    )),
    // -- Case table --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "case-table-p",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::casetab::builtin_case_table_p_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    // -- Category --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "category-table-p",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::category::builtin_category_table_p_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "copy-category-table",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::category::builtin_copy_category_table_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("make-category-table", |_ctx| {
        let args = ::std::vec![];
        neovm_text::emacs_core::category::builtin_make_category_table(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "category-set-mnemonics",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::category::builtin_category_set_mnemonics(args)
        },
        FixedMin1::One,
    )),
    // -- Char-table / bool-vector --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-table-p",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::chartable::builtin_char_table_p(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "char-table-range",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::chartable::builtin_char_table_range_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "char-table-parent",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::chartable::builtin_char_table_parent(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-char-table-parent",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::chartable::builtin_set_char_table_parent(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "char-table-extra-slot",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::chartable::builtin_char_table_extra_slot(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "set-char-table-extra-slot",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_set_char_table_extra_slot(args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "bool-vector",
        NativeFn::ContextVec(|_ctx, args| neovm_text::emacs_core::chartable::builtin_bool_vector(args)),
        SubrArity::new(0, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "bool-vector-count-population",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::chartable::builtin_bool_vector_count_population(args)
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "bool-vector-count-consecutive",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_bool_vector_count_consecutive(args)
        },
        FixedMin3::Three,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "bool-vector-intersection",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_bool_vector_intersection(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "bool-vector-not",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::chartable::builtin_bool_vector_not(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "bool-vector-set-difference",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_bool_vector_set_difference(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "bool-vector-union",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_bool_vector_union(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "bool-vector-exclusive-or",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            neovm_text::emacs_core::chartable::builtin_bool_vector_exclusive_or(args)
        },
        FixedMin3::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "bool-vector-subsetp",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::chartable::builtin_bool_vector_subsetp(args)
        },
        FixedMin2::Two,
    )),
    // -- Charset --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "charset-priority-list",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_text::emacs_core::charset::builtin_charset_priority_list(args)
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "set-charset-priority",
        NativeFn::ContextVec(neovm_text::emacs_core::charset::builtin_set_charset_priority_in_state),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "char-charset",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::charset::builtin_char_charset_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "charset-id-internal",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_charset_id_internal_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "declare-equiv-charset",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::charset::builtin_declare_equiv_charset_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Four,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "find-charset-string",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::charset::builtin_find_charset_string(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "decode-big5-char",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_decode_big5_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "decode-char",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::charset::builtin_decode_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "decode-sjis-char",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_decode_sjis_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "encode-big5-char",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_encode_big5_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "encode-char",
        |ctx, fixed_arg_0, fixed_arg_1| {
            neovm_text::emacs_core::charset::builtin_encode_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1],
            )
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "encode-sjis-char",
        |ctx, fixed_arg_0| {
            neovm_text::emacs_core::charset::builtin_encode_sjis_char_in_state(
                ctx,
                ::std::vec![fixed_arg_0],
            )
        },
        FixedMin1::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "get-unused-iso-final-char",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::charset::builtin_get_unused_iso_final_char(args)
        },
        FixedMin2::Two,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("clear-charset-maps", |_ctx| {
        let args = ::std::vec![];
        neovm_text::emacs_core::charset::builtin_clear_charset_maps(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "set-text-conversion-style",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            neovm_text::emacs_core::coding::builtin_set_text_conversion_style(args)
        },
        FixedMin2::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("text-quoting-style", |ctx| {
        let args = ::std::vec![];
        neovm_text::emacs_core::coding::builtin_text_quoting_style(ctx, args)
    })),
    // -- XML/decompress --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "libxml-parse-html-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::xml::builtin_libxml_parse_html_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed4(
        "libxml-parse-xml-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3| {
            neovm_text::emacs_core::xml::builtin_libxml_parse_xml_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2, fixed_arg_3],
            )
        },
        FixedMin4::Zero,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("libxml-available-p", |_ctx| {
        let args = ::std::vec![];
        neovm_text::emacs_core::xml::builtin_libxml_available_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("zlib-available-p", |_ctx| {
        let args = ::std::vec![];
        neovm_text::emacs_core::zlib::builtin_zlib_available_p(args)
    })),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "zlib-decompress-region",
        |ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            neovm_text::emacs_core::zlib::builtin_zlib_decompress_region(
                ctx,
                ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2],
            )
        },
        FixedMin3::Two,
    )),
    // -- JSON --
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "json-serialize",
        NativeFn::ContextVec(neovm_text::emacs_core::json::builtin_json_serialize_in_state),
        SubrArity::new(1, None),
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::new(
        "json-parse-string",
        NativeFn::ContextVec(neovm_text::emacs_core::json::builtin_json_parse_string_in_state),
        SubrArity::new(1, None),
    )),
    // -- Marker --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed1(
        "markerp",
        |_ctx, fixed_arg_0| {
            let args = ::std::vec![fixed_arg_0];
            neovm_edit::emacs_core::marker::builtin_markerp(args)
        },
        FixedMin1::One,
    )),
    // -- Lread --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed0("get-load-suffixes", |ctx| {
        let args = ::std::vec![];
        crate::emacs_core::lread::builtin_get_load_suffixes(ctx.variables(), args)
    })),
    // -- Base64/hash --
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed3(
        "base64-decode-string",
        |_ctx, fixed_arg_0, fixed_arg_1, fixed_arg_2| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1, fixed_arg_2];
            crate::emacs_core::fns::builtin_base64_decode_string(args)
        },
        FixedMin3::One,
    )),
    crate::emacs_core::subr::world_subr!(SubrSpec::fixed2(
        "base64url-encode-string",
        |_ctx, fixed_arg_0, fixed_arg_1| {
            let args = ::std::vec![fixed_arg_0, fixed_arg_1];
            crate::emacs_core::fns::builtin_base64url_encode_string(args)
        },
        FixedMin2::One,
    )),
}

fn evaluator_subr(name: &str) -> Option<EvaluatorSubr> {
    EVALUATOR_SUBRS
        .iter()
        .copied()
        .find(|declaration| declaration.spec.name() == name)
}

static EVALUATOR_HANDLERS: OnceLock<Vec<Option<EvaluatorHandler>>> = OnceLock::new();

pub(super) fn evaluator_handler(sym_id: SymId) -> Option<EvaluatorHandler> {
    EVALUATOR_HANDLERS
        .get_or_init(|| {
            let max_id = EVALUATOR_SUBRS
                .iter()
                .map(|declaration| intern(declaration.spec.name()).to_raw() as usize)
                .max()
                .unwrap_or(0);
            let mut handlers = vec![None; max_id + 1];
            for declaration in EVALUATOR_SUBRS {
                handlers[intern(declaration.spec.name()).to_raw() as usize] =
                    Some(declaration.handler);
            }
            handlers
        })
        .get(sym_id.to_raw() as usize)
        .copied()
        .flatten()
}

#[doc(hidden)]
pub fn evaluator_dispatch_kind(name: &str) -> Option<SubrDispatchKind> {
    evaluator_subr(name).map(|declaration| declaration.spec.dispatch_kind())
}

/// Materialize evaluator-handled special forms and callables at their original
/// late startup position.
#[doc(hidden)]
pub fn register_public_subrs(ctx: &mut Context) {
    for declaration in EVALUATOR_SUBRS {
        ctx.register_subr(declaration.spec);
    }
}

impl Context {
    /// Register one authoritative native Lisp declaration.
    ///
    /// This is the only path that installs native metadata, so call sites must
    /// construct a typed [`SubrSpec`] rather than passing loose parallel fields.
    #[doc(hidden)]
    pub fn register_subr(&mut self, spec: SubrSpec) {
        crate::emacs_core::subr::record_no_eval_policy(spec.name(), spec.no_eval_policy());
        let arity = spec.arity();
        #[cfg(any(test, feature = "test-support"))]
        crate::emacs_core::subr::record_registered_subr(spec.name(), arity);
        self.install_subr(
            spec.name(),
            spec.function(),
            arity,
            spec.dispatch_kind(),
            spec.interactive_spec(),
        );
        // The leaf comes from the same declaration as the subr object, so the
        // two cannot disagree. Registration runs before any JIT compile on
        // both the fresh and the pdump path; a leaf that CHANGES under an
        // already-registered builtin (only a test re-registers one) must not
        // stay baked into compiled code.
        let change =
            crate::emacs_core::subr::leaf::record_subr_leaf(intern(spec.name()), spec.leaf_spec());
        if change == crate::emacs_core::subr::leaf::LeafChange::Replaced {
            #[cfg(feature = "jit")]
            crate::emacs_core::jit::cache::clear_with_serial_receipt().expect("serial jit grace");
        }

        if spec.command_default() == crate::emacs_core::subr::CommandDefault::Disabled {
            self.obarray
                .put_property(spec.name(), "disabled", Value::T)
                .expect("freshly registered subr must have a valid property list");
        }
    }

    #[doc(hidden)]
    pub fn register_subrs(&mut self, specs: &[SubrSpec]) {
        for &spec in specs {
            self.register_subr(spec);
        }
    }

    #[doc(hidden)]
    pub fn install_subr(
        &mut self,
        name: &str,
        function: Option<SubrFn>,
        arity: SubrArity,
        dispatch_kind: SubrDispatchKind,
        interactive_spec: Option<
            crate::emacs_core::eval::interactive_registry::BuiltinInteractiveSpec,
        >,
    ) {
        let sym_id = intern(name);
        #[cfg(debug_assertions)]
        super::green::debug_assert_native_tables_open(name);

        register_global_subr_entry(
            sym_id,
            SubrEntry {
                function,
                min_args: arity.min(),
                max_args: arity.max(),
                dispatch_kind,
                interactive_spec,
            },
        );

        self.obarray.intern_member(name);
        // `init_builtins` runs both on a fresh evaluator and again after
        // restoring a pdump image. On the pdump path, GNU-loaded Lisp
        // definitions may already shadow a primitive with the same name
        // (e.g. `switch-to-buffer`, `display-buffer`, `delete-window` --
        // see `rust_subrs_shadowed_by_lisp_test.rs` for the reviewed list).
        // Refresh stale subr cells, but do not clobber an existing non-subr
        // function cell that the dumped runtime already established.
        let should_install_public_subr =
            self.obarray
                .symbol_function_id(sym_id)
                .is_none_or(|existing| {
                    matches!(
                        existing.kind(),
                        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr)
                    )
                });
        if should_install_public_subr {
            self.obarray
                .set_symbol_function(name, <Value as SubrValueExt>::subr_from_sym_id(sym_id));
        }
        // The static subr entry above was rewritten IN PLACE even when the
        // cell write was skipped — keep function_epoch a complete change
        // signal (JIT call-speculation validity depends on it).
        self.obarray
            .invalidate_all_function_bindings(neovm_value::symbol::FunctionEpochBump::SubrRewrite);
    }
}
