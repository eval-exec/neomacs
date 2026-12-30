//! Interactive command registry, specs and planning data (stage-4 W1/E4).
//!
//! The registry/spec substrate is evaluator data: GNU keeps the interactive
//! forms in function cells and evaluates them at `call-interactively`. Moved
//! out of the core interactive command module so the evaluator can own it;
//! the argument-acquisition entry bodies stay in core (they bind minibuffer
//! and reader behaviour) and reach this module downward.

use super::keymap_lookup::{KeymapMutationEpoch, keymap_mutation_epoch};
use super::*;
use crate::emacs_core::bytecode::value_api::TaggedValueBytecodeExt;
#[cfg(any(test, feature = "test-support"))]
use neovm_value::emacs_char::to_utf8_lossy;
use neovm_value::tagged::value::SymbolMode;
use std::collections::HashMap;

/// GNU's predeclared `Qinteractive_form` identity.
///
/// Both the `interactive-form` property key and the function designator are
/// the same canonical symbol. Keeping that fact behind a zero-sized type
/// prevents hot command classification from falling back to string interning,
/// while `id` versus `value` makes the required representation explicit at
/// each call site.
pub struct InteractiveFormSymbol;

impl InteractiveFormSymbol {
    #[inline(always)]
    #[doc(hidden)]
    pub fn id() -> SymId {
        static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
        if let Some(id) = SYMBOL.get() {
            *id
        } else {
            *SYMBOL.get_or_init(|| intern("interactive-form"))
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn value() -> Value {
        Value::from_sym_id(Self::id())
    }
}

/// Interactive argument specification for a command.
#[derive(Clone, Debug)]
pub struct InteractiveSpec {
    /// GNU-style SPEC payload from `(interactive SPEC)`.
    pub spec: Value,
}

impl InteractiveSpec {
    /// Create a new interactive spec from a code string.
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            spec: Value::string(code.into()),
        }
    }

    /// Create a spec directly from a Lisp value.
    pub fn from_value(spec: Value) -> Self {
        Self { spec }
    }

    /// Create a spec with no arguments (plain interactive command).
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn no_args() -> Self {
        Self { spec: Value::NIL }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn string_code_runtime_owned(&self) -> Option<String> {
        match self.spec.kind() {
            ValueKind::Nil => Some(String::new()),
            ValueKind::String => self
                .spec
                .as_lisp_string()
                .map(|ls| to_utf8_lossy(ls.as_bytes())),
            _ => None,
        }
    }
}

/// Static interactive metadata attached to a registered Rust subr.
///
/// GNU stores this beside arity and the function pointer in `Lisp_Subr`.
/// Representing control strings and Lisp forms as distinct states prevents
/// command validation from drifting away from argument preparation.
///
/// There is deliberately no "no arguments" variant: a GNU `DEFUN`'s intspec is
/// a string or a Lisp form and never nil, so `(interactive-form 'recursive-edit)`
/// is `(interactive "")`, not `(interactive nil)`.  The variant that used to be
/// here existed for `ignore` alone, which is `lisp/subr.el:501` and not a subr
/// at all (DIVERGENCES.md 152).
#[derive(Clone, Copy, Debug)]
pub enum BuiltinInteractiveSpec {
    String(&'static str),
    Form(fn() -> Value),
}

/// Production `forward-char` interactive metadata, shared with the unit runtime.
/// Moved from the canonical core subr declaration; GNU `cmds.c` declares "^p".
pub const FORWARD_CHAR_INTERACTIVE_SPEC: BuiltinInteractiveSpec =
    BuiltinInteractiveSpec::String("^p");

/// Production `widen` interactive metadata, shared with the unit runtime.
/// Moved from the canonical core subr declaration; GNU `editfns.c` declares "".
pub const WIDEN_INTERACTIVE_SPEC: BuiltinInteractiveSpec = BuiltinInteractiveSpec::String("");

impl BuiltinInteractiveSpec {
    #[doc(hidden)]
    pub fn into_spec_value(self) -> Value {
        match self {
            Self::String(code) => Value::string(code),
            Self::Form(build) => build(),
        }
    }

    #[doc(hidden)]
    pub fn into_interactive_form(self) -> Value {
        interactive_form_from_spec_value(self.into_spec_value())
    }
}

/// Packs the 63-bit keymap mutation epoch and the cached
/// `has_unloaded_autoload_member` flag into one `u64` word so
/// `WhereIsReverseIndex` preserves `Context`'s pinned release layout.
#[derive(Clone, Copy, PartialEq, Eq)]
struct WhereIsIndexEpoch(u64);

impl WhereIsIndexEpoch {
    const AUTOLOAD_FLAG_BIT: u64 = 1u64 << 63;
    const EPOCH_MASK: u64 = !Self::AUTOLOAD_FLAG_BIT;

    fn new(epoch: KeymapMutationEpoch, has_unloaded_autoload_member: bool) -> Self {
        let bits = epoch.raw() & Self::EPOCH_MASK;
        Self(if has_unloaded_autoload_member {
            bits | Self::AUTOLOAD_FLAG_BIT
        } else {
            bits
        })
    }

    fn matches_epoch(self, epoch: KeymapMutationEpoch) -> bool {
        (self.0 & Self::EPOCH_MASK) == (epoch.raw() & Self::EPOCH_MASK)
    }

    fn has_unloaded_autoload_member(self) -> bool {
        (self.0 & Self::AUTOLOAD_FLAG_BIT) != 0
    }
}

/// The keymap state from which a reverse index was derived.
///
/// GNU compares the active keymap list with `equal` and separately flushes its
/// cache at keymap mutation chokepoints. Storing the active keymaps, mutation
/// epoch, and effective `meta-prefix-char` makes stale reuse unrepresentable
/// through this interface while keeping `WhereIsKeymapState` at 32 bytes
/// (matching `Context`'s pinned release layout).
pub struct WhereIsKeymapState {
    epoch_and_flags: WhereIsIndexEpoch,
    /// Immediate fixnum or `Value::NIL` (never a heap object).
    meta_prefix_char: Value,
    keymaps: Box<[Value]>,
}

impl WhereIsKeymapState {
    pub fn new(
        keymaps: &[Value],
        epoch: KeymapMutationEpoch,
        has_unloaded_autoload_member: bool,
        meta_prefix_char: Option<i64>,
    ) -> Self {
        Self {
            epoch_and_flags: WhereIsIndexEpoch::new(epoch, has_unloaded_autoload_member),
            meta_prefix_char: meta_prefix_char.map_or(Value::NIL, Value::fixnum),
            keymaps: keymaps.to_vec().into_boxed_slice(),
        }
    }

    #[doc(hidden)]
    pub fn matches(&self, keymaps: &[Value], meta_prefix_char: Option<i64>) -> bool {
        self.epoch_and_flags.matches_epoch(keymap_mutation_epoch())
            && self.meta_prefix_char == meta_prefix_char.map_or(Value::NIL, Value::fixnum)
            && self.keymaps.as_ref() == keymaps
    }
}

/// The key sequences of every definition: GNU `where_is_cache`, a hash table
/// with the test `eql` (src/keymap.c:2514).
///
/// Unlike the search without the cache, it does not find a list that is only
/// `equal` to the definition.
#[derive(Default)]
pub struct WhereIsSequences {
    entries: HashMap<HashKey, WhereIsEntry>,
}

struct WhereIsEntry {
    /// The key names this object by its address, so it must stay alive.
    definition: Value,
    sequences: Vec<Vec<Value>>,
}

impl WhereIsSequences {
    pub fn record(&mut self, definition: Value, sequence: Vec<Value>) {
        let entry = self
            .entries
            .entry(definition.to_hash_key(&HashTableTest::Eql))
            .or_insert_with(|| WhereIsEntry {
                definition,
                sequences: Vec::new(),
            });
        if !entry.sequences.contains(&sequence) {
            entry.sequences.push(sequence);
        }
    }

    fn get(&self, definition: Value) -> &[Vec<Value>] {
        self.entries
            .get(&definition.to_hash_key(&HashTableTest::Eql))
            .map_or(&[], |entry| &entry.sequences)
    }
}

/// Reverse lookup for every definition reachable from one active keymap set.
///
/// This is deliberately a complete index rather than a per-command memo: an
/// empty M-x affixation asks about thousands of distinct commands exactly
/// once, so per-command caching would leave its first invocation quadratic.
pub struct WhereIsReverseIndex {
    state: WhereIsKeymapState,
    sequences_by_definition: WhereIsSequences,
    remapping_by_command: HashMap<SymId, Value>,
    /// The heap objects this index keeps alive, collected once at build time.
    ///
    /// The index is a complete reverse map of every accessible binding, so
    /// enumerating its roots means walking every key sequence of every
    /// definition -- tens of thousands of events, nearly all of which are
    /// integers and so not roots at all.  Root seeding runs twice per
    /// collection cycle, and this index is replaced wholesale rather than
    /// mutated, so the answer is the same every time it is asked.  Computing
    /// it with the index turns that repeated scan into a walk of the few
    /// values that are actually roots.
    traced_roots: Vec<Value>,
}

impl WhereIsReverseIndex {
    /// Rebuild an index from its scanned parts (core's where-is builder).
    pub fn from_parts(
        state: WhereIsKeymapState,
        sequences_by_definition: WhereIsSequences,
        remapping_by_command: HashMap<SymId, Value>,
    ) -> Self {
        let traced_roots =
            Self::collect_traced_roots(&state, &sequences_by_definition, &remapping_by_command);
        Self {
            state,
            sequences_by_definition,
            remapping_by_command,
            traced_roots,
        }
    }

    pub fn has_unloaded_autoload_member(&self) -> bool {
        self.state.epoch_and_flags.has_unloaded_autoload_member()
    }

    #[doc(hidden)]
    pub fn sequences_for(&self, definition: Value) -> Vec<Vec<Value>> {
        self.sequences_by_definition.get(definition).to_vec()
    }

    pub fn remapping_for(&self, command: SymId) -> Option<Value> {
        self.remapping_by_command.get(&command).copied()
    }

    /// Every heap object reachable from the index, in one pass over it.
    ///
    /// Kept beside `trace_roots_with` so the two cannot drift: this is the
    /// definition of the index's root set, and the collector reads the vector
    /// this produces.
    pub(crate) fn collect_traced_roots(
        state: &WhereIsKeymapState,
        sequences_by_definition: &WhereIsSequences,
        remapping_by_command: &HashMap<SymId, Value>,
    ) -> Vec<Value> {
        let mut roots = Vec::new();
        roots.extend(state.keymaps.iter().copied());
        for entry in sequences_by_definition.entries.values() {
            let definition = entry.definition;
            if definition.is_heap_object()
                || definition
                    .as_bare_symbol_id()
                    .is_some_and(|symbol| !neovm_value::intern::is_canonical_id(symbol))
            {
                roots.push(definition);
            }
            for event in entry.sequences.iter().flatten() {
                if event.is_heap_object()
                    || (event.is_bare_symbol() && !event.is_nil() && !event.is_t())
                {
                    roots.push(*event);
                }
            }
        }
        for (&sym, remapping) in remapping_by_command {
            roots.push(Value::from_sym_id(sym));
            if remapping.is_heap_object()
                || (remapping.is_bare_symbol() && !remapping.is_nil() && !remapping.is_t())
            {
                roots.push(*remapping);
            }
        }
        roots.shrink_to_fit();
        roots
    }

    #[doc(hidden)]
    pub fn trace_roots_with(&self, visit: &mut (impl FnMut(Value) + ?Sized)) {
        for root in &self.traced_roots {
            visit(*root);
        }
    }
}

/// Registry for interactive command specifications.
///
/// Tracks which function symbols are interactive (i.e., can be called via
/// `M-x` or key bindings) and their argument specs.
pub struct InteractiveRegistry {
    specs: HashMap<SymId, InteractiveSpec>,
    heap_specs: HashMap<SymId, Value>,
    /// Stack tracking whether the current function was called interactively.
    interactive_call_stack: Vec<bool>,
    /// GNU-shaped lazy reverse-keymap index used by menu-free
    /// `where-is-internal` lookups.
    where_is_reverse_index: Option<WhereIsReverseIndex>,
    /// Number of complete reverse-keymap scans performed by
    /// `where-is-internal` in this evaluator.
    ///
    /// Test-only instrumentation makes the performance contract observable
    /// without depending on wall-clock timing.
    #[cfg(any(test, feature = "test-support"))]
    where_is_reverse_index_build_count: usize,
    /// Number of command-remapping queries answered by the reverse index.
    #[cfg(any(test, feature = "test-support"))]
    where_is_reverse_index_remapping_lookup_count: usize,
    /// Number of spine-walking command-remapping probes performed by
    /// `where-is-internal` (cold miss or cached `has_unloaded_autoload_member`).
    #[cfg(any(test, feature = "test-support"))]
    where_is_remap_probe_count: usize,
}

impl InteractiveRegistry {
    pub fn new() -> Self {
        Self {
            specs: HashMap::new(),
            heap_specs: HashMap::new(),
            interactive_call_stack: Vec::new(),
            where_is_reverse_index: None,
            #[cfg(any(test, feature = "test-support"))]
            where_is_reverse_index_build_count: 0,
            #[cfg(any(test, feature = "test-support"))]
            where_is_reverse_index_remapping_lookup_count: 0,
            #[cfg(any(test, feature = "test-support"))]
            where_is_remap_probe_count: 0,
        }
    }

    /// Register a function symbol as interactive with the given spec.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn register_interactive(&mut self, symbol: SymId, spec: InteractiveSpec) {
        if spec.spec.is_heap_object()
            || (spec.spec.is_bare_symbol() && !spec.spec.is_nil() && !spec.spec.is_t())
            || neovm_value::intern::is_collectable_id(symbol)
        {
            self.heap_specs.insert(symbol, spec.spec);
        } else {
            // A re-registration can replace a heap spec with a non-heap one.
            self.heap_specs.remove(&symbol);
        }
        self.specs.insert(symbol, spec);
    }

    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn unregister_interactive(&mut self, symbol: SymId) {
        self.heap_specs.remove(&symbol);
        self.specs.remove(&symbol);
    }

    /// Check if a function symbol is registered as interactive.
    pub fn is_interactive(&self, symbol: SymId) -> bool {
        self.specs.contains_key(&symbol)
    }

    /// Get the interactive spec for a function symbol, if registered.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn get_spec(&self, symbol: SymId) -> Option<&InteractiveSpec> {
        self.specs.get(&symbol)
    }

    /// Push an interactive call frame.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn push_interactive_call(&mut self, is_interactive: bool) {
        self.interactive_call_stack.push(is_interactive);
    }

    /// Pop an interactive call frame.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn pop_interactive_call(&mut self) {
        self.interactive_call_stack.pop();
    }

    /// Check if the current function was called interactively.
    pub fn is_called_interactively(&self) -> bool {
        self.interactive_call_stack.last().copied().unwrap_or(false)
    }

    // pdump accessors
    #[doc(hidden)]
    pub fn dump_specs(&self) -> &HashMap<SymId, InteractiveSpec> {
        &self.specs
    }

    /// Borrowed heap-root subset of the spec map (peer #1005 field
    /// remediation): the field is `pub(crate)` in every arm and this is the
    /// read surface for the moved interactive-registry oracle.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(any(test, feature = "test-support"), visibility::make(pub))]
    pub(crate) fn heap_specs_for_test(&self) -> &HashMap<SymId, Value> {
        &self.heap_specs
    }
    #[doc(hidden)]
    pub fn from_dump(specs: HashMap<SymId, InteractiveSpec>) -> Self {
        let heap_specs = specs
            .iter()
            .filter(|(symbol, spec)| {
                spec.spec.is_heap_object()
                    || (spec.spec.is_bare_symbol() && !spec.spec.is_nil() && !spec.spec.is_t())
                    || neovm_value::intern::is_collectable_id(**symbol)
            })
            .map(|(symbol, spec)| (*symbol, spec.spec))
            .collect();
        Self {
            specs,
            heap_specs,
            interactive_call_stack: Vec::new(),
            where_is_reverse_index: None,
            #[cfg(any(test, feature = "test-support"))]
            where_is_reverse_index_build_count: 0,
            #[cfg(any(test, feature = "test-support"))]
            where_is_reverse_index_remapping_lookup_count: 0,
            #[cfg(any(test, feature = "test-support"))]
            where_is_remap_probe_count: 0,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub(crate) fn note_where_is_reverse_index_build(&mut self) {
        self.where_is_reverse_index_build_count += 1;
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn where_is_reverse_index_build_count(&self) -> usize {
        self.where_is_reverse_index_build_count
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn where_is_reverse_index_remapping_lookup_count(&self) -> usize {
        self.where_is_reverse_index_remapping_lookup_count
    }

    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn where_is_remap_probe_count(&self) -> usize {
        self.where_is_remap_probe_count
    }

    pub fn cached_where_is_sequences(
        &self,
        keymaps: &[Value],
        meta_prefix_char: Option<i64>,
        definition: Value,
    ) -> Option<Vec<Vec<Value>>> {
        self.cached_where_is_reverse_index(keymaps, meta_prefix_char)
            .map(|index| index.sequences_for(definition))
    }

    pub fn cached_where_is_reverse_index(
        &self,
        keymaps: &[Value],
        meta_prefix_char: Option<i64>,
    ) -> Option<&WhereIsReverseIndex> {
        self.where_is_reverse_index
            .as_ref()
            .filter(|index| index.state.matches(keymaps, meta_prefix_char))
    }

    pub fn install_where_is_reverse_index(&mut self, index: WhereIsReverseIndex) {
        self.where_is_reverse_index = Some(index);
        #[cfg(any(test, feature = "test-support"))]
        self.note_where_is_reverse_index_build();
    }

    pub fn clear_where_is_reverse_index(&mut self) {
        self.where_is_reverse_index = None;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn note_where_is_reverse_index_remapping_lookup(&mut self) {
        self.where_is_reverse_index_remapping_lookup_count += 1;
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn note_where_is_remap_probe(&mut self) {
        self.where_is_remap_probe_count += 1;
    }

    #[doc(hidden)]
    pub fn trace_roots_with(&self, visit: &mut (impl FnMut(Value) + ?Sized)) {
        // Every collectable (uninterned) symbol key in `specs` is mirrored in
        // `heap_specs` by `register_interactive` / `from_dump`, so permanent
        // canonical keys in `specs` (~2,300 entries) need no per-GC walk.
        for (&sym, spec) in &self.heap_specs {
            if !neovm_value::intern::is_canonical_id(sym) {
                visit(Value::from_sym_id(sym));
            }
            visit(*spec);
        }
        if let Some(index) = &self.where_is_reverse_index {
            index.trace_roots_with(visit);
        }
    }
}

impl Default for InteractiveRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub fn interactive_form_from_spec_value(spec: Value) -> Value {
    Value::list(vec![
        Value::symbol(neovm_value::intern::WellKnown::Interactive),
        spec,
    ])
}

pub fn registry_interactive_form(registry: &InteractiveRegistry, symbol: SymId) -> Option<Value> {
    registry
        .get_spec(symbol)
        .map(|spec| interactive_form_from_spec_value(spec.spec))
}

pub fn registered_builtin_interactive_spec(symbol: SymId) -> Option<BuiltinInteractiveSpec> {
    super::lookup_global_subr_entry(symbol).and_then(|entry| entry.interactive_spec)
}

pub fn registered_builtin_interactive_form(symbol: SymId) -> Option<Value> {
    registered_builtin_interactive_spec(symbol).map(BuiltinInteractiveSpec::into_interactive_form)
}

pub fn sync_interactive_registry_for_symbol_definition(
    interactive: &mut InteractiveRegistry,
    symbol: SymId,
    definition: Value,
    symbol_mode: SymbolMode,
) {
    // The mutable registry owns Lisp definitions whose command identity is not
    // part of their function object (notably interactive autoloads). Rust
    // subrs keep their immutable command contract in `SubrEntry`; copying it
    // here would create a second source of truth and unnecessarily serialize
    // heap-backed interactive forms into pdump images.
    let replacement = if value_is_interactive_autoload(&definition, symbol_mode) {
        Some(InteractiveSpec::no_args())
    } else {
        None
    };

    if let Some(spec) = replacement {
        interactive.register_interactive(symbol, spec);
    } else {
        interactive.unregister_interactive(symbol);
    }
}

pub fn value_list_to_vec(list: &Value) -> Option<Vec<Value>> {
    let mut values = Vec::new();
    let mut cursor = *list;
    loop {
        match cursor.kind() {
            ValueKind::Nil => return Some(values),
            ValueKind::Cons => {
                let pair_car = cursor.cons_car();
                let pair_cdr = cursor.cons_cdr();
                values.push(pair_car);
                cursor = pair_cdr;
            }
            _ => return None,
        }
    }
}

pub fn value_is_interactive_autoload(value: &Value, symbol_mode: SymbolMode) -> bool {
    if !crate::emacs_core::autoload::is_autoload_value(value, symbol_mode) {
        return false;
    }
    let Some(items) = value_list_to_vec(value) else {
        return false;
    };
    items.get(3).is_some_and(|v| !v.is_nil())
}

// Command classification reads metadata; reader/invocation bodies stay in core.

/// GNU's predeclared `Qcommandp` identity.
///
/// Completion compares its predicate with this exact symbol before consulting
/// the symbol's function cell.  Exposing the identity through a zero-sized
/// type keeps that primitive dispatch distinct from an arbitrary callable
/// whose printed name happens to be `commandp`.
pub struct CommandpSymbol;

impl CommandpSymbol {
    #[inline(always)]
    pub fn id() -> SymId {
        static SYMBOL: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
        if let Some(id) = SYMBOL.get() {
            *id
        } else {
            *SYMBOL.get_or_init(|| intern("commandp"))
        }
    }
}

/// `(commandp FUNCTION &optional FOR-CALL-INTERACTIVELY)`
/// Return non-nil if FUNCTION is a command (i.e., can be called interactively).
///
/// Matches GNU Emacs eval.c:Fcommandp. Resolves a symbol designator once, then
/// classifies whether GNU returns immediately, checks the original symbol
/// chain's property, or performs generic interactive-form dispatch.
pub fn builtin_commandp_interactive(eval: &mut Context, args: &[Value]) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    expect_min_args("commandp", args, 1)?;
    expect_max_args("commandp", args, 2)?;
    let for_call_interactively = args.get(1).is_some_and(|value| !value.is_nil());

    let classification = classify_command_designator_in_state(
        &eval.obarray(),
        &args[0],
        for_call_interactively,
        symbol_mode,
    );
    let fallback = match classification {
        CommandpClassification::Interactive => return Ok(Value::T),
        CommandpClassification::Reject => return Ok(Value::NIL),
        CommandpClassification::CheckInteractiveFormProperty(fallback) => fallback,
    };

    // GNU Emacs eval.c:Fcommandp checks `interactive-form' properties after
    // ordinary checks fail for a callable object. The property is not accepted
    // as making a function interactive; it is a hard error. Invalid scalars,
    // rejected keyboard macros, and non-lambda lists return before this walk.
    let mut fun = args[0];
    while let Some(symbol) = fun.as_symbol_id(symbol_mode) {
        if eval
            .obarray()
            .get_property_id(symbol, InteractiveFormSymbol::id())
            .is_some_and(|value| !value.is_nil())
        {
            // GNU's C `error` path formats this literal through `doprnt`, so
            // its apostrophe follows the effective `text-quoting-style`.
            // Constructing a Rust string directly would permanently bake in
            // the straight-quote spelling and bypass that typed policy.
            return Err(eval.signal_c_error("Found an 'interactive-form' property!"));
        }
        let Some(next) = crate::emacs_core::builtins::symbols::symbol_function_cell_in_obarray(
            &eval.obarray(),
            symbol,
        ) else {
            return Ok(Value::NIL);
        };
        fun = next;
    }

    // GNU only calls `interactive-form' here for the generic-function path
    // selected while classifying an invalid closure doc slot.
    if let InteractiveFormFallback::GenericDispatch(resolved_function) = fallback {
        let iform = eval.apply(InteractiveFormSymbol::value(), vec![resolved_function])?;
        if !iform.is_nil() {
            return Ok(Value::T);
        }
    }

    Ok(Value::NIL)
}

fn unquote_command_modes_value(value: Value, symbol_mode: SymbolMode) -> Value {
    let Some(items) = value_list_to_vec(&value) else {
        return value;
    };
    if items.len() == 2 && items[0].as_symbol_id(symbol_mode) == Some(intern("quote")) {
        items[1]
    } else {
        value
    }
}

fn command_modes_from_stored_interactive_spec(spec: Value, symbol_mode: SymbolMode) -> Value {
    let Some(items) = spec.as_vector_data() else {
        return Value::NIL;
    };
    items
        .get(1)
        .map(|value| unquote_command_modes_value(value, symbol_mode))
        .unwrap_or(Value::NIL)
}

fn command_modes_from_quoted_interactive_form(
    form: &Value,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    if !form.is_cons() {
        return Ok(None);
    };
    let pair_car = form.cons_car();
    let pair_cdr = form.cons_cdr();
    if pair_car.as_symbol_id(symbol_mode) != Some(intern("interactive")) {
        return Ok(None);
    }

    match pair_cdr.kind() {
        ValueKind::Nil => Ok(Some(Value::NIL)),
        ValueKind::Cons => {
            let _arg_pair_car = pair_cdr.cons_car();
            let arg_pair_cdr = pair_cdr.cons_cdr();
            Ok(Some(arg_pair_cdr))
        }
        _tail => Err(signal(
            LispCondition::WrongTypeArgument,
            vec![Value::symbol("listp"), pair_cdr],
        )),
    }
}

fn command_modes_from_quoted_lambda(
    value: &Value,
    symbol_mode: SymbolMode,
) -> Result<Option<Value>, Flow> {
    let Some(items) = value_list_to_vec(value) else {
        return Ok(None);
    };
    if items.first().and_then(|v| v.as_symbol_id(symbol_mode)) != Some(intern("lambda")) {
        return Ok(None);
    }

    let mut body_index = 2;
    if items.get(body_index).is_some_and(|v| v.is_string()) {
        body_index += 1;
    }
    while items
        .get(body_index)
        .is_some_and(|value| value_is_declare_form(value, symbol_mode))
    {
        body_index += 1;
    }

    for form in &items[body_index..] {
        if let Some(modes) = command_modes_from_quoted_interactive_form(form, symbol_mode)? {
            return Ok(Some(modes));
        }
    }

    Ok(None)
}

pub(crate) fn builtin_command_modes_impl(
    obarray: &Obarray,
    args: &[Value],
    symbol_mode: SymbolMode,
) -> EvalResult {
    expect_args("command-modes", args, 1)?;
    let command = args[0];
    let mut function = command;

    if let Some(mut current) =
        crate::emacs_core::builtins::symbols::symbol_id(&command, symbol_mode)
    {
        let Some((_, indirect_function)) =
            crate::emacs_core::builtins::symbols::resolve_indirect_symbol_by_id_in_obarray(
                obarray, current,
            )
        else {
            return Ok(Value::NIL);
        };
        if indirect_function.is_nil() {
            return Ok(Value::NIL);
        }

        loop {
            if let Some(modes) = obarray
                .get_property_id(current, intern("command-modes"))
                .filter(|value| !value.is_nil())
            {
                return Ok(modes);
            }
            let Some(next_function) =
                crate::emacs_core::builtins::symbols::symbol_function_cell_in_obarray(
                    obarray, current,
                )
            else {
                return Ok(Value::NIL);
            };
            function = next_function;
            let Some(next_symbol) =
                crate::emacs_core::builtins::symbols::symbol_id(&function, symbol_mode)
            else {
                break;
            };
            current = next_symbol;
        }
    }

    match function.kind() {
        ValueKind::Subr(_) | ValueKind::Veclike(VecLikeType::Subr) => Ok(Value::NIL),
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => {
            Ok(function
                .closure_interactive()
                .map(|spec| command_modes_from_stored_interactive_spec(spec, symbol_mode))
                .unwrap_or(Value::NIL))
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            let Some(probe) = function.bytecode_interactive_probe() else {
                return Ok(Value::NIL);
            };
            if probe.slot_count() <= 5 {
                return Ok(Value::NIL);
            };
            Ok(probe
                .interactive()
                .map(|spec| command_modes_from_stored_interactive_spec(spec, symbol_mode))
                .unwrap_or(Value::NIL))
        }
        ValueKind::Cons
            if crate::emacs_core::autoload::is_autoload_value(&function, symbol_mode) =>
        {
            let Some(items) = value_list_to_vec(&function) else {
                return Ok(Value::NIL);
            };
            Ok(match items.get(3).copied() {
                Some(v) if v.is_cons() => v,
                _ => Value::NIL,
            })
        }
        ValueKind::Cons => {
            Ok(command_modes_from_quoted_lambda(&function, symbol_mode)?.unwrap_or(Value::NIL))
        }
        _ => Ok(Value::NIL),
    }
}

pub fn builtin_command_modes_1(eval: &mut Context, command: Value) -> EvalResult {
    let symbol_mode = eval.symbol_mode();
    builtin_command_modes_impl(&eval.obarray(), &[command], symbol_mode)
}

fn is_valid_docstring_reference(value: Value) -> bool {
    value.is_fixnum()
        || value.is_string()
        || (value.is_cons() && value.cons_car().is_string() && value.cons_cdr().is_fixnum())
}

fn closure_interactive_form_fallback(value: Value) -> InteractiveFormFallback {
    let invalid_doc_slot = match value.kind() {
        ValueKind::Veclike(VecLikeType::Lambda) | ValueKind::Veclike(VecLikeType::Macro) => value
            .closure_doc_value()
            .is_some_and(|doc| !doc.is_nil() && !is_valid_docstring_reference(doc)),
        ValueKind::Veclike(VecLikeType::ByteCode) => value
            .bytecode_interactive_probe()
            .and_then(|probe| probe.doc_form())
            .is_some_and(|doc| !is_valid_docstring_reference(doc)),
        _ => false,
    };
    if invalid_doc_slot {
        InteractiveFormFallback::GenericDispatch(value)
    } else {
        InteractiveFormFallback::PropertyOnly
    }
}

fn quoted_lambda_body_values(value: &Value, symbol_mode: SymbolMode) -> Option<Vec<Value>> {
    let mut items = value_list_to_vec(value)?;
    if items.first().and_then(|v| v.as_symbol_id(symbol_mode)) != Some(intern("lambda"))
        || items.len() < 2
    {
        return None;
    }
    Some(items.split_off(2))
}

fn quoted_lambda_has_interactive_form(value: &Value, symbol_mode: SymbolMode) -> bool {
    let Some(items) = quoted_lambda_body_values(value, symbol_mode) else {
        return false;
    };
    let mut body_index = 0;
    if items.get(body_index).is_some_and(|v| v.is_string()) {
        body_index += 1;
    }
    while items
        .get(body_index)
        .is_some_and(|value| value_is_declare_form(value, symbol_mode))
    {
        body_index += 1;
    }

    items
        .get(body_index)
        .is_some_and(|value| value_is_interactive_form(value, symbol_mode))
}

/// Whether VALUE is an `(interactive ...)` form.
///
/// GNU checks `CONSP (value) && EQ (XCAR (value), Qinteractive)`; the symbol
/// identity check is spelling-independent.
fn value_is_interactive_form(value: &Value, symbol_mode: SymbolMode) -> bool {
    match value.kind() {
        ValueKind::Cons => {
            value.cons_car().as_symbol_id(symbol_mode) == Some(INTERACTIVE_SYMBOL.id())
        }
        _ => false,
    }
}

static INTERACTIVE_SYMBOL: WellKnown = WellKnown::Interactive;

fn value_is_declare_form(value: &Value, symbol_mode: SymbolMode) -> bool {
    match value.kind() {
        ValueKind::Cons => {
            let pair_car = value.cons_car();
            let _pair_cdr = value.cons_cdr();
            pair_car.as_symbol_id(symbol_mode) == Some(intern("declare"))
        }
        _ => false,
    }
}

fn resolve_function_designator_symbol_in_state(
    obarray: &Obarray,
    symbol: SymId,
) -> Option<(SymId, Value)> {
    crate::emacs_core::builtins::symbols::resolve_indirect_symbol_by_id_in_obarray(obarray, symbol)
}

fn registered_builtin_command(subr_id: SymId) -> bool {
    registered_builtin_interactive_spec(subr_id).is_some()
}

/// GNU `Fcommandp` has three semantically distinct outcomes after resolving a
/// function designator. Keeping them as variants prevents an immediate `nil`
/// result from accidentally entering the property/generic-function fallback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CommandpClassification {
    Interactive,
    Reject,
    CheckInteractiveFormProperty(InteractiveFormFallback),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InteractiveFormFallback {
    PropertyOnly,
    GenericDispatch(Value),
}

fn classify_command_object_in_state(
    value: &Value,
    for_call_interactively: bool,
    symbol_mode: SymbolMode,
) -> CommandpClassification {
    if value_is_interactive_autoload(value, symbol_mode) {
        return CommandpClassification::Interactive;
    }

    match value.kind() {
        // GNU eval.c:Fcommandp classifies closures from their observable
        // vector shape.  Slot 5 may contain nil; its presence is sufficient.
        // A short closure whose body happens to contain `(interactive)` is
        // not a command and must not trigger an O(n) body materialization.
        ValueKind::Veclike(VecLikeType::Lambda) => {
            if value.closure_interactive().is_some() {
                CommandpClassification::Interactive
            } else {
                CommandpClassification::CheckInteractiveFormProperty(
                    closure_interactive_form_fallback(*value),
                )
            }
        }
        ValueKind::Veclike(VecLikeType::Macro) => {
            CommandpClassification::CheckInteractiveFormProperty(closure_interactive_form_fallback(
                *value,
            ))
        }
        ValueKind::Veclike(VecLikeType::ByteCode) => {
            if value
                .bytecode_interactive_probe()
                .is_some_and(|probe| probe.slot_count() > 5)
            {
                CommandpClassification::Interactive
            } else {
                CommandpClassification::CheckInteractiveFormProperty(
                    closure_interactive_form_fallback(*value),
                )
            }
        }
        ValueKind::Cons if crate::emacs_core::autoload::is_autoload_value(value, symbol_mode) => {
            CommandpClassification::CheckInteractiveFormProperty(
                InteractiveFormFallback::PropertyOnly,
            )
        }
        ValueKind::Cons => {
            if quoted_lambda_has_interactive_form(value, symbol_mode) {
                CommandpClassification::Interactive
            } else {
                CommandpClassification::Reject
            }
        }
        ValueKind::Subr(id) => {
            if registered_builtin_command(id) {
                CommandpClassification::Interactive
            } else {
                CommandpClassification::CheckInteractiveFormProperty(
                    InteractiveFormFallback::PropertyOnly,
                )
            }
        }
        ValueKind::Veclike(VecLikeType::Subr) => {
            if value
                .subr_interactivity()
                .is_some_and(neovm_value::tagged::header::SubrInteractivity::is_interactive)
            {
                CommandpClassification::Interactive
            } else {
                CommandpClassification::CheckInteractiveFormProperty(
                    InteractiveFormFallback::PropertyOnly,
                )
            }
        }
        ValueKind::String | ValueKind::Veclike(VecLikeType::Vector) => {
            if for_call_interactively {
                CommandpClassification::Reject
            } else {
                CommandpClassification::Interactive
            }
        }
        _ => CommandpClassification::Reject,
    }
}

fn classify_command_designator_in_state(
    obarray: &Obarray,
    designator: &Value,
    for_call_interactively: bool,
    symbol_mode: SymbolMode,
) -> CommandpClassification {
    if let Some(symbol) = designator.as_symbol_id(symbol_mode) {
        if let Some((_resolved_symbol, resolved_value)) =
            resolve_function_designator_symbol_in_state(obarray, symbol)
        {
            if resolved_value.is_nil() {
                return CommandpClassification::Reject;
            }
            return classify_command_object_in_state(
                &resolved_value,
                for_call_interactively,
                symbol_mode,
            );
        }
        return CommandpClassification::Reject;
    }
    classify_command_object_in_state(designator, for_call_interactively, symbol_mode)
}

#[cfg(test)]
#[path = "tests/command_classification_test.rs"]
mod command_classification_tests;
