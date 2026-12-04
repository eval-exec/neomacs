//! World-registry-scoped coding name bindings and shared spec/attribute storage.
//!
//! IDs are checked, registry-local implementation details. They are neither
//! process decoder handles nor dump IDs. The parent coding module owns payload
//! tracing, codec setup and GNU's order of observable definition mutations.
//!
//! Every occupied spec has an incoming binding or stage pin; every occupied
//! attrs record has an incoming spec or stage pin. Those edges form an acyclic
//! storage graph: subsidiary symbols and Lisp alias lists do not retain spec
//! records. Removing the last incoming edge therefore reclaims records
//! immediately, while Lisp-held alias lists continue under ordinary GC roots.

use neovm_value::intern::SymId;
use neovm_value::value::Value;
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_REGISTRY_TAG: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct SpecId {
    registry: u64,
    slot: usize,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct AttrsId {
    registry: u64,
    slot: usize,
    generation: u64,
}

/// A concrete EOL cannot accidentally contain the undecided sentinel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixedEol {
    Unix,
    Dos,
    Mac,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegisteredEol {
    Fixed(FixedEol),
    /// Public subsidiary names, not captured spec IDs.
    Subsidiaries([SymId; 3]),
}

#[derive(Clone, Debug)]
pub enum AliasList {
    /// Keeps the default constructor free of Lisp heap allocation.
    Pending(Vec<SymId>),
    /// The actual list returned to Lisp; never reconstruct it after escape.
    Materialized(Value),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegistryError {
    InvalidSpec,
    InvalidAttrs,
    ReferenceCountOverflow,
    ImproperAliasList,
    CircularAliasList,
}

struct AttrsRecord<A> {
    /// One edge for each spec plus each temporary stage pin.
    incoming: usize,
    creation_order: u64,
    payload: A,
}

struct SpecRecord {
    /// One edge for each public binding plus each temporary stage pin.
    incoming: usize,
    creation_order: u64,
    attrs: AttrsId,
    eol: RegisteredEol,
    aliases: AliasList,
}

struct AttrsSlot<A> {
    generation: u64,
    record: Option<AttrsRecord<A>>,
}

struct SpecSlot {
    generation: u64,
    record: Option<SpecRecord>,
}

/// A short borrowed projection; copying an ID does not retain its record.
pub(super) struct SpecView<'a> {
    pub attrs: AttrsId,
    pub eol: RegisteredEol,
    pub aliases: &'a AliasList,
    pub creation_order: u64,
}

pub(super) struct CodingRegistry<A> {
    // This tag only rejects accidental use of another registry's private IDs.
    // It grants no heap authority and is never part of the serialized format.
    tag: u64,
    next_creation_order: u64,
    bindings: FxHashMap<SymId, SpecId>,
    specs: Vec<SpecSlot>,
    attrs: Vec<AttrsSlot<A>>,
    free_specs: Vec<usize>,
    free_attrs: Vec<usize>,
}

impl<A> Default for CodingRegistry<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A> CodingRegistry<A> {
    pub fn new() -> Self {
        let tag = NEXT_REGISTRY_TAG
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .unwrap_or_else(|_| panic!("coding registry identity space exhausted"));
        Self {
            tag,
            next_creation_order: 0,
            bindings: FxHashMap::default(),
            specs: Vec::new(),
            attrs: Vec::new(),
            free_specs: Vec::new(),
            free_attrs: Vec::new(),
        }
    }

    /// A stage holds explicit pins until drop. Publishing a binding is final:
    /// dropping the stage releases pins, without rolling back name mutations.
    pub fn stage(&mut self) -> RegistryStage<'_, A> {
        RegistryStage {
            registry: self,
            specs: Vec::new(),
            attrs: Vec::new(),
        }
    }

    pub fn binding(&self, name: SymId) -> Option<SpecId> {
        self.bindings.get(&name).copied()
    }

    pub fn spec(&self, id: SpecId) -> Option<SpecView<'_>> {
        self.spec_record(id).map(|record| SpecView {
            attrs: record.attrs,
            eol: record.eol,
            aliases: &record.aliases,
            creation_order: record.creation_order,
        })
    }

    pub fn attrs(&self, id: AttrsId) -> Option<&A> {
        self.attrs_record(id).map(|record| &record.payload)
    }

    pub fn attrs_mut(&mut self, id: AttrsId) -> Option<&mut A> {
        self.attrs_record_mut(id).map(|record| &mut record.payload)
    }

    pub fn attrs_creation_order(&self, id: AttrsId) -> Option<u64> {
        self.attrs_record(id).map(|record| record.creation_order)
    }

    pub fn set_eol(&mut self, id: SpecId, eol: RegisteredEol) -> Result<(), RegistryError> {
        self.spec_record_mut(id)
            .ok_or(RegistryError::InvalidSpec)?
            .eol = eol;
        Ok(())
    }

    /// Add the incoming edge before removing the old one. Replacing an edge
    /// with itself must never transiently reclaim its target.
    pub fn bind(&mut self, name: SymId, target: SpecId) -> Result<(), RegistryError> {
        if self.spec_record(target).is_none() {
            return Err(RegistryError::InvalidSpec);
        }
        if self.binding(name) == Some(target) {
            return Ok(());
        }
        self.retain_spec(target)?;
        if let Some(previous) = self.bindings.insert(name, target) {
            self.release_spec(previous);
        }
        Ok(())
    }

    pub fn remove_binding(&mut self, name: SymId) -> bool {
        if let Some(previous) = self.bindings.remove(&name) {
            self.release_spec(previous);
            true
        } else {
            false
        }
    }

    pub fn iter_bindings(&self) -> impl Iterator<Item = (SymId, SpecId)> + '_ {
        self.bindings.iter().map(|(&name, &spec)| (name, spec))
    }

    /// Includes unpublished records retained by construction/load stages.
    /// Physical slot order is not creation order after reclamation; dump
    /// projection should order by the explicit creation_order instead.
    pub fn iter_specs(&self) -> impl Iterator<Item = (SpecId, SpecView<'_>)> + '_ {
        self.specs.iter().enumerate().filter_map(|(slot, entry)| {
            let record = entry.record.as_ref()?;
            Some((
                SpecId {
                    registry: self.tag,
                    slot,
                    generation: entry.generation,
                },
                SpecView {
                    attrs: record.attrs,
                    eol: record.eol,
                    aliases: &record.aliases,
                    creation_order: record.creation_order,
                },
            ))
        })
    }

    pub fn iter_attrs(&self) -> impl Iterator<Item = (AttrsId, &A)> + '_ {
        self.attrs.iter().enumerate().filter_map(|(slot, entry)| {
            Some((
                AttrsId {
                    registry: self.tag,
                    slot,
                    generation: entry.generation,
                },
                &entry.record.as_ref()?.payload,
            ))
        })
    }

    /// The parent additionally traces each payload from iter_attrs. All
    /// occupied records participate, including not-yet-published stage roots.
    pub fn trace_symbol_and_alias_roots(&self, visit: &mut dyn FnMut(Value)) {
        for &name in self.bindings.keys() {
            visit(Value::symbol(name));
        }
        for (_, spec) in self.iter_specs() {
            if let RegisteredEol::Subsidiaries(names) = spec.eol {
                for name in names {
                    visit(Value::symbol(name));
                }
            }
            match spec.aliases {
                AliasList::Pending(names) => {
                    for &name in names {
                        visit(Value::symbol(name));
                    }
                }
                AliasList::Materialized(list) => visit(*list),
            }
        }
    }

    /// Allocate outside the inspection borrow, then install with a short
    /// mutation. Value::list only allocates conses; it cannot collect, park or
    /// invoke Lisp. This does not authorize carrying the returned Value over
    /// any other callback/owner transition without the parent's root carrier.
    pub fn materialize_aliases(&mut self, id: SpecId) -> Result<Value, RegistryError> {
        let values = match &self
            .spec_record(id)
            .ok_or(RegistryError::InvalidSpec)?
            .aliases
        {
            AliasList::Materialized(list) => return Ok(*list),
            AliasList::Pending(names) => names.iter().copied().map(Value::symbol).collect(),
        };
        let list = Value::list(values);
        self.spec_record_mut(id)
            .ok_or(RegistryError::InvalidSpec)?
            .aliases = AliasList::Materialized(list);
        Ok(list)
    }

    /// Append without deduplication; binding publication is a separate step so
    /// callers can preserve GNU's recursive subsidiary mutation order.
    /// The live proper list is traversed afresh: Lisp can change its cdrs.
    /// Rejection of improper/cyclic lists is an internal guard, not a claim
    /// about GNU's recoverable error semantics for malformed alias metadata.
    pub fn append_alias(&mut self, id: SpecId, name: SymId) -> Result<(), RegistryError> {
        let head = match &mut self
            .spec_record_mut(id)
            .ok_or(RegistryError::InvalidSpec)?
            .aliases
        {
            AliasList::Pending(names) => {
                names.push(name);
                return Ok(());
            }
            AliasList::Materialized(list) => *list,
        };
        let tail = proper_list_tail(head)?;
        let cell = Value::list(vec![Value::symbol(name)]);
        if let Some(tail) = tail {
            tail.set_cdr(cell);
        } else {
            self.spec_record_mut(id)
                .ok_or(RegistryError::InvalidSpec)?
                .aliases = AliasList::Materialized(cell);
        }
        Ok(())
    }

    fn creation_order(&mut self) -> u64 {
        let order = self.next_creation_order;
        self.next_creation_order = order
            .checked_add(1)
            .unwrap_or_else(|| panic!("coding registry creation order exhausted"));
        order
    }

    fn spec_record(&self, id: SpecId) -> Option<&SpecRecord> {
        if id.registry != self.tag {
            return None;
        }
        let slot = self.specs.get(id.slot)?;
        (slot.generation == id.generation)
            .then_some(slot.record.as_ref())
            .flatten()
    }

    fn spec_record_mut(&mut self, id: SpecId) -> Option<&mut SpecRecord> {
        if id.registry != self.tag {
            return None;
        }
        let slot = self.specs.get_mut(id.slot)?;
        (slot.generation == id.generation)
            .then_some(slot.record.as_mut())
            .flatten()
    }

    fn attrs_record(&self, id: AttrsId) -> Option<&AttrsRecord<A>> {
        if id.registry != self.tag {
            return None;
        }
        let slot = self.attrs.get(id.slot)?;
        (slot.generation == id.generation)
            .then_some(slot.record.as_ref())
            .flatten()
    }

    fn attrs_record_mut(&mut self, id: AttrsId) -> Option<&mut AttrsRecord<A>> {
        if id.registry != self.tag {
            return None;
        }
        let slot = self.attrs.get_mut(id.slot)?;
        (slot.generation == id.generation)
            .then_some(slot.record.as_mut())
            .flatten()
    }

    fn retain_spec(&mut self, id: SpecId) -> Result<(), RegistryError> {
        let record = self.spec_record_mut(id).ok_or(RegistryError::InvalidSpec)?;
        record.incoming = record
            .incoming
            .checked_add(1)
            .ok_or(RegistryError::ReferenceCountOverflow)?;
        Ok(())
    }

    fn retain_attrs(&mut self, id: AttrsId) -> Result<(), RegistryError> {
        let record = self
            .attrs_record_mut(id)
            .ok_or(RegistryError::InvalidAttrs)?;
        record.incoming = record
            .incoming
            .checked_add(1)
            .ok_or(RegistryError::ReferenceCountOverflow)?;
        Ok(())
    }

    fn release_spec(&mut self, id: SpecId) {
        let Some(record) = self.spec_record_mut(id) else {
            // Release is only reachable from internally owned edges/pins.
            unreachable!("invalid internal coding spec edge");
        };
        record.incoming -= 1;
        if record.incoming != 0 {
            return;
        }
        let slot = &mut self.specs[id.slot];
        let record = slot.record.take().unwrap_or_else(|| unreachable!());
        // Exhausted generations retire a slot instead of permitting ABA.
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free_specs.push(id.slot);
        }
        self.release_attrs(record.attrs);
    }

    fn release_attrs(&mut self, id: AttrsId) {
        let Some(record) = self.attrs_record_mut(id) else {
            unreachable!("invalid internal coding attrs edge");
        };
        record.incoming -= 1;
        if record.incoming != 0 {
            return;
        }
        let slot = &mut self.attrs[id.slot];
        slot.record = None;
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            self.free_attrs.push(id.slot);
        }
    }

    fn insert_attrs(&mut self, payload: A) -> AttrsId {
        let creation_order = self.creation_order();
        let record = AttrsRecord {
            incoming: 1,
            creation_order,
            payload,
        };
        let slot = match self.free_attrs.pop() {
            Some(slot) => {
                self.attrs[slot].record = Some(record);
                slot
            }
            None => {
                let slot = self.attrs.len();
                self.attrs.push(AttrsSlot {
                    generation: 1,
                    record: Some(record),
                });
                slot
            }
        };
        AttrsId {
            registry: self.tag,
            slot,
            generation: self.attrs[slot].generation,
        }
    }

    fn insert_spec(
        &mut self,
        attrs: AttrsId,
        eol: RegisteredEol,
        aliases: AliasList,
    ) -> Result<SpecId, RegistryError> {
        let creation_order = self.creation_order();
        self.retain_attrs(attrs)?;
        let record = SpecRecord {
            incoming: 1,
            creation_order,
            attrs,
            eol,
            aliases,
        };
        let slot = match self.free_specs.pop() {
            Some(slot) => {
                self.specs[slot].record = Some(record);
                slot
            }
            None => {
                let slot = self.specs.len();
                self.specs.push(SpecSlot {
                    generation: 1,
                    record: Some(record),
                });
                slot
            }
        };
        Ok(SpecId {
            registry: self.tag,
            slot,
            generation: self.specs[slot].generation,
        })
    }
}

/// Unpublished/load records have explicit construction roots and references.
/// Drop releases those references only; already-published bindings survive.
pub(super) struct RegistryStage<'a, A> {
    registry: &'a mut CodingRegistry<A>,
    specs: Vec<SpecId>,
    attrs: Vec<AttrsId>,
}

impl<A> RegistryStage<'_, A> {
    pub fn view(&self) -> &CodingRegistry<A> {
        self.registry
    }

    pub fn insert_attrs(&mut self, payload: A) -> AttrsId {
        let id = self.registry.insert_attrs(payload);
        self.attrs.push(id);
        id
    }

    pub fn insert_spec(
        &mut self,
        attrs: AttrsId,
        eol: RegisteredEol,
        aliases: AliasList,
    ) -> Result<SpecId, RegistryError> {
        let id = self.registry.insert_spec(attrs, eol, aliases)?;
        self.specs.push(id);
        Ok(id)
    }

    /// Keep the selected old spec alive while its public name is rebound.
    pub fn pin_spec(&mut self, id: SpecId) -> Result<(), RegistryError> {
        self.registry.retain_spec(id)?;
        self.specs.push(id);
        Ok(())
    }

    pub fn pin_attrs(&mut self, id: AttrsId) -> Result<(), RegistryError> {
        self.registry.retain_attrs(id)?;
        self.attrs.push(id);
        Ok(())
    }

    pub fn attrs_mut(&mut self, id: AttrsId) -> Option<&mut A> {
        self.registry.attrs_mut(id)
    }

    pub fn bind(&mut self, name: SymId, target: SpecId) -> Result<(), RegistryError> {
        self.registry.bind(name, target)
    }

    pub fn remove_binding(&mut self, name: SymId) -> bool {
        self.registry.remove_binding(name)
    }

    pub fn materialize_aliases(&mut self, id: SpecId) -> Result<Value, RegistryError> {
        self.registry.materialize_aliases(id)
    }

    pub fn append_alias(&mut self, id: SpecId, name: SymId) -> Result<(), RegistryError> {
        self.registry.append_alias(id, name)
    }
}

impl<A> Drop for RegistryStage<'_, A> {
    fn drop(&mut self) {
        for id in self.specs.drain(..) {
            self.registry.release_spec(id);
        }
        for id in self.attrs.drain(..) {
            self.registry.release_attrs(id);
        }
    }
}

fn proper_list_tail(head: Value) -> Result<Option<Value>, RegistryError> {
    let mut cursor = head;
    let mut previous = None;
    let mut seen = FxHashSet::default();
    while !cursor.is_nil() {
        if !cursor.is_cons() {
            return Err(RegistryError::ImproperAliasList);
        }
        if !seen.insert(cursor.bits()) {
            return Err(RegistryError::CircularAliasList);
        }
        previous = Some(cursor);
        cursor = cursor.cons_cdr();
    }
    Ok(previous)
}

#[cfg(test)]
mod tests {
    use super::*;
    use neovm_value::intern::intern;

    fn test_registry() -> CodingRegistry<&'static str> {
        crate::test_utils::init_test_tracing();
        CodingRegistry::new()
    }

    fn define(
        registry: &mut CodingRegistry<&'static str>,
        name: SymId,
        value: &'static str,
    ) -> SpecId {
        let mut stage = registry.stage();
        let attrs = stage.insert_attrs(value);
        let spec = stage
            .insert_spec(
                attrs,
                RegisteredEol::Fixed(FixedEol::Unix),
                AliasList::Pending(vec![name]),
            )
            .unwrap();
        stage.bind(name, spec).unwrap();
        spec
    }

    #[test]
    fn old_alias_retains_old_attrs_after_base_replacement() {
        let mut registry = test_registry();
        let base = intern("registry-old-base");
        let alias = intern("registry-old-alias");
        let old = define(&mut registry, base, "plain");
        let old_attrs = registry.spec(old).unwrap().attrs;
        registry.append_alias(old, alias).unwrap();
        registry.bind(alias, old).unwrap();
        let new = define(&mut registry, base, "signature");
        assert_ne!(old, new);
        assert_eq!(registry.binding(alias), Some(old));
        assert_eq!(registry.attrs(old_attrs), Some(&"plain"));
        *registry.attrs_mut(old_attrs).unwrap() = "retained";
        assert_eq!(
            registry.attrs(registry.spec(new).unwrap().attrs),
            Some(&"signature")
        );
        registry.remove_binding(alias);
        assert!(registry.spec(old).is_none());
        assert!(registry.attrs(old_attrs).is_none());
    }

    #[test]
    fn subsidiaries_share_attrs_but_keep_distinct_eol_and_alias_lists() {
        let mut registry = test_registry();
        let base = intern("registry-eol");
        let names = [
            intern("registry-eol-unix"),
            intern("registry-eol-dos"),
            intern("registry-eol-mac"),
        ];
        let (attrs, parent, children) = {
            let mut stage = registry.stage();
            let attrs = stage.insert_attrs("shared");
            let parent = stage
                .insert_spec(
                    attrs,
                    RegisteredEol::Subsidiaries(names),
                    AliasList::Pending(vec![base]),
                )
                .unwrap();
            stage.bind(base, parent).unwrap();
            let mut children = Vec::new();
            for (name, eol) in names
                .into_iter()
                .zip([FixedEol::Unix, FixedEol::Dos, FixedEol::Mac])
            {
                let child = stage
                    .insert_spec(
                        attrs,
                        RegisteredEol::Fixed(eol),
                        AliasList::Pending(vec![name]),
                    )
                    .unwrap();
                stage.bind(name, child).unwrap();
                children.push(child);
            }
            (attrs, parent, children)
        };
        assert_eq!(registry.iter_attrs().count(), 1);
        assert_eq!(
            registry.spec(parent).unwrap().eol,
            RegisteredEol::Subsidiaries(names)
        );
        for (&child, eol) in children
            .iter()
            .zip([FixedEol::Unix, FixedEol::Dos, FixedEol::Mac])
        {
            let spec = registry.spec(child).unwrap();
            assert_eq!(spec.attrs, attrs);
            assert_eq!(spec.eol, RegisteredEol::Fixed(eol));
        }
        let head = registry.materialize_aliases(parent).unwrap();
        for child in children {
            assert_ne!(
                registry.materialize_aliases(child).unwrap().bits(),
                head.bits()
            );
        }
        registry.remove_binding(base);
        assert!(registry.attrs(attrs).is_some());
        for name in names {
            registry.remove_binding(name);
        }
        assert!(registry.attrs(attrs).is_none());
    }

    #[test]
    fn duplicate_aliases_and_user_changed_cdr_preserve_materialized_head() {
        let mut registry = test_registry();
        let base = intern("registry-live-base");
        let alias = intern("registry-live-alias");
        let spec = define(&mut registry, base, "attrs");
        registry.append_alias(spec, alias).unwrap();
        registry.append_alias(spec, alias).unwrap();
        let head = registry.materialize_aliases(spec).unwrap();
        assert_eq!(head.cons_cdr().cons_car(), Value::symbol(alias));
        assert_eq!(head.cons_cdr().cons_cdr().cons_car(), Value::symbol(alias));
        let injected = Value::list(vec![Value::symbol("registry-user-cdr")]);
        head.set_cdr(injected);
        registry.append_alias(spec, alias).unwrap();
        assert_eq!(
            registry.materialize_aliases(spec).unwrap().bits(),
            head.bits()
        );
        assert_eq!(head.cons_cdr().bits(), injected.bits());
        assert_eq!(injected.cons_cdr().cons_car(), Value::symbol(alias));
        assert!(injected.cons_cdr().cons_cdr().is_nil());
    }

    #[test]
    fn same_edge_replacement_and_explicit_stage_pin_do_not_reclaim_target() {
        let mut registry = test_registry();
        let name = intern("registry-same-edge");
        let spec = define(&mut registry, name, "old");
        registry.bind(name, spec).unwrap();
        assert_eq!(registry.spec_record(spec).unwrap().incoming, 1);
        {
            let mut stage = registry.stage();
            stage.pin_spec(spec).unwrap();
            assert!(stage.remove_binding(name));
            assert!(stage.view().spec(spec).is_some());
            stage.bind(name, spec).unwrap();
            stage.bind(name, spec).unwrap();
        }
        assert_eq!(registry.spec_record(spec).unwrap().incoming, 1);
        registry.remove_binding(name);
        assert!(registry.spec(spec).is_none());
        assert_eq!(registry.iter_attrs().count(), 0);
    }

    #[test]
    fn reclaimed_slots_reject_stale_and_other_registry_ids() {
        let mut registry = test_registry();
        let name = intern("registry-reused-slot");
        let old = define(&mut registry, name, "old");
        let old_attrs = registry.spec(old).unwrap().attrs;
        registry.remove_binding(name);
        let new = define(&mut registry, name, "new");
        let new_attrs = registry.spec(new).unwrap().attrs;
        assert_eq!(old.slot, new.slot);
        assert_ne!(old.generation, new.generation);
        assert_eq!(old_attrs.slot, new_attrs.slot);
        assert_ne!(old_attrs.generation, new_attrs.generation);
        assert!(registry.spec(old).is_none());
        assert!(registry.attrs(old_attrs).is_none());
        assert_eq!(registry.bind(name, old), Err(RegistryError::InvalidSpec));
        assert_eq!(registry.binding(name), Some(new));
        let mut other = test_registry();
        let foreign = define(&mut other, name, "foreign");
        assert!(registry.spec(foreign).is_none());
        assert_eq!(
            registry.bind(name, foreign),
            Err(RegistryError::InvalidSpec)
        );
        assert!(other.attrs(new_attrs).is_none());
    }

    #[test]
    fn equal_spelling_does_not_merge_distinct_symbol_bindings() {
        let mut registry = test_registry();
        let interned = intern("registry-exact-symbol");
        let uninterned = neovm_value::intern::make_uninterned_symbol("registry-exact-symbol");
        let first = define(&mut registry, interned, "interned");
        let second = define(&mut registry, uninterned, "uninterned");
        assert_ne!(interned, uninterned);
        assert_eq!(registry.binding(interned), Some(first));
        assert_eq!(registry.binding(uninterned), Some(second));
        registry.remove_binding(interned);
        assert!(registry.spec(first).is_none());
        assert!(registry.spec(second).is_some());
    }

    #[test]
    fn exhausted_generations_retire_slots_without_reusing_ids() {
        let mut registry = test_registry();
        let name = intern("registry-retired-generation");
        let initial = define(&mut registry, name, "old");
        let initial_attrs = registry.spec(initial).unwrap().attrs;
        // Model the final generation directly instead of performing 2^64
        // allocation cycles. Keep the private graph internally consistent.
        let final_spec = SpecId {
            generation: u64::MAX,
            ..initial
        };
        let final_attrs = AttrsId {
            generation: u64::MAX,
            ..initial_attrs
        };
        registry.specs[initial.slot].generation = u64::MAX;
        registry.attrs[initial_attrs.slot].generation = u64::MAX;
        registry.specs[initial.slot].record.as_mut().unwrap().attrs = final_attrs;
        registry.bindings.insert(name, final_spec);
        registry.remove_binding(name);
        assert!(registry.spec(final_spec).is_none());
        assert!(registry.attrs(final_attrs).is_none());
        assert!(registry.free_specs.is_empty());
        assert!(registry.free_attrs.is_empty());
        let next = define(&mut registry, name, "new");
        assert_ne!(next.slot, final_spec.slot);
        assert_ne!(registry.spec(next).unwrap().attrs.slot, final_attrs.slot);
    }

    #[test]
    fn attrs_pin_can_bridge_the_last_old_spec_and_a_new_spec() {
        let mut registry = test_registry();
        let old_name = intern("registry-pinned-old");
        let new_name = intern("registry-pinned-new");
        let old = define(&mut registry, old_name, "shared");
        let attrs = registry.spec(old).unwrap().attrs;
        let new;
        {
            let mut stage = registry.stage();
            stage.pin_attrs(attrs).unwrap();
            stage.remove_binding(old_name);
            assert!(stage.view().spec(old).is_none());
            assert_eq!(stage.view().attrs(attrs), Some(&"shared"));
            new = stage
                .insert_spec(
                    attrs,
                    RegisteredEol::Fixed(FixedEol::Dos),
                    AliasList::Pending(vec![new_name]),
                )
                .unwrap();
            stage.bind(new_name, new).unwrap();
        }
        assert_eq!(registry.spec(new).unwrap().attrs, attrs);
        registry.remove_binding(new_name);
        assert!(registry.attrs(attrs).is_none());
    }

    #[test]
    fn stage_roots_include_unpublished_graph_and_drop_only_construction_pins() {
        let mut registry = test_registry();
        let names = [
            intern("registry-stage-unix"),
            intern("registry-stage-dos"),
            intern("registry-stage-mac"),
        ];
        let unbound = intern("registry-stage-unbound");
        let bound = intern("registry-stage-bound");
        let (attrs, unpublished, published, list) = {
            let mut stage = registry.stage();
            let attrs = stage.insert_attrs("shared attrs");
            let unpublished = stage
                .insert_spec(
                    attrs,
                    RegisteredEol::Subsidiaries(names),
                    AliasList::Pending(vec![unbound]),
                )
                .unwrap();
            let published = stage
                .insert_spec(
                    attrs,
                    RegisteredEol::Fixed(FixedEol::Unix),
                    AliasList::Pending(vec![bound]),
                )
                .unwrap();
            stage.bind(bound, published).unwrap();
            let list = stage.materialize_aliases(published).unwrap();
            let mut roots = Vec::new();
            stage
                .view()
                .trace_symbol_and_alias_roots(&mut |value| roots.push(value));
            assert!(roots.contains(&list));
            assert!(roots.contains(&Value::symbol(unbound)));
            assert!(roots.contains(&Value::symbol(bound)));
            for name in names {
                assert!(roots.contains(&Value::symbol(name)));
            }
            assert_eq!(stage.view().iter_attrs().count(), 1);
            assert_eq!(stage.view().iter_specs().count(), 2);
            (attrs, unpublished, published, list)
        };
        assert!(registry.spec(unpublished).is_none());
        assert_eq!(registry.binding(bound), Some(published));
        assert_eq!(registry.materialize_aliases(published).unwrap(), list);
        assert!(registry.attrs(attrs).is_some());
        registry.remove_binding(bound);
        assert_eq!(registry.iter_specs().count(), 0);
        assert_eq!(registry.iter_attrs().count(), 0);
        {
            let mut stage = registry.stage();
            stage.insert_attrs("never published");
        }
        assert_eq!(registry.iter_attrs().count(), 0);
    }

    #[test]
    fn malformed_alias_guard_does_not_mutate_the_list() {
        let mut registry = test_registry();
        let name = intern("registry-malformed");
        let spec = define(&mut registry, name, "attrs");
        let head = registry.materialize_aliases(spec).unwrap();
        head.set_cdr(Value::fixnum(7));
        assert_eq!(
            registry.append_alias(spec, name),
            Err(RegistryError::ImproperAliasList)
        );
        assert_eq!(head.cons_cdr(), Value::fixnum(7));
        head.set_cdr(head);
        assert_eq!(
            registry.append_alias(spec, name),
            Err(RegistryError::CircularAliasList)
        );
        assert_eq!(head.cons_cdr().bits(), head.bits());
        head.set_cdr(Value::NIL);
    }
}
