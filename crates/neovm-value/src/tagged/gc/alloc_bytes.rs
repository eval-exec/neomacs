//! Lifetime allocation total and object byte-accounting helpers for a heap.
//!
//! Moved out of `gc.rs` so the facade stays within its line ceiling.

use super::{GnuByteOffsetMapEntry, Op};
use crate::intern::SymId;
use crate::tagged::header::{
    ByteCodeObj, FontEntityObj, FontObj, HashTableObj, LambdaObj, LispValueVec, MacroObj,
    ObarrayObj, RecordObj,
};
use crate::tagged::value::TaggedValue;

impl super::TaggedHeap {
    /// Every byte this heap has ever allocated.
    ///
    /// Derived rather than counted: `bytes_banked_at_resets` is advanced by
    /// [`Self::reset_bytes_since_gc`], the one place `bytes_since_gc` returns
    /// to zero, so the sum is exact by construction.
    #[doc(hidden)]
    pub fn total_allocated_bytes(&self) -> u64 {
        let delta = self.allocation_region_deltas();
        self.mutators()
            .map(|state| {
                state
                    .bytes_banked_at_resets
                    .saturating_add(state.exact_bytes_since_gc(delta) as u64)
            })
            .fold(0, u64::saturating_add)
    }

    pub(super) fn vector_storage_bytes<T>(values: &Vec<T>) -> usize {
        values.capacity().saturating_mul(size_of::<T>())
    }

    pub(super) fn lisp_value_vec_storage_bytes(values: &LispValueVec) -> usize {
        values
            .owned_capacity()
            .saturating_mul(size_of::<TaggedValue>())
    }

    pub(super) fn hash_table_object_bytes(obj: &HashTableObj) -> usize {
        size_of::<HashTableObj>().saturating_add(obj.table.data.known_storage_bytes())
    }

    pub(super) fn lambda_object_bytes(obj: &LambdaObj) -> usize {
        size_of::<LambdaObj>().saturating_add(Self::lisp_value_vec_storage_bytes(&obj.data))
    }

    pub(super) fn macro_object_bytes(obj: &MacroObj) -> usize {
        size_of::<MacroObj>().saturating_add(Self::lisp_value_vec_storage_bytes(&obj.data))
    }

    pub(super) fn bytecode_object_bytes(obj: &ByteCodeObj) -> usize {
        let data = &obj.data;
        size_of::<ByteCodeObj>()
            .saturating_add(data.resident_ops_capacity().saturating_mul(size_of::<Op>()))
            .saturating_add(
                data.constants()
                    .owned_capacity()
                    .saturating_mul(size_of::<TaggedValue>()),
            )
            .saturating_add(data.params().named().map_or(0, |params| {
                params
                    .required
                    .capacity()
                    .saturating_add(params.optional.capacity())
                    .saturating_mul(size_of::<SymId>())
            }))
            .saturating_add(
                data.resident_gnu_byte_offset_map_capacity()
                    .saturating_mul(size_of::<GnuByteOffsetMapEntry>()),
            )
            .saturating_add(
                data.gnu_bytecode_bytes()
                    .map_or(0, |bytes| bytes.owned_bytes()),
            )
            .saturating_add(Self::vector_storage_bytes(&data.extra_slots))
            .saturating_add(data.docstring.as_ref().map_or(0, |doc| doc.sbytes()))
    }

    pub(super) fn record_object_bytes(obj: &RecordObj) -> usize {
        size_of::<RecordObj>().saturating_add(Self::lisp_value_vec_storage_bytes(&obj.data))
    }

    pub(super) fn font_object_bytes(obj: &FontObj) -> usize {
        let identity = &obj.data.identity;
        size_of::<FontObj>()
            .saturating_add(Self::lisp_value_vec_storage_bytes(&obj.data.fields))
            .saturating_add(identity.stable_key.capacity())
            .saturating_add(
                identity
                    .file_path
                    .as_ref()
                    .map_or(0, neovm_display_identity::font::FontFilePath::capacity),
            )
            .saturating_add(
                identity
                    .postscript_name
                    .as_ref()
                    .map_or(0, String::capacity),
            )
            .saturating_add(
                identity
                    .variation_coords
                    .capacity()
                    .saturating_mul(size_of::<neovm_display_identity::font::FontVariationCoord>()),
            )
    }

    pub(super) fn font_entity_object_bytes(obj: &FontEntityObj) -> usize {
        size_of::<FontEntityObj>()
            .saturating_add(Self::lisp_value_vec_storage_bytes(&obj.data.slots))
            .saturating_add(
                obj.data
                    .internal
                    .file
                    .as_ref()
                    .map_or(0, |s| s.owned_capacity()),
            )
            .saturating_add(
                obj.data
                    .internal
                    .postscript_name
                    .as_ref()
                    .map_or(0, |s| s.owned_capacity()),
            )
    }

    pub(super) fn obarray_object_bytes(obj: &ObarrayObj) -> usize {
        size_of::<ObarrayObj>().saturating_add(Self::lisp_value_vec_storage_bytes(&obj.buckets))
    }
}
