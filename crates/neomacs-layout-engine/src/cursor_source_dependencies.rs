//! Owner-only observations of original source objects and decoded payloads.
//! Numeric snapshots and worker rows deliberately carry no such certificate.

#[cfg(test)]
#[path = "tests/cursor_source_dependencies_test.rs"]
mod tests;
use crate::string_property_snapshot::{StringPropertySnapshot, StringSourceRootScope};
use neovm_core::{
    emacs_core::{
        Context, Value,
        owned_roots::{OwnedRootRetainer, OwnedRoots},
    },
    tagged::collection_reads::{self, CollectionReads},
};
use std::{cell::RefCell, rc::Rc};

/// Original allocation identity, not Lisp `equal`: equal objects may have
/// different contents, intervals, or decoded payloads. Matching roots protect
/// their graphs while the original observed ancestor edges remain unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct SourceObjectIdentity(usize);

// Replaces the former completeness bool without growing the TLS observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureState {
    Ordinary,
    SourceSelectionRequired,
    Incomplete,
}
const _: () = assert!(std::mem::size_of::<CaptureState>() == std::mem::size_of::<bool>());

#[derive(Debug)]
struct Observation {
    reads: Option<CollectionReads>,
    roots: Vec<OwnedRoots>,
    // Source strings AND directly interpreted display-payload operands.
    strings: rustc_hash::FxHashSet<SourceObjectIdentity>,
    // Mutable cons/vector face specifications read while resolving faces.
    // Cannot carry `cursor` overrides; tracked separately so localized
    // face-overlay/colored-scroll partial walks stay replayable up to
    // `MAX_PARTIAL_FACE_DELTAS` before resetting on a canonical walk.
    face_collections: rustc_hash::FxHashSet<SourceObjectIdentity>,
    retainer: OwnedRootRetainer,
    state: CaptureState,
}
// Pass-local scratch, deliberately thread-local (C4b-redisplay R2, peer
// ruling amendment §8). The observation is dynamic scope for one producer
// walk: `Capture` installs it and its Drop (and `Pause`) restore the previous
// value on every exit path, including unwind, so the slot is empty between
// jobs (census class `CarrierIntrinsic`). Two invariants make a per-OS-thread
// slot exactly per-pass under the Baton:
//  (I1) a pass never migrates OS threads: the whole-pass engine lease keeps
//       the walk on its owner's stack, and a parked pass stays parked there;
//  (I2) no other owner's layout runs on a thread while a pass is parked on
//       it: host-service turns execute with `&mut dyn DisplayHost` only and
//       never receive a `Context`, so no layout or string read can run there.
// I2 is enforced by the type boundary (service executors receive only
// `&mut dyn DisplayHost`, never a `Context`) and at runtime: `Capture::begin`
// refuses to start a walk while main drives a host-service turn
// (`Context::in_host_service_turn`), and every writer of a live observation
// checks the process-wide count. The no-`Context` source scan over the
// service-executor files is a supplement, not the guard (it has known
// bypasses: aliases, macros, re-exports). A change that lets
// foreign-owner layout run on a parked pass's thread must replace this slot
// with an explicit pass handle first.
thread_local! { static ACTIVE: RefCell<Option<Observation>> = const { RefCell::new(None) }; }

/// I2 tripwire for every writer of a live observation. Writers below
/// `Capture::begin` (projection reads, string reads, `pause`) hold no
/// `Context`, so they ask whether THIS thread drives a host-service turn in
/// any World. A plain atomic load when no thread does (the common case),
/// taken only when an observation is actually being written.
#[inline]
fn assert_not_in_host_service_turn() {
    assert!(
        !neovm_core::emacs_core::eval::host_service_turn_active_here(),
        "cursor-source observation written inside a host-service turn \
         (C4b-redisplay R2 invariant I2)"
    );
}

/// Whether this thread has no active cursor-source observation: the state
/// every producer walk must leave behind, normally or by unwinding.
#[cfg(test)]
pub(crate) fn no_active_observation() -> bool {
    ACTIVE.with(|active| active.borrow().is_none())
}

/// Complete original string observations, kept alive by evaluator-owned roots.
/// Rc clones preserve the original read certificate across unchanged replay.
#[derive(Clone, Debug)]
pub(crate) struct CursorSourceDependencies(Rc<DependencyAuthority>);

/// Maximum number of distinct face-collection partial-walk layers retained
/// before degrading to [`DependencyAuthority::FrameOnly`] so stale face roots
/// are released on the next canonical walk.
const MAX_PARTIAL_FACE_DELTAS: usize = 8;

/// Original producer evidence that replay needs no Lisp-string cursor override.
#[derive(Clone, Copy, Debug)]
pub(crate) struct OrdinaryCursorSourceProof(());
#[derive(Debug)]
enum DependencyAuthority {
    Canonical {
        reads: CollectionReads,
        _roots: Vec<OwnedRoots>,
        strings: rustc_hash::FxHashSet<SourceObjectIdentity>,
        face_collections: rustc_hash::FxHashSet<SourceObjectIdentity>,
        ordinary: Option<OrdinaryCursorSourceProof>,
    },
    // Canonical base plus a bounded number of partial-walk face-collection
    // deltas (no new display strings or decoded display payloads).
    CanonicalWithFaceDeltas {
        base: CursorSourceDependencies,
        face_deltas: Vec<CursorSourceDependencies>,
    },
    // Original prepared-row producer evidence and its original source leases.
    // The domain is opaque, so partial walks cannot claim subset inclusion.
    PreparedRows {
        reads: CollectionReads,
        _roots: Vec<OwnedRoots>,
    },
    PreparedUnion(Vec<CursorSourceDependencies>),
    // Validate a partial walk with newly introduced sources for this frame,
    // then require a canonical walk. Never grow an unbounded history chain.
    FrameOnly {
        previous: CursorSourceDependencies,
        fresh: CursorSourceDependencies,
    },
}
impl CursorSourceDependencies {
    /// Validate original mutator identity and bounded projected-write history;
    /// propagate reads transitively, never rebase a skipped source walk.
    pub(crate) fn unchanged(&self) -> bool {
        match self.0.as_ref() {
            DependencyAuthority::Canonical { reads, .. } => reads.unchanged_and_observe(),
            DependencyAuthority::CanonicalWithFaceDeltas { base, face_deltas } => {
                base.unchanged() && face_deltas.iter().all(Self::unchanged)
            }
            DependencyAuthority::PreparedRows { reads, .. } => reads.unchanged_and_observe(),
            DependencyAuthority::PreparedUnion(sources) => sources.iter().all(Self::unchanged),
            DependencyAuthority::FrameOnly { previous, fresh } => {
                previous.unchanged() && fresh.unchanged()
            }
        }
    }
    /// Expanded partial-source domains validate this frame only; the next walk
    /// resets them instead of indefinitely retaining removed strings/leases.
    pub(crate) fn can_replay(&self) -> bool {
        !matches!(self.0.as_ref(), DependencyAuthority::FrameOnly { .. })
    }
    fn is_ordinary_cursor_source(&self) -> bool {
        match self.0.as_ref() {
            DependencyAuthority::Canonical { ordinary, .. } => ordinary.is_some(),
            DependencyAuthority::CanonicalWithFaceDeltas { base, face_deltas } => {
                base.is_ordinary_cursor_source()
                    && face_deltas.iter().all(Self::is_ordinary_cursor_source)
            }
            DependencyAuthority::PreparedRows { .. } => true,
            DependencyAuthority::PreparedUnion(parts) => {
                parts.iter().all(Self::is_ordinary_cursor_source)
            }
            DependencyAuthority::FrameOnly { previous, fresh } => {
                previous.is_ordinary_cursor_source() && fresh.is_ordinary_cursor_source()
            }
        }
    }

    fn contains_face_collection(&self, id: &SourceObjectIdentity) -> bool {
        match self.0.as_ref() {
            DependencyAuthority::Canonical {
                face_collections, ..
            } => face_collections.contains(id),
            DependencyAuthority::CanonicalWithFaceDeltas { base, face_deltas } => {
                base.contains_face_collection(id)
                    || face_deltas
                        .iter()
                        .any(|delta| delta.contains_face_collection(id))
            }
            _ => false,
        }
    }

    /// Complete canonical walks with observed absence of explicit cursors,
    /// successful owned row programs (which reject all non-nil string `cursor`
    /// properties), or a frame-only partial union whose both halves prove
    /// ordinary cursor sources allow moved-point reconstruction. This proof
    /// applies only while all underlying reads remain unchanged.
    pub(crate) fn ordinary_cursor_source_proof(&self) -> Option<OrdinaryCursorSourceProof> {
        (self.is_ordinary_cursor_source() && self.unchanged())
            .then_some(OrdinaryCursorSourceProof(()))
    }
    /// Preserve a prepared page producer's original evidence and leases. This
    /// does not recapture or rebase dependencies when a cached page is selected.
    pub(crate) fn from_prepared_rows(reads: CollectionReads, roots: Vec<OwnedRoots>) -> Self {
        Self(Rc::new(DependencyAuthority::PreparedRows {
            reads,
            _roots: roots,
        }))
    }
    /// Combine actual original page authorities, flattening and deduplicating
    /// them under a fixed budget. Never build an unbounded historical chain.
    pub(crate) fn combine_originals(sources: impl IntoIterator<Item = Self>) -> Option<Self> {
        fn append(
            source: CursorSourceDependencies,
            leaves: &mut Vec<CursorSourceDependencies>,
        ) -> bool {
            match source.0.as_ref() {
                DependencyAuthority::PreparedUnion(parts) => {
                    parts.iter().all(|part| append(part.clone(), leaves))
                }
                DependencyAuthority::CanonicalWithFaceDeltas { base, face_deltas } => {
                    append(base.clone(), leaves)
                        && face_deltas
                            .iter()
                            .all(|delta| append(delta.clone(), leaves))
                }
                DependencyAuthority::FrameOnly { .. } => false,
                _ => {
                    if !leaves.iter().any(|leaf| Rc::ptr_eq(&leaf.0, &source.0)) {
                        if leaves.len() == 32 {
                            return false;
                        }
                        leaves.push(source);
                    }
                    true
                }
            }
        }
        let mut leaves = Vec::new();
        for source in sources {
            if !source.unchanged() || !append(source, &mut leaves) {
                return None;
            }
        }
        if leaves.is_empty() {
            None
        } else {
            Some(Self(Rc::new(DependencyAuthority::PreparedUnion(leaves))))
        }
    }
    /// Unchanged original inputs certify retained rows, while actual new reads
    /// certify walked rows. Keep the ORIGINAL certificate for a known domain;
    /// new display sources require a bounded frame-only union, while pure face
    /// collections accumulate up to [`MAX_PARTIAL_FACE_DELTAS`] before resetting
    /// to frame-only.
    pub(crate) fn after_partial_walk(&self, fresh: Self) -> Option<Self> {
        if matches!(
            self.0.as_ref(),
            DependencyAuthority::PreparedRows { .. } | DependencyAuthority::PreparedUnion(_)
        ) {
            return Some(Self(Rc::new(DependencyAuthority::FrameOnly {
                previous: self.clone(),
                fresh,
            })));
        }
        let DependencyAuthority::Canonical {
            strings: current_strings,
            face_collections: current_faces,
            ..
        } = fresh.0.as_ref()
        else {
            return None;
        };
        match self.0.as_ref() {
            DependencyAuthority::Canonical {
                strings: previous_strings,
                face_collections: previous_faces,
                ..
            } => {
                if previous_strings.is_empty() && previous_faces.is_empty() {
                    // Retained rows had no observed heap inputs; all current
                    // source inputs were actually observed in the walked rows.
                    Some(fresh)
                } else if !current_strings.is_subset(previous_strings) {
                    Some(Self(Rc::new(DependencyAuthority::FrameOnly {
                        previous: self.clone(),
                        fresh,
                    })))
                } else if current_faces.is_subset(previous_faces) {
                    Some(self.clone())
                } else {
                    Some(Self(Rc::new(
                        DependencyAuthority::CanonicalWithFaceDeltas {
                            base: self.clone(),
                            face_deltas: vec![fresh],
                        },
                    )))
                }
            }
            DependencyAuthority::CanonicalWithFaceDeltas { base, face_deltas } => {
                let DependencyAuthority::Canonical {
                    strings: base_strings,
                    ..
                } = base.0.as_ref()
                else {
                    return None;
                };
                if !current_strings.is_subset(base_strings) {
                    return Some(Self(Rc::new(DependencyAuthority::FrameOnly {
                        previous: self.clone(),
                        fresh,
                    })));
                }
                if current_faces
                    .iter()
                    .all(|id| self.contains_face_collection(id))
                {
                    return Some(self.clone());
                }
                if face_deltas.len() < MAX_PARTIAL_FACE_DELTAS {
                    let mut next_deltas = Vec::with_capacity(face_deltas.len() + 1);
                    next_deltas.extend(face_deltas.iter().cloned());
                    next_deltas.push(fresh);
                    Some(Self(Rc::new(
                        DependencyAuthority::CanonicalWithFaceDeltas {
                            base: base.clone(),
                            face_deltas: next_deltas,
                        },
                    )))
                } else {
                    Some(Self(Rc::new(DependencyAuthority::FrameOnly {
                        previous: self.clone(),
                        fresh,
                    })))
                }
            }
            DependencyAuthority::PreparedRows { .. }
            | DependencyAuthority::PreparedUnion(_)
            | DependencyAuthority::FrameOnly { .. } => None,
        }
    }
}

/// Chrome strings cannot override the buffer cursor. Nested canonical window
/// walks inside chrome callbacks still install their own independent capture.
pub(crate) struct Pause(Option<Observation>);
/// Suspend only the enclosing window's observation while producing chrome.
pub(crate) fn pause() -> Pause {
    Pause(ACTIVE.with(|active| {
        let taken = active.borrow_mut().take();
        if taken.is_some() {
            assert_not_in_host_service_turn();
        }
        taken
    }))
}
impl Drop for Pause {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.replace(self.0.take());
        });
    }
}

/// Lexical producer scope; retries and unwinding discard speculative reads.
/// Strings receive original-evaluator roots immediately, before callbacks or GC;
/// neither scratch-stack slots nor borrowed Context pointers escape the walk.
pub(crate) struct Capture {
    previous: Option<Observation>,
}
impl Capture {
    /// Start an original owner-world witness and a weak evaluator root factory.
    /// A nested walk replaces, rather than merges into, its caller's capture.
    pub(crate) fn begin(context: &Context) -> Self {
        // Invariant I2 tripwire (see `ACTIVE`): a producer walk must never
        // start while main drives a host-service turn, or its observation
        // would nest over a pass parked on this thread. Always on: one atomic
        // load per walk, and a violation is a silently wrong cursor proof.
        assert!(
            !context.in_host_service_turn(),
            "layout producer walk started inside a host-service turn \
             (C4b-redisplay R2 invariant I2)"
        );
        let (_, owner) =
            collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::Layout, || ());
        let owner_present = owner.is_some();
        let previous = ACTIVE.with(|active| {
            active.replace(Some(Observation {
                reads: owner,
                roots: Vec::new(),
                strings: rustc_hash::FxHashSet::default(),
                face_collections: rustc_hash::FxHashSet::default(),
                state: if owner_present {
                    CaptureState::Ordinary
                } else {
                    CaptureState::Incomplete
                },
                retainer: context.owned_root_retainer(),
            }))
        });
        Self { previous }
    }
    /// Detect mutations among successfully observed inputs. Completeness is
    /// checked separately by finish: missing instrumentation grants no reuse.
    pub(crate) fn unchanged(&self) -> bool {
        ACTIVE.with(|active| {
            active.borrow().as_ref().is_some_and(|observation| {
                observation
                    .reads
                    .as_ref()
                    .is_some_and(CollectionReads::unchanged_and_observe)
            })
        })
    }
    /// Whether the active walk observed only ordinary buffer cursor sources
    /// (zero display/overlay string `'cursor` overrides) and all observed
    /// source collections remain unchanged.
    pub(crate) fn is_ordinary(&self) -> bool {
        ACTIVE.with(|active| {
            active.borrow().as_ref().is_some_and(|observation| {
                observation.state == CaptureState::Ordinary
                    && observation
                        .reads
                        .as_ref()
                        .is_some_and(CollectionReads::unchanged_and_observe)
            })
        })
    }
    /// Seal original rooted observations after callbacks and row admission.
    /// Unknown/overflowed captures cannot become an empty absence certificate.
    #[cfg(test)]
    pub(crate) fn finish(mut self) -> Option<CursorSourceDependencies> {
        self.seal_completed_body()
    }

    /// Transfer complete original body observations before entering chrome.
    /// Later mutations invalidate the returned dependencies without changing
    /// their read origin. Keep this guard alive until the leaf ends: Drop
    /// restores the enclosing capture, while chrome itself observes no body
    /// sources. A consumed or incomplete capture cannot seal another body.
    pub(crate) fn seal_completed_body(&mut self) -> Option<CursorSourceDependencies> {
        if !self.unchanged() {
            return None;
        }
        let observation = ACTIVE.with(|active| active.borrow_mut().take())?;
        if observation.state == CaptureState::Incomplete {
            return None;
        }
        Some(CursorSourceDependencies(Rc::new(
            DependencyAuthority::Canonical {
                reads: observation.reads?,
                _roots: observation.roots,
                strings: observation.strings,
                face_collections: observation.face_collections,
                ordinary: (observation.state == CaptureState::Ordinary)
                    .then_some(OrdinaryCursorSourceProof(())),
            },
        )))
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        ACTIVE.with(|active| {
            active.replace(self.previous.take());
        });
    }
}

/// Root an original operand BEFORE its callback-free native projection and
/// observe the actual decoder, including unsuccessful/absent lookups. Rooted
/// ancestor graphs protect child identities while observed edges stay valid;
/// changing an edge invalidates the original certificate before reuse.
/// Operand identities also participate in partial-domain inclusion: observing
/// a new face plist is not covered merely by having seen its string before.
pub(crate) fn observe_projection<T>(value: Value, project: impl FnOnce() -> T) -> T {
    let rooted = ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let observation = active.as_mut()?;
        assert_not_in_host_service_turn();
        if !observation
            .reads
            .as_ref()
            .is_some_and(CollectionReads::unchanged_in_current_world)
        {
            observation.state = CaptureState::Incomplete;
            return None;
        }
        let identity = SourceObjectIdentity(value.bits());
        if !observation.strings.contains(&identity) {
            if !observation.face_collections.contains(&identity) {
                let Some(roots) = observation.retainer.retain([value]) else {
                    observation.state = CaptureState::Incomplete;
                    return None;
                };
                // Root each original object once, before its first projection.
                // Repeated projections must still record mutation observations.
                observation.roots.push(roots);
            }
            observation.strings.insert(identity);
        }
        Some(())
    });
    if rooted.is_none() {
        return project();
    }
    let (result, reads) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::Layout, project);
    ACTIVE.with(|active| {
        if let Some(observation) = active.borrow_mut().as_mut() {
            let merged = match (observation.reads.as_mut(), reads) {
                (Some(acc), Some(part)) => acc.try_merge_verified(part),
                _ => false,
            };
            if !merged {
                observation.state = CaptureState::Incomplete;
            }
        }
    });
    result
}

/// Observe `value` only when it is a mutable Lisp collection (`cons` or `vector`).
/// Immediate values (symbols, fixnums, nil) and strings (observed via
/// `string_properties`) skip TLS lookup and capture overhead entirely.
#[inline]
pub(crate) fn observe_heap_projection<T>(value: Value, project: impl FnOnce() -> T) -> T {
    if value.is_cons() || value.is_vector() {
        observe_projection(value, project)
    } else {
        project()
    }
}

/// Observe all mutable Lisp face-spec collections (`cons` or `vector`) in
/// `values` under one shared `collection_reads::capture_for_memo` scope.
/// When `values` contains no cons/vector operands (e.g. symbol faces), runs
/// `project` directly with zero capture overhead.
pub(crate) fn observe_face_collections<T>(
    values: impl IntoIterator<Item = Value>,
    project: impl FnOnce() -> T,
) -> T {
    let mut heap_values = [Value::NIL; 8];
    let mut heap_len = 0usize;
    let mut heap_overflow: Vec<Value> = Vec::new();
    for value in values {
        if value.is_cons() || value.is_vector() {
            if heap_len < heap_values.len() {
                heap_values[heap_len] = value;
                heap_len += 1;
            } else {
                heap_overflow.push(value);
            }
        }
    }
    if heap_len == 0 {
        return project();
    }
    let rooted = ACTIVE.with(|active| {
        let mut active = active.borrow_mut();
        let observation = active.as_mut()?;
        assert_not_in_host_service_turn();
        if !observation
            .reads
            .as_ref()
            .is_some_and(CollectionReads::unchanged_in_current_world)
        {
            observation.state = CaptureState::Incomplete;
            return None;
        }
        for value in heap_values[..heap_len]
            .iter()
            .copied()
            .chain(heap_overflow.iter().copied())
        {
            let identity = SourceObjectIdentity(value.bits());
            if !observation.face_collections.contains(&identity) {
                if !observation.strings.contains(&identity) {
                    let Some(roots) = observation.retainer.retain([value]) else {
                        observation.state = CaptureState::Incomplete;
                        return None;
                    };
                    observation.roots.push(roots);
                }
                observation.face_collections.insert(identity);
            }
        }
        Some(())
    });
    if rooted.is_none() {
        return project();
    }
    let (result, reads) =
        collection_reads::capture_for_memo(collection_reads::ReleasableMemoKind::Layout, project);
    ACTIVE.with(|active| {
        if let Some(observation) = active.borrow_mut().as_mut() {
            let merged = match (observation.reads.as_mut(), reads) {
                (Some(acc), Some(part)) => acc.try_merge_verified(part),
                _ => false,
            };
            if !merged {
                observation.state = CaptureState::Incomplete;
            }
        }
    });
    result
}

/// Observe presence AND absence of intervals before candidate selection.
/// Property-less competing strings may gain `cursor` independently of ticks.
pub(crate) fn string_properties(
    value: Value,
    scope: &StringSourceRootScope,
) -> StringPropertySnapshot {
    let mut requires_selection = false;
    let properties = observe_projection(value, || {
        // Rooted callers keep the originating evaluator active throughout
        // this synchronous capture. Retirement violates that caller contract;
        // it must not be interpreted as an absent property table.
        let properties = scope
            .capture(value)
            .expect("display string source root scope retired before capture");
        let mut chars = 0;
        if let Some(string) = value.as_lisp_string() {
            let _ = string.as_bytes();
            let _ = string.is_multibyte();
            chars = string.schars();
        }
        // Observe the ORIGINAL interval lookup while its collection scope is
        // active. Category-derived behavior remains conservatively unproven.
        requires_selection = properties.as_ref().is_some_and(|props| {
            props.has_any_non_nil_property_in_char_range(
                neovm_core::buffer::CharRange::new(
                    neovm_core::buffer::CharPos0::ZERO,
                    neovm_core::buffer::CharPos0::new(chars),
                ),
                &[Value::symbol("cursor"), Value::symbol("category")],
            )
        });
        properties
    });
    if requires_selection {
        ACTIVE.with(|active| {
            if let Some(observation) = active.borrow_mut().as_mut() {
                assert_not_in_host_service_turn();
                if observation.state == CaptureState::Ordinary {
                    observation.state = CaptureState::SourceSelectionRequired;
                }
            }
        });
    }
    properties
}
