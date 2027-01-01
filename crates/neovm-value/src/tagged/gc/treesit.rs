//! Tree-sitter handle ID newtypes and GC-sweep reclamation queue.
//!
//! Kept in a dedicated child module of `tagged/gc.rs` so the root GC facade
//! stays focused on `TaggedHeap` layout and lifecycle orchestration.

use super::super::header::{RecordObj, VecLikeType};
use super::super::value::TaggedValue;

/// Slot index of the monotonic registry ID inside `TsParser`, `TsNode`, and
/// `TsCompiledQuery` records (see `PARSER_SLOT_ID` / `NODE_SLOT_ID` /
/// `QUERY_SLOT_ID` in `neovm-text::emacs_core::treesit`).
pub const TREESIT_RECORD_ID_SLOT: usize = 1;

macro_rules! define_treesit_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[repr(transparent)]
        pub struct $name(std::num::NonZeroU64);

        impl $name {
            #[inline]
            pub const fn new(raw: u64) -> Option<Self> {
                match std::num::NonZeroU64::new(raw) {
                    Some(id) => Some(Self(id)),
                    None => None,
                }
            }

            #[inline]
            pub const fn get(self) -> u64 {
                self.0.get()
            }

            #[inline]
            pub fn from_fixnum(value: TaggedValue) -> Option<Self> {
                let raw = value.as_fixnum()?;
                let raw = u64::try_from(raw).ok()?;
                Self::new(raw)
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

define_treesit_id!(
    /// Non-zero registry identifier for a native tree-sitter parser (`TsParser`).
    TreesitParserId
);
define_treesit_id!(
    /// Non-zero registry identifier for a native tree-sitter node (`TsNode`).
    TreesitNodeId
);
define_treesit_id!(
    /// Non-zero registry identifier for a native compiled tree-sitter query
    /// (`TsCompiledQuery`). A pdump placeholder stores `0` and therefore cannot
    /// be constructed as a live `TreesitQueryId`.
    TreesitQueryId
);

/// Registry IDs of tree-sitter GC objects swept since the last evaluator drain.
///
/// Plain non-zero `u64` newtypes (never traced as GC values), mirroring
/// `pending_surface_destroys` and `pending_video_destroys`. Monotonic IDs in
/// `TreeSitterManager` are never reused, so recording an ID during an
/// incremental sweep slice and reclaiming its entry at cycle completion cannot
/// alias a newly created parser, node, or query.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct PendingTreesitDestroys {
    pub parsers: Vec<TreesitParserId>,
    pub nodes: Vec<TreesitNodeId>,
    pub queries: Vec<TreesitQueryId>,
}

impl PendingTreesitDestroys {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.parsers.is_empty() && self.nodes.is_empty() && self.queries.is_empty()
    }

    #[inline]
    pub(crate) fn record_record_obj(&mut self, obj: &RecordObj) {
        let Some(&slot) = obj.data.get(TREESIT_RECORD_ID_SLOT) else {
            return;
        };
        match obj.header.type_tag {
            VecLikeType::TsParser => {
                if let Some(id) = TreesitParserId::from_fixnum(slot) {
                    self.parsers.push(id);
                }
            }
            VecLikeType::TsNode => {
                if let Some(id) = TreesitNodeId::from_fixnum(slot) {
                    self.nodes.push(id);
                }
            }
            VecLikeType::TsCompiledQuery => {
                if let Some(id) = TreesitQueryId::from_fixnum(slot) {
                    self.queries.push(id);
                }
            }
            _ => {}
        }
    }
}
