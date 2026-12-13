//! Immutable, separately owned symbol pointer tables for a parallel era.
//!
//! Tables own their descriptor and address-array allocations, never the chunk
//! allocations named by entries. No reader is exposed before initialization.
//! The era integration must retain the backing and every published table until
//! its terminal or grace proof; these types do not mint that proof.
#[doc(hidden)]
pub mod abi;
#[doc(hidden)]
pub mod publication;
mod sync;

use std::mem::MaybeUninit;
use std::num::{NonZeroU64, NonZeroUsize};
use std::ptr::NonNull;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableError {
    Capacity,
    Shape,
    GenerationExhausted,
}

/// A structural symbol-table position, distinct from a slot count or authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[doc(hidden)]
pub struct SymbolSlotIndex(usize);
impl SymbolSlotIndex {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) const fn new(index: usize) -> Self {
        Self(index)
    }

    #[doc(hidden)]
    pub const fn get(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SymbolSlotCount(usize);
impl From<usize> for SymbolSlotCount {
    fn from(value: usize) -> Self {
        Self(value)
    }
}
impl SymbolSlotCount {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn get(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SymbolChunkCount(usize);
impl From<usize> for SymbolChunkCount {
    fn from(value: usize) -> Self {
        Self(value)
    }
}
impl SymbolChunkCount {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn get(self) -> usize {
        self.0
    }
}

/// The caller supplies the backing's one existing chunk-size definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
#[cfg_attr(feature = "test-support", visibility::make(pub))]
pub(crate) struct SymbolChunkSlots(NonZeroUsize);
impl SymbolChunkSlots {
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn get(self) -> usize {
        self.0.get()
    }
}
impl From<NonZeroUsize> for SymbolChunkSlots {
    fn from(value: NonZeroUsize) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct SymbolChunkIndex(usize);
impl From<usize> for SymbolChunkIndex {
    fn from(value: usize) -> Self {
        Self(value)
    }
}

/// This clock is neither a registry epoch, function epoch nor stop receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct PointerTableGeneration(NonZeroU64);
impl PointerTableGeneration {
    pub(crate) const INITIAL: Self = Self(NonZeroU64::MIN);

    /// Crate-private copied word for the test-support statistics accessor.
    #[cfg(feature = "test-support")]
    pub(crate) fn get(self) -> u64 {
        self.0.get()
    }

    pub(crate) fn checked_successor(self) -> Result<Self, TableError> {
        self.0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self)
            .ok_or(TableError::GenerationExhausted)
    }
}

/// A nonowning provenance-preserving allocation address, not a Lisp value.
/// Copying it never copies ownership or creates a reference to chunk contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub(crate) struct SymbolChunkAddress(NonNull<()>);
impl SymbolChunkAddress {
    /// # Safety
    /// The retained backing owns this chunk allocation. It must outlive every
    /// published table/view that can return this address. The caller derives
    /// it from the allocation root, never from an integer or a movable spine.
    pub(crate) unsafe fn from_allocation(root: NonNull<()>) -> Self {
        Self(root)
    }

    pub(crate) fn as_ptr(self) -> *mut () {
        self.0.as_ptr()
    }
}

/// One checked relationship between logical coverage and pointer-array size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct SymbolTableShape {
    slots: SymbolSlotCount,
    chunks: SymbolChunkCount,
    chunk_slots: SymbolChunkSlots,
}
impl SymbolTableShape {
    pub(crate) fn new(
        slots: SymbolSlotCount,
        chunks: SymbolChunkCount,
        chunk_slots: SymbolChunkSlots,
    ) -> Result<Self, TableError> {
        let covered = chunks
            .0
            .checked_mul(chunk_slots.0.get())
            .ok_or(TableError::Capacity)?;
        if slots.0 != covered {
            return Err(TableError::Shape);
        }
        Ok(Self {
            slots,
            chunks,
            chunk_slots,
        })
    }
}

/// One owner of the separately allocated immutable pointer array. Consume
/// the Box before exporting its provenance root: moving this thin owner into
/// a descriptor never retags the allocation or depends on Box/slice layout.
#[repr(C)]
struct OwnedChunkAddresses {
    root: NonNull<SymbolChunkAddress>,
    len: SymbolChunkCount,
}
impl OwnedChunkAddresses {
    fn from_box(chunks: Box<[SymbolChunkAddress]>) -> Self {
        let len = SymbolChunkCount::from(chunks.len());
        let root = Box::into_raw(chunks).cast::<SymbolChunkAddress>();
        Self {
            // SAFETY: Box::into_raw is nonnull, including an empty slice's
            // aligned dangling pointer. It is this allocation's sole owner.
            root: unsafe { NonNull::new_unchecked(root) },
            len,
        }
    }

    fn as_slice(&self) -> &[SymbolChunkAddress] {
        // SAFETY: from_box retains the sole root of an initialized immutable
        // array with this exact length, including a valid aligned empty slice.
        // This shared borrow prevents Drop, and no mutable view is exposed.
        unsafe { std::slice::from_raw_parts(self.root.as_ptr(), self.len.get()) }
    }

    fn get(&self, index: SymbolChunkIndex) -> Option<SymbolChunkAddress> {
        self.as_slice().get(index.0).copied()
    }
}
impl Drop for OwnedChunkAddresses {
    fn drop(&mut self) {
        let array = std::ptr::slice_from_raw_parts_mut(self.root.as_ptr(), self.len.get());
        // SAFETY: from_box consumed exactly one Box of this pointer and length.
        // No other owner or mutable array access is exposed. This reconstructs
        // only the address array, never a backing chunk. Empty arrays are valid.
        unsafe { drop(Box::from_raw(array)) }
    }
}
static_assertions::assert_not_impl_any!(OwnedChunkAddresses: Send, Sync, Clone, Copy);
static_assertions::assert_eq_size!(OwnedChunkAddresses, Box<[SymbolChunkAddress]>);

/// Fully initialized immutable payload. Mutable symbol cells remain protected
/// by their separate symbol authority; a table is not a collector root.
#[repr(C)]
pub(crate) struct PublishedSymbolTable {
    shape: SymbolTableShape,
    generation: PointerTableGeneration,
    chunks: OwnedChunkAddresses,
}
impl PublishedSymbolTable {
    pub(crate) fn slots(&self) -> SymbolSlotCount {
        self.shape.slots
    }

    pub(crate) fn chunk_count(&self) -> SymbolChunkCount {
        self.shape.chunks
    }

    pub(crate) fn chunk_slots(&self) -> SymbolChunkSlots {
        self.shape.chunk_slots
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> PointerTableGeneration {
        self.generation
    }

    pub(crate) fn chunk(&self, index: SymbolChunkIndex) -> Option<SymbolChunkAddress> {
        self.chunks.get(index)
    }
}

/// All allocation happens before a World publication transaction starts.
/// The descriptor and address-array boxes already have their final sizes.
#[must_use = "initialize before publication, or drop the unexposed preparation"]
pub(crate) struct PreparedSymbolTable {
    shape: SymbolTableShape,
    generation: PointerTableGeneration,
    descriptor: Box<MaybeUninit<PublishedSymbolTable>>,
    chunks: Box<[MaybeUninit<SymbolChunkAddress>]>,
}
impl PreparedSymbolTable {
    pub(crate) fn new(
        shape: SymbolTableShape,
        generation: PointerTableGeneration,
    ) -> Result<Self, TableError> {
        let mut chunks = Vec::new();
        chunks
            .try_reserve_exact(shape.chunks.0)
            .map_err(|_| TableError::Capacity)?;
        chunks.resize_with(shape.chunks.0, MaybeUninit::uninit);
        // Any shrink by into_boxed_slice and descriptor allocation occur NOW,
        // before the caller may publish backing slots. Like existing detached
        // chunks, allocator abort is not claimed as recoverable refusal.
        let chunks = chunks.into_boxed_slice();
        Ok(Self {
            shape,
            generation,
            descriptor: Box::new_uninit(),
            chunks,
        })
    }

    /// Finish using addresses derived after chunks reach their owning backing.
    /// There is no reserve, shrink or descriptor allocation on this path.
    pub(crate) fn initialize(
        mut self,
        addresses: impl IntoIterator<Item = SymbolChunkAddress>,
    ) -> Result<OwnedSymbolTable, TableError> {
        let mut addresses = addresses.into_iter();
        for slot in &mut self.chunks {
            let address = addresses.next().ok_or(TableError::Shape)?;
            slot.write(address);
        }
        if addresses.next().is_some() {
            return Err(TableError::Shape);
        }
        // SAFETY: the loop initialized every element exactly once. No table
        // or address-array reference escaped this unpublished preparation.
        let chunks = unsafe { self.chunks.assume_init() };
        let chunks = OwnedChunkAddresses::from_box(chunks);
        self.descriptor.write(PublishedSymbolTable {
            shape: self.shape,
            generation: self.generation,
            chunks,
        });
        // SAFETY: write initialized the entire descriptor, and no reader can
        // have observed the uninitialized allocation through this API.
        let descriptor = unsafe { self.descriptor.assume_init() };
        // Derive the ONE ownership root only after the owning Box is consumed.
        // Moving the returned handle never retags/moves the descriptor itself.
        let root = Box::into_raw(descriptor);
        Ok(OwnedSymbolTable {
            // SAFETY: Box::into_raw returns a nonnull live allocation root.
            root: unsafe { NonNull::new_unchecked(root) },
        })
    }
}

/// Unique ownership of a descriptor, independent of the publication pointer.
/// It deliberately supplies no ownership conversion for any chunk entry.
#[must_use = "retain ownership before publishing this table's address"]
pub(crate) struct OwnedSymbolTable {
    root: NonNull<PublishedSymbolTable>,
}
impl OwnedSymbolTable {
    pub(crate) fn table(&self) -> &PublishedSymbolTable {
        // SAFETY: this handle uniquely retains the initialized allocation.
        // It never exposes mutable access, and the borrow excludes its Drop.
        unsafe { self.root.as_ref() }
    }

    pub(crate) fn as_ptr(&self) -> *mut PublishedSymbolTable {
        self.root.as_ptr()
    }
}
impl Drop for OwnedSymbolTable {
    fn drop(&mut self) {
        // SAFETY: initialize consumed exactly one Box into this unique root.
        // No other owner can be manufactured through the API. This drops only
        // the descriptor/address array; chunk addresses are nonowning values.
        unsafe { drop(Box::from_raw(self.root.as_ptr())) };
    }
}

static_assertions::assert_not_impl_any!(PreparedSymbolTable: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(OwnedSymbolTable: Send, Sync, Clone, Copy);
static_assertions::assert_not_impl_any!(PublishedSymbolTable: Send, Sync, Clone, Copy);
static_assertions::assert_eq_size!(SymbolChunkAddress, usize);
static_assertions::assert_eq_size!(PointerTableGeneration, u64);

/// Backing exports the lower pointer vocabulary without naming its owning
/// evaluator/obarray types here. Construction and writer entry are distinct.
///
/// # Safety
/// Implementations retain the unique chunk owners for the entire era and
/// derive provenance-preserving addresses without lending owning handles or
/// broad mutable references that invalidate previously exported addresses.
pub(crate) unsafe trait SymbolTableBacking {
    /// # Safety
    /// The test owns the exclusive collector and retained backing, before
    /// admission can publish a table or register any participant.
    #[cfg(any(test, feature = "test-support"))]
    unsafe fn arm_initial_table_refusal_for_test(&self);

    /// # Safety
    /// Admission still owns the exclusive collector/backing, before detaching
    /// the legacy image or permitting any participant to run.
    unsafe fn prepare_initial_symbol_table(
        &self,
    ) -> Result<OwnedSymbolTable, super::RegistrationError>;

    /// # Safety
    /// The live writer token belongs to this exact retained backing.
    unsafe fn symbol_table_shape(
        &self,
        minimum: SymbolSlotCount,
        authority: &super::SymbolWriteToken<'_>,
    ) -> Result<SymbolTableShape, super::RegistrationError>;

    /// # Safety
    /// The matching writer remains held after backing commit. Unexpected
    /// refusal here requires poisoning the era before releasing that writer.
    unsafe fn publish_symbol_table(
        &self,
        prepared: publication::PreparedTablePublication<'_>,
        authority: &super::SymbolWriteToken<'_>,
    ) -> Result<publication::PublicationChange, super::RegistrationError>;
}

pub(crate) fn table_error(error: TableError) -> super::RegistrationError {
    match error {
        TableError::Capacity => super::RegistrationError::Capacity,
        TableError::Shape => super::RegistrationError::Publication,
        TableError::GenerationExhausted => super::RegistrationError::Exhausted,
    }
}

pub(crate) fn publication_error(
    error: publication::TablePublicationError,
) -> super::RegistrationError {
    use publication::{TableLimit, TablePublicationError};
    match error {
        TablePublicationError::Table(error) => table_error(error),
        TablePublicationError::NeedGrace(limit) => match limit {
            TableLimit::RetainedBytes | TableLimit::RetiredTables => {
                super::RegistrationError::Capacity
            }
        },
        TablePublicationError::Busy => super::RegistrationError::Busy,
        TablePublicationError::Poisoned => super::RegistrationError::Poisoned,
    }
}

#[cfg(test)]
mod tests;
