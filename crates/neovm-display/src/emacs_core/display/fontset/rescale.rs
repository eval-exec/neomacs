//! GNU `face-font-rescale-alist` policy, re-exported from the evaluator crate.
//!
//! The policy is captured as a per-open value at the Lisp boundary (see
//! `neovm_eval::emacs_core::eval::data::font_rescale`): GNU reads the
//! dynamically bound alist inside `font_rescale_ratio` (`src/font.c`) while it
//! scores candidates and while it opens the selected entity. Keeping the
//! capture in the evaluator crate lets every open request (frame font, face
//! realization, fontset entry, `font-at`, and the encoded host hop) carry the
//! caller's binding instead of consulting a process-global snapshot.
//!
//! The ratio belongs to the open, not to the font cache's identity: an entity
//! that is already open keeps the size it was opened at. A change to the
//! variable invalidates nothing by itself; a face that `clear-face-cache`
//! makes realize again observes the new rules, while FRAME_FONT is reused for
//! the default face (`src/xfaces.c:realize_default_face`).

pub use neovm_eval::emacs_core::eval::data::font_rescale::{
    FontRescaleMatcher, FontRescaleRule, FontRescaleRules, FontRescaleSpec,
    capture_face_font_rescale_rules, capture_face_font_rescale_rules_arc, rescale_pattern_string,
};
