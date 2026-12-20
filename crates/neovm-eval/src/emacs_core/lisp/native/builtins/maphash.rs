//! `maphash` — the evaluator-facing hash-table walker.
//!
//! The hash-table core (`runtime/hashtab`, G0) owns the table representation
//! and the slot-iteration primitives; this upper module owns the callback
//! selection (generic call vs the JIT bytecode entry) and the evaluator
//! dispatch. It lives here so the G0 hash-table module keeps no upward
//! reference to `eval`.

use super::*;
use crate::emacs_core::eval::{
    CheckedNativeCallback, Context, SpecpdlRootScopeState, SpecpdlRootSlot,
    native_callback_cache_enabled,
};
use neovm_value::hashtab::maphash_next_entry;

/// RAII root scope for one `maphash` activation.
///
/// Reserves four fixed `specpdl` root slots (`function`, `table`, and a reusable
/// `(key, value)` pair) so `maphash` stays O(1) in `specpdl` depth regardless of
/// table size and never pins already-visited `remhash`'d entries across GC.
/// Restores `specpdl_roots` unconditionally on return, error, or unwind.
struct MaphashRootScope<'a> {
    eval: &'a mut Context,
    saved: SpecpdlRootScopeState,
    key_slot: SpecpdlRootSlot,
    val_slot: SpecpdlRootSlot,
}

impl<'a> MaphashRootScope<'a> {
    fn enter(eval: &'a mut Context, func: Value, table: Value) -> Self {
        let saved = eval.save_specpdl_roots();
        eval.push_specpdl_root(func);
        eval.push_specpdl_root(table);
        let key_slot = eval.push_specpdl_root_slot(Value::NIL);
        let val_slot = eval.push_specpdl_root_slot(Value::NIL);
        Self {
            eval,
            saved,
            key_slot,
            val_slot,
        }
    }

    #[inline]
    fn set_entry(&mut self, key: Value, value: Value) {
        self.eval.set_specpdl_root_slot(&self.key_slot, key);
        self.eval.set_specpdl_root_slot(&self.val_slot, value);
    }

    #[inline]
    fn clear_entry(&mut self) {
        self.eval.set_specpdl_root_slot(&self.key_slot, Value::NIL);
        self.eval.set_specpdl_root_slot(&self.val_slot, Value::NIL);
    }
}

impl Drop for MaphashRootScope<'_> {
    fn drop(&mut self) {
        self.eval.restore_specpdl_roots(self.saved);
    }
}

/// A callback selected for one synchronous maphash activation. GNU resolves
/// symbol callbacks anew for every slot; only a direct bytecode identity can
/// use the specialized entry. This value and its roots belong to one mutator,
/// and no Lisp state is cached across activations or shared with other threads.
pub(crate) enum MaphashCallee {
    Generic(Value),
    #[cfg(feature = "jit")]
    ByteCode(Value),
    #[cfg(feature = "jit")]
    UnobservedByteCode(Value),
}

impl MaphashCallee {
    #[doc(hidden)]
    pub fn resolve(function: Value) -> Self {
        #[cfg(feature = "jit")]
        if *MAPHASH_BYTECODE && function.is_bytecode() {
            return if neovm_value::tagged::collection_reads::reads_need_observation() {
                Self::ByteCode(function)
            } else {
                Self::UnobservedByteCode(function)
            };
        }
        Self::Generic(function)
    }

    #[inline]
    #[doc(hidden)]
    pub fn call(&self, eval: &mut Context, key: Value, value: Value) -> EvalResult {
        match *self {
            Self::Generic(function) => eval.apply2(function, key, value),
            #[cfg(feature = "jit")]
            Self::ByteCode(function) => eval.apply2_bytecode(function, key, value),
            #[cfg(feature = "jit")]
            Self::UnobservedByteCode(function) => {
                eval.apply2_bytecode_unobserved(function, key, value)
            }
        }
    }
}

/// Immutable process configuration holds no Lisp state. Concurrent mutators
/// may read it; each maphash activation owns its callback and roots.
#[cfg(feature = "jit")]
static MAPHASH_BYTECODE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
    !std::env::var("NEOVM_MAPHASH_BYTECODE").is_ok_and(|value| value == "off")
});

/// (maphash FUNCTION TABLE) — zero-allocation 2-arg entry point.
#[doc(hidden)]
pub fn builtin_maphash_2(eval: &mut Context, func: Value, table: Value) -> EvalResult {
    if !table.is_hash_table() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("hash-table-p"), table],
        ));
    }

    let mut roots = MaphashRootScope::enter(eval, func, table);
    let callee = MaphashCallee::resolve(func);
    // Native proof stays within this mutator's activation and owns no roots.
    let native = if native_callback_cache_enabled() {
        let epoch = roots.eval.obarray().function_epoch();
        roots
            .eval
            .resolve_mapped_subr_callee(func)
            .and_then(|(subr, _)| {
                CheckedNativeCallback::resolve(subr, 2).map(|proof| (subr, epoch, proof))
            })
    } else {
        None
    };

    let mut slot = 0_usize;
    while let Some(entry) = maphash_next_entry(table, slot) {
        slot = entry.next_slot;
        roots.set_entry(entry.key, entry.value);
        let call_result = match native {
            Some((subr, epoch, proof)) => {
                roots
                    .eval
                    .apply2_checked_subr(func, subr, epoch, proof, entry.key, entry.value)
            }
            None => callee.call(roots.eval, entry.key, entry.value),
        };
        roots.clear_entry();
        call_result?;
    }
    Ok(Value::NIL)
}

/// (maphash FUNCTION TABLE) — call FUNCTION with each (KEY VALUE) pair.
#[doc(hidden)]
pub fn builtin_maphash(eval: &mut Context, args: Vec<Value>) -> EvalResult {
    expect_args("maphash", &args, 2)?;
    builtin_maphash_2(eval, args[0], args[1])
}
