//! GNU `face-font-rescale-alist` captured as typed font-open policy.
//!
//! GNU reads the alist live inside `font_rescale_ratio` (`src/font.c`) while
//! it scores candidates and while it opens the selected entity. Neomacs
//! resolves fonts in the layout engine, where no evaluator exists, so the Lisp
//! boundary captures the current binding into these rules and the engine
//! applies them to an entity that is being opened. The capture is a per-open
//! value: it is never stored in a process global, so a `let`-bound alist or a
//! parallel VM thread keeps the binding GNU would read.
//!
//! The ratio belongs to the open, not to the font cache's identity: an entity
//! that is already open keeps the size it was opened at. GNU's
//! `face-font-rescale-alist` change therefore does not invalidate realized
//! faces or FRAME_FONT (`src/xfaces.c:realize_default_face` reuses the frame
//! font object); only a later `font_open_for_lface`, or a face that
//! `clear-face-cache` makes realize again, observes the new rules.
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

use neovm_value::display_vocab::{
    FONT_SPEC_TAG, FontSlant, FontWeight, FontWidth, is_tagged_font_vector,
};
use neovm_value::heap_types::LispString;
use neovm_value::intern::{SymId, resolve_sym};
use neovm_value::value::{Value, ValueKind};

use super::fontset_state::StoredFontSize;

/// How one `face-font-rescale-alist` key decides that a candidate matches.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FontRescaleMatcher {
    /// GNU string key: an Emacs regexp matched against the entity's folded
    /// XLFD name. The bytes and multibyteness are the Lisp string's, so a
    /// raw-byte pattern keeps its bytes.
    Pattern { bytes: Vec<u8>, multibyte: bool },
    /// GNU font-spec key: `font-match-p (spec, entity)`.
    Spec(FontRescaleSpec),
}

/// Every slot GNU `font_match_p` reads from a font-spec key
/// (`src/font.c:2433-2518`).
///
/// The name slots compare with `eq`, the style and size slots must score
/// zero, and `:lang`, `:script` and `:otf` are answered only by an opened font
/// object. `font_rescale_ratio` passes an entity, so a key carrying one of
/// those never matches; the engine's entity view fails closed on them.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FontRescaleSpec {
    pub foundry: Option<SymId>,
    pub family: Option<SymId>,
    pub adstyle: Option<SymId>,
    pub registry: Option<SymId>,
    pub weight: Option<FontWeight>,
    pub slant: Option<FontSlant>,
    pub width: Option<FontWidth>,
    pub size: Option<StoredFontSize>,
    pub dpi: Option<i64>,
    pub avgwidth: Option<i64>,
    /// A non-nil `:lang` extra; an entity carries none.
    pub lang: bool,
    /// A non-nil `:script` extra; `font_match_p` needs `FONT_OBJECT_P (font)`.
    pub script: bool,
    /// A non-nil `:otf` extra; `font_open_for_lface` passes an entity.
    pub otf: bool,
}

impl FontRescaleSpec {
    fn from_font_vector(items: &[Value]) -> Self {
        let name = |prop: &str| font_vector_prop(items, prop).and_then(intern_font_name_value);
        let present =
            |prop: &str| font_vector_prop(items, prop).is_some_and(|value| !value.is_nil());
        Self {
            foundry: name("foundry"),
            family: name("family"),
            adstyle: name("adstyle"),
            registry: name("registry"),
            weight: font_vector_prop(items, "weight")
                .and_then(value_text)
                .and_then(|weight| FontWeight::from_symbol(&weight)),
            slant: font_vector_prop(items, "slant")
                .and_then(value_text)
                .and_then(|slant| FontSlant::from_symbol(&slant)),
            width: font_vector_prop(items, "width")
                .and_then(value_text)
                .and_then(|width| FontWidth::from_symbol(&width)),
            size: parse_stored_font_size(items),
            dpi: font_vector_prop(items, "dpi").and_then(|value| value.as_fixnum()),
            avgwidth: font_vector_prop(items, "avgwidth").and_then(|value| value.as_fixnum()),
            lang: present("lang"),
            script: present("script"),
            otf: present("otf"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontRescaleRule {
    pub matcher: FontRescaleMatcher,
    pub ratio: f64,
}

/// One capture of `face-font-rescale-alist`, shared by a single open request.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FontRescaleRules {
    rules: Vec<FontRescaleRule>,
}

impl FontRescaleRules {
    /// Build rules from parsed entries. Production code uses
    /// [`Self::capture`]; this exists for the engine's unit rows, which have no
    /// evaluator.
    #[doc(hidden)]
    pub fn new(rules: Vec<FontRescaleRule>) -> Self {
        Self { rules }
    }

    /// Parse the alist VALUE exactly as `font_rescale_ratio` reads it.
    pub fn capture(value: Value) -> Self {
        Self {
            rules: parse_rules(value),
        }
    }

    pub fn rules(&self) -> &[FontRescaleRule] {
        &self.rules
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Reflexive bit-exact equality (comparing `f64::to_bits` so `NaN` ratios
    /// preserve `Eq` reflexivity in cache stamps).
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.rules.len() == other.rules.len()
            && self
                .rules
                .iter()
                .zip(&other.rules)
                .all(|(a, b)| a.matcher == b.matcher && a.ratio.to_bits() == b.ratio.to_bits())
    }

    /// Returns `true` when `value` is a proper string-pattern alist whose
    /// entries match `self.rules` 1-to-1 in order with identical byte/multibyte
    /// patterns and bit-identical float ratios.
    ///
    /// Inspecting the live cons chain directly makes the cached `Arc` immune to
    /// in-place `setcar`/`setcdr` mutations while avoiding all heap allocation
    /// for the common default `'(("-cdac$" . 1.3))` and user string-pattern
    /// rescale alists.
    fn matches_pattern_alist(&self, mut tail: Value) -> bool {
        for rule in &self.rules {
            let FontRescaleMatcher::Pattern { bytes, multibyte } = &rule.matcher else {
                return false;
            };
            if !tail.is_cons() {
                return false;
            }
            let entry = tail.cons_car();
            if !entry.is_cons() {
                return false;
            }
            let key = entry.cons_car();
            let Some(ratio) = entry.cons_cdr().as_float() else {
                return false;
            };
            if ratio.to_bits() != rule.ratio.to_bits() {
                return false;
            }
            let Some(string) = key.as_lisp_string() else {
                return false;
            };
            if string.is_multibyte() != *multibyte || string.as_bytes() != bytes.as_slice() {
                return false;
            }
            tail = tail.cons_cdr();
        }
        tail.is_nil()
    }
}

#[inline]
fn face_font_rescale_alist_sym() -> SymId {
    static SYM: std::sync::OnceLock<SymId> = std::sync::OnceLock::new();
    *SYM.get_or_init(|| neovm_value::intern::intern("face-font-rescale-alist"))
}

/// Capture the live `face-font-rescale-alist` binding for one open request.
///
/// This is the only production constructor: the value is the caller's current
/// binding, so a thread's `let` binding is not visible to another thread's
/// open, exactly as GNU's dynamically bound variable is per thread.
pub fn capture_face_font_rescale_rules(
    eval: &crate::emacs_core::eval::Context,
) -> FontRescaleRules {
    let value = eval
        .builtin_var_value(face_font_rescale_alist_sym())
        .unwrap_or(Value::NIL);
    FontRescaleRules::capture(value)
}

/// Capture the live `face-font-rescale-alist` binding as a shared [`std::sync::Arc`],
/// reusing one process-wide empty instance whenever the variable is `nil` or
/// parses to no rules, and reusing a per-thread cached `Arc` when the live
/// string-pattern alist matches structurally (so downstream `Arc::ptr_eq`
/// caches stay warm with zero per-call allocation while remaining 100% immune
/// to `let`-bindings and in-place `setcar`/`setcdr` mutations).
pub fn capture_face_font_rescale_rules_arc(
    eval: &crate::emacs_core::eval::Context,
) -> std::sync::Arc<FontRescaleRules> {
    static EMPTY: std::sync::OnceLock<std::sync::Arc<FontRescaleRules>> =
        std::sync::OnceLock::new();
    thread_local! {
        static LAST_PATTERN_ALIST: std::cell::RefCell<Option<std::sync::Arc<FontRescaleRules>>> =
            const { std::cell::RefCell::new(None) };
    }
    let empty = || {
        std::sync::Arc::clone(
            EMPTY.get_or_init(|| std::sync::Arc::new(FontRescaleRules::default())),
        )
    };
    let Some(value) = eval.builtin_var_value(face_font_rescale_alist_sym()) else {
        return empty();
    };
    if value.is_nil() {
        return empty();
    }
    if let Some(cached) = LAST_PATTERN_ALIST.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|rules| rules.matches_pattern_alist(value))
            .map(std::sync::Arc::clone)
    }) {
        return cached;
    }
    let captured = FontRescaleRules::capture(value);
    if captured.is_empty() {
        empty()
    } else {
        let arc = std::sync::Arc::new(captured);
        if arc.matches_pattern_alist(value) {
            LAST_PATTERN_ALIST.with(|slot| {
                *slot.borrow_mut() = Some(std::sync::Arc::clone(&arc));
            });
        }
        arc
    }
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
                    ValueKind::Veclike(_) if is_tagged_font_vector(&key, FONT_SPEC_TAG) => {
                        key.as_vector_data().map(|items| {
                            FontRescaleMatcher::Spec(FontRescaleSpec::from_font_vector(
                                &items.to_vec(),
                            ))
                        })
                    }
                    _ => None,
                };
                if let Some(matcher) = matcher {
                    rules.push(FontRescaleRule { matcher, ratio });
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

/// A tagged font vector's value for PROP, accepting `:family` and `family`.
fn font_vector_prop<'a>(items: &'a [Value], prop: &str) -> Option<&'a Value> {
    let prop = prop.trim_start_matches(':');
    let mut index = 1usize;
    while index + 1 < items.len() {
        let key = match items[index].kind() {
            ValueKind::Symbol(id) => resolve_sym(id).trim_start_matches(':'),
            _ => {
                index += 2;
                continue;
            }
        };
        if key == prop {
            return Some(&items[index + 1]);
        }
        index += 2;
    }
    None
}

/// Intern a font name slot: string values keep their real Emacs bytes, symbol
/// values are already interned (`font_intern_prop`).
fn intern_font_name_value(value: &Value) -> Option<SymId> {
    match value.kind() {
        ValueKind::String => value
            .as_lisp_string()
            .map(neovm_value::intern::intern_lisp_string),
        ValueKind::Symbol(id) => Some(id),
        _ => None,
    }
}

fn value_text(value: &Value) -> Option<String> {
    match value.kind() {
        ValueKind::String => value.as_lisp_string().map(|text| {
            text.as_utf8_str()
                .map(str::to_owned)
                .unwrap_or_else(|| neovm_value::emacs_char::to_utf8_lossy(text.as_bytes()))
        }),
        ValueKind::Symbol(id) => Some(resolve_sym(id).to_string()),
        _ => None,
    }
}

/// GNU `font_pixel_size` (`src/font.c`): a fixnum is pixels, a float is points
/// with the spec's optional integer `:dpi`.
fn parse_stored_font_size(items: &[Value]) -> Option<StoredFontSize> {
    let size = font_vector_prop(items, "size")?;
    if size.is_nil() {
        return None;
    }
    if let Some(pixels) = size.as_fixnum() {
        return Some(StoredFontSize::Pixels(pixels));
    }
    let points = size.as_float()?;
    let dpi = font_vector_prop(items, "dpi").and_then(|value| value.as_fixnum());
    Some(StoredFontSize::Points {
        bits: points.to_bits(),
        dpi,
    })
}

#[cfg(test)]
#[path = "font_rescale_test.rs"]
mod tests;
