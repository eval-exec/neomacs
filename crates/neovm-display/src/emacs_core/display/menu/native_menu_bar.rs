//! Main-thread builder for macOS global `NSMenu` snapshots (`nsmenu.m` contract).
//!
//! Mirrors GNU Emacs 31.1 `src/nsmenu.m:111-310` (`ns_update_menubar`):
//! - Shallow updates publish top-level headings from `menu_bar_top_level_items`
//!   (respecting `menu-bar-final-items`) and clear stale leaf dispatch entries
//!   when the active frame, enablement, or heading list changes.
//! - Deep updates (triggered lazily by AppKit `-[NSMenuDelegate menuNeedsUpdate:]`)
//!   bind `menu-updating-frame`, `inhibit-quit`, `debug-on-next-call`, and
//!   (when `overriding-local-map-menu-flag` is nil) clear overriding local maps,
//!   save match data and current buffer, run `activate-menubar-hook` and
//!   `menu-bar-update-hook`, and resolve each pane's submenu tree through
//!   [`super::resolve_popup`].
//!
//! All Lisp evaluation stays strictly on the Main evaluator thread.

use std::collections::BTreeMap;

use neomacs_display_protocol::menu::{
    MenuAvailability, MenuCheckState, MenuIndicator, MenuItemKind, NativeMenuBarItem,
    NativeMenuBarItemKind, NativeMenuBarPane, NativeMenuBarSnapshot,
};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::PopupMenuEntry;
use neovm_eval::emacs_core::eval::keyboard::NativeMenuBarEventKey;
use neovm_eval::emacs_core::eval::keymap_lookup as keymap;
use neovm_eval::emacs_core::hook_runtime::{hook_symbol_by_name, safe_run_named_hook};
use neovm_value::display_vocab::FrameParam;
use neovm_value::intern::intern;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::Value;

use super::{MenuRoots, resolve, resolve_popup};

/// Build a shallow snapshot for `frame_id` from pre-collected `(key, title)`
/// top-level headings if `(frame_id, enabled, headings)` changed since the
/// last published snapshot. Returns `None` when unchanged so steady-state
/// redisplays neither spam AppKit nor wipe a live deep dispatch table.
pub fn build_shallow_snapshot_if_changed(
    ctx: &mut Context,
    frame_id: u64,
    enabled: bool,
    headings: &[(String, String)],
) -> Option<NativeMenuBarSnapshot> {
    let effective_headings: &[(String, String)] = if enabled { headings } else { &[] };
    if !ctx.record_native_menu_bar_shallow_if_changed(frame_id, enabled, effective_headings) {
        return None;
    }
    Some(build_shallow_snapshot(
        ctx,
        frame_id,
        enabled,
        effective_headings,
    ))
}

/// Build a shallow snapshot for `frame_id` from pre-collected `(key, title)`
/// top-level headings, bumping the dispatch generation and clearing any
/// previous frame's leaf entries so stale selections are rejected.
pub fn build_shallow_snapshot(
    ctx: &mut Context,
    frame_id: u64,
    enabled: bool,
    headings: &[(String, String)],
) -> NativeMenuBarSnapshot {
    let generation = ctx.next_native_menu_bar_generation();
    ctx.update_native_menu_bar_dispatch(generation, frame_id, None, BTreeMap::new());
    let panes = if enabled {
        headings
            .iter()
            .map(|(key, title)| NativeMenuBarPane {
                key: key.clone(),
                title: title.clone(),
                items: None,
            })
            .collect()
    } else {
        Vec::new()
    };
    NativeMenuBarSnapshot {
        generation,
        frame_id,
        enabled,
        panes,
    }
}

/// Service a lazy `menuNeedsUpdate:` refresh request on the Main evaluator
/// thread (`ns_update_menubar (SELECTED_FRAME (), true)` in GNU
/// `src/nsmenu.m:111-310, 510`).
pub fn build_deep_snapshot(
    ctx: &mut Context,
    _requested_frame_id: u64,
    pane_key: Option<&str>,
) -> NativeMenuBarSnapshot {
    // GNU `menuNeedsUpdate:` (`src/nsmenu.m:510`) always updates
    // `SELECTED_FRAME ()` rather than a potentially stale frontend frame id
    // (for example after `select-frame` with no intervening redisplay), and
    // `ns_update_menubar` (`src/nsmenu.m:140`) returns early when the selected
    // frame has no external menu bar.
    let target_frame = ctx
        .frame_manager()
        .selected_frame()
        .filter(|f| f.effective_window_system().is_some())
        .map(|f| f.id);

    let Some(fid) = target_frame else {
        let generation = ctx.next_native_menu_bar_generation();
        ctx.update_native_menu_bar_dispatch(generation, 0, None, BTreeMap::new());
        return NativeMenuBarSnapshot {
            generation,
            frame_id: 0,
            enabled: false,
            panes: Vec::new(),
        };
    };

    let (enabled, target_buffer) = match ctx.frame_manager().get(fid) {
        Some(frame) => {
            let enabled = frame
                .known_frame_parameter_int(FrameParam::MenuBarLines)
                .is_some_and(|lines| lines > 0);
            let buf = frame
                .find_window(frame.selected_window)
                .and_then(|w| w.buffer_id());
            (enabled, buf)
        }
        None => (false, None),
    };

    if !enabled {
        let generation = ctx.next_native_menu_bar_generation();
        ctx.set_native_menu_bar_shallow_signature(fid.0, false, Vec::new());
        ctx.update_native_menu_bar_dispatch(generation, fid.0, None, BTreeMap::new());
        return NativeMenuBarSnapshot {
            generation,
            frame_id: fid.0,
            enabled: false,
            panes: Vec::new(),
        };
    }

    // GNU `src/nsmenu.m:148`: `XSETFRAME (Vmenu_updating_frame, f)` sets
    // `menu-updating-frame` without restoring it on exit.
    ctx.set_variable("menu-updating-frame", Value::make_frame(fid.0));

    let prev_buffer = ctx.edit.buffers.current_buffer_id();
    let saved_match_data = ctx.match_data.clone();
    let obey_overriding = ctx
        .builtin_var_value_by_name("overriding-local-map-menu-flag")
        .is_some_and(|v| v.is_truthy());

    // GNU `src/nsmenu.m:183-193`: specbind `inhibit-quit`,
    // `debug-on-next-call`, and overriding maps, unwinding via `unbind_to`.
    let specpdl_count = ctx.specpdl().len();
    let _ = ctx.try_specbind(intern("inhibit-quit"), Value::T);
    let _ = ctx.try_specbind(intern("debug-on-next-call"), Value::NIL);
    if !obey_overriding {
        let _ = ctx.try_specbind(intern("overriding-terminal-local-map"), Value::NIL);
        let _ = ctx.try_specbind(intern("overriding-local-map"), Value::NIL);
    }
    if let Some(buf_id) = target_buffer {
        let _ = ctx.set_current_buffer_unrecorded(buf_id);
    }

    // GNU `src/nsmenu.m:205, 209`: `safe_run_hooks` catches hook errors and
    // reports them without aborting menu construction. If a hook exits via a
    // non-error throw, still unwind specpdl, buffer, and match data cleanly.
    let activate_hook = hook_symbol_by_name(ctx, "activate-menubar-hook");
    let activate_ok = safe_run_named_hook(ctx, activate_hook, &[]).is_ok();
    let update_ok = if activate_ok {
        let update_hook = hook_symbol_by_name(ctx, "menu-bar-update-hook");
        safe_run_named_hook(ctx, update_hook, &[]).is_ok()
    } else {
        false
    };

    let mut panes = Vec::new();
    let mut dispatch = BTreeMap::new();
    let mut resolved_pane_key: Option<String> = None;

    if update_ok {
        let roots = MenuRoots::new();
        let top_items = neovm_eval::emacs_core::eval::lifecycle::menu_bar_top_level_items(ctx);
        let active_maps = collect_active_maps_for_menu_bar(ctx, &roots);

        panes.reserve(top_items.len());
        let mut next_id: u32 = 1;
        let symbol_mode = ctx.symbol_mode();

        for (pane_key_val, title) in top_items {
            roots.keep(pane_key_val);
            let Some(pane_event_key) = NativeMenuBarEventKey::from_value(pane_key_val, symbol_mode)
            else {
                continue;
            };
            let pane_key_name = pane_key_val
                .as_symbol_name(symbol_mode)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| title.clone());
            let should_resolve = pane_key.is_none_or(|wanted| wanted == pane_key_name);
            if !should_resolve {
                panes.push(NativeMenuBarPane {
                    key: pane_key_name,
                    title,
                    items: None,
                });
                continue;
            }
            let (items, direct_command) = resolve_pane_items(
                ctx,
                &active_maps,
                pane_key_val,
                pane_event_key,
                &mut next_id,
                &mut dispatch,
                &roots,
            );
            if items.is_empty() && direct_command.is_none() {
                // Skip invisible top-level panes (e.g. `:visible nil`).
                continue;
            }
            if pane_key.is_some() {
                resolved_pane_key = Some(pane_key_name.clone());
            }
            let pane_items = if let Some(cmd_item) = direct_command {
                vec![cmd_item]
            } else {
                items
            };
            panes.push(NativeMenuBarPane {
                key: pane_key_name,
                title,
                items: Some(pane_items),
            });
        }

        drop(roots);
    }

    // Always restore buffer, match data, and specpdl bindings.
    if let Some(prev) = prev_buffer {
        let _ = ctx.set_current_buffer_unrecorded(prev);
    }
    ctx.match_data = saved_match_data;
    ctx.unbind_to(specpdl_count);

    let generation = ctx.next_native_menu_bar_generation();
    let shallow_headings: Vec<(String, String)> = panes
        .iter()
        .map(|pane| (pane.key.clone(), pane.title.clone()))
        .collect();
    ctx.set_native_menu_bar_shallow_signature(fid.0, true, shallow_headings);
    ctx.update_native_menu_bar_dispatch(generation, fid.0, resolved_pane_key, dispatch);
    NativeMenuBarSnapshot {
        generation,
        frame_id: fid.0,
        enabled: true,
        panes,
    }
}

fn collect_active_maps_for_menu_bar(ctx: &mut Context, roots: &MenuRoots) -> Vec<Value> {
    let mut maps = Vec::new();
    let raw = ctx
        .safe_funcall(Value::symbol("current-active-maps"), vec![])
        .unwrap_or(Value::NIL);
    roots.keep(raw);
    let mut rest = raw;
    while rest.is_cons() {
        let map = rest.cons_car();
        if !map.is_nil() {
            maps.push(roots.keep(map));
        }
        rest = rest.cons_cdr();
    }
    maps
}

fn resolve_pane_items(
    ctx: &mut Context,
    active_maps: &[Value],
    pane_key_val: Value,
    pane_event_key: NativeMenuBarEventKey,
    next_id: &mut u32,
    dispatch: &mut BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    roots: &MenuRoots,
) -> (Vec<NativeMenuBarItem>, Option<NativeMenuBarItem>) {
    let symbol_mode = ctx.symbol_mode();
    let menu_bar_sym = Value::symbol("menu-bar");
    let mut child_maps = Vec::new();
    let mut direct_command = None;

    for &active_map in active_maps {
        let raw_menu = keymap::list_keymap_lookup_one_in_obarray(
            &active_map,
            &menu_bar_sym,
            ctx.obarray(),
            symbol_mode,
        );
        let Ok(menu_map) = keymap::get_keymap_in_runtime(ctx, &raw_menu, false, false) else {
            continue;
        };
        if !keymap::is_list_keymap(&menu_map, symbol_mode) {
            continue;
        }
        roots.keep(menu_map);
        let raw_def = keymap::list_keymap_lookup_one_unresolved_in_obarray(
            &menu_map,
            &pane_key_val,
            ctx.obarray(),
            symbol_mode,
        );
        if raw_def.is_nil() {
            continue;
        }
        roots.keep(raw_def);
        match resolve::parse(ctx, raw_def, 0, false, roots) {
            Ok(Some((entry, Some(child_map)))) => {
                if entry.enabled() {
                    child_maps.push(roots.keep(child_map));
                }
            }
            Ok(Some((entry, None))) if child_maps.is_empty() && direct_command.is_none() => {
                if let MenuItemKind::Command {
                    availability,
                    indicator,
                } = entry.kind
                {
                    let id = *next_id;
                    *next_id = next_id.saturating_add(1);
                    dispatch.insert(id, vec![pane_event_key]);
                    let check_state = match indicator {
                        MenuIndicator::Toggle(s) | MenuIndicator::Radio(s) => s,
                        MenuIndicator::None => MenuCheckState::Off,
                    };
                    direct_command = Some(NativeMenuBarItem {
                        id,
                        label: entry.label,
                        shortcut: (!entry.shortcut.is_empty()).then_some(entry.shortcut),
                        enabled: availability == MenuAvailability::Enabled,
                        check_state,
                        help: entry.help,
                        kind: NativeMenuBarItemKind::Action,
                    });
                }
            }
            Ok(None) | Ok(Some(_)) | Err(_) => {}
        }
    }

    if child_maps.is_empty() {
        return (Vec::new(), direct_command);
    }

    let menu_arg = if child_maps.len() == 1 {
        child_maps[0]
    } else {
        roots.keep(Value::list(child_maps))
    };
    let Ok(resolved) = resolve_popup(ctx, menu_arg, false, false) else {
        return (Vec::new(), None);
    };
    let mut cursor = 0;
    let items = build_items_from_resolved(
        pane_event_key,
        resolved.entries(),
        resolved.events(),
        &mut cursor,
        0,
        next_id,
        dispatch,
        symbol_mode,
    );
    (items, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_items_from_resolved(
    pane_key: NativeMenuBarEventKey,
    entries: &[PopupMenuEntry],
    events: &[Value],
    cursor: &mut usize,
    expected_depth: u32,
    next_id: &mut u32,
    dispatch: &mut BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    symbol_mode: SymbolMode,
) -> Vec<NativeMenuBarItem> {
    let mut out = Vec::new();
    while *cursor < entries.len() {
        let entry = &entries[*cursor];
        if entry.depth < expected_depth {
            break;
        }
        if entry.depth > expected_depth {
            *cursor += 1;
            continue;
        }
        let idx = *cursor;
        *cursor += 1;
        match entry.kind {
            MenuItemKind::Separator => {
                out.push(NativeMenuBarItem {
                    id: 0,
                    label: String::new(),
                    shortcut: None,
                    enabled: false,
                    check_state: MenuCheckState::Off,
                    help: None,
                    kind: NativeMenuBarItemKind::Separator,
                });
            }
            MenuItemKind::Label => {
                out.push(NativeMenuBarItem {
                    id: 0,
                    label: entry.label.clone(),
                    shortcut: None,
                    enabled: false,
                    check_state: MenuCheckState::Off,
                    help: entry.help.clone(),
                    kind: NativeMenuBarItemKind::Action,
                });
            }
            MenuItemKind::Submenu { availability } => {
                let children = build_items_from_resolved(
                    pane_key,
                    entries,
                    events,
                    cursor,
                    expected_depth + 1,
                    next_id,
                    dispatch,
                    symbol_mode,
                );
                out.push(NativeMenuBarItem {
                    id: 0,
                    label: entry.label.clone(),
                    shortcut: None,
                    enabled: availability == MenuAvailability::Enabled,
                    check_state: MenuCheckState::Off,
                    help: entry.help.clone(),
                    kind: NativeMenuBarItemKind::Submenu(children),
                });
            }
            MenuItemKind::Command {
                availability,
                indicator,
            } => {
                let check_state = match indicator {
                    MenuIndicator::Toggle(state) | MenuIndicator::Radio(state) => state,
                    MenuIndicator::None => MenuCheckState::Off,
                };
                let id = *next_id;
                *next_id = next_id.saturating_add(1);
                if let Some(ev_list) = events.get(idx).copied() {
                    let mut path = vec![pane_key];
                    let mut rest = ev_list;
                    let mut valid = true;
                    while rest.is_cons() {
                        if let Some(k) =
                            NativeMenuBarEventKey::from_value(rest.cons_car(), symbol_mode)
                        {
                            path.push(k);
                        } else {
                            valid = false;
                            break;
                        }
                        rest = rest.cons_cdr();
                    }
                    if valid && path.len() > 1 {
                        dispatch.insert(id, path);
                    }
                }
                let shortcut = if entry.shortcut.is_empty() {
                    None
                } else {
                    Some(entry.shortcut.clone())
                };
                out.push(NativeMenuBarItem {
                    id,
                    label: entry.label.clone(),
                    shortcut,
                    enabled: availability == MenuAvailability::Enabled,
                    check_state,
                    help: entry.help.clone(),
                    kind: NativeMenuBarItemKind::Action,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_eval::emacs_core::eval::keyboard::NativeMenuBarDispatchTable;
    use neovm_value::intern::intern;

    #[test]
    fn dispatch_table_rejects_stale_generations_and_wrong_frames() {
        let mut table = NativeMenuBarDispatchTable::default();
        let g1 = table.next_generation();
        let mut entries = BTreeMap::new();
        entries.insert(
            7,
            vec![
                NativeMenuBarEventKey::Symbol(intern("test")),
                NativeMenuBarEventKey::Symbol(intern("item")),
            ],
        );
        table.update(g1, 100, Some("test".to_owned()), entries);
        assert_eq!(
            table.lookup(g1, 100, "test", 7),
            Some(
                [
                    NativeMenuBarEventKey::Symbol(intern("test")),
                    NativeMenuBarEventKey::Symbol(intern("item")),
                ]
                .as_slice()
            )
        );
        assert_eq!(
            table.lookup(g1, 100, "edit", 7),
            None,
            "wrong pane must be rejected"
        );
        assert_eq!(
            table.lookup(g1, 200, "test", 7),
            None,
            "wrong frame must be rejected"
        );
        assert_eq!(
            table.lookup(0, 100, "test", 7),
            None,
            "zero generation must be rejected"
        );

        // Switching focus to frame 200 bumps generation and clears frame 100's entries.
        let g2 = table.next_generation();
        table.update(g2, 200, None, BTreeMap::new());
        assert_eq!(
            table.lookup(g1, 100, "test", 7),
            None,
            "stale generation from previous frame must be rejected"
        );
    }

    #[test]
    fn shallow_signature_diff_skips_unchanged_and_invalidates_on_frame_or_mode_change() {
        let mut table = NativeMenuBarDispatchTable::default();
        let headings = vec![
            ("file".to_owned(), "File".to_owned()),
            ("help-menu".to_owned(), "Help".to_owned()),
        ];
        assert!(table.record_shallow_if_changed(100, true, &headings));
        assert!(!table.record_shallow_if_changed(100, true, &headings));
        assert!(table.record_shallow_if_changed(100, false, &[]));
        assert!(!table.record_shallow_if_changed(100, false, &[]));
        assert!(table.record_shallow_if_changed(200, true, &headings));
    }

    #[test]
    fn build_items_from_resolved_preserves_nested_submenus_toggles_and_paths() {
        crate::test_utils::init_test_tracing();
        let _ctx = Context::new(crate::test_utils::unit_runtime());
        let pane_key = NativeMenuBarEventKey::Symbol(intern("test"));
        let entries = vec![
            PopupMenuEntry {
                kind: MenuItemKind::Command {
                    availability: MenuAvailability::Enabled,
                    indicator: MenuIndicator::Toggle(MenuCheckState::On),
                },
                help: Some("Toggle help".to_owned()),
                label: "Toggle Me".to_owned(),
                shortcut: "C-c t".to_owned(),
                depth: 0,
            },
            PopupMenuEntry {
                kind: MenuItemKind::Separator,
                help: None,
                label: String::new(),
                shortcut: String::new(),
                depth: 0,
            },
            PopupMenuEntry {
                kind: MenuItemKind::Submenu {
                    availability: MenuAvailability::Enabled,
                },
                help: None,
                label: "Submenu".to_owned(),
                shortcut: String::new(),
                depth: 0,
            },
            PopupMenuEntry {
                kind: MenuItemKind::Command {
                    availability: MenuAvailability::Disabled,
                    indicator: MenuIndicator::None,
                },
                help: None,
                label: "Leaf Item".to_owned(),
                shortcut: String::new(),
                depth: 1,
            },
        ];
        let events = vec![
            Value::list(vec![Value::symbol("toggle-item")]),
            Value::NIL,
            Value::list(vec![Value::symbol("sub")]),
            Value::list(vec![Value::symbol("sub"), Value::symbol("leaf")]),
        ];
        let mut cursor = 0;
        let mut next_id = 1;
        let mut dispatch = BTreeMap::new();
        let built = build_items_from_resolved(
            pane_key,
            &entries,
            &events,
            &mut cursor,
            0,
            &mut next_id,
            &mut dispatch,
            SymbolMode::Bare,
        );
        assert_eq!(built.len(), 3);
        assert_eq!(built[0].id, 1);
        assert!(built[0].enabled);
        assert_eq!(built[0].check_state, MenuCheckState::On);
        assert_eq!(built[0].shortcut.as_deref(), Some("C-c t"));
        assert_eq!(built[1].kind, NativeMenuBarItemKind::Separator);
        let NativeMenuBarItemKind::Submenu(children) = &built[2].kind else {
            panic!("expected submenu");
        };
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, 2);
        assert!(!children[0].enabled);
        assert_eq!(
            dispatch.get(&1),
            Some(&vec![
                NativeMenuBarEventKey::Symbol(intern("test")),
                NativeMenuBarEventKey::Symbol(intern("toggle-item")),
            ])
        );
        assert_eq!(
            dispatch.get(&2),
            Some(&vec![
                NativeMenuBarEventKey::Symbol(intern("test")),
                NativeMenuBarEventKey::Symbol(intern("sub")),
                NativeMenuBarEventKey::Symbol(intern("leaf")),
            ])
        );
    }
}
