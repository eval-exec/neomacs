//! C4 Architecture guard: every production `Map`/`Set` keyed by or storing
//! `SymId` in a struct, enum, static, or `thread_local!` must be explicitly
//! audited with a [`SymIdTablePolicy`] (`Traced`, `EvictedOnRelease`,
//! `CanonicalOnly`, or `TransientOrSnapshot`).
//!
//! When uninterned symbols are reclaimed and their `SymId` slots reused (#955),
//! an unaudited `SymId`-keyed side table can either leave a live uninterned
//! symbol unmarked or alias a recycled `SymId` onto stale state from a dead
//! symbol. This fail-closed `syn` AST guard rejects both:
//! - any newly introduced `SymId` map/set field or static absent from
//!   [`AUDITED_SYMID_MAPS`], and
//! - any stale manifest entry that no longer exists in production source.

use std::collections::BTreeSet;

use syn::visit::{self, Visit};

use super::architecture_production_source_roots::production_source_files;

const MAP_OR_SET_TYPES: [&str; 9] = [
    "HashMap",
    "FxHashMap",
    "BTreeMap",
    "HashSet",
    "FxHashSet",
    "BTreeSet",
    "IndexMap",
    "IndexSet",
    "DashMap",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
enum SymIdTablePolicy {
    /// Its `SymId` keys/values are emitted into `marked_symbols` by `trace_roots`
    /// or `collect_*_gc_roots`.
    Traced,
    /// Symbol-owned attachment or cache whose entries for released `SymId`s are
    /// evicted on release or invalidated before reuse.
    EvictedOnRelease,
    /// Only ever stores canonical/interned or permanent `SymId`s (never
    /// collectable uninterned symbols).
    CanonicalOnly,
    /// Non-GC snapshot, serialization image, derived index backed by a traced
    /// Lisp structure, GC-internal mark log, or non-`Context` helper/diagnostic.
    TransientOrSnapshot,
}

#[derive(Clone, Copy, Debug)]
struct AuditedSymIdMap {
    crate_dir: &'static str,
    relative: &'static str,
    owner: &'static str,
    field: &'static str,
    #[allow(dead_code)]
    policy: SymIdTablePolicy,
}

/// Complete audited manifest of production struct/enum/static `Map`/`Set`
/// containers referencing `SymId`.
const AUDITED_SYMID_MAPS: &[AuditedSymIdMap] = &[
    // neovm-display
    AuditedSymIdMap {
        crate_dir: "neovm-display",
        relative: "emacs_core/display/window_cmds/mod.rs",
        owner: "ParsedGuiFrameParams",
        field: "all",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-display",
        relative: "emacs_core/display/xdisp/mode_line_symbols.rs",
        owner: "Names",
        field: "Hashed.0",
        policy: SymIdTablePolicy::CanonicalOnly,
    },
    // neovm-edit
    AuditedSymIdMap {
        crate_dir: "neovm-edit",
        relative: "buffer/buffer.rs",
        owner: "LocalVariableBindings",
        field: "index",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        // Derived refcount index of `'category` symbols currently present on
        // attached overlays; every referenced symbol is traced via the owning
        // buffer's attached overlay plists and removed on detach/evaporate/put/clear.
        crate_dir: "neovm-edit",
        relative: "buffer/overlay_index.rs",
        owner: "OverlayIndexCore",
        field: "category_symbols",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-edit",
        relative: "emacs_core/editing/mode/mod.rs",
        owner: "ModeRegistry",
        field: "major_modes",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-edit",
        relative: "emacs_core/editing/mode/mod.rs",
        owner: "ModeRegistry",
        field: "minor_modes",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-edit",
        relative: "emacs_core/editing/mode/mod.rs",
        owner: "ModeRegistry",
        field: "custom_variables",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-edit",
        relative: "emacs_core/editing/mode/mod.rs",
        owner: "ModeRegistry",
        field: "custom_groups",
        policy: SymIdTablePolicy::Traced,
    },
    // neovm-eval
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/advice/mod.rs",
        owner: "VariableWatcherList",
        field: "watchers",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/autoload/mod.rs",
        owner: "AutoloadManager",
        field: "entries",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/autoload/mod.rs",
        owner: "AutoloadManager",
        field: "obsolete_functions",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/autoload/mod.rs",
        owner: "AutoloadManager",
        field: "obsolete_variables",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/native/builtins/fringe_bitmap.rs",
        owner: "FringeBitmapRegistry",
        field: "user_bitmaps",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/lisp/native/builtins/fringe_bitmap.rs",
        owner: "FringeBitmapRegistry",
        field: "by_index",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/bytecode/vm.rs",
        owner: "thread_local",
        field: "SUBR_COUNTS",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/debug/mod.rs",
        owner: "DebugState",
        field: "debug_on_entry",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/debug/mod.rs",
        owner: "DocStore",
        field: "function_docs",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/debug/mod.rs",
        owner: "DocStore",
        field: "variable_docs",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/admission.rs",
        owner: "AdmissionPlan",
        field: "indices",
        policy: SymIdTablePolicy::CanonicalOnly,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/cconv_shape.rs",
        owner: "FactsBuilder",
        field: "index",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/abbrev.rs",
        owner: "AbbrevManager",
        field: "tables",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face.rs",
        owner: "FrameFontQueryCache",
        field: "face_fonts",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face_registry.rs",
        owner: "FaceAttrState",
        field: "selected_created",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face_registry.rs",
        owner: "FaceAttrState",
        field: "selected_overrides",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face_registry.rs",
        owner: "FaceAttrState",
        field: "defaults_overrides",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face_registry.rs",
        owner: "FaceAttrState",
        field: "created_lisp_faces",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/face_registry.rs",
        owner: "FaceAttrState",
        field: "created_face_ids",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/data/minibuffer.rs",
        owner: "MinibufferHistory",
        field: "histories",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/interactive_registry.rs",
        owner: "WhereIsReverseIndex",
        field: "remapping_by_command",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/interactive_registry.rs",
        owner: "InteractiveRegistry",
        field: "specs",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/interactive_registry.rs",
        owner: "InteractiveRegistry",
        field: "heap_specs",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/mod.rs",
        owner: "Context",
        field: "active_variable_watchers",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/mod.rs",
        owner: "Context",
        field: "named_call_cache",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/parallel_exec/owner_ports.rs",
        owner: "OwnerCode",
        field: "primitive_arms",
        policy: SymIdTablePolicy::CanonicalOnly,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/world.rs",
        owner: "World",
        field: "active_variable_watchers",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/world.rs",
        owner: "WorldStorageBuilder",
        field: "active_variable_watchers",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/eval/world.rs",
        owner: "ReadyWorld",
        field: "active_variable_watchers",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/jit/cache/source_detachment.rs",
        owner: "DetachedSourceCache",
        field: "inline_deps",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/jit/cache/source_detachment.rs",
        owner: "DetachedSourceCache",
        field: "inline_evictions",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/jit/cache.rs",
        owner: "thread_local",
        field: "INLINE_DEPS",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/jit/cache.rs",
        owner: "thread_local",
        field: "INLINE_EVICTIONS",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-eval",
        relative: "emacs_core/runtime/jit/stats/epoch.rs",
        owner: "thread_local",
        field: "FN_REDEFINED",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    // neovm-text
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/ccl/mod.rs",
        owner: "CclRegistry",
        field: "programs",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/ccl/mod.rs",
        owner: "CclRegistry",
        field: "code_conversion_maps",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "charsets",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "bindings",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "aliases",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "iso_charset_table",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "published_names",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "iso2022_members",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "coding_iso2022_epochs",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/charset/mod.rs",
        owner: "CharsetRegistry",
        field: "coding_iso2022_members",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/codec_view.rs",
        owner: "CodingAttrs",
        field: "properties",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/mod.rs",
        owner: "CodingLookupCache",
        field: "base",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/mod.rs",
        owner: "CodingLookupCache",
        field: "eol_type",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/mod.rs",
        owner: "CodingLookupCache",
        field: "coding_type",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/mod.rs",
        owner: "CodingAttrsSnapshot",
        field: "properties",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/mod.rs",
        owner: "CodingSystemMetadata",
        field: "properties",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/coding/registry.rs",
        owner: "CodingRegistry",
        field: "bindings",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "emacs_core/text/treesit/mod.rs",
        owner: "TreeSitterManager",
        field: "loaded_languages",
        policy: SymIdTablePolicy::Traced,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-text",
        relative: "encoding.rs",
        owner: "CodingSystemInfo",
        field: "properties",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
    // neovm-value
    // Moved with the map into `CanonicalIndex`. Still inserted only when
    // `canonical` is true (`insert_published` / `insert_restored`);
    // `remove_published` drops the name. Uninterned ids are not stored.
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/canonical_index.rs",
        owner: "CanonicalIndex",
        field: "canonical_by_name",
        policy: SymIdTablePolicy::CanonicalOnly,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/mod.rs",
        owner: "SymbolRegistry",
        field: "name_values",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/mod.rs",
        owner: "SymbolRegistry",
        field: "reader_name_atoms",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/mod.rs",
        owner: "VisibleSymbolNameCache",
        field: "names",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/mod.rs",
        owner: "thread_local",
        field: "INTERN_STR_CACHE",
        policy: SymIdTablePolicy::CanonicalOnly,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/reclaim.rs",
        owner: "CollectableSymbols",
        field: "births",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/shared/facets.rs",
        owner: "ReaderTemplates",
        field: "by_symbol",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "intern/shared/facets.rs",
        owner: "HeapVisibleNames",
        field: "by_heap",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "symbol/mod.rs",
        owner: "Obarray",
        field: "collectable_cell_ids",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "symbol/property_revision.rs",
        owner: "thread_local",
        field: "OBSERVED",
        policy: SymIdTablePolicy::EvictedOnRelease,
    },
    AuditedSymIdMap {
        crate_dir: "neovm-value",
        relative: "tagged/gc/condition_snapshots.rs",
        owner: "ConditionSnapshotTable",
        field: "heads",
        policy: SymIdTablePolicy::TransientOrSnapshot,
    },
];

fn is_cfg_test_only_attr(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr
                .meta
                .require_list()
                .ok()
                .is_some_and(|list| list.tokens.to_string().trim() == "test")
    })
}

fn is_test_source_file(relative: &str) -> bool {
    relative.contains("/tests/") || relative.starts_with("tests/") || relative.ends_with("_test.rs")
}

fn type_mentions_sym_id(ty: &syn::Type) -> bool {
    struct SymIdFinder {
        found: bool,
    }
    impl<'ast> Visit<'ast> for SymIdFinder {
        fn visit_path_segment(&mut self, seg: &'ast syn::PathSegment) {
            if seg.ident == "SymId" {
                self.found = true;
                return;
            }
            visit::visit_path_segment(self, seg);
        }
    }
    let mut finder = SymIdFinder { found: false };
    finder.visit_type(ty);
    finder.found
}

fn type_contains_sym_id_map_or_set(ty: &syn::Type) -> bool {
    struct MapFinder {
        found: bool,
    }
    impl<'ast> Visit<'ast> for MapFinder {
        fn visit_path_segment(&mut self, seg: &'ast syn::PathSegment) {
            if MAP_OR_SET_TYPES.contains(&seg.ident.to_string().as_str())
                && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
            {
                for arg in &args.args {
                    if let syn::GenericArgument::Type(inner) = arg
                        && type_mentions_sym_id(inner)
                    {
                        self.found = true;
                        return;
                    }
                }
            }
            visit::visit_path_segment(self, seg);
        }
    }
    let mut finder = MapFinder { found: false };
    finder.visit_type(ty);
    finder.found
}

struct ThreadLocalStatics(Vec<syn::ItemStatic>);

impl syn::parse::Parse for ThreadLocalStatics {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let mut items = Vec::new();
        while !input.is_empty() {
            items.push(input.parse::<syn::ItemStatic>()?);
        }
        Ok(Self(items))
    }
}

fn collect_sym_id_maps_in_source(source: &str) -> Vec<(String, String)> {
    let file = syn::parse_file(source).expect("parse Rust source");
    struct Collector {
        hits: Vec<(String, String)>,
    }
    impl<'ast> Visit<'ast> for Collector {
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if is_cfg_test_only_attr(&item.attrs) {
                return;
            }
            visit::visit_item_mod(self, item);
        }
        fn visit_item_fn(&mut self, _item: &'ast syn::ItemFn) {
            // Skip function-local scratch maps/structs; check module-level
            // data owners and statics/thread_locals.
        }
        fn visit_impl_item_fn(&mut self, _item: &'ast syn::ImplItemFn) {}
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            if is_cfg_test_only_attr(&item.attrs) {
                return;
            }
            let owner = item.ident.to_string();
            for (idx, field) in item.fields.iter().enumerate() {
                if is_cfg_test_only_attr(&field.attrs) {
                    continue;
                }
                if type_contains_sym_id_map_or_set(&field.ty) {
                    let field_name = field
                        .ident
                        .as_ref()
                        .map_or_else(|| idx.to_string(), ToString::to_string);
                    self.hits.push((owner.clone(), field_name));
                }
            }
        }
        fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
            if is_cfg_test_only_attr(&item.attrs) {
                return;
            }
            let owner = item.ident.to_string();
            for variant in &item.variants {
                if is_cfg_test_only_attr(&variant.attrs) {
                    continue;
                }
                let vname = variant.ident.to_string();
                for (idx, field) in variant.fields.iter().enumerate() {
                    if is_cfg_test_only_attr(&field.attrs) {
                        continue;
                    }
                    if type_contains_sym_id_map_or_set(&field.ty) {
                        let fname = field
                            .ident
                            .as_ref()
                            .map_or_else(|| format!("{vname}.{idx}"), |id| format!("{vname}.{id}"));
                        self.hits.push((owner.clone(), fname));
                    }
                }
            }
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            if is_cfg_test_only_attr(&item.attrs) {
                return;
            }
            if type_contains_sym_id_map_or_set(&item.ty) {
                self.hits
                    .push(("static".to_string(), item.ident.to_string()));
            }
        }
        fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
            if is_cfg_test_only_attr(&item.attrs) {
                return;
            }
            if item.mac.path.is_ident("thread_local")
                && let Ok(parsed) = syn::parse2::<ThreadLocalStatics>(item.mac.tokens.clone())
            {
                for st in parsed.0 {
                    if is_cfg_test_only_attr(&st.attrs) {
                        continue;
                    }
                    if type_contains_sym_id_map_or_set(&st.ty) {
                        self.hits
                            .push(("thread_local".to_string(), st.ident.to_string()));
                    }
                }
            }
        }
    }
    let mut collector = Collector { hits: Vec::new() };
    collector.visit_file(&file);
    collector.hits
}

#[test]
fn sym_id_map_guard_audits_all_production_sym_id_tables() {
    let mut found: BTreeSet<(String, String, String, String)> = BTreeSet::new();
    for file in production_source_files() {
        if is_test_source_file(&file.relative) {
            continue;
        }
        let source = std::fs::read_to_string(&file.path)
            .unwrap_or_else(|e| panic!("read {}: {e}", file.path.display()));
        for (owner, field) in collect_sym_id_maps_in_source(&source) {
            found.insert((file.crate_dir.clone(), file.relative.clone(), owner, field));
        }
    }

    let expected: BTreeSet<(String, String, String, String)> = AUDITED_SYMID_MAPS
        .iter()
        .map(|entry| {
            (
                entry.crate_dir.to_string(),
                entry.relative.to_string(),
                entry.owner.to_string(),
                entry.field.to_string(),
            )
        })
        .collect();

    let unaudited: Vec<_> = found.difference(&expected).collect();
    let stale: Vec<_> = expected.difference(&found).collect();
    assert!(
        unaudited.is_empty() && stale.is_empty(),
        "C4 SymId-table architecture guard failed!\n\
         Unaudited SymId maps/sets (must either trace keys into marked_symbols, evict on symbol release, or declare CanonicalOnly/TransientOrSnapshot in AUDITED_SYMID_MAPS):\n{unaudited:#?}\n\
         Stale AUDITED_SYMID_MAPS entries (remove or update):\n{stale:#?}"
    );
}

#[test]
fn sym_id_map_guard_negative_control_catches_new_sym_id_tables() {
    let synthetic = r#"
        struct NewRegistry {
            by_sym: rustc_hash::FxHashMap<SymId, Value>,
            nested: std::cell::RefCell<Option<std::collections::HashMap<SymId, u64>>>,
            safe_u64: std::collections::HashMap<u64, Value>,
        }
        #[cfg(not(any(test, feature = "test-support")))]
        struct ProdGatedRegistry {
            entries: std::collections::HashMap<SymId, u64>,
        }
        enum NewEnum {
            Active(std::collections::BTreeSet<neovm_value::intern::SymId>),
        }
        thread_local! {
            static STALE_SET: std::cell::RefCell<rustc_hash::FxHashSet<SymId>> = Default::default();
        }
        fn scratch_only() {
            let _local: std::collections::HashMap<SymId, u64> = Default::default();
        }
    "#;
    let hits: BTreeSet<(String, String)> = collect_sym_id_maps_in_source(synthetic)
        .into_iter()
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("NewRegistry".to_string(), "by_sym".to_string()),
        ("NewRegistry".to_string(), "nested".to_string()),
        ("ProdGatedRegistry".to_string(), "entries".to_string()),
        ("NewEnum".to_string(), "Active.0".to_string()),
        ("thread_local".to_string(), "STALE_SET".to_string()),
    ]
    .into_iter()
    .collect();
    assert_eq!(hits, expected);
}
