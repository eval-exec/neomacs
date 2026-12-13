//! Face system facade (stage-4 W2/E5 FT-1).
//!
//! The face data vocabulary, merge/parse logic and tables moved verbatim to
//! `emacs_core::eval::data::face`; this module re-exports them at the old
//! `crate::face::*` paths and keeps the display-side realization, remapping
//! and dump submodules above.

mod dump_codes;
pub mod realization;
pub(crate) mod remapping;
use neovm_value::value::{Value, ValueKind};
#[cfg(test)]
pub(crate) use remapping::FaceRemapEntry;
pub(crate) use remapping::FaceRemapping;

pub use neovm_eval::emacs_core::eval::data::face::*;

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
#[path = "face/tests/face_test.rs"]
mod tests;

#[cfg(test)]
#[path = "face/tests/color_specifications_test.rs"]
mod color_specifications_tests;

#[cfg(test)]
#[path = "face/tests/producer_identity_test.rs"]
mod producer_identity_tests;
