//! Pure keymap lookup substrate (stage-4 W1/E4).
//!
//! GNU keymap.c's structural lookups: get_keyelt / get_keymap /
//! access_keymap, the map-keymap spine walks and the reverse-lookup helpers
//! that need no upper state. Moved out of the core command keymap module so
//! the evaluator can call it downward. The `&mut Context` resolution impl is
//! here because the trait and Context are same-crate in neovm-eval
//! (`&mut LocalType` is a fundamental-type local impl).

use super::*;
#[doc(hidden)]
pub use neovm_edit::emacs_core::buffer::expect_integer_or_marker_in_buffers;
use neovm_text::emacs_core::chartable::{
    builtin_char_table_range_with_style, builtin_set_char_table_range_with_style, is_char_table,
    make_char_table_value,
};
use neovm_value::forward::KeyboardVariable;
use neovm_value::keyboard_pure::{
    KEY_CHAR_ALT, KEY_CHAR_CODE_MASK, KEY_CHAR_CTRL, KEY_CHAR_HYPER, KEY_CHAR_META,
    KEY_CHAR_MOD_MASK, KEY_CHAR_SHIFT, KEY_CHAR_SUPER, reorder_event_symbol_modifiers,
};
use neovm_value::tagged::value::SymbolMode;
use smallvec::SmallVec;
use strum::{EnumString, IntoStaticStr};

/// Inline stack-backed recursion-path set for keymap walkers (N4): avoids heap
/// allocation for every normal keymap lookup while remaining unbounded on deep
/// chains.
type KeymapVisited = SmallVec<[usize; 16]>;

/// Lisp variables whose values are native inputs to GNU's active-keymap
/// collector.
///
/// GNU stores these as predeclared `Lisp_Object` globals (`V...` fields), so a
/// key lookup reads their identities directly.  Keeping the corresponding
/// Neomacs identities behind a closed enum prevents hot callers from falling
/// back to string-based lookup and makes every newly modeled variable choose a
/// cache slot at compile time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum MenuButtonKind {
    Toggle,
    Radio,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum KeymapMarker {
    Keymap,
    MenuItem,
    Remap,
}

impl KeymapMarker {
    pub fn symbol_name(self) -> &'static str {
        self.into()
    }

    /// The exact canonical symbol object GNU names `Qkeymap`, `Qmenu_item`,
    /// or `Qremap`.
    ///
    /// GNU keymap.c tests these markers with `EQ`, not by comparing their
    /// printed names. Keeping one typed ID per enum variant both preserves
    /// that identity rule and avoids decoding a symbol name in hot keymap
    /// walks. The exhaustive match makes a newly added marker choose its own
    /// canonical-symbol cache at compile time.
    pub fn symbol_id(self) -> SymId {
        use std::sync::OnceLock;

        static KEYMAP: OnceLock<SymId> = OnceLock::new();
        static MENU_ITEM: OnceLock<SymId> = OnceLock::new();
        static REMAP: OnceLock<SymId> = OnceLock::new();

        match self {
            Self::Keymap => *KEYMAP.get_or_init(|| intern("keymap")),
            Self::MenuItem => *MENU_ITEM.get_or_init(|| intern("menu-item")),
            Self::Remap => *REMAP.get_or_init(|| intern("remap")),
        }
    }

    pub fn symbol_value(self) -> Value {
        Value::from_sym_id(self.symbol_id())
    }

    pub fn from_symbol_name(name: &str) -> Option<Self> {
        name.parse().ok()
    }

    pub fn from_value(value: Value, symbol_mode: SymbolMode) -> Option<Self> {
        let symbol = value.as_symbol_id(symbol_mode)?;
        [Self::Keymap, Self::MenuItem, Self::Remap]
            .into_iter()
            .find(|marker| symbol == marker.symbol_id())
    }

    pub fn is_value(self, value: Value, symbol_mode: SymbolMode) -> bool {
        value.as_symbol_id(symbol_mode) == Some(self.symbol_id())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, EnumString, IntoStaticStr)]
#[strum(prefix = ":", serialize_all = "kebab-case")]
pub enum MenuItemProperty {
    Enable,
    Visible,
    Help,
    Filter,
    Button,
    Keys,
    KeySequence,
    Image,
    Rtl,
    Wrap,
    Label,
    VertOnly,
}

impl MenuItemProperty {
    pub fn keyword(self) -> &'static str {
        self.into()
    }

    pub fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    pub fn from_value(value: Value, symbol_mode: SymbolMode) -> Option<Self> {
        let id = value.as_symbol_id(symbol_mode)?;
        let keyword = Self::from_keyword(resolve_sym(id))?;
        (id == intern(keyword.keyword())).then_some(keyword)
    }

    pub fn is_value(self, value: Value, symbol_mode: SymbolMode) -> bool {
        Self::from_value(value, symbol_mode) == Some(self)
    }
}

/// Check if a value is a keymap: `(consp x) && (car x) == 'keymap`.
pub fn is_list_keymap(v: &Value, symbol_mode: SymbolMode) -> bool {
    match v.kind() {
        ValueKind::Cons => KeymapMarker::Keymap.is_value(v.cons_car(), symbol_mode),
        _ => false,
    }
}

pub fn keymap_symbol_id(value: &Value, symbol_mode: SymbolMode) -> Option<SymId> {
    value.as_symbol_id(symbol_mode)
}

pub fn resolve_indirect_function_by_id_in_obarray(
    obarray: &Obarray,
    symbol: SymId,
    symbol_mode: SymbolMode,
) -> Option<(SymId, Value)> {
    // Fast path (N4): almost every command/keymap symbol resolves on its first
    // hop without an alias chain — avoid allocating a HashSet per `is_keymap`.
    let sym = obarray.get_by_id(symbol)?;
    let function = sym.function();
    if function.is_nil() {
        return None;
    }
    let Some(mut current) = keymap_symbol_id(&function, symbol_mode) else {
        return Some((symbol, function));
    };

    let mut inline_seen = [symbol; 8];
    let mut inline_len = 1usize;
    let mut overflow_seen: Option<rustc_hash::FxHashSet<SymId>> = None;

    loop {
        if let Some(set) = overflow_seen.as_mut() {
            if !set.insert(current) {
                return None;
            }
        } else if inline_seen[..inline_len].contains(&current) {
            return None;
        } else if inline_len < inline_seen.len() {
            inline_seen[inline_len] = current;
            inline_len += 1;
        } else {
            let mut set: rustc_hash::FxHashSet<SymId> = inline_seen.into_iter().collect();
            set.insert(current);
            overflow_seen = Some(set);
        }

        let sym = obarray.get_by_id(current)?;
        let function = sym.function();
        if function.is_nil() {
            return None;
        }
        if let Some(next_symbol) = keymap_symbol_id(&function, symbol_mode) {
            current = next_symbol;
            continue;
        }
        return Some((current, function));
    }
}

pub fn is_keymap_autoload_form(value: &Value, symbol_mode: SymbolMode) -> bool {
    if !crate::emacs_core::autoload::is_autoload_value(value, symbol_mode) {
        return false;
    }
    nth_list_element(*value, 4).is_some_and(|kind| KeymapMarker::Keymap.is_value(kind, symbol_mode))
}

pub fn get_keymap_in_obarray(
    obarray: &Obarray,
    value: &Value,
    error_if_not_keymap: bool,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    if value.is_nil() {
        return if error_if_not_keymap {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("keymapp"), *value],
            ))
        } else {
            Ok(Value::NIL)
        };
    }

    if is_list_keymap(value, symbol_mode) {
        return Ok(*value);
    }

    if let Some(symbol) = keymap_symbol_id(value, symbol_mode)
        && let Some((_, function)) =
            resolve_indirect_function_by_id_in_obarray(obarray, symbol, symbol_mode)
    {
        if is_list_keymap(&function, symbol_mode) {
            return Ok(function);
        }
        if is_keymap_autoload_form(&function, symbol_mode) && !error_if_not_keymap {
            return Ok(*value);
        }
    }

    if error_if_not_keymap {
        Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("keymapp"), *value],
        ))
    } else {
        Ok(Value::NIL)
    }
}

pub fn maybe_keymap_in_obarray(
    obarray: &Obarray,
    value: &Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    get_keymap_in_obarray(obarray, value, false, symbol_mode)
        .ok()
        .filter(|value| is_list_keymap(value, symbol_mode))
}

/// Strip menu-item wrappers from a keymap binding, mirroring `get_keyelt`
/// in official Emacs `keymap.c`.
///
/// - `(STRING . DEFN)` → `DEFN`  (menu label)
/// - `(STRING . (STRING . DEFN))` → `DEFN`  (menu label + help string)
/// - `(menu-item NAME DEFN ...)` → `DEFN`  (extended menu item)
/// - anything else → returned as-is
pub fn get_keyelt(binding: Value, symbol_mode: SymbolMode) -> Value {
    let mut obj = binding;
    loop {
        if !obj.is_cons() {
            return obj;
        };
        let pair_car = obj.cons_car();
        let pair_cdr = obj.cons_cdr();
        if pair_car.is_string() {
            // (STRING . REST) — strip the menu label
            obj = pair_cdr;
            // Also strip a second string (help string)
            if obj.is_cons() {
                let p2_car = obj.cons_car();
                let p2_cdr = obj.cons_cdr();
                if p2_car.is_string() {
                    obj = p2_cdr;
                }
            }
            continue;
        }
        if KeymapMarker::MenuItem.is_value(pair_car, symbol_mode) {
            // (menu-item NAME DEFN . PROPS) — extract DEFN (third element)
            if pair_cdr.is_cons() {
                let p1_cdr = pair_cdr.cons_cdr();
                if p1_cdr.is_cons() {
                    let p2_car = p1_cdr.cons_car();
                    return p2_car;
                }
            }
            return Value::NIL;
        }
        return obj;
    }
}

pub(crate) fn nth_list_element(mut list: Value, mut index: usize) -> Option<Value> {
    while list.is_cons() {
        let car = list.cons_car();
        if index == 0 {
            return Some(car);
        }
        index -= 1;
        list = list.cons_cdr();
    }
    None
}

pub(crate) fn menu_item_filter(tail: Value, symbol_mode: SymbolMode) -> Option<Value> {
    let mut cursor = tail;
    while cursor.is_cons() {
        let key = cursor.cons_car();
        let rest = cursor.cons_cdr();
        if MenuItemProperty::Filter.is_value(key, symbol_mode) && rest.is_cons() {
            return Some(rest.cons_car());
        }
        cursor = rest;
    }
    None
}

pub fn get_keyelt_runtime(eval: &mut Context, binding: Value, autoload: bool) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let mut object = binding;
    loop {
        if !object.is_cons() {
            return Ok(object);
        }

        let pair_car = object.cons_car();
        let pair_cdr = object.cons_cdr();
        if pair_car.is_string() {
            object = pair_cdr;
            if object.is_cons() && object.cons_car().is_string() {
                object = object.cons_cdr();
            }
            continue;
        }

        if KeymapMarker::MenuItem.is_value(pair_car, symbol_mode) {
            if !pair_cdr.is_cons() {
                return Ok(object);
            }
            let tail = pair_cdr.cons_cdr();
            object = nth_list_element(pair_cdr, 1).unwrap_or(Value::NIL);
            if autoload && let Some(filter) = menu_item_filter(tail, symbol_mode) {
                // GNU applies the filter through `menu_item_eval_property`
                // (src/keyboard.c:8873-8884): `inhibit-redisplay` bound,
                // `error` caught to nil, quit still nonlocal.
                object = eval.eval_menu_item_property(filter, vec![object])?;
            }
            continue;
        }

        return Ok(object);
    }
}

/// Look up a single event in one level of a keymap (no parent following).
///
/// Helper: scans only the entries in the given keymap (not parents).
/// Returns `Some(binding)` if found (even if binding is nil), or
/// `None` if not found. This distinction is critical: an explicit
/// nil binding shadows parent bindings, while "not found" falls through.
///
/// When `t_ok` is true, a `(t . COMMAND)` entry is accepted as a
/// default binding, matching GNU `access_keymap_1`'s `t_ok` parameter.
///
/// GNU `access_keymap_1` accepts both full `(keymap ...)` objects and
/// raw cons spines such as the running `tail` in `help.el:describe-map`.
/// Neomacs must do the same so `lookup-key` works on canonicalized
/// keymap tails during help rendering.
pub fn keymap_binding_spine(keymap: &Value, symbol_mode: SymbolMode) -> Option<Value> {
    if !keymap.is_cons() {
        return None;
    }

    if KeymapMarker::Keymap.is_value(keymap.cons_car(), symbol_mode) {
        return Some(keymap.cons_cdr());
    }

    Some(*keymap)
}

pub(crate) fn maybe_resolve_keyelt(
    binding: Value,
    resolve_keyelt: bool,
    symbol_mode: SymbolMode,
) -> Value {
    if resolve_keyelt {
        get_keyelt(binding, symbol_mode)
    } else {
        binding
    }
}

/// How one keymap walk resolves a raw definition, mirroring the two depths of
/// GNU `get_keyelt`.
///
/// GNU `access_keymap_1` resolves every definition *before* deciding whether it
/// is a prefix keymap to compose with the parent's prefix, so the resolver must
/// run inside the walk.  Resolving after the walk loses the parent composition
/// of a menu-item's filter result: `evil-esc-mode` rebinds `\e` in
/// `input-decode-map` to `(menu-item "" CAPTURED :filter evil-esc)`, and only
/// the composed result still carries the terminal map's `\e[200~`.
///
/// The capability is encoded as the implementor rather than a flag: a walk
/// given `Option<&Obarray>` can only strip indirections, while a walk given
/// `&mut Context` may evaluate a menu-item `:filter` exactly as GNU's
/// `autoload` argument does.  Neither implementor needs a lifetime-carrying
/// adapter struct, so no lifetime annotations appear in signatures.
pub trait KeyeltResolution {
    /// The obarray whose function cells a symbol keymap tail resolves through.
    fn lookup_obarray(&self) -> Option<&Obarray>;
    /// Keep a walk value alive across callbacks until the runtime caller's
    /// root scope ends. Structural walks cannot collect and need no roots.
    fn retain_value(&mut self, _value: Value) {}
    /// Poll for `quit-flag` during runtime spine walks (GNU `maybe_quit ()`
    /// at `src/keymap.c:483`). Structural walks cannot quit.
    fn poll_quit(&mut self) -> Result<(), Flow> {
        Ok(())
    }
    /// GNU `get_keymap (binding, 0, autoload)` returning a scannable
    /// `(keymap ...)` list keymap when `binding` is one or names one
    /// (loading an autoloaded keymap symbol when the resolver has an evaluator).
    fn resolve_keymap(
        &mut self,
        value: Value,
        symbol_mode: SymbolMode,
    ) -> Result<Option<Value>, Flow>;
    /// GNU `KEYMAPP (value)` = `!NILP (get_keymap (value, 0, 0))`: whether
    /// `value` is a keymap or names one (including an unloaded autoload keymap)
    /// without triggering autoload side effects.
    fn is_keymap(&self, value: Value, symbol_mode: SymbolMode) -> bool {
        resolve_keymap_or_autoload(value, self.lookup_obarray(), symbol_mode).is_some()
    }
    /// GNU `get_keyelt (binding, autoload)`.  `resolve_keyelt` is Neo's
    /// existing "strip indirections at all" flag; runtime resolvers evaluate
    /// menu-item filters regardless of it.
    fn resolve(
        &mut self,
        binding: Value,
        resolve_keyelt: bool,
        symbol_mode: SymbolMode,
    ) -> Result<Value, Flow>;
}

/// Structural resolution for walks without an evaluator.
impl KeyeltResolution for Option<&Obarray> {
    fn lookup_obarray(&self) -> Option<&Obarray> {
        *self
    }

    fn resolve_keymap(
        &mut self,
        value: Value,
        symbol_mode: SymbolMode,
    ) -> Result<Option<Value>, Flow> {
        Ok(resolve_keymap(value, *self, symbol_mode))
    }

    fn resolve(
        &mut self,
        binding: Value,
        resolve_keyelt: bool,
        symbol_mode: SymbolMode,
    ) -> Result<Value, Flow> {
        Ok(maybe_resolve_keyelt(binding, resolve_keyelt, symbol_mode))
    }
}

/// Runtime resolution: the borrowed evaluator *is* the resolver.
impl KeyeltResolution for &mut Context {
    fn lookup_obarray(&self) -> Option<&Obarray> {
        Some((**self).obarray())
    }

    /// Retain heap objects in the runtime entrypoint's temporary root scope.
    fn retain_value(&mut self, value: Value) {
        if value.is_heap_object() {
            self.push_specpdl_root(value);
        }
    }

    fn poll_quit(&mut self) -> Result<(), Flow> {
        (**self).maybe_quit()
    }

    /// GNU `get_keymap (value, 0, true)`: resolve cons keymaps, symbol
    /// function chains, and autoloaded keymap symbols, retaining the result.
    fn resolve_keymap(
        &mut self,
        value: Value,
        symbol_mode: SymbolMode,
    ) -> Result<Option<Value>, Flow> {
        if is_list_keymap(&value, symbol_mode) {
            return Ok(Some(value));
        }
        if !value.is_symbol(symbol_mode) {
            return Ok(None);
        }
        let resolved = get_keymap_in_runtime(*self, &value, false, true)?;
        let current_mode = (**self).symbol_mode();
        if is_list_keymap(&resolved, current_mode) {
            self.retain_value(resolved);
            Ok(Some(resolved))
        } else {
            Ok(None)
        }
    }

    /// Keep both the original binding and the filter result alive for the walk.
    fn resolve(
        &mut self,
        binding: Value,
        _resolve_keyelt: bool,
        _symbol_mode: SymbolMode,
    ) -> Result<Value, Flow> {
        self.retain_value(binding);
        let resolved = get_keyelt_runtime(*self, binding, true)?;
        self.retain_value(resolved);
        Ok(resolved)
    }
}

/// The single canonical event index GNU's `access_keymap_1` compares against
/// every entry in a keymap spine.
///
/// Keeping this as a distinct type makes it impossible for recursive member
/// and parent scans to accidentally repeat event-head extraction or modifier
/// canonicalization.  Stored alist keys are already canonicalized by
/// `store_in_keymap`; repairing arbitrary keys while reading would both cost a
/// parse per comparison and diverge from GNU.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeymapLookupEvent(Value);

impl KeymapLookupEvent {
    pub(crate) fn from_event(event: Value, symbol_mode: SymbolMode) -> Self {
        let head = if event.is_cons() {
            event.cons_car()
        } else {
            event
        };
        let head = symbol_mode.unwrap(head);
        let canonical = match head.kind() {
            ValueKind::Symbol(_) => reorder_event_symbol_modifiers(head, SymbolMode::Bare),
            // GNU clears bits above the event representation before scanning
            // (`CHAR_META | (CHAR_META - 1)`, src/keymap.c).
            ValueKind::Fixnum(code) => Value::fixnum(code & (KEY_CHAR_META | (KEY_CHAR_META - 1))),
            _ => head,
        };
        Self(canonical)
    }

    #[doc(hidden)]
    pub fn value(self) -> Value {
        self.0
    }

    #[doc(hidden)]
    pub fn matches_stored_key(self, stored: Value, symbol_mode: SymbolMode) -> bool {
        eq_value_swp(&stored, &self.0, symbol_mode == SymbolMode::Positioned)
    }
}

/// Specific match vs unbound result from scanning one keymap level
/// (`lookup_in_keymap_level_visited`).
enum KeymapLevelHit {
    /// Specific binding (plain command, prefix keymap, or explicit `nil`).
    Specific(Value),
    /// No specific binding found at this level.
    Unbound,
}

/// Outcome of scanning one keymap level, keeping a recorded `(t . DEF)` default
/// separate from specific matches so GNU `access_keymap_1` (`src/keymap.c:375-488`)
/// can continue searching the parent chain / dotted tail before resolving the
/// default via `get_keyelt`.
struct KeymapLevelOutcome {
    hit: KeymapLevelHit,
    t_binding: Option<Value>,
}

fn lookup_in_keymap_level_visited(
    keymap: &Value,
    event: KeymapLookupEvent,
    noinherit: bool,
    mut t_ok: bool,
    resolve_keyelt: bool,
    resolution: &mut dyn KeyeltResolution,
    visited: &mut KeymapVisited,
    symbol_mode: SymbolMode,
) -> Result<KeymapLevelOutcome, Flow> {
    let keymap_bits = keymap.bits();
    if visited.contains(&keymap_bits) {
        // Neomacs termination guard: GNU Emacs has no cycle check in
        // `access_keymap_1` and overflows the C stack on cyclic composed
        // keymaps such as `(fset 'c (list 'keymap 'c 'c))`. Skipping a map
        // already on the active recursion path prevents exponential blowup
        // and stack overflow while still allowing DAG-shared members.
        return Ok(KeymapLevelOutcome {
            hit: KeymapLevelHit::Unbound,
            t_binding: None,
        });
    }
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return Ok(KeymapLevelOutcome {
            hit: KeymapLevelHit::Unbound,
            t_binding: None,
        });
    };
    visited.push(keymap_bits);
    let result = (|| {
        resolution.retain_value(*keymap);
        let mut entries = 0;
        let mut t_binding: Option<Value> = None;
        let mut prefix_binding: Option<Value> = None;
        let mut nil_binding_found = false;
        while cursor.is_cons() {
            if is_list_keymap(&cursor, symbol_mode) {
                break; // parent boundary
            }
            entries += 1;
            if entries > MAX_KEYMAP_SPINE_STEPS {
                break;
            }
            resolution.poll_quit()?;
            let entry_car = cursor.cons_car();
            let entry_cdr = cursor.cons_cdr();

            // Char-table: only look up characters WITHOUT modifier bits.
            // GNU keymap.c:441-450: nil in char-table means unbound;
            // Qt means explicitly nil binding.
            if is_char_table(&entry_car) {
                if let Some(code) = event.value().as_fixnum()
                    && (code & KEY_CHAR_MOD_MASK) == 0
                {
                    let base = code & KEY_CHAR_CODE_MASK;
                    if (0..=0x3FFFFF).contains(&base) {
                        let result = builtin_char_table_range_with_style(
                            &[entry_car, event.value()],
                            None,
                            symbol_mode,
                        )
                        .unwrap_or(Value::NIL);
                        if !result.is_nil() {
                            // Qt in char-table means explicitly nil binding
                            // (shadows parent), matching GNU keymap.c:455-459
                            let val = if eq_value_swp(
                                &result,
                                &Value::T,
                                symbol_mode == SymbolMode::Positioned,
                            ) {
                                Value::NIL
                            } else {
                                result
                            };
                            resolution.retain_value(entry_cdr);
                            let val = resolution.resolve(val, resolve_keyelt, symbol_mode)?;
                            if val.is_nil() {
                                nil_binding_found = true;
                            } else if resolution.is_keymap(val, symbol_mode) {
                                prefix_binding =
                                    Some(accumulate_prefix_keymap(prefix_binding, val, resolution));
                            } else if prefix_binding.is_some() {
                                break;
                            } else {
                                return Ok(KeymapLevelOutcome {
                                    hit: KeymapLevelHit::Specific(val),
                                    t_binding,
                                });
                            }
                        }
                        // nil in char-table means unbound — fall through
                    }
                }
                cursor = entry_cdr;
                continue;
            }

            // Vector element in keymap spine: maps char codes 0..len to
            // bindings by index. Matches GNU keymap.c:431-434.
            if entry_car.is_vector() {
                if let Some(code) = event.value().as_fixnum()
                    && code >= 0
                {
                    let idx = code as usize;
                    let items = entry_car.as_vector_data().unwrap();
                    if idx < items.len() {
                        let val = items.at(idx);
                        resolution.retain_value(entry_cdr);
                        let val = resolution.resolve(val, resolve_keyelt, symbol_mode)?;
                        if val.is_nil() {
                            nil_binding_found = true;
                        } else if resolution.is_keymap(val, symbol_mode) {
                            prefix_binding =
                                Some(accumulate_prefix_keymap(prefix_binding, val, resolution));
                        } else if prefix_binding.is_some() {
                            break;
                        } else {
                            return Ok(KeymapLevelOutcome {
                                hit: KeymapLevelHit::Specific(val),
                                t_binding,
                            });
                        }
                    }
                }
                cursor = entry_cdr;
                continue;
            }

            // Sub-keymap embedded in spine: composed keymaps created by
            // `make-composed-keymap` / `internal-push-keymap` / `set-transient-map`
            // look like (keymap <sub-keymap> ...), where each member may be either
            // a `(keymap ...)` list OR a symbol whose indirect function is a keymap
            // (including an autoloaded keymap symbol).
            //
            // GNU `access_keymap_1` (`src/keymap.c:387, 415-418`) resolves every
            // spine element with `get_keymap (binding, 0, autoload)` and recurses
            // into `access_keymap_1 (submap, idx, t_ok, noinherit, autoload)` so
            // the member is searched WITH its own parent chain and a prefix it
            // shares with that parent is merged before the composed map's own
            // parent is considered.
            let is_symbol_car = entry_car.is_symbol(symbol_mode);
            if is_symbol_car {
                resolution.retain_value(entry_cdr);
            }
            if let Some(submap) = resolution.resolve_keymap(entry_car, symbol_mode)? {
                if !is_symbol_car {
                    resolution.retain_value(entry_cdr);
                }
                if let Some(found) = access_keymap_in_member_visited(
                    &submap,
                    event,
                    noinherit,
                    t_ok,
                    resolve_keyelt,
                    resolution,
                    visited,
                    symbol_mode,
                )? {
                    if found.is_nil() {
                        nil_binding_found = true;
                    } else if resolution.is_keymap(found, symbol_mode) {
                        prefix_binding =
                            Some(accumulate_prefix_keymap(prefix_binding, found, resolution));
                    } else if prefix_binding.is_some() {
                        break;
                    } else {
                        return Ok(KeymapLevelOutcome {
                            hit: KeymapLevelHit::Specific(found),
                            t_binding,
                        });
                    }
                }
                cursor = entry_cdr;
                continue;
            }

            // Alist entry: (EVENT . DEF)
            if entry_car.is_cons() {
                let binding_car = entry_car.cons_car();
                let binding_cdr = entry_car.cons_cdr();
                if event.matches_stored_key(binding_car, symbol_mode) {
                    resolution.retain_value(entry_car);
                    resolution.retain_value(entry_cdr);
                    let val = resolution.resolve(binding_cdr, resolve_keyelt, symbol_mode)?;
                    if val.is_nil() {
                        nil_binding_found = true;
                    } else if resolution.is_keymap(val, symbol_mode) {
                        prefix_binding =
                            Some(accumulate_prefix_keymap(prefix_binding, val, resolution));
                    } else if prefix_binding.is_some() {
                        break;
                    } else {
                        return Ok(KeymapLevelOutcome {
                            hit: KeymapLevelHit::Specific(val),
                            t_binding,
                        });
                    }
                }
                // Check for (t . COMMAND) default binding.
                // GNU `access_keymap_1` (`src/keymap.c:425-429`): when `t_ok`,
                // record the raw `DEF` without running `get_keyelt` yet, clear
                // `t_ok`, and keep scanning both this level and its parent chain.
                if t_ok
                    && eq_value_swp(
                        &binding_car,
                        &Value::T,
                        symbol_mode == SymbolMode::Positioned,
                    )
                {
                    resolution.retain_value(binding_cdr);
                    t_binding = Some(binding_cdr);
                    t_ok = false;
                }
            }

            cursor = entry_cdr;
        }

        // GNU `access_keymap_1` (`src/keymap.c:380-393`): when the spine loop
        // reaches a non-cons dotted tail (without having broken early on a
        // plain command), the `for` condition runs `tail = get_keymap (tail, 0,
        // autoload)` BEFORE seeing `EQ (binding, Qkeymap)` and stopping for
        // `noinherit || NILP (retval)`. Match that autoload side effect here
        // (N9) when `noinherit || nil_binding_found` prevents the caller from
        // resolving the tail itself.
        if !cursor.is_nil() && !cursor.is_cons() && (noinherit || nil_binding_found) {
            let _ = resolution.resolve_keymap(cursor, symbol_mode)?;
        }

        let hit = if let Some(binding) = prefix_binding {
            KeymapLevelHit::Specific(binding)
        } else if nil_binding_found {
            KeymapLevelHit::Specific(Value::NIL)
        } else {
            KeymapLevelHit::Unbound
        };
        Ok(KeymapLevelOutcome { hit, t_binding })
    })();
    visited.pop();
    result
}

/// One member of a composed keymap, searched the way GNU searches it: with its
/// own parent chain, and reporting "no entry here" apart from "an entry that is
/// nil".
///
/// That distinction is why this cannot just call [`list_keymap_access_impl`],
/// which returns nil for both: an explicit nil entry SHADOWS the members and
/// parents that follow, while no entry at all lets them through.
fn access_keymap_in_member_visited(
    member: &Value,
    event: KeymapLookupEvent,
    noinherit: bool,
    t_ok: bool,
    resolve_keyelt: bool,
    resolution: &mut dyn KeyeltResolution,
    visited: &mut KeymapVisited,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    let mut current = *member;
    let mut cur_t_ok = t_ok;
    let mut t_binding: Option<Value> = None;
    let initial_visited_len = visited.len();
    let result = (|| {
        loop {
            resolution.poll_quit()?;
            let current_bits = current.bits();
            if visited.contains(&current_bits) {
                break;
            }
            let outcome = lookup_in_keymap_level_visited(
                &current,
                event,
                noinherit,
                cur_t_ok,
                resolve_keyelt,
                resolution,
                visited,
                symbol_mode,
            )?;
            if let Some(raw_default) = outcome.t_binding {
                t_binding = Some(raw_default);
                cur_t_ok = false;
            }
            match outcome.hit {
                // A prefix keymap merges with whatever the member's parent
                // binds for the same event, passing the updated `cur_t_ok`
                // (`src/keymap.c:398-412`). Only resolve (and potentially
                // autoload) a dotted symbol parent when we need to consult it.
                KeymapLevelHit::Specific(binding) => {
                    if !noinherit && resolution.is_keymap(binding, symbol_mode) {
                        visited.push(current_bits);
                        resolution.retain_value(binding);
                        let parent =
                            get_keymap_tail_parent_resolved(&current, resolution, symbol_mode)?;
                        if !parent.is_nil() {
                            let parent_binding = access_keymap_in_member_visited(
                                &parent,
                                event,
                                false,
                                cur_t_ok,
                                resolve_keyelt,
                                resolution,
                                visited,
                                symbol_mode,
                            )?
                            .unwrap_or(Value::NIL);
                            if let Some(parent_entry) = resolve_parent_prefix_entry(
                                parent_binding,
                                resolution,
                                symbol_mode,
                            )? {
                                let composed = compose_prefix_with_parent_keymap(
                                    &binding,
                                    &parent_entry,
                                    symbol_mode,
                                );
                                resolution.retain_value(composed);
                                return Ok(Some(composed));
                            }
                        }
                    }
                    // Specific binding (including explicit nil) shadows both
                    // remaining parents and any recorded `(t . DEF)` default.
                    return Ok(Some(binding));
                }
                // Nothing specific at this level: keep searching the parent
                // chain / dotted tail while carrying `t_binding` forward
                // (`src/keymap.c:380-393, 425-429`).
                KeymapLevelHit::Unbound => {
                    if noinherit {
                        break;
                    }
                    visited.push(current_bits);
                    let parent =
                        get_keymap_tail_parent_resolved(&current, resolution, symbol_mode)?;
                    if parent.is_nil() {
                        break;
                    }
                    current = parent;
                }
            }
        }
        // GNU `access_keymap_1` (`src/keymap.c:486-487`): no specific binding
        // found anywhere in the parent chain; now resolve the recorded default
        // via `get_keyelt`.
        match t_binding {
            Some(raw_default) => Ok(Some(resolution.resolve(
                raw_default,
                resolve_keyelt,
                symbol_mode,
            )?)),
            None => Ok(None),
        }
    })();
    visited.truncate(initial_visited_len);
    result
}

/// Resolve a parent's binding into a mergeable prefix keymap entry, matching
/// GNU `access_keymap_1` (`parent_entry = get_keymap(..., 0, autoload); if (KEYMAPP(parent_entry))`).
fn resolve_parent_prefix_entry(
    parent_binding: Value,
    resolution: &mut dyn KeyeltResolution,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    if let Some(resolved) = resolution.resolve_keymap(parent_binding, symbol_mode)? {
        return Ok(Some(resolved));
    }
    if resolution.is_keymap(parent_binding, symbol_mode) {
        return Ok(Some(parent_binding));
    }
    Ok(None)
}

/// Get the parent keymap from a keymap (the tail after all alist entries),
/// resolving a dotted symbol tail through `resolution.resolve_keymap` just as
/// GNU `access_keymap_1` (`src/keymap.c:380-414`) does.
pub(crate) fn get_keymap_tail_parent_resolved(
    keymap: &Value,
    resolution: &mut dyn KeyeltResolution,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return Ok(Value::NIL);
    };
    let mut steps = 0usize;
    while cursor.is_cons() {
        if is_list_keymap(&cursor, symbol_mode) {
            return Ok(cursor);
        }
        steps += 1;
        if steps > MAX_KEYMAP_SPINE_STEPS {
            return Ok(Value::NIL);
        }
        cursor = cursor.cons_cdr();
    }
    if !cursor.is_nil() {
        return Ok(resolution
            .resolve_keymap(cursor, symbol_mode)?
            .unwrap_or(Value::NIL));
    }
    Ok(Value::NIL)
}

/// Core event lookup in a keymap, optionally following the parent chain.
///
/// Mirrors GNU Emacs `access_keymap`:
/// - Walks the keymap list scanning bindings (char-tables, alist entries)
/// - When `noinherit` is false: follows parent keymap chain; if a prefix
///   keymap is found, it composes it with prefix keymaps from parent
///   levels to create a proper inheritance chain
/// - When `noinherit` is true: stops at the first parent boundary
/// - When `t_ok` is true: accepts `(t . COMMAND)` default bindings
///
/// An explicit nil binding (e.g. from `define-key m [?b] nil`) shadows
/// parent bindings, matching GNU Emacs behavior where nil != unbound.
pub(crate) fn list_keymap_access(
    keymap: &Value,
    event: &Value,
    noinherit: bool,
    t_ok: bool,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_impl(keymap, event, noinherit, t_ok, true, None, symbol_mode)
}

/// [`list_keymap_access`] with the obarray GNU's `access_keymap_1` resolves a
/// symbol spine tail through (`get_keymap`), for the lookup paths that have one.
pub(crate) fn list_keymap_access_in_obarray(
    keymap: &Value,
    event: &Value,
    noinherit: bool,
    t_ok: bool,
    obarray: &Obarray,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_impl(
        keymap,
        event,
        noinherit,
        t_ok,
        true,
        Some(obarray),
        symbol_mode,
    )
}

pub(crate) fn list_keymap_access_unresolved(
    keymap: &Value,
    event: &Value,
    noinherit: bool,
    t_ok: bool,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_impl(keymap, event, noinherit, t_ok, false, None, symbol_mode)
}

/// Look up ONE event, following a spine tail that names a keymap -- the lookup
/// GNU's `access_keymap` performs. Used by the `lookup-key` paths, which have the
/// obarray in hand; the obarray-less variants above stay structural.
pub fn list_keymap_lookup_one_in_obarray(
    keymap: &Value,
    event: &Value,
    obarray: &Obarray,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_in_obarray(keymap, event, false, false, obarray, symbol_mode)
}

pub fn list_keymap_lookup_one_t_ok_in_obarray(
    keymap: &Value,
    event: &Value,
    obarray: &Obarray,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_in_obarray(keymap, event, false, true, obarray, symbol_mode)
}

pub fn list_keymap_lookup_one_unresolved_in_obarray(
    keymap: &Value,
    event: &Value,
    obarray: &Obarray,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_impl(
        keymap,
        event,
        false,
        false,
        false,
        Some(obarray),
        symbol_mode,
    )
}

/// Resolve a canonical event through member and parent chains, retaining
/// prefix compositions while recursive lookups may execute Lisp callbacks.
pub fn list_keymap_access_with_event(
    keymap: &Value,
    event: KeymapLookupEvent,
    noinherit: bool,
    t_ok: bool,
    resolve_keyelt: bool,
    resolution: &mut dyn KeyeltResolution,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    let mut visited = KeymapVisited::new();
    list_keymap_access_with_event_visited(
        keymap,
        event,
        noinherit,
        t_ok,
        resolve_keyelt,
        resolution,
        &mut visited,
        symbol_mode,
    )
}

fn list_keymap_access_with_event_visited(
    keymap: &Value,
    event: KeymapLookupEvent,
    noinherit: bool,
    t_ok: bool,
    resolve_keyelt: bool,
    resolution: &mut dyn KeyeltResolution,
    visited: &mut KeymapVisited,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    // GNU `access_keymap` (`src/keymap.c:492-497`): thin wrapper over
    // `access_keymap_1` converting `Qunbound` (`None`) to `Qnil`.
    Ok(access_keymap_in_member_visited(
        keymap,
        event,
        noinherit,
        t_ok,
        resolve_keyelt,
        resolution,
        visited,
        symbol_mode,
    )?
    .unwrap_or(Value::NIL))
}

pub(crate) fn list_keymap_access_impl(
    keymap: &Value,
    event: &Value,
    noinherit: bool,
    t_ok: bool,
    resolve_keyelt: bool,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Value {
    let mut resolution = obarray;
    list_keymap_access_with_event(
        keymap,
        KeymapLookupEvent::from_event(*event, symbol_mode),
        noinherit,
        t_ok,
        resolve_keyelt,
        &mut resolution,
        symbol_mode,
    )
    .unwrap_or(Value::NIL)
}

/// Look up a single event in a keymap, following the parent chain.
///
/// This mirrors GNU Emacs `access_keymap` with `noinherit=false, t_ok=false`.
/// When a prefix keymap is found, it is composed with parent prefix
/// keymaps to create a merged keymap that includes all bindings from
/// the entire inheritance chain.
///
/// Returns the binding or `Value::NIL` if not found.
pub fn list_keymap_lookup_one(keymap: &Value, event: &Value, symbol_mode: SymbolMode) -> Value {
    list_keymap_access(keymap, event, false, false, symbol_mode)
}

/// Look up a single event in a keymap without stripping menu-item wrappers.
///
/// This is used by `read-key-sequence` key translation maps.  GNU
/// `access_keymap_keyremap` calls `access_keymap` with autoloading enabled, so
/// menu-item `:filter` properties must be evaluated by the keyboard runtime
/// rather than discarded by the pure keymap lookup layer.
pub fn list_keymap_lookup_one_unresolved(
    keymap: &Value,
    event: &Value,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access_unresolved(keymap, event, false, false, symbol_mode)
}

/// Look up a single event in a keymap without following the parent chain.
///
/// This mirrors GNU Emacs `access_keymap` with `noinherit=true`.
/// Used by `define-key` to only check the current keymap level.
pub fn list_keymap_lookup_one_noinherit(
    keymap: &Value,
    event: &Value,
    symbol_mode: SymbolMode,
) -> Value {
    list_keymap_access(keymap, event, true, false, symbol_mode)
}

/// Accumulate same-level prefixes and retain the new composition until the
/// runtime walk ends, including while later members evaluate their filters.
pub(crate) fn accumulate_prefix_keymap(
    existing: Option<Value>,
    next: Value,
    resolution: &mut dyn KeyeltResolution,
) -> Value {
    let accumulated = match existing {
        Some(current) => compose_prefix_keymaps(&current, &next),
        None => next,
    };
    resolution.retain_value(accumulated);
    accumulated
}

/// Compose prefix keymaps found at the same keymap level.  GNU
/// `access_keymap_1` keeps those as separate embedded members:
/// `(keymap MAP1 MAP2 ...)`.
pub(crate) fn compose_prefix_keymaps(first: &Value, second: &Value) -> Value {
    Value::list(vec![KeymapMarker::Keymap.symbol_value(), *first, *second])
}

/// Compose a direct prefix map with an inherited parent prefix map.  GNU
/// `access_keymap_1` keeps the inherited keymap marker as the tail boundary,
/// just like `make-composed-keymap` in `subr.el`: `(keymap CHILD . PARENT)`.
///
/// This distinction matters for `define-key` on a composed prefix map:
/// `access_keymap(..., noinherit=true)` must stop at the parent boundary so the
/// write goes into CHILD rather than mutating an inherited map.
pub(crate) fn compose_prefix_with_parent_keymap(
    child: &Value,
    parent: &Value,
    symbol_mode: SymbolMode,
) -> Value {
    if is_list_keymap(parent, symbol_mode) {
        Value::cons(
            KeymapMarker::Keymap.symbol_value(),
            Value::cons(*child, *parent),
        )
    } else {
        compose_prefix_keymaps(child, parent)
    }
}

/// One element of a keymap's own spine, classified exactly as GNU
/// `map_keymap_internal` / `access_keymap_1` (keymap.c) classify it.
///
/// A keymap is `(keymap ELEMENT... . TAIL)`, and "element" is an untyped union in
/// Lisp. Re-decoding that union ad-hoc at each call site is how the shapes
/// drift: this scan silently lacked the inline-vector arm that
/// [`list_keymap_for_each_binding_recursive`] had, so a command bound through a
/// vector was invisible to `where-is-internal` even though `lookup-key` found
/// it. Decode the union once, here, and let `match` exhaustiveness oblige every
/// consumer to face every shape.
pub enum KeymapElement {
    /// A key -> binding pair. Sources: a `(KEY . BINDING)` cons, one slot of an
    /// inline vector (key = slot index), or one entry of a char-table (key = a
    /// character, or a `(FROM . TO)` range).
    ///
    /// `value` is normalized like GNU `map_keymap_item`: a `t` value is an
    /// explicit unbinding and is reported as nil.
    Binding { key: Value, value: Value },
    /// A keymap embedded in the spine: a composed submap
    /// (`make-composed-keymap`) or the parent. GNU `map_keymap` treats the two
    /// identically -- recurse into it, then continue with the rest of the spine
    /// -- and both share the enclosing keymap's prefix.
    Submap(Value),
    /// A non-cons dotted spine tail that resolved to a loaded `(keymap ...)`
    /// via `obarray` (GNU `get_keymap (tail, 0, 0)`). Kept distinct from
    /// [`Self::Submap`] because GNU `Fkeymap_prompt` (`src/keymap.c:155-167`)
    /// stops at non-cons tails (`while (CONSP (map))`), whereas `map_keymap` /
    /// `accessible-keymaps` descend into them.
    TailSubmap(Value),
    /// An embedded spine symbol whose function cell is an unloaded
    /// `(autoload ... keymap)` form. GNU `map_keymap(..., autoload=0)` signals
    /// `(wrong-type-argument keymapp SYM)` when descending into a spine member
    /// (`src/keymap.c:590-592`, `get_keymap (XCAR (map), 1, 0)`).
    UnloadedAutoloadSubmap(Value),
    /// A non-cons dotted spine tail whose function cell is an unloaded
    /// `(autoload ... keymap)` form. GNU `map_keymap` (`src/keymap.c:597-598`)
    /// retries tails with `get_keymap (map, 0, autoload)` (`error = 0`), so
    /// non-autoloading walkers like `accessible-keymaps` stop silently without
    /// signaling.
    UnloadedAutoloadTail(Value),
    /// A spine tail that is not a cons and does NOT name a keymap.
    ///
    /// GNU's spine loops retry `get_keymap` on a non-cons tail
    /// (`access_keymap_1`: `(CONSP (tail) || (tail = get_keymap (tail, 0,
    /// autoload), CONSP (tail)))`; `map_keymap`: `if (!CONSP (map)) map =
    /// get_keymap (map, ...)`), so a symbol whose function cell is a keymap
    /// CONTINUES the spine. [`resolve_keymap`] performs exactly that, and the walk
    /// keeps going; this variant reports only what could not be resolved -- a
    /// symbol naming no keymap, or a walk with no obarray to resolve through.
    IndirectTail(Value),
    /// The keymap's prompt string (`make-sparse-keymap` PROMPT).
    Prompt(Value),
}

/// GNU `get_keymap (OBJECT, 0, autoload)` (src/keymap.c): OBJECT as a keymap, or
/// `None` if it is not one.
///
/// A `(keymap . ...)` cons is a keymap outright; anything else is passed through
/// function indirection first, so a SYMBOL whose function cell holds a keymap
/// (`(fset 'my-map (make-sparse-keymap))`, a `defalias` chain, a
/// `define-prefix-command` symbol) resolves to that keymap. This is the one place
/// that question is answered, because GNU asks it from every spine walk --
/// forward lookup, reverse `where-is` scan, `map_keymap` -- and answering it in
/// only some of them makes lookup directions disagree.
///
/// `obarray` is `None` for a purely structural walk; a symbol then stays
/// unresolved rather than being resolved through some other binding of the name.
/// Autoloading (GNU's third argument) is deliberately not performed here: it
/// evaluates Lisp, so it belongs to a context-taking caller.
pub fn resolve_keymap(
    value: Value,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    match resolve_keymap_or_autoload(value, obarray, symbol_mode)? {
        KeymapResolution::Loaded(map) => Some(map),
        // GNU's spine loops retry `get_keymap` and then test CONSP on the
        // result, so an autoload symbol -- returned as itself -- ends the
        // walk exactly like a non-keymap does.
        KeymapResolution::UnloadedAutoload(_) => None,
    }
}

/// The two shapes GNU `get_keymap (OBJECT, 0, 0)` can answer with, kept apart
/// in the type instead of collapsed into one `Value` the caller re-inspects.
pub enum KeymapResolution {
    /// A loaded `(keymap . ...)` list keymap: scannable.
    Loaded(Value),
    /// A SYMBOL whose function cell is an `(autoload FILE DOC INTERACTIVE
    /// keymap)` form that has not been loaded.  GNU's `get_keymap` returns the
    /// symbol itself here: it IS a keymap for listing purposes -- `keymapp`
    /// answers t and `Faccessible_keymaps` reports it as the map a prefix
    /// reaches -- but its bindings cannot be scanned without running Lisp
    /// ("Since we can't run lisp code, we can't scan autoloaded maps.",
    /// keymap.c Faccessible_keymaps).  Only a Context-taking caller such as
    /// `map-keymap` (GNU `map_keymap`, autoload=1) may load and descend, which
    /// is how help.el's describe-map expands e.g. the `C-x C-k` kmacro-keymap
    /// section in a batch session where kmacro.el is not yet loaded.
    UnloadedAutoload(Value),
}

impl KeymapResolution {
    /// The Value GNU's `get_keymap (OBJECT, 0, 0)` returns for this answer:
    /// the list keymap itself, or the autoload symbol standing in for one.
    #[doc(hidden)]
    pub fn as_value(&self) -> Value {
        match self {
            Self::Loaded(value) | Self::UnloadedAutoload(value) => *value,
        }
    }
}

/// GNU `get_keymap (OBJECT, 0, 0)` with both possible keymap answers: a loaded
/// list keymap, or the unloaded-autoload symbol standing for one.  Callers that
/// only ever scan use [`resolve_keymap`]; callers that LIST keymaps the way GNU
/// does (`accessible-keymaps`, `keymapp`) must face both arms.
pub fn resolve_keymap_or_autoload(
    value: Value,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<KeymapResolution> {
    if value.is_nil() {
        return None;
    }
    if is_list_keymap(&value, symbol_mode) {
        return Some(KeymapResolution::Loaded(value));
    }
    let symbol = keymap_symbol_id(&value, symbol_mode)?;
    let (_, function) = resolve_indirect_function_by_id_in_obarray(obarray?, symbol, symbol_mode)?;
    if is_list_keymap(&function, symbol_mode) {
        return Some(KeymapResolution::Loaded(function));
    }
    is_keymap_autoload_form(&function, symbol_mode)
        .then_some(KeymapResolution::UnloadedAutoload(value))
}

/// GNU `map_keymap_item`: a `t` binding shadows lower-precedence keymaps exactly
/// like an explicit nil binding, so it is reported as nil.
pub(crate) fn normalized_binding_value(value: Value, symbol_mode: SymbolMode) -> Value {
    if eq_value_swp(&value, &Value::T, symbol_mode == SymbolMode::Positioned) {
        Value::NIL
    } else {
        value
    }
}

/// Visit the elements of ONE keymap's spine, mirroring GNU
/// `map_keymap_internal`: every binding at this level, in spine order.
///
/// Descent is deliberately *not* performed here -- embedded keymaps are yielded
/// as [`KeymapElement::Submap`] so each consumer keeps its own policy. A
/// single-level scan ignores them; a `map_keymap`-style walk recurses into them
/// at the same prefix (they share this keymap's prefix). Elements that match none
/// of GNU's cases are skipped, as GNU skips them.
pub fn for_each_keymap_element<F>(
    keymap: &Value,
    obarray: Option<&Obarray>,
    mut f: F,
    symbol_mode: SymbolMode,
) where
    F: FnMut(KeymapElement),
{
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return;
    };
    let mut steps = 0usize;
    while cursor.is_cons() {
        steps += 1;
        if steps > MAX_KEYMAP_SPINE_STEPS {
            return;
        }
        // The spine tail is itself a keymap (the classic parent). Everything
        // remaining lives inside it, so hand it over and stop walking this level.
        if is_list_keymap(&cursor, symbol_mode) {
            f(KeymapElement::Submap(cursor));
            return;
        }

        let element = cursor.cons_car();
        let rest = cursor.cons_cdr();

        match resolve_keymap_or_autoload(element, obarray, symbol_mode) {
            Some(KeymapResolution::Loaded(submap)) => {
                // A composed submap (either inline `(keymap ...)` or a symbol
                // naming a keymap). GNU `map_keymap` recurses into it and then
                // continues with the rest of the spine, so do not stop here.
                f(KeymapElement::Submap(submap));
            }
            Some(KeymapResolution::UnloadedAutoload(sym)) => {
                f(KeymapElement::UnloadedAutoloadSubmap(sym));
            }
            None if neovm_text::emacs_core::chartable::is_char_table(&element) => {
                neovm_text::emacs_core::chartable::for_each_non_nil_char_table_run_with_symbols(
                    &element,
                    |key, value| {
                        f(KeymapElement::Binding {
                            key,
                            value: normalized_binding_value(value, symbol_mode),
                        });
                    },
                    symbol_mode,
                );
            }
            None if element.is_vector() => {
                // An inline vector indexes bindings by character code. GNU reports
                // every slot, empty ones included.
                if let Some(items) = element.as_vector_data() {
                    for (index, binding) in items.iter().enumerate() {
                        f(KeymapElement::Binding {
                            key: Value::fixnum(index as i64),
                            value: normalized_binding_value(binding, symbol_mode),
                        });
                    }
                }
            }
            None if element.is_cons() => {
                f(KeymapElement::Binding {
                    key: element.cons_car(),
                    value: normalized_binding_value(element.cons_cdr(), symbol_mode),
                });
            }
            None if element.is_string() => {
                f(KeymapElement::Prompt(element));
            }
            None => {}
        }

        cursor = rest;
    }

    // A non-nil, non-cons spine tail is a dotted parent boundary. Emit
    // `TailSubmap` / `UnloadedAutoloadTail` so consumers can apply GNU's
    // tail-specific policies (`accessible-keymaps` does not error on an
    // unloaded autoload tail, `keymap-prompt` stops at non-cons tails).
    if !cursor.is_nil() {
        match resolve_keymap_or_autoload(cursor, obarray, symbol_mode) {
            Some(KeymapResolution::Loaded(resolved)) => {
                f(KeymapElement::TailSubmap(resolved));
            }
            Some(KeymapResolution::UnloadedAutoload(sym)) => {
                f(KeymapElement::UnloadedAutoloadTail(sym));
            }
            None => {
                f(KeymapElement::IndirectTail(cursor));
            }
        }
    }
}

/// Iterate over all bindings in a keymap (not following parent or submaps).
/// Calls `f(event, def)` for each binding.
///
/// `obarray` resolves a spine tail that names a keymap (GNU `get_keymap`); pass
/// `None` for a purely structural walk, which then stops at such a tail.
pub fn list_keymap_for_each_binding<F>(
    keymap: &Value,
    obarray: Option<&Obarray>,
    mut f: F,
    symbol_mode: SymbolMode,
) where
    F: FnMut(Value, Value),
{
    for_each_keymap_element(
        keymap,
        obarray,
        |element| match element {
            KeymapElement::Binding { key, value } => f(key, value),
            // Single-level by contract: descent, and the prefix bookkeeping it
            // needs, belong to the caller.
            KeymapElement::Submap(_)
            | KeymapElement::TailSubmap(_)
            | KeymapElement::UnloadedAutoloadSubmap(_)
            | KeymapElement::UnloadedAutoloadTail(_)
            | KeymapElement::IndirectTail(_)
            | KeymapElement::Prompt(_) => {}
        },
        symbol_mode,
    );
}

/// Iterate over all bindings in a keymap and its embedded/parent keymaps.
///
/// This mirrors GNU `map_keymap`, which descends into embedded keymaps before
/// continuing with the rest of the spine, then follows parent keymaps.  It is
/// the shape used by `map_keymap_canonical` after `keymap-canonicalize` when
/// building menu bars, where major modes such as Org store their menu-bar
/// prefix as `(keymap (keymap ...) (keymap ...))`.
pub fn list_keymap_for_each_binding_recursive<F>(
    keymap: &Value,
    obarray: Option<&Obarray>,
    mut f: F,
    symbol_mode: SymbolMode,
) where
    F: FnMut(Value, Value),
{
    fn walk<F>(
        keymap: &Value,
        obarray: Option<&Obarray>,
        f: &mut F,
        visited: &mut KeymapVisited,
        symbol_mode: SymbolMode,
    ) where
        F: FnMut(Value, Value),
    {
        let bits = keymap.bits();
        if visited.contains(&bits) {
            return;
        }
        visited.push(bits);
        for_each_keymap_element(
            keymap,
            obarray,
            |element| match element {
                KeymapElement::Binding { key, value } => f(key, value),
                KeymapElement::Submap(submap) | KeymapElement::TailSubmap(submap) => {
                    walk(&submap, obarray, f, visited, symbol_mode)
                }
                KeymapElement::UnloadedAutoloadSubmap(_)
                | KeymapElement::UnloadedAutoloadTail(_)
                | KeymapElement::IndirectTail(_)
                | KeymapElement::Prompt(_) => {}
            },
            symbol_mode,
        );
        visited.pop();
    }

    let mut visited = KeymapVisited::new();
    walk(keymap, obarray, &mut f, &mut visited, symbol_mode);
}

/// Like [`list_keymap_for_each_binding_recursive`], but signals
/// `(wrong-type-argument keymapp SYM)` when descending into an unloaded
/// autoloaded spine member symbol, matching GNU `map_keymap(..., autoload=0)`
/// (`src/keymap.c:592`, `get_keymap (XCAR (map), 1, 0)`), while silently
/// stopping at an unloaded autoload dotted tail (`src/keymap.c:598`,
/// `get_keymap (map, 0, 0)`).
pub fn try_list_keymap_for_each_binding_recursive<F>(
    keymap: &Value,
    obarray: Option<&Obarray>,
    mut f: F,
    symbol_mode: SymbolMode,
) -> Result<(), Flow>
where
    F: FnMut(Value, Value),
{
    fn walk<F>(
        keymap: &Value,
        obarray: Option<&Obarray>,
        f: &mut F,
        visited: &mut KeymapVisited,
        symbol_mode: SymbolMode,
    ) -> Result<(), Flow>
    where
        F: FnMut(Value, Value),
    {
        let bits = keymap.bits();
        if visited.contains(&bits) {
            return Ok(());
        }
        visited.push(bits);
        let mut error: Option<Flow> = None;
        for_each_keymap_element(
            keymap,
            obarray,
            |element| {
                if error.is_some() {
                    return;
                }
                match element {
                    KeymapElement::Binding { key, value } => f(key, value),
                    KeymapElement::Submap(submap) | KeymapElement::TailSubmap(submap) => {
                        if let Err(err) = walk(&submap, obarray, f, visited, symbol_mode) {
                            error = Some(err);
                        }
                    }
                    KeymapElement::UnloadedAutoloadSubmap(sym) => {
                        error = Some(signal(
                            LispCondition::WrongTypeArgument,
                            vec![Value::symbol("keymapp"), sym],
                        ));
                    }
                    KeymapElement::UnloadedAutoloadTail(_)
                    | KeymapElement::IndirectTail(_)
                    | KeymapElement::Prompt(_) => {}
                }
            },
            symbol_mode,
        );
        visited.pop();
        match error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    let mut visited = KeymapVisited::new();
    walk(keymap, obarray, &mut f, &mut visited, symbol_mode)
}

/// Guard against a circular keymap spine (a `setcdr`-built cycle).
pub(crate) const MAX_KEYMAP_SPINE_STEPS: usize = 100_000;

/// Global keymap content-mutation epoch.
///
/// Bumped at the `define-key`, `set-keymap-parent`, and keymap-autoload
/// function-cell mutation (`note_keymap_autoload_function_mutation`)
/// chokepoints so caches whose contract requires immediate keymap-content
/// freshness (for example the interactive-spec command cache and the
/// `where-is-internal` reverse index) can reject an old projection.
///
/// Same caveat as `SYNTAX_TABLE_MUTATION_EPOCH`: keymaps are ordinary
/// conses, so raw `setcdr` surgery bypasses this. Consumers must opt into
/// this epoch only when their own freshness contract calls for eager mutation
/// tracking; GNU's frame menu-bar cache intentionally does not.
static KEYMAP_MUTATION_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Generation of keymap contents observed by a derived-data cache.
///
/// Keeping this distinct from unrelated counters prevents a cache from being
/// accidentally keyed by (for example) a redisplay generation merely because
/// both happen to be represented by `u64`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeymapMutationEpoch(u64);

impl KeymapMutationEpoch {
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Current keymap mutation epoch (see [`KEYMAP_MUTATION_EPOCH`]).
pub fn keymap_mutation_epoch() -> KeymapMutationEpoch {
    KeymapMutationEpoch(KEYMAP_MUTATION_EPOCH.load(std::sync::atomic::Ordering::Relaxed))
}

/// Record a keymap content mutation. Over-invalidation is harmless, so
/// callers may bump before knowing whether the mutation succeeds.
pub fn note_keymap_mutation() {
    KEYMAP_MUTATION_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Runtime selection installed by GNU's `use-global-map`.
///
/// This is intentionally distinct from the Lisp variable `global-map`.
/// Dynamically binding or assigning that variable does not select a new map;
/// only `use-global-map` changes the runtime selection.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum GlobalMapSelection {
    #[default]
    Uninitialized,
    Selected(Value),
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SelectedGlobalMap {
    selection: GlobalMapSelection,
}

impl SelectedGlobalMap {
    pub fn from_dump(value: Value) -> Option<Self> {
        if value.is_nil() {
            Some(Self::default())
        } else if is_list_keymap(&value, SymbolMode::Bare) {
            Some(Self {
                selection: GlobalMapSelection::Selected(value),
            })
        } else {
            None
        }
    }

    pub fn value(self) -> Value {
        match self.selection {
            GlobalMapSelection::Uninitialized => Value::NIL,
            GlobalMapSelection::Selected(value) => value,
        }
    }

    pub fn select(&mut self, value: Value, symbol_mode: SymbolMode) {
        assert!(
            is_list_keymap(&value, symbol_mode),
            "SelectedGlobalMap requires a resolved keymap"
        );
        self.selection = GlobalMapSelection::Selected(value);
    }
}

// Key events
// ---------------------------------------------------------------------------

/// A key event — a single keystroke with optional modifiers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeyEvent {
    /// A regular character with modifiers.
    Char {
        code: char,
        ctrl: bool,
        meta: bool,
        shift: bool,
        super_: bool,
        hyper: bool,
        alt: bool,
    },
    /// A named function/special key (e.g. "return", "backspace", "f1").
    Function {
        name: SymId,
        ctrl: bool,
        meta: bool,
        shift: bool,
        super_: bool,
        hyper: bool,
        alt: bool,
    },
}

impl KeyEvent {
    /// Extract the keyboard modifiers carried by this key event.
    pub fn modifiers(&self) -> super::keyboard::Modifiers {
        match *self {
            Self::Char {
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
                ..
            }
            | Self::Function {
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
                ..
            } => super::keyboard::Modifiers {
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Conversion from keyboard::KeyEvent → keymap::KeyEvent
// ---------------------------------------------------------------------------

// Conversion from keyboard::KeyEvent → keymap::KeyEvent
// ---------------------------------------------------------------------------

/// GNU carries `alt_modifier' as a distinct bit (src/event.h), and the NS
/// modifier policy cooks Option to either `meta' or `alt'
/// (`parse_solitary_modifier', src/keyboard.c:7917), so the frontend's alt
/// modifier must survive this conversion instead of being dropped.
impl From<super::keyboard::KeyEvent> for KeyEvent {
    fn from(ke: super::keyboard::KeyEvent) -> Self {
        use super::keyboard::{Key, NamedKey};
        match ke.key {
            Key::Char(c) => KeyEvent::Char {
                code: c,
                ctrl: ke.modifiers.ctrl,
                meta: ke.modifiers.meta,
                shift: ke.modifiers.shift,
                super_: ke.modifiers.super_,
                hyper: ke.modifiers.hyper,
                alt: ke.modifiers.alt,
            },
            Key::Named(named) => {
                let name = match named {
                    NamedKey::Escape => "escape",
                    NamedKey::Return => "return",
                    NamedKey::Tab => "tab",
                    NamedKey::Backspace => "backspace",
                    NamedKey::Delete => "delete",
                    NamedKey::Insert => "insert",
                    NamedKey::Home => "home",
                    NamedKey::End => "end",
                    NamedKey::PageUp => "prior",
                    NamedKey::PageDown => "next",
                    NamedKey::Left => "left",
                    NamedKey::Right => "right",
                    NamedKey::Up => "up",
                    NamedKey::Down => "down",
                    NamedKey::F(n) => {
                        return KeyEvent::Function {
                            name: intern(&format!("f{}", n)),
                            ctrl: ke.modifiers.ctrl,
                            meta: ke.modifiers.meta,
                            shift: ke.modifiers.shift,
                            super_: ke.modifiers.super_,
                            hyper: ke.modifiers.hyper,
                            alt: ke.modifiers.alt,
                        };
                    }
                };
                KeyEvent::Function {
                    name: intern(name),
                    ctrl: ke.modifiers.ctrl,
                    meta: ke.modifiers.meta,
                    shift: ke.modifiers.shift,
                    super_: ke.modifiers.super_,
                    hyper: ke.modifiers.hyper,
                    alt: ke.modifiers.alt,
                }
            }
            // A function key that already carries its symbol — the misc and
            // XF86 blocks, and the reserved identities for native keys with no
            // keysym.  GNU interns the same symbol (`modify_event_symbol`), so
            // `[undo]`, `[XF86Back]` and `[key-16777215]` are ordinary
            // bindable events.
            Key::Function(name) => KeyEvent::Function {
                name: intern(&name),
                ctrl: ke.modifiers.ctrl,
                meta: ke.modifiers.meta,
                shift: ke.modifiers.shift,
                super_: ke.modifiers.super_,
                hyper: ke.modifiers.hyper,
                alt: ke.modifiers.alt,
            },
            Key::SystemKeysym { fallback_name, .. } => KeyEvent::Function {
                name: intern(fallback_name.as_ref()),
                ctrl: ke.modifiers.ctrl,
                meta: ke.modifiers.meta,
                shift: ke.modifiers.shift,
                super_: ke.modifiers.super_,
                hyper: ke.modifiers.hyper,
                alt: ke.modifiers.alt,
            },
        }
    }
}

/// Convert a `KeyEvent` to an Emacs event value (integer with modifier bits, or symbol).
///
/// For Ctrl + ASCII letter, produce the control character code (1-26)
/// instead of using the CTRL modifier bit.  This matches GNU Emacs
/// `MAKE_CTRL_CHAR` normalization: C-a=1, C-b=2, ..., C-z=26,
/// C-@=0, C-[=27, C-\=28, C-]=29, C-^=30, C-_=31.
pub fn key_event_to_emacs_event(event: &KeyEvent) -> Value {
    match event {
        KeyEvent::Char {
            code,
            ctrl,
            meta,
            shift,
            super_,
            hyper,
            alt,
        } => {
            let mut bits: i64;
            if *ctrl {
                let c = *code as u32;
                // GNU Emacs MAKE_CTRL_CHAR normalization: for characters
                // that have a natural control character, fold into 0-31
                // without the CTRL modifier bit.
                let ctrl_char = match c {
                    // a-z → 1-26
                    0x61..=0x7A => Some(c - 0x60),
                    // A-Z → 1-26  (same as lowercase)
                    0x41..=0x5A => Some(c - 0x40),
                    // @ → 0 (NUL)
                    0x40 => Some(0),
                    // [ → 27 (ESC)
                    0x5B => Some(27),
                    // \ → 28
                    0x5C => Some(28),
                    // ] → 29
                    0x5D => Some(29),
                    // ^ → 30
                    0x5E => Some(30),
                    // _ → 31
                    0x5F => Some(31),
                    // Note: Space (0x20) is NOT folded to 0 by GNU make_ctrl_char
                    // (src/keyboard.c:2178-2213); C-SPC keeps ctrl_modifier + 0x20
                    // so [?\C- ] and [?\C-\s- ] resolve in key-binding and GUI input.
                    _ => None,
                };
                if let Some(cc) = ctrl_char {
                    bits = cc as i64;
                } else {
                    bits = *code as i64;
                    bits |= KEY_CHAR_CTRL;
                }
            } else {
                bits = *code as i64;
            }
            if *meta {
                bits |= KEY_CHAR_META;
            }
            if *shift {
                bits |= KEY_CHAR_SHIFT;
            }
            if *super_ {
                bits |= KEY_CHAR_SUPER;
            }
            if *hyper {
                bits |= KEY_CHAR_HYPER;
            }
            if *alt {
                bits |= KEY_CHAR_ALT;
            }
            Value::fixnum(bits)
        }
        KeyEvent::Function { name, .. } => {
            let mut sym = String::new();
            event.modifiers().push_prefix(&mut sym);
            sym.push_str(resolve_sym(*name));
            Value::from_sym_id(intern(&sym))
        }
    }
}

/// Convert an Emacs event value to a `KeyEvent`.
///
/// Recognizes control characters (0-31) and decomposes them into
/// the corresponding letter with ctrl=true.
pub fn emacs_event_to_key_event(event: &Value) -> Option<KeyEvent> {
    match event.kind() {
        ValueKind::Fixnum(code) => {
            let base = code & KEY_CHAR_CODE_MASK;
            let has_ctrl_bit = (code & KEY_CHAR_CTRL) != 0;
            let meta = (code & KEY_CHAR_META) != 0;
            let shift = (code & KEY_CHAR_SHIFT) != 0;
            let super_ = (code & KEY_CHAR_SUPER) != 0;
            let hyper = (code & KEY_CHAR_HYPER) != 0;
            let alt = (code & KEY_CHAR_ALT) != 0;

            // Decompose control characters (0-31) back to letter + ctrl
            if !has_ctrl_bit && (0..=31).contains(&base) {
                let (ch, ctrl) = match base {
                    0 => ('@', true), // NUL → C-@
                    1..=26 => {
                        // 1-26 → C-a through C-z
                        let c = char::from_u32((base + 0x60) as u32)?;
                        (c, true)
                    }
                    27 => ('\u{1b}', false), // ESC → literal escape prefix char
                    28 => ('\\', true),      // C-\
                    29 => (']', true),       // C-]
                    30 => ('^', true),       // C-^
                    31 => ('_', true),       // C-_
                    _ => unreachable!(),
                };
                Some(KeyEvent::Char {
                    code: ch,
                    ctrl,
                    meta,
                    shift,
                    super_,
                    hyper,
                    alt,
                })
            } else {
                let ch = char::from_u32(base as u32)?;
                Some(KeyEvent::Char {
                    code: ch,
                    ctrl: has_ctrl_bit,
                    meta,
                    shift,
                    super_,
                    hyper,
                    alt,
                })
            }
        }
        ValueKind::Symbol(id) => {
            let name = resolve_sym(id);
            // Parse modifier prefixes
            let mut rest = name;
            let mut ctrl = false;
            let mut meta = false;
            let mut shift = false;
            let mut super_ = false;
            let mut hyper = false;
            let mut alt = false;
            loop {
                if let Some(r) = rest.strip_prefix("C-") {
                    ctrl = true;
                    rest = r;
                    continue;
                }
                if let Some(r) = rest.strip_prefix("M-") {
                    meta = true;
                    rest = r;
                    continue;
                }
                if let Some(r) = rest.strip_prefix("S-") {
                    shift = true;
                    rest = r;
                    continue;
                }
                if let Some(r) = rest.strip_prefix("s-") {
                    super_ = true;
                    rest = r;
                    continue;
                }
                if let Some(r) = rest.strip_prefix("H-") {
                    hyper = true;
                    rest = r;
                    continue;
                }
                if let Some(r) = rest.strip_prefix("A-") {
                    alt = true;
                    rest = r;
                    continue;
                }
                break;
            }
            // If single char, return Char event
            let mut chars = rest.chars();
            if let Some(ch) = chars.next()
                && chars.next().is_none()
            {
                return Some(KeyEvent::Char {
                    code: ch,
                    ctrl,
                    meta,
                    shift,
                    super_,
                    hyper,
                    alt,
                });
            }
            // Otherwise it's a function key
            Some(KeyEvent::Function {
                name: intern(rest),
                ctrl,
                meta,
                shift,
                super_,
                hyper,
                alt,
            })
        }
        _ => None,
    }
}

/// Read-only variable and buffer context for keymap lookups that consult
/// buffer-capable state variables such as `meta-prefix-char`.
#[derive(Clone, Copy)]
pub struct KeymapLookupEnv<'a> {
    pub vars: VariableView<'a>,
    pub buffer: Option<&'a neovm_edit::buffer::Buffer>,
}

impl<'a> KeymapLookupEnv<'a> {
    pub fn new(vars: VariableView<'a>, buffer: Option<&'a neovm_edit::buffer::Buffer>) -> Self {
        Self { vars, buffer }
    }

    pub fn for_context(ctx: &'a Context) -> Self {
        Self {
            vars: ctx.variables(),
            buffer: ctx.edit.buffers.current_buffer(),
        }
    }
}

/// GNU `DEFVAR_LISP` keymap state variables that may hold buffer-local
/// bindings (`setq-local` / `make-local-variable`).
///
/// Separate from the terminal-local [`KeyboardVariable`]s at the type level so
/// callers must supply a target buffer (or `Context`) and can never silently
/// bypass buffer-local storage.
#[derive(Clone, Copy, Debug, Eq, PartialEq, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum KeymapBufferVariable {
    EmulationModeMapAlists,
    MetaPrefixChar,
    MinorModeMapAlist,
    MinorModeOverridingMapAlist,
    OverridingLocalMap,
    OverridingLocalMapMenuFlag,
}

impl KeymapBufferVariable {
    pub fn symbol_id(self) -> SymId {
        use std::sync::OnceLock;

        static EMULATION_MODE_MAP_ALISTS: OnceLock<SymId> = OnceLock::new();
        static META_PREFIX_CHAR: OnceLock<SymId> = OnceLock::new();
        static MINOR_MODE_MAP_ALIST: OnceLock<SymId> = OnceLock::new();
        static MINOR_MODE_OVERRIDING_MAP_ALIST: OnceLock<SymId> = OnceLock::new();
        static OVERRIDING_LOCAL_MAP: OnceLock<SymId> = OnceLock::new();
        static OVERRIDING_LOCAL_MAP_MENU_FLAG: OnceLock<SymId> = OnceLock::new();

        match self {
            Self::EmulationModeMapAlists => {
                *EMULATION_MODE_MAP_ALISTS.get_or_init(|| intern(self.into()))
            }
            Self::MetaPrefixChar => *META_PREFIX_CHAR.get_or_init(|| intern(self.into())),
            Self::MinorModeMapAlist => *MINOR_MODE_MAP_ALIST.get_or_init(|| intern(self.into())),
            Self::MinorModeOverridingMapAlist => {
                *MINOR_MODE_OVERRIDING_MAP_ALIST.get_or_init(|| intern(self.into()))
            }
            Self::OverridingLocalMap => *OVERRIDING_LOCAL_MAP.get_or_init(|| intern(self.into())),
            Self::OverridingLocalMapMenuFlag => {
                *OVERRIDING_LOCAL_MAP_MENU_FLAG.get_or_init(|| intern(self.into()))
            }
        }
    }

    /// Read this variable in `buffer` (local binding first, then dynamic/global).
    pub fn value_in_buffer(
        self,
        vars: VariableView<'_>,
        buffer: Option<&neovm_edit::buffer::Buffer>,
    ) -> Option<Value> {
        vars.value_in_buffer(buffer, self.symbol_id())
    }

    /// Read this variable in `buffer_id` (local binding first, then dynamic/global).
    pub fn value_in_buffer_id(
        self,
        vars: VariableView<'_>,
        buffers: &neovm_edit::buffer::BufferManager,
        buffer_id: Option<neovm_edit::buffer::BufferId>,
    ) -> Option<Value> {
        let buffer = buffer_id.and_then(|id| buffers.get(id));
        self.value_in_buffer(vars, buffer)
    }

    /// Read this variable in `ctx`'s current buffer.
    pub fn value_in_current_buffer(self, ctx: &Context) -> Option<Value> {
        self.value_in_buffer(ctx.variables(), ctx.edit.buffers.current_buffer())
    }
}

/// Whether `current-active-maps` obeys `overriding-local-map` and
/// `overriding-terminal-local-map` (GNU `Fcurrent_active_maps`'s `OLP` arg).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OverridingMapPolicy {
    /// Ignore overriding maps (GNU `olp = nil`, e.g. `where-is-internal` and
    /// menu-bar lookup when `overriding-local-map-menu-flag` is nil).
    Ignore,
    /// Obey overriding maps (GNU `olp = t`, e.g. `key-binding`, command
    /// dispatch, and `(current-active-maps t)`).
    Obey,
}

impl From<bool> for OverridingMapPolicy {
    fn from(obey: bool) -> Self {
        if obey { Self::Obey } else { Self::Ignore }
    }
}

/// `KVAR (current_kboard, Voverriding_terminal_local_map)`, read once by the
/// caller that has the [`Context`] (`src/keymap.c:1701`, `1715`): C code
/// consults the keyboard input comes from, not the selected frame's.
#[derive(Clone, Copy, Debug)]
struct TerminalLocalOverride(Option<Value>);

impl TerminalLocalOverride {
    fn of_current_kboard(ctx: &Context) -> Self {
        Self(ctx.kvar(
            ctx.current_kboard(),
            KeyboardVariable::OverridingTerminalLocalMap,
        ))
    }
}

/// Mutually-exclusive overriding map state resolved by GNU `Fcurrent_active_maps`
/// (`src/keymap.c:1697-1703`, `1780-1781`).
#[derive(Clone, Copy, Debug)]
enum ActiveOverridingMap {
    None,
    /// `overriding-terminal-local-map` takes precedence over
    /// `overriding-local-map` and stacks ahead of position/minor/local/global maps.
    TerminalLocal(Value),
    /// `overriding-local-map` replaces position, minor-mode, and buffer-local
    /// maps, leaving only `(overriding-local-map global-map)`.
    BufferLocal(Value),
}

impl ActiveOverridingMap {
    fn resolve(
        policy: OverridingMapPolicy,
        terminal_local: TerminalLocalOverride,
        vars: VariableView<'_>,
        buffers: &neovm_edit::buffer::BufferManager,
        target_buffer_id: Option<neovm_edit::buffer::BufferId>,
    ) -> Self {
        match policy {
            OverridingMapPolicy::Ignore => Self::None,
            OverridingMapPolicy::Obey => {
                if let Some(terminal_map) = terminal_local.0.filter(|value| !value.is_nil()) {
                    return Self::TerminalLocal(terminal_map);
                }
                if let Some(local_override) = KeymapBufferVariable::OverridingLocalMap
                    .value_in_buffer_id(vars, buffers, target_buffer_id)
                    .filter(|value| !value.is_nil())
                {
                    return Self::BufferLocal(local_override);
                }
                Self::None
            }
        }
    }
}

/// GNU's buffer-local-or-global variable read for a keymap state variable.
///
/// Prefers the exact buffer's local slot (via `VariableView::value_in_buffer`),
/// then the dynamic/global value.
pub fn dynamic_buffer_or_global_symbol_value_by_sym_id_in_state(
    vars: VariableView<'_>,
    _dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
    sym_id: SymId,
) -> Option<Value> {
    let buffer = buffer_id.and_then(|id| buffers.get(id));
    vars.value_in_buffer(buffer, sym_id)
}

#[derive(Clone, Copy, Debug)]
pub struct ActiveKeyBindingResolution {
    pub lookup: Value,
    pub binding: Value,
}

/// Whether `(t . BINDING)` entries participate in active keymap lookup.
///
/// GNU's command reader always accepts these catch-all bindings, while Lisp
/// inspection APIs such as `key-binding` expose an `ACCEPT-DEFAULT` argument.
/// Keeping those two modes distinct in the type system prevents command
/// dispatch from accidentally inheriting the inspection API's default.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DefaultBindingMode {
    Ignore,
    Accept,
}

impl DefaultBindingMode {
    pub(crate) fn accepts_default(self) -> bool {
        matches!(self, Self::Accept)
    }
}

impl From<bool> for DefaultBindingMode {
    fn from(accept_default: bool) -> Self {
        if accept_default {
            Self::Accept
        } else {
            Self::Ignore
        }
    }
}

/// Resolve one event with callback-safe roots bounded to this walk, including
/// recursive members, inherited prefixes and nonlocal callback exits.
pub fn list_keymap_lookup_one_runtime(
    ctx: &mut Context,
    keymap: &Value,
    event: &Value,
    t_ok: bool,
) -> Result<Value, Flow> {
    let mut symbol_mode = ctx.symbol_mode();
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(*keymap);
    ctx.push_specpdl_root(*event);
    let result = (|| {
        let mut resolution = &mut *ctx;
        let mut map = *keymap;
        let mut event = KeymapLookupEvent::from_event(*event, symbol_mode);
        if let Some(code) = event.value().as_fixnum()
            && code & KEY_CHAR_META != 0
        {
            // GNU access_keymap_1 resolves the Meta prefix on the composed
            // map first, including any higher-precedence command.
            let variable = KeymapBufferVariable::MetaPrefixChar;
            let mut prefix = variable
                .value_in_current_buffer(resolution)
                .and_then(|value| value.as_fixnum())
                .unwrap_or(KEY_META_PREFIX_CHAR_DEFAULT);
            if prefix & KEY_CHAR_META != 0 {
                prefix = KEY_META_PREFIX_CHAR_DEFAULT;
                resolution.assign_by_id(variable.symbol_id(), Value::fixnum(prefix));
            }
            let binding = list_keymap_access_with_event(
                &map,
                KeymapLookupEvent::from_event(Value::fixnum(prefix), symbol_mode),
                false,
                t_ok,
                true,
                &mut resolution,
                symbol_mode,
            )?;
            // A prefix filter or autoload can change how symbols are read.
            symbol_mode = resolution.symbol_mode();
            if let Some(prefix_map) = resolution.resolve_keymap(binding, symbol_mode)? {
                map = prefix_map;
                event = KeymapLookupEvent(Value::fixnum(code & !KEY_CHAR_META));
            } else if t_ok {
                event = KeymapLookupEvent(Value::T);
            } else {
                return Ok(Value::NIL);
            }
            symbol_mode = resolution.symbol_mode();
        }
        list_keymap_access_with_event(&map, event, false, t_ok, true, &mut resolution, symbol_mode)
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

pub fn expand_meta_prefix_char_events_in_obarray(
    vars: VariableView<'_>,
    buffer: Option<&neovm_edit::buffer::Buffer>,
    events: &[Value],
    symbol_mode: SymbolMode,
) -> Option<Vec<Value>> {
    let meta_prefix = KeymapBufferVariable::MetaPrefixChar
        .value_in_buffer(vars, buffer)
        .and_then(|v| v.as_fixnum())?;

    let mut changed = false;
    let mut expanded = Vec::with_capacity(events.len() + 1);
    for event in events {
        match symbol_mode.unwrap(*event).kind() {
            ValueKind::Fixnum(code) if (code & KEY_CHAR_META) != 0 => {
                changed = true;
                expanded.push(Value::fixnum(meta_prefix));
                expanded.push(Value::fixnum(code & !KEY_CHAR_META));
            }
            _ => expanded.push(*event),
        }
    }

    changed.then_some(expanded)
}

pub fn resolve_prefix_keymap_binding_in_obarray(
    obarray: &Obarray,
    binding: &Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    if is_list_keymap(binding, symbol_mode) {
        return Some(*binding);
    }
    maybe_keymap_in_obarray(obarray, binding, symbol_mode)
}

pub fn lookup_key_in_obarray(
    obarray: &Obarray,
    keymap: &Value,
    events: &[Value],
    t_ok: bool,
    symbol_mode: SymbolMode,
) -> Value {
    if events.is_empty() {
        return *keymap;
    }

    let mut current_map = *keymap;
    for (i, event) in events.iter().enumerate() {
        let binding = if t_ok {
            list_keymap_lookup_one_t_ok_in_obarray(&current_map, event, obarray, symbol_mode)
        } else {
            list_keymap_lookup_one_in_obarray(&current_map, event, obarray, symbol_mode)
        };
        let is_last = i == events.len() - 1;

        if is_last {
            return binding;
        }

        if binding.is_nil() {
            return Value::fixnum((i + 1) as i64);
        }

        if let Some(prefix_keymap) =
            resolve_prefix_keymap_binding_in_obarray(obarray, &binding, symbol_mode)
        {
            current_map = prefix_keymap;
            continue;
        }

        return Value::fixnum((i + 1) as i64);
    }

    Value::NIL
}

pub fn lookup_key_in_keymaps_in_obarray(
    vars: VariableView<'_>,
    buffer: Option<&neovm_edit::buffer::Buffer>,
    keymaps: &[Value],
    events: &[Value],
    t_ok: bool,
    symbol_mode: SymbolMode,
) -> Value {
    let obarray = vars.obarray();
    if events.is_empty() {
        return keymaps.first().copied().unwrap_or(Value::NIL);
    }

    let mut best = Value::NIL;
    for keymap in keymaps {
        let direct = lookup_key_in_obarray(obarray, keymap, events, t_ok, symbol_mode);
        if !direct.is_nil() && !direct.is_fixnum() {
            return direct;
        }

        if let Some(expanded) =
            expand_meta_prefix_char_events_in_obarray(vars, buffer, events, symbol_mode)
        {
            let expanded_result =
                lookup_key_in_obarray(obarray, keymap, &expanded, t_ok, symbol_mode);
            if !expanded_result.is_nil() && !expanded_result.is_fixnum() {
                return expanded_result;
            }
        }

        if best.is_nil() {
            best = direct;
        }
    }

    best
}

/// What a key sequence is walked for. The two walks of GNU accept different
/// events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeySequenceUse {
    /// `Fdefine_key` (`src/keymap.c:1181-1185`): a range of characters may only
    /// come last.
    Define,
    /// `lookup_key_1` (`src/keymap.c:1271-1274`): a string may be a buffer name
    /// of the menu bar.
    Lookup,
}

impl KeySequenceUse {
    fn accepts(self, events: &[Value], index: usize, symbol_mode: SymbolMode) -> bool {
        let event = events[index];
        if event.is_fixnum() || event.is_symbol(symbol_mode) {
            return true;
        }
        match self {
            Self::Define => {
                event.is_cons() && !(event.cons_car().is_fixnum() && index + 1 != events.len())
            }
            Self::Lookup => event.is_cons() || event.is_string(),
        }
    }

    /// GNU `message_with_string ("Key sequence contains invalid event %s", c, 1)`,
    /// which takes a string and signals for every other object. The walk goes on
    /// after the message.
    fn report_invalid_event(
        self,
        ctx: &mut Context,
        events: &[Value],
        index: usize,
    ) -> Result<(), Flow> {
        if self.accepts(events, index, ctx.symbol_mode()) {
            return Ok(());
        }
        ctx.message_with_string("Key sequence contains invalid event %s", events[index])
    }
}

/// Resolve a sequence with GNU's final-binding semantics, keeping intermediate
/// maps and events rooted across prefix autoloads and menu-item filters.
pub fn lookup_key_in_obarray_runtime(
    ctx: &mut Context,
    keymap: Value,
    events: &[Value],
    t_ok: bool,
) -> EvalResult {
    if events.is_empty() {
        return Ok(keymap);
    }

    // Prefix autoloads and menu-item filters can run arbitrary Lisp. Keep
    // intermediate maps alive even if a later load replaces their function
    // cells or removes them from the original keymap.
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(keymap);
    for event in events {
        ctx.push_specpdl_root(*event);
    }
    let result = (|| {
        let mut current_map = keymap;
        for (i, event) in events.iter().enumerate() {
            KeySequenceUse::Lookup.report_invalid_event(ctx, events, i)?;
            // GNU access_keymap resolves `get_keyelt (def, autoload)` inside the
            // walk, so a menu-item's filter result is what the prefix decision
            // sees, and a filter that returns a prefix keymap still composes with
            // the parent chain's prefix for the same event.  The runtime step does
            // both; the old order (compose raw, resolve after) dropped the parent
            // branch every time a package rebinds a prefix through a filter.
            let is_last = i == events.len() - 1;
            let binding = list_keymap_lookup_one_runtime(ctx, &current_map, event, t_ok)?;

            if is_last {
                return Ok(binding);
            }

            if binding.is_nil() {
                return Ok(Value::fixnum((i + 1) as i64));
            }

            // GNU lookup_key_1 returns a final binding unchanged, but resolves
            // intermediate bindings with get_keymap(cmd, false, true).
            let prefix_keymap = maybe_keymap_in_runtime(ctx, &binding, true)?;
            if !prefix_keymap.is_nil() {
                current_map = prefix_keymap;
                ctx.push_specpdl_root(current_map);
                continue;
            }

            return Ok(Value::fixnum((i + 1) as i64));
        }

        Ok(Value::NIL)
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

pub fn lookup_key_in_keymaps_in_obarray_runtime(
    ctx: &mut Context,
    keymaps: &[Value],
    events: &[Value],
    t_ok: bool,
) -> EvalResult {
    if events.is_empty() {
        return Ok(keymaps.first().copied().unwrap_or(Value::NIL));
    }
    match keymaps {
        [] => return Ok(Value::NIL),
        [keymap] => return lookup_key_in_obarray_runtime(ctx, *keymap, events, t_ok),
        _ => {}
    }

    // GNU Flookup_key and the command reader follow prefix events through a
    // single ordered map. An earlier non-prefix binding ends the walk, while
    // an earlier prefix can merge with later prefix maps.
    let root_scope = ctx.save_specpdl_roots();
    for value in keymaps.iter().chain(events.iter()) {
        if value.is_heap_object() {
            ctx.push_specpdl_root(*value);
        }
    }
    let mut items = Vec::with_capacity(keymaps.len() + 1);
    items.push(KeymapMarker::Keymap.symbol_value());
    items.extend_from_slice(keymaps);
    let composed = Value::list(items);
    let result = lookup_key_in_obarray_runtime(ctx, composed, events, t_ok);
    ctx.restore_specpdl_roots(root_scope);
    result
}

/// Define a binding in a keymap.
///
/// For integer events without modifier bits in full keymaps: stores in char-table.
/// Otherwise: updates existing alist entry in-place or prepends `(event . def)`.
///
/// When `remove` is true, removes the binding entry from the alist (or
/// stores nil in char-table), matching GNU keymap.c `store_in_keymap` with
/// `remove=true`.
pub fn list_keymap_lookup_seq(keymap: &Value, events: &[Value], symbol_mode: SymbolMode) -> Value {
    list_keymap_lookup_seq_impl(keymap, events, true, symbol_mode)
}

fn list_keymap_lookup_seq_impl(
    keymap: &Value,
    events: &[Value],
    resolve_keyelt: bool,
    symbol_mode: SymbolMode,
) -> Value {
    if events.is_empty() {
        return *keymap;
    }

    if let Some(binding) =
        list_keymap_lookup_composed_seq(keymap, events, resolve_keyelt, symbol_mode)
    {
        return binding;
    }

    let mut current_map = *keymap;
    for (i, event) in events.iter().enumerate() {
        let binding = if resolve_keyelt {
            list_keymap_lookup_one(&current_map, event, symbol_mode)
        } else {
            list_keymap_lookup_one_unresolved(&current_map, event, symbol_mode)
        };
        let is_last = i == events.len() - 1;
        if is_last {
            // GNU: for the last key, return binding directly (even nil)
            return binding;
        }
        if binding.is_nil() {
            // No binding for a non-last event → return the number of keys
            // consumed (matching GNU which returns make_fixnum(idx) where
            // idx is already post-incremented).
            return Value::fixnum((i + 1) as i64);
        }
        // Must be a prefix keymap to continue
        if is_list_keymap(&binding, symbol_mode) {
            current_map = binding;
        } else {
            // Check if it's a symbol whose function cell is a keymap
            if let Some(sym_name) = binding.as_symbol_name(symbol_mode) {
                // We can't resolve symbol function cells from keymap.rs —
                // caller must handle this case. For now treat as non-prefix.
                let _ = sym_name;
            }
            return Value::fixnum((i + 1) as i64);
        }
    }
    Value::NIL
}

fn list_keymap_lookup_composed_seq(
    keymap: &Value,
    events: &[Value],
    resolve_keyelt: bool,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return None;
    };
    let mut saw_embedded_keymap = false;
    let mut parent = Value::NIL;

    while cursor.is_cons() {
        if is_list_keymap(&cursor, symbol_mode) {
            parent = cursor;
            break;
        }

        let entry_car = cursor.cons_car();
        let entry_cdr = cursor.cons_cdr();
        if is_list_keymap(&entry_car, symbol_mode) {
            saw_embedded_keymap = true;
            let binding =
                list_keymap_lookup_seq_impl(&entry_car, events, resolve_keyelt, symbol_mode);
            if !binding.is_nil() && !binding.is_fixnum() {
                return Some(binding);
            }
        } else if saw_embedded_keymap {
            break;
        } else {
            return None;
        }

        if is_list_keymap(&entry_cdr, symbol_mode) {
            parent = entry_cdr;
            break;
        }
        cursor = entry_cdr;
    }

    if !saw_embedded_keymap {
        if !parent.is_nil() {
            let binding = list_keymap_lookup_seq_impl(&parent, events, resolve_keyelt, symbol_mode);
            if !binding.is_nil() && !binding.is_fixnum() {
                return Some(binding);
            }
        }
        return None;
    }
    if !parent.is_nil() {
        let binding = list_keymap_lookup_seq_impl(&parent, events, resolve_keyelt, symbol_mode);
        if !binding.is_nil() && !binding.is_fixnum() {
            return Some(binding);
        }
    }
    None
}

/// Create a sparse list keymap: `(keymap)` — a single-element list.
pub fn make_sparse_list_keymap() -> Value {
    Value::list(vec![KeymapMarker::Keymap.symbol_value()])
}

pub fn list_keymap_define(keymap: Value, event: Value, def: Value, symbol_mode: SymbolMode) {
    note_keymap_mutation();
    store_in_keymap(keymap, event, def, false, symbol_mode);
}

/// Remove a binding from a keymap, matching GNU `define-key` with REMOVE arg.
pub fn list_keymap_remove(keymap: Value, event: Value, symbol_mode: SymbolMode) {
    // GNU `store_in_keymap` flushes the reverse keymap cache on every store,
    // including REMOVE (src/keymap.c:733-736). Filters can run arbitrary Lisp
    // (and rebuild that cache) between the caller's epoch bump and this
    // store, so the removal must invalidate it just like a definition does.
    note_keymap_mutation();
    store_in_keymap(keymap, event, Value::NIL, true, symbol_mode);
}

fn keymap_character_range(event: &Value) -> Option<(i64, i64)> {
    if !event.is_cons() {
        return None;
    }
    let from = event.cons_car().as_fixnum()?;
    let to = event.cons_cdr().as_fixnum()?;
    (0..=KEY_CHAR_CODE_MASK).contains(&from).then_some(())?;
    (0..=KEY_CHAR_CODE_MASK).contains(&to).then_some(())?;
    (from <= to).then_some((from, to))
}

fn keymap_storage_event(event: Value, symbol_mode: SymbolMode) -> Value {
    if event.is_cons() && keymap_character_range(&event).is_none() {
        reorder_event_symbol_modifiers(symbol_mode.unwrap(event.cons_car()), SymbolMode::Bare)
    } else {
        reorder_event_symbol_modifiers(symbol_mode.unwrap(event), SymbolMode::Bare)
    }
}

fn keymap_char_table_store_value(def: Value, remove: bool) -> Value {
    if remove {
        Value::NIL
    } else if def.is_nil() {
        // nil has special meaning for char-tables (unbound), so use Qt for an
        // explicitly nil key binding.
        Value::T
    } else {
        def
    }
}

fn keymap_delq_after(insertion_point: Value, elt: Value, symbol_mode: SymbolMode) {
    let mut previous = insertion_point;
    let mut cursor = insertion_point.cons_cdr();
    while cursor.is_cons() {
        let entry = cursor.cons_car();
        let next = cursor.cons_cdr();
        if eq_value_swp(&entry, &elt, symbol_mode == SymbolMode::Positioned) {
            previous.set_cdr(next);
            return;
        }
        previous = cursor;
        cursor = next;
    }
}

/// Core store/remove implementation matching GNU `store_in_keymap`.
fn store_in_keymap(keymap: Value, event: Value, def: Value, remove: bool, symbol_mode: SymbolMode) {
    if !keymap.is_cons() {
        return;
    };
    let root_car = keymap.cons_car();
    let root_cdr = keymap.cons_cdr();
    if !KeymapMarker::Keymap.is_value(root_car, symbol_mode) {
        return;
    }
    let event = keymap_storage_event(event, symbol_mode);

    // Scan the keymap for existing bindings, tracking insertion point.
    //
    // GNU `keymap.c:779-880`: `insertion_point` starts at `keymap`
    // (the head cons holding the `keymap` symbol). It is **only**
    // advanced when a vector or char-table element is encountered, so
    // that those high-density elements stay at the front of the alist
    // and character lookups stay fast. For ordinary alist bindings
    // `insertion_point` stays at the head, which means the final
    // `XSETCDR (insertion_point, Fcons (elt, XCDR (insertion_point)))`
    // **prepends** the new entry right after the `keymap` symbol —
    // i.e. newest binding first.
    //
    // The previous neomacs implementation advanced `insertion_point`
    // on every iteration (including alist entries), so new bindings
    // were appended at the **tail** instead. That divergence is
    // observable: it inverts the order produced by `map_keymap_canonical`
    // / `list_keymap_for_each_binding`, which surfaces e.g. as a
    // backwards menu bar (`menu-bar.el` calls `define-key global-map
    // [menu-bar tools]` then `[menu-bar buffer]` etc., and walking
    // the resulting keymap should yield them in reverse insertion
    // order — newest first — to match GNU's `display_menu_bar`).
    let mut insertion_point = keymap;
    let mut cursor = root_cdr;
    while cursor.is_cons() {
        if is_list_keymap(&cursor, symbol_mode) {
            // Hit a parent keymap boundary — stop scanning
            break;
        }
        let entry_car = cursor.cons_car();
        let entry_cdr = cursor.cons_cdr();

        // Char-table: handle plain character events and character ranges.
        // GNU keymap.c:805-829
        if is_char_table(&entry_car) {
            if let Some(code) = event.as_fixnum() {
                let mods = code & KEY_CHAR_MOD_MASK;
                if mods == 0 {
                    let base = code & KEY_CHAR_CODE_MASK;
                    if (0..=0x3FFFFF).contains(&base) {
                        let store_val = keymap_char_table_store_value(def, remove);
                        let _ = builtin_set_char_table_range_with_style(
                            &[entry_car, event, store_val],
                            None,
                            symbol_mode,
                        );
                        return;
                    }
                }
            } else if event.is_cons() && keymap_character_range(&event).is_some() {
                let store_val = keymap_char_table_store_value(def, remove);
                let _ = builtin_set_char_table_range_with_style(
                    &[entry_car, event, store_val],
                    None,
                    symbol_mode,
                );
                return;
            }
            // GNU keymap.c:829: char-table found, advance insertion_point
            // so a future prepend lands AFTER the char-table.
            insertion_point = cursor;
            cursor = entry_cdr;
            continue;
        }

        // Vector element: check for matching index or update the covered
        // prefix of a character range.
        // GNU keymap.c:783-803
        if entry_car.is_vector() {
            if let Some(code) = event.as_fixnum() {
                let idx = code as usize;
                let updated = entry_car
                    .as_vector_data()
                    .is_some_and(|vec_data| idx < vec_data.len())
                    && entry_car.set_vector_slot(idx, def);
                if updated {
                    return;
                }
            } else if let Some((from, to)) = keymap_character_range(&event)
                && let Some(vec_data) = entry_car.as_vector_data()
                && from < vec_data.len() as i64
            {
                let last = to.min(vec_data.len() as i64 - 1);
                for code in from..=last {
                    entry_car.set_vector_slot(code as usize, def);
                }
                if to == last {
                    return;
                }
            }
            // GNU keymap.c:803: vector found, advance insertion_point
            // so a future prepend lands AFTER the vector.
            insertion_point = cursor;
            cursor = entry_cdr;
            continue;
        }

        // Embedded sub-keymap in a composed keymap.  GNU retargets the write
        // into this real component map because the containing map may be a
        // temporary keymap produced by access_keymap/make-composed-keymap.
        if entry_car.is_cons() && is_list_keymap(&entry_car, symbol_mode) {
            insertion_point = entry_car;
            cursor = entry_car.cons_cdr();
            continue;
        }

        // Alist entry: (EVENT . DEF) — check for existing binding to update in-place.
        // GNU keymap.c:842-849
        if entry_car.is_cons() {
            let binding_car = entry_car.cons_car();
            if let Some((from, to)) = keymap_character_range(&event) {
                if let Some(code) = binding_car.as_fixnum()
                    && (from..=to).contains(&code)
                {
                    if remove {
                        keymap_delq_after(insertion_point, entry_car, symbol_mode);
                    } else {
                        entry_car.set_cdr(def);
                    }
                    if from == to {
                        return;
                    }
                }
            } else if eq_value_swp(&binding_car, &event, symbol_mode == SymbolMode::Positioned) {
                if remove {
                    // GNU uses `Fdelq (elt, insertion_point)`: remove exactly
                    // this binding cons while preserving earlier alist entries
                    // that insertion_point intentionally skips over.
                    keymap_delq_after(insertion_point, entry_car, symbol_mode);
                } else {
                    // Update in-place: set the cdr of the binding cons.
                    entry_car.set_cdr(def);
                }
                return;
            }
        }

        // Check for 'keymap symbol in spine (start of inherited keymap)
        // GNU keymap.c:871-876
        if KeymapMarker::Keymap.is_value(entry_car, symbol_mode) {
            break;
        }

        // NOTE: deliberately do NOT advance `insertion_point` here.
        // GNU keeps it pointing at the keymap head (or the last
        // vector/char-table) for ordinary alist entries and prompt
        // strings, so
        // that the prepend at the end of the function inserts the
        // new binding at the front of the alist (but after any header
        // elements).
        cursor = entry_cdr;
    }

    // No existing binding found. Prepend the new entry right after
    // `insertion_point`, matching GNU `keymap.c:898`:
    //   XSETCDR (insertion_point, Fcons (elt, XCDR (insertion_point)));
    if !remove {
        let binding = if event.is_cons() && keymap_character_range(&event).is_some() {
            let char_table = make_char_table_value(KeymapMarker::Keymap.symbol_value(), Value::NIL);
            let store_val = keymap_char_table_store_value(def, false);
            let _ = builtin_set_char_table_range_with_style(
                &[char_table, event, store_val],
                None,
                symbol_mode,
            );
            char_table
        } else {
            Value::cons(event, def)
        };
        let old_cdr = match insertion_point.kind() {
            ValueKind::Cons => insertion_point.cons_cdr(),
            _ => Value::NIL,
        };
        let new_cdr = Value::cons(binding, old_cdr);
        insertion_point.set_cdr(new_cdr);
    }
}

/// Set the parent keymap: walk to the last alist cons cell, set its CDR.
pub fn list_keymap_set_parent(keymap: Value, parent: Value, symbol_mode: SymbolMode) {
    note_keymap_mutation();
    if !keymap.is_cons() {
        return;
    };
    let root_car = keymap.cons_car();
    let root_cdr = keymap.cons_cdr();
    if !KeymapMarker::Keymap.is_value(root_car, symbol_mode) {
        return;
    }

    // Find the last cons cell in the keymap list
    let mut prev_cell_value = keymap;
    let mut cursor = root_cdr;
    loop {
        if is_list_keymap(&cursor, symbol_mode) || cursor.is_nil() {
            prev_cell_value.set_cdr(parent);
            return;
        }
        match cursor.kind() {
            ValueKind::Cons => {
                let entry_cdr = cursor.cons_cdr();
                // If cdr is a keymap (existing parent) or nil, we replace it
                if is_list_keymap(&entry_cdr, symbol_mode) || entry_cdr.is_nil() {
                    cursor.set_cdr(parent);
                    return;
                }
                prev_cell_value = cursor;
                cursor = entry_cdr;
            }
            _ => {
                // cursor is either nil or an existing parent keymap
                // Set previous cell's cdr to the new parent
                prev_cell_value.set_cdr(parent);
                return;
            }
        }
    }
}

/// Resolve a minor-mode alist entry's cdr the way GNU `current_minor_maps`
/// does (`src/keymap.c:1622`): `Findirect_function (XCDR (assoc), Qt)`.
///
/// A symbol cdr follows its *function* cell chain (never its variable value)
/// and returns nil if unbound or cyclic. An autoload function cell returns
/// the `(autoload ...)` cons unchanged without loading it. Non-symbol non-nil
/// values are returned as-is so callers like `minor-mode-key-binding` signal
/// `wrong-type-argument keymapp` through `lookup_key_1` (`keymap.c:1250`).
fn resolve_minor_mode_alist_value(
    obarray: &Obarray,
    keymap_val: Value,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    if keymap_val.is_nil() {
        return None;
    }
    if let Some(sym_id) = keymap_symbol_id(&keymap_val, symbol_mode) {
        resolve_indirect_function_by_id_in_obarray(obarray, sym_id, symbol_mode)
            .map(|(_, function)| function)
            .filter(|v| !v.is_nil())
    } else {
        Some(keymap_val)
    }
}

fn collect_minor_mode_entries_from_alist_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
    alist: &Value,
    skip_if_in: Option<&Value>,
    maps: &mut Vec<(SymId, Value)>,
    symbol_mode: SymbolMode,
) {
    let obarray = vars.obarray();
    let Some(entries) = list_to_vec(alist) else {
        return;
    };
    for entry in entries {
        if !entry.is_cons() {
            continue;
        };
        let pair_car = entry.cons_car();
        let pair_cdr = entry.cons_cdr();
        let Some(mode_id) = pair_car.as_symbol_id(symbol_mode) else {
            continue;
        };

        if let Some(skip_alist) = skip_if_in
            && assq_in_alist(skip_alist, &pair_car, symbol_mode)
        {
            continue;
        }

        // GNU `current_minor_maps` resolves the exact symbol stored in the
        // alist.  Do not round-trip through its printed name: minor modes may
        // deliberately use an uninterned symbol (for example a `cl-gensym`)
        // whose value cell is distinct from an interned namesake.
        let mode_active = dynamic_buffer_or_global_symbol_value_by_sym_id_in_state(
            vars, dynamic, buffers, buffer_id, mode_id,
        )
        .map(|value| value.is_truthy())
        .unwrap_or(false);
        if !mode_active {
            continue;
        }

        if let Some(resolved) = resolve_minor_mode_alist_value(obarray, pair_cdr, symbol_mode) {
            maps.push((mode_id, resolved));
        }
    }
}

pub fn collect_map_entries_from_alist_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
    alist: &Value,
    skip_if_in: Option<&Value>,
    maps: &mut Vec<(SymId, Value)>,
    symbol_mode: SymbolMode,
) {
    let obarray = vars.obarray();
    let mut raw = Vec::new();
    collect_minor_mode_entries_from_alist_in_state(
        vars,
        dynamic,
        buffers,
        buffer_id,
        alist,
        skip_if_in,
        &mut raw,
        symbol_mode,
    );
    for (mode_id, val) in raw {
        if let Some(resolved) = maybe_keymap_in_obarray(obarray, &val, symbol_mode) {
            maps.push((mode_id, resolved));
        }
    }
}

#[cfg_attr(feature = "test-support", visibility::make(pub))]
fn assq_in_alist(alist: &Value, key: &Value, symbol_mode: SymbolMode) -> bool {
    let Some(entries) = list_to_vec(alist) else {
        return false;
    };

    for entry in entries {
        if !entry.is_cons() {
            continue;
        };
        let pair_car = entry.cons_car();
        let _pair_cdr = entry.cons_cdr();
        if eq_value_swp(&pair_car, key, symbol_mode == SymbolMode::Positioned) {
            return true;
        }
    }

    false
}

/// Shared GNU `current_minor_maps` collector (`src/keymap.c:1532-1630`):
/// walks `emulation-mode-map-alists`, `minor-mode-overriding-map-alist`, and
/// `minor-mode-map-alist` (omitting modes present in
/// `minor-mode-overriding-map-alist`), returning `(mode_sym, indirect_fn)`
/// pairs in precedence order.
pub fn collect_minor_mode_map_entries_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
    symbol_mode: SymbolMode,
) -> Vec<(SymId, Value)> {
    let mut entries = Vec::new();

    if let Some(emulation_raw) =
        KeymapBufferVariable::EmulationModeMapAlists.value_in_buffer_id(vars, buffers, buffer_id)
        && let Some(emulation_entries) = list_to_vec(&emulation_raw)
    {
        for entry in emulation_entries {
            let alist_value = match entry.as_symbol_id(symbol_mode) {
                Some(sym_id) => dynamic_buffer_or_global_symbol_value_by_sym_id_in_state(
                    vars, dynamic, buffers, buffer_id, sym_id,
                )
                .unwrap_or(Value::NIL),
                None => entry,
            };
            collect_minor_mode_entries_from_alist_in_state(
                vars,
                dynamic,
                buffers,
                buffer_id,
                &alist_value,
                None,
                &mut entries,
                symbol_mode,
            );
        }
    }

    let overriding = KeymapBufferVariable::MinorModeOverridingMapAlist
        .value_in_buffer_id(vars, buffers, buffer_id);
    if let Some(ref overriding_maps) = overriding {
        collect_minor_mode_entries_from_alist_in_state(
            vars,
            dynamic,
            buffers,
            buffer_id,
            overriding_maps,
            None,
            &mut entries,
            symbol_mode,
        );
    }

    if let Some(regular) =
        KeymapBufferVariable::MinorModeMapAlist.value_in_buffer_id(vars, buffers, buffer_id)
    {
        collect_minor_mode_entries_from_alist_in_state(
            vars,
            dynamic,
            buffers,
            buffer_id,
            &regular,
            overriding.as_ref(),
            &mut entries,
            symbol_mode,
        );
    }

    entries
}

pub fn collect_minor_mode_maps_in_state(
    vars: VariableView<'_>,
    dynamic: &[OrderedRuntimeBindingMap],
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: Option<neovm_edit::buffer::BufferId>,
    symbol_mode: SymbolMode,
) -> Vec<Value> {
    let obarray = vars.obarray();
    collect_minor_mode_map_entries_in_state(vars, dynamic, buffers, buffer_id, symbol_mode)
        .into_iter()
        .filter_map(|(_, val)| maybe_keymap_in_obarray(obarray, &val, symbol_mode))
        .collect()
}

#[derive(Clone, Copy, Debug)]
struct ActiveMapPosition {
    buffer_id: neovm_edit::buffer::BufferId,
    buffer_local_map: Value,
    char_pos: Option<i64>,
    displayed_string: Option<DisplayedStringPosition>,
}

/// The display area containing a string named by `POSN_STRING`.
///
/// GNU `current-active-maps` treats absent maps on mode/header-line strings
/// differently from absent maps on tab-line and ordinary displayed strings.
/// An enum keeps that semantic distinction out of raw symbol comparisons in
/// the map-precedence code.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DisplayedStringArea {
    ModeLine,
    HeaderLine,
    TabLine,
    Other,
}

impl DisplayedStringArea {
    #[doc(hidden)]
    pub fn from_position_area(value: Value, symbol_mode: SymbolMode) -> Self {
        match value.as_symbol_name(symbol_mode) {
            Some("mode-line") => Self::ModeLine,
            Some("header-line") => Self::HeaderLine,
            Some("tab-line") => Self::TabLine,
            _ => Self::Other,
        }
    }

    #[doc(hidden)]
    pub fn replaces_position_maps_when_absent(self) -> bool {
        matches!(self, Self::ModeLine | Self::HeaderLine)
    }
}

/// A validated `(STRING . CHARPOS)` from the fourth slot of a mouse position.
#[derive(Clone, Copy, Debug)]
struct DisplayedStringPosition {
    object: Value,
    char_pos: i64,
    area: DisplayedStringArea,
}

impl DisplayedStringPosition {
    #[doc(hidden)]
    pub fn from_position_slots(slots: &[Value], symbol_mode: SymbolMode) -> Option<Self> {
        let string_position = *slots.get(4)?;
        if !string_position.is_cons() {
            return None;
        }

        let object = string_position.cons_car();
        let string = object.as_lisp_string()?;
        let char_pos = string_position.cons_cdr().as_int()?;
        if char_pos < 0 || char_pos as usize >= string.schars() {
            return None;
        }

        Some(Self {
            object,
            char_pos,
            area: slots
                .get(1)
                .copied()
                .map(|area| DisplayedStringArea::from_position_area(area, symbol_mode))
                .unwrap_or(DisplayedStringArea::Other),
        })
    }
}

/// Whether a displayed string participates in one active-map layer.
///
/// `ReplaceWith(nil)` is intentionally distinct from `PreservePositionMap`:
/// GNU clears point-derived maps for mode/header-line strings even when those
/// strings have no corresponding property.
#[derive(Clone, Copy, Debug)]
enum DisplayedStringMapOverride {
    PreservePositionMap,
    ReplaceWith(Value),
}

impl DisplayedStringMapOverride {
    #[doc(hidden)]
    pub fn apply(self, position_map: Value) -> Value {
        match self {
            Self::PreservePositionMap => position_map,
            Self::ReplaceWith(string_map) => string_map,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct DisplayedStringMapOverrides {
    local_map: DisplayedStringMapOverride,
    keymap: DisplayedStringMapOverride,
}

#[derive(Clone, Copy, Debug)]
struct PositionMapLayers {
    local_map: Value,
    keymap: Value,
}

/// Parsed form of GNU `Fcurrent_active_maps`'s optional `POSITION` argument.
///
/// Parsing `POSITION` once separates target-buffer resolution (which runs
/// before checking `overriding-local-map`, matching GNU `src/keymap.c:1667-1695`)
/// from character-position / text-property resolution (which runs only when
/// `overriding-local-map` does not short-circuit).
#[derive(Clone, Copy, Debug)]
enum PositionDesignator {
    /// Omitted, `nil`, or unrecognized — current buffer at point.
    CurrentPoint,
    /// A window value — that live window's buffer at its point.
    Window(neovm_edit::emacs_core::display_metrics::WindowId),
    /// An integer or marker — current buffer at an explicit position
    /// (range-checked lazily).
    BufferOffset(Value),
    /// A click `posn` list (`(WINDOW POSN ...)`).
    ///
    /// Mirrors GNU `src/keyboard.h:430,440,445`: `POSN_WINDOW` is slot 0,
    /// `POSN_STRING` is slot 4, and `POSN_BUFFER_POSN` is slot 5 ONLY (never
    /// slot 1).
    ClickPosn {
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
        buffer_posn: Option<i64>,
        displayed_string: Option<DisplayedStringPosition>,
    },
}

impl PositionDesignator {
    fn parse(position: Option<&Value>, symbol_mode: SymbolMode) -> Self {
        let Some(position) = position else {
            return Self::CurrentPoint;
        };
        if let Some(window_id) = position.as_window_id() {
            return Self::Window(neovm_edit::emacs_core::display_metrics::WindowId(window_id));
        }
        if position.is_fixnum() || position.is_char() || position.is_marker() {
            return Self::BufferOffset(*position);
        }
        let Some(slots) = list_to_vec(position) else {
            return Self::CurrentPoint;
        };
        let Some(window_id) = slots.first().and_then(|v| v.as_window_id()) else {
            return Self::CurrentPoint;
        };
        // GNU `POSN_BUFFER_POSN` is strictly slot 5 (`src/keyboard.h:445`).
        // When absent or non-fixnum, GNU skips buffer text-property lookup and
        // falls back to the window buffer's local map (`src/keymap.c:1745-1764`).
        let buffer_posn = slots.get(5).copied().and_then(Value::as_int);
        let displayed_string = DisplayedStringPosition::from_position_slots(&slots, symbol_mode);
        Self::ClickPosn {
            window_id: neovm_edit::emacs_core::display_metrics::WindowId(window_id),
            buffer_posn,
            displayed_string,
        }
    }

    fn find_window_buffer(
        frames: &crate::emacs_core::eval::data::window_state::FrameManager,
        buffers: &neovm_edit::buffer::BufferManager,
        window_id: neovm_edit::emacs_core::display_metrics::WindowId,
    ) -> Option<neovm_edit::buffer::BufferId> {
        for frame_id in frames.frame_list() {
            let Some(frame) = frames.get(frame_id) else {
                continue;
            };
            let Some(window) = frame.find_window(window_id) else {
                continue;
            };
            return window
                .buffer_id()
                .filter(|buffer_id| buffers.get(*buffer_id).is_some());
        }
        None
    }

    fn target_buffer_id(
        self,
        frames: &crate::emacs_core::eval::data::window_state::FrameManager,
        buffers: &neovm_edit::buffer::BufferManager,
    ) -> Option<neovm_edit::buffer::BufferId> {
        match self {
            Self::Window(window_id) | Self::ClickPosn { window_id, .. } => {
                Self::find_window_buffer(frames, buffers, window_id)
                    .or_else(|| buffers.current_buffer_id())
            }
            Self::CurrentPoint | Self::BufferOffset(_) => buffers.current_buffer_id(),
        }
    }

    fn resolve_active_position(
        self,
        frames: &crate::emacs_core::eval::data::window_state::FrameManager,
        buffers: &neovm_edit::buffer::BufferManager,
    ) -> Result<Option<ActiveMapPosition>, Flow> {
        let Some(buffer) = buffers.current_buffer() else {
            return Ok(None);
        };
        let default_position = ActiveMapPosition {
            buffer_id: buffer.id(),
            buffer_local_map: buffer.local_map(),
            char_pos: Some(buffer.point_lisp_char_pos().as_i64()),
            displayed_string: None,
        };

        match self {
            Self::CurrentPoint => Ok(Some(default_position)),
            Self::Window(window_id) => {
                let Some(buffer_id) = Self::find_window_buffer(frames, buffers, window_id) else {
                    return Ok(Some(default_position));
                };
                let target_buffer = buffers.get(buffer_id).expect("verified live buffer");
                Ok(Some(ActiveMapPosition {
                    buffer_id,
                    buffer_local_map: target_buffer.local_map(),
                    char_pos: Some(target_buffer.point_lisp_char_pos().as_i64()),
                    displayed_string: None,
                }))
            }
            Self::BufferOffset(pos_val) => {
                let char_pos = expect_integer_or_marker_in_buffers(buffers, &pos_val)?;
                let point_min = buffer.point_min_lisp_char_pos().as_i64();
                let point_max = buffer.point_max_lisp_char_pos().as_i64();
                if char_pos < point_min || char_pos > point_max {
                    return Err(signal(
                        LispCondition::ArgsOutOfRange,
                        vec![Value::make_buffer(buffer.id()), pos_val],
                    ));
                }
                Ok(Some(ActiveMapPosition {
                    buffer_id: buffer.id(),
                    buffer_local_map: buffer.local_map(),
                    char_pos: Some(char_pos),
                    displayed_string: None,
                }))
            }
            Self::ClickPosn {
                window_id,
                buffer_posn,
                displayed_string,
            } => {
                let Some(buffer_id) = Self::find_window_buffer(frames, buffers, window_id) else {
                    return Ok(Some(default_position));
                };
                let target_buffer = buffers.get(buffer_id).expect("verified live buffer");
                // GNU never signals for an event position (`click_position` at
                // `src/keymap.c:1639-1646` range-checks only a fixnum/marker).
                // Out-of-range or absent `POSN_BUFFER_POSN` falls back to the
                // buffer's own local map (`src/keymap.c:1749-1764`).
                let char_pos = buffer_posn.filter(|pos| {
                    target_buffer
                        .full_lisp_char_region()
                        .contains(neovm_edit::buffer::LispCharPos1::new(*pos))
                });
                Ok(Some(ActiveMapPosition {
                    buffer_id,
                    buffer_local_map: target_buffer.local_map(),
                    char_pos,
                    displayed_string,
                }))
            }
        }
    }
}

fn keymap_property_at_position(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_id: neovm_edit::buffer::BufferId,
    char_pos: i64,
    property: LocalMapProperty,
) -> Result<Value, Flow> {
    let prop_symbol = Value::from_sym_id(property.symbol_id());
    let buffer = buffers
        .get(buffer_id)
        .ok_or_else(|| signal("error", vec![Value::string("Buffer does not exist")]))?;

    // GNU `get_local_map` clips before temporarily widening
    // (`src/intervals.c:2176-2208`).  The order matters: the full-buffer
    // range check in `current-active-maps` admits a renderer event outside a
    // narrowing, but its property evidence comes from the nearest accessible
    // boundary, never from inaccessible text and never from a signalling
    // Lisp property primitive.
    let position = neovm_edit::buffer::LispCharPos1::new(char_pos).clamp(
        buffer.point_min_lisp_char_pos(),
        buffer.point_max_lisp_char_pos(),
    );
    let char_property = neovm_edit::emacs_core::textprop::buffer_char_property_at_full_lisp_pos(
        vars,
        buffers,
        buffer,
        position,
        prop_symbol,
    );
    if !char_property.is_nil() {
        return Ok(char_property);
    }

    neovm_edit::emacs_core::textprop::buffer_pos_property_at_full_lisp_pos(
        vars,
        buffers,
        buffer,
        position,
        prop_symbol,
    )
}

/// The two text properties GNU's `get_local_map` (keymap.c) consults, and the
/// fallback each one carries when the property is absent or names no keymap.
///
/// Naming the property with a string instead let the two fallbacks drift apart:
/// `keymap` has none, `local-map` falls back to the buffer's own keymap, and a
/// caller that passes the wrong string gets the wrong fallback silently.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalMapProperty {
    /// `keymap`: consulted ahead of the minor-mode maps, with NO fallback.
    Keymap,
    /// `local-map`: consulted in place of the buffer's own keymap, which is its
    /// fallback.
    LocalMap,
}

impl LocalMapProperty {
    #[doc(hidden)]
    pub fn symbol_id(self) -> SymId {
        use std::sync::OnceLock;

        static LOCAL_MAP: OnceLock<SymId> = OnceLock::new();

        match self {
            Self::Keymap => KeymapMarker::Keymap.symbol_id(),
            Self::LocalMap => *LOCAL_MAP.get_or_init(|| intern("local-map")),
        }
    }
}

/// GNU `get_local_map (BUF_PT (b), b, PROP)`: the keymap named by PROP at
/// BUFFER's OWN point -- not the selected window's -- with PROP's fallback.
///
/// `describe-buffer-bindings` reports on a buffer that need not be current or
/// displayed, so the position-based helpers that resolve through the selected
/// window cannot answer this.
pub fn local_map_property_at_buffer_point(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    buffer_object: Value,
    buffer_point: i64,
    property: LocalMapProperty,
    buffer_keymap: Value,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    let obarray = vars.obarray();
    let fallback = match property {
        LocalMapProperty::Keymap => Value::NIL,
        LocalMapProperty::LocalMap => buffer_keymap,
    };
    let buffer_id = buffer_object
        .as_buffer_id()
        .ok_or_else(|| signal(LispCondition::WrongTypeArgument, vec![buffer_object]))?;
    let found = keymap_property_at_position(vars, buffers, buffer_id, buffer_point, property)?;
    Ok(maybe_keymap_in_obarray(obarray, &found, symbol_mode).unwrap_or(fallback))
}

fn displayed_string_map_overrides(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    displayed: DisplayedStringPosition,
    symbol_mode: SymbolMode,
) -> Result<DisplayedStringMapOverrides, Flow> {
    let obarray = vars.obarray();
    let resolve = |property: LocalMapProperty| -> Result<DisplayedStringMapOverride, Flow> {
        let found = neovm_edit::emacs_core::textprop::builtin_get_text_property_in_state(
            vars,
            buffers,
            &[
                Value::fixnum(displayed.char_pos),
                Value::from_sym_id(property.symbol_id()),
                displayed.object,
            ],
        )?;
        if found.is_nil() && !displayed.area.replaces_position_maps_when_absent() {
            return Ok(DisplayedStringMapOverride::PreservePositionMap);
        }

        Ok(DisplayedStringMapOverride::ReplaceWith(
            maybe_keymap_in_obarray(obarray, &found, symbol_mode).unwrap_or(Value::NIL),
        ))
    };

    Ok(DisplayedStringMapOverrides {
        local_map: resolve(LocalMapProperty::LocalMap)?,
        keymap: resolve(LocalMapProperty::Keymap)?,
    })
}

fn position_map_layers(
    vars: VariableView<'_>,
    buffers: &neovm_edit::buffer::BufferManager,
    active_position: Option<ActiveMapPosition>,
    fallback_local_map: Value,
    symbol_mode: SymbolMode,
) -> Result<PositionMapLayers, Flow> {
    let obarray = vars.obarray();
    let Some(active_position) = active_position else {
        return Ok(PositionMapLayers {
            local_map: fallback_local_map,
            keymap: Value::NIL,
        });
    };

    let (mut local_map, mut keymap) = if let Some(char_pos) = active_position.char_pos {
        let local_property = keymap_property_at_position(
            vars,
            buffers,
            active_position.buffer_id,
            char_pos,
            LocalMapProperty::LocalMap,
        )?;
        let keymap_property = keymap_property_at_position(
            vars,
            buffers,
            active_position.buffer_id,
            char_pos,
            LocalMapProperty::Keymap,
        )?;
        (
            maybe_keymap_in_obarray(obarray, &local_property, symbol_mode)
                .unwrap_or(active_position.buffer_local_map),
            maybe_keymap_in_obarray(obarray, &keymap_property, symbol_mode).unwrap_or(Value::NIL),
        )
    } else {
        (active_position.buffer_local_map, Value::NIL)
    };

    if let Some(displayed_string) = active_position.displayed_string {
        // Mirrors GNU keymap.c `current-active-maps`: a displayed string's
        // maps override the maps derived from the clicked buffer position.
        let overrides =
            displayed_string_map_overrides(vars, buffers, displayed_string, symbol_mode)?;
        local_map = overrides.local_map.apply(local_map);
        keymap = overrides.keymap.apply(keymap);
    }

    Ok(PositionMapLayers { local_map, keymap })
}

#[allow(clippy::too_many_arguments)] // explicit keymap layers preserve GNU precedence ordering
fn current_active_maps_from_parts(
    terminal_local: TerminalLocalOverride,
    vars: VariableView<'_>,
    frames: &crate::emacs_core::eval::data::window_state::FrameManager,
    buffers: &neovm_edit::buffer::BufferManager,
    current_local_map: Value,
    global_map: Value,
    minor_maps: Vec<Value>,
    overriding_policy: OverridingMapPolicy,
    position: Option<&Value>,
    symbol_mode: SymbolMode,
) -> Result<Vec<Value>, Flow> {
    // Mirror GNU `Fcurrent_active_maps` (`src/keymap.c:1667-1703`): determine
    // the buffer targeted by `position` FIRST, then resolve overriding map
    // precedence in that buffer and short-circuit before range-checking an
    // integer/marker `position`.
    let designator = PositionDesignator::parse(position, symbol_mode);
    let target_buffer_id = designator.target_buffer_id(frames, buffers);
    let overriding = ActiveOverridingMap::resolve(
        overriding_policy,
        terminal_local,
        vars,
        buffers,
        target_buffer_id,
    );

    if let ActiveOverridingMap::BufferLocal(overriding_local_map) = overriding {
        return Ok(vec![overriding_local_map, global_map]);
    }

    let active_position = designator.resolve_active_position(frames, buffers)?;
    let current_buffer_id = active_position.map(|pos| pos.buffer_id);

    let mut maps = Vec::new();

    if let ActiveOverridingMap::TerminalLocal(overriding_terminal_local_map) = overriding {
        maps.push(overriding_terminal_local_map);
    }

    let position_maps = position_map_layers(
        vars,
        buffers,
        active_position,
        current_local_map,
        symbol_mode,
    )?;
    if !position_maps.keymap.is_nil() {
        maps.push(position_maps.keymap);
    }

    if minor_maps.is_empty() {
        maps.extend(collect_minor_mode_maps_in_state(
            vars,
            &[],
            buffers,
            current_buffer_id,
            symbol_mode,
        ));
    } else {
        maps.extend(minor_maps);
    }

    if !position_maps.local_map.is_nil() {
        maps.push(position_maps.local_map);
    }

    maps.push(global_map);
    Ok(maps)
}

pub fn current_active_maps_for_position(
    ctx: &mut Context,
    overriding_policy: OverridingMapPolicy,
    position: Option<&Value>,
) -> Result<Vec<Value>, Flow> {
    current_active_maps_for_position_read_only(ctx, overriding_policy, position)
}

pub fn current_active_maps_for_position_read_only(
    ctx: &Context,
    overriding_policy: OverridingMapPolicy,
    position: Option<&Value>,
) -> Result<Vec<Value>, Flow> {
    let symbol_mode = ctx.symbol_mode();
    let global_map = ctx.current_global_map();

    current_active_maps_from_parts(
        TerminalLocalOverride::of_current_kboard(ctx),
        ctx.variables(),
        &ctx.frames,
        &ctx.edit.buffers,
        ctx.edit.buffers.current_local_map(),
        global_map,
        Vec::new(),
        overriding_policy,
        position,
        symbol_mode,
    )
}

pub(crate) fn is_plain_printable_emacs_event(event: &Value) -> bool {
    let Some(ch) = (match event.kind() {
        ValueKind::Fixnum(code) if (code & KEY_CHAR_MOD_MASK) == 0 => char::from_u32(code as u32),
        _ => None,
    }) else {
        return false;
    };

    !ch.is_control() && ch != '\u{7f}'
}

pub fn resolve_active_key_binding(
    ctx: &mut Context,
    events: &[Value],
    default_binding_mode: DefaultBindingMode,
    no_remap: bool,
    position: Option<&Value>,
) -> Result<ActiveKeyBindingResolution, Flow> {
    let active_maps = current_active_maps_for_position(ctx, OverridingMapPolicy::Obey, position)?;
    // The collected active maps (and any heap event conses, e.g. mouse
    // events) live only in Rust storage across the lookup and the remap
    // pass, both of which can run Lisp; a keymap swapped out of its buffer
    // or symbol mid-lookup would be freed while later entries are probed.
    // One rooted holder spans both calls.
    let mut holder = Value::NIL;
    for value in active_maps.iter().chain(events.iter()).rev() {
        if value.is_heap_object() {
            holder = Value::cons(*value, holder);
        }
    }
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(holder);
    let result = (|| -> Result<ActiveKeyBindingResolution, Flow> {
        let lookup = lookup_key_in_keymaps_in_obarray_runtime(
            ctx,
            &active_maps,
            events,
            default_binding_mode.accepts_default(),
        )?;
        let binding = if !lookup.is_nil() && !lookup.is_fixnum() {
            key_binding_apply_remap_in_active_maps(ctx, &active_maps, lookup, no_remap)?
        } else if events.len() == 1 && is_plain_printable_emacs_event(&events[0]) {
            Value::symbol("self-insert-command")
        } else {
            Value::NIL
        };

        Ok(ActiveKeyBindingResolution { lookup, binding })
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

/// Runtime GNU `Fminor_mode_key_binding` (`src/keymap.c:1858-1889`): uses the
/// shared `current_minor_maps` collector (`collect_minor_mode_map_entries_in_state`)
/// and resolves composed symbol members and autoloads via
/// `lookup_key_in_obarray_runtime`, keeping collected maps rooted across
/// autoload/filter calls.
pub fn minor_mode_key_binding_in_context_runtime(
    ctx: &mut Context,
    events: &[Value],
    accept_default: bool,
) -> Result<Value, Flow> {
    let symbol_mode = ctx.symbol_mode();
    let current_buffer_id = ctx.edit.buffers.current_buffer_id();
    let minor_maps = collect_minor_mode_map_entries_in_state(
        ctx.variables(),
        &[],
        &ctx.edit.buffers,
        current_buffer_id,
        symbol_mode,
    );
    if minor_maps.is_empty() {
        return Ok(Value::NIL);
    }

    let root_scope = ctx.save_specpdl_roots();
    for (_, map) in &minor_maps {
        if map.is_heap_object() {
            ctx.push_specpdl_root(*map);
        }
    }
    for event in events {
        if event.is_heap_object() {
            ctx.push_specpdl_root(*event);
        }
    }
    let result = (|| -> Result<Value, Flow> {
        let mut prefixes = Vec::new();
        for &(mode_name, map) in &minor_maps {
            // GNU `lookup_key_1` (`src/keymap.c:1250-1251`): calls `get_keymap`
            // (signaling `wrong-type-argument keymapp`) ONLY when `keymap` is
            // neither a cons nor nil. A cons such as an `(autoload ...)` list
            // returned by `Findirect_function` in `current_minor_maps` is not
            // passed to `get_keymap` and therefore neither loads nor signals.
            let lookup_map = if !map.is_cons() && !map.is_nil() {
                get_keymap_in_runtime(ctx, &map, true, true)?
            } else {
                map
            };
            let binding = lookup_key_in_obarray_runtime(ctx, lookup_map, events, accept_default)?;
            if binding.is_nil() || binding.is_fixnum() {
                continue;
            }
            if resolve_keymap_or_autoload(binding, Some(ctx.obarray()), ctx.symbol_mode()).is_some()
            {
                let entry = Value::cons(Value::from_sym_id(mode_name), binding);
                ctx.push_specpdl_root(entry);
                prefixes.push(entry);
            } else if prefixes.is_empty() {
                return Ok(Value::list(vec![Value::cons(
                    Value::from_sym_id(mode_name),
                    binding,
                )]));
            }
        }
        Ok(Value::list(prefixes))
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn minor_mode_map_entry(
    entry: &Value,
    symbol_mode: SymbolMode,
) -> Option<(SymId, Value)> {
    if !entry.is_cons() {
        return None;
    };

    let (mode, cdr) = {
        let pair_car = entry.cons_car();
        let pair_cdr = entry.cons_cdr();
        (pair_car, pair_cdr)
    };
    let mode_name = mode.as_symbol_id(symbol_mode)?;
    if cdr == Value::NIL {
        return None;
    }
    Some((mode_name, cdr))
}

fn command_remapping_list_tail(value: &Value, n: usize) -> Option<Value> {
    let mut cursor = *value;
    for _ in 0..n {
        match cursor.kind() {
            ValueKind::Cons => {
                cursor = cursor.cons_cdr();
            }
            _ => return None,
        }
    }
    Some(cursor)
}

fn command_remapping_nth_list_element(value: &Value, index: usize) -> Option<Value> {
    let tail = command_remapping_list_tail(value, index)?;
    match tail.kind() {
        ValueKind::Cons => Some(tail.cons_car()),
        _ => None,
    }
}

#[inline]
fn value_reaches_keymap_autoload(
    obarray: &Obarray,
    value: &Value,
    symbol_mode: SymbolMode,
) -> bool {
    if value.is_cons() {
        return is_keymap_autoload_form(value, symbol_mode)
            || (is_list_keymap(value, symbol_mode)
                && keymaps_have_unloaded_autoload_member(obarray, &[*value], symbol_mode));
    }
    if let Some(sym) = value.as_symbol_id(symbol_mode) {
        return resolve_indirect_function_by_id_in_obarray(obarray, sym, symbol_mode).is_some_and(
            |(_, resolved)| {
                resolved.is_cons()
                    && (is_keymap_autoload_form(&resolved, symbol_mode)
                        || (is_list_keymap(&resolved, symbol_mode)
                            && keymaps_have_unloaded_autoload_member(
                                obarray,
                                &[resolved],
                                symbol_mode,
                            )))
            },
        );
    }
    false
}

/// Bump `KEYMAP_MUTATION_EPOCH` when a symbol's function cell transitions to
/// or from an `(autoload ... keymap)` form, a symbol alias chain resolving to
/// one, or a loaded keymap whose spine transitively contains an unloaded
/// keymap autoload member (r6-F1), so cached
/// `WhereIsReverseIndex::has_unloaded_autoload_member` flags cannot go stale
/// across `fset`, `defalias`, `autoload`, `fmakunbound`, or `unload-feature`
/// (GNU `Fwhere_is_internal` runs `Fcommand_remapping` before consulting
/// `where_is_cache`, `src/keymap.c:2652`).
///
/// Note: direct `setcdr`/`setcar` surgery on a keymap list remains a known
/// `KEYMAP_MUTATION_EPOCH` caveat, matching `KEYMAP_MUTATION_EPOCH` above.
#[inline]
pub fn note_keymap_autoload_function_mutation(
    obarray: &Obarray,
    prev_fn: Option<Value>,
    new_fn: Option<Value>,
    symbol_mode: SymbolMode,
) {
    if new_fn.is_some_and(|v| value_reaches_keymap_autoload(obarray, &v, symbol_mode))
        || prev_fn.is_some_and(|v| value_reaches_keymap_autoload(obarray, &v, symbol_mode))
    {
        note_keymap_mutation();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandRemappingProbe {
    Found(Value),
    NotFound,
    NeedsAutoload,
}

fn probe_command_remapping_in_remap_submap(
    remap_val: Value,
    command: SymId,
    obarray: Option<&Obarray>,
    visited: &mut KeymapVisited,
    symbol_mode: SymbolMode,
    detect_only: bool,
) -> CommandRemappingProbe {
    let remap_map = match resolve_keymap_or_autoload(remap_val, obarray, symbol_mode) {
        Some(KeymapResolution::Loaded(map)) => map,
        Some(KeymapResolution::UnloadedAutoload(_)) => return CommandRemappingProbe::NeedsAutoload,
        None => return CommandRemappingProbe::NotFound,
    };
    let bits = remap_map.bits();
    if visited.contains(&bits) {
        return CommandRemappingProbe::NotFound;
    }
    visited.push(bits);
    let result = (|| {
        let mut found: Option<Value> = None;
        let mut cursor = remap_map.cons_cdr();
        let mut steps = 0usize;
        while cursor.is_cons() {
            steps += 1;
            if steps > MAX_KEYMAP_SPINE_STEPS {
                break;
            }
            let car = cursor.cons_car();
            if KeymapMarker::Keymap.is_value(car, symbol_mode) {
                match probe_command_remapping_in_remap_submap(
                    cursor,
                    command,
                    obarray,
                    visited,
                    symbol_mode,
                    detect_only || found.is_some(),
                ) {
                    CommandRemappingProbe::NeedsAutoload => {
                        return CommandRemappingProbe::NeedsAutoload;
                    }
                    CommandRemappingProbe::Found(v) => {
                        if found.is_none() {
                            found = Some(v);
                        }
                    }
                    CommandRemappingProbe::NotFound => {}
                }
                return found.map_or(
                    CommandRemappingProbe::NotFound,
                    CommandRemappingProbe::Found,
                );
            }
            let cdr = cursor.cons_cdr();
            if car.is_cons() {
                let entry_car = car.cons_car();
                if KeymapMarker::Keymap.is_value(entry_car, symbol_mode) {
                    match probe_command_remapping_in_remap_submap(
                        car,
                        command,
                        obarray,
                        visited,
                        symbol_mode,
                        detect_only || found.is_some(),
                    ) {
                        CommandRemappingProbe::NeedsAutoload => {
                            return CommandRemappingProbe::NeedsAutoload;
                        }
                        CommandRemappingProbe::Found(v) => {
                            if found.is_none() {
                                found = Some(v);
                            }
                        }
                        CommandRemappingProbe::NotFound => {}
                    }
                } else if !detect_only
                    && found.is_none()
                    && entry_car.as_symbol_id(symbol_mode) == Some(command)
                {
                    found = Some(car.cons_cdr());
                }
            } else if car.is_symbol(symbol_mode) {
                match resolve_keymap_or_autoload(car, obarray, symbol_mode) {
                    Some(KeymapResolution::UnloadedAutoload(_)) => {
                        return CommandRemappingProbe::NeedsAutoload;
                    }
                    Some(KeymapResolution::Loaded(submap)) => {
                        match probe_command_remapping_in_remap_submap(
                            submap,
                            command,
                            obarray,
                            visited,
                            symbol_mode,
                            detect_only || found.is_some(),
                        ) {
                            CommandRemappingProbe::NeedsAutoload => {
                                return CommandRemappingProbe::NeedsAutoload;
                            }
                            CommandRemappingProbe::Found(v) => {
                                if found.is_none() {
                                    found = Some(v);
                                }
                            }
                            CommandRemappingProbe::NotFound => {}
                        }
                    }
                    None => {}
                }
            }
            cursor = cdr;
        }
        if !cursor.is_cons() && !cursor.is_nil() {
            match resolve_keymap_or_autoload(cursor, obarray, symbol_mode) {
                Some(KeymapResolution::UnloadedAutoload(_)) => {
                    return CommandRemappingProbe::NeedsAutoload;
                }
                Some(KeymapResolution::Loaded(parent)) => {
                    match probe_command_remapping_in_remap_submap(
                        parent,
                        command,
                        obarray,
                        visited,
                        symbol_mode,
                        detect_only || found.is_some(),
                    ) {
                        CommandRemappingProbe::NeedsAutoload => {
                            return CommandRemappingProbe::NeedsAutoload;
                        }
                        CommandRemappingProbe::Found(v) => {
                            if found.is_none() {
                                found = Some(v);
                            }
                        }
                        CommandRemappingProbe::NotFound => {}
                    }
                }
                None => {}
            }
        }
        found.map_or(
            CommandRemappingProbe::NotFound,
            CommandRemappingProbe::Found,
        )
    })();
    visited.pop();
    result
}

pub fn probe_command_remapping_in_lisp_keymap_in_obarray(
    keymap: &Value,
    command: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> CommandRemappingProbe {
    // Mirror GNU `access_keymap_1` (`src/keymap.c:383-386, 465-481`): a remap
    // entry's value is a submap, so GNU keeps walking every later spine member
    // and dotted tail of the same keymap (loading any unloaded autoloads) even
    // after finding a matching `[remap CMD]` entry. Once `found.is_some()`,
    // switch to `detect_only = true` so we preserve the first match while still
    // detecting any later unloaded autoload member or dotted tail.
    fn walk(
        keymap: &Value,
        command: SymId,
        obarray: Option<&Obarray>,
        visited: &mut KeymapVisited,
        symbol_mode: SymbolMode,
        detect_only: bool,
    ) -> CommandRemappingProbe {
        let resolved_map = match resolve_keymap_or_autoload(*keymap, obarray, symbol_mode) {
            Some(KeymapResolution::Loaded(map)) => map,
            Some(KeymapResolution::UnloadedAutoload(_)) => {
                return CommandRemappingProbe::NeedsAutoload;
            }
            None => return CommandRemappingProbe::NotFound,
        };
        let bits = resolved_map.bits();
        if visited.contains(&bits) {
            return CommandRemappingProbe::NotFound;
        }
        visited.push(bits);
        let result = (|| {
            let mut found: Option<Value> = None;
            let mut cursor = if resolved_map.is_cons() {
                resolved_map.cons_cdr()
            } else {
                Value::NIL
            };

            let mut steps = 0usize;
            while cursor.is_cons() {
                steps += 1;
                if steps > MAX_KEYMAP_SPINE_STEPS {
                    break;
                }
                let car = cursor.cons_car();
                if KeymapMarker::Keymap.is_value(car, symbol_mode) {
                    match walk(
                        &cursor,
                        command,
                        obarray,
                        visited,
                        symbol_mode,
                        detect_only || found.is_some(),
                    ) {
                        CommandRemappingProbe::NeedsAutoload => {
                            return CommandRemappingProbe::NeedsAutoload;
                        }
                        CommandRemappingProbe::Found(v) => {
                            if found.is_none() {
                                found = Some(v);
                            }
                        }
                        CommandRemappingProbe::NotFound => {}
                    }
                    return found.map_or(
                        CommandRemappingProbe::NotFound,
                        CommandRemappingProbe::Found,
                    );
                }
                let cdr = cursor.cons_cdr();
                if car.is_cons() {
                    let entry_car = car.cons_car();
                    if KeymapMarker::Keymap.is_value(entry_car, symbol_mode) {
                        match walk(
                            &car,
                            command,
                            obarray,
                            visited,
                            symbol_mode,
                            detect_only || found.is_some(),
                        ) {
                            CommandRemappingProbe::NeedsAutoload => {
                                return CommandRemappingProbe::NeedsAutoload;
                            }
                            CommandRemappingProbe::Found(v) => {
                                if found.is_none() {
                                    found = Some(v);
                                }
                            }
                            CommandRemappingProbe::NotFound => {}
                        }
                    } else if KeymapMarker::Remap.is_value(entry_car, symbol_mode) {
                        match probe_command_remapping_in_remap_submap(
                            car.cons_cdr(),
                            command,
                            obarray,
                            visited,
                            symbol_mode,
                            detect_only || found.is_some(),
                        ) {
                            CommandRemappingProbe::NeedsAutoload => {
                                return CommandRemappingProbe::NeedsAutoload;
                            }
                            CommandRemappingProbe::Found(v) => {
                                if found.is_none() {
                                    found = Some(v);
                                }
                            }
                            CommandRemappingProbe::NotFound => {}
                        }
                    }
                } else if car.is_symbol(symbol_mode) {
                    match resolve_keymap_or_autoload(car, obarray, symbol_mode) {
                        Some(KeymapResolution::UnloadedAutoload(_)) => {
                            return CommandRemappingProbe::NeedsAutoload;
                        }
                        Some(KeymapResolution::Loaded(submap)) => {
                            match walk(
                                &submap,
                                command,
                                obarray,
                                visited,
                                symbol_mode,
                                detect_only || found.is_some(),
                            ) {
                                CommandRemappingProbe::NeedsAutoload => {
                                    return CommandRemappingProbe::NeedsAutoload;
                                }
                                CommandRemappingProbe::Found(v) => {
                                    if found.is_none() {
                                        found = Some(v);
                                    }
                                }
                                CommandRemappingProbe::NotFound => {}
                            }
                        }
                        None => {}
                    }
                }
                cursor = cdr;
            }

            if !cursor.is_cons() && !cursor.is_nil() {
                match resolve_keymap_or_autoload(cursor, obarray, symbol_mode) {
                    Some(KeymapResolution::UnloadedAutoload(_)) => {
                        return CommandRemappingProbe::NeedsAutoload;
                    }
                    Some(KeymapResolution::Loaded(parent)) => {
                        match walk(
                            &parent,
                            command,
                            obarray,
                            visited,
                            symbol_mode,
                            detect_only || found.is_some(),
                        ) {
                            CommandRemappingProbe::NeedsAutoload => {
                                return CommandRemappingProbe::NeedsAutoload;
                            }
                            CommandRemappingProbe::Found(v) => {
                                if found.is_none() {
                                    found = Some(v);
                                }
                            }
                            CommandRemappingProbe::NotFound => {}
                        }
                    }
                    None => {}
                }
            }

            found.map_or(
                CommandRemappingProbe::NotFound,
                CommandRemappingProbe::Found,
            )
        })();
        visited.pop();
        result
    }

    let mut visited = KeymapVisited::new();
    walk(keymap, command, obarray, &mut visited, symbol_mode, false)
}

pub fn probe_command_remapping_in_keymaps_in_obarray(
    keymaps: &[Value],
    command: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> CommandRemappingProbe {
    for (idx, keymap) in keymaps.iter().enumerate() {
        match probe_command_remapping_in_lisp_keymap_in_obarray(
            keymap,
            command,
            obarray,
            symbol_mode,
        ) {
            CommandRemappingProbe::NotFound => {}
            CommandRemappingProbe::NeedsAutoload => return CommandRemappingProbe::NeedsAutoload,
            CommandRemappingProbe::Found(raw) => {
                if let Some(obarray) = obarray
                    && keymaps_have_unloaded_autoload_member(
                        obarray,
                        &keymaps[idx + 1..],
                        symbol_mode,
                    )
                {
                    return CommandRemappingProbe::NeedsAutoload;
                }
                return CommandRemappingProbe::Found(raw);
            }
        }
    }
    CommandRemappingProbe::NotFound
}

pub fn command_remapping_lookup_in_lisp_keymap(
    keymap: &Value,
    command: SymId,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    command_remapping_lookup_in_lisp_keymap_in_obarray(keymap, command, None, symbol_mode)
}

pub fn command_remapping_lookup_in_lisp_keymap_in_obarray(
    keymap: &Value,
    command: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    match probe_command_remapping_in_lisp_keymap_in_obarray(keymap, command, obarray, symbol_mode) {
        CommandRemappingProbe::Found(raw) => Some(raw),
        CommandRemappingProbe::NotFound | CommandRemappingProbe::NeedsAutoload => None,
    }
}

fn command_remapping_menu_item_target(value: &Value, symbol_mode: SymbolMode) -> Option<Value> {
    if !value.is_cons() {
        return None;
    };
    let pair_car = value.cons_car();
    let pair_cdr = value.cons_cdr();
    if !KeymapMarker::MenuItem.is_value(pair_car, symbol_mode) {
        return None;
    }

    let tail = pair_cdr;
    let title = command_remapping_nth_list_element(&tail, 0)?;
    if title.is_nil() {
        return None;
    }
    command_remapping_nth_list_element(&tail, 1)
}

pub fn command_remapping_normalize_target(raw: Value, symbol_mode: SymbolMode) -> Value {
    if let Some(menu_target) = command_remapping_menu_item_target(&raw, symbol_mode) {
        return if menu_target.is_integer() {
            Value::NIL
        } else {
            menu_target
        };
    }
    if eq_value_swp(&raw, &Value::T, symbol_mode == SymbolMode::Positioned) || raw.is_fixnum() {
        return Value::NIL;
    }
    raw
}

fn command_remapping_lookup_in_keymap_value(
    keymap: &Value,
    command: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    command_remapping_lookup_in_lisp_keymap_in_obarray(keymap, command, obarray, symbol_mode)
        .map(|value| command_remapping_normalize_target(value, symbol_mode))
}

pub fn command_remapping_lookup_in_keymaps(
    keymaps: &[Value],
    command: SymId,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    command_remapping_lookup_in_keymaps_in_obarray(keymaps, command, None, symbol_mode)
}

pub fn command_remapping_lookup_in_keymaps_in_obarray(
    keymaps: &[Value],
    command: SymId,
    obarray: Option<&Obarray>,
    symbol_mode: SymbolMode,
) -> Option<Value> {
    for keymap in keymaps {
        if let Some(value) =
            command_remapping_lookup_in_keymap_value(keymap, command, obarray, symbol_mode)
        {
            return Some(value);
        }
    }
    None
}

/// Whether any keymap in `keymaps` contains an unloaded `(autoload ... keymap)`
/// symbol member, dotted tail, or `remap` submap value along its spine.
///
/// Walks ONLY spine cons cells (N2): never enumerates char-tables or vectors,
/// and uses an inline stack-backed `KeymapVisited` so the per-keystroke remap
/// gate performs zero heap allocations in the common case. Also inspects
/// `(remap . VAL)` entries (N10) so autoloaded remap submaps are not missed.
pub fn keymaps_have_unloaded_autoload_member(
    obarray: &Obarray,
    keymaps: &[Value],
    symbol_mode: SymbolMode,
) -> bool {
    fn check(
        obarray: &Obarray,
        keymap: &Value,
        visited: &mut KeymapVisited,
        symbol_mode: SymbolMode,
    ) -> bool {
        let resolved = match resolve_keymap_or_autoload(*keymap, Some(obarray), symbol_mode) {
            Some(KeymapResolution::Loaded(map)) => map,
            Some(KeymapResolution::UnloadedAutoload(_)) => return true,
            None => return false,
        };
        let bits = resolved.bits();
        if visited.contains(&bits) {
            return false;
        }
        visited.push(bits);
        let found = (|| {
            let Some(mut cursor) = keymap_binding_spine(&resolved, symbol_mode) else {
                return false;
            };
            let mut steps = 0usize;
            while cursor.is_cons() {
                steps += 1;
                if steps > MAX_KEYMAP_SPINE_STEPS {
                    return false;
                }
                let element = cursor.cons_car();
                if KeymapMarker::Keymap.is_value(element, symbol_mode) {
                    return check(obarray, &cursor, visited, symbol_mode);
                }
                let rest = cursor.cons_cdr();
                if element.is_cons() {
                    let entry_car = element.cons_car();
                    if KeymapMarker::Keymap.is_value(entry_car, symbol_mode) {
                        if check(obarray, &element, visited, symbol_mode) {
                            return true;
                        }
                    } else if KeymapMarker::Remap.is_value(entry_car, symbol_mode) {
                        let remap_val = element.cons_cdr();
                        if check(obarray, &remap_val, visited, symbol_mode) {
                            return true;
                        }
                    }
                } else if element.is_symbol(symbol_mode) {
                    match resolve_keymap_or_autoload(element, Some(obarray), symbol_mode) {
                        Some(KeymapResolution::UnloadedAutoload(_)) => return true,
                        Some(KeymapResolution::Loaded(submap)) => {
                            if check(obarray, &submap, visited, symbol_mode) {
                                return true;
                            }
                        }
                        None => {}
                    }
                }
                cursor = rest;
            }
            if !cursor.is_nil() {
                match resolve_keymap_or_autoload(cursor, Some(obarray), symbol_mode) {
                    Some(KeymapResolution::UnloadedAutoload(_)) => return true,
                    Some(KeymapResolution::Loaded(parent)) => {
                        return check(obarray, &parent, visited, symbol_mode);
                    }
                    None => {}
                }
            }
            false
        })();
        visited.pop();
        found
    }

    let mut visited = KeymapVisited::new();
    keymaps
        .iter()
        .any(|keymap| check(obarray, keymap, &mut visited, symbol_mode))
}

/// GNU `Fcommand_remapping` (`src/keymap.c:1217-1243`) goes through
/// `Flookup_key` / `Fkey_binding` -> `access_keymap(..., autoload=1)`, which
/// autoloads any `(autoload ... keymap)` composed members or dotted symbol
/// tails while looking up `[remap COMMAND]` and evaluates menu-item `:filter`s.
pub fn command_remapping_lookup_in_keymaps_autoload(
    ctx: &mut Context,
    keymaps: &[Value],
    command: SymId,
) -> Result<Option<Value>, Flow> {
    if keymaps.is_empty() {
        return Ok(None);
    }
    let events = [
        KeymapMarker::Remap.symbol_value(),
        Value::from_sym_id(command),
    ];
    let raw = lookup_key_in_keymaps_in_obarray_runtime(ctx, keymaps, &events, false)?;
    if raw.is_nil() || raw.is_fixnum() {
        return Ok(None);
    }
    let normalized = command_remapping_normalize_target(raw, ctx.symbol_mode());
    if normalized.is_nil() {
        Ok(None)
    } else {
        Ok(Some(normalized))
    }
}

/// Runtime twin of [`command_remapping_lookup_in_keymaps`] that resolves a
/// menu-item `:filter` on the remap target via [`get_keyelt_runtime`] (GNU
/// `get_keyelt` with autoload=true) and autoloads composed keymap symbols.
pub(crate) fn command_remapping_lookup_in_keymaps_runtime(
    ctx: &mut Context,
    keymaps: &[Value],
    command: SymId,
) -> Result<Option<Value>, Flow> {
    let symbol_mode = ctx.symbol_mode();
    for (idx, keymap) in keymaps.iter().enumerate() {
        let raw = match probe_command_remapping_in_lisp_keymap_in_obarray(
            keymap,
            command,
            Some(ctx.obarray()),
            symbol_mode,
        ) {
            CommandRemappingProbe::NeedsAutoload => {
                return command_remapping_lookup_in_keymaps_autoload(ctx, keymaps, command);
            }
            CommandRemappingProbe::NotFound => continue,
            CommandRemappingProbe::Found(raw) => {
                if keymaps_have_unloaded_autoload_member(
                    ctx.obarray(),
                    &keymaps[idx + 1..],
                    symbol_mode,
                ) {
                    return command_remapping_lookup_in_keymaps_autoload(ctx, keymaps, command);
                }
                raw
            }
        };
        let resolved = get_keyelt_runtime(ctx, raw, true)?;
        let normalized = command_remapping_normalize_target(resolved, symbol_mode);
        if !normalized.is_nil() {
            return Ok(Some(normalized));
        }
    }
    Ok(None)
}

pub fn command_remapping_command_name(command: &Value, symbol_mode: SymbolMode) -> Option<SymId> {
    command.as_symbol_id(symbol_mode)
}

/// GNU `Fcommand_remapping (COMMAND, Qnil, Qnil)`: the one-level remapping of
/// COMMAND in the currently active keymaps, or nil.
///
/// `read_key_sequence` asks this once for every command it returns
/// (keyboard.c:11863-11868) and `command_loop_1` reuses the answer
/// (keyboard.c:1464-1495).  It is the raw active-map answer, without the
/// menu-item resolution `key-binding` performs, because that is what GNU's
/// `Fcommand_remapping` returns.
pub fn command_remapping_in_active_maps(ctx: &Context, command: Value) -> Result<Value, Flow> {
    let symbol_mode = ctx.symbol_mode();
    let Some(command_name) = command.as_symbol_id(symbol_mode) else {
        return Ok(Value::NIL);
    };
    let active_maps =
        current_active_maps_for_position_read_only(ctx, OverridingMapPolicy::Obey, None)?;
    Ok(command_remapping_lookup_in_keymaps_in_obarray(
        &active_maps,
        command_name,
        Some(ctx.obarray()),
        symbol_mode,
    )
    .unwrap_or(Value::NIL))
}

pub fn key_binding_apply_remap_in_active_maps(
    ctx: &mut Context,
    active_maps: &[Value],
    binding: Value,
    no_remap: bool,
) -> EvalResult {
    let symbol_mode = ctx.symbol_mode();
    if no_remap {
        return Ok(binding);
    }
    let Some(command_name) = binding.as_symbol_id(symbol_mode) else {
        return Ok(binding);
    };
    match command_remapping_lookup_in_keymaps_runtime(ctx, active_maps, command_name)? {
        Some(remapped) if !remapped.is_nil() => Ok(remapped),
        _ => Ok(binding),
    }
}

/// Look up a key sequence in a keymap, following prefix keymaps and parent chains.
/// Returns the binding Value, or the number of keys matched (as `Value::Int`)
/// when the sequence resolves through a non-keymap binding.
pub fn lookup_keymap_with_partial(
    keymap: &Value,
    emacs_events: &[Value],
    symbol_mode: SymbolMode,
) -> Value {
    if emacs_events.is_empty() {
        return *keymap;
    }
    list_keymap_lookup_seq(keymap, emacs_events, symbol_mode)
}

/// Create a full list keymap: `(keymap CHAR-TABLE)` with subtype `keymap`,
/// matching GNU `Fmake_keymap` (`src/keymap.c:93-107`, `Fmake_char_table (Qkeymap, Qnil)`).
pub fn make_list_keymap() -> Value {
    let char_table = make_char_table_value(KeymapMarker::Keymap.symbol_value(), Value::NIL);
    Value::list(vec![KeymapMarker::Keymap.symbol_value(), char_table])
}

/// Resolve keymap objects and function aliases, optionally loading prefix
/// autoloads and retrying their updated definitions as GNU get_keymap does.
/// Once autoloading begins, keep the original argument rooted through every
/// retry until the operation returns, including nonlocal load exits.
pub fn get_keymap_in_runtime(
    eval: &mut Context,
    value: &Value,
    error_if_not_keymap: bool,
    autoload: bool,
) -> EvalResult {
    let original = *value;
    let root_scope = eval.save_specpdl_roots();
    let result = (|| {
        let mut current = original;

        loop {
            let symbol_mode = eval.symbol_mode();
            if current.is_nil() {
                break;
            }
            if is_list_keymap(&current, symbol_mode) {
                return Ok(current);
            }

            let Some(symbol) = keymap_symbol_id(&current, symbol_mode) else {
                break;
            };
            let Some((_, function)) =
                resolve_indirect_function_by_id_in_obarray(eval.obarray(), symbol, symbol_mode)
            else {
                break;
            };

            if is_list_keymap(&function, symbol_mode) {
                return Ok(function);
            }

            if is_keymap_autoload_form(&function, symbol_mode) {
                if autoload {
                    // A filter may have returned an ephemeral positioned symbol.
                    // Retain it for this operation once loading can run Lisp;
                    // all subsequent retries must inspect that same argument.
                    eval.push_specpdl_root(original);
                    let loaded = crate::emacs_core::autoload::builtin_autoload_do_load(
                        eval,
                        &[function, original, Value::NIL],
                    )?;
                    // Retry the original symbol after a definition changes: the
                    // file may install another keymap autoload or an alias. An
                    // internal compiler override can return without changing the
                    // function cell, so keep its returned definition in that case.
                    let updated = resolve_indirect_function_by_id_in_obarray(
                        eval.obarray(),
                        symbol,
                        eval.symbol_mode(),
                    )
                    .map(|(_, definition)| definition);
                    match updated {
                        Some(updated) if updated.bits() == function.bits() => {
                            // An override can return this same autoloaded
                            // symbol without updating its function cell. Stop
                            // once following it would repeat this resolution.
                            if keymap_symbol_id(&loaded, eval.symbol_mode()) == Some(symbol) {
                                break;
                            }
                            current = loaded;
                        }
                        _ => current = original,
                    }
                    continue;
                }
                if !error_if_not_keymap {
                    return Ok(original);
                }
            }

            break;
        }

        if error_if_not_keymap {
            Err(signal(
                LispCondition::WrongTypeArgument,
                vec![Value::symbol("keymapp"), original],
            ))
        } else {
            Ok(Value::NIL)
        }
    })();
    eval.restore_specpdl_roots(root_scope);
    result
}

pub fn maybe_keymap_in_runtime(eval: &mut Context, value: &Value, autoload: bool) -> EvalResult {
    let resolved = get_keymap_in_runtime(eval, value, false, autoload)?;
    if is_list_keymap(&resolved, eval.symbol_mode()) {
        Ok(resolved)
    } else {
        Ok(Value::NIL)
    }
}

/// Look up one event for a caller that holds the evaluator, resolving the
/// definition exactly as GNU `access_keymap` does with `autoload` set: a
/// menu-item `:filter` runs, and a filter result that is a prefix keymap is
/// composed with the parent chain's prefix for the same event before the walk
/// descends.
/// Get the parent keymap (last CDR that is itself a keymap).
pub fn list_keymap_parent(keymap: &Value, symbol_mode: SymbolMode) -> Value {
    list_keymap_parent_in_obarray(None, keymap, symbol_mode)
}

/// Get the parent keymap, resolving a non-cons dotted symbol tail through
/// `obarray` when provided (GNU `keymap_parent`, `src/keymap.c:236-251`).
pub fn list_keymap_parent_in_obarray(
    obarray: Option<&Obarray>,
    keymap: &Value,
    symbol_mode: SymbolMode,
) -> Value {
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return Value::NIL;
    };
    let mut steps = 0usize;
    while cursor.is_cons() {
        // Check if cursor itself is a parent keymap before treating as alist entry
        if is_list_keymap(&cursor, symbol_mode) {
            return cursor;
        }
        steps += 1;
        if steps > MAX_KEYMAP_SPINE_STEPS {
            return Value::NIL;
        }
        let entry_cdr = cursor.cons_cdr();
        if entry_cdr.is_nil() {
            return Value::NIL;
        }
        cursor = entry_cdr;
    }
    if !cursor.is_nil() {
        return resolve_keymap_or_autoload(cursor, obarray, symbol_mode)
            .map(|resolved| resolved.as_value())
            .unwrap_or(Value::NIL);
    }
    Value::NIL
}

/// Runtime twin of [`list_keymap_parent_in_obarray`] that autoloads a dotted
/// symbol parent when `autoload` is true (GNU `keymap_parent`, `keymap.c:250`).
pub fn list_keymap_parent_in_runtime(
    eval: &mut Context,
    keymap: &Value,
    autoload: bool,
) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return Ok(Value::NIL);
    };
    let mut steps = 0usize;
    while cursor.is_cons() {
        if is_list_keymap(&cursor, symbol_mode) {
            return Ok(cursor);
        }
        steps += 1;
        if steps > MAX_KEYMAP_SPINE_STEPS {
            return Ok(Value::NIL);
        }
        let entry_cdr = cursor.cons_cdr();
        if entry_cdr.is_nil() {
            return Ok(Value::NIL);
        }
        cursor = entry_cdr;
    }
    if !cursor.is_nil() {
        return get_keymap_in_runtime(eval, &cursor, false, autoload);
    }
    Ok(Value::NIL)
}

/// Enumerate the keymaps embedded at a keymap's own level: the inline
/// sub-keymaps of a composed keymap `(keymap SUBMAP... . PARENT)` (produced by
/// `make-composed-keymap`, e.g. evil/general active state maps) plus the parent
/// keymap in the spine tail. All of these share the containing keymap's prefix,
/// mirroring GNU `map_keymap` / `Faccessible_keymaps`, which descend into
/// composed submaps and parents alike. Bindings and `(key . binding)` conses at
/// this level are NOT returned (those are the containing map's own bindings).
pub fn list_keymap_sibling_keymaps(keymap: &Value, symbol_mode: SymbolMode) -> Vec<Value> {
    list_keymap_sibling_keymaps_in_obarray(None, keymap, symbol_mode)
}

/// [`list_keymap_sibling_keymaps`] with `obarray` so composed submap symbols
/// and dotted symbol parents resolve through function indirection just like
/// GNU `get_keymap`.
pub fn list_keymap_sibling_keymaps_in_obarray(
    obarray: Option<&Obarray>,
    keymap: &Value,
    symbol_mode: SymbolMode,
) -> Vec<Value> {
    let mut siblings = Vec::new();
    let Some(mut cursor) = keymap_binding_spine(keymap, symbol_mode) else {
        return siblings;
    };
    let mut steps = 0usize;
    while cursor.is_cons() {
        // The spine tail is a parent keymap `(keymap ...)`.
        if is_list_keymap(&cursor, symbol_mode) {
            siblings.push(cursor);
            return siblings;
        }
        steps += 1;
        if steps > MAX_KEYMAP_SPINE_STEPS {
            return siblings;
        }
        let entry_car = cursor.cons_car();
        // An inline element that is itself a keymap (or symbol naming one) is
        // a composed submap; a `(KEY . BINDING)` cons is an ordinary binding
        // and is left to the containing map's own scan.
        if let Some(submap) = resolve_keymap(entry_car, obarray, symbol_mode) {
            siblings.push(submap);
        }
        cursor = cursor.cons_cdr();
    }
    if !cursor.is_nil()
        && let Some(parent) = resolve_keymap(cursor, obarray, symbol_mode)
    {
        siblings.push(parent);
    }
    siblings
}

/// Check whether `target` appears in `keymap`'s parent chain.
pub fn list_keymap_inherits_from(keymap: &Value, target: &Value, symbol_mode: SymbolMode) -> bool {
    list_keymap_inherits_from_in_obarray(None, keymap, target, symbol_mode)
}

/// Check whether `target` appears in `keymap`'s parent chain, resolving dotted
/// symbol parents through `obarray` when provided.
///
/// Uses a visited set rather than a fixed depth cap so arbitrarily deep parent
/// chains (e.g. > 64 levels, GNU `keymap_memberp`, `src/keymap.c:263-269`)
/// still detect cycles while pre-existing symbol-tail cycles terminate cleanly.
pub fn list_keymap_inherits_from_in_obarray(
    obarray: Option<&Obarray>,
    keymap: &Value,
    target: &Value,
    symbol_mode: SymbolMode,
) -> bool {
    let mut current = *keymap;
    let mut visited = rustc_hash::FxHashSet::default();
    while is_list_keymap(&current, symbol_mode) {
        // Use pointer identity (eq), not structural equality (equal),
        // to detect cycles. Two keymaps with the same content are NOT
        // the same keymap.
        if eq_value_swp(&current, target, symbol_mode == SymbolMode::Positioned) {
            return true;
        }
        if !visited.insert(current.bits()) {
            return false;
        }
        current = list_keymap_parent_in_obarray(obarray, &current, symbol_mode);
    }
    false
}

fn where_is_expect_keymap_in_obarray(
    obarray: &Obarray,
    value: &Value,
    symbol_mode: SymbolMode,
) -> Result<Value, Flow> {
    get_keymap_in_obarray(obarray, value, true, symbol_mode)
}

fn where_is_explicit_keymaps_in_context(ctx: &Context, value: &Value) -> Result<Vec<Value>, Flow> {
    let symbol_mode = ctx.symbol_mode();
    if is_list_keymap(value, symbol_mode) {
        let keymap = where_is_expect_keymap_in_obarray(&ctx.obarray, value, symbol_mode)?;
        let mut keymaps = vec![keymap];
        let global_map = ctx.current_global_map();
        if is_list_keymap(&global_map, symbol_mode) && global_map != keymap {
            keymaps.push(global_map);
        }
        return Ok(keymaps);
    }

    if value.is_cons()
        && maybe_keymap_in_obarray(&ctx.obarray, &value.cons_car(), symbol_mode)
            .is_some_and(|keymap| is_list_keymap(&keymap, symbol_mode))
        && let Some(items) = list_to_vec(value)
    {
        let mut keymaps = Vec::with_capacity(items.len());
        for item in items {
            keymaps.push(where_is_expect_keymap_in_obarray(
                &ctx.obarray,
                &item,
                symbol_mode,
            )?);
        }
        return Ok(keymaps);
    }

    let keymap = if value.is_cons() {
        *value
    } else {
        where_is_expect_keymap_in_obarray(&ctx.obarray, value, symbol_mode)?
    };
    let mut keymaps = vec![keymap];
    let global_map = ctx.current_global_map();
    if is_list_keymap(&global_map, symbol_mode) && global_map != keymap {
        keymaps.push(global_map);
    }
    Ok(keymaps)
}

pub fn where_is_keymaps_in_context(
    ctx: &mut Context,
    value: Option<&Value>,
) -> Result<Vec<Value>, Flow> {
    // GNU `Fwhere_is_internal' with a nil KEYMAP uses
    // `Fcurrent_active_maps (Qnil, Qnil)' -- olp = nil, so the overriding maps
    // (`overriding-local-map' / `overriding-terminal-local-map') are EXCLUDED,
    // unlike `key-binding' which passes olp = t. So `where-is-internal' never
    // reports a key bound only in an overriding map.
    match value {
        Some(keymap_arg) if keymap_arg.is_nil() => {
            Ok(
                current_active_maps_for_position(ctx, OverridingMapPolicy::Ignore, None)
                    .unwrap_or_default(),
            )
        }
        Some(keymap_arg) => where_is_explicit_keymaps_in_context(ctx, keymap_arg),
        None => Ok(
            current_active_maps_for_position(ctx, OverridingMapPolicy::Ignore, None)
                .unwrap_or_default(),
        ),
    }
}

/// Define a key in a keymap, auto-creating prefix maps for multi-key sequences.
///
/// Returns `Err` if an intermediate key is already bound to a non-prefix
/// command (matching GNU Emacs behavior which signals an error).
pub fn list_keymap_define_seq(
    keymap: Value,
    events: &[Value],
    def: Value,
    symbol_mode: SymbolMode,
) -> Result<(), String> {
    note_keymap_mutation();
    if events.is_empty() {
        return Ok(());
    }
    if events.len() == 1 {
        list_keymap_define(keymap, events[0], def, symbol_mode);
        return Ok(());
    }

    let mut current_map = keymap;
    for (i, event) in events.iter().enumerate() {
        if i == events.len() - 1 {
            list_keymap_define(current_map, *event, def, symbol_mode);
            return Ok(());
        }
        // Use noinherit: only look in current keymap level for prefix,
        // matching GNU Emacs define-key which uses access_keymap(noinherit=1)
        let binding = list_keymap_lookup_one_noinherit(&current_map, event, symbol_mode);
        if is_list_keymap(&binding, symbol_mode) {
            current_map = binding;
        } else if binding.is_nil() {
            // No binding at this level, create a new prefix keymap
            let prefix_map = make_sparse_list_keymap();
            list_keymap_define(current_map, *event, prefix_map, symbol_mode);
            current_map = prefix_map;
        } else {
            // Non-prefix binding found — error (matching GNU Emacs)
            let full = describe_event_sequence(events, symbol_mode);
            let prefix = describe_event_sequence(&events[..=i], symbol_mode);
            return Err(format!(
                "Key sequence {full} starts with non-prefix key {prefix}"
            ));
        }
    }
    Ok(())
}

/// Extended version of define-seq that supports the REMOVE flag.
pub fn list_keymap_define_seq_in_obarray_ex(
    obarray: &Obarray,
    keymap: Value,
    events: &[Value],
    def: Value,
    remove: bool,
    symbol_mode: SymbolMode,
) -> Result<(), String> {
    note_keymap_mutation();
    if events.is_empty() {
        return Ok(());
    }
    if events.len() == 1 {
        if remove {
            list_keymap_remove(keymap, events[0], symbol_mode);
        } else {
            list_keymap_define(keymap, events[0], def, symbol_mode);
        }
        return Ok(());
    }

    let mut current_map = keymap;
    for (i, event) in events.iter().enumerate() {
        if i == events.len() - 1 {
            if remove {
                list_keymap_remove(current_map, *event, symbol_mode);
            } else {
                list_keymap_define(current_map, *event, def, symbol_mode);
            }
            return Ok(());
        }
        // Use noinherit: only look in current keymap level for prefix,
        // matching GNU Emacs define-key which uses access_keymap(noinherit=1)
        let binding =
            list_keymap_access_in_obarray(&current_map, event, true, false, obarray, symbol_mode);
        if let Some(prefix_map) =
            resolve_prefix_keymap_binding_in_obarray(obarray, &binding, symbol_mode)
        {
            current_map = prefix_map;
        } else if binding.is_nil() {
            // No binding, create a new prefix keymap.
            // Matches GNU `define_as_prefix` (keymap.c:1446-1452).
            let prefix_map = make_sparse_list_keymap();
            list_keymap_define(current_map, *event, prefix_map, symbol_mode);
            current_map = prefix_map;
        } else {
            // GNU `Fdefine_key` only calls `define_as_prefix` after
            // `access_keymap` returns nil.  Existing non-prefix bindings are
            // errors, even though a fresh undefined key is promoted to a new
            // prefix keymap.
            let full = describe_event_sequence(events, symbol_mode);
            let prefix = describe_event_sequence(&events[..=i], symbol_mode);
            return Err(format!(
                "Key sequence {full} starts with non-prefix key {prefix}"
            ));
        }
    }
    Ok(())
}

/// Define a sequence with runtime prefix resolution and the REMOVE flag.
/// Menu-item filters must run before deciding whether a binding is a prefix,
/// just as in GNU `access_keymap(..., noinherit=true, autoload=true)`.
pub fn list_keymap_define_seq_runtime_ex(
    ctx: &mut Context,
    keymap: Value,
    events: &[Value],
    def: Value,
    remove: bool,
) -> Result<(), Flow> {
    let symbol_mode = ctx.symbol_mode();
    note_keymap_mutation();
    if events.is_empty() {
        return Ok(());
    }
    if events.len() == 1 {
        KeySequenceUse::Define.report_invalid_event(ctx, events, 0)?;
        if remove {
            list_keymap_remove(keymap, events[0], symbol_mode);
        } else {
            list_keymap_define(keymap, events[0], def, symbol_mode);
        }
        return Ok(());
    }

    // Filters can run arbitrary Lisp, including GC and replacing the original
    // bindings. Keep resolved maps, the definition and heap events alive for
    // the entire walk, including maps returned only by a filter.
    let root_scope = ctx.save_specpdl_roots();
    ctx.push_specpdl_root(keymap);
    ctx.push_specpdl_root(def);
    for event in events {
        ctx.push_specpdl_root(*event);
    }
    let result = (|| {
        let mut current_map = keymap;
        for (i, event) in events.iter().enumerate() {
            KeySequenceUse::Define.report_invalid_event(ctx, events, i)?;
            let symbol_mode = ctx.symbol_mode();
            if i == events.len() - 1 {
                if remove {
                    list_keymap_remove(current_map, *event, symbol_mode);
                } else {
                    list_keymap_define(current_map, *event, def, symbol_mode);
                }
                return Ok(());
            }
            // Use noinherit: only look in current keymap level for prefix,
            // matching GNU Emacs define-key which uses access_keymap(noinherit=1)
            let binding = list_keymap_access_with_event(
                &current_map,
                KeymapLookupEvent::from_event(*event, symbol_mode),
                true,
                false,
                true,
                &mut &mut *ctx,
                symbol_mode,
            )?;
            // GNU Fdefine_key resolves intermediate bindings with autoload
            // enabled, including symbols that name unloaded prefix keymaps.
            let prefix_map = maybe_keymap_in_runtime(ctx, &binding, true)?;
            let symbol_mode = ctx.symbol_mode();
            if !prefix_map.is_nil() {
                current_map = prefix_map;
            } else if binding.is_nil() {
                // No binding, create a new prefix keymap.
                // Matches GNU `define_as_prefix` (keymap.c:1446-1452).
                let prefix_map = make_sparse_list_keymap();
                list_keymap_define(current_map, *event, prefix_map, symbol_mode);
                current_map = prefix_map;
            } else {
                // GNU `Fdefine_key` only calls `define_as_prefix` after
                // `access_keymap` returns nil.  Existing non-prefix bindings are
                // errors, even though a fresh undefined key is promoted to a new
                // prefix keymap.
                let full = describe_event_sequence(events, symbol_mode);
                let prefix = describe_event_sequence(&events[..=i], symbol_mode);
                return Err(signal(
                    "error",
                    vec![Value::string(format!(
                        "Key sequence {full} starts with non-prefix key {prefix}"
                    ))],
                ));
            }
            ctx.push_specpdl_root(current_map);
        }
        Ok(())
    })();
    ctx.restore_specpdl_roots(root_scope);
    result
}

/// Generate a human-readable description of an event sequence for error messages.
/// Uses the same format as GNU Emacs `key-description`: function keys use
/// angle brackets (e.g., `<f1>`), characters use their standard description.
fn describe_event_sequence(events: &[Value], symbol_mode: SymbolMode) -> String {
    use neovm_value::keyboard_pure::describe_single_key_value;
    events
        .iter()
        .map(|e| {
            // An error message is Rust text, so decode here, where the loss is
            // visible and harmless; the Lisp-facing builders keep the bytes.
            describe_single_key_value(e, false, symbol_mode)
                .map(|bytes| neovm_value::emacs_char::to_utf8_lossy(&bytes))
                .unwrap_or_else(|_| {
                    if let Some(name) = e.as_symbol_name(symbol_mode) {
                        format!("<{}>", name)
                    } else {
                        format!("{:?}", e)
                    }
                })
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Deep-copy a keymap cons-list structure.
///
/// Mirrors GNU Emacs `copy_keymap_1`:
/// - Copies the cons-list structure
/// - Deep-copies char-tables (via vector clone + recursive entry copy)
/// - Recursively copies sub-keymaps (prefix key maps)
/// - Copies alist bindings whose values are keymaps
/// - Preserves parent keymap as shared (not recursively copied)
pub fn list_keymap_copy(keymap: &Value, symbol_mode: SymbolMode) -> Value {
    list_keymap_copy_impl(keymap, 0, symbol_mode)
}

fn list_keymap_copy_impl(keymap: &Value, depth: usize, symbol_mode: SymbolMode) -> Value {
    if depth > 100 {
        tracing::warn!("list_keymap_copy: recursion depth limit, possible infinite loop");
        return *keymap;
    }

    if !keymap.is_cons() {
        return *keymap;
    };
    let pair_car = keymap.cons_car();
    let pair_cdr = keymap.cons_cdr();
    if !KeymapMarker::Keymap.is_value(pair_car, symbol_mode) {
        return *keymap;
    }

    let mut elements = vec![KeymapMarker::Keymap.symbol_value()];
    let mut cursor = pair_cdr;
    let mut tail_parent = Value::NIL;

    while cursor.is_cons() {
        if is_list_keymap(&cursor, symbol_mode) {
            // Parent keymap: keep shared (don't recursively copy parent chain)
            tail_parent = cursor;
            break;
        }
        let entry_car = cursor.cons_car();
        let entry_cdr = cursor.cons_cdr();

        if is_char_table(&entry_car) {
            // Deep-copy char-table: clone the vector, then recursively copy
            // any keymap entries within it.
            elements.push(copy_char_table_for_keymap(&entry_car, depth, symbol_mode));
        } else if is_list_keymap(&entry_car, symbol_mode) {
            // Nested keymap element — recursively copy
            elements.push(list_keymap_copy_impl(&entry_car, depth + 1, symbol_mode));
        } else if entry_car.is_cons() {
            // Alist entry (EVENT . DEF) — copy the cons, recurse if DEF is a keymap
            let binding_car = entry_car.cons_car();
            let binding_cdr = entry_car.cons_cdr();
            let copied_def = copy_keymap_item(&binding_cdr, depth, symbol_mode);
            elements.push(Value::cons(binding_car, copied_def));
        } else {
            elements.push(entry_car);
        }

        cursor = entry_cdr;
    }

    // Build the new list
    let mut result = tail_parent;
    for elem in elements.into_iter().rev() {
        result = Value::cons(elem, result);
    }
    result
}

/// Copy a keymap item (the DEF part of an alist entry).
/// If it's a keymap, recursively copy it. Otherwise return as-is.
/// Mirrors GNU `copy_keymap_item`.
fn copy_keymap_item(item: &Value, depth: usize, symbol_mode: SymbolMode) -> Value {
    if is_list_keymap(item, symbol_mode) {
        return list_keymap_copy_impl(item, depth + 1, symbol_mode);
    }
    // Handle menu items etc. — for now, just return as-is for non-keymaps
    *item
}

/// Deep-copy a char-table used in a keymap.
///
/// GNU `copy_keymap_1` first calls `copy-sequence` on the char-table, then
/// walks the copied table with `map_char_table` and replaces each binding with
/// `copy_keymap_item`.
fn copy_char_table_for_keymap(ct: &Value, depth: usize, symbol_mode: SymbolMode) -> Value {
    let Some(copied) =
        neovm_text::emacs_core::chartable::copy_char_table_with_symbols(*ct, symbol_mode)
    else {
        return *ct;
    };

    let Ok(entries) = neovm_text::emacs_core::chartable::char_table_local_entries_with_symbols(
        &copied,
        symbol_mode,
    ) else {
        return copied;
    };
    for (range, value) in entries {
        let copied_value = copy_keymap_item(&value, depth + 1, symbol_mode);
        let _ = neovm_text::emacs_core::chartable::builtin_set_char_table_range_with_style(
            &[copied, range, copied_value],
            None,
            symbol_mode,
        );
    }

    copied
}

/// GNU's initial `meta-prefix-char` (ESC), used when no obarray is available to
/// read the variable from -- a purely structural walk still has to know which
/// event metizes the one after it.
const KEY_META_PREFIX_CHAR_DEFAULT: i64 = 27;

/// Collect all accessible sub-keymaps with their key sequences, mirroring GNU
/// `Faccessible_keymaps` / `accessible_keymaps_1` (keymap.c).
///
/// Breadth-first over a growing queue of `(sequence, map)` pairs: each queued map
/// is scanned with GNU `map_keymap` semantics (embedded submaps and the parent
/// chain share the map's own sequence) and every binding that names a keymap is
/// enqueued. Three GNU rules this walk must not drop:
///
/// * A binding is a prefix iff `get_keymap (get_keyelt (cmd, 0), 0, 0)` yields a
///   keymap, so a SYMBOL whose function cell is a keymap counts. That is what
///   `define-prefix-command` builds and how the global map stores every one of
///   its own prefixes -- `C-x` as `Control-X-prefix`, `C-c` as
///   `mode-specific-command-prefix`, `ESC` as `ESC-prefix`. Testing the raw
///   binding for keymap-ness instead made the entire global keymap tree
///   invisible, which is what emptied `describe-bindings`' global section.
/// * When the sequence so far ends in `meta-prefix-char`, a character key
///   REPLACES that ESC and gains the meta bit instead of extending the sequence,
///   so `ESC s` is reported as `[M-s]`. The metized entry keeps its parent's
///   length, so GNU splices it in directly after the map being scanned rather
///   than appending it, and successive metized finds land in reverse discovery
///   order.
/// * A map already reached by a sequence that is a prefix of the current one is
///   a cycle and is not re-enqueued; reaching it by an unrelated sequence is a
///   legitimate second listing.
///
/// `prefix` restricts the walk the way GNU's PREFIX argument does -- the walk
/// STARTS at the map that sequence reaches, rather than enumerating everything
/// and filtering, because the metization rule makes those two differ: GNU
/// deliberately does not metize the key after a PREFIX that itself ends in ESC.
/// An empty `prefix` walks from KEYMAP itself. Yields nothing when PREFIX reaches
/// no keymap, as GNU returns nil.
pub fn list_keymap_accessible(
    keymap: Value,
    prefix: &[Value],
    env: Option<KeymapLookupEnv<'_>>,
    out: &mut Vec<Value>,
    symbol_mode: SymbolMode,
) -> Result<(), Flow> {
    let meta_prefix_char = env
        .and_then(|e| KeymapBufferVariable::MetaPrefixChar.value_in_buffer(e.vars, e.buffer))
        .and_then(|v| v.as_fixnum())
        .unwrap_or(KEY_META_PREFIX_CHAR_DEFAULT);
    let obarray = env.map(|e| e.vars);

    let start = if prefix.is_empty() {
        KeymapResolution::Loaded(keymap)
    } else {
        let reached = match obarray {
            Some(vars) => lookup_key_in_obarray(vars.obarray(), &keymap, prefix, true, symbol_mode),
            None => Value::NIL,
        };
        // GNU keeps an autoload symbol the prefix reaches: "If the keymap is
        // autoloaded `tem' is not a cons-cell, but we still want to return it."
        match resolve_keymap_or_autoload(reached, obarray.map(|vars| vars.obarray()), symbol_mode) {
            Some(resolution) => resolution,
            None => return Ok(()),
        }
    };

    let prefixlen = prefix.len();
    let mut maps: Vec<(Vec<Value>, KeymapResolution)> = vec![(prefix.to_vec(), start)];
    let mut i = 0;
    while i < maps.len() {
        let thisseq = maps[i].0.clone();
        // GNU scans only loaded maps: "Since we can't run lisp code, we can't
        // scan autoloaded maps." (`if (CONSP (thismap))`).  An unloaded
        // autoload symbol stays LISTED but contributes no descent.
        let KeymapResolution::Loaded(thismap) = maps[i].1 else {
            i += 1;
            continue;
        };
        // GNU's insertion point for a metized find: directly after the map being
        // scanned, so the new same-length sequence stays in breadth order.
        let splice_at = i + 1;
        i += 1;

        // "Does the current sequence end in the meta-prefix-char?", minus the
        // last character of PREFIX itself, which GNU refuses to metize.
        let seq_ends_in_meta_prefix = thisseq.len() > prefixlen
            && thisseq.last().and_then(|event| event.as_fixnum()) == Some(meta_prefix_char);

        let mut found: Vec<(Vec<Value>, KeymapResolution, bool)> = Vec::new();
        try_list_keymap_for_each_binding_recursive(
            &thismap,
            obarray.map(|vars| vars.obarray()),
            |key, def| {
                let Some(submap) = resolve_keymap_or_autoload(
                    get_keyelt(def, symbol_mode),
                    obarray.map(|vars| vars.obarray()),
                    symbol_mode,
                ) else {
                    return;
                };
                let mut newseq = thisseq.clone();
                let metized = match (seq_ends_in_meta_prefix, key.as_fixnum()) {
                    (true, Some(code)) => {
                        *newseq
                            .last_mut()
                            .expect("non-empty by seq_ends_in_meta_prefix") =
                            Value::fixnum(code | KEY_CHAR_META);
                        true
                    }
                    _ => {
                        newseq.push(key);
                        false
                    }
                };
                found.push((newseq, submap, metized));
            },
            symbol_mode,
        )?;

        for (newseq, submap, metized) in found {
            let is_cycle = maps.iter().any(|(seen_seq, seen_map)| {
                // GNU's cycle test is Frassq, i.e. EQ on the reached map --
                // which may be a cons OR an autoload symbol.
                eq_value_swp(
                    &seen_map.as_value(),
                    &submap.as_value(),
                    symbol_mode == SymbolMode::Positioned,
                ) && seen_seq.len() <= thisseq.len()
                    && seen_seq
                        .iter()
                        .zip(thisseq.iter())
                        .all(|(a, b)| eq_value_swp(a, b, symbol_mode == SymbolMode::Positioned))
            });
            if is_cycle {
                continue;
            }
            if metized {
                maps.insert(splice_at, (newseq, submap));
            } else {
                maps.push((newseq, submap));
            }
        }
    }

    for (sequence, map) in &maps {
        out.push(Value::cons(Value::vector(sequence.clone()), map.as_value()));
    }
    Ok(())
}

/// Extension trait over the eval-owned [`MenuButtonKind`], kept next to the
/// type so display and layout-engine callers can name it without going
/// through the command keymap module (stage-5 display facade inversion).
#[doc(hidden)]
pub trait MenuButtonKindExt: Sized {
    fn keyword(self) -> &'static str;

    fn from_keyword(name: &str) -> Option<Self>;

    fn from_value(value: Value, symbol_mode: SymbolMode) -> Option<Self>;
}

impl MenuButtonKindExt for MenuButtonKind {
    fn keyword(self) -> &'static str {
        self.into()
    }

    fn from_keyword(name: &str) -> Option<Self> {
        name.strip_prefix(':')?.parse().ok()
    }

    fn from_value(value: Value, symbol_mode: SymbolMode) -> Option<Self> {
        let id = value.as_symbol_id(symbol_mode)?;
        let keyword = Self::from_keyword(resolve_sym(id))?;
        (id == intern(keyword.keyword())).then_some(keyword)
    }
}
