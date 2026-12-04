//! Cold keyboard-macro hook descriptor published by core.
//!
//! The command bodies stay in the core command layer (`commands/kmacro`),
//! where they drive macro iteration through `CommandLoopHost` and read the
//! command loop's keyboard state. Core and unit runtimes retain this table
//! for publication and boot fixtures through `EvalHookSet`; command dispatch
//! uses the registered native bodies rather than this legacy table.

use super::*;
use neovm_value::error::EvalResult;
use neovm_value::{HookInstallError, HookInstallStatus};
use std::sync::OnceLock;

/// One GNU keyboard-macro entry point.
pub(crate) type KmacroCommand = fn(&mut Context, Vec<Value>) -> EvalResult;

/// The five keyboard-macro bodies retained in the published descriptor.
#[derive(Clone, Copy)]
pub struct KmacroHooks {
    start: KmacroCommand,
    end: KmacroCommand,
    call_last: KmacroCommand,
    execute: KmacroCommand,
    store_event: KmacroCommand,
}

impl KmacroHooks {
    /// Build the one canonical descriptor core publishes.
    pub const fn new(
        start: KmacroCommand,
        end: KmacroCommand,
        call_last: KmacroCommand,
        execute: KmacroCommand,
        store_event: KmacroCommand,
    ) -> Self {
        Self {
            start,
            end,
            call_last,
            execute,
            store_event,
        }
    }

    /// `(start-kbd-macro &optional APPEND NO-EXEC)`.
    pub fn start(&self) -> KmacroCommand {
        self.start
    }

    /// `(end-kbd-macro &optional REPEAT LOOPFUNC)`.
    pub fn end(&self) -> KmacroCommand {
        self.end
    }

    /// `(call-last-kbd-macro &optional REPEAT LOOPFUNC)`.
    pub(crate) fn call_last(&self) -> KmacroCommand {
        self.call_last
    }

    /// `(execute-kbd-macro MACRO &optional COUNT LOOPFUNC)`.
    pub fn execute(&self) -> KmacroCommand {
        self.execute
    }

    /// `(store-kbd-macro-event EVENT)`.
    pub fn store_event(&self) -> KmacroCommand {
        self.store_event
    }
}

static KMACRO_HOOKS: OnceLock<KmacroHooks> = OnceLock::new();
static KMACRO_HOOKS_IDENTITY: OnceLock<&'static KmacroHooks> = OnceLock::new();

/// Publish the core command layer's keyboard-macro bodies.
///
/// Idempotent for the same descriptor; a different table is a typed refusal
/// (`HookInstallError::DifferentTable`), never a silent overwrite. Called only
/// by the one eval `install_eval_hooks` entry (E3a); core no longer calls this
/// per-table installer (peer follow-up F2).
#[must_use = "handle a conflicting keyboard-macro publication"]
#[cold]
#[inline(never)]
pub(crate) fn install_kmacro_hooks(
    hooks: &'static KmacroHooks,
) -> Result<HookInstallStatus, HookInstallError> {
    neovm_value::publish_hook_table(&KMACRO_HOOKS, &KMACRO_HOOKS_IDENTITY, hooks)
}

/// The installed table, if core has run one of the two pinned install seams.
pub fn kmacro_hooks() -> Option<&'static KmacroHooks> {
    KMACRO_HOOKS.get()
}
