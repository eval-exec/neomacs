//! GUI menu-bar and tool-bar item collection.
//!
//! Mirrors the existing TTY menu-bar walk, but produces GUI overlay
//! payloads for the render thread from the active Lisp keymaps.

use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use neomacs_display_protocol::frame_chrome::{
    BandRect, ChromeAction, CompactBarContent, MenuBarContent, MenuHeadingText,
    PositionedChromeItem, PositionedMenuHeading, ResolvedMenuLabel, ToolBarContent,
};
use neomacs_display_protocol::types::Color;
use neomacs_display_protocol::{
    MenuBarItem, ToolBarImageSource, ToolBarItem, ToolBarItemType, ToolBarKeyKind,
};
use neovm_core::emacs_core::image::{ImageSpecKey, ImageType};
use neovm_core::emacs_core::intern::intern;
use neovm_core::emacs_core::keymap::{
    KeymapMarker, MenuButtonKind, MenuItemProperty, list_keymap_for_each_binding,
};
use neovm_core::emacs_core::{Context, Value};
#[cfg(test)]
use neovm_core::window::DisplayFrameManagerExt;
use neovm_core::window::FrameId;
use strum::{EnumString, IntoStaticStr};

use crate::tty_menu_bar::{MenuBarCacheKey, collect_tty_menu_bar_items};
use neovm_core::display_evaluation::DisplayEvaluationContextExt;
use neovm_core::emacs_core::keymap::MenuButtonKindExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
enum ToolBarIconTheme {
    Gnu,
    Neomacs,
    VscodeLike,
    JetbrainsLike,
    AtomLike,
    Material,
}

impl ToolBarIconTheme {
    fn directory(self) -> Option<&'static str> {
        match self {
            Self::Gnu => None,
            theme => Some(theme.into()),
        }
    }
}

pub fn compact_bar_mode_enabled(eval: &Context) -> bool {
    // Neo-only option: the visible read still honours a `let` around the
    // display pass, which a default-only read silently ignores.
    crate::neovm_bridge::visible_value_by_name(eval, "compact-bar-mode")
        .unwrap_or(Value::NIL)
        .is_truthy()
}

pub fn collect_gui_menu_bar_items(eval: &Context) -> Vec<MenuBarItem> {
    collect_tty_menu_bar_items(eval)
        .into_iter()
        .enumerate()
        .map(|(index, item)| MenuBarItem {
            index: index as u32,
            label: item.label,
            key: item.key,
        })
        .collect()
}

/// The World's retained tool-bar and menu-bar items (GNU `f->tool_bar_items`,
/// `menu_bar_items_vector`). One instance lives on the World's presentation
/// `LayoutEngine` and is shared by every collector: the layout pass
/// (`update_tool_bar`/`update_menu_bar`) and the GUI publish path, so an item
/// collected by either is retained for the other until GNU's rebuild predicate
/// crosses. Keys use World and frame identity (`Context::world_identity`).
/// Out-of-pass callers borrow it through `RedisplayRuntime::with_bar_item_caches`.
#[derive(Default)]
pub struct BarItemCaches {
    tool: ToolBarItemsCacheStore,
    menu: crate::tty_menu_bar::MenuBarItemsCacheStore,
}

impl BarItemCaches {
    /// GNU `update_menu_bar` for `frame_id`: the retained items unless the
    /// rebuild predicate crossed.
    pub fn gui_menu_bar_items_for_frame(
        &mut self,
        eval: &Context,
        frame_id: FrameId,
    ) -> Vec<MenuBarItem> {
        collect_gui_menu_bar_items_for_frame_cached(eval, frame_id, &mut self.menu)
    }

    /// GNU `update_tool_bar` for `frame_id`: the retained items unless the
    /// rebuild predicate crossed or the selected window is chrome-dirty.
    pub fn gui_tool_bar_items_for_frame(
        &mut self,
        eval: &mut Context,
        frame_id: FrameId,
    ) -> Vec<ToolBarItem> {
        collect_gui_tool_bar_items_for_frame_cached(eval, frame_id, &mut self.tool)
    }

    /// The TTY menu bar for `frame_id`, retained like the GUI menu bar.
    pub fn tty_menu_bar_items_for_frame(
        &mut self,
        eval: &Context,
        frame_id: FrameId,
    ) -> Vec<crate::tty_menu_bar::TtyMenuBarItem> {
        crate::tty_menu_bar::collect_tty_menu_bar_items_for_frame_cached(
            eval,
            frame_id,
            &mut self.menu,
        )
    }
}

/// Cache-taking form for the presentation engine's World-owned store.
pub(crate) fn collect_gui_menu_bar_items_for_frame_cached(
    eval: &Context,
    frame_id: FrameId,
    cache: &mut crate::tty_menu_bar::MenuBarItemsCacheStore,
) -> Vec<MenuBarItem> {
    crate::tty_menu_bar::collect_tty_menu_bar_items_for_frame_cached(eval, frame_id, cache)
        .into_iter()
        .enumerate()
        .map(|(index, item)| MenuBarItem {
            index: index as u32,
            label: item.label,
            key: item.key,
        })
        .collect()
}

pub fn collect_gui_tool_bar_items(eval: &mut Context) -> Vec<ToolBarItem> {
    let raw_map = current_tool_bar_map(eval);
    let Some(keymap) = current_tool_bar_keymap(eval, &raw_map) else {
        return Vec::new();
    };

    let mut items = Vec::new();
    // `eval` is borrowed mutably inside the closure, so the obarray cannot also
    // be borrowed across it; a tool-bar keymap is built by `define-key` and never
    // has a symbol spine tail for `get_keymap` to resolve.
    let symbol_mode = eval.symbol_mode();
    list_keymap_for_each_binding(
        &keymap,
        None,
        |key, def| {
            let (key_name, key_kind, label_key_name) = if let Some(sym) = key.as_bare_symbol_name()
            {
                (sym.to_owned(), ToolBarKeyKind::Symbol, sym.to_owned())
            } else if let Some(n) = key.as_fixnum() {
                (
                    format!("fixnum-{n}"),
                    ToolBarKeyKind::Fixnum(n),
                    String::new(),
                )
            } else {
                (key_symbol_name(&key), ToolBarKeyKind::Symbol, String::new())
            };
            let def = normalize_binding_def(&def);
            let Some(item) = parse_tool_bar_item_with_key(
                eval,
                &key_name,
                key_kind,
                &label_key_name,
                &def,
                items.len() as u32,
            ) else {
                return;
            };
            items.push(item);
        },
        symbol_mode,
    );
    items
}

/// Per-frame cache of collected tool-bar items.
///
/// GNU `update_tool_bar` (`xdisp.c:15628`) rebuilds `f->tool_bar_items` only
/// when `windows_or_buffers_changed || w->update_mode_line ||
/// update_mode_lines || window_buffer_changed (w)`; a plain self-insert sets
/// none of them, so GNU never re-evaluates an item's `:enable` form per
/// keystroke. Rebuilding on every published frame did: the default Paste
/// item's `:enable` is `gui-backend-selection-exists-p`, a blocking clipboard
/// round trip through the render thread, paid twice per frame.
///
/// The key is `update_menu_bar`'s predicate (shared with the menu-bar cache);
/// the extra `w->update_mode_line` term is the selected window's chrome-dirty
/// flag, consulted as a bypass rather than a key so that a window whose flag
/// survives redisplay keeps rebuilding exactly as GNU does.
///
/// Items are plain owned data (`String`s, flags, image sources), so the cache
/// is invisible to Lisp GC by construction.
struct ToolBarItemsCache {
    key: MenuBarCacheKey,
    items: Vec<ToolBarItem>,
}

/// The World-scoped tool-bar item cache. Owned by the presentation engine
/// (one per World, moved only by the whole-pass lease), keyed by World and
/// frame identity, never a per-Context id.
#[derive(Default)]
pub(crate) struct ToolBarItemsCacheStore {
    entries: Vec<ToolBarItemsCache>,
}

impl ToolBarItemsCacheStore {
    fn cached(&self, key: &MenuBarCacheKey) -> Option<Vec<ToolBarItem>> {
        self.entries
            .iter()
            .find_map(|entry| (entry.key == *key).then(|| entry.items.clone()))
    }

    fn store(&mut self, key: MenuBarCacheKey, items: Vec<ToolBarItem>) {
        self.entries
            .retain(|entry| entry.key.context == key.context && entry.key.frame != key.frame);
        self.entries.push(ToolBarItemsCache { key, items });
    }
}

/// GNU `update_tool_bar`'s `w->update_mode_line` term for `frame_id`'s
/// selected window. A frame without a live selected window is treated as
/// dirty so the collector runs and produces its (empty) answer.
fn selected_window_chrome_dirty(eval: &Context, frame_id: FrameId) -> bool {
    eval.frame_manager()
        .get(frame_id)
        .and_then(|frame| frame.selected_window())
        .is_none_or(|window| eval.chrome_dirty().is_dirty(window.id()))
}

/// Collect the tool bar as `frame_id`'s selected window and buffer.
///
/// GNU `update_tool_bar` temporarily selects exactly this frame context before
/// evaluating buffer-local maps and menu-item forms. The shared evaluator
/// scope also guarantees that the caller's selection is restored afterward.
///
/// Returns the retained items while GNU's rebuild predicate is false; see
/// [`ToolBarItemsCache`].
/// Cache-taking form: the presentation engine passes its World-owned store so
/// a later pass (any owner) retains the previous pass's collected items.
pub(crate) fn collect_gui_tool_bar_items_for_frame_cached(
    eval: &mut Context,
    frame_id: FrameId,
    cache: &mut ToolBarItemsCacheStore,
) -> Vec<ToolBarItem> {
    let key = MenuBarCacheKey::capture(eval, frame_id);
    if !selected_window_chrome_dirty(eval, frame_id)
        && let Some(items) = cache.cached(&key)
    {
        return items;
    }

    let items = eval
        .with_frame_display_context(frame_id, collect_gui_tool_bar_items)
        .unwrap_or_default();

    cache.store(key, items.clone());
    items
}

pub(crate) const GUI_CHROME_HORIZONTAL_PADDING: f32 = 8.0;
const TOOL_BAR_SEPARATOR_WIDTH: f32 = 12.0;
const TOOL_BAR_ITEM_SPACING: f32 = 2.0;
const GNU_TOOL_BAR_BASE_HEIGHT: f32 = 34.0;
const GNU_TOOL_BAR_BASE_PADDING: f32 = 5.0;

pub(crate) fn toolbar_visual_config_for_height(height: f32) -> (u32, u32) {
    let height_px = if height.is_finite() && height > 0.0 {
        height.round().max(1.0) as u32
    } else {
        GNU_TOOL_BAR_BASE_HEIGHT as u32
    };
    let scale = (height_px as f32 / GNU_TOOL_BAR_BASE_HEIGHT).max(0.1);
    let max_padding = height_px.saturating_sub(1) / 2;
    let padding = ((GNU_TOOL_BAR_BASE_PADDING * scale).round() as u32).min(max_padding);
    let icon_size = height_px.saturating_sub(padding.saturating_mul(2)).max(1);
    (icon_size, padding)
}

fn fitted_local_bounds(x: f32, width: f32, band_width: f32, band_height: f32) -> Option<BandRect> {
    let remaining = (band_width - x).max(0.0);
    let width = width.min(remaining);
    (width > 0.0).then(|| {
        BandRect::new(x, 0.0, width, band_height)
            .expect("layout-owned chrome dimensions must be finite and nonnegative")
    })
}

/// The display backend chooses the measurement domain explicitly.
pub(crate) enum MenuHeadingMetrics<'a> {
    Pixels {
        service: &'a mut crate::font::metrics::FontMetricsService,
        face: &'a crate::neovm_bridge::ResolvedFace,
    },
    Cells(f32),
}

#[cfg(test)]
pub(crate) static GUI_MENU_HEADING_SHAPES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

impl MenuHeadingMetrics<'_> {
    fn measure(&mut self, text: &str) -> MenuHeadingText {
        match self {
            Self::Cells(width) => MenuHeadingText::Cells {
                width: text.chars().count() as f32 * *width,
            },
            Self::Pixels { service, face } => {
                #[cfg(test)]
                GUI_MENU_HEADING_SHAPES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let selection = face.font_selection();
                let (glyphs, fonts) = service
                    .resolved_glyphs_for_realized_face_cluster(text, selection)
                    .unwrap_or_default();
                MenuHeadingText::Pixels(ResolvedMenuLabel::new(glyphs, fonts, face.font_size))
            }
        }
    }
}

fn position_menu_items(
    items: Vec<MenuBarItem>,
    band_width: f32,
    band_height: f32,
    metrics: &mut MenuHeadingMetrics<'_>,
    start_x: f32,
    horizontal_padding: f32,
) -> (Vec<PositionedMenuHeading>, f32) {
    let mut positioned = Vec::new();
    let mut x = start_x;
    for item in items {
        let heading =
            PositionedMenuHeading::measure(item, x, band_height, horizontal_padding, |label| {
                metrics.measure(label)
            });
        let Some(heading) = heading.fit(band_width - x) else {
            break;
        };
        let width = heading.local_bounds().raw().width;
        positioned.push(heading);
        x += width;
    }
    (positioned, x)
}

fn position_tool_bar_items(
    items: Vec<ToolBarItem>,
    band_width: f32,
    band_height: f32,
    icon_size: u32,
    padding: u32,
    start_x: f32,
) -> Vec<PositionedChromeItem<ToolBarItem>> {
    let item_width = icon_size as f32 + padding as f32 * 2.0;
    let mut positioned = Vec::new();
    let mut x = start_x;
    for item in items {
        let width = if item.is_separator() {
            TOOL_BAR_SEPARATOR_WIDTH
        } else {
            item_width
        };
        let Some(bounds) = fitted_local_bounds(x, width, band_width, band_height) else {
            break;
        };
        let separator = item.is_separator();
        let index = item.index;
        if separator || !item.enabled {
            positioned.push(PositionedChromeItem::decorative(bounds, item));
            x += if separator {
                TOOL_BAR_SEPARATOR_WIDTH
            } else {
                item_width + TOOL_BAR_ITEM_SPACING
            };
        } else {
            positioned.push(PositionedChromeItem::new(
                bounds,
                item,
                ChromeAction::InvokeToolBarItem { index },
            ));
            x += item_width + TOOL_BAR_ITEM_SPACING;
        }
    }
    positioned
}

pub(crate) fn layout_gui_menu_bar_content(
    items: Vec<MenuBarItem>,
    band_width: f32,
    band_height: f32,
    metrics: &mut MenuHeadingMetrics<'_>,
    horizontal_padding: f32,
    foreground: Color,
    background: Color,
) -> MenuBarContent {
    let (items, _) = position_menu_items(
        items,
        band_width,
        band_height,
        metrics,
        horizontal_padding,
        horizontal_padding,
    );
    MenuBarContent::new(items, foreground, background)
}

pub(crate) fn layout_gui_tool_bar_content(
    items: Vec<ToolBarItem>,
    band_width: f32,
    band_height: f32,
    foreground: Color,
    background: Color,
) -> ToolBarContent {
    let (icon_size, padding) = toolbar_visual_config_for_height(band_height);
    let items = position_tool_bar_items(
        items,
        band_width,
        band_height,
        icon_size,
        padding,
        padding as f32,
    );
    ToolBarContent::new(items, foreground, background, icon_size, padding)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_gui_compact_bar_content(
    menu_items: Vec<MenuBarItem>,
    tool_items: Vec<ToolBarItem>,
    band_width: f32,
    band_height: f32,
    metrics: &mut MenuHeadingMetrics<'_>,
    menu_foreground: Color,
    menu_background: Color,
    tool_foreground: Color,
    tool_background: Color,
) -> CompactBarContent {
    // The compact bar is a window-system-only affordance; keep the pixel gutter.
    let (menu_items, menu_end_x) = position_menu_items(
        menu_items,
        band_width,
        band_height,
        metrics,
        GUI_CHROME_HORIZONTAL_PADDING,
        GUI_CHROME_HORIZONTAL_PADDING,
    );
    let (icon_size, padding) = toolbar_visual_config_for_height(band_height);
    let tool_items = position_tool_bar_items(
        tool_items,
        band_width,
        band_height,
        icon_size,
        padding,
        menu_end_x + GUI_CHROME_HORIZONTAL_PADDING + padding as f32,
    );
    CompactBarContent::new(
        menu_items,
        tool_items,
        menu_foreground,
        menu_background,
        tool_foreground,
        tool_background,
        icon_size,
        padding,
    )
}

fn normalize_binding_def(def: &Value) -> Value {
    if def.is_cons() && def.cons_cdr().is_nil() {
        return def.cons_car();
    }
    *def
}

fn current_tool_bar_map(eval: &Context) -> Value {
    if let Some(buffer) = eval.buffer_manager().current_buffer()
        && let Some(local) = buffer.buffer_local_value("tool-bar-map")
    {
        return local;
    }
    eval.variables()
        .default_value(intern("tool-bar-map"))
        .unwrap_or(Value::NIL)
}

fn current_tool_bar_keymap(eval: &mut Context, raw_map: &Value) -> Option<Value> {
    if display_images_p(eval)
        && eval.obarray().fboundp("tool-bar-make-keymap")
        && let Ok(value) = eval.eval_form(Value::list(vec![Value::symbol("tool-bar-make-keymap")]))
        && let Some(keymap) = resolve_keymap(eval, &value)
    {
        return Some(keymap);
    }
    resolve_keymap(eval, raw_map)
}

fn display_images_p(eval: &mut Context) -> bool {
    eval.eval_form(Value::list(vec![Value::symbol("display-images-p")]))
        .map(|value| value.is_truthy())
        .unwrap_or(false)
}

#[cfg(test)]
fn parse_tool_bar_item(
    eval: &mut Context,
    key_name: &str,
    def: &Value,
    index: u32,
) -> Option<ToolBarItem> {
    parse_tool_bar_item_with_key(eval, key_name, ToolBarKeyKind::Symbol, key_name, def, index)
}

fn parse_tool_bar_item_with_key(
    eval: &mut Context,
    key_name: &str,
    key_kind: ToolBarKeyKind,
    label_key_name: &str,
    def: &Value,
    index: u32,
) -> Option<ToolBarItem> {
    if (key_kind == ToolBarKeyKind::Symbol && key_name.starts_with("separator"))
        || def.as_bare_symbol_name() == Some("menu-bar-separator")
    {
        return Some(ToolBarItem {
            index,
            key: key_name.to_string(),
            key_kind,
            image: None,
            caption: String::new(),
            label: String::new(),
            help: String::new(),
            has_help: false,
            enabled: false,
            selected: false,
            item_type: ToolBarItemType::Separator,
            wrap: false,
        });
    }

    let (caption, plist) = extract_menu_item_label_and_plist(eval, def)?;
    // `:filter` replaces the binding (keyboard.c:9980-9986). A keymap
    // binding is not a button (keyboard.c:9988-9990). A click resolves
    // that same value again through `get_keyelt` (keymap.c:701-710).
    let mut binding = menu_item_binding(eval, def);
    if KeymapMarker::MenuItem.is_value(def.cons_car(), eval.symbol_mode())
        && let Some(filter) = plist_lookup(&plist, MenuItemProperty::Filter, eval.symbol_mode())
    {
        binding = eval
            .eval_menu_item_property(filter, vec![binding])
            .unwrap_or(Value::NIL);
    }
    if tool_bar_binding_is_keymap(eval, binding) {
        return None;
    }
    if let Some(visible) = plist_lookup(&plist, MenuItemProperty::Visible, eval.symbol_mode())
        && !eval_menu_property(eval, visible).is_truthy()
    {
        return None;
    }
    // GNU `parse_tool_bar_item` (`src/keyboard.c:9885-9892, 9935-9978`):
    // explicit `:label` wins over the menu-item caption (non-string `:label`
    // yields `"!!?GARBLED ITEM?!!"`); when `:label` is absent, derive the label
    // from caption (stripping trailing `.`) or symbol key name, replacing `-`
    // with space and calling `upcase-initials`, dropping to empty if it exceeds
    // `tool-bar-max-label-size`.
    let label = if let Some(explicit_label) =
        plist_lookup(&plist, MenuItemProperty::Label, eval.symbol_mode())
    {
        explicit_label
            .as_runtime_string_owned()
            .unwrap_or_else(|| "!!?GARBLED ITEM?!!".to_string())
    } else {
        derive_gnu_tool_bar_label(eval, &caption, label_key_name)
    };
    let image = plist_lookup(&plist, MenuItemProperty::Image, eval.symbol_mode())
        .and_then(|image| tool_bar_image_source(eval, &image));
    let (help, has_help) = tool_bar_help_with_binding(
        eval,
        plist_lookup(&plist, MenuItemProperty::Help, eval.symbol_mode()),
        &caption,
        binding,
    );
    let enabled = plist_lookup(&plist, MenuItemProperty::Enable, eval.symbol_mode())
        .map(|value| eval_menu_property(eval, value).is_truthy())
        .unwrap_or(true);
    let (item_type, selected) = plist_lookup(&plist, MenuItemProperty::Button, eval.symbol_mode())
        .and_then(|value| button_state(eval, value))
        .unwrap_or((ToolBarItemType::Button, false));
    let wrap = plist_lookup(&plist, MenuItemProperty::Wrap, eval.symbol_mode())
        .map(|value| eval_menu_property(eval, value).is_truthy())
        .unwrap_or(false);

    Some(ToolBarItem {
        index,
        key: key_name.to_string(),
        key_kind,
        image,
        caption,
        label,
        help,
        has_help,
        enabled: if wrap { false } else { enabled },
        selected,
        item_type,
        wrap,
    })
}

/// Derive `TOOL_BAR_ITEM_LABEL` when no explicit `:label` property was supplied,
/// matching GNU `parse_tool_bar_item` (`src/keyboard.c:9935-9978`).
///
/// Calls Emacs `upcase-initials` (`Fupcase_initials`, `src/keyboard.c:9972`) so
/// word boundaries follow the current buffer's syntax table and Unicode
/// titlecase rules.
fn derive_gnu_tool_bar_label(eval: &mut Context, caption: &str, key_name: &str) -> String {
    let max_label_size = eval
        .eval_symbol_by_id(intern("tool-bar-max-label-size"))
        .ok()
        .and_then(|v| v.as_fixnum())
        .unwrap_or(14)
        .max(0) as usize;
    let max_buf_bytes = max_label_size.saturating_mul(2).saturating_add(1);
    let trimmed_caption = caption.trim_end_matches('.');
    let source = if !caption.is_empty() && caption.len() < max_buf_bytes {
        trimmed_caption
    } else if !key_name.is_empty() && key_name.len() < max_buf_bytes {
        key_name
    } else {
        ""
    };
    if source.is_empty() || source.len() >= max_buf_bytes {
        return String::new();
    }
    let replaced = source.replace('-', " ");
    let out = eval
        .funcall_general(
            Value::symbol("upcase-initials"),
            vec![Value::string(&replaced)],
        )
        .ok()
        .and_then(|v| v.as_runtime_string_owned())
        .unwrap_or(replaced);
    if out.chars().count() <= max_label_size {
        out
    } else {
        String::new()
    }
}

/// Append the binding's key to the tooltip and track whether `TOOL_BAR_ITEM_HELP`
/// is non-nil (so `:help ""` stays empty rather than falling back to `caption`).
///
/// GNU calls `where-is-internal` with FIRSTONLY t on the binding after
/// `:filter`, then `key-description` (`keyboard.c:10001-10015`). A nil
/// `:help` uses the caption only when that key exists. A lookup failure
/// leaves the help string unsuffixed so tooltip text cannot drop the item.
fn tool_bar_help_with_binding(
    eval: &mut Context,
    help: Option<Value>,
    caption: &str,
    binding: Value,
) -> (String, bool) {
    let explicit = help.and_then(|value| value.as_runtime_string_owned());
    let has_explicit = explicit.is_some();
    let Ok(keys) = eval.funcall_general(
        Value::symbol("where-is-internal"),
        vec![binding, Value::NIL, Value::T, Value::NIL, Value::NIL],
    ) else {
        return (explicit.unwrap_or_default(), has_explicit);
    };
    if keys.is_nil() {
        return (explicit.unwrap_or_default(), has_explicit);
    }
    let Ok(desc) = eval.funcall_general(Value::symbol("key-description"), vec![keys]) else {
        return (explicit.unwrap_or_default(), has_explicit);
    };
    let Some(desc) = desc
        .as_runtime_string_owned()
        .filter(|text| !text.is_empty())
    else {
        return (explicit.unwrap_or_default(), has_explicit);
    };
    let mut text = explicit.unwrap_or_else(|| caption.to_string());
    text.push_str("  (");
    text.push_str(&desc);
    text.push(')');
    (text, true)
}

fn menu_item_binding(eval: &Context, def: &Value) -> Value {
    if !KeymapMarker::MenuItem.is_value(def.cons_car(), eval.symbol_mode()) || !def.is_cons() {
        return Value::NIL;
    }
    let named = def.cons_cdr();
    if !named.is_cons() {
        return Value::NIL;
    }
    let defined = named.cons_cdr();
    if defined.is_cons() {
        defined.cons_car()
    } else {
        Value::NIL
    }
}

/// GNU `get_keymap (binding, 0, 1)` is a cons for a keymap binding.
fn tool_bar_binding_is_keymap(eval: &mut Context, binding: Value) -> bool {
    !neovm_core::emacs_core::keymap::maybe_keymap_in_runtime(eval, &binding, true)
        .unwrap_or(Value::NIL)
        .is_nil()
}

fn extract_menu_item_label_and_plist(eval: &mut Context, def: &Value) -> Option<(String, Value)> {
    if !def.is_cons() {
        return None;
    }
    let car = def.cons_car();
    let cdr = def.cons_cdr();

    if KeymapMarker::MenuItem.is_value(car, eval.symbol_mode()) && cdr.is_cons() {
        let label = menu_caption_string(eval, cdr.cons_car())?;
        let mut rest = cdr.cons_cdr();
        if !rest.is_cons() {
            return None;
        }
        rest = rest.cons_cdr();
        return Some((label, rest));
    }

    let label = menu_caption_string(eval, car)?;
    Some((label, cdr))
}

fn menu_caption_string(eval: &mut Context, value: Value) -> Option<String> {
    if let Some(string) = value.as_runtime_string_owned() {
        return Some(string);
    }
    eval.eval_form(value).ok()?.as_runtime_string_owned()
}

fn eval_menu_property(eval: &mut Context, value: Value) -> Value {
    eval.eval_form(value).unwrap_or(Value::NIL)
}

fn button_state(eval: &mut Context, value: Value) -> Option<(ToolBarItemType, bool)> {
    if !value.is_cons() {
        return None;
    }
    let name = value.cons_car().as_bare_symbol_name()?;
    let item_type = match MenuButtonKind::from_keyword(name)? {
        MenuButtonKind::Radio => ToolBarItemType::Radio,
        MenuButtonKind::Toggle => ToolBarItemType::Toggle,
    };
    let selected = eval_menu_property(eval, value.cons_cdr()).is_truthy();
    Some((item_type, selected))
}

fn plist_lookup(
    plist: &Value,
    wanted: MenuItemProperty,
    symbol_mode: neovm_core::tagged::SymbolMode,
) -> Option<Value> {
    plist_lookup_by_symbol(plist, |key| wanted.is_value(key, symbol_mode))
}

fn plist_lookup_by_symbol(
    plist: &Value,
    mut matches_key: impl FnMut(Value) -> bool,
) -> Option<Value> {
    let mut tail = *plist;
    while tail.is_cons() {
        let key = tail.cons_car();
        tail = tail.cons_cdr();
        if !tail.is_cons() {
            break;
        }
        let value = tail.cons_car();
        if matches_key(key) {
            return Some(value);
        }
        tail = tail.cons_cdr();
    }
    None
}

fn tool_bar_image_source(eval: &Context, value: &Value) -> Option<ToolBarImageSource> {
    image_file_from_spec(value)
        .or_else(|| best_image_file_from_expression(value))
        .map(|path| themed_tool_bar_image_source(eval, &path))
}

fn image_file_from_spec(value: &Value) -> Option<String> {
    let plist = if value.is_cons() && value.cons_car().as_bare_symbol_name() == Some("image") {
        value.cons_cdr()
    } else {
        *value
    };
    plist_lookup_by_symbol(&plist, |key| ImageSpecKey::File.is_value(key))
        .and_then(|file| file.as_runtime_string_owned())
}

fn best_image_file_from_expression(value: &Value) -> Option<String> {
    let mut files = Vec::new();
    collect_image_file_candidates(value, &mut files);
    files
        .into_iter()
        .min_by_key(|file| toolbar_image_score(file))
}

fn collect_image_file_candidates(value: &Value, files: &mut Vec<String>) {
    if let Some(path) = value.as_runtime_string_owned() {
        if is_supported_toolbar_image_file(&path) {
            files.push(path);
        }
        return;
    }
    if value.is_cons() {
        collect_image_file_candidates(&value.cons_car(), files);
        collect_image_file_candidates(&value.cons_cdr(), files);
    } else if let Some(values) = value.as_vector_data() {
        for item in values.iter() {
            collect_image_file_candidates(&item, files);
        }
    }
}

fn is_supported_toolbar_image_file(path: &str) -> bool {
    toolbar_image_type(Path::new(path)).is_some()
}

fn toolbar_image_score(path: &str) -> (u8, u8) {
    let path = Path::new(path);
    let low_color_penalty = path
        .components()
        .any(|component| component.as_os_str() == "low-color") as u8;
    let extension_rank = toolbar_image_type(path)
        .map(toolbar_image_type_rank)
        .unwrap_or(10);
    (low_color_penalty, extension_rank)
}

fn toolbar_image_type(path: &Path) -> Option<ImageType> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .and_then(ImageType::from_file_extension)
}

fn toolbar_image_type_rank(image_type: ImageType) -> u8 {
    match image_type {
        ImageType::Xpm => 0,
        ImageType::Pbm => 1,
        ImageType::Xbm => 2,
        ImageType::Png => 3,
        ImageType::Svg => 4,
        ImageType::Gif => 5,
        ImageType::Jpeg => 6,
        ImageType::Tiff => 7,
        ImageType::Webp => 8,
        #[cfg(target_os = "macos")]
        ImageType::Heic => 9,
    }
}

/// Resolve one GNU `:image` file to its toolbar realization source.
///
/// Only Neomacs-owned SVGs (the selected themed directory, or a custom icon
/// directory) become [`ToolBarImageSource::ThemedVector`]; every other path is
/// the GNU image file and keeps GNU's sizing semantics.  The provenance must
/// survive to the decoder: the same path string cannot say whether the file is
/// a chrome vector that should rasterize at the slot size or a GNU image whose
/// native extent is a clamp.
fn themed_tool_bar_image_source(eval: &Context, path: &str) -> ToolBarImageSource {
    let original_path = resolve_tool_bar_image_path(path);
    let Some(icon_name) =
        tool_bar_icon_name_from_path(path).or_else(|| tool_bar_icon_name_from_path(&original_path))
    else {
        return ToolBarImageSource::GnuRaster {
            path: original_path,
        };
    };

    if let Some(path) = custom_tool_bar_icon_path(eval, &icon_name) {
        return ToolBarImageSource::ThemedVector { path };
    }

    let theme = current_tool_bar_icon_theme(eval);
    if theme == ToolBarIconTheme::Gnu {
        return ToolBarImageSource::GnuRaster {
            path: original_path,
        };
    }

    if let Some(path) = themed_tool_bar_icon_path(theme, &icon_name)
        .or_else(|| themed_tool_bar_icon_path(ToolBarIconTheme::Neomacs, &icon_name))
    {
        return ToolBarImageSource::ThemedVector { path };
    }

    ToolBarImageSource::GnuRaster {
        path: original_path,
    }
}

fn current_tool_bar_icon_theme(eval: &Context) -> ToolBarIconTheme {
    crate::neovm_bridge::visible_value_by_name(eval, "neomacs-toolbar-icon-theme")
        .and_then(|value| value.as_bare_symbol_name())
        .and_then(|name| ToolBarIconTheme::from_str(name).ok())
        .unwrap_or(ToolBarIconTheme::VscodeLike)
}

fn custom_tool_bar_icon_path(eval: &Context, icon_name: &str) -> Option<String> {
    let directory =
        crate::neovm_bridge::visible_value_by_name(eval, "neomacs-toolbar-icon-directory")
            .and_then(|value| value.as_runtime_string_owned())?;
    let directory = directory.trim();
    if directory.is_empty() {
        return None;
    }
    let path = Path::new(directory).join(format!("{icon_name}.svg"));
    if path.exists() {
        return Some(path.to_string_lossy().into_owned());
    }
    None
}

fn themed_tool_bar_icon_path(theme: ToolBarIconTheme, icon_name: &str) -> Option<String> {
    let directory = theme.directory()?;
    let relative = Path::new(directory).join(format!("{icon_name}.svg"));
    resolve_tool_bar_icon_theme_path(&relative)
}

fn tool_bar_icon_name_from_path(path: &str) -> Option<String> {
    let mut parts = normal_path_components(path);
    if parts.is_empty() {
        return None;
    }

    if let Some(pos) = parts
        .windows(2)
        .position(|window| window[0] == "etc" && window[1] == "images")
    {
        parts.drain(..pos + 2);
    }
    if parts.first().is_some_and(|part| part == "low-color") {
        parts.remove(0);
    }

    let last = parts.pop()?;
    let stem = Path::new(&last).file_stem()?.to_str()?.to_string();
    if stem.is_empty() {
        return None;
    }
    parts.push(stem);
    Some(parts.join("/"))
}

fn normal_path_components(path: &str) -> Vec<String> {
    Path::new(path)
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str().map(str::to_string),
            _ => None,
        })
        .collect()
}

fn resolve_tool_bar_image_path(path: &str) -> String {
    let original = Path::new(path);
    if original.is_absolute() && original.exists() {
        return original.to_string_lossy().into_owned();
    }

    for candidate in tool_bar_image_load_candidates(original) {
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }

    path.to_string()
}

fn resolve_tool_bar_icon_theme_path(relative_path: &Path) -> Option<String> {
    tool_bar_icon_theme_load_candidates(relative_path)
        .into_iter()
        .find(|candidate| candidate.exists())
        .map(|path| path.to_string_lossy().into_owned())
}

fn tool_bar_icon_theme_load_candidates(relative_path: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("etc/toolbar-icons").join(relative_path));
    }
    candidates.push(
        Path::new(env!("CARGO_WORKSPACE_DIR"))
            .join("etc/toolbar-icons")
            .join(relative_path),
    );
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join("etc/toolbar-icons").join(relative_path));
        candidates.push(
            exe_dir
                .join("../share/neomacs/etc/toolbar-icons")
                .join(relative_path),
        );
        candidates.push(
            exe_dir
                .join("../Resources/etc/toolbar-icons")
                .join(relative_path),
        );
    }
    candidates
}

fn tool_bar_image_load_candidates(path: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if path.is_absolute() {
        candidates.push(path.to_path_buf());
        return candidates;
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(path));
        candidates.push(cwd.join("etc/images").join(path));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join(path));
        candidates.push(exe_dir.join("etc/images").join(path));
        candidates.push(exe_dir.join("../share/neomacs/etc/images").join(path));
        candidates.push(exe_dir.join("../Resources/etc/images").join(path));
    }
    candidates
}

fn resolve_keymap(eval: &Context, value: &Value) -> Option<Value> {
    if is_keymap(value, eval.symbol_mode()) {
        return Some(*value);
    }
    if let Some(name) = value.as_symbol_name(eval.symbol_mode())
        && let Some(symbol_value) = crate::neovm_bridge::visible_value_by_name(eval, name)
        && is_keymap(&symbol_value, eval.symbol_mode())
    {
        return Some(symbol_value);
    }
    None
}

fn is_keymap(value: &Value, symbol_mode: neovm_core::tagged::SymbolMode) -> bool {
    value.is_cons() && KeymapMarker::Keymap.is_value(value.cons_car(), symbol_mode)
}

fn key_symbol_name(key: &Value) -> String {
    key.as_bare_symbol_name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{key:?}"))
}

#[cfg(test)]
#[path = "gui_chrome/tests/gui_chrome_test.rs"]
mod tests;
