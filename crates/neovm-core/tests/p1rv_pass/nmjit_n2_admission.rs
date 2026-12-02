//! These are the product types, not the standalone N1 sketches.
use neovm_core::emacs_core::eval::WorldEra as ParallelHeapEra;
use neovm_core::tagged::gc::{Gen1Admission, MutatorPermit, RegistrationError};

fn preserve<'heap>(admission: Gen1Admission<'heap>) -> Gen1Admission<'heap> {
    admission
}

fn borrow<'loan, 'heap>(admission: &'loan Gen1Admission<'heap>) -> &'loan Gen1Admission<'heap> {
    admission
}

fn register<'era, 'heap>(
    era: &'era ParallelHeapEra<'heap>,
) -> Result<MutatorPermit<'era>, RegistrationError> {
    era.register(1, 1)
}

pub fn main() {
    let _ = preserve;
    let _ = borrow;
    let _ = register;
}
