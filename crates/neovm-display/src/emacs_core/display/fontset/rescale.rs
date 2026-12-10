//! GNU `face-font-rescale-alist` as one captured font-selection input.
//!
//! GNU reads this alist live inside `font_rescale_ratio` (`src/font.c`) while
//! it scores candidates and while it opens the selected entity.  Neomacs
//! resolves fonts in the layout engine, where no evaluator exists, so the Lisp
//! boundary captures the alist into typed rules here and the engine applies
//! them to every candidate entity.
//!
//! The ratio belongs to the *open*, not to the selection's identity: an
//! entity that is already open keeps the size it was opened at.  GNU's
//! `face-font-rescale-alist` change therefore does not invalidate realized
//! faces or FRAME_FONT (`src/xfaces.c:realize_default_face` reuses the frame
//! font object); only a later `font_open_for_lface` observes the new rules.
//! The capture advances its own generation so callers can observe a change,
//! but no font cache is keyed by it.
//!
//! The capture mirrors `font_rescale_ratio` exactly:
//!
//! - `(REGEXP . RATIO)`: `REGEXP` is matched case-insensitively against
//!   `font-xlfd-name` of the candidate entity, with wildcards folded
//!   (`Ffont_xlfd_name (entity, nil, Qt)`).
//! - `(FONT-SPEC . RATIO)`: `font-match-p` of the spec against the entity.
//! - Entries whose key is neither a string nor a font-spec, and entries whose
//!   ratio is not a float, are ignored (`font_rescale_ratio` only accepts
//!   `FLOATP` ratios).
//!
//! The first matching entry wins, in alist order.

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::fontset_state::StoredFontSpec;
use neovm_value::heap_types::LispString;
use neovm_value::value::{Value, ValueKind};
use std::sync::{Arc, OnceLock, RwLock};

/// How one `face-font-rescale-alist` key decides that a candidate matches.
#[derive(Clone, Debug, PartialEq)]
pub enum FontRescaleMatcher {
    /// GNU string key: an Emacs regexp matched against the entity's folded
    /// XLFD name.  The bytes and multibyteness are the Lisp string's, so a
    /// raw-byte pattern keeps its bytes.
    Pattern { bytes: Vec<u8>, multibyte: bool },
    /// GNU font-spec key: `font-match-p (spec, entity)`.
    Spec(StoredFontSpec),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FontRescaleRule {
    pub matcher: FontRescaleMatcher,
    pub ratio: f32,
}

/// The current rules and the generation that identifies them.
#[derive(Clone, Debug, PartialEq)]
pub struct FontRescaleRules {
    generation: u64,
    rules: Arc<[FontRescaleRule]>,
}

impl Default for FontRescaleRules {
    fn default() -> Self {
        Self {
            generation: 0,
            rules: Arc::from(Vec::new()),
        }
    }
}

impl FontRescaleRules {
    /// One revision of RULES. The refresh path is the production constructor;
    /// this exists for the engine's unit rows, which cannot evaluate Lisp.
    #[doc(hidden)]
    pub fn new(generation: u64, rules: Vec<FontRescaleRule>) -> Self {
        Self {
            generation,
            rules: rules.into(),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn rules(&self) -> &[FontRescaleRule] {
        &self.rules
    }
}

fn rules_slot() -> &'static RwLock<Arc<FontRescaleRules>> {
    static RULES: OnceLock<RwLock<Arc<FontRescaleRules>>> = OnceLock::new();
    RULES.get_or_init(|| RwLock::new(Arc::new(FontRescaleRules::default())))
}

/// The rules every font selection must apply.
pub fn face_font_rescale_rules() -> Arc<FontRescaleRules> {
    rules_slot()
        .read()
        .map(|slot| Arc::clone(&slot))
        .unwrap_or_default()
}

/// Re-read `face-font-rescale-alist` from EVAL.
///
/// Called at every evaluator-side font-selection boundary (`font-at`, a frame
/// layout attempt) so the engine sees GNU's live value.  Rebuilding only when
/// the parsed rules differ keeps a README-sized alist from re-capturing on
/// every redisplay, while an in-place alist mutation is still observed
/// because the parse, not the cons identity, is compared.
///
/// Returns whether the captured rules changed.  That answer is diagnostic:
/// no font cache uses it, because GNU's opened fonts keep their size and only
/// a new `font_open_for_lface` reads the variable.
pub fn refresh_face_font_rescale_rules(eval: &mut Context) -> bool {
    let value = eval
        .builtin_var_value_by_name("face-font-rescale-alist")
        .unwrap_or(Value::NIL);
    let parsed: Arc<[FontRescaleRule]> = parse_rules(value).into();
    let Ok(mut slot) = rules_slot().write() else {
        return false;
    };
    if slot.rules == parsed {
        return false;
    }
    let generation = slot.generation.wrapping_add(1);
    *slot = Arc::new(FontRescaleRules {
        generation,
        rules: parsed,
    });
    true
}

fn parse_rules(mut tail: Value) -> Vec<FontRescaleRule> {
    let mut rules = Vec::new();
    while tail.is_cons() {
        let entry = tail.cons_car();
        if entry.is_cons() {
            let key = entry.cons_car();
            let ratio = entry.cons_cdr().as_float();
            if let Some(ratio) = ratio {
                let matcher = match key.kind() {
                    ValueKind::String => {
                        key.as_lisp_string()
                            .map(|text| FontRescaleMatcher::Pattern {
                                bytes: text.as_bytes().to_vec(),
                                multibyte: text.is_multibyte(),
                            })
                    }
                    ValueKind::Veclike(_) if crate::emacs_core::font::is_font_spec(&key) => {
                        key.as_vector_data().map(|items| {
                            // The rule is captured outside set-fontset-font, so
                            // there is no live `script-representative-chars`
                            // here; `font_match_p` then needs the spec's own
                            // `:script` value only.
                            FontRescaleMatcher::Spec(super::parse_font_vector(
                                &items.to_vec(),
                                None,
                            ))
                        })
                    }
                    _ => None,
                };
                if let Some(matcher) = matcher {
                    rules.push(FontRescaleRule {
                        matcher,
                        ratio: ratio as f32,
                    });
                }
            }
        }
        tail = tail.cons_cdr();
    }
    rules
}

/// Build the Lisp string a captured regexp pattern matches with.
pub fn rescale_pattern_string(bytes: &[u8], multibyte: bool) -> LispString {
    if multibyte {
        LispString::from_emacs_bytes(bytes.to_vec())
    } else {
        LispString::from_unibyte(bytes.to_vec())
    }
}
