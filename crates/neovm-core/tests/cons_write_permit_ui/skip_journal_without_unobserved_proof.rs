use neovm_core::tagged::mutate::UnobservedConsProof;

fn forge_proof<'a>() -> UnobservedConsProof<'a> {
    UnobservedConsProof {
        store_addr: 0,
        cell_bits: 0,
        _store: std::marker::PhantomData,
    }
}

fn main() {
    let _ = forge_proof();
}
