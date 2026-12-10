use neovm_core::tagged::gc::HeapIdentity;
use neovm_core::tagged::mutate::{
    ConsPrepareDecision, ConsSlot, ConsWriteSink, ConsWriteSinkVtable, ConsWriteTicket,
};
use std::ptr::NonNull;

unsafe extern "C" fn prepare(_: NonNull<()>, _: usize, _: ConsSlot) -> ConsPrepareDecision {
    ConsPrepareDecision::Unwatched
}
unsafe extern "C" fn premark(_: NonNull<()>, _: usize, _: ConsSlot, _: ConsWriteTicket) {}
unsafe extern "C" fn publish(_: NonNull<()>, _: usize, _: ConsSlot, _: ConsWriteTicket) {}
unsafe extern "C" fn cancel(_: NonNull<()>, _: ConsWriteTicket) {}
unsafe extern "C" fn bump(_: NonNull<()>, _: usize, _: ConsSlot) {}
unsafe extern "C" fn complete(_: NonNull<()>, _: usize, _: ConsSlot) {}

static VTABLE: ConsWriteSinkVtable = ConsWriteSinkVtable {
    prepare,
    premark,
    publish,
    cancel,
    bump_overflow: bump,
    complete_overflow: complete,
};

fn try_forge_bound_sink(id: HeapIdentity) {
    let sink = ConsWriteSink::new(id, 1, &VTABLE, NonNull::dangling());
    let _ = neovm_value::tagged::cons_cell::sink::BoundConsWriteSink::from_validated(sink);
}

fn main() {}
