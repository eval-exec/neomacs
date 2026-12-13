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

use std::collections::{BTreeMap, HashMap};

use neomacs_display_protocol::menu::{
    MenuAvailability, MenuCheckState, MenuIndicator, MenuItemKind, NativeMenuBarHeading,
    NativeMenuBarItem, NativeMenuBarItemKind, NativeMenuBarPane, NativeMenuBarSnapshot,
    NativeMenuBarUpdate,
};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::PopupMenuEntry;
use neovm_eval::emacs_core::eval::keyboard::NativeMenuBarEventKey;
use neovm_eval::emacs_core::eval::keymap_lookup as keymap;
use neovm_eval::emacs_core::hook_runtime::{hook_symbol_by_name, safe_run_named_hook};
use neovm_value::display_vocab::FrameParam;
use neovm_value::intern::intern;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::{Value, eq_value_swp};

use super::{MenuRoots, resolve, resolve_popup};

/// One top-level menu-bar pane collected with GNU `menu_bar_items` semantics
/// (`src/keyboard.c:8638-8853, 8896-9091`).
struct TopLevelPane {
    key_val: Value,
    key_name: String,
    event_key: NativeMenuBarEventKey,
    title: String,
    child_maps: Vec<Value>,
    direct_entry: Option<PopupMenuEntry>,
}

/// Whether the selected window's buffer on `frame_id` is modified
/// (GNU `window_buffer_changed (w)`, `src/xdisp.c:13820-13827`).
fn selected_window_buffer_modified(ctx: &Context, frame_id: u64) -> bool {
    ctx.frame_manager()
        .get(crate::window::FrameId(frame_id))
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(|window| window.buffer_id())
        .and_then(|buf_id| ctx.buffer_manager().get(buf_id))
        .is_some_and(|buffer| buffer.is_modified())
}

/// Run a menu-bar recompute or deep-fill body inside GNU's `update_menu_bar` /
/// `ns_update_menubar` dynamic environment (`src/xdisp.c:14404-14455`,
/// `src/nsmenu.m:148-210`).
///
/// Guards against recursion via `inhibit-menubar-update`, switches temporarily
/// to the frame's selected window buffer, saves match data, binds
/// `inhibit-quit`, `debug-on-next-call`, and (when
/// `overriding-local-map-menu-flag` is nil) clears overriding local maps, sets
/// `menu-updating-frame`, and runs `activate-menubar-hook` and
/// `menu-bar-update-hook` via `safe_run_named_hook`.
fn with_menu_bar_update_env<T>(
    ctx: &mut Context,
    frame_id: u64,
    body: impl FnOnce(&mut Context) -> T,
) -> Option<T> {
    if ctx
        .builtin_var_value_by_name("inhibit-menubar-update")
        .is_some_and(|v| v.is_truthy())
    {
        return None;
    }

    let target_buffer = ctx
        .frame_manager()
        .get(crate::window::FrameId(frame_id))
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(|window| window.buffer_id());
    // GNU `src/xdisp.c:14455` / `src/nsmenu.m:148`: `XSETFRAME (Vmenu_updating_frame, f)`.
    ctx.set_variable("menu-updating-frame", Value::make_frame(frame_id));

    let prev_buffer = ctx.edit.buffers.current_buffer_id();
    let saved_match_data = ctx.match_data.clone();
    let obey_overriding = ctx
        .builtin_var_value_by_name("overriding-local-map-menu-flag")
        .is_some_and(|v| v.is_truthy());

    let specpdl_count = ctx.specpdl().len();
    let _ = ctx.try_specbind(intern("inhibit-menubar-update"), Value::T);
    let _ = ctx.try_specbind(intern("inhibit-quit"), Value::T);
    let _ = ctx.try_specbind(intern("debug-on-next-call"), Value::NIL);
    if !obey_overriding {
        let _ = ctx.try_specbind(intern("overriding-terminal-local-map"), Value::NIL);
        let _ = ctx.try_specbind(intern("overriding-local-map"), Value::NIL);
    }
    if let Some(buf_id) = target_buffer {
        let _ = ctx.set_current_buffer_unrecorded(buf_id);
    }

    let activate_hook = hook_symbol_by_name(ctx, "activate-menubar-hook");
    let activate_ok = safe_run_named_hook(ctx, activate_hook, &[]).is_ok();
    let update_ok = if activate_ok {
        let update_hook = hook_symbol_by_name(ctx, "menu-bar-update-hook");
        safe_run_named_hook(ctx, update_hook, &[]).is_ok()
    } else {
        false
    };

    let result = update_ok.then(|| body(ctx));

    if let Some(prev) = prev_buffer {
        let _ = ctx.set_current_buffer_unrecorded(prev);
    }
    ctx.match_data = saved_match_data;
    ctx.unbind_to(specpdl_count);
    result
}

/// Update the macOS native menu bar on GNU `update_menu_bar`'s redisplay
/// recompute boundary (`src/xdisp.c:14398-14467`).
///
/// Returns `None` on steady-state redisplays (no hooks run, no Lisp evaluated).
/// When `(frame_id, enabled, rebuild_generation, buffer_modified)` crosses the
/// boundary:
/// - runs `activate-menubar-hook` and `menu-bar-update-hook` (F4);
/// - builds the authoritative top-level pane list with GNU `menu_bar_items`
///   semantics (`:visible`, `:filter`, `:enable`, `undefined`, and
///   `menu-bar-final-items`, keeping empty keymap panes — F1);
/// - records that pane list on `Context` so the subsequent lazy deep fill
///   fills the exact same slots by pane key without shifting.
pub fn update_shallow_snapshot_if_changed(
    ctx: &mut Context,
    frame_id: u64,
    enabled: bool,
) -> Option<NativeMenuBarSnapshot> {
    if ctx
        .builtin_var_value_by_name("inhibit-menubar-update")
        .is_some_and(|v| v.is_truthy())
    {
        return None;
    }
    let rebuild_generation = ctx.menu_bar_rebuild_generation();
    let buffer_modified = selected_window_buffer_modified(ctx, frame_id);
    if !ctx.native_menu_bar_boundary_changed(frame_id, enabled, rebuild_generation, buffer_modified)
    {
        return None;
    }
    if !enabled {
        let generation = ctx.next_native_menu_bar_generation();
        ctx.set_native_menu_bar_shallow_signature(
            frame_id,
            false,
            rebuild_generation,
            buffer_modified,
            Vec::new(),
        );
        ctx.update_native_menu_bar_dispatch(generation.get(), frame_id, None, BTreeMap::new());
        return Some(NativeMenuBarSnapshot {
            generation,
            frame_id,
            enabled: false,
            update: NativeMenuBarUpdate::Shallow(Vec::new()),
        });
    }

    let headings: Vec<(String, String)> = with_menu_bar_update_env(ctx, frame_id, |ctx| {
        let roots = MenuRoots::new();
        let active_maps = collect_active_maps_for_menu_bar(ctx, &roots);
        let top_panes = collect_top_level_panes(ctx, &active_maps, &roots);
        top_panes
            .into_iter()
            .map(|pane| (pane.key_name, pane.title))
            .collect()
    })
    .unwrap_or_default();

    let post_rebuild = ctx.menu_bar_rebuild_generation();
    let post_modified = selected_window_buffer_modified(ctx, frame_id);
    ctx.set_native_menu_bar_shallow_signature(
        frame_id,
        true,
        post_rebuild,
        post_modified,
        headings.clone(),
    );
    let generation = ctx.next_native_menu_bar_generation();
    ctx.update_native_menu_bar_dispatch(generation.get(), frame_id, None, BTreeMap::new());
    Some(NativeMenuBarSnapshot {
        generation,
        frame_id,
        enabled: true,
        update: NativeMenuBarUpdate::Shallow(
            headings
                .into_iter()
                .map(|(key, title)| NativeMenuBarHeading { key, title })
                .collect(),
        ),
    })
}

/// Service a lazy `menuNeedsUpdate:` refresh request on the Main evaluator
/// thread (`ns_update_menubar (SELECTED_FRAME (), true)` in GNU
/// `src/nsmenu.m:111-310, 374-404, 510`).
///
/// Mirrors GNU's deep `ns_update_menubar`: resolves EVERY pane in the recorded
/// shallow pane list by pane key (never dropping empty panes and never shifting
/// top-level slots) so all stale `EmacsMenu` submenus become filled together.
pub fn build_deep_snapshot(
    ctx: &mut Context,
    _requested_frame_id: u64,
    _pane_key: Option<&str>,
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
        ctx.update_native_menu_bar_dispatch(generation.get(), 0, None, BTreeMap::new());
        return NativeMenuBarSnapshot {
            generation,
            frame_id: 0,
            enabled: false,
            update: NativeMenuBarUpdate::Deep(Vec::new()),
        };
    };

    let enabled = ctx.frame_manager().get(fid).is_some_and(|frame| {
        frame
            .known_frame_parameter_int(FrameParam::MenuBarLines)
            .is_some_and(|lines| lines > 0)
    });

    if !enabled {
        let generation = ctx.next_native_menu_bar_generation();
        let rebuild_generation = ctx.menu_bar_rebuild_generation();
        let buffer_modified = selected_window_buffer_modified(ctx, fid.0);
        ctx.set_native_menu_bar_shallow_signature(
            fid.0,
            false,
            rebuild_generation,
            buffer_modified,
            Vec::new(),
        );
        ctx.update_native_menu_bar_dispatch(generation.get(), fid.0, None, BTreeMap::new());
        return NativeMenuBarSnapshot {
            generation,
            frame_id: fid.0,
            enabled: false,
            update: NativeMenuBarUpdate::Deep(Vec::new()),
        };
    }

    let recorded_headings = ctx.native_menu_bar_shallow_headings(fid.0);
    let mut panes = Vec::new();
    let mut dispatch = BTreeMap::new();

    let _ = with_menu_bar_update_env(ctx, fid.0, |ctx| {
        let roots = MenuRoots::new();
        let active_maps = collect_active_maps_for_menu_bar(ctx, &roots);
        let top_panes = collect_top_level_panes(ctx, &active_maps, &roots);
        let mut next_id: u32 = 1;

        if let Some(ref shallow_headings) = recorded_headings {
            // Structural F1 invariant: fill the exact slots published by the
            // shallow generation keyed by pane key, never re-deriving or
            // dropping empty panes.
            let mut by_key: HashMap<String, TopLevelPane> = top_panes
                .into_iter()
                .map(|pane| (pane.key_name.clone(), pane))
                .collect();
            panes.reserve(shallow_headings.len());
            for (key, title) in shallow_headings {
                let items = by_key
                    .remove(key)
                    .map(|pane| {
                        resolve_top_level_pane_items(ctx, pane, &mut next_id, &mut dispatch, &roots)
                    })
                    .unwrap_or_default();
                panes.push(NativeMenuBarPane {
                    key: key.clone(),
                    title: title.clone(),
                    items,
                });
            }
        } else {
            // Deep fill requested before any shallow snapshot on this frame
            // (e.g. `select-frame` with no intervening redisplay): use the
            // same GNU `menu_bar_items` list and never drop empty panes.
            panes.reserve(top_panes.len());
            for pane in top_panes {
                let key = pane.key_name.clone();
                let title = pane.title.clone();
                let items =
                    resolve_top_level_pane_items(ctx, pane, &mut next_id, &mut dispatch, &roots);
                panes.push(NativeMenuBarPane { key, title, items });
            }
        }
        drop(roots);
    });

    let generation = ctx.next_native_menu_bar_generation();
    let shallow_headings: Vec<(String, String)> = recorded_headings.unwrap_or_else(|| {
        panes
            .iter()
            .map(|pane| (pane.key.clone(), pane.title.clone()))
            .collect()
    });
    let rebuild_generation = ctx.menu_bar_rebuild_generation();
    let buffer_modified = selected_window_buffer_modified(ctx, fid.0);
    ctx.set_native_menu_bar_shallow_signature(
        fid.0,
        true,
        rebuild_generation,
        buffer_modified,
        shallow_headings,
    );
    // All panes in this snapshot are filled and share unique item IDs under
    // `generation`, so dispatch accepts selections from any pane at this
    // generation.
    ctx.update_native_menu_bar_dispatch(generation.get(), fid.0, None, dispatch);
    NativeMenuBarSnapshot {
        generation,
        frame_id: fid.0,
        enabled: true,
        update: NativeMenuBarUpdate::Deep(panes),
    }
}

fn collect_active_maps_for_menu_bar(ctx: &mut Context, roots: &MenuRoots) -> Vec<Value> {
    if !ctx.obarray().fboundp("current-active-maps") {
        return Vec::new();
    }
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

/// Collect the authoritative top-level menu-bar panes with GNU `menu_bar_items`
/// semantics (`src/keyboard.c:8638-8853, 8896-9091`).
///
/// Evaluates `:visible`, dynamic labels, `:filter`, and `:enable` on Main,
/// honours `undefined` removals and per-keymap deduplication, merges stacked
/// keymaps for the same key, preserves empty keymap panes, and reorders
/// `menu-bar-final-items` to the end.
fn collect_top_level_panes(
    ctx: &mut Context,
    active_maps: &[Value],
    roots: &MenuRoots,
) -> Vec<TopLevelPane> {
    let symbol_mode = ctx.symbol_mode();
    let swp = ctx.symbols_with_pos_enabled;
    let menu_bar_sym = Value::symbol("menu-bar");
    let mut panes: Vec<TopLevelPane> = Vec::new();

    // GNU `keyboard.c:8718`: walk active keymaps from lowest priority
    // (global) to highest priority (local/minor), matching `menu_bar_items`.
    for &active_map in active_maps.iter().rev() {
        let raw_menu = keymap::list_keymap_lookup_one_in_obarray(
            &active_map,
            &menu_bar_sym,
            ctx.obarray(),
            symbol_mode,
        );
        let Ok(menu_map) = keymap::get_keymap_in_runtime(ctx, &raw_menu, false, true) else {
            continue;
        };
        if !keymap::is_list_keymap(&menu_map, symbol_mode) {
            continue;
        }
        roots.keep(menu_map);

        let mut bindings: Vec<(Value, Value)> = Vec::new();
        keymap::list_keymap_for_each_binding_recursive(
            &menu_map,
            Some(ctx.obarray()),
            |key, def| {
                bindings.push((key, def));
            },
            symbol_mode,
        );
        for &(key, def) in &bindings {
            roots.keep(key);
            roots.keep(def);
        }

        let mut seen_in_map: Vec<Value> = Vec::new();
        for (key, def) in bindings {
            if def.as_symbol_name(symbol_mode) == Some("undefined") {
                panes.retain(|pane| !eq_value_swp(&pane.key_val, &key, swp));
                continue;
            }
            if seen_in_map.iter().any(|seen| eq_value_swp(seen, &key, swp)) || def.is_nil() {
                continue;
            }
            seen_in_map.push(key);

            let Ok(Some((entry, child_map))) = resolve::parse(ctx, def, 0, false, roots) else {
                continue;
            };
            // GNU `parse_menu_item(..., inmenubar = 1)` (`keyboard.c:9066-9091`):
            // ignore disabled top-level items and nil/label/separator defs.
            if !entry.enabled() {
                continue;
            }
            if child_map.is_none() && !matches!(entry.kind, MenuItemKind::Command { .. }) {
                continue;
            }
            let Some(event_key) = NativeMenuBarEventKey::from_value(key, symbol_mode) else {
                continue;
            };
            let key_name = key
                .as_symbol_name(symbol_mode)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| entry.label.clone());

            if let Some(existing) = panes
                .iter_mut()
                .find(|pane| eq_value_swp(&pane.key_val, &key, swp))
            {
                // GNU `keyboard.c:8844-8852`: when both maps bind a keymap,
                // prepend the higher-priority map; otherwise the newer binding
                // replaces the old one.
                if let Some(child_map) = child_map {
                    let rooted = roots.keep(child_map);
                    if !existing.child_maps.is_empty() {
                        existing.child_maps.insert(0, rooted);
                    } else {
                        existing.child_maps = vec![rooted];
                        existing.direct_entry = None;
                    }
                } else {
                    existing.child_maps.clear();
                    existing.direct_entry = Some(entry);
                }
            } else {
                let title = entry.label.clone();
                let (child_maps, direct_entry) = match child_map {
                    Some(map) => (vec![roots.keep(map)], None),
                    None => (Vec::new(), Some(entry)),
                };
                panes.push(TopLevelPane {
                    key_val: key,
                    key_name,
                    event_key,
                    title,
                    child_maps,
                    direct_entry,
                });
            }
        }
    }

    // GNU `keyboard.c:8732-8757`: move `menu-bar-final-items` to the end in
    // declared order.
    if let Some(mut final_items) = ctx.builtin_var_value_by_name("menu-bar-final-items") {
        while final_items.is_cons() {
            let key = final_items.cons_car();
            if let Some(index) = panes
                .iter()
                .position(|pane| eq_value_swp(&pane.key_val, &key, swp))
            {
                let pane = panes.remove(index);
                panes.push(pane);
            }
            final_items = final_items.cons_cdr();
        }
    }

    panes
}

fn resolve_top_level_pane_items(
    ctx: &mut Context,
    pane: TopLevelPane,
    next_id: &mut u32,
    dispatch: &mut BTreeMap<u32, Vec<NativeMenuBarEventKey>>,
    roots: &MenuRoots,
) -> Vec<NativeMenuBarItem> {
    let symbol_mode = ctx.symbol_mode();
    if !pane.child_maps.is_empty() {
        let menu_arg = if pane.child_maps.len() == 1 {
            pane.child_maps[0]
        } else {
            roots.keep(Value::list(pane.child_maps))
        };
        let Ok(resolved) = resolve_popup(ctx, menu_arg, false, false) else {
            return Vec::new();
        };
        let mut cursor = 0;
        return build_items_from_resolved(
            pane.event_key,
            resolved.entries(),
            resolved.events(),
            &mut cursor,
            0,
            next_id,
            dispatch,
            symbol_mode,
        );
    }
    if let Some(entry) = pane.direct_entry
        && let MenuItemKind::Command {
            availability,
            indicator,
        } = entry.kind
    {
        let id = *next_id;
        *next_id = next_id.saturating_add(1);
        dispatch.insert(id, vec![pane.event_key]);
        let check_state = match indicator {
            MenuIndicator::Toggle(s) | MenuIndicator::Radio(s) => s,
            MenuIndicator::None => MenuCheckState::Off,
        };
        return vec![NativeMenuBarItem {
            id,
            label: entry.label,
            shortcut: (!entry.shortcut.is_empty()).then_some(entry.shortcut),
            enabled: availability == MenuAvailability::Enabled,
            check_state,
            help: entry.help,
            kind: NativeMenuBarItemKind::Action,
        }];
    }
    Vec::new()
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
        table.update(g1.get(), 100, Some("test".to_owned()), entries);
        assert_eq!(
            table.lookup(g1.get(), 100, "test", 7),
            Some(
                [
                    NativeMenuBarEventKey::Symbol(intern("test")),
                    NativeMenuBarEventKey::Symbol(intern("item")),
                ]
                .as_slice()
            )
        );
        assert_eq!(
            table.lookup(g1.get(), 100, "edit", 7),
            None,
            "wrong pane must be rejected"
        );
        assert_eq!(
            table.lookup(g1.get(), 200, "test", 7),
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
        assert!(g2 > g1);
        table.update(g2.get(), 200, None, BTreeMap::new());
        assert_eq!(
            table.lookup(g1.get(), 100, "test", 7),
            None,
            "stale generation from previous frame must be rejected"
        );
    }

    #[test]
    fn shallow_signature_diff_skips_unchanged_and_invalidates_on_recompute_boundary() {
        use crate::window::DisplayFrameManagerExt;

        crate::test_utils::init_test_tracing();
        let mut ctx = Context::new(crate::test_utils::unit_runtime());
        let buf = ctx.buffer_manager_mut().create_buffer("nsmenu-recompute");
        let frame_id = ctx
            .frame_manager_mut()
            .create_frame("nsmenu-recompute", 800, 600, buf);

        // First publish succeeds; unchanged steady-state redisplay is skipped.
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_some());
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_none());

        // Crossing GNU `update_menu_bar`'s rebuild boundary (`windows_or_buffers_changed` /
        // `update_mode_lines`) invalidates even when top-level headings are identical.
        ctx.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_some());
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_none());

        // Flipping the selected window's buffer modified state (`window_buffer_changed`)
        // also crosses the boundary and marks slots stale.
        ctx.buffer_manager_mut()
            .get_mut(buf)
            .unwrap()
            .insert("dirty");
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_some());
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_none());

        // `inhibit-menubar-update` suppresses recompute without consuming the boundary.
        ctx.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::UpdateModeLines,
        );
        ctx.set_variable("inhibit-menubar-update", Value::T);
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_none());
        ctx.set_variable("inhibit-menubar-update", Value::NIL);
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, true).is_some());

        // Disabling and switching frames also trigger shallow updates.
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, false).is_some());
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0, false).is_none());
        assert!(update_shallow_snapshot_if_changed(&mut ctx, frame_id.0 + 1, true).is_some());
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
