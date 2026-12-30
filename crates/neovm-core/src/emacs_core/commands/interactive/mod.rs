//! Interactive command system.
//!
//! Implements:
//! - `InteractiveSpec` and `InteractiveRegistry` for tracking which functions
//!   are interactive commands and their argument specifications.
//! - Built-in functions: `call-interactively`, `interactive-p`,
//!   `called-interactively-p`, `commandp`,
//!   `key-binding`, `local-key-binding`,
//!   `minor-mode-key-binding`, `where-is-internal`,
//!   `describe-key-briefly`, `this-command-keys`,
//!   `this-command-keys-vector`, `thing-at-point`, `bounds-of-thing-at-point`,
//!   `symbol-at-point`.

mod call_interactively;
mod self_insert;
pub(crate) use call_interactively::builtin_call_interactively_3;
#[cfg(test)]
pub(crate) use self_insert::builtin_self_insert_command;
pub(crate) use self_insert::builtin_self_insert_command_2;

use crate::emacs_core::error::LispCondition;
use crate::emacs_core::error::{expect_args, expect_max_args, expect_min_args};
use crate::emacs_core::eval::VariableView;
use crate::tagged::SymbolMode;
#[cfg(test)]
use crate::window::DisplayFrameManagerExt;
use std::collections::HashMap;

use super::error::{EvalResult, Flow, signal};
use super::eval::Context;
use super::intern::intern;
use super::keyboard::pure::{
    KEY_CHAR_ALT, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META, KEY_CHAR_MOD_MASK, KEY_CHAR_SHIFT,
    KEY_CHAR_SUPER, make_event_array_value,
};
use super::keymap::{
    CommandRemappingProbe, DefaultBindingMode, KeymapMarker, KeymapResolution, OverridingMapPolicy,
    accessible_keymaps, command_remapping_command_name as keymap_command_remapping_command_name,
    command_remapping_lookup_in_keymaps_autoload,
    command_remapping_lookup_in_keymaps_in_obarray as keymap_command_remapping_lookup_in_keymaps_in_obarray,
    command_remapping_normalize_target as keymap_command_remapping_normalize_target,
    current_active_maps_for_position, current_active_maps_for_position_read_only,
    ends_in_meta_prefix_char, get_keyelt, get_keymap_in_obarray, is_list_keymap,
    key_binding_apply_remap_in_active_maps, keymap_mutation_epoch,
    keymaps_have_unloaded_autoload_member, minor_mode_key_binding_in_context_runtime,
    probe_command_remapping_in_keymaps_in_obarray, resolve_active_key_binding,
    try_list_keymap_for_each_binding_recursive, where_is_keymaps_in_context,
};
use super::symbol::Obarray;
use super::value::*;
use crate::emacs_core::SymId;
use crate::emacs_core::intern::WellKnown;

#[cfg(test)]
pub(crate) use crate::emacs_core::eval::interactive_registry::{
    CommandpSymbol, builtin_commandp_interactive,
};

// Interactive command registry/spec substrate moved to the eval manifest (stage-4 W1/E4).
// Core command modules keep the historical paths through this re-export.
pub use crate::emacs_core::eval::interactive_registry::{
    BuiltinInteractiveSpec, InteractiveFormSymbol, InteractiveRegistry, InteractiveSpec,
    WhereIsKeymapState, WhereIsReverseIndex, WhereIsSequences, interactive_form_from_spec_value,
    registered_builtin_interactive_form, registered_builtin_interactive_spec,
    registry_interactive_form, sync_interactive_registry_for_symbol_definition,
    value_is_interactive_autoload, value_list_to_vec,
};

// ---------------------------------------------------------------------------
// InteractiveSpec — describes how a command reads its arguments
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// InteractiveRegistry — tracks which functions are interactive commands
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Expect helpers (local to this module)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Built-in functions (evaluator-dependent)
// ---------------------------------------------------------------------------

/// `(interactive-p)` -> t if the calling function was called interactively.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_interactive_p(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_args("interactive-p", &args, 0)?;
    let _ = eval;
    // Emacs 30 keeps `interactive-p` obsolete; it effectively returns nil.
    Ok(Value::NIL)
}

/// `(called-interactively-p &optional KIND)`
/// Return t if the calling function was called interactively.
/// KIND can be 'interactive or 'any.
#[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
pub(crate) fn builtin_called_interactively_p(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    // Accept 0 or 1 args
    if args.len() > 1 {
        return Err(signal(
            LispCondition::WrongNumberOfArguments,
            vec![
                Value::symbol("called-interactively-p"),
                Value::fixnum(args.len() as i64),
            ],
        ));
    }
    if !eval.interactive().is_called_interactively() {
        return Ok(Value::NIL);
    }

    // GNU Emacs semantics:
    // - KIND = 'interactive => nil
    // - KIND = nil / 'any / unknown => t (when called interactively)
    if args
        .first()
        .is_some_and(|v| v.is_symbol_named("interactive", symbol_mode))
    {
        Ok(Value::NIL)
    } else {
        Ok(Value::T)
    }
}

/// `(command-remapping COMMAND &optional POSITION KEYMAP)` -- return remapped
/// command for COMMAND.
///
/// Respects local/global keymaps when KEYMAP is omitted or nil.
pub(crate) fn builtin_command_remapping(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_command_remapping_impl(eval, args)
}

pub(crate) fn builtin_command_remapping_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    expect_min_args("command-remapping", &args, 1)?;
    expect_max_args("command-remapping", &args, 3)?;
    if let Some(keymap) = args.get(2)
        && !keymap.is_nil()
        && !command_remapping_keymap_arg_valid(keymap, symbol_mode)
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("keymapp"), *keymap],
        ));
    }
    let Some(command_name) = command_remapping_command_name(&args[0], symbol_mode) else {
        return Ok(Value::NIL);
    };
    if let Some(keymap_arg) = args.get(2) {
        match keymap_arg.kind() {
            ValueKind::Cons => {
                let explicit = command_remapping_explicit_keymaps(ctx, keymap_arg);
                return match probe_command_remapping_in_keymaps_in_obarray(
                    &explicit,
                    command_name,
                    Some(ctx.obarray()),
                    symbol_mode,
                ) {
                    CommandRemappingProbe::NeedsAutoload => Ok(
                        command_remapping_lookup_in_keymaps_autoload(ctx, &explicit, command_name)?
                            .unwrap_or(Value::NIL),
                    ),
                    CommandRemappingProbe::Found(target) => {
                        Ok(command_remapping_normalize_target(target, symbol_mode))
                    }
                    CommandRemappingProbe::NotFound => Ok(Value::NIL),
                };
            }
            ValueKind::Nil => {
                let active_maps = current_active_maps_for_position_read_only(
                    ctx,
                    OverridingMapPolicy::Obey,
                    args.get(1),
                )?;
                return match probe_command_remapping_in_keymaps_in_obarray(
                    &active_maps,
                    command_name,
                    Some(ctx.obarray()),
                    symbol_mode,
                ) {
                    CommandRemappingProbe::NeedsAutoload => {
                        Ok(command_remapping_lookup_in_keymaps_autoload(
                            ctx,
                            &active_maps,
                            command_name,
                        )?
                        .unwrap_or(Value::NIL))
                    }
                    CommandRemappingProbe::Found(target) => {
                        Ok(command_remapping_normalize_target(target, symbol_mode))
                    }
                    CommandRemappingProbe::NotFound => Ok(Value::NIL),
                };
            }
            _ => {
                // Not a valid keymap
                return Ok(Value::NIL);
            }
        }
    }
    let active_maps =
        current_active_maps_for_position_read_only(ctx, OverridingMapPolicy::Obey, args.get(1))?;
    match probe_command_remapping_in_keymaps_in_obarray(
        &active_maps,
        command_name,
        Some(ctx.obarray()),
        symbol_mode,
    ) {
        CommandRemappingProbe::NeedsAutoload => {
            Ok(
                command_remapping_lookup_in_keymaps_autoload(ctx, &active_maps, command_name)?
                    .unwrap_or(Value::NIL),
            )
        }
        CommandRemappingProbe::Found(target) => {
            Ok(command_remapping_normalize_target(target, symbol_mode))
        }
        CommandRemappingProbe::NotFound => Ok(Value::NIL),
    }
}

// Fixed GNU spellings the interactive self-insert path probes on every
// command. Each previously went through a fresh `intern` at the call site;
// each handle is a compile-time id and caches no value.
static AUTO_FILL_FUNCTION: std::sync::LazyLock<SymId> =
    std::sync::LazyLock::new(|| crate::emacs_core::intern::intern("auto-fill-function"));

/// `(keyboard-quit)` -- cancel the current command sequence.
/// `(key-binding KEY &optional ACCEPT-DEFAULTS NO-REMAP POSITION)`
/// Return the binding for KEY in the current keymaps.
pub fn builtin_key_binding(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_key_binding_impl(eval, args)
}

pub(crate) fn builtin_key_binding_impl(
    ctx: &mut crate::emacs_core::eval::Context,
    args: &[Value],
) -> EvalResult {
    expect_min_args("key-binding", &args, 1)?;
    expect_max_args("key-binding", &args, 4)?;
    // GNU `Fkey_binding` (`src/keymap.c`) validates POSITION before
    // checking the key designator: an out-of-range integer position
    // signals `(args-out-of-range BUFFER POS)` even if the key arg is
    // garbage. Mirror that early-exit so we don't shadow the position
    // error with a `wrong-type-argument arrayp` from
    // keymap_events_from_designator below.
    if let Some(position) = args.get(3)
        && let ValueKind::Fixnum(pos_int) = position.kind()
        && let Some(buf_id) = ctx.edit.buffers.current_buffer_id()
        && let Some(buf) = ctx.edit.buffers.get(buf_id)
    {
        // Lisp positions are 1-based character positions, so
        // valid range is `[char_min + 1, char_max + 1]`.
        let lisp_min = buf.point_min_lisp_char_pos().as_i64();
        let lisp_max = buf.point_max_lisp_char_pos().as_i64();
        if pos_int < lisp_min || pos_int > lisp_max {
            let buffer_value = Value::make_buffer(buf_id);
            return Err(signal(
                LispCondition::ArgsOutOfRange,
                vec![buffer_value, *position],
            ));
        }
    }
    let string_designator = args[0].is_string();
    let no_remap = args.get(2).is_some_and(|v| v.is_truthy());
    let events = match super::kbd::keymap_events_from_designator(&args[0]) {
        Ok(events) => events,
        Err(super::kbd::KeyDesignatorError::WrongType(other)) => {
            return Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("arrayp"), other],
            ));
        }
        Err(super::kbd::KeyDesignatorError::Parse(_)) => {
            return Ok(Value::NIL);
        }
    };
    if events.is_empty() {
        if !string_designator {
            return Ok(Value::NIL);
        }
        let active_maps =
            current_active_maps_for_position(ctx, OverridingMapPolicy::Obey, args.get(3))?;
        return Ok(Value::list(active_maps));
    }

    let default_binding_mode = DefaultBindingMode::from(args.get(1).is_some_and(|v| v.is_truthy()));
    Ok(
        resolve_active_key_binding(ctx, &events, default_binding_mode, no_remap, args.get(3))?
            .binding,
    )
}

/// `(minor-mode-key-binding KEY &optional ACCEPT-DEFAULTS)`
/// Look up KEY in active minor mode keymaps.
pub(crate) fn builtin_minor_mode_key_binding(eval: &mut Context, args: &[Value]) -> EvalResult {
    expect_min_args("minor-mode-key-binding", &args, 1)?;
    expect_max_args("minor-mode-key-binding", &args, 2)?;
    let accept_default = args.get(1).is_some_and(|v| v.is_truthy());
    // Emacs returns nil (not a type error) for non-array key designators here.
    let events = match super::kbd::keymap_events_from_designator(&args[0]) {
        Ok(events) => events,
        Err(_) => return Ok(Value::NIL),
    };
    minor_mode_key_binding_in_context_runtime(eval, &events, accept_default)
}

/// DEFINITION's non-nil `:advertised-binding` property, GNU's
/// `Fget (definition, QCadvertised_binding)` (keymap.c:2672).
///
/// A property whose value is nil is indistinguishable from an absent one in
/// GNU, whose guard is `!NILP (tem = Fget (...))`; both answer `None` here.
fn where_is_advertised_binding_property(
    obarray: &Obarray,
    definition: Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    let name = definition.as_symbol_name(symbol_mode)?;
    obarray
        .get_property(name, ":advertised-binding")
        .filter(|property| !property.is_nil())
}

/// The candidate key sequences GNU offers to `shadow_lookup`, in GNU's order.
///
/// GNU walks the property as a DOTTED chain rather than as a list: every
/// `CONSP` car in turn, and then whatever the chain ends in
/// (keymap.c:2677-2683 -- `while (CONSP (tem)) ... XCAR (tem) ... tem = XCDR
/// (tem);` followed by one more check on `tem` itself).  Two consequences fall
/// straight out of that shape rather than needing special cases:
///
/// * a property that is not a list -- the usual `[?\C- ]` -- is its own only
///   candidate, and
/// * a proper LIST that matches nothing ends by offering `nil`, which is not
///   an array, which is why GNU signals `(wrong-type-argument arrayp nil)`
///   there instead of falling back to the reverse search.  Measured, not
///   inferred: GNU 31.0.90 signals exactly that.
fn where_is_advertised_binding_candidates(property: Value) -> impl Iterator<Item = Value> {
    let mut cursor = Some(property);
    std::iter::from_fn(move || {
        let value = cursor?;
        if value.is_cons() {
            cursor = Some(value.cons_cdr());
            Some(value.cons_car())
        } else {
            cursor = None;
            Some(value)
        }
    })
}

/// The first advertised sequence that still resolves to DEFINITION, or `None`
/// to fall through to the reverse search.
///
/// GNU verifies each candidate with `shadow_lookup (keymaps, KEY, Qnil, 0)`
/// and compares with `EQ` (keymap.c:2678), so an advertised key that has since
/// been rebound -- or that was never DEFINITION's -- is simply ignored.  A
/// too-long sequence makes `lookup-key` answer a fixnum, which `shadow_lookup`
/// maps to nil (keymap.c:2470) and which therefore cannot match.
fn where_is_advertised_binding_sequence(
    eval: &mut Context,
    lookup: &WhereIsLookup<'_>,
    property: Value,
    definition: Value,
) -> Result<Option<Value>, Flow> {
    let symbol_mode = eval.symbol_mode();
    for candidate in where_is_advertised_binding_candidates(property) {
        // GNU reaches `Flookup_key`'s `CHECK_VECTOR_OR_STRING` here, so a
        // candidate that is not a key sequence SIGNALS rather than being
        // skipped -- including the nil that ends an exhausted proper list.
        let found = lookup.shadow_lookup(eval, candidate, WhereIsRemapping::Direct)?;
        if eq_value_swp(&found, &definition, symbol_mode == SymbolMode::Positioned) {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// How a command found by `shadow_lookup` relates to the definition that
/// `where-is-internal` looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhereIsRemapping {
    /// The key itself runs the definition.
    Direct,
    /// The key runs a command that is remapped to the definition.
    Remapped,
}

/// The keymaps of one `where-is-internal` call, as `lookup-key` takes them.
struct WhereIsLookup<'a> {
    keymaps: &'a [Value],
    /// KEYMAPS as a Lisp list, which the caller keeps alive.
    keymap_list: Value,
}

impl WhereIsLookup<'_> {
    /// GNU `shadow_lookup` (src/keymap.c:2464-2481): the command that KEY runs
    /// in the first keymap that binds it, or nil if KEY is too long.
    fn shadow_lookup(
        &self,
        eval: &mut Context,
        key: Value,
        remapping: WhereIsRemapping,
    ) -> EvalResult {
        let binding = crate::emacs_core::builtins::keymaps::builtin_lookup_key(
            eval,
            &[self.keymap_list, key],
        )?;
        if binding.as_fixnum().is_some_and(|length| length >= 0) {
            return Ok(Value::NIL);
        }
        match remapping {
            WhereIsRemapping::Remapped if !binding.is_nil() => {
                key_binding_apply_remap_in_active_maps(eval, self.keymaps, binding, false)
            }
            WhereIsRemapping::Direct | WhereIsRemapping::Remapped => Ok(binding),
        }
    }
}

/// GNU's "filter out non key events" test (keymap.c:2745-2750): a ONE-element
/// sequence naming a symbol whose `non-key-event` property is non-nil.
///
/// `lisp/keymap.el:798`'s `make-non-key-event` sets that property, and
/// `lisp/term/ns-win.el:177-179` uses it for events like `ns-power-off` that
/// the system delivers through a keymap but that no user can type.  Reporting
/// one as a binding would tell the user to press a key that does not exist.
fn where_is_sequence_is_non_key_event(
    obarray: &Obarray,
    sequence: &[Value],
    symbol_mode: SymbolMode,
) -> bool {
    let [event] = sequence else {
        return false;
    };
    let Some(name) = event.as_symbol_name(symbol_mode) else {
        return false;
    };
    obarray
        .get_property(name, "non-key-event")
        .is_some_and(|value| !value.is_nil())
}

/// `(where-is-internal DEFINITION &optional KEYMAP FIRSTONLY NOINDIRECT NO-REMAP)`
/// Return list of key sequences that invoke DEFINITION.
pub fn builtin_where_is_internal(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("where-is-internal", &args, 1)?;
    expect_max_args("where-is-internal", &args, 5)?;

    // GNU `Fwhere_is_internal` parses `Vwhere_is_preferred_modifier` into its
    // C-side mask exactly once, before keymap discovery or menu-item filters
    // can run Lisp.  Carry the typed snapshot through candidate selection so
    // its identity and timing cannot drift into the inner sequence loop.
    let preferred_modifier = WhereIsPreferredModifier::snapshot(
        eval.variables(),
        eval.edit.buffers.current_buffer(),
        symbol_mode,
    );
    let mut definition = args[0];
    let first_only = args.get(2).is_some_and(|v| !v.is_nil());
    let first_only_non_ascii = args
        .get(2)
        .and_then(|value| value.as_symbol_name(symbol_mode))
        .is_some_and(|name| name == "non-ascii");
    let prefer_single_binding = first_only && !first_only_non_ascii;
    let no_menu_bindings = prefer_single_binding;
    // 4th arg NOINDIRECT: when non-nil, don't extract the command out of a
    // menu-item / `(STRING . DEFN)` wrapper before matching (GNU
    // `where_is_internal_1`: `if (!noindirect) binding = get_keyelt (binding, 0)`).
    let noindirect = args.get(3).is_some_and(|v| v.is_truthy());
    let no_remap = args.get(4).is_some_and(|v| v.is_truthy());

    let keymap_arg = args.get(1).copied().unwrap_or(Value::NIL);
    let keymaps = where_is_keymaps_in_context(eval, keymap_arg, definition)?;
    if keymaps.is_empty() {
        return Ok(Value::NIL);
    }

    // Root `keymaps` and `definition` across the entire `where-is-internal`
    // body without allocating a holder cons list (N1 / r3-L1): the autoloaded
    // remap lookup (and later `shadow_lookup`) can execute Lisp that swaps out
    // buffer local maps or mutates `minor-mode-map-alist` and triggers GC while
    // `keymaps` stays live in this Rust `Vec<Value>`.
    let root_scope = eval.save_specpdl_roots();
    if definition.is_heap_object() {
        eval.push_specpdl_root(definition);
    }
    for map in &keymaps {
        if map.is_heap_object() {
            eval.push_specpdl_root(*map);
        }
    }
    let keymap_list = Value::list(keymaps.clone());
    eval.push_specpdl_root(keymap_list);
    let lookup = WhereIsLookup {
        keymaps: &keymaps,
        keymap_list,
    };
    let where_is_result = (|| -> EvalResult {
        // Mirror GNU `Fwhere_is_internal` (`src/keymap.c:2652`): GNU calls
        // `Fcommand_remapping (definition, Qnil, keymaps)` unconditionally before
        // checking `no_remap`, which goes through `Flookup_key` (autoload=1) and
        // therefore loads any `(autoload ... keymap)` composed members before the
        // reverse scan runs. When the GNU `where_is_cache` mode is active
        // (`no_menu_bindings && !noindirect`), reuse the cached
        // `has_unloaded_autoload_member` flag stored on `WhereIsReverseIndex`
        // (invalidated by `define-key`, `set-keymap-parent`, keymap-autoload
        // function-cell mutations, and other-mode `where-is` flushes) so cached
        // per-candidate M-x queries avoid remap spine walks (paying only the
        // active-keymap list equality check).
        static META_PREFIX_CHAR_SYM: std::sync::LazyLock<SymId> =
            std::sync::LazyLock::new(|| intern("meta-prefix-char"));
        let meta_prefix_char = eval
            .visible_variable_value_or_nil_by_id(*META_PREFIX_CHAR_SYM)
            .as_fixnum();

        if let Some(command_name) = command_remapping_command_name(&definition, symbol_mode) {
            let indexed_mode = no_menu_bindings && !noindirect && symbol_mode == SymbolMode::Bare;
            let cached_hit = if indexed_mode {
                eval.interactive()
                    .cached_where_is_reverse_index(&keymaps, meta_prefix_char)
                    .map(|index| {
                        (
                            index.has_unloaded_autoload_member(),
                            index.remapping_for(command_name),
                        )
                    })
            } else {
                None
            };
            match cached_hit {
                Some((false, remapping)) => {
                    if !no_remap {
                        #[cfg(test)]
                        eval.interactive_mut()
                            .note_where_is_reverse_index_remapping_lookup();
                        if let Some(target) = remapping.filter(|target| !target.is_nil()) {
                            definition = target;
                            eval.push_specpdl_root(definition);
                        }
                    }
                }
                Some((true, _)) => {
                    #[cfg(test)]
                    eval.interactive_mut().note_where_is_remap_probe();
                    let km_epoch_before = keymap_mutation_epoch();
                    let fn_epoch_before = eval.obarray().function_epoch();
                    let target =
                        command_remapping_lookup_in_keymaps_autoload(eval, &keymaps, command_name)?;
                    // Only flush the reverse index if the autoload lookup
                    // actually mutated a keymap or function cell (r5-L1); an
                    // unreachable autoload parent behind `(remap . COMMAND)`
                    // leaves the index valid and avoids quadratic
                    // rebuilds on every M-x query.
                    if keymap_mutation_epoch() != km_epoch_before
                        || eval.obarray().function_epoch() != fn_epoch_before
                    {
                        eval.interactive_mut().clear_where_is_reverse_index();
                    }
                    if !no_remap && let Some(target) = target.filter(|target| !target.is_nil()) {
                        definition = target;
                        eval.push_specpdl_root(definition);
                    }
                }
                None => {
                    #[cfg(test)]
                    eval.interactive_mut().note_where_is_remap_probe();
                    match probe_command_remapping_in_keymaps_in_obarray(
                        &keymaps,
                        command_name,
                        Some(eval.obarray()),
                        symbol_mode,
                    ) {
                        CommandRemappingProbe::NeedsAutoload => {
                            let target = command_remapping_lookup_in_keymaps_autoload(
                                eval,
                                &keymaps,
                                command_name,
                            )?;
                            eval.interactive_mut().clear_where_is_reverse_index();
                            if !no_remap
                                && let Some(target) = target.filter(|target| !target.is_nil())
                            {
                                definition = target;
                                eval.push_specpdl_root(definition);
                            }
                        }
                        CommandRemappingProbe::Found(raw) => {
                            if !no_remap {
                                let target = if indexed_mode {
                                    where_is_indexed_command_remapping(
                                        eval,
                                        &keymaps,
                                        meta_prefix_char,
                                        command_name,
                                    )?
                                } else {
                                    Some(command_remapping_normalize_target(raw, symbol_mode))
                                };
                                if let Some(target) = target.filter(|target| !target.is_nil()) {
                                    definition = target;
                                    eval.push_specpdl_root(definition);
                                }
                            }
                        }
                        CommandRemappingProbe::NotFound => {
                            if !no_remap && indexed_mode {
                                if let Some(target) = where_is_indexed_command_remapping(
                                    eval,
                                    &keymaps,
                                    meta_prefix_char,
                                    command_name,
                                )?
                                .filter(|target| !target.is_nil())
                                {
                                    definition = target;
                                    eval.push_specpdl_root(definition);
                                }
                            }
                        }
                    }
                }
            }
        }

        // GNU `Fwhere_is_internal` answers from the symbol's `:advertised-binding`
        // property before it ever runs the reverse search, whenever FIRSTONLY is
        // non-nil (keymap.c:2669-2684).  This is what decides how a command is
        // NAMED to the user: `lisp/bindings.el:1331-1334` binds `set-mark-command`
        // to BOTH `C-@` (ASCII NUL, 0) and `C-SPC` (32 with the 2**26 control bit,
        // 67108896) and advertises the second, so GNU renders
        // `\\[set-mark-command]` as `C-SPC` while a port without this block
        // renders `C-@`.
        //
        // Placement matters: it sits AFTER the remap substitution above, so the
        // property consulted is the remap TARGET's.
        let advertised = if first_only && definition.is_symbol(symbol_mode) {
            where_is_advertised_binding_property(eval.obarray(), definition, symbol_mode)
        } else {
            None
        };
        if let Some(property) = advertised
            && let Some(sequence) =
                where_is_advertised_binding_sequence(eval, &lookup, property, definition)?
        {
            return Ok(sequence);
        }

        // Collect the raw candidate sequences (longest-to-shortest, possibly
        // including raw `[remap COMMAND]` pseudo-keys, matching GNU's
        // `where_is_internal`). Root any heap events (such as freshly allocated
        // char-table `(FROM . TO)` range conses) before shadow lookups run so
        // menu-item `:filter` / autoload GC cannot collect pending candidates
        // stored in Rust `Vec`s (`work`, `remapped_sequences`, `found`,
        // `first_unshadowed`; r3-L2).
        let search = WhereIsSearch {
            menus: WhereIsMenus::from_nomenus(no_menu_bindings),
            indirection: WhereIsIndirection::from_noindirect(noindirect),
            meta_prefix_char,
        };
        let sequences = where_is_raw_sequences(eval, &keymaps, definition, search)?;
        root_where_is_sequences(eval, &sequences);

        // Now mirror `Fwhere_is_internal`'s post-processing: expand `[remap COMMAND]`
        // pseudo-keys into the real key sequences that run COMMAND, and never leak
        // the raw pseudo-key into the result.  Remapped sequences are processed
        // after the non-remapped ones, since non-remapped bindings are preferred.
        let mut found: Vec<Vec<Value>> = Vec::new();
        // Membership shadow for `found`: Value's Hash follows `equal`, so the
        // set replaces a linear deep-equal scan per candidate sequence.
        let mut found_set: std::collections::HashSet<Vec<Value>> = std::collections::HashSet::new();
        let mut remapped_sequences: Vec<Vec<Value>> = Vec::new();
        let mut work: std::collections::VecDeque<Vec<Value>> = sequences.into();
        let mut remapping = WhereIsRemapping::Direct;
        loop {
            let Some(mut sequence) = work.pop_front() else {
                match remapping {
                    // Go on with the sequences discovered via remapping.
                    WhereIsRemapping::Direct => {
                        work = std::mem::take(&mut remapped_sequences).into();
                        remapping = WhereIsRemapping::Remapped;
                        continue;
                    }
                    WhereIsRemapping::Remapped => break,
                }
            };

            // GNU `Fwhere_is_internal` verifies every reverse-lookup candidate
            // through `shadow_lookup`, which is `lookup-key` with autoloading
            // enabled.  Besides rejecting bindings shadowed by a higher-precedence
            // map, this evaluates `menu-item :filter` properties.  A conditional
            // binding whose filter returns nil must therefore not be advertised by
            // `substitute-command-keys`.
            let visible_binding =
                lookup.shadow_lookup(eval, Value::vector(sequence.clone()), remapping)?;
            if !equal_value_swp(
                &visible_binding,
                &definition,
                0,
                symbol_mode == SymbolMode::Positioned,
            ) {
                continue;
            }

            // If this is a `[remap COMMAND]` pseudo-key, replace it with the key
            // sequences that actually run COMMAND (unless NO-REMAP suppresses it).
            if !no_remap
                && remapping == WhereIsRemapping::Direct
                && let Some(function) = where_is_remap_pseudo_key_command(&sequence, symbol_mode)
            {
                let mut sequences = where_is_raw_sequences(eval, &keymaps, function, search)?;
                root_where_is_sequences(eval, &sequences);
                sequences.append(&mut remapped_sequences);
                remapped_sequences = sequences;
                continue;
            }

            // "Don't annoy user with strings from a menu such as the entries
            // from the "Edit => Paste from Kill Menu"" (src/keymap.c:2729-2742).
            if let Some(last) = sequence.last_mut()
                && last.is_string()
            {
                *last = Value::string("(any string)");
                eval.push_specpdl_root(*last);
            }

            // GNU's early return for `non-ascii` hands back whatever it is
            // looking at, even an event that is no key (keymap.c:2756-2757).
            // Measured: with a `non-key-event` binding as the only one, GNU
            // answers nil for FIRSTONLY t and `[SYM]` for `non-ascii`.
            if first_only_non_ascii
                || prefer_single_binding
                    && where_is_sequence_preference(preferred_modifier, &sequence)
                        == WhereIsSequencePreference::Preferred
            {
                return Ok(Value::vector(sequence));
            }
            // "Filter out non key events" (keymap.c:2745-2750): a one-element
            // sequence naming a symbol with a non-nil `non-key-event` property is
            // a signal delivered through the keymap (`lisp/keymap.el:798`'s
            // `make-non-key-event`, used by `term/ns-win.el` for `ns-power-off`
            // and friends), not something a user can type, so it must never be
            // reported as a way to run the command.
            if where_is_sequence_is_non_key_event(eval.obarray(), &sequence, symbol_mode) {
                continue;
            }
            if found_set.insert(sequence.clone()) {
                found.push(sequence);
            }
        }

        if prefer_single_binding {
            return Ok(where_is_fallback_sequence(preferred_modifier, &found)
                .map_or(Value::NIL, |sequence| Value::vector(sequence.clone())));
        }
        Ok(Value::list(found.into_iter().map(Value::vector).collect()))
    })();
    eval.restore_specpdl_roots(root_scope);
    where_is_result
}

/// If `sequence` is a raw `[remap COMMAND]` pseudo-key (a 2-element key
/// sequence whose first event is the `remap` symbol and whose second event is a
/// command symbol), return COMMAND.  This mirrors GNU's check in
/// `Fwhere_is_internal`:
/// `VECTORP (sequence) && ASIZE (sequence) == 2 && EQ (AREF (sequence, 0), Qremap)`.
fn where_is_remap_pseudo_key_command(sequence: &[Value], symbol_mode: SymbolMode) -> Option<Value> {
    if sequence.len() != 2 {
        return None;
    }
    if !KeymapMarker::Remap.is_value(sequence[0], symbol_mode) {
        return None;
    }
    let command = sequence[1];
    if command.as_symbol_id(symbol_mode).is_some() {
        Some(command)
    } else {
        None
    }
}

/// `(this-command-keys)` -> string of keys that invoked current command.
pub(crate) fn builtin_this_command_keys(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_this_command_keys_impl(eval.read_command_keys(), args)
}

pub(crate) fn builtin_this_command_keys_impl(
    read_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-command-keys", &args, 0)?;
    if !read_command_keys.is_empty() {
        return Ok(make_event_array_value(read_command_keys));
    }
    Ok(Value::string(""))
}

/// `(this-command-keys-vector)` -> vector of keys that invoked current command.
pub(crate) fn builtin_this_command_keys_vector(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_this_command_keys_vector_impl(eval.read_command_keys(), args)
}

pub(crate) fn builtin_this_command_keys_vector_impl(
    read_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-command-keys-vector", &args, 0)?;
    if !read_command_keys.is_empty() {
        return Ok(Value::vector(read_command_keys.to_vec()));
    }
    Ok(Value::vector(Vec::<Value>::new()))
}

pub(crate) use neovm_eval::emacs_core::builtins::builtin_this_single_command_keys;
#[allow(unused_imports)] // preserve the historical in-crate helper path
pub(crate) use neovm_eval::emacs_core::builtins::builtin_this_single_command_keys_impl;
use neovm_eval::emacs_core::builtins::single_command_key_vector_in_state;

pub(crate) fn builtin_this_single_command_raw_keys_impl(
    read_raw_command_keys: &[Value],
    args: &[Value],
) -> EvalResult {
    expect_args("this-single-command-raw-keys", &args, 0)?;
    Ok(single_command_key_vector_in_state(read_raw_command_keys))
}

/// `(this-single-command-raw-keys)` -> vector of raw keys for current command.
pub(crate) fn builtin_this_single_command_raw_keys(
    eval: &mut Context,
    args: &[Value],
) -> EvalResult {
    builtin_this_single_command_raw_keys_impl(eval.read_raw_command_keys(), args)
}

/// `(clear-this-command-keys &optional KEEP-RECORD)` -> nil.
///
/// Clears current command-key context used by `this-command-keys*`.
/// When KEEP-RECORD is nil or omitted, also clears recent input history used
/// by `recent-keys`.
pub(crate) fn builtin_clear_this_command_keys(eval: &mut Context, args: &[Value]) -> EvalResult {
    builtin_clear_this_command_keys_in_runtime(eval, args)
}

pub(crate) trait CommandKeyRuntime {
    #[allow(dead_code)] // grandfathered when dead_code lint was enabled; delete or wire up
    fn read_command_keys(&self) -> &[Value];
    fn clear_command_key_state(&mut self, keep_record: bool);
}

impl CommandKeyRuntime for Context {
    fn read_command_keys(&self) -> &[Value] {
        Context::read_command_keys(self)
    }

    fn clear_command_key_state(&mut self, keep_record: bool) {
        Context::clear_command_key_state(self, keep_record);
    }
}

pub(crate) fn builtin_clear_this_command_keys_in_runtime(
    runtime: &mut impl CommandKeyRuntime,
    args: &[Value],
) -> EvalResult {
    expect_max_args("clear-this-command-keys", &args, 1)?;
    let keep_record = args.first().is_some_and(|arg| arg.is_truthy());
    runtime.clear_command_key_state(keep_record);
    Ok(Value::NIL)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn command_remapping_keymap_arg_valid(value: &Value, symbol_mode: SymbolMode) -> bool {
    // Oracle accepts cons/list keymap-like objects in this slot, not just valid keymaps.
    // Non-keymap cons cells are silently treated as "no remap found".
    value.is_cons() || is_list_keymap(value, symbol_mode)
}

fn command_remapping_explicit_keymaps(ctx: &Context, value: &Value) -> Vec<Value> {
    let symbol_mode = ctx.symbol_mode();
    if is_list_keymap(value, symbol_mode) {
        return vec![*value];
    }

    let Some(items) = list_to_vec(value) else {
        return Vec::new();
    };
    if items.is_empty() {
        return Vec::new();
    }
    if get_keymap_in_obarray(&ctx.obarray(), &items[0], false, symbol_mode)
        .ok()
        .filter(|value| is_list_keymap(value, symbol_mode))
        .is_none()
    {
        return Vec::new();
    }

    items
        .into_iter()
        .filter_map(|item| {
            get_keymap_in_obarray(&ctx.obarray(), &item, false, symbol_mode)
                .ok()
                .filter(|value| is_list_keymap(value, symbol_mode))
        })
        .collect()
}

fn command_remapping_lookup_in_keymaps(
    keymaps: &[Value],
    command_name: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    keymap_command_remapping_lookup_in_keymaps_in_obarray(
        keymaps,
        command_name,
        obarray,
        symbol_mode,
    )
}

fn command_remapping_command_name(command: &Value, symbol_mode: SymbolMode) -> Option<SymId> {
    keymap_command_remapping_command_name(command, symbol_mode)
}

fn command_remapping_normalize_target(raw: Value, symbol_mode: SymbolMode) -> Value {
    keymap_command_remapping_normalize_target(raw, symbol_mode)
}

/// Whether `where-is-internal` follows menu-item indirections (`NOINDIRECT`
/// nil) or matches raw stored bindings directly (`NOINDIRECT` non-nil).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhereIsIndirection {
    Resolve,
    Direct,
}

impl WhereIsIndirection {
    fn from_noindirect(noindirect: bool) -> Self {
        if noindirect {
            Self::Direct
        } else {
            Self::Resolve
        }
    }
}

/// GNU `where_is_internal_1`'s test (src/keymap.c:2806-2808): `eq`, and `equal`
/// only for a DEFINITION that is a list.
fn binding_matches_definition(
    binding: &Value,
    definition: &Value,
    symbol_mode: SymbolMode,
) -> bool {
    let positioned = symbol_mode == SymbolMode::Positioned;
    eq_value_swp(binding, definition, positioned)
        || definition.is_cons() && equal_value_swp(binding, definition, 0, positioned)
}

/// Parsed, immutable form of GNU's `Vwhere_is_preferred_modifier`.
///
/// The Lisp variable accepts GNU `parse_solitary_modifier` spellings, but the
/// selection algorithm needs only this closed subset.  Keeping the parsed
/// state in an enum prevents arbitrary integers or a fresh Lisp lookup from
/// entering the candidate loop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhereIsPreferredModifier {
    Unspecified,
    Control,
    Meta,
    Shift,
    Super,
    Hyper,
    Alt,
}

impl WhereIsPreferredModifier {
    fn snapshot(
        vars: VariableView<'_>,
        buf: Option<&crate::buffer::Buffer>,
        symbol_mode: SymbolMode,
    ) -> Self {
        static VARIABLE: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
        let variable = *VARIABLE.get_or_init(|| intern("where-is-preferred-modifier"));
        match vars
            .value_in_buffer(buf, variable)
            .and_then(|value| value.as_symbol_name(symbol_mode))
        {
            Some("C" | "ctrl" | "control") => Self::Control,
            Some("M" | "meta") => Self::Meta,
            Some("S" | "shift") => Self::Shift,
            Some("s" | "super") => Self::Super,
            Some("H" | "hyper") => Self::Hyper,
            Some("A" | "alt") => Self::Alt,
            _ => Self::Unspecified,
        }
    }

    const fn mask(self) -> i64 {
        match self {
            Self::Unspecified => 0,
            Self::Control => KEY_CHAR_CTRL,
            Self::Meta => KEY_CHAR_META,
            Self::Shift => KEY_CHAR_SHIFT,
            Self::Super => KEY_CHAR_SUPER,
            Self::Hyper => KEY_CHAR_HYPER,
            Self::Alt => KEY_CHAR_ALT,
        }
    }

    const fn is_specified(self) -> bool {
        !matches!(self, Self::Unspecified)
    }
}

/// Result of applying GNU `preferred_sequence_p` to one candidate.
///
/// GNU represents these states as 0/1/2.  The enum makes it impossible to
/// confuse a rejected sequence with a usable fallback at Rust call sites.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhereIsSequencePreference {
    Rejected,
    Acceptable,
    Preferred,
}

fn where_is_sequence_preference(
    preferred_modifier: WhereIsPreferredModifier,
    seq: &[Value],
) -> WhereIsSequencePreference {
    let preferred_mask = preferred_modifier.mask();
    let mut result = WhereIsSequencePreference::Acceptable;

    for event in seq {
        let Some(code) = event.as_fixnum() else {
            return WhereIsSequencePreference::Rejected;
        };
        let modifiers = code & (KEY_CHAR_MOD_MASK & !KEY_CHAR_META);
        if modifiers == preferred_mask {
            result = WhereIsSequencePreference::Preferred;
        } else if modifiers != 0 {
            return WhereIsSequencePreference::Rejected;
        }
    }

    result
}

/// The answer to FIRSTONLY when no sequence has the preferred modifier: one of
/// plain characters if there is a preference, or the first.
fn where_is_fallback_sequence(
    preferred_modifier: WhereIsPreferredModifier,
    sequences: &[Vec<Value>],
) -> Option<&Vec<Value>> {
    sequences
        .iter()
        .find(|sequence| {
            preferred_modifier.is_specified()
                && where_is_sequence_preference(preferred_modifier, sequence)
                    != WhereIsSequencePreference::Rejected
        })
        .or_else(|| sequences.first())
}

/// Whether a search goes into the keymaps of menus and mouse areas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WhereIsMenus {
    Include,
    Skip,
}

impl WhereIsMenus {
    fn from_nomenus(nomenus: bool) -> Self {
        if nomenus { Self::Skip } else { Self::Include }
    }

    /// Whether to skip the keymap that KEYS reach: GNU tests the first event,
    /// without its modifiers, against `Vmouse_events`.
    fn skip(self, keys: &[Value], symbol_mode: SymbolMode) -> bool {
        self == Self::Skip
            && keys
                .first()
                .and_then(|event| event.as_symbol_name(symbol_mode))
                .is_some_and(|name| {
                    matches!(
                        crate::emacs_core::builtins::symbols::event_symbol_base_name(name),
                        "menu-bar"
                            | "tab-bar"
                            | "tool-bar"
                            | "tab-line"
                            | "header-line"
                            | "mode-line"
                            | "mouse-1"
                            | "mouse-2"
                            | "mouse-3"
                            | "mouse-4"
                            | "mouse-5"
                    )
                })
    }
}

/// What a `where-is-internal` search looks at.
#[derive(Clone, Copy, Debug)]
struct WhereIsSearch {
    menus: WhereIsMenus,
    indirection: WhereIsIndirection,
    /// The value of `meta-prefix-char`, if it is a character.
    meta_prefix_char: Option<i64>,
}

/// The keys that reach one of the keymaps being searched.
struct WhereIsPrefix {
    keys: Vec<Value>,
    last_is_meta: bool,
}

impl WhereIsPrefix {
    /// The sequence of KEY in this keymap. A character after
    /// `meta-prefix-char` takes its place and gets the meta bit.
    fn sequence(&self, key: Value) -> Vec<Value> {
        let mut sequence = self.keys.clone();
        match key.as_fixnum() {
            Some(code) if self.last_is_meta => {
                sequence.pop();
                sequence.push(Value::fixnum(code | KEY_CHAR_META));
            }
            Some(_) | None => sequence.push(key),
        }
        sequence
    }
}

/// Visit every binding that SEARCH looks at, in the order of GNU
/// `where_is_internal` (src/keymap.c:2497-2587): the keymaps of
/// `accessible-keymaps`, each as `map-keymap` goes through it.
fn for_each_where_is_binding(
    obarray: &Obarray,
    keymaps: &[Value],
    search: WhereIsSearch,
    symbol_mode: SymbolMode,
    mut visit: impl FnMut(&WhereIsPrefix, Value, Value),
) -> Result<(), Flow> {
    // GNU collects the keymaps of every KEYMAP first, so an error in the last
    // one comes before any binding.
    let mut maps = Vec::new();
    for keymap in keymaps {
        maps.extend(accessible_keymaps(
            *keymap,
            &[],
            Some(obarray),
            search.meta_prefix_char,
            symbol_mode,
        )?);
    }
    for reached in maps {
        let KeymapResolution::Loaded(map) = reached.map else {
            continue;
        };
        if search.menus.skip(&reached.keys, symbol_mode) {
            continue;
        }
        let prefix = WhereIsPrefix {
            last_is_meta: ends_in_meta_prefix_char(&reached.keys, search.meta_prefix_char),
            keys: reached.keys,
        };
        try_list_keymap_for_each_binding_recursive(
            &map,
            Some(obarray),
            |key, binding| {
                let binding = match search.indirection {
                    WhereIsIndirection::Direct => binding,
                    WhereIsIndirection::Resolve => get_keyelt(binding, symbol_mode),
                };
                visit(&prefix, key, binding);
            },
            symbol_mode,
        )?;
    }
    Ok(())
}

/// Keep the events of SEQUENCES alive while Lisp runs: a char-table range such
/// as `(FROM . TO)` is a fresh cons that no keymap holds.
fn root_where_is_sequences(eval: &mut Context, sequences: &[Vec<Value>]) {
    for event in sequences.iter().flatten() {
        if event.is_heap_object() {
            eval.push_specpdl_root(*event);
        }
    }
}

/// Return raw reverse-lookup candidates, selecting GNU's complete lazy index
/// only for the mode in which GNU enables it (`nomenus && !noindirect`).
fn where_is_raw_sequences(
    eval: &mut Context,
    keymaps: &[Value],
    definition: Value,
    search: WhereIsSearch,
) -> Result<Vec<Vec<Value>>, Flow> {
    let symbol_mode = eval.symbol_mode();
    if search.menus == WhereIsMenus::Skip
        && search.indirection == WhereIsIndirection::Resolve
        && symbol_mode == SymbolMode::Bare
    {
        ensure_where_is_reverse_index(eval, keymaps, search.meta_prefix_char)?;
        return Ok(eval
            .interactive()
            .cached_where_is_sequences(keymaps, search.meta_prefix_char, definition)
            .expect("where-is reverse index was just ensured"));
    }

    // GNU clears the shared reverse cache when asked to use a lookup mode for
    // which the index is not semantically complete.
    eval.interactive_mut().clear_where_is_reverse_index();
    let mut sequences = Vec::new();
    for_each_where_is_binding(
        eval.obarray(),
        keymaps,
        search,
        symbol_mode,
        |prefix, key, binding| {
            if binding_matches_definition(&binding, &definition, symbol_mode) {
                sequences.push(prefix.sequence(key));
            }
        },
    )?;
    Ok(sequences)
}

fn ensure_where_is_reverse_index(
    eval: &mut Context,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
) -> Result<(), Flow> {
    if eval
        .interactive()
        .cached_where_is_reverse_index(keymaps, meta_prefix_char)
        .is_none()
    {
        let index = build_where_is_reverse_index(eval.obarray(), keymaps, meta_prefix_char)?;
        eval.interactive_mut().install_where_is_reverse_index(index);
    }
    Ok(())
}

fn where_is_indexed_command_remapping(
    eval: &mut Context,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
    command: SymId,
) -> Result<Option<Value>, Flow> {
    let symbol_mode = eval.symbol_mode();
    if symbol_mode == SymbolMode::Positioned {
        eval.interactive_mut().clear_where_is_reverse_index();
        return Ok(command_remapping_lookup_in_keymaps(
            keymaps,
            command,
            Some(eval.obarray()),
            symbol_mode,
        ));
    }
    ensure_where_is_reverse_index(eval, keymaps, meta_prefix_char)?;
    #[cfg(test)]
    eval.interactive_mut()
        .note_where_is_reverse_index_remapping_lookup();
    Ok(eval
        .interactive()
        .cached_where_is_reverse_index(keymaps, meta_prefix_char)
        .expect("where-is reverse index was just ensured")
        .remapping_for(command))
}

/// Scan every accessible binding once and group its key sequences by command.
/// In contrast, scanning for one definition per M-x candidate walks the same
/// map graph thousands of times.
fn build_where_is_reverse_index(
    obarray: &Obarray,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
) -> Result<WhereIsReverseIndex, Flow> {
    // Snapshot the mutation epoch BEFORE scanning so any concurrent thread's
    // `define-key` or keymap-autoload mutation during the walk invalidates the
    // resulting index rather than being stamped as already observed.
    let epoch = keymap_mutation_epoch();
    let mut sequences_by_definition = WhereIsSequences::default();
    let mut remapping_by_command = HashMap::new();
    for_each_where_is_binding(
        obarray,
        keymaps,
        WhereIsSearch {
            menus: WhereIsMenus::Skip,
            indirection: WhereIsIndirection::Resolve,
            meta_prefix_char,
        },
        SymbolMode::Bare,
        |prefix, key, binding| {
            let sequence = prefix.sequence(key);
            if let Some(command) = where_is_remap_pseudo_key_command(&sequence, SymbolMode::Bare)
                .and_then(|command| command.as_bare_symbol_id())
            {
                remapping_by_command.entry(command).or_insert_with(|| {
                    command_remapping_normalize_target(binding, SymbolMode::Bare)
                });
            }
            sequences_by_definition.record(binding, sequence);
        },
    )?;

    let has_unloaded_autoload_member =
        keymaps_have_unloaded_autoload_member(obarray, keymaps, SymbolMode::Bare);
    let state = WhereIsKeymapState::new(
        keymaps,
        epoch,
        has_unloaded_autoload_member,
        meta_prefix_char,
    );
    Ok(WhereIsReverseIndex::from_parts(
        state,
        sequences_by_definition,
        remapping_by_command,
    ))
}

// ---------------------------------------------------------------------------
// Thing-at-point extraction helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
#[path = "tests/interactive_test.rs"]
mod tests;
