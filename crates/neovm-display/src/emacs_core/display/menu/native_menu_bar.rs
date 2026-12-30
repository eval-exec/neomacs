//! Main-thread builder for macOS global `NSMenu` snapshots (`nsmenu.m` contract).
//!
//! GNU has two passes, in two files, with two different dynamic environments.
//! Each has one entry point here that mirrors it:
//!
//! - `update_menu_bar` (`src/xdisp.c:14398-14485`), run by redisplay at a
//!   recompute boundary: [`update_shallow_snapshot_if_changed`] publishes the
//!   top-level headings.
//! - `ns_update_menubar (f, deep_p)` (`src/nsmenu.m:110-215`), run by AppKit's
//!   `-[NSMenuDelegate menuNeedsUpdate:]`: [`build_deep_snapshot`] fills every
//!   pane.
//!
//! Both run their hooks through the safe-run seam (`safe_run_named_hook`,
//! GNU `safe_run_hooks`, `keyboard.c:1943-1978`): an erroring hook function is
//! reported and the remaining functions still run. Only a throw leaves a pass,
//! as the `Err` of its `Result`.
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
use neovm_value::display_vocab::{FrameId, FrameParam};
use neovm_value::error::Flow;
use neovm_value::intern::intern;
use neovm_value::tagged::SymbolMode;
use neovm_value::value::{Value, eq_value_swp};

use super::labels::PaneLabels;
use super::{KeymapNames, MenuSurface};
use super::{MenuRoots, resolve, resolve_popup};

/// What a heading of the menu bar opens or runs.
enum HeadingContent {
    Menu(Value),
    Command(PopupMenuEntry),
}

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

/// Whether the selected window's buffer on `frame` is modified (GNU
/// `window_buffer_changed (w)`, `src/xdisp.c:13820-13827`).
fn selected_window_buffer_modified(ctx: &Context, frame: FrameId) -> bool {
    ctx.frame_manager()
        .get(frame)
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(|window| window.buffer_id())
        .and_then(|buf_id| ctx.buffer_manager().get(buf_id))
        .is_some_and(|buffer| buffer.is_modified())
}

/// `inhibit_menubar_update` (`src/xdisp.c:14404`). The deep pass never reads
/// it (`ns_update_menubar`).
fn inhibit_menubar_update(ctx: &Context) -> bool {
    ctx.builtin_var_value_by_name("inhibit-menubar-update")
        .is_some_and(|v| v.is_truthy())
}

/// The frame a deep pass updates: GNU's `SELECTED_FRAME ()`, when it has a
/// window system (`ns_update_menubar`'s first statement, `src/nsmenu.m:140`).
fn selected_gui_frame(ctx: &Context) -> Option<FrameId> {
    ctx.frame_manager()
        .selected_frame()
        .filter(|f| f.effective_window_system().is_some())
        .map(|f| f.id)
}

/// Bind `overriding-terminal-local-map` and `overriding-local-map` to nil
/// unless `overriding-local-map-menu-flag` says to keep them (GNU
/// `src/xdisp.c:14436-14440`, `src/nsmenu.m:182-185`).
fn bind_overriding_maps_unless_flagged(ctx: &mut Context, scope: usize) -> Result<(), Flow> {
    if ctx
        .builtin_var_value_by_name("overriding-local-map-menu-flag")
        .is_some_and(|v| v.is_truthy())
    {
        return Ok(());
    }
    ctx.try_specbind_or_unwind_to(scope, intern("overriding-terminal-local-map"), Value::NIL)?;
    ctx.try_specbind_or_unwind_to(scope, intern("overriding-local-map"), Value::NIL)
}

/// Run one menu-bar pass inside a closure-scoped specbind seam.
///
/// GNU restores the match data on every exit of both passes
/// (`src/xdisp.c:14428-14483`, `src/nsmenu.m:168-264`); the bindings are
/// unwound by the explicit `unbind_to` that ends the pass. `bind` establishes
/// the pass's dynamic environment (unwinding to `scope` if a bind exits
/// nonlocally), and the body's `Result` is then handed to
/// [`Context::unbind_to_with_result`]. There is no guard and no `Drop` that
/// touches the specpdl, so no Lisp ever runs from a destructor.
fn with_menu_pass_bindings<T>(
    ctx: &mut Context,
    bind: impl FnOnce(&mut Context, usize) -> Result<(), Flow>,
    body: impl FnOnce(&mut Context) -> Result<T, Flow>,
) -> Result<T, Flow> {
    let scope = ctx.specpdl().len();
    let saved_match_data = ctx.match_data.clone();
    let result = bind(ctx, scope).and_then(|()| body(ctx));
    ctx.match_data = saved_match_data;
    let mut produced = None;
    let unbound = ctx.unbind_to_with_result(
        scope,
        result.map(|value| {
            produced = Some(value);
            Value::NIL
        }),
    );
    match unbound {
        Ok(_) => Ok(produced.expect("the menu pass value is captured before unwinding")),
        Err(flow) => Err(flow),
    }
}

/// `safe_run_hooks (Qactivate_menubar_hook); safe_run_hooks (Qmenu_bar_update_hook)`
/// (`src/xdisp.c:14447-14452`, `src/nsmenu.m:205-209`). The safe-run seam
/// reports an erroring hook function and goes on with the next; only a throw
/// is an `Err`.
fn run_menu_bar_hooks(ctx: &mut Context) -> Result<(), Flow> {
    let activate_hook = hook_symbol_by_name(ctx, "activate-menubar-hook");
    safe_run_named_hook(ctx, activate_hook, &[])?;
    let update_hook = hook_symbol_by_name(ctx, "menu-bar-update-hook");
    safe_run_named_hook(ctx, update_hook, &[]).map(|_| ())
}

/// `set_buffer_internal_1 (XBUFFER (XWINDOW (FRAME_SELECTED_WINDOW (f))->contents))`
/// (`src/xdisp.c:14432`, `src/nsmenu.m:186-187`): the selected window's buffer
/// becomes current, with no window bookkeeping.
fn switch_to_selected_window_buffer(ctx: &mut Context, frame: FrameId) {
    let target_buffer = ctx
        .frame_manager()
        .get(frame)
        .and_then(|frame| frame.find_window(frame.selected_window))
        .and_then(|window| window.buffer_id());
    if let Some(buf_id) = target_buffer {
        let _ = ctx.set_current_buffer_unrecorded(buf_id);
    }
}

/// GNU's top-level pane list (`menu_bar_items`), as `(key, title)` pairs in
/// display order, with every empty keymap pane kept.
fn collect_shallow_headings(ctx: &mut Context) -> Vec<(String, String)> {
    let roots = MenuRoots::new();
    let active_maps = collect_active_maps_for_menu_bar(ctx, &roots);
    let top_panes = collect_top_level_panes(ctx, &active_maps, &roots);
    top_panes
        .into_iter()
        .map(|pane| (pane.key_name, pane.title))
        .collect()
}

/// Update the macOS native menu bar on GNU `update_menu_bar`'s redisplay
/// recompute boundary (`src/xdisp.c:14398-14467`).
///
/// `Ok(None)` on steady-state redisplays (no hooks run, no Lisp evaluated) and
/// under `inhibit-menubar-update`, which GNU returns on before it looks at the
/// boundary (`xdisp.c:14404`): nothing is published and the crossing counts as
/// handled, because that redisplay clears its boundary anyway
/// (`xdisp.c:18141-18142`). When `(frame, enabled, rebuild_generation,
/// buffer_modified)` crosses the boundary:
/// - binds `inhibit-menubar-update`, enters the pass environment, and only then
///   names `menu-updating-frame` (`xdisp.c:14455`), as GNU orders it;
/// - builds the authoritative top-level pane list with GNU `menu_bar_items`
///   semantics (`:visible`, `:filter`, `:enable`, `undefined`, and
///   `menu-bar-final-items`, keeping empty keymap panes);
/// - records that list so the next deep pass fills the same slots by pane key.
///
/// `Err` is a hook throw. The recorded signature and the published bar are
/// then both untouched, and the crossing is still open for the next redisplay,
/// as GNU's is: a throw leaves `redisplay_internal` before it clears the
/// flags. The caller defers the throw to the evaluator's display-flow seam.
pub fn update_shallow_snapshot_if_changed(
    ctx: &mut Context,
    frame: FrameId,
    enabled: bool,
) -> Result<Option<NativeMenuBarSnapshot>, Flow> {
    let rebuild_generation = ctx.menu_bar_rebuild_generation();
    let buffer_modified = selected_window_buffer_modified(ctx, frame);
    if !ctx.native_menu_bar_boundary_changed(frame, enabled, rebuild_generation, buffer_modified) {
        return Ok(None);
    }
    // GNU is always handed a live `struct frame *`. A frame that is gone has
    // no menu bar to recompute and no frame object to name.
    if ctx.frame_manager().get(frame).is_none() {
        return Ok(None);
    }
    if inhibit_menubar_update(ctx) {
        // GNU returns under `inhibit-menubar-update` before it looks at the
        // boundary (`xdisp.c:14404`), and that redisplay still clears its own
        // boundary: `update_mode_lines = 0; windows_or_buffers_changed = 0`
        // (`xdisp.c:18141-18142`), and the window's stamps when its display is
        // marked accurate. The crossing is over without a recompute; it is not
        // retried by the next redisplay. Record it as seen under the headings
        // already published, which stay the bar's slot list.
        let published = ctx
            .native_menu_bar_shallow_headings(frame)
            .unwrap_or_default();
        ctx.set_native_menu_bar_shallow_signature(
            frame,
            enabled,
            rebuild_generation,
            buffer_modified,
            published,
        );
        return Ok(None);
    }
    if !enabled {
        let generation = ctx.next_native_menu_bar_generation();
        ctx.set_native_menu_bar_shallow_signature(
            frame,
            false,
            rebuild_generation,
            buffer_modified,
            Vec::new(),
        );
        ctx.update_native_menu_bar_dispatch(generation, frame, None, BTreeMap::new());
        return Ok(Some(NativeMenuBarSnapshot {
            generation,
            frame_id: frame,
            enabled: false,
            update: NativeMenuBarUpdate::Shallow(Vec::new()),
        }));
    }

    // GNU `src/xdisp.c:14428-14455`, in its order. The pass runs inside one
    // closure-scoped specbind seam that restores the match data on a throw;
    // the previous buffer is restored by a plain statement
    // (`xdisp.c:14482-14483`) and so, as in GNU, only when the pass completes.
    let previous_buffer = ctx.edit.buffers.current_buffer_id();
    let headings = with_menu_pass_bindings(
        ctx,
        |ctx, scope| {
            ctx.try_specbind_or_unwind_to(scope, intern("inhibit-menubar-update"), Value::T)?;
            switch_to_selected_window_buffer(ctx, frame);
            bind_overriding_maps_unless_flagged(ctx, scope)
        },
        |ctx| {
            run_menu_bar_hooks(ctx).map(|()| {
                // `XSETFRAME (Vmenu_updating_frame, f)` comes after the hooks
                // (`xdisp.c:14455`), then `menu_bar_items`.
                ctx.set_variable("menu-updating-frame", Value::make_frame(frame.0));
                collect_shallow_headings(ctx)
            })
        },
    );
    let headings = headings?;
    if let Some(prev) = previous_buffer {
        let _ = ctx.set_current_buffer_unrecorded(prev);
    }

    let post_rebuild = ctx.menu_bar_rebuild_generation();
    let post_modified = selected_window_buffer_modified(ctx, frame);
    ctx.set_native_menu_bar_shallow_signature(
        frame,
        true,
        post_rebuild,
        post_modified,
        headings.clone(),
    );
    let generation = ctx.next_native_menu_bar_generation();
    ctx.update_native_menu_bar_dispatch(generation, frame, None, BTreeMap::new());
    Ok(Some(NativeMenuBarSnapshot {
        generation,
        frame_id: frame,
        enabled: true,
        update: NativeMenuBarUpdate::Shallow(
            headings
                .into_iter()
                .map(|(key, title)| NativeMenuBarHeading { key, title })
                .collect(),
        ),
    }))
}

/// Service a lazy `menuNeedsUpdate:` refresh request on the Main evaluator
/// thread (`ns_update_menubar (SELECTED_FRAME (), true)` in GNU
/// `src/nsmenu.m:110-310, 374-404, 510`).
///
/// Mirrors GNU's deep `ns_update_menubar`: it reads no `inhibit-menubar-update`
/// and binds none; it names `menu-updating-frame` first (`nsmenu.m:148`), then
/// binds `inhibit-quit` and `debug-on-next-call`, enters the pass environment,
/// and resolves EVERY pane of the recorded shallow list by pane key (never
/// dropping empty panes and never shifting top-level slots), so all stale
/// `EmacsMenu` submenus are filled together.
///
/// `Err` is a hook throw: no snapshot exists, and the requester is left
/// without an answer.
pub fn build_deep_snapshot(
    ctx: &mut Context,
    _requested_frame: FrameId,
    _pane_key: Option<&str>,
) -> Result<NativeMenuBarSnapshot, Flow> {
    // GNU `menuNeedsUpdate:` (`src/nsmenu.m:510`) always updates
    // `SELECTED_FRAME ()` rather than a possibly stale frontend frame id (for
    // example after `select-frame` with no intervening redisplay), and
    // `ns_update_menubar` (`src/nsmenu.m:140`) returns before touching
    // anything when that frame has no external menu bar.
    let Some(frame) = selected_gui_frame(ctx) else {
        let generation = ctx.next_native_menu_bar_generation();
        ctx.update_native_menu_bar_dispatch(generation, FrameId(0), None, BTreeMap::new());
        return Ok(NativeMenuBarSnapshot {
            generation,
            frame_id: FrameId(0),
            enabled: false,
            update: NativeMenuBarUpdate::Deep(Vec::new()),
        });
    };

    let enabled = ctx.frame_manager().get(frame).is_some_and(|frame| {
        frame
            .known_frame_parameter_int(FrameParam::MenuBarLines)
            .is_some_and(|lines| lines > 0)
    });
    if !enabled {
        let generation = ctx.next_native_menu_bar_generation();
        let rebuild_generation = ctx.menu_bar_rebuild_generation();
        let buffer_modified = selected_window_buffer_modified(ctx, frame);
        ctx.set_native_menu_bar_shallow_signature(
            frame,
            false,
            rebuild_generation,
            buffer_modified,
            Vec::new(),
        );
        ctx.update_native_menu_bar_dispatch(generation, frame, None, BTreeMap::new());
        return Ok(NativeMenuBarSnapshot {
            generation,
            frame_id: frame,
            enabled: false,
            update: NativeMenuBarUpdate::Deep(Vec::new()),
        });
    }

    let recorded_headings = ctx.native_menu_bar_shallow_headings(frame);

    // GNU `src/nsmenu.m:148`: `XSETFRAME (Vmenu_updating_frame, f)` comes first.
    ctx.set_variable("menu-updating-frame", Value::make_frame(frame.0));

    // GNU `src/nsmenu.m:168-268`, in its order. As in the redisplay pass, the
    // pass runs inside one closure-scoped specbind seam that restores the
    // match data on every exit; the previous buffer is restored only when the
    // pass completes (`nsmenu.m:264`).
    let previous_buffer = ctx.edit.buffers.current_buffer_id();
    let built = with_menu_pass_bindings(
        ctx,
        |ctx, scope| {
            ctx.try_specbind_or_unwind_to(scope, intern("inhibit-quit"), Value::T)?;
            // "Don't let the debugger step into this code because it is not
            // reentrant" (`src/nsmenu.m:179-180`).
            ctx.try_specbind_or_unwind_to(scope, intern("debug-on-next-call"), Value::NIL)?;
            bind_overriding_maps_unless_flagged(ctx, scope)?;
            switch_to_selected_window_buffer(ctx, frame);
            Ok(())
        },
        |ctx| {
            run_menu_bar_hooks(ctx).and_then(|()| {
                let roots = MenuRoots::new();
                let active_maps = collect_active_maps_for_menu_bar(ctx, &roots);
                let top_panes = collect_top_level_panes(ctx, &active_maps, &roots);
                let mut next_id: u32 = 1;
                let mut dispatch = BTreeMap::new();

                let panes: Vec<NativeMenuBarPane> =
                    if let Some(ref shallow_headings) = recorded_headings {
                        // The recorded shallow list is the bar's slot list: fill the exact
                        // slots the shallow generation published, keyed by pane key.
                        let mut by_key: HashMap<String, TopLevelPane> = top_panes
                            .into_iter()
                            .map(|pane| (pane.key_name.clone(), pane))
                            .collect();
                        shallow_headings
                            .iter()
                            .map(|(key, title)| {
                                let items = by_key.remove(key).map_or_else(Vec::new, |pane| {
                                    resolve_top_level_pane_items(
                                        ctx,
                                        pane,
                                        &mut next_id,
                                        &mut dispatch,
                                        &roots,
                                    )
                                });
                                NativeMenuBarPane {
                                    key: key.clone(),
                                    title: title.clone(),
                                    items,
                                }
                            })
                            .collect()
                    } else {
                        // A deep pass before any shallow snapshot on this frame (e.g.
                        // `select-frame` with no intervening redisplay): the freshly
                        // derived list is the bar, and no empty pane is dropped.
                        top_panes
                            .into_iter()
                            .map(|pane| {
                                let key = pane.key_name.clone();
                                let title = pane.title.clone();
                                let items = resolve_top_level_pane_items(
                                    ctx,
                                    pane,
                                    &mut next_id,
                                    &mut dispatch,
                                    &roots,
                                );
                                NativeMenuBarPane { key, title, items }
                            })
                            .collect()
                    };
                Ok((panes, dispatch))
            })
        },
    );
    let (panes, dispatch) = built?;
    if let Some(prev) = previous_buffer {
        let _ = ctx.set_current_buffer_unrecorded(prev);
    }

    let generation = ctx.next_native_menu_bar_generation();
    let shallow_headings: Vec<(String, String)> = recorded_headings.unwrap_or_else(|| {
        panes
            .iter()
            .map(|pane| (pane.key.clone(), pane.title.clone()))
            .collect()
    });
    let rebuild_generation = ctx.menu_bar_rebuild_generation();
    let buffer_modified = selected_window_buffer_modified(ctx, frame);
    ctx.set_native_menu_bar_shallow_signature(
        frame,
        true,
        rebuild_generation,
        buffer_modified,
        shallow_headings,
    );
    // All panes in this snapshot are filled and share unique item IDs under
    // `generation`, so dispatch accepts selections from any pane at this
    // generation. The items are the next ones AppKit displays, so this table
    // stays displayed until the AppKit side discards it (GH #983 N2).
    ctx.publish_native_menu_bar_deep_dispatch(generation, frame, dispatch);
    Ok(NativeMenuBarSnapshot {
        generation,
        frame_id: frame,
        enabled: true,
        update: NativeMenuBarUpdate::Deep(panes),
    })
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

            let Ok(Some(parsed)) = resolve::parse(
                ctx,
                def,
                0,
                &mut PaneLabels::new(MenuSurface::Toolkit, 0),
                &mut [],
                roots,
            ) else {
                continue;
            };
            // GNU `parse_menu_item(..., inmenubar = 1)` (`keyboard.c:9066-9091`):
            // ignore disabled top-level items and nil/label/separator defs.
            let (label, content) = match parsed {
                // A heading cannot become a pane, so its name keeps the `@`.
                resolve::ParsedBinding::Pane { name, map, enabled } => {
                    if enabled == MenuAvailability::Disabled {
                        continue;
                    }
                    (format!("@{name}"), HeadingContent::Menu(map))
                }
                resolve::ParsedBinding::Item(resolve::ParsedMenuItem { entry, child }) => {
                    if !entry.enabled() {
                        continue;
                    }
                    match (child, entry.kind) {
                        (Some(map), _) => (entry.label, HeadingContent::Menu(map)),
                        (None, MenuItemKind::Command { .. }) => {
                            (entry.label.clone(), HeadingContent::Command(entry))
                        }
                        (None, _) => continue,
                    }
                }
            };
            let Some(event_key) = NativeMenuBarEventKey::from_value(key, symbol_mode) else {
                continue;
            };
            let key_name = key
                .as_symbol_name(symbol_mode)
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| label.clone());

            if let Some(existing) = panes
                .iter_mut()
                .find(|pane| eq_value_swp(&pane.key_val, &key, swp))
            {
                // GNU `keyboard.c:8844-8852`: when both maps bind a keymap,
                // prepend the higher-priority map; otherwise the newer binding
                // replaces the old one.
                match content {
                    HeadingContent::Menu(map) => {
                        existing.child_maps.insert(0, roots.keep(map));
                        existing.direct_entry = None;
                    }
                    HeadingContent::Command(entry) => {
                        existing.child_maps.clear();
                        existing.direct_entry = Some(entry);
                    }
                }
            } else {
                let (child_maps, direct_entry) = match content {
                    HeadingContent::Menu(map) => (vec![roots.keep(map)], None),
                    HeadingContent::Command(entry) => (Vec::new(), Some(entry)),
                };
                panes.push(TopLevelPane {
                    key_val: key,
                    key_name,
                    event_key,
                    title: label,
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
        let Ok(resolved) = resolve_popup(ctx, menu_arg, MenuSurface::Toolkit) else {
            return Vec::new();
        };
        let resolved = resolved.into_toolkit_rows(KeymapNames::Hidden);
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
            MenuItemKind::Separator { .. } => {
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
            MenuItemKind::Label { .. } => {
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
        let frame_100 = FrameId(100);
        let frame_200 = FrameId(200);
        let g1 = table.next_generation();
        let mut entries = BTreeMap::new();
        entries.insert(
            7,
            vec![
                NativeMenuBarEventKey::Symbol(intern("test")),
                NativeMenuBarEventKey::Symbol(intern("item")),
            ],
        );
        table.update(g1, frame_100, Some("test".to_owned()), entries);
        assert_eq!(
            table.lookup(g1, frame_100, "test", 7),
            Some(
                [
                    NativeMenuBarEventKey::Symbol(intern("test")),
                    NativeMenuBarEventKey::Symbol(intern("item")),
                ]
                .as_slice()
            )
        );
        assert_eq!(
            table.lookup(g1, frame_100, "edit", 7),
            None,
            "wrong pane must be rejected"
        );
        assert_eq!(
            table.lookup(g1, frame_200, "test", 7),
            None,
            "wrong frame must be rejected"
        );
        assert_eq!(
            table.lookup(
                neomacs_display_protocol::menu::MenuBarGeneration::ZERO,
                frame_100,
                "test",
                7
            ),
            None,
            "zero generation must be rejected"
        );

        // A recompute for frame 200 bumps the generation and replaces the
        // table: frame 100's entries are no longer the newest ones.
        let g2 = table.next_generation();
        assert!(g2 > g1);
        table.update(g2, frame_200, None, BTreeMap::new());
        assert_eq!(
            table.lookup(g1, frame_100, "test", 7),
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

        let published = |ctx: &mut Context, enabled| {
            update_shallow_snapshot_if_changed(ctx, frame_id, enabled)
                .expect("no hook throws in this test")
                .is_some()
        };

        // First publish succeeds; unchanged steady-state redisplay is skipped.
        assert!(published(&mut ctx, true));
        assert!(!published(&mut ctx, true));

        // Crossing GNU `update_menu_bar`'s rebuild boundary (`windows_or_buffers_changed` /
        // `update_mode_lines`) invalidates even when top-level headings are identical.
        ctx.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::WindowsOrBuffersChanged,
        );
        assert!(published(&mut ctx, true));
        assert!(!published(&mut ctx, true));

        // Flipping the selected window's buffer modified state (`window_buffer_changed`)
        // also crosses the boundary and marks slots stale.
        ctx.buffer_manager_mut()
            .get_mut(buf)
            .unwrap()
            .insert("dirty");
        assert!(published(&mut ctx, true));
        assert!(!published(&mut ctx, true));

        // `inhibit-menubar-update` (GH #983 r3): GNU returns before it looks
        // at the boundary (`src/xdisp.c:14404`), and that redisplay clears the
        // boundary anyway (`src/xdisp.c:18141-18142`), so the crossing is
        // over without a recompute. Only a new crossing recomputes.
        ctx.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::UpdateModeLines,
        );
        ctx.set_variable("inhibit-menubar-update", Value::T);
        assert!(!published(&mut ctx, true));
        ctx.set_variable("inhibit-menubar-update", Value::NIL);
        assert!(
            !published(&mut ctx, true),
            "an inhibited crossing is not retried by the next redisplay"
        );
        ctx.request_menu_bar_rebuild(
            neovm_eval::emacs_core::eval::MenuBarRebuildReason::UpdateModeLines,
        );
        assert!(published(&mut ctx, true));

        // Disabling and switching frames also trigger shallow updates.
        assert!(published(&mut ctx, false));
        assert!(!published(&mut ctx, false));
        let other = ctx
            .frame_manager_mut()
            .create_frame("nsmenu-other", 800, 600, buf);
        assert!(
            update_shallow_snapshot_if_changed(&mut ctx, other, true)
                .expect("no hook throws in this test")
                .is_some()
        );
        // A frame that never existed has no menu bar to publish for.
        assert!(
            update_shallow_snapshot_if_changed(&mut ctx, FrameId(frame_id.0 + 1000), true)
                .expect("no hook throws in this test")
                .is_none()
        );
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
                kind: MenuItemKind::Separator {
                    availability: MenuAvailability::Enabled,
                },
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
