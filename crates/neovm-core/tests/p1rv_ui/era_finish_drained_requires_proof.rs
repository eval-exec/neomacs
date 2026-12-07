use neovm_core::emacs_core::eval::WorldEra as ParallelHeapEra;

fn finish_without_proof(era: ParallelHeapEra<'static>) {
    let _ = era.finish_drained(());
}

fn main() {}
