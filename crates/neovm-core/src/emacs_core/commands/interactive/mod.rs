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
use super::intern::{intern, resolve_sym};
use super::keyboard::pure::{
    KEY_CHAR_ALT, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META, KEY_CHAR_MOD_MASK, KEY_CHAR_SHIFT,
    KEY_CHAR_SUPER, make_event_array_value,
};
use super::keymap::{
    CommandRemappingProbe, DefaultBindingMode, KeymapMarker, OverridingMapPolicy,
    command_remapping_command_name as keymap_command_remapping_command_name,
    command_remapping_lookup_in_keymaps_autoload,
    command_remapping_lookup_in_keymaps_in_obarray as keymap_command_remapping_lookup_in_keymaps_in_obarray,
    command_remapping_normalize_target as keymap_command_remapping_normalize_target,
    current_active_maps_for_position, current_active_maps_for_position_read_only, get_keyelt,
    get_keymap_in_obarray, is_list_keymap, key_binding_apply_remap_in_active_maps,
    keymap_mutation_epoch, keymaps_have_unloaded_autoload_member, list_keymap_for_each_binding,
    lookup_key_in_keymaps_in_obarray_runtime, minor_mode_key_binding_in_context_runtime,
    probe_command_remapping_in_keymaps_in_obarray, resolve_active_key_binding,
    where_is_keymaps_in_context,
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
    WhereIsDefinitionKey, WhereIsKeymapState, WhereIsReverseIndex,
    interactive_form_from_spec_value, registered_builtin_interactive_form,
    registered_builtin_interactive_spec, registry_interactive_form,
    sync_interactive_registry_for_symbol_definition, value_is_interactive_autoload,
    value_list_to_vec,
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
    keymaps: &[Value],
    property: Value,
    definition: Value,
) -> Result<Option<Value>, Flow> {
    let symbol_mode = eval.symbol_mode();
    for candidate in where_is_advertised_binding_candidates(property) {
        // GNU reaches `Flookup_key`'s `CHECK_VECTOR_OR_STRING` here, so a
        // candidate that is not a key sequence SIGNALS rather than being
        // skipped -- including the nil that ends an exhausted proper list.
        let events =
            crate::emacs_core::builtins::keymaps::expect_key_events(&candidate, symbol_mode)?;
        let found = lookup_key_in_keymaps_in_obarray_runtime(eval, keymaps, &events, false)?;
        if !found.is_fixnum()
            && eq_value_swp(&found, &definition, symbol_mode == SymbolMode::Positioned)
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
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

    let keymaps = where_is_keymaps_in_context(eval, args.get(1))?;
    if args.get(1).is_none() && keymaps.is_empty() {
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
                    // unreachable autoload parent behind an explicit `(remap)`
                    // binding leaves the index valid and avoids quadratic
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
                                    )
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
                                )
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
                where_is_advertised_binding_sequence(eval, &keymaps, property, definition)?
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
        let sequences = where_is_raw_sequences(
            eval,
            &keymaps,
            definition,
            no_menu_bindings,
            noindirect,
            meta_prefix_char,
        );
        for seq in &sequences {
            for ev in seq {
                if ev.is_heap_object() {
                    eval.push_specpdl_root(*ev);
                }
            }
        }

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
        let mut remapped = false;
        // GNU's `sequence` at the moment of its `firstonly = non-ascii` early
        // return: the first candidate that survived `shadow_lookup`, filtered or
        // not.
        let mut first_unshadowed: Option<Vec<Value>> = None;
        loop {
            if work.is_empty() {
                if remapped {
                    break;
                }
                // Switch over to the sequences discovered via remapping.
                work = std::mem::take(&mut remapped_sequences).into();
                remapped = true;
                continue;
            }
            let sequence = work.pop_front().expect("work checked non-empty just above");

            // If this is a `[remap COMMAND]` pseudo-key, replace it with the key
            // sequences that actually run COMMAND (unless NO-REMAP suppresses it).
            if !no_remap
                && !remapped
                && let Some(function) = where_is_remap_pseudo_key_command(&sequence, symbol_mode)
            {
                let mut seqs = where_is_raw_sequences(
                    eval,
                    &keymaps,
                    function,
                    no_menu_bindings,
                    noindirect,
                    meta_prefix_char,
                );
                for seq in &seqs {
                    for ev in seq {
                        if ev.is_heap_object() {
                            eval.push_specpdl_root(*ev);
                        }
                    }
                }
                // `collect_where_is_sequences_value` already returns sequences
                // in the public `where-is-internal` order.  GNU reverses here
                // because its lower-level `where_is_internal` helper returns
                // the internal cons order; reversing here would make later
                // global bindings outrank earlier active maps.
                seqs.append(&mut remapped_sequences);
                remapped_sequences = seqs;
                continue;
            }

            // GNU `Fwhere_is_internal` verifies every reverse-lookup candidate
            // through `shadow_lookup`, which calls `lookup-key` with autoloading
            // enabled.  Besides rejecting bindings shadowed by a higher-precedence
            // map, this evaluates `menu-item :filter` properties.  A conditional
            // binding whose filter returns nil must therefore not be advertised by
            // `substitute-command-keys`.
            let visible_binding =
                lookup_key_in_keymaps_in_obarray_runtime(eval, &keymaps, &sequence, false)?;
            // GNU `shadow_lookup` (`src/keymap.c:2470-2471`): a non-negative
            // fixnum from `lookup-key` means `key` is too long / undefined and
            // normalizes to `nil`.
            let visible_binding = if visible_binding.as_fixnum().is_some_and(|n| n >= 0) {
                Value::NIL
            } else {
                visible_binding
            };
            let visible_binding =
                if remapped && !visible_binding.is_nil() && !visible_binding.is_fixnum() {
                    key_binding_apply_remap_in_active_maps(eval, &keymaps, visible_binding, false)?
                } else {
                    visible_binding
                };
            let indirection = WhereIsIndirection::from_noindirect(noindirect);
            if !binding_matches_definition(&visible_binding, &definition, indirection, symbol_mode)
            {
                continue;
            }

            let sequence = metize_key_sequence(&sequence, meta_prefix_char);
            // GNU records the first unshadowed match before any filtering, because
            // its `firstonly = non-ascii` early return (keymap.c:2756-2757) sits
            // OUTSIDE the `non-key-event` filter below and hands back whatever it
            // is looking at.  Measured: with a `non-key-event` binding as the only
            // one, GNU answers nil for FIRSTONLY t and `[SYM]` for `non-ascii`.
            if first_unshadowed.is_none() {
                first_unshadowed = Some(sequence.clone());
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

        if first_only
            && first_only_non_ascii
            && let Some(sequence) = first_unshadowed
        {
            return Ok(Value::vector(sequence));
        }

        if found.is_empty() {
            return Ok(Value::NIL);
        }

        if first_only {
            // Convert Vec<Value> events to a vector value
            if prefer_single_binding {
                return Ok(Value::vector(
                    select_where_is_preferred_sequence(preferred_modifier, &found).clone(),
                ));
            }
            return Ok(Value::vector(found[0].clone()));
        }
        let out: Vec<Value> = found.iter().map(|seq| Value::vector(seq.clone())).collect();
        Ok(Value::list(out))
    })();
    eval.restore_specpdl_roots(root_scope);
    where_is_result
}

/// Collapse an internal `meta-prefix-char`-prefixed key sequence into GNU's
/// meta-bit form: when `meta_prefix_char` is `Some(prefix)`, `prefix`
/// immediately followed by a character event is replaced by that character
/// with the meta modifier set, mirroring GNU `where_is_internal`'s
/// `last_is_meta` handling. When `meta-prefix-char` is not a fixnum (`None`),
/// no folding occurs.
fn metize_key_sequence(seq: &[Value], meta_prefix_char: Option<i64>) -> Vec<Value> {
    let Some(meta_prefix) = meta_prefix_char else {
        return seq.to_vec();
    };
    let mut out = Vec::with_capacity(seq.len());
    let mut i = 0;
    while i < seq.len() {
        if i + 1 < seq.len()
            && seq[i].as_fixnum() == Some(meta_prefix)
            && let Some(next) = seq[i + 1].as_fixnum()
            && next & KEY_CHAR_META == 0
        {
            out.push(Value::fixnum(next | KEY_CHAR_META));
            i += 2;
            continue;
        }
        out.push(seq[i]);
        i += 1;
    }
    out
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

fn binding_matches_definition(
    binding: &Value,
    definition: &Value,
    indirection: WhereIsIndirection,
    symbol_mode: SymbolMode,
) -> bool {
    if binding.is_nil() {
        return definition.is_nil();
    }
    if indirection == WhereIsIndirection::Resolve
        && let Some(command) = menu_item_command(binding, symbol_mode)
    {
        return binding_matches_definition(&command, definition, indirection, symbol_mode);
    }
    // If binding is a keymap (prefix), it doesn't match a command definition
    if is_list_keymap(binding, symbol_mode) {
        return false;
    }
    // GNU compares symbol objects with EQ, including positioned projections.
    if let (Some(binding_symbol), Some(definition_symbol)) = (
        binding.as_symbol_id(symbol_mode),
        definition.as_symbol_id(symbol_mode),
    ) {
        return binding_symbol == definition_symbol;
    }
    // Subr comparison
    if let (Some(bid), Some(did)) = (binding.as_subr_id(), definition.as_subr_id()) {
        return bid == did;
    }
    // Check if binding is a symbol matching a Subr definition name
    if let Some(bname) = binding.as_symbol_name(symbol_mode)
        && let Some(id) = definition.as_subr_id()
    {
        return bname == resolve_sym(id);
    }
    eq_value_swp(binding, definition, symbol_mode == SymbolMode::Positioned)
}

fn menu_item_command(binding: &Value, symbol_mode: SymbolMode) -> Option<Value> {
    if !binding.is_cons() || !KeymapMarker::MenuItem.is_value(binding.cons_car(), symbol_mode) {
        return None;
    }
    let tail = binding.cons_cdr();
    if !tail.is_cons() {
        return None;
    }
    let after_label = tail.cons_cdr();
    if after_label.is_cons() {
        Some(after_label.cons_car())
    } else {
        None
    }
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

fn select_where_is_preferred_sequence(
    preferred_modifier: WhereIsPreferredModifier,
    sequences: &[Vec<Value>],
) -> &Vec<Value> {
    if let Some(seq) = sequences.iter().find(|seq| {
        where_is_sequence_preference(preferred_modifier, seq)
            == WhereIsSequencePreference::Preferred
    }) {
        return seq;
    }

    if preferred_modifier.is_specified() {
        for seq in sequences {
            if where_is_sequence_preference(preferred_modifier, seq)
                != WhereIsSequencePreference::Rejected
            {
                return seq;
            }
        }
    }

    &sequences[0]
}

fn where_is_prefix_starts_with_mouse_event(prefix: &[Value], symbol_mode: SymbolMode) -> bool {
    let Some(name) = prefix
        .first()
        .and_then(|event| event.as_symbol_name(symbol_mode))
    else {
        return false;
    };
    let base = event_symbol_base_for_mouse_event_filter(name);
    matches!(
        base.as_str(),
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
}

fn event_symbol_base_for_mouse_event_filter(mut name: &str) -> String {
    while let Some((prefix, rest)) = name.split_once('-') {
        if matches!(
            prefix,
            "A" | "alt"
                | "C"
                | "control"
                | "H"
                | "hyper"
                | "M"
                | "meta"
                | "S"
                | "shift"
                | "s"
                | "super"
        ) {
            name = rest;
        } else {
            break;
        }
    }

    for mouse_prefix in [
        "down-mouse-",
        "drag-mouse-",
        "double-mouse-",
        "triple-mouse-",
    ] {
        if let Some(button) = name.strip_prefix(mouse_prefix) {
            return format!("mouse-{button}");
        }
    }

    name.to_string()
}

/// Traverse all prefix keymaps reachable from `keymap` in breadth-first order,
/// matching GNU `Faccessible_keymaps` (`src/keymap.c:1948-2100`).
///
/// Breadth-first order ensures shorter key sequences (e.g. `[8 98]`, `[f1 98]`,
/// `[help 98]`) are discovered before longer menu-bar paths (e.g.
/// `[menu-bar help-menu describe list-keybindings]`).
fn collect_where_is_accessible_maps(
    obarray: &Obarray,
    keymap: &Value,
    out: &mut Vec<(Vec<Value>, Value)>,
    meta_prefix_char: Option<i64>,
    symbol_mode: SymbolMode,
) {
    const MAX_PREFIX_DEPTH: usize = 50;

    fn is_cycle_for_prefix(
        existing: &[(Vec<Value>, Value)],
        candidate_prefix: &[Value],
        candidate_map: &Value,
    ) -> bool {
        existing.iter().any(|(seen_prefix, seen_map)| {
            where_is_keymap_value_eq(seen_map, candidate_map)
                && seen_prefix.len() <= candidate_prefix.len()
                && candidate_prefix[..seen_prefix.len()] == seen_prefix[..]
        })
    }

    let mut queue: std::collections::VecDeque<(Vec<Value>, Value)> =
        std::collections::VecDeque::new();
    // Track ONLY true accessible prefix roots separately from inherited parent
    // and composed sibling maps scanned at the same prefix. Mirrors GNU
    // `accessible_keymaps_1` (`src/keymap.c:1962-1981`): a parent map scanned
    // at `[]` is NOT a prefix ancestor of `[120]`, so binding `"x"` to that
    // parent map remains reachable.
    let mut accessible_roots: Vec<(Vec<Value>, Value)> = Vec::new();
    queue.push_back((Vec::new(), *keymap));

    while let Some((map_prefix, root_map)) = queue.pop_front() {
        if is_cycle_for_prefix(&accessible_roots, &map_prefix, &root_map) {
            continue;
        }
        accessible_roots.push((map_prefix.clone(), root_map));

        // Expand `root_map` together with any composed submaps and parent
        // keymaps at the SAME prefix in order (matching GNU `map_keymap`'s
        // spine traversal at `thisseq`), then enqueue child prefix keymaps
        // for the next BFS level.
        let mut same_prefix_stack = vec![root_map];
        let mut same_prefix_seen: Vec<Value> = Vec::new();
        while let Some(current_map) = same_prefix_stack.pop() {
            if same_prefix_seen
                .iter()
                .any(|seen| where_is_keymap_value_eq(seen, &current_map))
            {
                continue;
            }
            same_prefix_seen.push(current_map);
            out.push((map_prefix.clone(), current_map));

            if map_prefix.len() < MAX_PREFIX_DEPTH {
                // GNU `Faccessible_keymaps` / `accessible_keymaps_1`
                // (`src/keymap.c:1983-2006, 2078-2082`): when the current
                // prefix ends in `meta-prefix-char`, a fixnum key folds into a
                // metized keystroke of the same length and is inserted
                // immediately after the current map (`push_front`) instead of
                // at the tail of the BFS queue.
                let last_is_meta = meta_prefix_char.is_some()
                    && map_prefix.last().copied().and_then(Value::as_fixnum) == meta_prefix_char;
                let mut bindings = Vec::new();
                list_keymap_for_each_binding(
                    &current_map,
                    Some(obarray),
                    |event, binding| bindings.push((event, binding)),
                    symbol_mode,
                );
                for (event, binding) in bindings {
                    let Some(prefix_keymap) =
                        where_is_binding_prefix_keymap(obarray, &binding, symbol_mode)
                    else {
                        continue;
                    };
                    let (is_metized, child_prefix) =
                        if last_is_meta && let Some(key_code) = event.as_fixnum() {
                            let mut metized = map_prefix.clone();
                            if let Some(last) = metized.last_mut() {
                                *last = Value::fixnum(key_code | KEY_CHAR_META);
                            }
                            (true, metized)
                        } else {
                            let mut extended = Vec::with_capacity(map_prefix.len() + 1);
                            extended.extend_from_slice(&map_prefix);
                            extended.push(event);
                            (false, extended)
                        };
                    if is_cycle_for_prefix(&accessible_roots, &map_prefix, &prefix_keymap)
                        || is_cycle_for_prefix(&accessible_roots, &child_prefix, &prefix_keymap)
                        || queue.iter().any(|(qp, qm)| {
                            where_is_keymap_value_eq(qm, &prefix_keymap)
                                && qp.len() <= child_prefix.len()
                                && child_prefix[..qp.len()] == qp[..]
                        })
                    {
                        continue;
                    }
                    if is_metized {
                        queue.push_front((child_prefix, prefix_keymap));
                    } else {
                        queue.push_back((child_prefix, prefix_keymap));
                    }
                }
            }

            // Push siblings in reverse so they pop in original left-to-right order.
            let siblings = super::keymap::list_keymap_sibling_keymaps_in_obarray(
                Some(obarray),
                &current_map,
                symbol_mode,
            );
            for sibling in siblings.into_iter().rev() {
                same_prefix_stack.push(sibling);
            }
        }
    }
}

/// Return raw reverse-lookup candidates, selecting GNU's complete lazy index
/// only for the mode in which GNU enables it (`nomenus && !noindirect`).
fn where_is_raw_sequences(
    eval: &mut Context,
    keymaps: &[Value],
    definition: Value,
    no_menu_bindings: bool,
    noindirect: bool,
    meta_prefix_char: Option<i64>,
) -> Vec<Vec<Value>> {
    let symbol_mode = eval.symbol_mode();
    if no_menu_bindings && !noindirect && eval.symbol_mode() == SymbolMode::Bare {
        ensure_where_is_reverse_index(eval, keymaps, meta_prefix_char);
        return eval
            .interactive()
            .cached_where_is_sequences(keymaps, meta_prefix_char, definition)
            .expect("where-is reverse index was just ensured");
    }

    // GNU clears the shared reverse cache when asked to use a lookup mode for
    // which the index is not semantically complete.
    eval.interactive_mut().clear_where_is_reverse_index();
    let mut sequences = Vec::new();
    for keymap in keymaps {
        collect_where_is_sequences_value(
            eval.obarray(),
            keymap,
            &definition,
            &mut sequences,
            no_menu_bindings,
            noindirect,
            meta_prefix_char,
            0,
            symbol_mode,
        );
    }
    sequences
}

fn ensure_where_is_reverse_index(
    eval: &mut Context,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
) {
    if eval
        .interactive()
        .cached_where_is_reverse_index(keymaps, meta_prefix_char)
        .is_some()
    {
        return;
    }

    let index = build_where_is_reverse_index(eval.obarray(), keymaps, meta_prefix_char);
    eval.interactive_mut().install_where_is_reverse_index(index);
}

fn where_is_indexed_command_remapping(
    eval: &mut Context,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
    command: SymId,
) -> Option<Value> {
    let symbol_mode = eval.symbol_mode();
    if symbol_mode == SymbolMode::Positioned {
        eval.interactive_mut().clear_where_is_reverse_index();
        return command_remapping_lookup_in_keymaps(
            keymaps,
            command,
            Some(eval.obarray()),
            symbol_mode,
        );
    }
    ensure_where_is_reverse_index(eval, keymaps, meta_prefix_char);
    #[cfg(test)]
    eval.interactive_mut()
        .note_where_is_reverse_index_remapping_lookup();
    eval.interactive()
        .cached_where_is_reverse_index(keymaps, meta_prefix_char)
        .expect("where-is reverse index was just ensured")
        .remapping_for(command)
}

/// Scan every accessible binding once and group its key sequences by command.
/// In contrast, calling `collect_where_is_sequences_value` for every M-x
/// candidate scans the same map graph thousands of times.
fn build_where_is_reverse_index(
    obarray: &Obarray,
    keymaps: &[Value],
    meta_prefix_char: Option<i64>,
) -> WhereIsReverseIndex {
    // Snapshot the mutation epoch BEFORE scanning so any concurrent thread's
    // `define-key` or keymap-autoload mutation during the walk invalidates the
    // resulting index rather than being stamped as already observed.
    let epoch = keymap_mutation_epoch();
    let mut sequences_by_definition: HashMap<WhereIsDefinitionKey, Vec<Vec<Value>>> =
        HashMap::new();
    let mut remapping_by_command = HashMap::new();

    for keymap in keymaps {
        let mut maps = Vec::new();
        collect_where_is_accessible_maps(
            obarray,
            keymap,
            &mut maps,
            meta_prefix_char,
            SymbolMode::Bare,
        );

        for (map_prefix, map) in maps {
            if where_is_prefix_starts_with_mouse_event(&map_prefix, SymbolMode::Bare) {
                continue;
            }

            list_keymap_for_each_binding(
                &map,
                Some(obarray),
                |event, binding| {
                    let mut sequence = map_prefix.clone();
                    sequence.push(event);
                    if let Some(command) =
                        where_is_remap_pseudo_key_command(&sequence, SymbolMode::Bare)
                            .and_then(|command| command.as_bare_symbol_id())
                    {
                        remapping_by_command.entry(command).or_insert_with(|| {
                            command_remapping_normalize_target(binding, SymbolMode::Bare)
                        });
                    }
                    let Some(definition) =
                        WhereIsDefinitionKey::from_value(get_keyelt(binding, SymbolMode::Bare))
                    else {
                        return;
                    };
                    let sequences = sequences_by_definition.entry(definition).or_default();
                    if !sequences.contains(&sequence) {
                        sequences.push(sequence);
                    }
                },
                SymbolMode::Bare,
            );
        }
    }

    let has_unloaded_autoload_member =
        keymaps_have_unloaded_autoload_member(obarray, keymaps, SymbolMode::Bare);
    let state = WhereIsKeymapState::new(
        keymaps,
        epoch,
        has_unloaded_autoload_member,
        meta_prefix_char,
    );
    WhereIsReverseIndex::from_parts(state, sequences_by_definition, remapping_by_command)
}

fn collect_where_is_sequences_value(
    obarray: &Obarray,
    keymap: &Value,
    definition: &Value,
    out: &mut Vec<Vec<Value>>,
    no_menu_bindings: bool,
    noindirect: bool,
    meta_prefix_char: Option<i64>,
    _depth: usize,
    symbol_mode: SymbolMode,
) -> bool {
    let mut maps = Vec::new();
    collect_where_is_accessible_maps(obarray, keymap, &mut maps, meta_prefix_char, symbol_mode);

    for (map_prefix, map) in maps {
        if no_menu_bindings && where_is_prefix_starts_with_mouse_event(&map_prefix, symbol_mode) {
            continue;
        }

        let mut bindings: Vec<(Value, Value)> = Vec::new();
        list_keymap_for_each_binding(
            &map,
            Some(obarray),
            |event, binding| bindings.push((event, binding)),
            symbol_mode,
        );
        for (event, binding) in bindings {
            // GNU `where_is_internal_1`: reduce the stored binding through
            // `get_keyelt` (unless NOINDIRECT), so an old-style `(STRING . DEFN)`
            // menu label or a `(menu-item NAME DEFN ...)` wrapper matches its
            // underlying command. Forward `lookup-key` already does this; the
            // reverse scan must too, or leader hints like Doom's `SPC f r`
            // (bound as `("Recent files" . recentf-open-files)`) never resolve.
            let indirection = WhereIsIndirection::from_noindirect(noindirect);
            let candidate = match indirection {
                WhereIsIndirection::Direct => binding,
                WhereIsIndirection::Resolve => get_keyelt(binding, symbol_mode),
            };
            if !binding_matches_definition(&candidate, definition, indirection, symbol_mode) {
                continue;
            }
            let mut sequence = map_prefix.clone();
            sequence.push(event);
            if !out.contains(&sequence) {
                out.push(sequence);
            }
        }
    }

    false
}

fn where_is_keymap_value_eq(a: &Value, b: &Value) -> bool {
    matches!((a.kind(), b.kind()), (ValueKind::Cons, ValueKind::Cons)) && a == b
}

fn where_is_binding_prefix_keymap(
    obarray: &Obarray,
    binding: &Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    // Mirror GNU `accessible_keymaps_1`: reduce the stored binding through
    // `get_keyelt` (stripping a `(menu-item NAME DEFN ...)` wrapper or an
    // old-style `(STRING . DEFN)` menu label), THEN resolve the result to a
    // keymap. This is what lets a string-labelled symbol prefix such as Doom's
    // evil-state leader entry `(?\s "<leader>" . doom/leader)` — whose value is
    // `("<leader>" . doom/leader)` — descend into `doom/leader`'s keymap. A bare
    // keymap, a symbol whose function cell is a keymap, and both wrapper forms
    // all collapse to the same path here.
    let reduced = get_keyelt(*binding, symbol_mode);
    if is_list_keymap(&reduced, symbol_mode) {
        return Some(reduced);
    }
    let sym_name = reduced.as_symbol_name(symbol_mode)?;
    let func = obarray.indirect_function(sym_name)?;
    if is_list_keymap(&func, symbol_mode) {
        Some(func)
    } else {
        None
    }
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
