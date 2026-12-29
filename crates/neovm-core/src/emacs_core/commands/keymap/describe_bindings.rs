//! `describe-buffer-bindings` (GNU keymap.c `Fdescribe_buffer_bindings`).
//!
//! It inserts text into the current buffer through `help--describe-map-tree`,
//! so it binds display behaviour and stays in the core command layer (STAGE4
//! design §5, R0). It reads evaluator state through `&mut Context`; the keymap
//! Value substrate it walks stays below, with `help--describe-vector`.

use crate::emacs_core::error::{EvalResult, Flow, LispCondition, expect_args_range, signal};
use crate::emacs_core::eval::Context;
use crate::emacs_core::intern::resolve_sym;
use crate::emacs_core::value::Value;

use super::collect_minor_mode_map_entries_in_state;

#[allow(clippy::too_many_arguments)] // mirrors the Lisp helper's positional argument contract
fn call_help_describe_map_tree(
    eval: &mut Context,
    startmap: Value,
    partial: Value,
    shadow: Value,
    prefix: Value,
    title: Value,
    nomenu: Value,
    transl: Value,
    always_title: Value,
    mention_shadow: Value,
    buffer: Value,
) -> Result<Value, Flow> {
    eval.apply(
        Value::symbol("help--describe-map-tree"),
        vec![
            startmap,
            partial,
            shadow,
            prefix,
            title,
            nomenu,
            transl,
            always_title,
            mention_shadow,
            buffer,
        ],
    )
}

pub(crate) fn builtin_describe_buffer_bindings(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_args_range("describe-buffer-bindings", &args, 1, 3)?;
    if !args[0].is_buffer() {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), args[0]],
        ));
    }
    if let Some(prefixes) = args.get(1)
        && !prefixes.is_nil()
        && !(prefixes.is_cons()
            || prefixes.is_vector()
            || prefixes.is_string()
            || prefixes.is_nil())
    {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("sequencep"), *prefixes],
        ));
    }

    let buffer = args[0];
    let prefix = args.get(1).copied().unwrap_or(Value::NIL);
    let nomenu = if args.get(2).is_some_and(|v| !v.is_nil()) {
        Value::NIL
    } else {
        Value::T
    };

    let Some(buffer_id) = buffer.as_buffer_id() else {
        return Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("bufferp"), buffer],
        ));
    };
    let Some(buf) = eval.edit.buffers.get(buffer_id) else {
        return Err(signal(
            "error",
            vec![Value::string("Selecting deleted buffer")],
        ));
    };

    let buffer_keymap = buf.local_map();
    let buffer_point = buf.point_lisp_char_pos().as_i64();
    let major_mode_name = buf
        .get_buffer_local("major-mode")
        .and_then(|value| value.as_symbol_name(symbol_mode))
        .unwrap_or("fundamental-mode")
        .to_string();

    let sections = describe_buffer_binding_sections(
        eval,
        buffer,
        buffer_id,
        buffer_keymap,
        buffer_point,
        &major_mode_name,
    )?;

    // Every keymap and shadow cons below is held in a Rust local across
    // help--describe-map-tree (arbitrary Lisp, can GC); root them, or a
    // collection mid-describe frees them and the later passes walk freed
    // keymaps. GNU's C locals survive via conservative stack scanning. The
    // scope unwinds with the specpdl on nonlocal exit.
    let root_scope = eval.save_specpdl_roots();
    for section in &sections {
        eval.push_specpdl_root(section.map);
    }

    let mut shadow = Value::NIL;
    for section in sections {
        let (partial, transl, always_title, section_shadow) = match section.kind {
            BindingSectionKind::Bindings { always_title } => (
                Value::T,
                Value::NIL,
                if always_title { Value::T } else { Value::NIL },
                shadow,
            ),
            // GNU passes nil shadow to every translation map and never adds one
            // to the accumulator: a translation is not a binding, so it neither
            // hides nor is hidden by one.
            BindingSectionKind::Translations => (Value::NIL, Value::T, Value::NIL, Value::NIL),
        };
        call_help_describe_map_tree(
            eval,
            section.map,
            partial,
            section_shadow,
            prefix,
            Value::string(section.title),
            nomenu,
            transl,
            always_title,
            Value::NIL,
            buffer,
        )?;
        if matches!(section.kind, BindingSectionKind::Bindings { .. }) {
            shadow = Value::cons(section.map, shadow);
            eval.push_specpdl_root(shadow);
        }
    }

    eval.restore_specpdl_roots(root_scope);
    Ok(Value::NIL)
}

/// How one `describe-bindings` section participates in shadowing, which is the
/// only axis on which GNU's ten-argument `help--describe-map-tree` calls actually
/// differ.
///
/// Spelling it as an enum keeps the rule in one place: every real keymap is
/// described against the maps already described (and shadows the ones after it),
/// while `key-translation-map`, `local-function-key-map` and `input-decode-map`
/// are described against nothing and shadow nothing. Passing the accumulated
/// shadow list to a translation map -- which is what this function used to do
/// with `key-translation-map` -- silently drops translations that happen to
/// collide with a binding.
#[derive(Clone, Copy)]
enum BindingSectionKind {
    /// A real keymap. GNU: PARTIAL=t, TRANSL=nil, SHADOW=the accumulator.
    Bindings {
        /// GNU's ALWAYS-TITLE: print the heading even when nothing is under it.
        /// Only the global section sets it.
        always_title: bool,
    },
    /// A translation map. GNU: PARTIAL=nil, TRANSL=t, SHADOW=nil.
    Translations,
}

struct BindingSection {
    title: String,
    map: Value,
    kind: BindingSectionKind,
}

/// The sections GNU `Fdescribe_buffer_bindings` (keymap.c) emits, in its order.
///
/// Collecting them before describing any of them keeps the order and the
/// overriding-map exclusion readable: GNU describes an overriding map INSTEAD OF
/// the `keymap` property, minor-mode and local maps, never alongside them.
fn describe_buffer_binding_sections(
    eval: &mut Context,
    buffer: Value,
    buffer_id: crate::buffer::BufferId,
    buffer_keymap: Value,
    buffer_point: i64,
    major_mode_name: &str,
) -> Result<Vec<BindingSection>, Flow> {
    let symbol_mode = eval.symbol_mode();
    let mut sections = Vec::new();
    let named_map = |name: &str| -> Option<Value> {
        eval.builtin_var_value_by_name(name)
            .filter(|map| !map.is_nil())
    };

    if let Some(key_translation_map) = named_map("key-translation-map") {
        sections.push(BindingSection {
            title: "Key translations".to_string(),
            map: key_translation_map,
            kind: BindingSectionKind::Translations,
        });
    }

    // GNU `Fdescribe_buffer_bindings` (`src/keymap.c:2900-3002`) handles the
    // two overriding maps differently:
    // - `overriding-terminal-local-map`: describes it as `Overriding Bindings`
    //   and clears `start1 = Qnil`, so the `keymap` property, minor-mode maps,
    //   and major-mode / `local-map` bindings are STILL described afterwards.
    // - `overriding-local-map` (when terminal-local is nil): describes it as
    //   `Overriding Bindings` and skips the buffer keymap/minor/major sections.
    enum OverridingMapMode {
        TerminalLocal(Value),
        BufferLocal(Value),
        None,
    }
    let overriding_mode = if let Some(map) = eval
        .kvar(
            eval.current_kboard(),
            neovm_value::forward::KeyboardVariable::OverridingTerminalLocalMap,
        )
        .filter(|map| !map.is_nil())
    {
        OverridingMapMode::TerminalLocal(map)
    } else if let Some(map) = super::KeymapBufferVariable::OverridingLocalMap
        .value_in_current_buffer(eval)
        .filter(|map| !map.is_nil())
    {
        OverridingMapMode::BufferLocal(map)
    } else {
        OverridingMapMode::None
    };

    let describe_buffer_maps = match overriding_mode {
        OverridingMapMode::TerminalLocal(overriding) => {
            sections.push(BindingSection {
                title: "\u{c}\nOverriding Bindings".to_string(),
                map: overriding,
                kind: BindingSectionKind::Bindings {
                    always_title: false,
                },
            });
            true
        }
        OverridingMapMode::BufferLocal(overriding) => {
            sections.push(BindingSection {
                title: "\u{c}\nOverriding Bindings".to_string(),
                map: overriding,
                kind: BindingSectionKind::Bindings {
                    always_title: false,
                },
            });
            false
        }
        OverridingMapMode::None => true,
    };

    if describe_buffer_maps {
        let keymap_property = super::local_map_property_at_buffer_point(
            eval.variables(),
            &eval.edit.buffers,
            buffer,
            buffer_point,
            super::LocalMapProperty::Keymap,
            buffer_keymap,
            symbol_mode,
        )?;
        if !keymap_property.is_nil() {
            sections.push(BindingSection {
                title: "\u{c}\n`keymap' Property Bindings".to_string(),
                map: keymap_property,
                kind: BindingSectionKind::Bindings {
                    always_title: false,
                },
            });
        }

        for (mode, keymap) in collect_minor_mode_map_entries_in_state(
            eval.variables(),
            &[],
            &eval.edit.buffers,
            Some(buffer_id),
            symbol_mode,
        ) {
            sections.push(BindingSection {
                title: format!("\u{c}\n`{}' Minor Mode Bindings", resolve_sym(mode)),
                map: keymap,
                kind: BindingSectionKind::Bindings {
                    always_title: false,
                },
            });
        }

        let local_map = super::local_map_property_at_buffer_point(
            eval.variables(),
            &eval.edit.buffers,
            buffer,
            buffer_point,
            super::LocalMapProperty::LocalMap,
            buffer_keymap,
            symbol_mode,
        )?;
        if !local_map.is_nil() {
            // A `local-map' property REPLACES the buffer's own keymap, so the
            // heading names the property rather than the major mode.
            let title = if local_map == buffer_keymap {
                format!("\u{c}\n`{major_mode_name}' Major Mode Bindings")
            } else {
                "\u{c}\n`local-map' Property Bindings".to_string()
            };
            sections.push(BindingSection {
                title,
                map: local_map,
                kind: BindingSectionKind::Bindings {
                    always_title: false,
                },
            });
        }
    }

    sections.push(BindingSection {
        title: "\u{c}\nGlobal Bindings".to_string(),
        map: eval.current_global_map(),
        kind: BindingSectionKind::Bindings { always_title: true },
    });

    if let Some(function_key_map) = named_map("local-function-key-map") {
        sections.push(BindingSection {
            title: "\u{c}\nFunction key map translations".to_string(),
            map: function_key_map,
            kind: BindingSectionKind::Translations,
        });
    }

    if let Some(input_decode_map) = named_map("input-decode-map") {
        sections.push(BindingSection {
            title: "\u{c}\nInput decoding map translations".to_string(),
            map: input_decode_map,
            kind: BindingSectionKind::Translations,
        });
    }

    Ok(sections)
}
