use neovm_core::tagged::gc::OwnerReservesDrained;

#[path = "../thread_safety_ui/support/thread_bounds.rs"]
mod thread_bounds;
use thread_bounds::ThreadTransfer;

fn transfer(drained: OwnerReservesDrained) {
    ThreadTransfer::<OwnerReservesDrained>::transfer(drained);
}

fn main() {}
