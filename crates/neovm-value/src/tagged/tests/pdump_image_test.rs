//! Ordering and bounds oracle for the mapped bytecode-stub child walker.
//!
//! Both collector legs emit children through one synchronous walker; this
//! test pins the exact image-word order and the short-span guard so a move
//! or an emission edit cannot silently change which words the GC traces.

use crate::tagged::header::ByteCodeObj;
use crate::tagged::pdump_image::{
    BC_FLAG_HAS_ARGLIST, BC_FLAG_HAS_DOC_FORM, BC_FLAG_HAS_ENV, BC_FLAG_HAS_INTERACTIVE,
    BytecodeExtras, for_each_stub_bytecode_child,
};
use crate::tagged::value::TaggedValue;

const OBJ: usize = std::mem::size_of::<ByteCodeObj>();
const HDR: usize = std::mem::size_of::<BytecodeExtras>();
const N_EXTRA: usize = 2;
const N_CONST: usize = 3;
const EXTRAS_LEN: usize = HDR + N_EXTRA * 8;
const CONST_OFF: usize = OBJ + EXTRAS_LEN;

fn put_word(buf: &mut [u8], offset: usize, value: TaggedValue) {
    buf[offset..offset + 8].copy_from_slice(&value.bits().to_ne_bytes());
}

fn write_header(buf: &mut [u8], header: &BytecodeExtras) {
    buf[OBJ..OBJ + HDR].copy_from_slice(bytemuck::bytes_of(header));
}

fn walk(buf: &[u8], extras_len: usize) -> Vec<i64> {
    let mut words = Vec::new();
    // SAFETY: `buf` is a synthetic stand-in for the mapped object+extras
    // span. The walker never dereferences `obj` as a `ByteCodeObj`; it only
    // performs unaligned reads at OBJ..OBJ+HDR (checked by `extras_len`),
    // at the extra-slot words inside the declared extras length, and at the
    // constants span this test writes inside the same buffer.
    unsafe {
        for_each_stub_bytecode_child(buf.as_ptr().cast::<ByteCodeObj>(), extras_len, |word| {
            words.push(word.as_fixnum().expect("test words are fixnums"));
        });
    }
    words
}

#[test]
fn stub_child_walk_emits_exactly_the_image_words_in_order() {
    let mut buf = vec![0u8; OBJ + EXTRAS_LEN + N_CONST * 8];
    let mut header: BytecodeExtras = bytemuck::Zeroable::zeroed();
    header.flags =
        BC_FLAG_HAS_ARGLIST | BC_FLAG_HAS_ENV | BC_FLAG_HAS_DOC_FORM | BC_FLAG_HAS_INTERACTIVE;
    header.n_extra_slots = N_EXTRA as u32;
    header.const_count = N_CONST as u32;
    header.const_rel = CONST_OFF as i64;
    header.arglist_word = TaggedValue::fixnum(101).bits() as u64;
    header.env_word = TaggedValue::fixnum(102).bits() as u64;
    header.doc_form_word = TaggedValue::fixnum(103).bits() as u64;
    header.interactive_word = TaggedValue::fixnum(104).bits() as u64;
    write_header(&mut buf, &header);
    put_word(&mut buf, OBJ + HDR, TaggedValue::fixnum(201));
    put_word(&mut buf, OBJ + HDR + 8, TaggedValue::fixnum(202));
    for (index, value) in [301, 302, 303].into_iter().enumerate() {
        put_word(&mut buf, CONST_OFF + index * 8, TaggedValue::fixnum(value));
    }

    assert_eq!(
        walk(&buf, EXTRAS_LEN),
        vec![101, 102, 103, 104, 201, 202, 301, 302, 303],
        "metadata words, extra slots, then constants, each in image order"
    );

    // A flagless header with no extra slots or constants emits nothing:
    // absent metadata flags must not read their (here stale) words.
    header.flags = 0;
    header.n_extra_slots = 0;
    header.const_count = 0;
    write_header(&mut buf, &header);
    assert!(walk(&buf, EXTRAS_LEN).is_empty());
}

#[test]
fn stub_child_walk_refuses_a_short_extras_span() {
    let mut buf = vec![0u8; OBJ + EXTRAS_LEN];
    let mut header: BytecodeExtras = bytemuck::Zeroable::zeroed();
    header.flags = BC_FLAG_HAS_ARGLIST;
    header.arglist_word = TaggedValue::fixnum(101).bits() as u64;
    write_header(&mut buf, &header);

    assert!(
        walk(&buf, HDR - 1).is_empty(),
        "a span shorter than the header must emit no children"
    );
}

#[test]
fn stub_bytecode_equal_hash_matches_materialized_twin() {
    use crate::tagged::bytecode::chunk::ByteCodeFunction;
    use crate::tagged::bytecode::function_slots::{FunctionParams, StackDepth};
    use crate::tagged::header::{
        ByteCodeSlotObjects, LispByteVec, LispValueVec, VecLikeHeader, VecLikeType,
    };
    use crate::tagged::pdump_image::{BC_FLAG_HAS_GNU, stub_bytecode_hash_view};
    use crate::value::LambdaParams;

    let gnu_bytes: &[u8] = &[0x87, 0x08, 0x87];
    let constants = [
        TaggedValue::fixnum(11),
        TaggedValue::fixnum(22),
        TaggedValue::fixnum(33),
    ];
    let extras = [TaggedValue::fixnum(401), TaggedValue::fixnum(402)];
    let env = TaggedValue::fixnum(99);
    let max_stack = 7usize;

    // Build a synthetic mapped ByteCodeObj stub + BytecodeExtras + constants + GNU bytes.
    let gnu_off = CONST_OFF + N_CONST * 8;
    let total_len = gnu_off + gnu_bytes.len();
    let mut aligned_buf = vec![0usize; total_len.div_ceil(std::mem::size_of::<usize>())];
    let buf =
        unsafe { std::slice::from_raw_parts_mut(aligned_buf.as_mut_ptr().cast::<u8>(), total_len) };

    let mut header: BytecodeExtras = bytemuck::Zeroable::zeroed();
    header.max_stack = max_stack as u64;
    header.flags = BC_FLAG_HAS_GNU | BC_FLAG_HAS_ENV;
    header.closure_slot_count = 4;
    header.n_extra_slots = N_EXTRA as u32;
    header.gnu_rel = gnu_off as i64;
    header.gnu_len = gnu_bytes.len() as u64;
    header.env_word = env.bits() as u64;
    header.const_rel = CONST_OFF as i64;
    header.const_count = N_CONST as u32;
    write_header(buf, &header);
    for (idx, val) in extras.iter().enumerate() {
        put_word(buf, OBJ + HDR + idx * 8, *val);
    }
    for (idx, val) in constants.iter().enumerate() {
        put_word(buf, CONST_OFF + idx * 8, *val);
    }
    buf[gnu_off..gnu_off + gnu_bytes.len()].copy_from_slice(gnu_bytes);

    // Populate the ByteCodeObj header + stub ByteCodeFunction in place.
    // Construct unsealed so `from_parts`'s safety precondition holds, then
    // forge the saved-image stub marker via the sanctioned test-only helper.
    let mut stub_fn = unsafe {
        ByteCodeFunction::from_parts(
            0,
            Vec::new(),
            false,
            false,
            LispValueVec::from(Vec::new()),
            StackDepth(0),
            FunctionParams::Named(LambdaParams::simple(vec![])),
            TaggedValue::NIL,
            false,
            None,
            None,
            None,
            None,
            None,
            None,
            EXTRAS_LEN,
            Vec::new(),
        )
    };
    stub_fn.forge_pdump_marker_ops_for_test();
    let obj_ptr = buf.as_mut_ptr().cast::<ByteCodeObj>();
    unsafe {
        std::ptr::addr_of_mut!((*obj_ptr).header).write(VecLikeHeader::new(VecLikeType::ByteCode));
        std::ptr::addr_of_mut!((*obj_ptr).data).write(stub_fn);
        std::ptr::addr_of_mut!((*obj_ptr).slot_objects).write(ByteCodeSlotObjects::EMPTY);
    }
    let stub_ref = unsafe { &*obj_ptr };
    assert!(stub_ref.data.is_pdump_stub());
    let view = unsafe { stub_bytecode_hash_view(obj_ptr, EXTRAS_LEN) }.expect("valid stub view");
    assert_eq!(view.observable_slot_count, 6 + N_EXTRA);
    assert_eq!(view.gnu_bytes, Some(gnu_bytes));
    assert_eq!(view.constants_len, N_CONST);
    assert_eq!(view.env, Some(env));
    assert_eq!(view.max_stack, max_stack as u64);
    assert_eq!(view.extra_slots_len, N_EXTRA);

    let stub_val = unsafe { TaggedValue::from_veclike_ptr(obj_ptr.cast::<VecLikeHeader>()) };
    let stub_hash = crate::value::hash_index::equal_value_hash(stub_val);
    assert!(
        stub_ref.data.is_pdump_stub(),
        "hashing a lazy pdump stub must not materialize it"
    );

    // Build the materialized twin (intentionally differing in `arglist` to prove
    // hashing is invariant to synthesized arglists on materialization).
    let materialized_fn = unsafe {
        ByteCodeFunction::from_parts(
            1,
            Vec::new(),
            false,
            false,
            LispValueVec::from(constants.to_vec()),
            StackDepth(max_stack),
            FunctionParams::Named(LambdaParams::simple(vec![])),
            TaggedValue::T,
            true,
            Some(env),
            None,
            Some(LispByteVec::copy_from_slice(gnu_bytes)),
            None,
            None,
            None,
            4,
            extras.to_vec(),
        )
    };
    let mut materialized_obj = Box::new(ByteCodeObj {
        header: VecLikeHeader::new(VecLikeType::ByteCode),
        data: materialized_fn,
        slot_objects: ByteCodeSlotObjects::EMPTY,
    });
    let materialized_val = unsafe {
        TaggedValue::from_veclike_ptr(
            (&mut *materialized_obj as *mut ByteCodeObj).cast::<VecLikeHeader>(),
        )
    };
    let materialized_hash = crate::value::hash_index::equal_value_hash(materialized_val);

    assert_eq!(
        stub_hash, materialized_hash,
        "lazy pdump stub and materialized twin must produce the exact same equal_value_hash"
    );

    // Clean up manually written stub ByteCodeObj fields before dropping `aligned_buf`.
    unsafe {
        std::ptr::drop_in_place(obj_ptr);
    }
}
