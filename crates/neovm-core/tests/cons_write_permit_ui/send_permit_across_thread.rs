use neovm_core::tagged::mutate::ConsWritePermit;

#[path = "../thread_safety_ui/support/thread_bounds.rs"]
mod thread_bounds;
use thread_bounds::ThreadTransfer;

fn transfer(permit: ConsWritePermit<'static>) {
    ThreadTransfer::<ConsWritePermit<'static>>::transfer(permit);
}

fn main() {}
