//! Evaluator-owned menu semantics. Presentation contains no Lisp values.

use labels::PaneLabels;
use neomacs_display_protocol::menu::{MenuAvailability, MenuIndicator, MenuItemKind};
use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::PopupMenuEntry;
use neovm_eval::emacs_core::eval::keymap_lookup as keymap;
use neovm_value::error::{Flow, LispCondition};
use neovm_value::value::Value;
use resolve::{ParsedBinding, ParsedMenuItem, parse};

mod labels;
pub mod native_menu_bar;
mod resolve;

pub(crate) mod separators;
mod shortcuts;

/// What a menu is shown on: GNU `is_tty_frame (Vmenu_updating_frame)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuSurface {
    /// The window system's own menus, with submenus and check marks.
    Toolkit,
    /// Rows of text. A submenu is one row and opens as another menu.
    Terminal,
}

#[derive(Debug, strum::Display)]
enum MenuBuildError {
    #[strum(serialize = "Cyclic menu keymap")]
    Cycle,
    #[strum(serialize = "Menu nesting limit exceeded")]
    TooDeep,
    #[strum(serialize = "Menu item limit exceeded")]
    TooManyItems,
}

impl MenuBuildError {
    fn signal(self) -> Flow {
        neovm_value::error::signal(LispCondition::Error, vec![Value::string(self.to_string())])
    }
}

#[derive(Default)]
struct MenuTraversal {
    path: Vec<Value>,
    /// How many submenus of a toolkit's menu are around the current keymap.
    depth: u32,
    items: usize,
    ancestors: std::collections::HashSet<Value>,
}

/// Roots outlive preparation and remain live through the modal host call.
/// This thread-local scope must not move to a renderer or another evaluator.
struct MenuRoots {
    base: usize,
    _thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl MenuRoots {
    fn new() -> Self {
        Self {
            base: neovm_eval::emacs_core::eval::save_scratch_gc_roots(),
            _thread: std::marker::PhantomData,
        }
    }
    fn keep(&self, value: Value) -> Value {
        neovm_eval::emacs_core::eval::push_scratch_gc_root(value);
        value
    }
}

impl Drop for MenuRoots {
    fn drop(&mut self) {
        neovm_eval::emacs_core::eval::restore_scratch_gc_roots(self.base);
    }
}

/// Which description a menu was made from: GNU `MENU_KEYMAPS` (src/menu.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuForm {
    /// A keymap or a list of keymaps. A choice is a list of events.
    Keymaps,
    /// `(TITLE PANE...)`. A choice is the item's own value.
    OldFashioned,
}

/// Where a pane got its name from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PaneOrigin {
    /// The caller described it.
    Menu,
    /// An item whose name starts with `@`: "display this submenu as a pane".
    AtSubmenu,
}

/// One pane of a menu: GNU's items between two pane markers in `menu_items`
/// (src/menu.c).
pub(crate) struct MenuPane {
    name: Option<String>,
    origin: PaneOrigin,
    entries: Vec<PopupMenuEntry>,
    /// What choosing each entry returns.
    events: Vec<Value>,
}

impl MenuPane {
    fn new(name: Option<String>, origin: PaneOrigin) -> Self {
        Self {
            name,
            origin,
            entries: Vec::new(),
            events: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(name: &str, entries: Vec<PopupMenuEntry>) -> Self {
        Self {
            events: vec![Value::NIL; entries.len()],
            entries,
            ..Self::new(Some(name.to_owned()), PaneOrigin::Menu)
        }
    }

    /// The name, empty for a pane without one.
    pub(crate) fn name(&self) -> &str {
        self.name.as_deref().unwrap_or_default()
    }
    pub(crate) fn entries(&self) -> &[PopupMenuEntry] {
        &self.entries
    }
    pub(crate) fn events(&self) -> &[Value] {
        &self.events
    }

    fn push(&mut self, kind: MenuItemKind, label: String, event: Value) {
        self.entries.push(PopupMenuEntry {
            kind,
            label,
            help: None,
            shortcut: String::new(),
            depth: 0,
        });
        self.events.push(event);
    }

    /// A row that only shows text. It has an event slot too, so entries and
    /// events keep one index space.
    fn push_label(&mut self, label: String) {
        let kind = MenuItemKind::Label {
            availability: MenuAvailability::Disabled,
        };
        self.push(kind, label, Value::NIL);
    }
}

pub(crate) struct ResolvedMenu {
    form: MenuForm,
    title: Option<String>,
    panes: Vec<MenuPane>,
    _roots: MenuRoots,
}

/// Whether a toolkit's menu shows the names of keymaps. A popup does. A menu
/// that drops down from the menu bar does not: its heading is the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeymapNames {
    Shown,
    Hidden,
}

/// A toolkit's menu: the rows of all panes, one after another.
pub(crate) struct ToolkitRows {
    entries: Vec<PopupMenuEntry>,
    events: Vec<Value>,
    _roots: MenuRoots,
}

impl ToolkitRows {
    pub(crate) fn entries(&self) -> &[PopupMenuEntry] {
        &self.entries
    }
    pub(crate) fn events(&self) -> &[Value] {
        &self.events
    }
}

impl ResolvedMenu {
    pub(crate) fn panes(&self) -> &[MenuPane] {
        &self.panes
    }

    pub(crate) fn into_toolkit_rows(self, keymap_names: KeymapNames) -> ToolkitRows {
        let mut rows = MenuPane::new(None, PaneOrigin::Menu);
        if let (MenuForm::OldFashioned, Some(title)) = (self.form, self.title) {
            rows.push_label(title);
        }
        for pane in self.panes {
            let shown = match (self.form, pane.origin) {
                (MenuForm::OldFashioned, _) => true,
                (MenuForm::Keymaps, PaneOrigin::Menu) => keymap_names == KeymapNames::Shown,
                // GNU's toolkits do not show the names of a keymap's panes
                // (`x_menu_show`, src/xmenu.c).
                (MenuForm::Keymaps, PaneOrigin::AtSubmenu) => false,
            };
            if let Some(name) = pane.name.filter(|_| shown) {
                rows.push_label(name);
            }
            rows.entries.extend(pane.entries);
            rows.events.extend(pane.events);
        }
        ToolkitRows {
            entries: rows.entries,
            events: rows.events,
            _roots: self._roots,
        }
    }
}

/// Decode every MENU shape GNU's `x_popup_menu_1` accepts
/// (`src/menu.c:1294-1364`): a keymap, a list of keymaps
/// (`keymap_panes`), or an old-fashioned `(TITLE PANE...)` list
/// (`list_of_panes`).
///
/// The interactive `x-popup-menu` path used to resolve only a single
/// keymap and send the other two shapes to the batch validator, which
/// displayed nothing and returned nil.  GNU displays all three forms;
/// only the returned value differs: a list of event paths for keymaps,
/// the chosen item's VALUE for the old-fashioned form.
///
pub(crate) fn resolve_popup(
    ctx: &mut Context,
    menu: Value,
    surface: MenuSurface,
) -> Result<ResolvedMenu, Flow> {
    let roots = MenuRoots::new();
    roots.keep(menu);
    // `keymap = get_keymap (menu, 0, 0); if (CONSP (keymap))`: the branch
    // needs a real keymap OBJECT.  `get_keymap` returns an unloaded
    // keymap autoload symbol itself, which GNU does not take here.
    let map = keymap::get_keymap_in_runtime(ctx, &menu, false, false)?;
    if keymap::is_list_keymap(&map, ctx.symbol_mode()) {
        roots.keep(map);
        return resolve_keymaps(ctx, vec![map], surface, roots);
    }
    // `else if (CONSP (menu) && KEYMAPP (XCAR (menu)))`: the first
    // element must itself be a keymap object; the remaining elements are
    // resolved with the erroring `get_keymap (XCAR (tem), 1, 0)`, so a
    // non-keymap element signals `keymapp`.
    if menu.is_cons() && keymap::is_list_keymap(&menu.cons_car(), ctx.symbol_mode()) {
        let mut maps = Vec::new();
        let mut rest = menu;
        while rest.is_cons() {
            let map = keymap::get_keymap_in_runtime(ctx, &rest.cons_car(), true, false)?;
            maps.push(roots.keep(map));
            rest = rest.cons_cdr();
        }
        return resolve_keymaps(ctx, maps, surface, roots);
    }
    // `else { title = Fcar (menu); CHECK_STRING (title); list_of_panes
    // (Fcdr (menu)); }`
    resolve_old_fashioned(menu, surface, roots)
}

/// GNU `keymap_panes` (src/menu.c): every keymap is a pane named by its
/// prompt. The first prompt found is the title, and `x_popup_menu_1` gives
/// that title to the first pane.
fn resolve_keymaps(
    ctx: &mut Context,
    maps: Vec<Value>,
    surface: MenuSurface,
    roots: MenuRoots,
) -> Result<ResolvedMenu, Flow> {
    let mut names = Vec::with_capacity(maps.len());
    for map in &maps {
        let prompt = roots.keep(keymap_prompt(ctx, *map));
        names.push(prompt.as_runtime_string_owned());
    }
    let title = names.iter().flatten().next().cloned();
    if let Some(first) = names.first_mut() {
        first.clone_from(&title);
    }
    let mut out = ResolvedMenu {
        form: MenuForm::Keymaps,
        title,
        panes: Vec::new(),
        _roots: roots,
    };
    for (map, name) in maps.into_iter().zip(names) {
        out.panes.push(MenuPane::new(name, PaneOrigin::Menu));
        append(ctx, map, surface, &mut MenuTraversal::default(), &mut out)?;
    }
    Ok(out)
}

/// GNU's old-fashioned branch (`src/menu.c:1354-1364` -> `list_of_panes`
/// :496-515 -> `list_of_items` :459-484):
///
/// * TITLE is `(Fcar menu)` and must be a string.
/// * Each PANE is `(PANE-TITLE . PANE-DATA)`; PANE-TITLE must be a string
///   and PANE-DATA a cons (an empty pane is `wrong-type-argument consp`).
/// * An item that is a string is a non-selectable line.
/// * An item that is a cons is `(LABEL . VALUE)`; LABEL must be a string
///   and the popup returns VALUE.
/// * Any other item is a left/right boundary. A toolkit draws a separator.
///   A terminal menu ignores it: "It's meaningful only for dialog boxes"
///   (`tty_menu_show`, src/term.c).
fn resolve_old_fashioned(
    menu: Value,
    surface: MenuSurface,
    roots: MenuRoots,
) -> Result<ResolvedMenu, Flow> {
    let title = car_or_nil(menu);
    if !title.is_string() {
        return Err(wrong_type_string(title));
    }
    roots.keep(title);
    let mut out = ResolvedMenu {
        form: MenuForm::OldFashioned,
        title: title.as_runtime_string_owned(),
        panes: Vec::new(),
        _roots: roots,
    };
    let mut panes = cdr_or_nil(menu);
    while panes.is_cons() {
        let pane = panes.cons_car();
        let pane_name = car_or_nil(pane);
        if !pane_name.is_string() {
            return Err(wrong_type_string(pane_name));
        }
        out._roots.keep(pane_name);
        let mut resolved = MenuPane::new(pane_name.as_runtime_string_owned(), PaneOrigin::Menu);
        let pane_data = cdr_or_nil(pane);
        if !pane_data.is_cons() {
            return Err(neovm_value::error::signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("consp"), pane_data],
            ));
        }
        out._roots.keep(pane_data);
        let mut items = pane_data;
        while items.is_cons() {
            let item = items.cons_car();
            if item.is_string() {
                if let Some(text) = item.as_runtime_string_owned() {
                    resolved.push_label(text);
                }
            } else if item.is_cons() {
                let label = item.cons_car();
                if !label.is_string() {
                    return Err(wrong_type_string(label));
                }
                let value = out._roots.keep(item.cons_cdr());
                if let Some(label) = label.as_runtime_string_owned() {
                    resolved.push(
                        MenuItemKind::Command {
                            availability: MenuAvailability::Enabled,
                            indicator: MenuIndicator::None,
                        },
                        label,
                        value,
                    );
                }
            } else if surface == MenuSurface::Toolkit {
                let kind = MenuItemKind::Separator {
                    availability: MenuAvailability::Enabled,
                };
                resolved.push(kind, String::new(), Value::NIL);
            }
            items = items.cons_cdr();
        }
        out.panes.push(resolved);
        panes = panes.cons_cdr();
    }
    Ok(out)
}

/// GNU `Fcar`/`Fcdr` return nil for a non-cons argument rather than
/// signalling; the old-fashioned decode depends on that to put the
/// `stringp`/`consp` error on the actual offending value.
fn car_or_nil(value: Value) -> Value {
    if value.is_cons() {
        value.cons_car()
    } else {
        Value::NIL
    }
}

fn cdr_or_nil(value: Value) -> Value {
    if value.is_cons() {
        value.cons_cdr()
    } else {
        Value::NIL
    }
}

fn wrong_type_string(value: Value) -> Flow {
    neovm_value::error::signal(
        LispCondition::WrongTypeArgument,
        vec![Value::symbol("stringp"), value],
    )
}

/// GNU Fkeymap_prompt (src/keymap.c:148-168): `get_keymap` first, then
/// the first direct string element of the keymap spine, looking through
/// nested keymap elements (including symbol members whose indirect function
/// is a keymap, GNU `KEYMAPP (tem)`).
fn keymap_prompt(ctx: &mut Context, map: Value) -> Value {
    fn walk(ctx: &mut Context, map: Value, visited: &mut Vec<usize>) -> Value {
        let resolved = keymap::get_keymap_in_runtime(ctx, &map, false, false).unwrap_or(Value::NIL);
        if !keymap::is_list_keymap(&resolved, ctx.symbol_mode()) {
            return Value::NIL;
        }
        let bits = resolved.bits();
        if visited.contains(&bits) {
            return Value::NIL;
        }
        visited.push(bits);
        let mut cursor = resolved;
        let mut found = Value::NIL;
        while cursor.is_cons() {
            let head = cursor.cons_car();
            if head.is_string() {
                found = head;
                break;
            }
            if keymap::resolve_keymap_or_autoload(head, Some(ctx.obarray()), ctx.symbol_mode())
                .is_some()
            {
                let prompt = walk(ctx, head, visited);
                if !prompt.is_nil() {
                    found = prompt;
                    break;
                }
            }
            cursor = cursor.cons_cdr();
        }
        // GNU `Fkeymap_prompt` (`src/keymap.c:155-167`) loops `while (CONSP (map))`
        // and stops at a non-cons dotted symbol tail rather than following it.
        visited.pop();
        found
    }
    let mut visited = Vec::new();
    walk(ctx, map, &mut visited)
}

/// GNU `single_keymap_panes` (src/menu.c): add the items of MAP to the last
/// pane, then a pane for every submenu that wants to be one.
fn append(
    ctx: &mut Context,
    map: Value,
    surface: MenuSurface,
    traversal: &mut MenuTraversal,
    out: &mut ResolvedMenu,
) -> Result<(), Flow> {
    const MAX_DEPTH: usize = 64;
    const MAX_ITEMS: usize = 65_536;
    if !traversal.ancestors.insert(map) {
        return Err(MenuBuildError::Cycle.signal());
    }
    if traversal.ancestors.len() > MAX_DEPTH {
        return Err(MenuBuildError::TooDeep.signal());
    }
    let original_map = map;
    // GNU map_keymap_canonical delegates merging to the Lisp definition in
    // subr.el. In particular, duplicate submenu bindings compose their maps;
    // dropping the parent's duplicate would lose unrelated child commands.
    let map = if ctx
        .obarray()
        .symbol_function("keymap-canonicalize")
        .is_some()
    {
        out._roots
            .keep(ctx.safe_funcall(Value::symbol("keymap-canonicalize"), vec![map])?)
    } else {
        // Pre-bootstrap contexts can still inspect simple structural menus.
        map
    };
    let mut bindings = Vec::new();
    let mut labels = PaneLabels::new(surface, last_pane(&mut out.panes).entries.len());
    let mut at_submenus = Vec::new();
    let mut seen = std::collections::HashSet::new();
    keymap::list_keymap_for_each_binding_recursive(
        &map,
        Some(ctx.obarray()),
        |key, def| {
            if seen.insert(key) {
                bindings.push((out._roots.keep(key), out._roots.keep(def)));
            }
        },
        ctx.symbol_mode(),
    );
    for (key, def) in bindings {
        let parsed = parse(
            ctx,
            def,
            traversal.depth,
            &mut labels,
            &mut last_pane(&mut out.panes).entries,
            &out._roots,
        )?;
        let ParsedMenuItem { entry, child } = match parsed {
            None => continue,
            Some(ParsedBinding::Pane { name, map, enabled }) => {
                if enabled == MenuAvailability::Enabled {
                    at_submenus.push((key, name, map));
                }
                continue;
            }
            Some(ParsedBinding::Item(item)) => item,
        };
        traversal.items += 1;
        if traversal.items >= MAX_ITEMS {
            return Err(MenuBuildError::TooManyItems.signal());
        }
        let child = child.filter(|_| entry.enabled());
        traversal.path.push(key);
        let event = match entry.kind.availability() {
            MenuAvailability::Enabled => out._roots.keep(Value::list(traversal.path.clone())),
            MenuAvailability::Disabled => Value::NIL,
        };
        let pane = last_pane(&mut out.panes);
        pane.events.push(event);
        pane.entries.push(entry);
        if surface == MenuSurface::Toolkit
            && let Some(child) = child
        {
            traversal.depth += 1;
            append(ctx, child, surface, traversal, out)?;
            traversal.depth -= 1;
        }
        traversal.path.pop();
    }
    // GNU conses the maps to do later, so the last one comes first. The
    // pane's key takes the place of the key of the keymap around it.
    for (key, name, submenu) in at_submenus.into_iter().rev() {
        if traversal.depth == 0 {
            out.panes
                .push(MenuPane::new(Some(name), PaneOrigin::AtSubmenu));
        }
        let around = traversal.path.pop();
        traversal.path.push(key);
        append(ctx, submenu, surface, traversal, out)?;
        traversal.path.pop();
        traversal.path.extend(around);
    }
    traversal.ancestors.remove(&original_map);
    Ok(())
}

/// The pane that items go to.
fn last_pane(panes: &mut [MenuPane]) -> &mut MenuPane {
    panes
        .last_mut()
        .expect("a pane is opened before its keymap is read")
}
