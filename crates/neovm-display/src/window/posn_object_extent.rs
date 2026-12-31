//! Reads what GNU reports for a drawn terminal position; see
//! `emacs_core::eval::data::posn_object_extent`.

pub use neovm_eval::emacs_core::eval::data::posn_object_extent::retained_posn_extent;

#[cfg(test)]
#[path = "tests/posn_object_extent_test.rs"]
mod tests;
