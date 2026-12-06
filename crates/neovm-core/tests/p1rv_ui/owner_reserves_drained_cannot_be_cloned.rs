use neovm_core::tagged::gc::OwnerReservesDrained;

fn duplicate(drained: OwnerReservesDrained) {
    let second = drained.clone();
    drop((drained, second));
}

fn main() {}
