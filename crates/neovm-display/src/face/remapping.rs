use super::{Face, FaceTable, Value, ValueKind, face_symbol_value, normalized_face_name_value};
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// Face remapping (face-remapping-alist support)
// ---------------------------------------------------------------------------

/// A single entry in a remapping specification.
///
/// Corresponds to the CDR of an entry in `face-remapping-alist`:
/// - `(FACE . other-face)`        -> `[RemapFace("other-face")]`
/// - `(FACE . (:attr val ...))`   -> `[RemapAttrs(face)]`
/// - `(FACE . (a b (:k v) ...))`  -> mixed list of face names & attr plists
#[derive(Clone, Debug)]
pub(crate) enum FaceRemapEntry {
    /// Remap to another named face.
    RemapFace(Value),
    /// Inline attribute plist parsed into a `Face`.
    RemapAttrs(Face),
}

/// Parsed form of the buffer-local `face-remapping-alist`.
///
/// Maps original face name -> ordered list of remapping entries.
/// When resolving face `X`, if `X` is in this map the entries replace the
/// original face definition.
#[derive(Clone, Debug, Default)]
pub(crate) struct FaceRemapping {
    map: HashMap<Value, Vec<FaceRemapEntry>>,
    /// Raw Lisp CDRs from `face-remapping-alist`, keyed by exact `eq` face
    /// symbol (first match wins, matching GNU `assq_no_quit` in
    /// `get_lface_attributes`, `src/xfaces.c:2140-2160`).
    raw: HashMap<Value, Value>,
}

impl FaceRemapping {
    /// Create an empty (no remapping) instance.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether there are any remappings.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty() && self.raw.is_empty()
    }

    /// Insert a remapping for the given face name.
    pub fn insert(&mut self, face_name: Value, entries: Vec<FaceRemapEntry>) {
        self.map.insert(face_name, entries);
    }

    /// Look up the remapping entries for a face name.
    pub fn get(&self, face_name: &str) -> Option<&[FaceRemapEntry]> {
        self.map
            .get(&face_symbol_value(face_name))
            .map(|v| v.as_slice())
    }

    /// Look up the raw Lisp remapping specification by exact `eq` key.
    pub fn raw_spec_by_key(&self, key: Value) -> Option<Value> {
        self.raw.get(&key).copied()
    }

    /// Parse `face-remapping-alist` from its Lisp value.
    ///
    /// The alist has the form `((FACE . SPEC) ...)` where SPEC can be:
    /// - A symbol (face name)
    /// - A plist `(:attr val ...)`
    /// - A list of specs `(face1 face2 (:attr val ...) ...)`
    pub fn from_lisp(value: &Value) -> Self {
        Self::from_lisp_with_colors(value, &neomacs_display_protocol::PlatformColorMap::empty())
    }

    /// Parse `face-remapping-alist` from its Lisp value, resolving inline plist
    /// color names through `platform_colors` (GNU `merge_face_ref` /
    /// `load_color`, `src/xfaces.c`).
    pub fn from_lisp_with_colors(
        value: &Value,
        platform_colors: &neomacs_display_protocol::PlatformColorMap,
    ) -> Self {
        use neovm_value::value::list_to_vec;

        let mut remapping = Self::new();

        let Some(alist) = list_to_vec(value) else {
            return remapping;
        };

        for entry in &alist {
            // Each entry is (FACE . SPEC) — a cons cell
            if !entry.is_cons() {
                continue;
            };
            let cell_car = entry.cons_car();
            let cell_cdr = entry.cons_cdr();
            let is_sym = matches!(cell_car.kind(), ValueKind::Symbol(_) | ValueKind::T);
            // GNU `assq_no_quit (face_name, Vface_remapping_alist)` matches the
            // exact Lisp symbol object; first entry wins.
            if is_sym {
                remapping.raw.entry(cell_car).or_insert(cell_cdr);
            }
            let Some(face_name) = normalized_face_name_value(&cell_car) else {
                continue;
            };
            if face_name.is_bare_symbol_named("nil") {
                continue;
            }
            if !is_sym {
                remapping.raw.entry(face_name).or_insert(cell_cdr);
            }

            let entries = Self::parse_remap_spec(&cell_cdr, platform_colors);
            if !entries.is_empty() {
                remapping.map.entry(face_name).or_insert(entries);
            }
        }

        remapping
    }

    /// Parse a single remapping spec (the CDR of an alist entry).
    fn parse_remap_spec(
        spec: &Value,
        platform_colors: &neomacs_display_protocol::PlatformColorMap,
    ) -> Vec<FaceRemapEntry> {
        use neovm_value::value::list_to_vec;

        match spec.kind() {
            // Simple symbol remap: (FACE . other-face)
            ValueKind::Symbol(_) | ValueKind::T | ValueKind::String => {
                if let Some(name) = normalized_face_name_value(spec)
                    && !name.is_bare_symbol_named("nil")
                {
                    return vec![FaceRemapEntry::RemapFace(name)];
                }
                Vec::new()
            }
            ValueKind::Nil => Vec::new(),
            // List form: could be a plist or a list of specs
            ValueKind::Cons => {
                let Some(items) = list_to_vec(spec) else {
                    return Vec::new();
                };
                if items.is_empty() {
                    return Vec::new();
                }

                // Check if it's a plist (starts with keyword)
                if items[0].as_bare_keyword_id().is_some() {
                    let face = Face::from_plist_realized_with_platform(
                        "--remap--",
                        &items,
                        None,
                        platform_colors,
                    );
                    return vec![FaceRemapEntry::RemapAttrs(face)];
                }

                // Otherwise it's a list of specs: (face1 face2 (:k v ...) ...)
                let mut entries = Vec::new();
                for item in &items {
                    match item.kind() {
                        ValueKind::Symbol(_) | ValueKind::T | ValueKind::String => {
                            if let Some(name) = normalized_face_name_value(item)
                                && !name.is_bare_symbol_named("nil")
                            {
                                entries.push(FaceRemapEntry::RemapFace(name));
                            }
                        }
                        ValueKind::Cons => {
                            if let Some(sub_items) = list_to_vec(item)
                                && sub_items.first().is_some_and(|v| v.is_bare_keyword())
                            {
                                let face = Face::from_plist_realized_with_platform(
                                    "--remap--",
                                    &sub_items,
                                    None,
                                    platform_colors,
                                );
                                entries.push(FaceRemapEntry::RemapAttrs(face));
                            }
                        }
                        _ => {}
                    }
                }
                entries
            }
            _ => Vec::new(),
        }
    }
}

/// Named queries resolve inheritance and start with the default face.
/// Text-face layers contribute only specified attributes to their caller's
/// existing base. Both modes share remapping precedence and recursion.
#[derive(Clone, Copy)]
enum RemappingBase {
    DefaultAndInherited,
    SpecifiedOnly,
}

/// Stage-4 W5/E13 upper extension trait over the eval-owned type.
#[doc(hidden)]
pub trait FaceTableRemappingExt {
    fn resolve_with_remapping(&self, name: &str, remapping: &FaceRemapping) -> Face;

    fn merge_faces_with_remapping(&self, face_names: &[&str], remapping: &FaceRemapping) -> Face;

    fn resolve_remapped(
        &self,
        name: &str,
        remapping: &FaceRemapping,
        seen: &mut HashSet<Value>,
        depth: usize,
        base: RemappingBase,
    ) -> Face;
}

impl FaceTableRemappingExt for FaceTable {
    /// Resolve a named face with GNU's highest-priority-first remapping list.
    fn resolve_with_remapping(&self, name: &str, remapping: &FaceRemapping) -> Face {
        self.resolve_remapped(
            name,
            remapping,
            &mut HashSet::new(),
            0,
            RemappingBase::DefaultAndInherited,
        )
    }

    /// Overlay named text faces on the remapped default face. The caller's
    /// text-face order is preserved; each individual remapping uses GNU's
    /// highest-priority-first order.
    fn merge_faces_with_remapping(&self, face_names: &[&str], remapping: &FaceRemapping) -> Face {
        let mut result = self.resolve_with_remapping("default", remapping);
        for name in face_names {
            let resolved = self.resolve_remapped(
                name,
                remapping,
                &mut HashSet::new(),
                0,
                RemappingBase::SpecifiedOnly,
            );
            result = result.merge(&resolved);
        }
        result
    }

    fn resolve_remapped(
        &self,
        name: &str,
        remapping: &FaceRemapping,
        seen: &mut HashSet<Value>,
        depth: usize,
        base: RemappingBase,
    ) -> Face {
        if depth > 20 {
            return Face::new(name);
        }
        let key = face_symbol_value(name);
        if !seen.contains(&key)
            && let Some(entries) = remapping.get(name)
        {
            seen.insert(key);
            let mut result = match base {
                RemappingBase::DefaultAndInherited => self.resolve("default"),
                RemappingBase::SpecifiedOnly => Face::new(name),
            };
            // GNU xfaces.c merge_face_ref merges the tail first: the first
            // entry wins, and a trailing self-reference supplies the original
            // definition without overwriting higher-priority relative heights.
            for entry in entries.iter().rev() {
                let contribution = match entry {
                    FaceRemapEntry::RemapFace(target) => {
                        let Some(target_name) = target.as_bare_symbol_name() else {
                            continue;
                        };
                        self.resolve_remapped(target_name, remapping, seen, depth + 1, base)
                    }
                    FaceRemapEntry::RemapAttrs(attrs) => attrs.clone(),
                };
                result = result.merge(&contribution);
            }
            seen.remove(&key);
            return result;
        }
        match base {
            RemappingBase::DefaultAndInherited => self.resolve_depth(name, 0),
            RemappingBase::SpecifiedOnly => self
                .faces
                .map
                .get(&key)
                .cloned()
                .unwrap_or_else(|| Face::new(name)),
        }
    }
}

// The default bodies above are the implementation; this binds them to the
// upper-layer type that owns the state.
