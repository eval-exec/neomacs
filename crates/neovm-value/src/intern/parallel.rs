//! Registry access for sealed initial-obarray operations. No TLS cache path.
use super::*;
use crate::tagged::gc::SymbolWriteToken;
use crate::tagged::gc::{RegistrationError, SymbolReadToken};
mod fresh;
pub(crate) use fresh::PreparedFreshCanonical;
#[cfg(test)]
pub(in crate::intern) use fresh::commit_fresh_canonical_for_test;
mod retained_bytes;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use fresh::fresh_registry_facts_for_test;
pub(crate) use retained_bytes::RetainedBytes;

/// Scalar metadata captured under the process registry guard. It contains no
/// Lisp name object, movable spine address or authority to use a symbol cell.
#[derive(Clone, Copy)]
pub(crate) struct ExistingCanonicalSymbol {
    id: SymId,
    name: NameId,
}
impl ExistingCanonicalSymbol {
    pub(crate) fn id(self) -> SymId {
        self.id
    }

    pub(crate) fn name(self) -> NameId {
        self.name
    }
}

/// Lock rank is the matching World WRITER, then this process registry guard.
/// Retaining the guard keeps the canonical decision through World publication.
#[must_use = "retain the registry writer through World and canonical publication"]
pub(crate) struct InitialRegistryWriter<'authority> {
    registry: parking_lot::RwLockWriteGuard<'static, SymbolRegistry>,
    _authority: std::marker::PhantomData<&'authority SymbolWriteToken<'authority>>,
}
impl<'authority> InitialRegistryWriter<'authority> {
    pub(crate) fn enter(
        _authority: &'authority SymbolWriteToken<'_>,
    ) -> Result<Self, RegistrationError> {
        let registry = global_symbol_registry()
            .try_write()
            .ok_or(RegistrationError::Busy)?;
        Ok(Self {
            registry,
            _authority: std::marker::PhantomData,
        })
    }

    /// Block for the process registry. Publication tests use this when they are
    /// not inside a World writer.
    #[cfg(test)]
    pub(in crate::intern) fn enter_for_test() -> InitialRegistryWriter<'static> {
        InitialRegistryWriter {
            registry: global_symbol_registry().write(),
            _authority: std::marker::PhantomData,
        }
    }

    pub(crate) fn existing(
        &self,
        name: &LispString,
    ) -> Result<Option<ExistingCanonicalSymbol>, RegistrationError> {
        let Some(id) = self.registry.lookup_lisp_string(name) else {
            return Ok(None);
        };
        let slot = self
            .registry
            .slot(id)
            .ok_or(RegistrationError::Publication)?;
        if !slot.canonical.get() {
            return Err(RegistrationError::Publication);
        }
        Ok(Some(ExistingCanonicalSymbol {
            id,
            name: slot.name,
        }))
    }
}

/// The rooted name is immutable for the closed era. A refused registry loan
/// releases the caller's symbol reader before it may service a stop request.
/// No serial intern, lazy name materialization or canonical-map mutation runs.
pub(crate) fn lookup(
    name: &LispString,
    _authority: &SymbolReadToken<'_>,
) -> Result<Option<SymId>, RegistrationError> {
    let registry = global_symbol_registry()
        .try_read()
        .ok_or(RegistrationError::Busy)?;
    Ok(registry.lookup_lisp_string(name))
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn with_registry_writer_for_test(body: impl FnOnce()) {
    let _guard = global_symbol_registry().write();
    body();
}

#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn identity_census_for_test() -> (u64, usize) {
    let registry = global_symbol_registry().read();
    (symbol_registry_epoch_value(), registry.symbols.len())
}

/// Scalar observations of exact root identity; never materialize a name or
/// install a heap scope while a parallel era is live.
#[cfg(any(test, feature = "test-support"))]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) fn name_publication_for_test(
    heap: crate::tagged::gc::HeapIdentity,
    id: SymId,
    losing_name: usize,
) -> (Option<usize>, bool, bool, bool) {
    let registry = global_symbol_registry().read();
    let heap = SymbolNameHeapId(heap.get());
    let name = registry.name_values.get(&id).copied();
    let roots = registry.name_value_roots.by_heap.get(&heap);
    (
        name.filter(|name| name.heap_id == heap)
            .map(|name| name.word.0),
        name.is_some_and(|name| {
            roots.is_some_and(|roots| roots.contains_key(&SymbolNameObjectId::of(name.word)))
        }),
        roots.is_some_and(|roots| roots.contains_key(&SymbolNameObjectId(losing_name))),
        registry.slot(id).is_some_and(|slot| {
            slot.name != NO_NAME_ATOM
                && !registry
                    .names
                    .resolve_lisp_string(slot.name)
                    .has_intervals()
        }),
    )
}
