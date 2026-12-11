//! The source head classification published for one function epoch.
//!
//! It holds only a native entry or the existing obarray cell. No operands or
//! closure fields are cached. A cached value is used only while that epoch
//! keeps the function cell live. The dispatcher roots a selected heap callee
//! before evaluating its arguments.

use super::*;

#[derive(Clone, Copy)]
pub(super) enum FormHead {
    /// The evaluator's two internal literals take precedence over the cell.
    Literal(Option<Value>),
    Special(SpecialFormHandler),
    Nullary(FixedSubr<subr_abi::SubrFn0>),
    Unary(FixedSubr<subr_abi::SubrFn1>),
    Primitive(PrimitiveCall),
    InterpretedClosure(Value),
    Bytecode(Value),
    /// Aliases, autoloads, macros, and other shapes use full resolution.
    Resolve(Option<Value>),
}

#[derive(Clone, Copy)]
pub(super) struct FixedSubr<F> {
    pub(super) function: F,
    #[cfg(feature = "vm-profile")]
    pub(super) target: SymId,
}

#[derive(Clone, Copy)]
pub(super) struct PrimitiveCall {
    pub(super) function: crate::emacs_core::eval::subr_abi::SubrFn,
    pub(super) min_args: u16,
    pub(super) max_args: Option<u16>,
    #[cfg(feature = "vm-profile")]
    pub(super) target: SymId,
}

impl FormHead {
    pub(super) const EMPTY: Self = Self::Resolve(None);

    #[inline]
    pub(super) fn with_overrides(sym: SymId) -> Self {
        if Self::is_literal(sym) {
            Self::Literal(None)
        } else {
            Self::Resolve(None)
        }
    }

    fn is_literal(sym: SymId) -> bool {
        sym == lambda_symbol() || sym == byte_code_literal_symbol()
    }

    pub(super) fn classify(sym: SymId, func: Option<Value>) -> Self {
        // Preserve the cache-miss subr profiling done by the call lookup,
        // including for literal names whose cells were set to a subr.
        let subr = func.and_then(subr_call_entry_from_value);
        if Self::is_literal(sym) {
            return Self::Literal(func);
        }
        let Some(func) = func else {
            return Self::EMPTY;
        };
        if let Some((target, entry)) = subr {
            return match entry.dispatch_kind {
                SubrDispatchKind::SpecialForm if target == sym => match evaluator_handler(target) {
                    Some(EvaluatorHandler::SpecialForm(handler)) => Self::Special(handler),
                    _ => Self::Resolve(Some(func)),
                },
                SubrDispatchKind::Builtin => match entry.function {
                    Some(subr_abi::SubrFn::A0(function))
                        if entry.min_args == 0 && entry.max_args == Some(0) =>
                    {
                        Self::Nullary(FixedSubr {
                            function,
                            #[cfg(feature = "vm-profile")]
                            target,
                        })
                    }
                    Some(subr_abi::SubrFn::A1(function))
                        if entry.min_args == 1 && entry.max_args == Some(1) =>
                    {
                        Self::Unary(FixedSubr {
                            function,
                            #[cfg(feature = "vm-profile")]
                            target,
                        })
                    }
                    Some(function) => Self::Primitive(PrimitiveCall {
                        function,
                        min_args: entry.min_args,
                        max_args: entry.max_args,
                        #[cfg(feature = "vm-profile")]
                        target,
                    }),
                    None => Self::Resolve(Some(func)),
                },
                SubrDispatchKind::SpecialForm | SubrDispatchKind::ContextCallable => {
                    Self::Resolve(Some(func))
                }
            };
        }
        match func.veclike_type() {
            Some(VecLikeType::ByteCode) => Self::Bytecode(func),
            Some(VecLikeType::Lambda) => Self::InterpretedClosure(func),
            _ => Self::Resolve(Some(func)),
        }
    }
}
