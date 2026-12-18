mod bootstrap_inputs;
mod canonical_subr_plan_command;
mod compile_wave;
mod dependency_coherence;
mod gc_stress;
mod gnu_defsyms_command;
mod info_manuals;
mod oracle_preflight_command;
mod pentry_inventory_command;
mod pgo;
mod production_capabilities;
mod rebuild_check;
mod upper_snapshots_command;
mod upper_subrs_command;
mod window_icon;

// SINGLE SOURCE OF TRUTH (ledger 206): the recipe for every Lisp file this
// build generates by running one of GNU's own awk scripts.  The same file is
// `#[path]`-included by `neovm-core/build.rs`, so the two build paths cannot
// produce different bytes for one artifact.  They used to -- this one ran the
// awk and that one ran a Rust reimplementation of it -- and the disagreement
// invalidated `lisp/international/emoji-zwj.elc` on every profile switch
// (ledger 203 §7.4) while shipping a flag regexp GNU's reader would not
// recognise.
#[path = "../../neovm-core/build_support/generated_lisp.rs"]
mod generated_lisp;

// SINGLE SOURCE OF TRUTH (ledger 207): GNU's `lisp/Makefile.in` `compile-main`
// rule for which `.el` must have a `.elc` -- a scan of each file's own text for
// `no-byte-compile: t`, and nothing else.  The same file is `#[path]`-included
// by `crates/neovm-core/src/emacs_core/tests/build_support/compile_main_rule.rs`, which scans the
// shipped tree, so the build's rule and the tree's postcondition cannot drift.
#[path = "../../neovm-core/build_support/compile_main_rule.rs"]
mod compile_main_rule;

use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::error::Error;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write as IoWrite};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Instant;

use info_manuals::InfoSelection;
use production_capabilities::ProductionCapabilities;
#[cfg(test)]
use production_capabilities::ProductionVideoBackend;

type DynError = Box<dyn Error>;
type Result<T> = std::result::Result<T, DynError>;

const FINGERPRINT_MAGIC_START: &[u8; 16] = b"NEOMACS-FP-START";
const FINGERPRINT_MAGIC_END: &[u8; 16] = b"NEOMACS-FP-END!!";
const FINGERPRINT_PLACEHOLDER: &[u8; 32] = b"NEOMACS_PDUMP_FINGERPRINT_SLOT!!";
const FINGERPRINT_RECORD_LEN: usize =
    FINGERPRINT_MAGIC_START.len() + FINGERPRINT_PLACEHOLDER.len() + FINGERPRINT_MAGIC_END.len();

#[derive(Debug, Clone)]
struct FreshBuildOptions {
    repo_root: PathBuf,
    runtime_root: PathBuf,
    bin_dir: PathBuf,
    /// Cargo profile to build with. Determines both the `cargo build` flag and
    /// the `target/<dir>` the binaries come from, so a non-release profile does
    /// NOT overwrite the release build.
    profile: BuildProfile,
    production_capabilities: ProductionCapabilities,
    cargo_jobs: CargoJobBudget,
    dry_run: bool,
    /// Read-only staleness query: report what a bytecode-preserving build
    /// would recompile, then exit 0 (up to date) or 1 (work needed).
    check: bool,
    /// How the caller asked `fresh-build` to handle existing `.elc` and
    /// generated Lisp sources: `Auto` (default: incremental when bootstrap-
    /// sensitive inputs match the stamp, auto-escalating to `Bootstrap` on
    /// drift or missing stamp), `ExplicitIncremental` (opt-out: warn on drift
    /// and stay incremental), or `ForceBootstrapClean` (`--bootstrap-clean`).
    bootstrap_clean_mode: BootstrapCleanMode,
    native_comp: bool,
    skip_build: bool,
    no_byte_compile: bool,
    features: Vec<RequestedCargoFeature>,
    /// Opt into the in-neomacs dump-time AOT preload producer. xtask sets
    /// `NEOVM_AOT_PRELOAD=1` on the `--temacs=pdump` step so the producer (which
    /// lives in neovm-core, runs inside `dump-emacs-portable`) emits
    /// `libneomacs-preload.so` + manifest beside the pdump, then xtask verifies
    /// they landed. Explicit `--aot-preload --dry-run` lists candidates + dedup
    /// stats (no link/write); an ordinary dry-run only prints the build plan.
    /// xtask itself does not link neovm-core.
    aot_preload: AotPreloadMode,
}

/// How the caller asked `fresh-build` to choose between incremental rebuild
/// and a full GNU `bootstrap-clean` sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BootstrapCleanMode {
    /// Default: incremental when bootstrap-sensitive inputs match the stamp,
    /// auto-escalating to a full `Bootstrap` sweep when they drifted or the
    /// stamp is missing / unreadable.
    #[default]
    Auto,
    /// Explicit `--incremental`: opt out of auto-escalation (warn on drift,
    /// keep existing bytecode and generated sources).
    ExplicitIncremental,
    /// Explicit `--bootstrap-clean`: always perform the full clean sweep.
    ForceBootstrapClean,
}

/// Preload production in an immutable, process-owned fresh-build plan.
///
/// This contains no mutator state. Only explicit opt-in enables production or
/// candidate enumeration; ordinary dry-runs only print the build plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AotPreloadMode {
    Explicit,
    #[default]
    Disabled,
}

impl AotPreloadMode {
    fn enabled(self) -> bool {
        self != Self::Disabled
    }
}

/// One Cargo feature request as written at the command line.
///
/// Cargo accepts both `feature` and `package/feature`; the exact spelling is
/// preserved and handed to Cargo unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RequestedCargoFeature(String);

impl RequestedCargoFeature {
    fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        (!raw.is_empty()).then(|| Self(raw.to_owned()))
    }

    fn into_raw(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CargoJobCount(NonZeroUsize);

impl CargoJobCount {
    fn new(value: usize) -> Result<Self> {
        NonZeroUsize::new(value)
            .map(Self)
            .ok_or_else(|| "Cargo job count must be a positive integer".into())
    }

    const fn get(self) -> usize {
        self.0.get()
    }
}

/// Concurrency handed to every Cargo compilation in one fresh-build.
///
/// `Inherit` preserves Cargo's normal machine-sized parallelism. `Explicit`
/// can only contain a non-zero count, so a parsed low-memory plan cannot later
/// become the invalid `--jobs 0` command through an unchecked integer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum CargoJobBudget {
    #[default]
    Inherit,
    Explicit(CargoJobCount),
}

impl CargoJobBudget {
    fn append_to(self, args: &mut Vec<OsString>) {
        if let Self::Explicit(count) = self {
            args.push(OsString::from("--jobs"));
            args.push(OsString::from(count.get().to_string()));
        }
    }
}

#[derive(Debug, Clone)]
struct PipelinePaths {
    temacs: PathBuf,
    bootstrap: PathBuf,
    final_bin: PathBuf,
    etc_root: PathBuf,
    lisp_root: PathBuf,
    leim_root: PathBuf,
    admin_charsets_root: PathBuf,
    admin_grammars_root: PathBuf,
    admin_unidata_root: PathBuf,
    makefile_in: PathBuf,
}

/// Proof that this pipeline run byte-compiles the Lisp tree after the
/// generation phase, and therefore that a `.elc` deleted now comes back.
///
/// The only constructor is [`BytecodePlan::resolve`] (or [`BytecodePlan::of`]
/// in tests), and the only way to read one out for removal is
/// [`BytecodePlan::bootstrap_clean_proof`] -- so a caller cannot delete
/// generated bytecode without having established, in the type system, that
/// this run invalidates [`bootstrap_inputs::InvalidationDomain::Bytecode`] and
/// recreates the bytecode downstream.  Ledger 207.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct WillRecompileLisp(());

/// Marker trait binding a zero-sized domain clean permit to its exact
/// [`bootstrap_inputs::InvalidationDomain`].
trait CleanableDomain {
    const DOMAIN: bootstrap_inputs::InvalidationDomain;
}

struct LeimClean;
impl CleanableDomain for LeimClean {
    const DOMAIN: bootstrap_inputs::InvalidationDomain = bootstrap_inputs::InvalidationDomain::Leim;
}

struct CustomFinderClean;
impl CleanableDomain for CustomFinderClean {
    const DOMAIN: bootstrap_inputs::InvalidationDomain =
        bootstrap_inputs::InvalidationDomain::CustomFinder;
}

struct SemanticGrammarsClean;
impl CleanableDomain for SemanticGrammarsClean {
    const DOMAIN: bootstrap_inputs::InvalidationDomain =
        bootstrap_inputs::InvalidationDomain::SemanticGrammars;
}

/// Zero-sized compile-time proof that [`BytecodePlan`] authorized a destructive
/// clean sweep of domain `D`.
#[derive(Debug, Clone, Copy)]
struct DomainCleanPermit<D: CleanableDomain>(std::marker::PhantomData<D>);

/// What this run will clean, force-regenerate, and byte-compile.
#[derive(Debug, Clone, Eq, PartialEq)]
enum BytecodePlan {
    /// Byte-compile stale `.el` files after cleaning/force-regenerating only
    /// the exact invalidated `domains` and any content-drifted
    /// `forced_preloaded` library sources.  `domains == InvalidationSet::ALL`
    /// is a full bootstrap-clean; `domains.is_empty()` with empty
    /// `forced_preloaded` is a pure GNU make-like incremental build.
    Scoped {
        proof: WillRecompileLisp,
        domains: bootstrap_inputs::InvalidationSet,
        forced_preloaded: BTreeSet<String>,
    },
    /// `--no-byte-compile`: nothing downstream recreates a `.elc`, so nothing
    /// upstream may remove one.  The `.el` are still regenerated; ledger 206's
    /// `UnchangedSourceMtimes` restores the timestamp of every one whose bytes
    /// did not move, and a `.el` that genuinely changed leaves a stale `.elc`
    /// that ledger 202's refusal names.
    KeepExisting,
}

/// Why a `fresh-build` run chose its [`BytecodePlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum BootstrapPlanDecision {
    /// `--no-byte-compile`: never deletes bytecode.
    KeepExisting,
    /// `--bootstrap-clean` passed explicitly (invalidates all domains).
    ExplicitBootstrapClean,
    /// Default (`Auto`) invalidated the exact affected domains / preloaded
    /// sources (or all domains when the stamp was missing/unreadable or
    /// `xtask` itself changed).
    AutoEscalatedBootstrapClean(bootstrap_inputs::BootstrapInputDrift),
    /// Default (`Auto`) stayed pure incremental because all bootstrap-sensitive
    /// inputs matched the stamp.
    IncrementalClean,
    /// `--incremental` passed explicitly while bootstrap-sensitive inputs were
    /// clean.
    ExplicitIncrementalClean,
    /// `--incremental` passed explicitly even though bootstrap-sensitive
    /// inputs drifted (warned and honored).
    ExplicitIncrementalOptOut(bootstrap_inputs::BootstrapInputDrift),
}

impl BootstrapPlanDecision {
    /// Whether this run may advance the stamp's recorded
    /// `bootstrap_inputs` fingerprint to the current tree.
    ///
    /// `--incremental` opt-out and `--no-byte-compile` skip the invalidated
    /// domain rebuilds, so they must not silently clear un-rebuilt input drift.
    fn should_record_current_bootstrap_inputs(&self) -> bool {
        matches!(
            self,
            Self::ExplicitBootstrapClean
                | Self::AutoEscalatedBootstrapClean(_)
                | Self::IncrementalClean
                | Self::ExplicitIncrementalClean
        )
    }
}

/// Resolved bootstrap plan + input fingerprints for one `fresh-build` run.
#[derive(Debug, Clone)]
struct BootstrapPlanResolution {
    decision: BootstrapPlanDecision,
    current_inputs: neomacs_test_env::fresh_build_stamp::BootstrapInputsFingerprint,
    previous_inputs: Option<neomacs_test_env::fresh_build_stamp::BootstrapInputsFingerprint>,
}

impl BootstrapPlanResolution {
    fn stamp_inputs_to_write(
        &self,
    ) -> Option<&neomacs_test_env::fresh_build_stamp::BootstrapInputsFingerprint> {
        if self.decision.should_record_current_bootstrap_inputs() {
            Some(&self.current_inputs)
        } else {
            self.previous_inputs.as_ref()
        }
    }
}

impl BytecodePlan {
    /// Flag-only plan (before consulting the fresh-build stamp).
    #[cfg(test)]
    fn of(options: &FreshBuildOptions) -> Self {
        if options.no_byte_compile {
            Self::KeepExisting
        } else if options.bootstrap_clean_mode == BootstrapCleanMode::ForceBootstrapClean {
            Self::Scoped {
                proof: WillRecompileLisp(()),
                domains: bootstrap_inputs::InvalidationSet::ALL,
                forced_preloaded: BTreeSet::new(),
            }
        } else {
            Self::Scoped {
                proof: WillRecompileLisp(()),
                domains: bootstrap_inputs::InvalidationSet::EMPTY,
                forced_preloaded: BTreeSet::new(),
            }
        }
    }

    /// Resolve the effective plan by combining CLI flags with the audited
    /// bootstrap-sensitive input drift against the existing stamp.
    fn resolve(
        options: &FreshBuildOptions,
        drift: bootstrap_inputs::BootstrapInputDrift,
    ) -> (Self, BootstrapPlanDecision) {
        if options.no_byte_compile {
            return (Self::KeepExisting, BootstrapPlanDecision::KeepExisting);
        }
        match options.bootstrap_clean_mode {
            BootstrapCleanMode::ForceBootstrapClean => (
                Self::Scoped {
                    proof: WillRecompileLisp(()),
                    domains: bootstrap_inputs::InvalidationSet::ALL,
                    forced_preloaded: BTreeSet::new(),
                },
                BootstrapPlanDecision::ExplicitBootstrapClean,
            ),
            BootstrapCleanMode::ExplicitIncremental => {
                let plan = Self::Scoped {
                    proof: WillRecompileLisp(()),
                    domains: bootstrap_inputs::InvalidationSet::EMPTY,
                    forced_preloaded: BTreeSet::new(),
                };
                if drift.needs_bootstrap() {
                    (
                        plan,
                        BootstrapPlanDecision::ExplicitIncrementalOptOut(drift),
                    )
                } else {
                    (plan, BootstrapPlanDecision::ExplicitIncrementalClean)
                }
            }
            BootstrapCleanMode::Auto => {
                if drift.needs_bootstrap() {
                    let scope = drift.scope();
                    (
                        Self::Scoped {
                            proof: WillRecompileLisp(()),
                            domains: scope.domains,
                            forced_preloaded: scope.forced_preloaded,
                        },
                        BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift),
                    )
                } else {
                    (
                        Self::Scoped {
                            proof: WillRecompileLisp(()),
                            domains: bootstrap_inputs::InvalidationSet::EMPTY,
                            forced_preloaded: BTreeSet::new(),
                        },
                        BootstrapPlanDecision::IncrementalClean,
                    )
                }
            }
        }
    }

    /// The proof that bytecode removal is safe, minted only when this plan
    /// invalidates [`bootstrap_inputs::InvalidationDomain::Bytecode`].
    fn bootstrap_clean_proof(&self) -> Option<WillRecompileLisp> {
        match self {
            Self::Scoped { proof, domains, .. }
                if domains.contains(bootstrap_inputs::InvalidationDomain::Bytecode) =>
            {
                Some(*proof)
            }
            Self::Scoped { .. } | Self::KeepExisting => None,
        }
    }

    /// Mint a domain-specific clean permit iff this plan invalidates `D::DOMAIN`.
    fn permit_for<D: CleanableDomain>(&self) -> Option<DomainCleanPermit<D>> {
        if self.invalidates(D::DOMAIN) {
            Some(DomainCleanPermit(std::marker::PhantomData))
        } else {
            None
        }
    }

    /// Whether this plan invalidates `domain`.
    fn invalidates(&self, domain: bootstrap_inputs::InvalidationDomain) -> bool {
        matches!(self, Self::Scoped { domains, .. } if domains.contains(domain))
    }

    /// Whether this plan performs a full bootstrap-clean across all domains.
    fn is_full_bootstrap_clean(&self) -> bool {
        matches!(self, Self::Scoped { domains, .. } if domains.is_all())
    }

    /// Whether any domain or preloaded library was force-invalidated.
    fn has_forced_invalidation(&self) -> bool {
        matches!(
            self,
            Self::Scoped {
                domains,
                forced_preloaded,
                ..
            } if !domains.is_empty() || !forced_preloaded.is_empty()
        )
    }

    /// Whether this plan uses the incremental loaddefs path (i.e. byte-compiling
    /// without a full `Bytecode` domain invalidation).
    fn uses_incremental_loaddefs(&self) -> bool {
        matches!(self, Self::Scoped { domains, .. } if !domains.contains(bootstrap_inputs::InvalidationDomain::Bytecode))
    }

    /// Whether a specific preloaded Lisp source file drifted in content and
    /// must be force-recompiled even if its mtime is not newer than its `.elc`.
    fn is_forced_preloaded(&self, lisp_root: &Path, source: &Path) -> bool {
        let Self::Scoped {
            forced_preloaded, ..
        } = self
        else {
            return false;
        };
        if forced_preloaded.is_empty() {
            return false;
        }
        let Ok(rel) = source.strip_prefix(lisp_root) else {
            return false;
        };
        let key = format!(
            "lisp/{}",
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        );
        forced_preloaded.contains(&key)
    }

    /// Exact set of domains invalidated by this plan.
    fn invalidated_domains(&self) -> bootstrap_inputs::InvalidationSet {
        match self {
            Self::Scoped { domains, .. } => *domains,
            Self::KeepExisting => bootstrap_inputs::InvalidationSet::EMPTY,
        }
    }
}

/// Which manuals the Info stage compiles.  Only a plan that invalidates
/// [`bootstrap_inputs::InvalidationDomain::InfoManuals`] (explicit
/// `--bootstrap-clean`, missing stamp, or `xtask` pipeline change) rebuilds
/// every manual; narrower domain invalidations keep Info incremental.
fn info_selection(options: &FreshBuildOptions, bytecode_plan: &BytecodePlan) -> InfoSelection {
    if bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::InfoManuals)
        || options.bootstrap_clean_mode == BootstrapCleanMode::ForceBootstrapClean
    {
        InfoSelection::All
    } else {
        InfoSelection::Stale
    }
}

/// Delete one generated `.elc`.
///
/// Takes the proof by value so the call site has to name it.  There is no
/// other way to remove bytecode in this pipeline, and no way to obtain a
/// [`WillRecompileLisp`] except out of [`BytecodePlan::Bootstrap`].
fn remove_generated_bytecode(_proof: WillRecompileLisp, path: &Path) -> Result<bool> {
    remove_file_if_exists(path)
}

#[derive(Debug)]
struct ExecutableFingerprintImage {
    path: PathBuf,
    normalized: Vec<u8>,
    slots: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SemanticGrammarKind {
    Bovine,
    Wisent,
}

#[derive(Debug, Clone, Copy)]
struct SemanticGrammarTarget {
    kind: SemanticGrammarKind,
    source_rel: &'static str,
    output_rel: &'static str,
    grammar_rel: &'static str,
}

const SEMANTIC_GRAMMAR_TARGETS: &[SemanticGrammarTarget] = &[
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "c.by",
        output_rel: "cedet/semantic/bovine/c-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "make.by",
        output_rel: "cedet/semantic/bovine/make-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Bovine,
        source_rel: "scheme.by",
        output_rel: "cedet/semantic/bovine/scm-by.el",
        grammar_rel: "cedet/semantic/bovine/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "grammar.wy",
        output_rel: "cedet/semantic/grammar-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "java-tags.wy",
        output_rel: "cedet/semantic/wisent/javat-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "js.wy",
        output_rel: "cedet/semantic/wisent/js-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "python.wy",
        output_rel: "cedet/semantic/wisent/python-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
    SemanticGrammarTarget {
        kind: SemanticGrammarKind::Wisent,
        source_rel: "srecode-template.wy",
        output_rel: "cedet/srecode/srt-wy.el",
        grammar_rel: "cedet/semantic/wisent/grammar.el",
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeimGenerationKind {
    TitDic,
    MiscDic,
    Pinyin,
}

#[derive(Debug, Clone, Copy)]
struct LeimGenerationRule {
    kind: LeimGenerationKind,
    source_rel: &'static str,
    output_rels: &'static [&'static str],
}

#[derive(Debug)]
struct LeimGenerationJob {
    source: PathBuf,
    /// Every file this rule rewrites.  A FAILED job's outputs are deleted so a
    /// partial write cannot mtime-pass as fresh in an incremental run.
    outputs: Vec<PathBuf>,
    args: Vec<OsString>,
}

#[derive(Debug)]
struct GeneratedLispJob {
    name: String,
    args: Vec<OsString>,
    /// The file this job writes, when there is exactly one. A FAILED job's
    /// output is deleted so a partial write can never mtime-pass as fresh
    /// on the next build (generation overwrites in place; there is no
    /// pre-deleting clean step to fall back on).
    output: Option<PathBuf>,
}

const LEIM_GENERATION_RULES: &[LeimGenerationRule] = &[
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/CCDOSPY.tit",
        output_rels: &["leim/quail/CCDOSPY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/Punct.tit",
        output_rels: &["leim/quail/Punct.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/QJ.tit",
        output_rels: &["leim/quail/QJ.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/SW.tit",
        output_rels: &["leim/quail/SW.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/TONEPY.tit",
        output_rels: &["leim/quail/TONEPY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/4Corner.tit",
        output_rels: &["leim/quail/4Corner.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ARRAY30.tit",
        output_rels: &["leim/quail/ARRAY30.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ECDICT.tit",
        output_rels: &["leim/quail/ECDICT.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ETZY.tit",
        output_rels: &["leim/quail/ETZY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/Punct-b5.tit",
        output_rels: &["leim/quail/Punct-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/PY-b5.tit",
        output_rels: &["leim/quail/PY-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/QJ-b5.tit",
        output_rels: &["leim/quail/QJ-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::TitDic,
        source_rel: "CXTERM-DIC/ZOZY.tit",
        output_rels: &["leim/quail/ZOZY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/cangjie-table.b5",
        output_rels: &["leim/quail/tsang-b5.el", "leim/quail/quick-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/cangjie-table.cns",
        output_rels: &["leim/quail/tsang-cns.el", "leim/quail/quick-cns.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/pinyin.map",
        output_rels: &["leim/quail/PY.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/ziranma.cin",
        output_rels: &["leim/quail/ZIRANMA.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/CTLau.html",
        output_rels: &["leim/quail/CTLau.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::MiscDic,
        source_rel: "MISC-DIC/CTLau-b5.html",
        output_rels: &["leim/quail/CTLau-b5.el"],
    },
    LeimGenerationRule {
        kind: LeimGenerationKind::Pinyin,
        source_rel: "MISC-DIC/pinyin.map",
        output_rels: &["language/pinyin.el"],
    },
];

fn main() {
    if let Err(err) = try_main() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn try_main() -> Result<()> {
    let repo_root = repository_root();
    run_xtask(repo_root, env::args_os().skip(1))
}

fn run_xtask(repo_root: PathBuf, args: impl IntoIterator<Item = OsString>) -> Result<()> {
    let mut args = args.into_iter().peekable();
    if matches!(args.peek().and_then(|arg| arg.to_str()), Some("build-info")) {
        args.next();
        return info_manuals::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("pentry-inventory")
    ) {
        args.next();
        return pentry_inventory_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("gnu-defsyms")
    ) {
        args.next();
        return gnu_defsyms_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("upper-snapshots")
    ) {
        args.next();
        return upper_snapshots_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("upper-subrs")
    ) {
        args.next();
        return upper_subrs_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("canonical-subr-plan")
    ) {
        args.next();
        return canonical_subr_plan_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("oracle-preflight")
    ) {
        args.next();
        return oracle_preflight_command::run(&repo_root, args);
    }
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("check-dependency-coherence")
    ) {
        args.next();
        if let Some(unexpected) = args.next() {
            return Err(format!(
                "check-dependency-coherence does not accept arguments; found `{}`",
                unexpected.to_string_lossy()
            )
            .into());
        }
        return dependency_coherence::run(&repo_root);
    }
    if matches!(args.peek().and_then(|arg| arg.to_str()), Some("perf")) {
        args.next();
        // `--no-default-features` keeps the harness buildable on a host without
        // GStreamer development files, which is what the workspace dependency's
        // `default-features = false` used to provide. Add `--features
        // native-video` to get the GStreamer-backed fixture discovery back.
        return run_workspace_cli("neomacs-perf", &["--no-default-features"], args);
    }
    // The standing detector for the missing-GC-root class (DIVERGENCES.md
    // 161/162): run the SHIPPED binary under NEOVM_GC_STRESS=1, which collects
    // at every allocation-bearing safe point. See `gc_stress` for why a green
    // test suite is not evidence here.
    if matches!(args.peek().and_then(|arg| arg.to_str()), Some("gc-stress")) {
        args.next();
        gc_stress::run(&repo_root, args)?;
        return Ok(());
    }
    // Ledger 214: the deliberate re-baselining of the pinned GNU reference.
    // Every attestation refusal names this command, because a pin that can only
    // be changed by hand-editing is a pin whose changes go unrecorded.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("pin-reference")
    ) {
        args.next();
        return run_workspace_cli("neomacs-parity-reference", &[], args);
    }
    // The macOS app/DMG icon pipeline.  macOS has no SVG icon format, and
    // `sips` cannot read SVG, so the packaging script renders the canonical
    // runtime window icon with this command and assembles the `.icns` with
    // `iconutil`.  See `window_icon` for why this is not a `sips` one-liner.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("render-window-icon")
    ) {
        args.next();
        return window_icon::run(&repo_root, args);
    }
    // Shared editor-config fixtures (Doom today, Spacemacs and friends
    // later).  Materialization is an explicit step so a test run never
    // surprises itself with a multi-minute bootstrap; tests skip where the
    // fixture is absent.
    if matches!(args.peek().and_then(|arg| arg.to_str()), Some("infra")) {
        args.next();
        return run_workspace_cli("neomacs-infra", &[], args);
    }
    // Fill the shared sha-verified font cache once. Tests still download on a
    // miss, and a miss panics with FIXTURE-FETCH rather than an assertion.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("font-fixtures")
    ) {
        args.next();
        if let Some(unexpected) = args.next() {
            return Err(format!(
                "font-fixtures does not accept arguments; found `{}`",
                unexpected.to_string_lossy()
            )
            .into());
        }
        return run_workspace_cli(
            "neomacs-test-fonts",
            &["--bin", "prefetch-font-fixtures"],
            std::iter::empty::<OsString>(),
        );
    }
    // Image tests consume the sha-verified cache without downloading on a miss.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("image-fixtures")
    ) {
        args.next();
        if let Some(unexpected) = args.next() {
            return Err(format!(
                "image-fixtures does not accept arguments; found `{}`",
                unexpected.to_string_lossy()
            )
            .into());
        }
        return run_workspace_cli(
            "neomacs-infra",
            &["--bin", "prefetch-image-fixtures"],
            std::iter::empty::<OsString>(),
        );
    }
    // #359 backend-boundary diagnostic: attested GNU GTK3/XWayland versus
    // native Neo Wayland font rasterization. Not a pass/fail test row because
    // it requires real gsd-xsettings, complete GNOME schemas, and a product
    // reference decision on divergence.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("font-xwayland-parity")
    ) {
        args.next();
        if let Some(unexpected) = args.next() {
            return Err(format!(
                "font-xwayland-parity does not accept arguments; found `{}`",
                unexpected.to_string_lossy()
            )
            .into());
        }
        return run_workspace_cli(
            "neomacs-gui-tests",
            &["--bin", "neomacs-font-xwayland-parity"],
            std::iter::empty::<OsString>(),
        );
    }
    // Tree-sitter grammar tests consume the sha-verified grammar cache.
    // With no arguments, prefetch all 35 pins (used by CI); with language
    // names, prefetch only those pins.
    if matches!(
        args.peek().and_then(|arg| arg.to_str()),
        Some("treesit-grammars")
    ) {
        args.next();
        return run_workspace_cli(
            "neomacs-melpa-test-support",
            &["--bin", "prefetch-tree-sitter-grammars"],
            args,
        );
    }
    let options = FreshBuildOptions::parse(repo_root, args)?;
    if options.check {
        let report = rebuild_check::check(&options)?;
        report.print(&options.repo_root);
        if report.has_work() {
            // GNU make -q: 0 when up to date, 1 when work is needed.
            std::process::exit(1);
        }
        return Ok(());
    }
    run_fresh_build(&options)
}

/// Environment inputs of [`FreshBuildOptions::parse`].
///
/// The parser reads two environment values. Injecting them keeps tests
/// hermetic: the P2 baseline's `parse_release_uses_release_bin_dir` expected
/// `/repo/target/release` while an ambient `CARGO_TARGET_DIR` silently won.
/// Production passes [`ParseEnv::from_process`]; tests pass a clean value.
#[derive(Clone, Debug, Default)]
struct ParseEnv {
    cargo_target_dir: Option<OsString>,
    native_comp: bool,
}

impl ParseEnv {
    fn from_process() -> Self {
        Self {
            cargo_target_dir: env::var_os("CARGO_TARGET_DIR"),
            native_comp: env::var("NEOMACS_NATIVE_COMP")
                .is_ok_and(|value| value.eq_ignore_ascii_case("yes")),
        }
    }
}

impl FreshBuildOptions {
    fn parse(
        repo_root: PathBuf,
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<FreshBuildOptions> {
        Self::parse_with_env(repo_root, args, ParseEnv::from_process())
    }

    fn parse_with_env(
        repo_root: PathBuf,
        args: impl IntoIterator<Item = OsString>,
        parse_env: ParseEnv,
    ) -> Result<FreshBuildOptions> {
        let mut args = args.into_iter().peekable();

        if matches!(args.peek(), Some(arg) if arg == "help" || arg == "--help" || arg == "-h") {
            print_usage();
            std::process::exit(0);
        }

        if matches!(args.peek(), Some(arg) if arg == "fresh-build") {
            args.next();
        }

        let production_capabilities = ProductionCapabilities::for_host()?;
        let mut runtime_root = repo_root.clone();
        let mut bin_dir = None;
        let mut profile: Option<BuildProfile> = None;
        let mut cargo_jobs = CargoJobBudget::Inherit;
        let mut dry_run = false;
        let mut check = false;
        let mut bootstrap_clean = false;
        let mut incremental_explicit = false;
        let mut native_comp = parse_env.native_comp;
        let mut skip_build = false;
        let mut no_byte_compile = false;
        let mut features: Vec<RequestedCargoFeature> = Vec::new();
        let mut aot_preload = AotPreloadMode::Disabled;

        while let Some(arg) = args.next() {
            match arg.to_string_lossy().as_ref() {
                "--bin-dir" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--bin-dir requires a path".to_string())?;
                    bin_dir = Some(resolve_cli_path(&repo_root, value));
                }
                "--runtime-root" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--runtime-root requires a path".to_string())?;
                    runtime_root = resolve_cli_path(&repo_root, value);
                }
                "--release" => profile = Some(BuildProfile::Release),
                "--profile" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--profile requires a profile name".to_string())?;
                    profile = Some(BuildProfile::parse(value.to_string_lossy().trim()));
                }
                "--low-memory" => {
                    if cargo_jobs != CargoJobBudget::Inherit {
                        return Err("Cargo job budget may be selected only once".into());
                    }
                    cargo_jobs = CargoJobBudget::Explicit(CargoJobCount::new(1)?);
                }
                "--jobs" => {
                    if cargo_jobs != CargoJobBudget::Inherit {
                        return Err("Cargo job budget may be selected only once".into());
                    }
                    let raw = args
                        .next()
                        .ok_or_else(|| "--jobs requires a positive integer".to_string())?;
                    let value = raw
                        .to_string_lossy()
                        .parse::<usize>()
                        .map_err(|_| "--jobs requires a positive integer")?;
                    cargo_jobs = CargoJobBudget::Explicit(CargoJobCount::new(value)?);
                }
                "--dry-run" => dry_run = true,
                "--check" => check = true,
                "--incremental" => incremental_explicit = true,
                "--bootstrap-clean" => bootstrap_clean = true,
                "--native-comp" => native_comp = true,
                "--no-native-comp" => native_comp = false,
                "--skip-build" => skip_build = true,
                "--no-byte-compile" => no_byte_compile = true,
                "--aot-preload" => aot_preload = AotPreloadMode::Explicit,
                "--no-aot-preload" => aot_preload = AotPreloadMode::Disabled,
                "--features" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--features requires a comma-separated list".to_string())?;
                    features = value
                        .to_string_lossy()
                        .split(',')
                        .filter_map(RequestedCargoFeature::parse)
                        .collect();
                }
                "--help" | "-h" => {
                    print_usage();
                    std::process::exit(0);
                }
                other => {
                    return Err(format!("unknown option: {other}\n\n{}", usage_text()).into());
                }
            }
        }

        if check && dry_run {
            return Err(
                "--check is a read-only staleness query; it cannot be combined with --dry-run"
                    .into(),
            );
        }
        if bootstrap_clean && incremental_explicit {
            return Err("--bootstrap-clean removes bytecode and generated sources; \
                 --incremental keeps them, so the two are mutually exclusive"
                .into());
        }
        if incremental_explicit && no_byte_compile {
            return Err(
                "--incremental rebuilds stale bytecode; it cannot be combined with \
                 --no-byte-compile"
                    .into(),
            );
        }
        let bootstrap_clean_mode = if bootstrap_clean {
            BootstrapCleanMode::ForceBootstrapClean
        } else if incremental_explicit {
            BootstrapCleanMode::ExplicitIncremental
        } else {
            BootstrapCleanMode::Auto
        };
        let profile = match profile {
            Some(profile) => profile,
            // --check builds nothing; when no profile is named it defaults to
            // `release` so it inspects `target/release/neomacs.fresh-build-stamp`.
            None if check => BuildProfile::Release,
            None => {
                return Err(
                    "fresh-build must be used with --release or --profile NAME.\n\n\
                 fresh-build builds the runnable GNU-shaped runtime pipeline \
                 (cargo build, temacs bootstrap, byte-compilation, pdump). \
                 Re-run with:\n    cargo xtask fresh-build --release\n\
                 or, for a symbol-preserving profiling build that leaves target/release \
                 alone:\n    cargo xtask fresh-build --profile profiling"
                        .to_string()
                        .into(),
                );
            }
        };
        // The pipeline byte-compiles the whole Lisp tree with the binary it
        // just built, so a profile whose workspace crates compile below
        // opt-level 3 makes that work slower; dev is opt-level 2, and the
        // numbers here were measured at opt-level 0.  Measured on a 32-core
        // host (2026-11-27): the full-tree compile-main pass took 165 s at
        // opt-level 0 against 19 s at opt-level 3, and the single-process load
        // scan 191 s against 7 s; a single-core compile extrapolates to about
        // 30 minutes.
        //
        // That is minutes, not hours, on a fast machine, and it is bounded by
        // hardware the profile name cannot describe, so it is a warning rather
        // than a refusal: `--profile dev` byte-compiles when asked.  On slower
        // machines prefer `--no-byte-compile` (reuse existing .elc files) for
        // debug-assertion iteration, or `--profile release-fast` for an
        // optimized build.
        //
        // `debug` is not a valid Cargo profile name (Cargo's built-in profile
        // is `dev`, which outputs to `target/debug`).
        if matches!(profile, BuildProfile::Debug | BuildProfile::Test) {
            return Err(format!(
                "fresh-build cannot use the `{}` profile: use `--profile dev` for a \
                 debug build (workspace crates at opt-level 2; outputs to target/debug), or \
                 `--profile release-fast` for fast incremental optimized builds.",
                profile.as_name()
            )
            .into());
        }
        if !check && !profile.is_optimized() && !no_byte_compile {
            eprintln!(
                "warning: byte-compiling the Lisp tree with the `{}` profile, whose workspace\n         \
                 crates compile below opt-level 3. Measured at opt-level 0: ~5-9x slower per\n         \
                 file and ~27x slower for the load scan than an optimized build. Use\n         \
                 --no-byte-compile to reuse existing .elc files, or --profile release-fast\n         \
                 for an optimized build.",
                profile.as_name()
            );
        }

        let bin_dir = bin_dir.unwrap_or_else(|| {
            default_bin_dir_with_target(&repo_root, &profile, parse_env.cargo_target_dir.as_deref())
        });

        Ok(FreshBuildOptions {
            repo_root,
            runtime_root,
            bin_dir,
            profile,
            production_capabilities,
            cargo_jobs,
            dry_run,
            check,
            bootstrap_clean_mode,
            native_comp,
            skip_build,
            no_byte_compile,
            features,
            aot_preload,
        })
    }
}

/// The cargo invocation that runs one of the workspace's own CLI crates.
///
/// xtask is a command launcher, so the commands it does not implement are
/// spawned rather than linked. Linking them put their dependency trees --
/// twenty-three crates, and `neomacs-perf`'s default features pull GStreamer --
/// into every `cargo xtask fresh-build`, including the five release jobs, for
/// commands a release never runs.
fn workspace_cli_command(
    package: &str,
    cargo_flags: &[&str],
    args: impl IntoIterator<Item = OsString>,
) -> Command {
    let mut command = Command::new(cargo_program());
    command.arg("run").arg("--quiet").arg("-p").arg(package);
    command.args(cargo_flags);
    command.arg("--");
    command.args(args);
    command
}

/// Run [`workspace_cli_command`] and adopt its outcome as this command's own.
///
/// A failing child has already said why on this terminal, so its exit code is
/// forwarded rather than wrapped: an extra `error: … failed: exit status: 1`
/// above the real message only buries it.
fn run_workspace_cli(
    package: &str,
    cargo_flags: &[&str],
    args: impl IntoIterator<Item = OsString>,
) -> Result<()> {
    let status = workspace_cli_command(package, cargo_flags, args)
        .status()
        .map_err(|error| format!("failed to launch {package}: {error}"))?;
    if status.success() {
        return Ok(());
    }
    std::process::exit(status.code().unwrap_or(1));
}

fn repository_root() -> PathBuf {
    env::var_os("NEXTEST_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")))
}

fn default_bin_dir(repo_root: &Path, profile: &BuildProfile) -> PathBuf {
    default_bin_dir_with_target(
        repo_root,
        profile,
        env::var_os("CARGO_TARGET_DIR").as_deref(),
    )
}

fn default_bin_dir_with_target(
    repo_root: &Path,
    profile: &BuildProfile,
    cargo_target_dir: Option<&OsStr>,
) -> PathBuf {
    cargo_target_dir
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                repo_root.join(path)
            }
        })
        .unwrap_or_else(|| repo_root.join("target"))
        .join(profile.target_subdir())
}

fn resolve_cli_path(repo_root: &Path, raw: OsString) -> PathBuf {
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    }
}

/// A cargo profile `fresh-build` was asked to build with.
///
/// Cargo profiles are user-extensible, so this is deliberately NOT a closed
/// set: `Custom` carries anything defined in Cargo.toml that xtask has no
/// opinion about. What the enum buys is that the profiles xtask *does* reason
/// about are named values rather than string comparisons -- in particular the
/// PGO classification below. Instrumentation is a build role, not a profile;
/// that role enters the lower pipeline directly after building its editor.
#[derive(Clone, Debug, PartialEq, Eq, strum::IntoStaticStr, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
enum BuildProfile {
    /// Fat-LTO, single-codegen-unit shipping build.
    Release,
    /// Fast incremental optimized build (no fat LTO, parallel codegen, no debug info).
    ReleaseFast,
    Profiling,
    /// Profile-guided shipping build.
    ReleasePgo,
    /// Profile-guided profiling build with shipping codegen in its own directory.
    ReleasePgoProfiling,
    /// Debug build (outputs to target/debug): workspace crates at opt-level 2,
    /// dependencies at 3. Byte-compiling with it works but is slower than an
    /// optimized build.
    Dev,
    Debug,
    Test,
    #[strum(disabled)]
    Custom(String),
}

impl BuildProfile {
    fn parse(name: &str) -> Self {
        use std::str::FromStr;
        Self::from_str(name).unwrap_or_else(|_| Self::Custom(name.to_string()))
    }

    /// The name to hand cargo, and the `target/<dir>` it writes to.
    fn as_name(&self) -> &str {
        match self {
            Self::Custom(name) => name,
            other => other.into(),
        }
    }

    /// Whether this profile CONSUMES a PGO profile, so `fresh-build` must run
    /// the instrument-train-merge passes first.
    ///
    /// Generation uses an explicit build role and never re-enters this dispatcher.
    fn consumes_pgo(&self) -> bool {
        matches!(self, Self::ReleasePgo | Self::ReleasePgoProfiling)
    }

    /// Optimized enough to byte-compile the Lisp tree with.  `dev` compiles its
    /// workspace crates at opt-level 2, below the release profiles, so it does
    /// not count.
    fn is_optimized(&self) -> bool {
        !matches!(self, Self::Dev | Self::Debug | Self::Test)
    }

    /// Directory name cargo writes this profile's artifacts into.
    ///
    /// Cargo does not simply use the profile name: `dev` and `test` share
    /// `target/debug`, and `bench` shares `target/release`.
    fn target_subdir(&self) -> &str {
        match self {
            Self::Dev | Self::Test => "debug",
            Self::Custom(name) if name == "bench" => "release",
            other => other.as_name(),
        }
    }
}

/// A skipped Rust build never starts instrumentation, training, or deletion.
fn run_fresh_build(options: &FreshBuildOptions) -> Result<()> {
    match pgo::FreshBuildOperation::for_options(options) {
        pgo::FreshBuildOperation::ExistingProduct | pgo::FreshBuildOperation::BuildProduct => {
            run_fresh_build_inner(options, &[])
        }
        pgo::FreshBuildOperation::NativePgo => pgo::run(options),
    }
}

/// Normal build-owned image producers omit volatile build metadata.
///
/// This process-local recipe holds no evaluator state and is shared by printed
/// plans and executed commands. Ordinary editor CLI invocations retain their
/// existing include-build-details default.
#[derive(Clone, Copy, Debug)]
enum DumpProducerStage {
    Bootstrap,
    Final,
}

fn dump_producer_args(stage: DumpProducerStage) -> [OsString; 5] {
    let mode = match stage {
        DumpProducerStage::Bootstrap => "--temacs=pbootstrap",
        DumpProducerStage::Final => "--temacs=pdump",
    };
    [
        OsString::from("--batch"),
        OsString::from("--no-build-details"),
        OsString::from("-l"),
        OsString::from("loadup"),
        OsString::from(mode),
    ]
}

fn run_fresh_build_inner(
    options: &FreshBuildOptions,
    build_envs: &[(OsString, OsString)],
) -> Result<()> {
    run_fresh_build_pipeline(options, build_envs, &[])
}

/// Extra runtime environment belongs only to this synchronous producer tree.
/// PGO uses it to keep preparation counters outside the two training passes.
fn run_fresh_build_pipeline(
    options: &FreshBuildOptions,
    build_envs: &[(OsString, OsString)],
    runtime_envs: &[(OsString, OsString)],
) -> Result<()> {
    let paths = pipeline_paths(options);
    ensure_runtime_inputs(&paths)?;

    if !options.skip_build {
        let cargo_args = initial_cargo_build_args(options);
        let cargo_envs = cargo_build_envs(options, build_envs);
        run_command(
            options,
            &options.repo_root,
            &cargo_program(),
            &cargo_args,
            &cargo_envs,
        )?;
    }

    if !options.dry_run {
        verify_built_product(options, &paths.final_bin)?;
    }

    patch_primary_executable_fingerprint(options, &paths)?;
    copy_executable_role_images(options, &paths)?;

    // macOS: re-sign all role binaries after patching.  Patching the pdump
    // fingerprint modifies the executable image in-place, which invalidates
    // the code signature.  Without a fresh ad-hoc signature the kernel sends
    // SIGKILL when the binary is executed (exit status: signal 9).
    #[cfg(target_os = "macos")]
    {
        for bin in [&paths.temacs, &paths.bootstrap, &paths.final_bin] {
            if bin.exists() {
                let status = std::process::Command::new("codesign")
                    .args(["--force", "--sign", "-", bin.to_str().unwrap()])
                    .status()?;
                if !status.success() {
                    return Err(format!("codesign failed on {}", bin.display()).into());
                }
            }
        }
    }

    if !options.dry_run {
        ensure_binaries_exist(&paths)?;
    }

    let mut envs = runtime_envs.to_vec();
    envs.push((
        OsString::from("NEOMACS_RUNTIME_ROOT"),
        options.runtime_root.as_os_str().to_os_string(),
    ));
    let loaddefs_el = paths.lisp_root.join("loaddefs.el");
    let theme_loaddefs_el = paths.lisp_root.join("theme-loaddefs.el");
    let ldefs_boot = paths.lisp_root.join("ldefs-boot.el");

    // Ledger 207.  Every step below that removes a `.elc` is handed this, and
    // can only act on the `Bootstrap` arm -- so "delete bytecode this run will
    // never rebuild" is not a state the pipeline can reach.  On a default run,
    // `resolve_bootstrap_plan` compares the bootstrap-sensitive input
    // fingerprint against the fresh-build stamp beside `paths.final_bin` and
    // promotes `Incremental -> Bootstrap` automatically when inputs drifted or
    // the stamp is missing.
    let (bytecode_plan, bootstrap_resolution) = resolve_bootstrap_plan(options, &paths)?;
    log_bootstrap_plan_decision(options, &bootstrap_resolution.decision);

    // Before ANY generator runs, and before the three `remove_stale_*` steps
    // below destroy what it would be compared against: hash and stamp every
    // `.el` under lisp/, so a file that is regenerated with identical bytes can
    // have its timestamp put back afterwards.  Without this, every fresh-build
    // hands ~30 unchanged grammar and Unicode tables a new mtime, and a
    // `--no-byte-compile` run leaves all of them newer than the `.elc` nobody
    // recompiled -- 2,384 correct refusals in a peer's suite.  Ledger 206.
    let unchanged_source_mtimes = if options.dry_run {
        None
    } else {
        Some(UnchangedSourceMtimes::capture(&paths.lisp_root)?)
    };

    // lisp/ldefs-boot.el is the ONE tracked file this pipeline overwrites: it
    // is the bootstrap fallback `(load "ldefs-boot.el")` used while loaddefs.el
    // does not exist yet, and GNU's comment in loadup.el keeps the tracked copy
    // as the repository's bootstrap autoload snapshot
    // (`admin/update_autogen` refreshes it periodically, not every build).
    // The final dump runs loadup AFTER loaddefs.el exists, so it loads the
    // generated loaddefs.el, not this file; restoring the tracked bytes after
    // the dump cannot change the runtime.  The local build scripts restored
    // this file with `git checkout --` after fresh-build, which would make the
    // fresh-build stamp's manifest stale; the restore belongs here, before the
    // stamp, and needs no `.git` (a remote lane copy has none).
    let tracked_ldefs_boot = if options.dry_run {
        None
    } else {
        fs::read(&ldefs_boot).ok()
    };

    apply_bootstrap_clean_sweep(&bytecode_plan, options, &paths)?;
    // GNU src/Makefile.in makes temacs depend on the generated charset
    // translation tables plus the AWK-generated Unicode helpers needed by
    // early loadup.  These are source artifacts in lisp/international/, but
    // they are intentionally not tracked in Git.
    run_early_international_generation(options, &paths)?;
    // GNU src/Makefile.in runs `make -C ../lisp update-subdirs` before
    // bootstrap-emacs is dumped, so the bootstrap load path sees current
    // generated subdirectory metadata.
    run_update_subdirs(options, &paths)?;

    run_captured_step(
        options,
        &options.repo_root,
        &paths.temacs,
        &dump_producer_args(DumpProducerStage::Bootstrap),
        &envs,
    )?;

    if !options.no_byte_compile {
        // ---------------------------------------------------------------
        // COMPILE_FIRST: byte-compile the compiler infrastructure.
        //
        // GNU lisp/Makefile.in compiles COMPILE_FIRST files ONE AT A TIME,
        // each in a SEPARATE emacs process, in the listed order:
        //   macroexp.elc → cconv.elc → byte-opt.elc → bytecomp.elc
        //   → loaddefs-gen.elc → radix-tree.elc
        //
        // This ordering is critical: each file is compiled with a compiler
        // that already has the previously-compiled .elc files loaded,
        // making each successive compilation faster.  The comment in GNU's
        // Makefile explains: "They're ordered by size, so we use the
        // slowest-compiler on the smallest file and move to larger files
        // as the compiler gets faster."
        //
        // This MUST run before loaddefs generation, because
        // loaddefs-generate--emacs-batch loads bytecomp.el which loads
        // byte-opt.el.  Without compiled .elc files, the pcase macro
        // expansion in byte-opt.el runs as interpreted elisp and hangs.
        // ---------------------------------------------------------------
        let compile_first_sources =
            parse_compile_first_sources(&paths.makefile_in, &paths.lisp_root, options.native_comp)?;
        let compile_first_sources: Vec<PathBuf> = compile_first_sources
            .into_iter()
            .filter(|source| options.dry_run || compile_first_needs_rebuild(source))
            .collect();
        // Compile one file at a time, each in its own bootstrap-neomacs
        // process.  This matches GNU's make suffix rule which runs
        // `$(emacs) -f batch-byte-compile $<` per file.  Each process
        // picks up the .elc files from previous compilations.
        for source in &compile_first_sources {
            let compile_args = compile_first_args_for_source(options.native_comp, source);
            run_captured_step(
                options,
                &options.repo_root,
                &paths.bootstrap,
                &compile_args,
                &envs,
            )?;
        }
    }

    // GNU src/Makefile.in generates the full Unicode data set with
    // bootstrap-emacs before final dumping and before Lisp files such as
    // ucs-normalize.el are byte-compiled.  On a Bootstrap plan, force
    // regeneration in-place regardless of mtimes so content-drifted unidata
    // inputs or an updated compiler/dumper cannot leave stale unidata outputs.
    run_unidata_lisp_generation(options, &paths, &envs, &bytecode_plan)?;

    // GNU lisp/Makefile.in makes both autoloads and compile-main depend on
    // gen-lisp.  This generates Lisp sources that are intentionally not
    // checked into the Neomacs tree, such as leim-list.el and CEDET parser
    // tables, before autoload scanning and byte compilation see the tree.
    run_gen_lisp(options, &paths, &envs)?;

    // ---------------------------------------------------------------
    // Loaddefs generation: uses the now-compiled .elc files.
    //
    // This mirrors GNU lisp/Makefile.in's `autoloads-force` target:
    // bootstrap-neomacs loads loaddefs-gen.elc and runs loaddefs-generate
    // with GENERATE-FULL non-nil.  The same call writes lisp/loaddefs.el,
    // lisp/theme-loaddefs.el, and secondary loaddefs such as
    // org/org-loaddefs.el and dired-loaddefs.el.
    // ---------------------------------------------------------------
    // GNU lisp/Makefile.in guarantees loaddefs-gen.elc exists here by make
    // dependency ($(lisp)/loaddefs.el depends on $(LOADDEFS_GEN), which the
    // compile rules build first).  A --no-byte-compile Neomacs pipeline
    // deliberately drops that guarantee, so on a pristine source-only tree
    // the .elc is absent; fall back to loading loaddefs-gen.el from source.
    //
    // THE FALLBACK IS NOT FAITHFUL, and the comment here used to say it was
    // ("produces the identical generated loaddefs set (only the scrape itself
    // runs slower)").  Ledger 206 §9.1 measured it dropping `\\{flymake-mode-map}`
    // and `\\{rectangle-mark-mode-map}` from the generated set; ledger 207
    // measured a --no-byte-compile tree's ldefs-boot.el at 1634580 bytes
    // against the full build's 1634631, and ledger 202's refusal named
    // lisp/loaddefs.el stale afterwards because the bytes had genuinely moved.
    // So a --no-byte-compile tree is not a cheap substitute for a full build
    // in any measurement, and this fallback is a way to finish, not a way to
    // get the same answer.  Correcting the claim rather than the fallback:
    // making it faithful means byte-compiling loaddefs-gen.el, which is the
    // one thing the flag exists to skip.
    let loaddefs_gen = {
        let compiled = paths.lisp_root.join("emacs-lisp/loaddefs-gen.elc");
        if compiled.is_file() {
            compiled
        } else {
            paths.lisp_root.join("emacs-lisp/loaddefs-gen.el")
        }
    };
    let loaddefs_dirs = loaddefs_dirs(&paths.lisp_root)?;
    let loaddefs_args = loaddefs_generation_args(&loaddefs_gen, &loaddefs_dirs);
    remove_primary_loaddefs_for_regeneration(
        &bytecode_plan,
        options,
        &paths,
        &loaddefs_el,
        &theme_loaddefs_el,
    )?;
    // GNU's `autoloads-force` removes only the primary `loaddefs.el` here.
    // Secondary loaddefs are also bootstrap inputs: custom autoload macros
    // can require their previous generated definitions while this full scrape
    // loads source files.  In particular, `tramp-compat.el` deliberately
    // requires `tramp-loaddefs` as its autoload-generation guard.  Keep every
    // secondary source and its bytecode loadable until the producer succeeds.
    //
    // A pre-generation filename sweep cannot distinguish a stale output from
    // a required seed.  If obsolete secondary outputs ever need pruning, the
    // generator must first expose a manifest and pruning must consume a
    // successful-generation proof after this command returns.
    run_captured_step(
        options,
        &options.repo_root,
        &paths.bootstrap,
        &loaddefs_args,
        &envs,
    )?;
    remove_loaddefs_outputs_still_recording_a_removed_source(&bytecode_plan, options, &paths)?;

    // GNU's plain `make` does not rebuild the tracked ldefs-boot.el: its rule
    // depends on autoloads-force, and `all` does not request it.  Only when
    // the `Bytecode` domain is invalidated do we refresh the bootstrap snapshot.
    if bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Bytecode) {
        print_synthetic_step(&format!(
            "generate {} from {}",
            ldefs_boot.display(),
            loaddefs_el.display()
        ));
        if !options.dry_run {
            validate_primary_loaddefs(&loaddefs_el)?;
            write_ldefs_boot(&loaddefs_el, &ldefs_boot)?;
        }
    } else if !options.dry_run {
        validate_primary_loaddefs(&loaddefs_el)?;
    }

    // GNU lisp/Makefile.in's top-level `all' target explicitly includes
    // cus-load.el and finder-inf.el because ordinary dependencies do not
    // request them.  They are independent targets, and both generated files
    // mark themselves no-byte-compile, so run them together before the final
    // dump sees the completed generated-source set.
    run_custom_finder_generation(options, &paths, &envs)?;

    // Every generator has now run.  Undo the timestamp on each generated `.el`
    // whose bytes came out identical, BEFORE the byte-compile passes below read
    // those timestamps to decide what to recompile -- so "regenerated" means
    // "changed" again, which is what every mtime consumer here, in GNU's
    // `%.elc: %.el` rule, and in `Fload` already assumes.  Ledger 206.
    if let Some(captured) = &unchanged_source_mtimes {
        let restored = captured.restore_unchanged()?;
        if restored > 0 {
            print_synthetic_step("restore mtimes of regenerated-but-unchanged Lisp sources");
            println!(
                "  INFO  restored {restored} generated .el file{} that were rewritten with identical bytes",
                if restored == 1 { "" } else { "s" }
            );
        }
    }

    // GNU `make install` copies the binary last, so its timestamp is newer
    // than every .el file — `byte-compile-refresh-preloaded` never reloads
    // anything.  Loaddefs generation above wrote generated .el files (e.g.
    // ldefs-boot.el, theme-loaddefs.el) that are now newer than the pdump
    // created by the earlier pbootstrap step.  Touch the pdump to match
    // GNU's invariant: the dump is always the newest file.
    //
    // Without this, bootstrap-neomacs in the preloaded compile step would
    // detect those generated files as "stale" and reload them as source,
    // wasting ~200ms per file on the 3-pass load (full-file read + UTF-8
    // decode + eager macroexpand).
    touch_bootstrap_pdump(options, &paths.bootstrap)?;

    // GNU src/Makefile.in generates src/lisp.mk from loadup.el, then makes
    // the final emacs target depend on that preloaded Lisp set.  That means
    // loadup's libraries are byte-compiled by bootstrap-emacs before the final
    // pdump, while the broad lisp/compile-main pass still runs later.
    if !options.no_byte_compile {
        run_preloaded_lisp_byte_compile(options, &paths, &envs, &bytecode_plan)?;
    }

    // R2-B1 dry-run gate (resolution B): when `--aot-preload --dry-run`, run the
    // dump FOR REAL with `NEOVM_AOT_PRELOAD_DRY_RUN=1` so the in-neomacs producer
    // LOGS its candidates + dedup stats (skipping link/write), then stop. This is
    // the only way to observe the producer enumeration — it needs a live neomacs
    // process — so this combination intentionally executes the dump even under
    // `--dry-run` (logged explicitly below so it is not a silent contract break).
    if options.aot_preload == AotPreloadMode::Explicit && options.dry_run {
        run_aot_preload_dry_run_gate(options, &paths, &envs)?;
        return Ok(());
    }

    print_synthetic_step("dump final Emacs executable (GNU temacs --temacs=pdump)");
    // R2-B1: dump-time AOT preload (resolution B). The preload `.so` is built
    // INSIDE the neomacs dump process — `dump-emacs-portable`, after the pdump is
    // written, gated by `NEOVM_AOT_PRELOAD`. That process owns the patched
    // fingerprint slot + the live obarray (the #A eq-identity source), so the
    // emitted `.so`'s content-hashes + the manifest fingerprint match the runtime
    // by construction (xtask cannot satisfy the pdump fingerprint check itself).
    // xtask only sets the env here + verifies the artifacts afterward.
    let pdump_envs = aot_preload_dump_envs(options, &envs);
    prepare_aot_preload_artifacts(options, &paths)?;
    run_captured_step(
        options,
        &options.repo_root,
        &paths.temacs,
        &dump_producer_args(DumpProducerStage::Final),
        &pdump_envs,
    )?;

    // Verify the in-neomacs producer actually emitted the artifacts (real run).
    if options.aot_preload.enabled() && !options.dry_run {
        verify_aot_preload_artifacts(&paths)?;
    }

    // GNU top-level Makefile.in makes `lisp' depend on `src', so the general
    // lisp/compile-main pass uses the final dumped src/emacs, not
    // bootstrap-emacs.  This matters for Unicode property users such as
    // sgml-mode and char-fold: charprop.el is generated after pbootstrap, then
    // loaded into the final pdump before the broad Lisp byte-compile pass.
    if !options.no_byte_compile {
        run_compile_main(options, &paths, &envs)?;
    }

    // GNU top-level Makefile.in makes `info` part of `actual-all`, after the
    // editor that exports the Org manuals exists (`misc-info: lisp`).  Each
    // `foo.info` is a file target there: only a manual whose prerequisites
    // changed is compiled again, and `--bootstrap-clean` compiles them all.
    info_manuals::build(
        &options.repo_root,
        &options.runtime_root,
        &paths.final_bin,
        options.dry_run,
        info_selection(options, &bytecode_plan),
    )?;

    // Put the tracked bootstrap autoloads back BEFORE the stamp hashes the
    // tree.  The final dump above ran loadup with loaddefs.el present, so it
    // consumed the generated autoloads; ldefs-boot.el is only the bootstrap
    // fallback, and the tree the stamp describes must be the checkout's.
    if let Some(original) = &tracked_ldefs_boot {
        if restore_tracked_ldefs_boot(original, &ldefs_boot)? {
            print_synthetic_step("restore the tracked lisp/ldefs-boot.el bytes");
            println!(
                "  INFO  the dump loaded the generated loaddefs.el; the tracked bootstrap autoloads are restored before the stamp"
            );
        }
    }

    // The fresh-build stamp attests this binary to the Lisp tree it was built
    // with and records the bootstrap-sensitive input fingerprint (`v2`) so the
    // next default run can stay incremental when those inputs did not move.
    // Written last, after the final dump and the compile-main pass, so both
    // the binary and every .elc are final.
    if !options.dry_run {
        let stamp = finalize_fresh_build_stamp(&paths, &bootstrap_resolution)?;
        println!("  INFO  stamp {}", stamp.display());
    }

    let mode = options.profile.as_name();
    println!(
        concat!(
            "+ xtask fresh-build finished successfully ({mode})\n",
            "  bin      = {bin}\n",
            "  runtime  = {rt}\n",
            "  repo     = {repo}\n",
            "  options  = skip_build={sb} no_byte_compile={nbc} aot_preload={aot} bootstrap_clean={bc}",
        ),
        mode = mode,
        bin = options.bin_dir.display(),
        rt = options.runtime_root.display(),
        repo = options.repo_root.display(),
        sb = options.skip_build,
        nbc = options.no_byte_compile,
        aot = options.aot_preload.enabled(),
        bc = bytecode_plan.is_full_bootstrap_clean(),
    );
    Ok(())
}

/// Audit bootstrap-sensitive inputs against the existing fresh-build stamp and
/// resolve the effective [`BytecodePlan`] for this run.
fn resolve_bootstrap_plan(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<(BytecodePlan, BootstrapPlanResolution)> {
    let audit = bootstrap_inputs::audit(options, paths)?;
    let (plan, decision) = BytecodePlan::resolve(options, audit.drift);
    Ok((
        plan,
        BootstrapPlanResolution {
            decision,
            current_inputs: audit.current,
            previous_inputs: audit.previous,
        },
    ))
}

fn log_bootstrap_plan_decision(options: &FreshBuildOptions, decision: &BootstrapPlanDecision) {
    match decision {
        BootstrapPlanDecision::AutoEscalatedBootstrapClean(drift) => {
            if let Some(reason) = drift.escalation_reason(&options.repo_root) {
                print_synthetic_step(&reason);
            }
        }
        BootstrapPlanDecision::ExplicitIncrementalOptOut(drift) => {
            if let Some(summary) = drift.drift_summary(&options.repo_root) {
                eprintln!(
                    "warning: bootstrap needed ({summary}), but --incremental \
                     was passed explicitly; honoring opt-out (keeping existing bytecode and \
                     generated sources)"
                );
            }
        }
        BootstrapPlanDecision::KeepExisting
        | BootstrapPlanDecision::ExplicitBootstrapClean
        | BootstrapPlanDecision::IncrementalClean
        | BootstrapPlanDecision::ExplicitIncrementalClean => {}
    }
}

/// Run the bootstrap-clean sweep when `bytecode_plan` is `Bootstrap`.
///
/// GNU's bootstrap-clean removes Lisp bytecode before building
/// bootstrap-emacs while keeping primary loaddefs sources available for
/// pbootstrap/COMPILE_FIRST (GNU removes loaddefs.el later, in
/// autoloads-force, immediately before regenerating it).
///
/// Unidata outputs are NOT removed here: GNU's bootstrap-clean ritual deleted
/// them long before regeneration, so any failure in between left
/// charprop.el/uni-*.el missing. The outputs are pure functions of tracked
/// admin/unidata inputs, so `run_unidata_lisp_generation` regenerates them
/// when needed and deletes a failed job's partial output.
fn apply_bootstrap_clean_sweep(
    bytecode_plan: &BytecodePlan,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    if let Some(proof) = bytecode_plan.bootstrap_clean_proof() {
        remove_stale_lisp_bytecode(proof, options, paths)?;
    }
    if let Some(permit) = bytecode_plan.permit_for::<LeimClean>() {
        remove_stale_generated_leim_sources(permit, options, paths)?;
    }
    if let Some(permit) = bytecode_plan.permit_for::<CustomFinderClean>() {
        remove_stale_generated_custom_finder_sources(permit, options, paths)?;
    }
    if let Some(permit) = bytecode_plan.permit_for::<SemanticGrammarsClean>() {
        remove_stale_semantic_grammar_outputs(permit, options, paths)?;
    }
    Ok(())
}

/// Write the fresh-build stamp beside `paths.final_bin`, recording the current
/// bootstrap-sensitive input fingerprint.  A run that opted out of a needed
/// bootstrap sweep (`--incremental` opt-out or `--no-byte-compile`) records the
/// prior fingerprint so the drift persists; if it has no prior fingerprint to
/// preserve, it writes no stamp, leaving the binary unattested so the next
/// default run escalates and `verify` refuses to oracle-attest a drifted build.
fn finalize_fresh_build_stamp(
    paths: &PipelinePaths,
    resolution: &BootstrapPlanResolution,
) -> Result<PathBuf> {
    print_synthetic_step(
        "write the fresh-build stamp (binary sha256 + generated-Lisp manifest + bootstrap-input fingerprint)",
    );
    if let Some(fingerprint) = resolution.stamp_inputs_to_write() {
        neomacs_test_env::fresh_build_stamp::write_stamp_with_bootstrap_inputs(
            &paths.final_bin,
            &paths.lisp_root,
            fingerprint,
        )?;
    }
    Ok(neomacs_test_env::fresh_build_stamp::stamp_path(
        &paths.final_bin,
    ))
}

// R2-B1: dump-time AOT preload (resolution B). The producer lives ENTIRELY in
// neovm-core and runs INSIDE the neomacs `dump-emacs-portable` builtin (after the
// pdump is written), gated by the env vars below. That process owns the patched
// pdump fingerprint slot + the live obarray, so the emitted `.so` matches the
// runtime by construction; xtask only sets the env + verifies the artifacts.
// (xtask deliberately does NOT link neovm-core — it cannot satisfy the pdump
// fingerprint check, which is why the in-xtask-load approach was abandoned.)

/// Enable the in-neomacs preload producer for the dump process.
const AOT_PRELOAD_ENV: &str = "NEOVM_AOT_PRELOAD";
/// Make the in-neomacs producer LOG candidates + stats without linking/writing.
const AOT_PRELOAD_DRY_RUN_ENV: &str = "NEOVM_AOT_PRELOAD_DRY_RUN";
/// Artifact names the in-neomacs producer writes beside the pdump (must match
/// `aot::PRELOAD_SO_NAME` / `aot::PRELOAD_MANIFEST_NAME` in neovm-core).
const PRELOAD_SO_NAME: &str = "libneomacs-preload.so";
const PRELOAD_MANIFEST_NAME: &str = "libneomacs-preload.manifest";

/// Build the env for the `--temacs=pdump` step: the base `envs` plus
/// `NEOVM_AOT_PRELOAD=1` when `--aot-preload` (real run). The dry-run gate uses a
/// separate path ([`run_aot_preload_dry_run_gate`]), so this only ever sets the
/// real-build flag.
fn aot_preload_dump_envs(
    options: &FreshBuildOptions,
    base: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut envs = base.to_vec();
    if options.aot_preload.enabled() {
        envs.push((OsString::from(AOT_PRELOAD_ENV), OsString::from("1")));
    }
    envs
}

/// R2-B1 dry-run gate: run the `--temacs=pdump` dump FOR REAL with the preload
/// producer in DRY-RUN mode, so the in-neomacs builtin logs its AOT candidates +
/// dedup stats without linking/writing. This intentionally executes the dump even
/// under `--dry-run` (the only way to observe the producer enumeration needs a
/// live neomacs process); it is logged explicitly so it is not a silent break of
/// the global `--dry-run` "print, don't run" contract.
fn run_aot_preload_dry_run_gate(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    base_envs: &[(OsString, OsString)],
) -> Result<()> {
    print_synthetic_step(
        "AOT preload DRY-RUN gate: run --temacs=pdump with the in-neomacs producer in \
         dry-run mode (logs candidates + dedup stats, no link/write)",
    );
    println!(
        "  NOTE  --aot-preload --dry-run executes the dump for real (with \
         {AOT_PRELOAD_DRY_RUN_ENV}=1) so the producer can enumerate candidates"
    );
    let mut envs = base_envs.to_vec();
    envs.push((OsString::from(AOT_PRELOAD_ENV), OsString::from("1")));
    envs.push((OsString::from(AOT_PRELOAD_DRY_RUN_ENV), OsString::from("1")));
    // Run directly (NOT through run_command, which would skip under --dry-run).
    let args = dump_producer_args(DumpProducerStage::Final);
    print_command(paths.temacs.as_os_str(), &args);
    if !paths.temacs.exists() {
        return Err(format!(
            "aot-preload dry-run: missing {} (run a full build first, or drop --skip-build)",
            paths.temacs.display()
        )
        .into());
    }
    let mut command = Command::new(&paths.temacs);
    command.current_dir(&options.repo_root).args(&args);
    configure_fresh_build_environment(&mut command, &envs);
    let status = command.status()?;
    if !status.success() {
        return Err(format!(
            "aot-preload dry-run: --temacs=pdump exited with {}",
            status
                .code()
                .map_or_else(|| "signal".to_string(), |c| c.to_string())
        )
        .into());
    }
    Ok(())
}

fn aot_preload_artifact_paths(paths: &PipelinePaths) -> [PathBuf; 2] {
    let dir = paths
        .final_bin
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    [dir.join(PRELOAD_SO_NAME), dir.join(PRELOAD_MANIFEST_NAME)]
}

/// Remove only previous preload files before an enabled real final dump.
///
/// Producer errors leave the pdump usable but are swallowed by neovm-core. Old
/// artifacts must therefore be removed before dumping so verification cannot
/// report success for a producer that failed to regenerate them. A directory at
/// either artifact path fails the build instead of being removed recursively.
fn prepare_aot_preload_artifacts(options: &FreshBuildOptions, paths: &PipelinePaths) -> Result<()> {
    if options.aot_preload.enabled() && !options.dry_run {
        for artifact in aot_preload_artifact_paths(paths) {
            remove_file_if_exists(&artifact)?;
        }
    }
    Ok(())
}

/// Verify the in-neomacs producer emitted regular preload files beside the final
/// pdump. The pdump lives in `bin_dir` next to `neomacs`, so the `.so` + manifest
/// land there too. Runtime fingerprint and ABI validation remain in neovm-core.
fn verify_aot_preload_artifacts(paths: &PipelinePaths) -> Result<()> {
    print_synthetic_step("AOT preload: verify libneomacs-preload.so + manifest");
    for artifact in aot_preload_artifact_paths(paths) {
        if !artifact.is_file() {
            return Err(format!(
                "aot-preload: expected artifact not found: {} (did the in-neomacs producer run? \
                 it is gated by {AOT_PRELOAD_ENV}=1 on the --temacs=pdump dump)",
                artifact.display()
            )
            .into());
        }
        println!("  OK    {}", artifact.display());
    }
    Ok(())
}

fn initial_cargo_build_args(options: &FreshBuildOptions) -> Vec<OsString> {
    let mut cargo_args = vec![
        OsString::from("build"),
        OsString::from("--verbose"),
        OsString::from("-p"),
        OsString::from("neomacs"),
    ];
    let mut features = options
        .production_capabilities
        .cargo_feature_names()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    features.extend(
        options
            .features
            .iter()
            .cloned()
            .map(RequestedCargoFeature::into_raw),
    );
    features.sort();
    features.dedup();
    if !features.is_empty() {
        cargo_args.push(OsString::from("--features"));
        cargo_args.push(OsString::from(features.join(",")));
    }
    options.cargo_jobs.append_to(&mut cargo_args);
    // `--profile release` is accepted by cargo and is equivalent to
    // `--release`, so one uniform flag covers every profile.
    cargo_args.push(OsString::from("--profile"));
    cargo_args.push(OsString::from(options.profile.as_name()));
    cargo_args
}

/// The Linux product declares `video`, so its executable must link GStreamer.
/// Nothing else is shipped, so this is the whole contract.
#[cfg(target_os = "linux")]
fn verify_built_product(_options: &FreshBuildOptions, binary: &Path) -> Result<()> {
    let expected = "LinkedGstreamer";
    // LC_ALL=C: readelf localizes the "Shared library: [...]" tag (e.g.
    // zh_CN prints "共享库"), which would break the English-only grep below
    // even when the binary is correctly linked.
    let output = Command::new("readelf")
        .env("LC_ALL", "C")
        .args([OsStr::new("--dynamic"), binary.as_os_str()])
        .output()
        .map_err(|error| {
            format!(
                "failed to inspect {} for the {expected} product contract: {error}",
                binary.display()
            )
        })?;
    if !output.status.success() {
        return Err(format!(
            "readelf could not inspect {} for the {expected} product contract: {}",
            binary.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    let dynamic = String::from_utf8_lossy(&output.stdout);
    let has_gstreamer = dynamic
        .lines()
        .any(|line| line.contains("Shared library: [libgst"));
    if !has_gstreamer {
        return Err(format!(
            "{} does not satisfy the {expected} product contract (GStreamer linkage present: {has_gstreamer})",
            binary.display()
        )
        .into());
    }
    println!(
        "+ verified {expected} product linkage in {}",
        binary.display()
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn verify_built_product(_options: &FreshBuildOptions, _binary: &Path) -> Result<()> {
    Ok(())
}

fn cargo_build_envs(
    options: &FreshBuildOptions,
    base: &[(OsString, OsString)],
) -> Vec<(OsString, OsString)> {
    let mut envs = base.to_vec();
    envs.push((
        OsString::from("NEOMACS_BUILD_PROFILE"),
        OsString::from(options.profile.as_name()),
    ));
    envs
}

fn loaddefs_generation_args(loaddefs_gen: &Path, loaddefs_dirs: &[PathBuf]) -> Vec<OsString> {
    let mut loaddefs_args = vec![
        OsString::from("--batch"),
        OsString::from("-l"),
        loaddefs_gen.as_os_str().to_os_string(),
        OsString::from("-f"),
        OsString::from("loaddefs-generate--emacs-batch"),
    ];
    loaddefs_args.extend(
        loaddefs_dirs
            .iter()
            .map(|path| path.as_os_str().to_os_string()),
    );
    loaddefs_args
}

fn run_early_international_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    run_charset_translation_generation(options, paths)?;
    run_unidata_awk_generation(options, paths)?;
    Ok(())
}

fn run_charset_translation_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let roots = charset_lisp_roots(paths);
    let mut announced = false;

    // The mtime gate this loop used to carry is gone for the same reason the
    // unidata one is: `neovm-core/build.rs` now runs these recipes too, and a
    // gate that asks "is the output newer than the inputs" lets whichever
    // producer ran first win.  Running GNU's awk unconditionally and writing
    // only when the bytes differ is strictly stronger.
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        ensure_generation_inputs(&recipe.dependencies(&roots))?;
        if !announced {
            print_synthetic_step("generate charset translation Lisp (GNU src/admin charsets)");
            announced = true;
        }
        println!("  + {}", recipe.command_line(&roots));
        if options.dry_run {
            continue;
        }
        recipe.regenerate(&roots)?;
    }
    Ok(())
}

fn charset_lisp_roots(paths: &PipelinePaths) -> generated_lisp::GeneratedLispRoots {
    generated_lisp::GeneratedLispRoots {
        unidata_dir: paths.admin_unidata_root.clone(),
        charsets_dir: paths.admin_charsets_root.clone(),
        etc_charsets_dir: paths.etc_root.join("charsets"),
        lisp_root: paths.lisp_root.clone(),
    }
}

/// Run GNU's awk-generated Lisp recipes, from the one table
/// `neovm-core/build.rs` also runs.
///
/// This used to spell both rules out by hand -- output path, script path, the
/// two data files, an mtime gate, `run_awk_files_to_output` -- once per file,
/// while `neovm-core/build.rs` spelled the SAME two files out again in Rust
/// and got different bytes.  Ledger 206 made the recipe the single source of
/// truth; both callers now iterate [`generated_lisp::AWK_GENERATED_UNICODE_LISP`].
///
/// The mtime gate went with it, and deliberately.  It is what let the other
/// producer win: `neovm-core/build.rs` runs first inside `fresh-build` (the
/// `cargo build` step), so by the time this ran, the output was newer than
/// every input and the gate said "nothing to do" -- leaving that build
/// script's bytes in the tree.  Running awk unconditionally costs about 50 ms
/// for both files and writing only on a real change is strictly stronger than
/// an mtime comparison: an identical rewrite would move the `.el` past the
/// `.elc` compiled from it, which is the staleness this whole family is about.
fn run_unidata_awk_generation(options: &FreshBuildOptions, paths: &PipelinePaths) -> Result<()> {
    let roots = generated_lisp::GeneratedLispRoots {
        unidata_dir: paths.admin_unidata_root.clone(),
        charsets_dir: paths.admin_charsets_root.clone(),
        etc_charsets_dir: paths.etc_root.join("charsets"),
        lisp_root: paths.lisp_root.clone(),
    };
    let mut announced = false;

    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        ensure_generation_inputs(&recipe.dependencies(&roots))?;
        if !announced {
            print_synthetic_step("generate Unicode AWK Lisp helpers (GNU src/admin unidata)");
            announced = true;
        }
        println!("  + {}", recipe.command_line(&roots));
        if options.dry_run {
            continue;
        }
        make_output_writable(options, &recipe.output_path(&roots))?;
        match recipe.regenerate(&roots)? {
            generated_lisp::Regenerated::Unchanged => {
                println!("  INFO  {} already current", recipe.output);
            }
            generated_lisp::Regenerated::Written => {
                println!("  INFO  wrote lisp/{}", recipe.output);
            }
        }
    }

    Ok(())
}

fn run_unidata_lisp_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    bytecode_plan: &BytecodePlan,
) -> Result<()> {
    let force_regenerate = bytecode_plan.invalidates(bootstrap_inputs::InvalidationDomain::Unidata);
    let unidata_gen = paths.admin_unidata_root.join("unidata-gen.el");
    ensure_generation_input(&unidata_gen)?;

    let unifiles = unidata_generated_lisp_files(paths)?;
    let unidata_txt = paths.admin_unidata_root.join("unidata.txt");
    let unifile_deps = vec![
        unidata_gen.clone(),
        paths.admin_unidata_root.join("UnicodeData.txt"),
        paths.admin_unidata_root.join("BidiMirroring.txt"),
        paths.admin_unidata_root.join("BidiBrackets.txt"),
        unidata_txt.clone(),
    ];
    ensure_generation_inputs(&unifile_deps[..unifile_deps.len() - 1])?;

    let unifiles_need_rebuild = force_regenerate
        || unifiles
            .iter()
            .any(|output| generated_file_needs_rebuild(output, &unifile_deps));
    let charprop_output = paths.lisp_root.join("international/charprop.el");
    let mut charprop_deps = Vec::with_capacity(unifiles.len() + 1);
    charprop_deps.push(unidata_gen.clone());
    charprop_deps.extend(unifiles.iter().cloned());
    let charprop_needs_rebuild = force_regenerate
        || unifiles_need_rebuild
        || generated_file_needs_rebuild(&charprop_output, &charprop_deps);

    let extra_jobs = unidata_extra_lisp_jobs(paths, &unidata_gen)?;
    let extra_needs_rebuild = force_regenerate
        || extra_jobs
            .iter()
            .any(|job| generated_file_needs_rebuild(&job.output, &job.dependencies));

    if !unifiles_need_rebuild && !charprop_needs_rebuild && !extra_needs_rebuild {
        return Ok(());
    }

    print_synthetic_step("generate Unicode Lisp data (GNU src/admin unidata)");
    run_unidata_txt_generation(options, paths, force_regenerate)?;
    if force_regenerate || bytecode_needs_rebuild(&unidata_gen) {
        let args = vec![
            OsString::from("--batch"),
            OsString::from("--no-site-file"),
            OsString::from("--no-site-lisp"),
            OsString::from("-f"),
            OsString::from("batch-byte-compile"),
            unidata_gen.as_os_str().to_os_string(),
        ];
        run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)?;
    }

    if unifiles_need_rebuild {
        let unifile_jobs = unidata_gen_file_jobs(
            options,
            paths,
            &unifiles,
            &unifile_deps,
            &unidata_txt,
            force_regenerate,
        )?;
        if !unifile_jobs.is_empty() {
            let jobs = compile_main_jobs();
            println!(
                "  INFO  generating {} Unicode property .el files with {jobs} parallel jobs",
                unifile_jobs.len(),
            );
            let errors = run_generated_lisp_jobs(options, paths, envs, unifile_jobs)?;
            if !errors.is_empty() {
                eprintln!(
                    "  ERROR  {} Unicode property job{} failed:",
                    errors.len(),
                    if errors.len() == 1 { "" } else { "s" }
                );
                for error in &errors {
                    eprintln!("    - {error}");
                }
                return Err(generated_lisp_failure_summary(&errors).into());
            }
        }
    }

    if charprop_needs_rebuild {
        run_unidata_generator_function(
            options,
            paths,
            envs,
            "unidata-gen-charprop",
            &charprop_output,
            &[],
        )?;
    }

    let extra_jobs = unidata_extra_jobs_to_run(options, extra_jobs, force_regenerate)?;
    if !extra_jobs.is_empty() {
        let jobs = compile_main_jobs();
        println!(
            "  INFO  generating {} extra Unicode .el files with {jobs} parallel jobs",
            extra_jobs.len(),
        );
        let errors = run_generated_lisp_jobs(options, paths, envs, extra_jobs)?;
        if !errors.is_empty() {
            eprintln!(
                "  ERROR  {} extra Unicode job{} failed:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(generated_lisp_failure_summary(&errors).into());
        }
    }

    Ok(())
}

fn unidata_gen_file_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    unifiles: &[PathBuf],
    dependencies: &[PathBuf],
    unidata_txt: &Path,
    force_regenerate: bool,
) -> Result<Vec<GeneratedLispJob>> {
    let mut jobs = Vec::new();
    for output in unifiles {
        if !force_regenerate && !generated_file_needs_rebuild(output, dependencies) {
            continue;
        }
        ensure_output_parent(options, output)?;
        make_output_writable(options, output)?;
        jobs.push(GeneratedLispJob {
            name: format!("{} (GNU unidata-gen-file)", output.display()),
            args: unidata_gen_file_args(paths, output, unidata_txt),
            output: Some(output.clone()),
        });
    }
    Ok(jobs)
}

fn unidata_extra_jobs_to_run(
    options: &FreshBuildOptions,
    jobs: Vec<UnidataExtraJob>,
    force_regenerate: bool,
) -> Result<Vec<GeneratedLispJob>> {
    let mut jobs_to_run = Vec::new();
    for job in jobs {
        if !force_regenerate && !generated_file_needs_rebuild(&job.output, &job.dependencies) {
            continue;
        }
        ensure_output_parent(options, &job.output)?;
        make_output_writable(options, &job.output)?;
        jobs_to_run.push(GeneratedLispJob {
            name: format!("{} (GNU unidata)", job.output.display()),
            args: job.args,
            output: Some(job.output),
        });
    }
    Ok(jobs_to_run)
}

#[derive(Debug)]
struct UnidataExtraJob {
    output: PathBuf,
    dependencies: Vec<PathBuf>,
    args: Vec<OsString>,
}

fn unidata_extra_lisp_jobs(
    paths: &PipelinePaths,
    unidata_gen: &Path,
) -> Result<Vec<UnidataExtraJob>> {
    let output = |name: &str| paths.lisp_root.join("international").join(name);
    let admin = |name: &str| paths.admin_unidata_root.join(name);
    let unidata_gen_os = unidata_gen.as_os_str().to_os_string();
    let admin_dir_os = paths.admin_unidata_root.as_os_str().to_os_string();

    let specs = [
        (
            "emoji-labels.el",
            vec![
                paths.lisp_root.join("international/emoji.el"),
                admin("emoji-test.txt"),
            ],
            vec![
                OsString::from("--batch"),
                OsString::from("--no-site-file"),
                OsString::from("--no-site-lisp"),
                OsString::from("-l"),
                OsString::from("emoji.el"),
                OsString::from("-f"),
                OsString::from("emoji--generate-file"),
            ],
        ),
        (
            "uni-scripts.el",
            vec![
                unidata_gen.to_path_buf(),
                admin("Scripts.txt"),
                admin("ScriptExtensions.txt"),
                admin("PropertyValueAliases.txt"),
            ],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-scripts"),
        ),
        (
            "uni-confusable.el",
            vec![unidata_gen.to_path_buf(), admin("confusables.txt")],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-confusable"),
        ),
        (
            "idna-mapping.el",
            vec![unidata_gen.to_path_buf(), admin("IdnaMappingTable.txt")],
            unidata_generator_args(&admin_dir_os, &unidata_gen_os, "unidata-gen-idna-mapping"),
        ),
    ];

    specs
        .into_iter()
        .map(|(name, dependencies, mut args)| {
            ensure_generation_inputs(&dependencies)?;
            let output = output(name);
            args.push(output.as_os_str().to_os_string());
            Ok(UnidataExtraJob {
                output,
                dependencies,
                args,
            })
        })
        .collect()
}

fn unidata_generator_args(
    admin_dir: &OsString,
    unidata_gen: &OsString,
    function: &str,
) -> Vec<OsString> {
    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-L"),
        admin_dir.clone(),
        OsString::from("-l"),
        unidata_gen.clone(),
        OsString::from("-f"),
        OsString::from(function),
    ]
}

fn unidata_gen_file_args(
    paths: &PipelinePaths,
    output: &Path,
    unidata_txt: &Path,
) -> Vec<OsString> {
    let mut args = unidata_generator_args(
        &paths.admin_unidata_root.as_os_str().to_os_string(),
        &paths
            .admin_unidata_root
            .join("unidata-gen.el")
            .as_os_str()
            .to_os_string(),
        "unidata-gen-file",
    );
    args.push(output.as_os_str().to_os_string());
    args.push(paths.admin_unidata_root.as_os_str().to_os_string());
    args.push(unidata_txt.as_os_str().to_os_string());
    args
}

fn run_unidata_generator_function(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    function: &str,
    output: &Path,
    extra_args: &[OsString],
) -> Result<()> {
    ensure_output_parent(options, output)?;
    make_output_writable(options, output)?;
    let mut args = unidata_generator_args(
        &paths.admin_unidata_root.as_os_str().to_os_string(),
        &paths
            .admin_unidata_root
            .join("unidata-gen.el")
            .as_os_str()
            .to_os_string(),
        function,
    );
    args.push(output.as_os_str().to_os_string());
    args.extend(extra_args.iter().cloned());
    let result = run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs);
    if result.is_err() && !options.dry_run {
        // Same partial-output rule as `run_generated_lisp_jobs`.
        let _ = fs::remove_file(output);
    }
    result
}

fn run_unidata_txt_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    force_regenerate: bool,
) -> Result<()> {
    let unicode_data = paths.admin_unidata_root.join("UnicodeData.txt");
    let output = paths.admin_unidata_root.join("unidata.txt");
    ensure_generation_input(&unicode_data)?;
    let deps = vec![unicode_data.clone()];
    if !force_regenerate && !generated_file_needs_rebuild(&output, &deps) {
        return Ok(());
    }
    ensure_output_parent(options, &output)?;
    make_output_writable(options, &output)?;
    run_sed_unicode_data_to_output(options, &unicode_data, &output)
}

fn unidata_generated_lisp_files(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(paths.admin_unidata_root.join("unidata-gen.el"))?;
    Ok(unidata_generated_lisp_file_names_from_str(&contents)
        .into_iter()
        .map(|name| paths.lisp_root.join("international").join(name))
        .collect())
}

fn unidata_generated_lisp_file_names_from_str(contents: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for line in contents.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("(\"uni-") else {
            continue;
        };
        let Some((name_rest, _)) = rest.split_once('"') else {
            continue;
        };
        let name = format!("uni-{name_rest}");
        if name.ends_with(".el") && seen.insert(name.clone()) {
            out.push(name);
        }
    }
    out.sort();
    out
}

fn run_gen_lisp(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_leim_generation(options, paths, envs)?;
    run_semantic_grammar_generation(options, paths, envs)?;
    Ok(())
}

fn run_custom_finder_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let mut jobs = Vec::new();
    if let Some(job) = custom_dependencies_generation_job(paths)? {
        jobs.push(job);
    }
    if let Some(job) = finder_data_generation_job(paths)? {
        jobs.push(job);
    }

    if jobs.is_empty() {
        return Ok(());
    }

    print_synthetic_step("generate custom/finder data (GNU lisp all)");
    println!(
        "  INFO  generating {} independent Lisp data target{} with {} parallel job{}",
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" },
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" }
    );
    let errors = run_generated_lisp_jobs(options, paths, envs, jobs)?;
    if !errors.is_empty() {
        eprintln!(
            "  ERROR  {} generated Lisp job{} failed:",
            errors.len(),
            if errors.len() == 1 { "" } else { "s" }
        );
        for error in &errors {
            eprintln!("    - {error}");
        }
        return Err(generated_lisp_failure_summary(&errors).into());
    }

    Ok(())
}

fn custom_dependencies_generation_job(paths: &PipelinePaths) -> Result<Option<GeneratedLispJob>> {
    let output = paths.lisp_root.join("cus-load.el");
    // GNU lisp/Makefile.in's `$(lisp)/cus-load.el` rule has no prerequisites:
    // `all` rebuilds it only when the file is missing (the phony `custom-deps`
    // target is the forced variant).  Matching that rule keeps the build and
    // `--check` in agreement and matches `make -q` on a completed tree.
    if output.is_file() {
        return Ok(None);
    }

    let dirs = lisp_dirs_for_custom_dependencies(&paths.lisp_root)?;
    let args = custom_dependencies_generation_args(&paths.lisp_root, &output, &dirs);
    Ok(Some(GeneratedLispJob {
        name: "lisp/cus-load.el (GNU custom-deps)".to_string(),
        args,
        output: Some(output),
    }))
}

fn finder_data_generation_job(paths: &PipelinePaths) -> Result<Option<GeneratedLispJob>> {
    let output = paths.lisp_root.join("finder-inf.el");
    // Same rule as cus-load.el: GNU's `$(lisp)/finder-inf.el` has no
    // prerequisites, so `all` rebuilds it only when the file is missing.
    if output.is_file() {
        return Ok(None);
    }

    let dirs = lisp_dirs_for_finder_data(&paths.lisp_root)?;
    let args = finder_data_generation_args(&paths.lisp_root, &output, &dirs);
    Ok(Some(GeneratedLispJob {
        name: "lisp/finder-inf.el (GNU finder-data)".to_string(),
        args,
        output: Some(output),
    }))
}

fn run_generated_lisp_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    jobs: Vec<GeneratedLispJob>,
) -> Result<Vec<String>> {
    if options.dry_run {
        return Ok(jobs
            .iter()
            .filter_map(|job| {
                run_command(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| format!("{} ({err})", job.name))
            })
            .collect());
    }

    let started = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(jobs.len().min(compile_main_jobs()).max(1))
        .build()?;
    let errors: Vec<String> = pool.install(|| {
        jobs.par_iter()
            .filter_map(|job| {
                run_captured_wave_job(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| {
                    // Never leave a failed job's partial output with a
                    // fresh mtime — the next build would skip regenerating
                    // it (see `GeneratedLispJob::output`).
                    if let Some(output) = &job.output {
                        let _ = fs::remove_file(output);
                    }
                    format!("{} ({err})", job.name)
                })
            })
            .collect()
    });
    println!(
        "  INFO  finished {} generated Lisp job{} ({} failed) in {}ms",
        jobs.len(),
        if jobs.len() == 1 { "" } else { "s" },
        errors.len(),
        started.elapsed().as_millis(),
    );
    Ok(errors)
}

fn generated_lisp_failure_summary(errors: &[String]) -> String {
    format!(
        "generated Lisp data failed for {} target{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

fn custom_dependencies_generation_args(
    lisp_root: &Path,
    output: &Path,
    dirs: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("cus-dep"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(setq generated-custom-dependencies-file (unmsys--file-name {}))",
            elisp_string_literal(output)
        )),
        OsString::from("-f"),
        OsString::from("custom-make-dependencies"),
    ];
    args.extend(
        dirs.iter()
            .filter(|dir| dir.starts_with(lisp_root))
            .map(|dir| dir.as_os_str().to_os_string()),
    );
    args
}

fn finder_data_generation_args(lisp_root: &Path, output: &Path, dirs: &[PathBuf]) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("finder"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(setq generated-finder-keywords-file (unmsys--file-name {}))",
            elisp_string_literal(output)
        )),
        OsString::from("-f"),
        OsString::from("finder-compile-keywords-make-dist"),
    ];
    args.extend(
        dirs.iter()
            .filter(|dir| dir.starts_with(lisp_root))
            .map(|dir| dir.as_os_str().to_os_string()),
    );
    args
}

fn run_leim_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let titdic_cnv = paths.lisp_root.join("international/titdic-cnv.el");
    if compile_main_needs_rebuild(&titdic_cnv) {
        print_synthetic_step("compile leim generator (GNU gen-lisp leim)");
        run_bootstrap_byte_compile_source(options, paths, envs, &titdic_cnv)?;
    }

    let quail_dir = paths.lisp_root.join("leim/quail");
    if !options.dry_run {
        fs::create_dir_all(&quail_dir)?;
    }

    let mut generation_jobs = Vec::new();
    for rule in LEIM_GENERATION_RULES {
        let source = paths.leim_root.join(rule.source_rel);
        ensure_generation_input(&source)?;
        let outputs = rule
            .output_rels
            .iter()
            .map(|rel| paths.lisp_root.join(rel))
            .collect::<Vec<_>>();
        // The converter is a real prerequisite even though GNU's leim rules
        // list only the dictionary: bootstrap-clean used to force these
        // outputs, and an incremental build must still regenerate them when
        // the conversion code changes.
        if !generated_outputs_need_rebuild(&outputs, &[source.clone(), titdic_cnv.clone()]) {
            continue;
        }

        for output in &outputs {
            ensure_output_parent(options, output)?;
        }
        let args = leim_generation_args(rule.kind, &quail_dir, &source, &outputs[0]);
        generation_jobs.push(LeimGenerationJob {
            source,
            outputs,
            args,
        });
    }

    if !generation_jobs.is_empty() {
        print_synthetic_step("generate leim sources (GNU gen-lisp leim)");
        let jobs = compile_main_jobs();
        println!(
            "  INFO  generating {} LEIM source rule{} with {jobs} parallel jobs",
            generation_jobs.len(),
            if generation_jobs.len() == 1 { "" } else { "s" }
        );
        let errors = run_leim_generation_jobs(options, paths, envs, generation_jobs, jobs)?;
        if !errors.is_empty() {
            eprintln!(
                "  ERROR  {} LEIM generation job{} failed:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(leim_generation_failure_summary(&errors).into());
        }
    }

    run_leim_list_generation(options, paths, envs)?;
    Ok(())
}

fn run_leim_generation_jobs(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    jobs_to_run: Vec<LeimGenerationJob>,
    jobs: usize,
) -> Result<Vec<String>> {
    if options.dry_run {
        return Ok(jobs_to_run
            .iter()
            .filter_map(|job| {
                run_command(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| format!("{} ({err})", job.source.display()))
            })
            .collect());
    }

    let started = Instant::now();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let errors: Vec<String> = pool.install(|| {
        jobs_to_run
            .par_iter()
            .filter_map(|job| {
                run_captured_wave_job(
                    options,
                    &options.repo_root,
                    &paths.bootstrap,
                    &job.args,
                    envs,
                )
                .err()
                .map(|err| {
                    // Never leave a failed conversion's partial output with a
                    // fresh mtime — an incremental retry would skip it.
                    for output in &job.outputs {
                        let _ = fs::remove_file(output);
                    }
                    format!("{} ({err})", job.source.display())
                })
            })
            .collect()
    });
    println!(
        "  INFO  finished {} LEIM generation job{} ({} failed) in {}ms",
        jobs_to_run.len(),
        if jobs_to_run.len() == 1 { "" } else { "s" },
        errors.len(),
        started.elapsed().as_millis(),
    );
    Ok(errors)
}

fn leim_generation_failure_summary(errors: &[String]) -> String {
    format!(
        "LEIM generation failed for {} source rule{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

fn run_leim_list_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let leim_dir = paths.lisp_root.join("leim");
    let leim_ext = paths.leim_root.join("leim-ext.el");
    ensure_generation_input(&leim_ext)?;

    let output = leim_dir.join("leim-list.el");
    let mut dependencies = leim_generated_output_paths(paths);
    dependencies.push(leim_ext.clone());
    // The updater that writes the list; bootstrap-clean used to force the
    // regeneration, so an incremental build must track it explicitly.
    dependencies.push(paths.lisp_root.join("international/quail.el"));
    if !generated_file_needs_rebuild(&output, &dependencies) {
        return Ok(());
    }

    print_synthetic_step("generate lisp/leim/leim-list.el (GNU gen-lisp leim)");
    if !options.dry_run {
        ensure_output_parent(options, &output)?;
        let _ = remove_file_if_exists(&output)?;
    }

    let args = leim_list_generation_args(&leim_dir);
    if let Err(err) = run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)
    {
        // The updater saves the list before it returns, so a failure can
        // leave a complete-looking file that the next incremental run would
        // accept as current and skip the leim-ext.el append.
        if !options.dry_run {
            let _ = remove_file_if_exists(&output);
        }
        return Err(err);
    }
    if !options.dry_run {
        if let Err(err) = append_leim_ext(&output, &leim_ext) {
            // The list exists without its extension contents.  Delete it so an
            // incremental retry does not accept the partial file by mtime.
            let _ = remove_file_if_exists(&output);
            return Err(err);
        }
    }
    Ok(())
}

fn leim_generated_output_paths(paths: &PipelinePaths) -> Vec<PathBuf> {
    LEIM_GENERATION_RULES
        .iter()
        .flat_map(|rule| {
            rule.output_rels
                .iter()
                .map(|rel| paths.lisp_root.join(rel))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn leim_generation_args(
    kind: LeimGenerationKind,
    quail_dir: &Path,
    source: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        OsString::from("titdic-cnv"),
        OsString::from("-f"),
    ];
    match kind {
        LeimGenerationKind::TitDic => {
            args.push(OsString::from("batch-tit-dic-convert"));
            args.push(OsString::from("-dir"));
            args.push(quail_dir.as_os_str().to_os_string());
            args.push(source.as_os_str().to_os_string());
        }
        LeimGenerationKind::MiscDic => {
            args.push(OsString::from("batch-tit-miscdic-convert"));
            args.push(OsString::from("-dir"));
            args.push(quail_dir.as_os_str().to_os_string());
            args.push(source.as_os_str().to_os_string());
        }
        LeimGenerationKind::Pinyin => {
            args.push(OsString::from("tit-pinyin-convert"));
            args.push(source.as_os_str().to_os_string());
            args.push(output.as_os_str().to_os_string());
        }
    }
    args
}

fn leim_list_generation_args(leim_dir: &Path) -> Vec<OsString> {
    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        // The rule runs because quail.el or leim-ext.el changed; loading a
        // stale quail.elc would update the list with the old converter.
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t)"),
        OsString::from("-l"),
        OsString::from("international/quail"),
        OsString::from("--eval"),
        OsString::from(format!(
            "(update-leim-list-file (unmsys--file-name {}))",
            elisp_string_literal(leim_dir)
        )),
    ]
}

fn append_leim_ext(output: &Path, leim_ext: &Path) -> Result<()> {
    let contents = fs::read_to_string(leim_ext)?;
    let append = leim_ext_append_contents(&contents);
    #[expect(
        clippy::disallowed_methods,
        reason = "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam."
    )]
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(output)?;
    file.write_all(append.as_bytes())?;
    Ok(())
}

fn leim_ext_append_contents(contents: &str) -> String {
    let mut output = String::new();
    for line in contents.lines() {
        if !line.starts_with(';') {
            output.push_str(line);
            output.push('\n');
            continue;
        }

        let mut chars = line.chars();
        if chars.next() != Some(';') {
            continue;
        }
        let semicolons = chars.by_ref().take_while(|ch| *ch == ';').count();
        let rest = &line[1 + semicolons..];
        if let Some(payload) = rest.strip_prefix("inc ") {
            output.push(';');
            for _ in 0..semicolons {
                output.push(';');
            }
            output.push(' ');
            output.push_str(payload);
            output.push('\n');
        }
    }
    output
}

fn run_semantic_grammar_generation(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    let mut generated = 0usize;
    for target in semantic_grammar_targets(paths) {
        ensure_generation_input(&target.source)?;
        ensure_generation_input(&target.grammar)?;
        if !generated_file_needs_rebuild(&target.output, &[target.source.clone(), target.grammar]) {
            continue;
        }

        if generated == 0 {
            print_synthetic_step("generate semantic grammars (GNU gen-lisp semantic)");
        }
        ensure_output_parent(options, &target.output)?;
        make_output_writable(options, &target.output)?;
        let args = semantic_grammar_args(target.kind, &target.output, &target.source);
        if let Err(err) =
            run_captured_step(options, &options.repo_root, &paths.bootstrap, &args, envs)
        {
            // The generator writes the output before its post-processing step;
            // a failure there must not leave a fresh-mtime output that an
            // incremental run skips.
            let _ = remove_file_if_exists(&target.output);
            return Err(err);
        }
        generated += 1;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct SemanticGrammarJob {
    kind: SemanticGrammarKind,
    source: PathBuf,
    output: PathBuf,
    grammar: PathBuf,
}

fn semantic_grammar_targets(paths: &PipelinePaths) -> Vec<SemanticGrammarJob> {
    SEMANTIC_GRAMMAR_TARGETS
        .iter()
        .map(|target| SemanticGrammarJob {
            kind: target.kind,
            source: paths.admin_grammars_root.join(target.source_rel),
            output: paths.lisp_root.join(target.output_rel),
            grammar: paths.lisp_root.join(target.grammar_rel),
        })
        .collect()
}

fn semantic_grammar_args(kind: SemanticGrammarKind, output: &Path, source: &Path) -> Vec<OsString> {
    let (library, function) = match kind {
        SemanticGrammarKind::Bovine => ("semantic/bovine/grammar", "bovine-batch-make-parser"),
        SemanticGrammarKind::Wisent => ("semantic/wisent/grammar", "wisent-batch-make-parser"),
    };

    vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t)"),
        // Force-load cl-extra so `cl-find-class` is defined. The grammar generator
        // runs on the BOOTSTRAP neomacs, which predates the loaddefs regen that
        // provides cl-find-class's autoload — so it would otherwise error
        // `void-function: cl-find-class`. (GNU's admin/grammars/Makefile sidesteps
        // this by running the generator with the FULLY-BUILT emacs, whose complete
        // loaddefs autoload it; the bootstrap lacks those, so we load it directly.)
        OsString::from("-l"),
        OsString::from("cl-extra"),
        OsString::from("-l"),
        OsString::from(library),
        OsString::from("-f"),
        OsString::from(function),
        OsString::from("-o"),
        output.as_os_str().to_os_string(),
        source.as_os_str().to_os_string(),
    ]
}

fn generated_outputs_need_rebuild(outputs: &[PathBuf], dependencies: &[PathBuf]) -> bool {
    outputs
        .iter()
        .any(|output| generated_file_needs_rebuild(output, dependencies))
}

fn generated_file_needs_rebuild(output: &Path, dependencies: &[PathBuf]) -> bool {
    let Ok(output_meta) = fs::metadata(output) else {
        return true;
    };
    let Ok(output_mtime) = output_meta.modified() else {
        return true;
    };
    dependencies.iter().any(|dependency| {
        fs::metadata(dependency)
            .and_then(|metadata| metadata.modified())
            .map_or(true, |dependency_mtime| dependency_mtime > output_mtime)
    })
}

fn ensure_generation_input(path: &Path) -> Result<()> {
    if !path.is_file() {
        return Err(format!("missing generated-source input: {}", path.display()).into());
    }
    Ok(())
}

fn ensure_generation_inputs(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        ensure_generation_input(path)?;
    }
    Ok(())
}

fn ensure_output_parent(options: &FreshBuildOptions, output: &Path) -> Result<()> {
    let Some(parent) = output.parent() else {
        return Ok(());
    };
    if options.dry_run {
        return Ok(());
    }
    fs::create_dir_all(parent)?;
    Ok(())
}

fn make_output_writable(options: &FreshBuildOptions, output: &Path) -> Result<()> {
    if options.dry_run || !output.exists() {
        return Ok(());
    }
    let mut permissions = fs::metadata(output)?.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    #[cfg(not(unix))]
    permissions.set_readonly(false);
    fs::set_permissions(output, permissions)?;
    Ok(())
}

fn run_sed_unicode_data_to_output(
    options: &FreshBuildOptions,
    input: &Path,
    output: &Path,
) -> Result<()> {
    let sed = tool_program("sed");
    let args = vec![
        OsString::from("-e"),
        OsString::from(r#"s/\([^;]*\);\(.*\)/(#x\1 "\2")/"#),
        OsString::from("-e"),
        OsString::from(r#"s/;/" "/g"#),
    ];
    print_redirected_command(sed.as_os_str(), &args, Some(input), output);
    if options.dry_run {
        return Ok(());
    }

    let input_file = fs::File::open(input)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam."
    )]
    let output_file = fs::File::create(output)?;
    let status = Command::new(&sed)
        .args(args.iter().map(OsString::as_os_str))
        .stdin(input_file)
        .stdout(output_file)
        .status()?;
    if !status.success() {
        return Err(redirected_command_failure(&sed, &args, Some(input), output, status).into());
    }
    Ok(())
}

fn elisp_string_literal(path: &Path) -> String {
    let mut output = String::from("\"");
    for ch in path.to_string_lossy().chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            _ => output.push(ch),
        }
    }
    output.push('"');
    output
}

/// GNU's `bootstrap-clean`: drop every generated `.elc` before the bootstrap
/// image is built.
///
/// Takes the proof by value rather than reading `options.no_byte_compile`.
/// The `if` this replaced was correct, and the two loaddefs steps written
/// after it were not -- which is the argument for the token: the next
/// `.elc`-removing step cannot be written without being handed one.
fn remove_stale_lisp_bytecode(
    _proof: WillRecompileLisp,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_lisp_bytecode_files(&paths.lisp_root)?;
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale Lisp bytecode");
    if options.dry_run {
        println!(
            "  would remove {} .elc files under {}",
            files.len(),
            paths.lisp_root.display()
        );
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_generated_bytecode(_proof, file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale .elc files");
    Ok(())
}

fn generated_lisp_bytecode_files(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    collect_lisp_bytecode_files(lisp_root, &mut files)?;
    files.sort();
    Ok(files)
}

fn generated_leim_source_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    let mut files = leim_generated_output_paths(paths);
    files.push(paths.lisp_root.join("leim/leim-list.el"));
    files.sort();
    files.dedup();
    files
}

fn remove_stale_generated_leim_sources(
    _permit: DomainCleanPermit<LeimClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_leim_source_files(paths);
    let existing = files
        .into_iter()
        .filter(|path| options.dry_run || path.exists())
        .collect::<Vec<_>>();
    if existing.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale generated LEIM sources");
    if options.dry_run {
        for file in &existing {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &existing {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale generated LEIM source files");
    Ok(())
}

fn generated_custom_finder_source_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    vec![
        paths.lisp_root.join("cus-load.el"),
        paths.lisp_root.join("finder-inf.el"),
    ]
}

fn remove_stale_generated_custom_finder_sources(
    _permit: DomainCleanPermit<CustomFinderClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_custom_finder_source_files(paths)
        .into_iter()
        .filter(|path| options.dry_run || path.exists())
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale generated custom/finder sources");
    if options.dry_run {
        for file in &files {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale generated custom/finder source files");
    Ok(())
}

fn remove_stale_semantic_grammar_outputs(
    _permit: DomainCleanPermit<SemanticGrammarsClean>,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files: Vec<PathBuf> = semantic_grammar_targets(paths)
        .into_iter()
        .map(|target| target.output)
        .filter(|path| options.dry_run || path.exists())
        .collect();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("remove stale semantic grammar outputs");
    if options.dry_run {
        for file in &files {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale semantic grammar outputs");
    Ok(())
}

#[cfg(test)]
fn generated_unidata_source_files(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let mut files = vec![
        paths.lisp_root.join("international/charprop.el"),
        paths.lisp_root.join("international/emoji-labels.el"),
        paths.lisp_root.join("international/idna-mapping.el"),
        paths.lisp_root.join("international/uni-confusable.el"),
        paths.lisp_root.join("international/uni-scripts.el"),
    ];
    files.extend(
        generated_lisp::AWK_GENERATED_UNICODE_LISP
            .iter()
            .map(|recipe| paths.lisp_root.join(recipe.output)),
    );
    files.extend(unidata_generated_lisp_files(paths)?);
    files.sort();
    files.dedup();
    Ok(files)
}

#[cfg(test)]
fn generated_unidata_admin_files(paths: &PipelinePaths) -> Vec<PathBuf> {
    vec![
        paths.admin_unidata_root.join("unidata.txt"),
        paths.admin_unidata_root.join("unidata-gen.elc"),
        paths.admin_unidata_root.join("uvs.elc"),
    ]
}

// The bootstrap-clean unidata removal is deliberately GONE: deleting
// charprop.el/uni-*.el hours before the step that can regenerate them
// turned every interrupted fresh-build into a tree-wide unicode-property
// outage. Generation overwrites in place and failed jobs delete their
// own output (see `GeneratedLispJob::output`); the file-set helpers
// below survive as test-only pins of the GNU gen-clean shape.

/// **A Lisp source whose bytes did not change must not come out of a build
/// with a new mtime.**
///
/// `fresh-build` regenerates a great many `.el` files that are not source:
/// LEIM tables, the CEDET semantic grammars (`*-by.el`/`*-wy.el`), the Unicode
/// property tables, `cus-load.el`, `finder-inf.el`, `leim-list.el`, the
/// loaddefs set.  Three of those steps DELETE their outputs first, deliberately
/// -- a stale grammar table that survives an engine change is a
/// hard-to-diagnose bootstrap failure -- and every one of them then writes the
/// same bytes back with a fresh timestamp.
///
/// That is invisible until something compares an `.el` against its `.elc`.
/// Ledger 202's refusal does, GNU's `Fload` does (`src/lread.c:1368-1398`), and
/// GNU's own `%.elc: %.el` rule does.  A peer session measured the cost:
/// `fresh-build --no-byte-compile` left about thirty regenerated-but-identical
/// `.el` newer than the `.elc` nobody recompiled, and the next suite reported
/// **2,384 failures**, every one of them the refusal firing correctly on a
/// build fault.
///
/// # Why the guard is here and not in each generator
///
/// `run_generated_lisp_jobs` is the one write path every generated-Lisp job
/// shares, and it would have been the obvious seam -- except that the
/// `remove_stale_*` steps have already deleted the previous file by the time a
/// job runs, so there is nothing left to compare against.  The comparison has
/// to span the whole generation phase, from before the first deletion to after
/// the last write.
///
/// So this is not a list of filenames, and it is not per-generator: it captures
/// **every `.el` under `lisp/`** and restores the mtime of every one whose
/// bytes are unchanged.  A generator added next year is covered without being
/// told about, because the guard works on the outcome rather than on the
/// producer -- the same reason ledger 197's feature scan reads `features` out
/// of a live runtime instead of grepping for `provide`.
///
/// `.elc` is deliberately NOT captured.  A recompiled `.elc` legitimately gets
/// a new timestamp, and restoring an old one could make it older than the `.el`
/// it was just compiled from, which is the exact bad state this prevents.
///
/// Ledger 206.
struct UnchangedSourceMtimes {
    entries: BTreeMap<PathBuf, ([u8; 32], std::time::SystemTime)>,
}

impl UnchangedSourceMtimes {
    /// Hash and stamp every `.el` under ROOT, before any generator runs.
    fn capture(root: &Path) -> Result<Self> {
        let mut files = Vec::new();
        collect_lisp_source_files(root, &mut files)?;
        let entries = files
            .into_par_iter()
            .filter_map(|path| {
                let digest = file_content_digest(&path).ok()?;
                let mtime = fs::metadata(&path).and_then(|meta| meta.modified()).ok()?;
                Some((path, (digest, mtime)))
            })
            .collect::<BTreeMap<_, _>>();
        Ok(Self { entries })
    }

    /// Put the recorded mtime back on every captured file whose bytes are
    /// still the ones that were recorded.
    ///
    /// Returns the number of files restored -- which is the number of
    /// pointless rewrites this build performed, and worth printing.

    fn restore_unchanged(&self) -> Result<usize> {
        let restored = self
            .entries
            .par_iter()
            .filter(|(path, (digest, mtime))| {
                let Ok(metadata) = fs::metadata(path) else {
                    return false;
                };
                // Nothing to undo if the timestamp never moved.
                if metadata.modified().is_ok_and(|current| current == *mtime) {
                    return false;
                }
                if file_content_digest(path).ok().as_ref() != Some(digest) {
                    return false;
                }
                #[expect(clippy::disallowed_methods, reason = "Build-tooling in-place step on a generated build input or output; shipped artifacts are published through the seam.")]
                fs::File::options()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_modified(*mtime))
                    .is_ok()
            })
            .count();
        Ok(restored)
    }
}

fn collect_lisp_source_files(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_lisp_source_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "el") {
            out.push(path);
        }
    }

    Ok(())
}

fn file_content_digest(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

fn collect_lisp_bytecode_files(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let entries = match fs::read_dir(current) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_lisp_bytecode_files(&path, out)?;
        } else if path.extension().is_some_and(|ext| ext == "elc") {
            out.push(path);
        }
    }

    Ok(())
}

fn remove_lisp_bytecode_without_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    let files = generated_lisp_bytecode_files(&paths.lisp_root)?
        .into_iter()
        .filter(|file| !file.with_extension("el").is_file())
        .collect::<Vec<_>>();
    if files.is_empty() {
        return Ok(());
    }

    print_synthetic_step("compile-main clean stale Lisp bytecode");
    if options.dry_run {
        for file in &files {
            println!("  would remove: {}", file.display());
        }
        return Ok(());
    }

    let mut removed = 0usize;
    for file in &files {
        if remove_file_if_exists(file)? {
            removed += 1;
        }
    }
    println!("  INFO  removed {removed} stale compile-main .elc files");
    Ok(())
}

/// Touch the pdump file so its timestamp is newer than all generated
/// .el files.  This matches GNU `make install` semantics: the binary
/// (dump) is always the last artifact, so `byte-compile-refresh-preloaded`
/// never finds stale files and never reloads source during compilation.
fn touch_bootstrap_pdump(options: &FreshBuildOptions, bootstrap_bin: &Path) -> Result<()> {
    let bin_name = bootstrap_bin
        .file_name()
        .unwrap_or(bootstrap_bin.as_os_str())
        .to_string_lossy();
    let parent = bootstrap_bin.parent().unwrap_or(Path::new("."));
    // pdump filenames are {binary}-{64-hex-chars}.pdump
    let prefix = format!("{bin_name}-");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with(&*prefix) && name_str.ends_with(".pdump") {
            if options.dry_run {
                println!("  would touch: {}", entry.path().display());
            } else {
                #[cfg(unix)]
                {
                    let path = entry.path();
                    let status = std::process::Command::new("touch")
                        .arg("-m")
                        .arg(&path)
                        .status()?;
                    if !status.success() {
                        eprintln!("  WARN  touch {} failed", path.display());
                    }
                }
            }
        }
    }
    Ok(())
}

fn remove_primary_loaddefs_for_regeneration(
    plan: &BytecodePlan,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    loaddefs_el: &Path,
    theme_loaddefs_el: &Path,
) -> Result<()> {
    if plan.uses_incremental_loaddefs() {
        // A partial update keeps the section of every source it does not
        // find, so a deleted or renamed autoloaded library would keep
        // autoloads pointing at the old filename.  Deleting the affected
        // generated file alone is not enough: with the primary output still
        // present the generator stays in update mode (loaddefs-gen.el:602-620)
        // and skips every surviving source older than it, so the regenerated
        // file would lose their sections too.  Removing the primary source
        // outputs makes `updating` nil and regenerates every output in full
        // (loaddefs-gen.el:630-668); the secondary outputs stay as loadable
        // seeds, and no bytecode is touched.
        let affected = loaddefs_files_with_missing_sources(paths)?;
        if affected.is_empty() {
            // GNU's plain `autoloads` target: the generator scans and
            // rewrites only the files whose content changed.  Keeping the
            // existing sources is what makes that path reachable.
            print_synthetic_step("incremental loaddefs scan (existing sources kept)");
            return Ok(());
        }
        print_synthetic_step("regenerate all loaddefs after a recorded source was removed");
        for file in &affected {
            println!("  INFO  records a missing source: {}", file.display());
        }
        for file in [loaddefs_el, theme_loaddefs_el] {
            if options.dry_run {
                println!("  would remove: {}", file.display());
            } else {
                let _ = remove_file_if_exists(file)?;
            }
        }
        return Ok(());
    }
    print_synthetic_step("force full primary loaddefs regeneration");
    // The generated sources go unconditionally: GNU's `autoloads-force` rule
    // is `rm -f $(lisp)/loaddefs.el; $(MAKE) autoloads`, and a partial scrape
    // merged into a previous file is the bug that rule exists to prevent.
    let sources = [loaddefs_el.to_path_buf(), theme_loaddefs_el.to_path_buf()];
    // Their bytecode goes only if this run will recompile it.  Ledger 207:
    // under `--no-byte-compile` nothing downstream recreates these, and the
    // tree then loads `cl-loaddefs.el` through `load-with-code-conversion`,
    // which rewrites `last-coding-system-used` inside whatever called `load'.
    let bytecode = [
        loaddefs_el.with_extension("elc"),
        theme_loaddefs_el.with_extension("elc"),
        paths.lisp_root.join("ldefs-boot.elc"),
        paths.lisp_root.join("emacs-lisp/cl-loaddefs.elc"),
    ];
    let proof = plan.bootstrap_clean_proof();

    if options.dry_run {
        for file in &sources {
            println!("  would remove: {}", file.display());
        }
        for file in &bytecode {
            if proof.is_some() {
                println!("  would remove: {}", file.display());
            } else {
                println!("  would KEEP (--no-byte-compile): {}", file.display());
            }
        }
        return Ok(());
    }

    for file in &sources {
        let _ = remove_file_if_exists(file)?;
    }
    if let Some(proof) = proof {
        for file in &bytecode {
            let _ = remove_generated_bytecode(proof, file)?;
        }
    }
    Ok(())
}

/// After the incremental scan has run, remove any generated output that still
/// records a source that no longer exists.
///
/// The generator writes an output only when it received definitions for it
/// (`loaddefs-gen.el:610-676` groups the collected definitions by output file).
/// A named secondary file whose only source was deleted therefore receives
/// nothing and is never rewritten, so its section for the deleted file would
/// survive the full regeneration.  This sweep runs after the producer has
/// completed: the file stayed available as a loadable seed throughout the
/// scrape, and only a file that is still stale afterwards is removed.
fn remove_loaddefs_outputs_still_recording_a_removed_source(
    plan: &BytecodePlan,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    if !plan.uses_incremental_loaddefs() {
        return Ok(());
    }
    let stale = loaddefs_files_with_missing_sources(paths)?;
    if stale.is_empty() {
        return Ok(());
    }
    print_synthetic_step("remove loaddefs outputs that still record a removed source");
    for file in &stale {
        if options.dry_run {
            println!("  would remove: {}", file.display());
        } else {
            let _ = remove_file_if_exists(file)?;
        }
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn pipeline_paths(options: &FreshBuildOptions) -> PipelinePaths {
    let lisp_root = options.runtime_root.join("lisp");
    PipelinePaths {
        temacs: options.bin_dir.join(executable_name("neomacs-temacs")),
        bootstrap: options.bin_dir.join(executable_name("bootstrap-neomacs")),
        final_bin: options.bin_dir.join(executable_name("neomacs")),
        etc_root: options.runtime_root.join("etc"),
        makefile_in: lisp_root.join("Makefile.in"),
        leim_root: options.repo_root.join("leim"),
        admin_charsets_root: options.repo_root.join("admin/charsets"),
        admin_grammars_root: options.repo_root.join("admin/grammars"),
        admin_unidata_root: options.repo_root.join("admin/unidata"),
        lisp_root,
    }
}

fn executable_name(stem: &str) -> String {
    format!("{stem}{}", env::consts::EXE_SUFFIX)
}

fn ensure_runtime_inputs(paths: &PipelinePaths) -> Result<()> {
    for required in [
        paths.lisp_root.join("loadup.el"),
        paths.makefile_in.clone(),
        paths.lisp_root.join("emacs-lisp/loaddefs-gen.el"),
        paths.leim_root.join("Makefile.in"),
        paths.admin_charsets_root.join("Makefile.in"),
        paths.admin_grammars_root.join("Makefile.in"),
        paths.admin_unidata_root.join("Makefile.in"),
    ] {
        if !required.exists() {
            return Err(format!("missing required path: {}", required.display()).into());
        }
    }
    Ok(())
}

fn ensure_binaries_exist(paths: &PipelinePaths) -> Result<()> {
    for binary in [&paths.temacs, &paths.bootstrap, &paths.final_bin] {
        if !binary.exists() {
            return Err(format!("missing required path: {}", binary.display()).into());
        }
    }
    Ok(())
}

fn patch_primary_executable_fingerprint(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<()> {
    // GNU Emacs hashes and patches the just-linked temacs image, then copies
    // that same executable image for bootstrap-emacs/emacs. Cargo links the
    // user-facing neomacs binary, so treat it as the primary linked image and
    // create the build-role executable names by copying it after patching.
    print_synthetic_step("patch executable pdump fingerprint");
    if options.dry_run {
        println!("  would patch: {}", paths.final_bin.display());
        return Ok(());
    }

    if !paths.final_bin.exists() {
        return Err(format!("missing required path: {}", paths.final_bin.display()).into());
    }
    let image = load_executable_fingerprint_image(&paths.final_bin)?;
    let fingerprint = executable_fingerprint_from_image(&image);
    // Cargo publishes `target/<profile>/neomacs` as a hard link to its
    // deps/<name>-<hash> artifact and re-links that path on every build of the
    // bin unit. Patch the image in place through its inode, before any
    // consumer runs: a rename-replace would give this path a new inode, and
    // the next plain `cargo build` would restore the unpatched deps artifact
    // over it, leaving an executable that does not match its pdump.
    patch_executable_fingerprint_slots(&paths.final_bin, &image.slots, &fingerprint)?;
    println!(
        "  INFO  patched pdump fingerprint {}",
        uppercase_hex(&fingerprint)
    );
    Ok(())
}

fn copy_executable_role_images(options: &FreshBuildOptions, paths: &PipelinePaths) -> Result<()> {
    print_synthetic_step("copy executable role images");
    for destination in [&paths.temacs, &paths.bootstrap] {
        if options.dry_run {
            println!(
                "  would copy: {} -> {}",
                paths.final_bin.display(),
                destination.display()
            );
        } else {
            copy_executable_role_image(&paths.final_bin, destination)?;
        }
    }
    Ok(())
}

fn copy_executable_role_image(source: &Path, destination: &Path) -> Result<()> {
    if source == destination {
        return Ok(());
    }
    // The role image is a published artifact: stage the copy and replace the
    // destination through the shared seam (which preserves permissions).
    neomacs_atomic_publish::copy_atomically(source, destination)?;
    Ok(())
}

#[cfg(test)]
fn executable_fingerprint(binary: &Path) -> Result<[u8; 32]> {
    let image = load_executable_fingerprint_image(binary)?;
    Ok(executable_fingerprint_from_image(&image))
}

fn load_executable_fingerprint_image(binary: &Path) -> Result<ExecutableFingerprintImage> {
    let mut normalized = fs::read(binary)?;
    let slots = executable_fingerprint_slots(&normalized);
    if slots.is_empty() {
        return Err(format!("missing pdump fingerprint record in {}", binary.display()).into());
    }
    for slot in &slots {
        normalized[*slot..*slot + FINGERPRINT_PLACEHOLDER.len()]
            .copy_from_slice(FINGERPRINT_PLACEHOLDER);
    }

    Ok(ExecutableFingerprintImage {
        path: binary.to_path_buf(),
        normalized,
        slots,
    })
}

fn executable_fingerprint_from_image(image: &ExecutableFingerprintImage) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(&image.normalized);

    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

#[cfg(test)]
fn patch_executable_fingerprint(path: &Path, fingerprint: &[u8; 32]) -> Result<()> {
    let bytes = fs::read(path)?;
    let slots = executable_fingerprint_slots(&bytes);
    if slots.is_empty() {
        return Err(format!("missing pdump fingerprint record in {}", path.display()).into());
    }
    patch_executable_fingerprint_slots(path, &slots, fingerprint)?;
    Ok(())
}

fn patch_executable_fingerprint_slots(
    path: &Path,
    slots: &[usize],
    fingerprint: &[u8; 32],
) -> Result<()> {
    #[expect(
        clippy::disallowed_methods,
        reason = "Cargo owns this inode (target/<profile>/neomacs is a hard link to deps/<name>-<hash>); the fingerprint is patched in place before any consumer runs, and renaming the path would break cargo's link."
    )]
    let mut file = fs::OpenOptions::new().write(true).open(path)?;
    for slot in slots {
        file.seek(SeekFrom::Start((*slot).try_into()?))?;
        file.write_all(fingerprint)?;
    }
    Ok(())
}

fn executable_fingerprint_slots(bytes: &[u8]) -> Vec<usize> {
    let mut slots = Vec::new();
    let mut start = 0usize;
    while let Some(relative) = find_bytes(&bytes[start..], FINGERPRINT_MAGIC_START) {
        let record_start = start + relative;
        let slot_start = record_start + FINGERPRINT_MAGIC_START.len();
        let record_end = record_start + FINGERPRINT_RECORD_LEN;
        if record_end <= bytes.len()
            && &bytes[slot_start + FINGERPRINT_PLACEHOLDER.len()..record_end]
                == FINGERPRINT_MAGIC_END
        {
            slots.push(slot_start);
            start = record_end;
        } else {
            start = record_start + 1;
        }
    }
    slots
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn uppercase_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut out, "{byte:02X}").expect("write to string");
    }
    out
}

fn cargo_program() -> PathBuf {
    tool_program("cargo")
}

fn tool_program(name: &str) -> PathBuf {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_program_on_path(name, env::var_os("PATH").as_deref(), &cwd)
        .unwrap_or_else(|| PathBuf::from(name))
}

fn resolve_program_on_path(program: &str, path: Option<&OsStr>, cwd: &Path) -> Option<PathBuf> {
    let path = path?;
    let candidate_names = path_lookup_candidate_names(program);
    for dir in env::split_paths(path) {
        let dir = if dir.is_absolute() {
            dir
        } else {
            cwd.join(dir)
        };
        for candidate_name in &candidate_names {
            let candidate = dir.join(candidate_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn path_lookup_candidate_names(program: &str) -> Vec<OsString> {
    path_lookup_candidate_names_with(program, env::var_os("PATHEXT").as_deref())
}

fn path_lookup_candidate_names_with(program: &str, pathext: Option<&OsStr>) -> Vec<OsString> {
    let program_path = Path::new(program);
    if program_path.extension().is_some() {
        return vec![OsString::from(program)];
    }

    #[cfg(windows)]
    {
        let pathext = pathext.unwrap_or_else(|| OsStr::new(".COM;.EXE;.BAT;.CMD"));
        let mut candidates = Vec::new();
        for ext in env::split_paths(pathext) {
            let ext = ext.as_os_str().to_string_lossy();
            let ext = ext.trim_matches(';').trim();
            if ext.is_empty() {
                continue;
            }
            let ext = if ext.starts_with('.') {
                ext.to_string()
            } else {
                format!(".{ext}")
            };
            let candidate = OsString::from(format!("{program}{ext}"));
            if !candidates.iter().any(|existing: &OsString| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&candidate.to_string_lossy())
            }) {
                candidates.push(candidate);
            }
        }
        candidates
    }

    #[cfg(not(windows))]
    {
        let _ = pathext;
        vec![OsString::from(program)]
    }
}

const CAPTURED_OUTPUT_TAIL_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CommandExecutionMode {
    /// Stream child stdio directly to the parent (Cargo builds, interactive steps).
    Inherit,
    /// Detach stdin and sink combined stdout/stderr into an unlinked temporary
    /// file (`tempfile::tempfile()`), logging concise start/completion lines.
    /// Regular files never block on an undrained pty (`file_tty_write`) or a
    /// fixed-capacity pipe; on failure the bounded output tail is attached.
    CapturedStep,
    /// Same unlinked-file stdio isolation as `CapturedStep`, but silent per
    /// job on success so parallel wave coordinators emit one summary line per
    /// wave instead of flooding stdout from N concurrent workers.
    CapturedWaveJob,
}

fn run_command(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::Inherit,
    )
}

fn run_captured_step(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::CapturedStep,
    )
}

fn run_captured_wave_job(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
) -> Result<()> {
    run_command_with_mode(
        options,
        cwd,
        program,
        args,
        envs,
        CommandExecutionMode::CapturedWaveJob,
    )
}

fn run_command_with_mode(
    options: &FreshBuildOptions,
    cwd: &Path,
    program: &Path,
    args: &[OsString],
    envs: &[(OsString, OsString)],
    mode: CommandExecutionMode,
) -> Result<()> {
    if options.dry_run || mode != CommandExecutionMode::CapturedWaveJob {
        print_command(program.as_os_str(), args);
    }
    if options.dry_run {
        return Ok(());
    }

    let started = Instant::now();
    let program_name = program.file_name().unwrap_or(program.as_os_str());

    let mut command = Command::new(program);
    command.current_dir(cwd);
    command.args(args.iter().map(OsString::as_os_str));
    configure_fresh_build_environment(&mut command, envs);
    if program.file_name() == Some(OsStr::new("cargo")) {
        remove_outer_cargo_env(&mut command);
    }

    let mut capture = match mode {
        CommandExecutionMode::Inherit => None,
        CommandExecutionMode::CapturedStep | CommandExecutionMode::CapturedWaveJob => {
            let file = tempfile::tempfile()?;
            let stdout_file = file.try_clone()?;
            let stderr_file = file.try_clone()?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout_file))
                .stderr(Stdio::from(stderr_file));
            Some(file)
        }
    };

    let status = command.status()?;
    let elapsed_ms = started.elapsed().as_millis();
    if mode != CommandExecutionMode::CapturedWaveJob {
        let args_str = args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "  INFO  [{program_name:?} {args_str}] exited with {} in {elapsed_ms}ms",
            status
                .code()
                .map_or_else(|| "signal".to_string(), |c| c.to_string()),
        );
    }
    if !status.success() {
        if let Some(file) = capture.as_mut() {
            let tail = read_captured_tail(file, CAPTURED_OUTPUT_TAIL_BYTES)
                .unwrap_or_else(|err| format!("<failed to read captured output: {err}>"));
            return Err(command_failure_with_output(program, args, status, &tail).into());
        }
        return Err(command_failure(program, args, status).into());
    }
    Ok(())
}

fn read_captured_tail(file: &mut fs::File, max_bytes: usize) -> std::io::Result<String> {
    let len = file.seek(SeekFrom::End(0))?;
    if len == 0 {
        return Ok(String::new());
    }
    let start = len.saturating_sub(max_bytes as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    if start > 0 {
        Ok(format!(
            "[captured output truncated: showing last {} of {} bytes]\n{}",
            bytes.len(),
            len,
            text
        ))
    } else {
        Ok(text.into_owned())
    }
}

fn command_failure_with_output(
    program: &Path,
    args: &[OsString],
    status: ExitStatus,
    captured: &str,
) -> String {
    let mut rendered = command_failure(program, args, status);
    let trimmed = captured.trim_end();
    if !trimmed.is_empty() {
        rendered.push_str("\n--- captured output ---\n");
        rendered.push_str(trimmed);
        rendered.push_str("\n--- end captured output ---");
    }
    rendered
}

const BUILD_TIME_EMACS_ENV_VARS: [&str; 2] = ["EMACSLOADPATH", "EMACSNATIVELOADPATH"];

/// Configure one fresh-build child without inheriting dump producer controls.
///
/// This command is owned by the invoking build process. Producer flags are
/// enabled by their presence, so neither an inherited `=0` nor a dry-run flag may
/// override the command-line plan. Only the final dump gets explicit flags.
fn configure_fresh_build_environment(command: &mut Command, envs: &[(OsString, OsString)]) {
    command.env_remove(AOT_PRELOAD_ENV);
    command.env_remove(AOT_PRELOAD_DRY_RUN_ENV);
    command.envs(envs.iter().map(|(key, value)| (key, value)));
    remove_build_time_emacs_env(command);
}

/// Keep xtask's bootstrap, generation, compilation, and dump subprocesses
/// isolated from the invoking user's installed Emacs packages.  GNU Emacs's
/// build makefiles likewise unexport these variables before invoking Emacs.
fn remove_build_time_emacs_env(command: &mut Command) {
    for key in BUILD_TIME_EMACS_ENV_VARS {
        command.env_remove(key);
    }
}

fn remove_outer_cargo_env(command: &mut Command) {
    for (key, _) in env::vars_os() {
        if should_remove_outer_cargo_env(&key) {
            command.env_remove(key);
        }
    }
}

fn should_remove_outer_cargo_env(key: &OsStr) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };

    matches!(
        key,
        "CARGO"
            | "CARGO_CRATE_NAME"
            | "CARGO_MANIFEST_DIR"
            | "CARGO_MANIFEST_LINKS"
            | "CARGO_MANIFEST_PATH"
            | "CARGO_PRIMARY_PACKAGE"
            | "OUT_DIR"
    ) || key.starts_with("CARGO_BIN_EXE_")
        || key.starts_with("CARGO_CFG_")
        || key.starts_with("CARGO_FEATURE_")
        || key.starts_with("CARGO_PKG_")
}

fn command_failure(program: &Path, args: &[OsString], status: ExitStatus) -> String {
    let mut rendered = String::new();
    write!(
        &mut rendered,
        "command failed with status {status}: {}",
        shell_quote(program.as_os_str())
    )
    .expect("write to string");
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    rendered
}

fn redirected_command_failure(
    program: &Path,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
    status: ExitStatus,
) -> String {
    let mut rendered = String::new();
    write!(
        &mut rendered,
        "command failed with status {status}: {}",
        redirected_command_string(program.as_os_str(), args, input, output)
    )
    .expect("write to string");
    rendered
}

fn print_command(program: &OsStr, args: &[OsString]) {
    let mut rendered = String::from("+ ");
    rendered.push_str(&shell_quote(program));
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    println!("{rendered}");
}

fn print_redirected_command(
    program: &OsStr,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
) {
    println!(
        "+ {}",
        redirected_command_string(program, args, input, output)
    );
}

fn redirected_command_string(
    program: &OsStr,
    args: &[OsString],
    input: Option<&Path>,
    output: &Path,
) -> String {
    let mut rendered = String::new();
    rendered.push_str(&shell_quote(program));
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_quote(arg.as_os_str()));
    }
    if let Some(input) = input {
        rendered.push_str(" < ");
        rendered.push_str(&shell_quote(input.as_os_str()));
    }
    rendered.push_str(" > ");
    rendered.push_str(&shell_quote(output.as_os_str()));
    rendered
}

fn print_synthetic_step(message: &str) {
    println!("+ {message}");
}

fn shell_quote(value: &OsStr) -> String {
    let text = value.to_string_lossy();
    if text.is_empty()
        || text
            .chars()
            .any(|ch| ch.is_whitespace() || "'\"\\$`()[]{}*?&;<>|!".contains(ch))
    {
        format!("'{}'", text.replace('\'', "'\"'\"'"))
    } else {
        text.into_owned()
    }
}

fn loaddefs_dirs(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(
        lisp_root,
        |relative| !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term")),
    )
}

/// Generated loaddefs files that still record autoloads for a source file
/// that no longer exists.
///
/// GNU's partial update (`loaddefs-generate` with `updating` true) replaces
/// only the sections of files it finds and keeps every other section, so a
/// deleted or renamed autoloaded library leaves commands pointing at its old
/// filename.  Deleting the generated file forces the generator's
/// full-regeneration path for that directory.
fn loaddefs_files_with_missing_sources(paths: &PipelinePaths) -> Result<Vec<PathBuf>> {
    let mut affected = Vec::new();
    for dir in loaddefs_dirs(&paths.lisp_root)? {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            // Every generated output ends with `loaddefs.el`: the directory
            // file and named outputs a source selects with a file-local
            // `generated-autoload-file` (cl-loaddefs.el, calc-loaddefs.el,
            // foo-loaddefs.el from a cookie, theme-loaddefs.el).
            if !entry.file_type()?.is_file() || !name.ends_with("loaddefs.el") {
                continue;
            }
            let file = entry.path();
            let Ok(contents) = fs::read_to_string(&file) else {
                continue;
            };
            if loaddefs_contents_reference_missing_source(&contents, &dir) {
                affected.push(file);
            }
        }
    }
    affected.sort();
    Ok(affected)
}

fn loaddefs_contents_reference_missing_source(contents: &str, base: &Path) -> bool {
    const HEADER: &str = ";;; Generated autoloads from ";
    contents
        .lines()
        .filter_map(|line| line.strip_prefix(HEADER))
        .any(|relative| {
            let relative = relative.trim();
            !relative.is_empty() && !base.join(relative).is_file()
        })
}

fn lisp_dirs_for_custom_dependencies(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(
        lisp_root,
        |relative| !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term")),
    )
}

fn lisp_dirs_for_finder_data(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(lisp_root, |relative| {
        !matches!(relative, rel if rel == Path::new("obsolete") || rel == Path::new("term"))
            && !matches!(
                relative
                    .components()
                    .next()
                    .and_then(|component| component.as_os_str().to_str()),
                Some("leim")
            )
    })
}

fn lisp_dirs_for_subdirs_update(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    lisp_dirs_matching_gnu_subdirs(lisp_root, |relative| {
        let relative = relative.as_os_str().to_string_lossy();
        !relative.starts_with("cedet") && !relative.starts_with("leim")
    })
}

fn lisp_dirs_matching_gnu_subdirs(
    lisp_root: &Path,
    include_relative: impl Fn(&Path) -> bool,
) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    collect_lisp_dirs(lisp_root, &mut dirs)?;
    dirs.retain(|dir| dir.strip_prefix(lisp_root).map_or(true, &include_relative));
    dirs.sort();
    Ok(dirs)
}

fn run_update_subdirs(options: &FreshBuildOptions, paths: &PipelinePaths) -> Result<()> {
    print_synthetic_step("update subdirs.el files");
    if options.dry_run {
        return Ok(());
    }

    let mut scanned = 0;
    let mut written = 0;
    let mut removed = 0;
    for dir in lisp_dirs_for_subdirs_update(&paths.lisp_root)? {
        scanned += 1;
        match update_subdirs_file(&dir)? {
            UpdateSubdirsChange::Unchanged => {}
            UpdateSubdirsChange::Written => written += 1,
            UpdateSubdirsChange::Removed => removed += 1,
        }
    }

    println!("  INFO  update-subdirs scanned {scanned} dirs, wrote {written}, removed {removed}");
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateSubdirsChange {
    Unchanged,
    Written,
    Removed,
}

fn update_subdirs_file(dir: &Path) -> Result<UpdateSubdirsChange> {
    let subdirs = update_subdirs_expression(dir)?;
    let target = dir.join("subdirs.el");
    if subdirs.is_empty() {
        match fs::remove_file(&target) {
            Ok(()) => return Ok(UpdateSubdirsChange::Removed),
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Ok(UpdateSubdirsChange::Unchanged);
            }
            Err(err) => return Err(format!("remove {}: {err}", target.display()).into()),
        }
    }

    let contents = update_subdirs_contents(&subdirs);
    let temp = dir.join("subdirs.el~");
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(format!("remove {}: {err}", temp.display()).into()),
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "build-tooling step in update_subdirs_file: writes a run-owned build tree, command log, or staged input; shipped artifacts publish through the seam."
    )]
    fs::write(&temp, contents.as_bytes())
        .map_err(|err| format!("write {}: {err}", temp.display()))?;

    let existing = fs::read(&target).ok();
    if existing.as_deref() == Some(contents.as_bytes()) {
        fs::remove_file(&temp).map_err(|err| format!("remove {}: {err}", temp.display()))?;
        Ok(UpdateSubdirsChange::Unchanged)
    } else {
        neomacs_atomic_publish::publish_staged_path(&temp, &target)
            .map_err(|err| format!("rename {} to {}: {err}", temp.display(), target.display()))?;
        Ok(UpdateSubdirsChange::Written)
    }
}

fn update_subdirs_expression(dir: &Path) -> Result<String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(format!("read {}: {err}", dir.display()).into()),
    };
    let mut entries = entries.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());

    let mut subdirs = String::new();
    for entry in entries {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| format!("non-utf8 Lisp subdirectory under {}", dir.display()))?;
        if update_subdirs_ignores_name(name) {
            continue;
        }

        if name == "obsolete" {
            write!(&mut subdirs, " \"{name}\"").expect("write to string");
        } else {
            subdirs = format!("\"{name}\" {subdirs}");
        }
    }

    Ok(subdirs)
}

fn update_subdirs_ignores_name(name: &str) -> bool {
    name.starts_with('.')
        || name.ends_with(".elc")
        || name.ends_with(".el")
        || name == "term"
        || name == "RCS"
        || name == "CVS"
        || name == "Old"
        || name.starts_with('=')
        || name.ends_with('~')
        || name.ends_with(".orig")
        || name.ends_with(".rej")
}

fn update_subdirs_contents(subdirs: &str) -> String {
    format!(
        ";; In load-path, after this directory should come  -*- lexical-binding: t -*-\n\
;; certain of its subdirectories.  Here we specify them.\n\
(normal-top-level-add-to-load-path '({subdirs}))\n\
;; Local Variables:\n\
;; version-control: never\n\
;; no-byte-compile: t\n\
;; no-update-autoloads: t\n\
;; End:\n"
    )
}

fn run_compile_main(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
) -> Result<()> {
    remove_lisp_bytecode_without_source(options, paths)?;

    let main_first_sources = parse_main_first_sources(&paths.makefile_in, &paths.lisp_root)?;
    let mut seen = BTreeSet::new();
    let mut main_first = Vec::new();
    for source in main_first_sources {
        push_compile_main_source(source, &mut seen, &mut main_first)?;
    }
    let mut general = Vec::new();
    for source in compile_main_sources(&paths.lisp_root)? {
        if seen.contains(&source) {
            continue;
        }
        push_compile_main_source(source, &mut seen, &mut general)?;
    }
    let dependencies = parse_compile_main_dependencies(&paths.makefile_in, &paths.lisp_root)?;

    let main_first = main_first
        .into_iter()
        .filter(|source| compile_main_needs_rebuild(source))
        .collect::<Vec<_>>();
    let general = compile_main_sources_needing_rebuild(general, &dependencies);

    if main_first.is_empty() && general.is_empty() {
        return Ok(());
    }

    print_synthetic_step("compile Lisp bytecode (GNU compile-main)");
    println!(
        "  INFO  byte-compiling {} .el files",
        main_first.len() + general.len()
    );
    let mut errors = Vec::new();
    let jobs = compile_main_jobs();

    if !main_first.is_empty() {
        println!(
            "  INFO  byte-compiling {} MAIN_FIRST .el files sequentially",
            main_first.len(),
        );
        errors.extend(run_compile_main_serial(options, paths, envs, main_first));
    }

    if !general.is_empty() {
        println!(
            "  INFO  byte-compiling {} general .el files with {jobs} parallel jobs",
            general.len()
        );
        // GNU make lets a compiler see whatever bytecode happens to exist;
        // order instead by what each compile loads, so every file compiles
        // against published dependency bytecode and the result does not
        // depend on timing.  The Makefile prerequisites stay in the graph.
        let mut order = scan_compile_main_load_dependencies(options, paths, envs, &general)?;
        for (source, deps) in &dependencies {
            order
                .entry(source.clone())
                .or_default()
                .extend(deps.iter().cloned());
        }
        errors.extend(run_compile_main_parallel(
            options, paths, envs, general, &order, jobs,
        )?);
    }

    if !errors.is_empty() {
        eprintln!("  ERROR  {} files failed to byte-compile:", errors.len());
        for e in &errors {
            eprintln!("    - {}", e);
        }
        return Err(compile_main_failure_summary(&errors).into());
    }

    Ok(())
}

fn compile_main_failure_summary(errors: &[String]) -> String {
    format!(
        "compile-main failed to byte-compile {} file{}",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    )
}

fn run_preloaded_lisp_byte_compile(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    bytecode_plan: &BytecodePlan,
) -> Result<()> {
    print_synthetic_step("byte-compile loadup preloaded Lisp (GNU src/lisp.mk)");
    let all_sources =
        parse_preloaded_lisp_sources(&paths.lisp_root.join("loadup.el"), &paths.lisp_root)?;
    let characters_source = paths.lisp_root.join("international/characters.el");
    let unicode_deps = preloaded_characters_dependency_sources(&paths.lisp_root);
    if all_sources.contains(&characters_source) {
        let deps_to_compile = unicode_deps
            .iter()
            .filter(|source| {
                options.dry_run
                    || bytecode_needs_rebuild(source)
                    || bytecode_plan.is_forced_preloaded(&paths.lisp_root, source)
            })
            .collect::<Vec<_>>();
        for source in deps_to_compile {
            run_preloaded_lisp_byte_compile_source(options, paths, envs, source)?;
        }
    }

    let sources = all_sources
        .into_iter()
        .filter(|source| {
            options.dry_run
                || bytecode_plan.is_forced_preloaded(&paths.lisp_root, source)
                || if *source == characters_source {
                    bytecode_needs_rebuild_with_dependencies(source, &unicode_deps)
                } else {
                    bytecode_needs_rebuild(source)
                }
        })
        .collect::<Vec<_>>();

    if sources.is_empty() {
        println!("  INFO  loadup preloaded .elc files are up to date");
        return Ok(());
    }

    let jobs = compile_main_jobs();
    println!(
        "  INFO  byte-compiling {} loadup preloaded .el files with {jobs} parallel jobs",
        sources.len()
    );

    if options.dry_run {
        for source in &sources {
            run_preloaded_lisp_byte_compile_source(options, paths, envs, source)?;
        }
    } else {
        let started = Instant::now();
        let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
        let wave = compile_wave::PlannedWave::create(&paths.lisp_root, &sources)?;
        let errors: Vec<String> = pool.install(|| {
            wave.jobs()
                .par_iter()
                .filter_map(|job| {
                    run_preloaded_lisp_pending_source(options, paths, envs, job)
                        .err()
                        .map(|err| format!("{} ({err})", job.source().display()))
                })
                .collect()
        });
        println!(
            "  INFO  finished {} loadup preloaded .el job{} ({} failed) in {}ms",
            sources.len(),
            if sources.len() == 1 { "" } else { "s" },
            errors.len(),
            started.elapsed().as_millis(),
        );

        if !errors.is_empty() {
            let retained = wave.retain();
            eprintln!(
                "  ERROR  {} preloaded .el file{} failed to byte-compile:",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" }
            );
            for error in &errors {
                eprintln!("    - {error}");
            }
            return Err(format!(
                "{} preloaded file{} failed to byte-compile; unpublished wave retained at {}",
                errors.len(),
                if errors.len() == 1 { "" } else { "s" },
                retained.display()
            )
            .into());
        }
        wave.validate()?.publish()?.finish()?;
    }

    Ok(())
}

fn compile_main_jobs() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .max(1)
}

/// Run `compile-deps.el` with the final binary to list the files each of
/// `sources` loads while it is byte-compiled, as edges between `sources`.

fn scan_compile_main_load_dependencies(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: &[PathBuf],
) -> Result<BTreeMap<PathBuf, BTreeSet<PathBuf>>> {
    let scratch = tempfile::Builder::new()
        .prefix("neomacs-compile-deps-")
        .tempdir()?;
    let program = scratch.path().join("compile-deps.el");
    let input = scratch.path().join("sources");
    let output = scratch.path().join("edges");
    #[expect(
        clippy::disallowed_methods,
        reason = "Load-scan program and source list written into a tempdir. Those paths are not published."
    )]
    fs::write(&program, compile_wave::LOAD_SCAN_PROGRAM)?;
    let mut listing = String::new();
    for source in sources {
        let source = source
            .to_str()
            .ok_or_else(|| format!("non-UTF-8 Lisp source path: {}", source.display()))?;
        listing.push_str(source);
        listing.push('\n');
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "Load-scan program and source list written into a tempdir. Those paths are not published."
    )]
    fs::write(&input, listing)?;

    let args = [
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("-l"),
        program.into_os_string(),
        OsString::from("--eval"),
        OsString::from(format!(
            "(xtask-compile-deps-batch {} {})",
            elisp_string_literal(&input),
            elisp_string_literal(&output)
        )),
    ];
    run_captured_step(
        options,
        &options.repo_root,
        compile_main_emacs(paths),
        &args,
        envs,
    )?;
    if options.dry_run {
        return Ok(BTreeMap::new());
    }
    let edges = compile_wave::parse_load_dependencies(&fs::read_to_string(&output)?, sources);
    println!(
        "  INFO  compile-main load scan: {} edges among {} files",
        edges.values().map(BTreeSet::len).sum::<usize>(),
        sources.len()
    );
    Ok(edges)
}

fn run_compile_main_parallel(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    jobs: usize,
) -> Result<Vec<String>> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let waves = compile_main_dependency_waves(sources, dependencies);
    println!(
        "  INFO  compile-main dependency order: {} waves of {:?} files",
        waves.len(),
        waves.iter().map(Vec::len).collect::<Vec<_>>()
    );
    let mut errors = Vec::new();

    for sources in waves {
        if options.dry_run {
            errors.extend(sources.iter().filter_map(|source| {
                run_final_compile_main_source(options, paths, envs, source)
                    .err()
                    .map(|err| format!("{} ({err})", source.display()))
            }));
            continue;
        }
        let wave_started = Instant::now();
        let wave = compile_wave::PlannedWave::create(&paths.lisp_root, &sources)?;
        let wave_errors: Vec<String> = pool.install(|| {
            wave.jobs()
                .par_iter()
                .filter_map(|job| {
                    run_final_compile_main_pending_source(options, paths, envs, job)
                        .err()
                        .map(|err| format!("{} ({err})", job.source().display()))
                })
                .collect()
        });
        println!(
            "  INFO  finished compile-main wave of {} .el file{} ({} failed) in {}ms",
            sources.len(),
            if sources.len() == 1 { "" } else { "s" },
            wave_errors.len(),
            wave_started.elapsed().as_millis(),
        );
        if !wave_errors.is_empty() {
            let retained = wave.retain();
            errors.extend(wave_errors);
            errors.push(format!(
                "unpublished bytecode wave retained at {}",
                retained.display()
            ));
            break;
        }
        wave.validate()?.publish()?.finish()?;
    }

    Ok(errors)
}

fn run_compile_main_serial(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    sources: Vec<PathBuf>,
) -> Vec<String> {
    sources
        .iter()
        .filter_map(|source| {
            run_final_compile_main_source(options, paths, envs, source)
                .err()
                .map(|err| format!("{} ({err})", source.display()))
        })
        .collect()
}

fn compile_main_dependency_waves(
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> Vec<Vec<PathBuf>> {
    compile_wave::dependency_waves(sources, dependencies)
}

fn compile_main_sources_needing_rebuild(
    sources: Vec<PathBuf>,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> Vec<PathBuf> {
    let initial_rebuild = sources
        .iter()
        .filter(|source| {
            compile_main_needs_rebuild(source)
                || compile_main_dependency_bytecode_newer(source, dependencies)
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    let rebuild = compile_main_rebuild_closure(&sources, dependencies, initial_rebuild);

    sources
        .into_iter()
        .filter(|source| rebuild.contains(source))
        .collect()
}

fn compile_main_rebuild_closure(
    sources: &[PathBuf],
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
    mut rebuild: BTreeSet<PathBuf>,
) -> BTreeSet<PathBuf> {
    let source_set = sources.iter().cloned().collect::<BTreeSet<_>>();

    loop {
        let mut changed = false;
        for source in sources {
            if rebuild.contains(source) {
                continue;
            }
            let dependency_will_rebuild = dependencies.get(source).is_some_and(|deps| {
                deps.iter()
                    .any(|dep| source_set.contains(dep) && rebuild.contains(dep))
            });
            if dependency_will_rebuild {
                changed |= rebuild.insert(source.clone());
            }
        }
        if !changed {
            break;
        }
    }

    rebuild
}

fn compile_main_dependency_bytecode_newer(
    source: &Path,
    dependencies: &BTreeMap<PathBuf, BTreeSet<PathBuf>>,
) -> bool {
    let Some(deps) = dependencies.get(source) else {
        return false;
    };
    let target_elc = source.with_extension("elc");
    let Ok(target_mtime) = fs::metadata(&target_elc).and_then(|metadata| metadata.modified())
    else {
        return true;
    };

    deps.iter().any(|dep| {
        let dep_elc = dep.with_extension("elc");
        fs::metadata(&dep_elc)
            .and_then(|metadata| metadata.modified())
            .map_or_else(
                |_| dep.is_file() && compile_main_needs_rebuild(dep),
                |dep_mtime| dep_mtime > target_mtime,
            )
    })
}

fn run_bootstrap_byte_compile_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    run_byte_compile_source_with(options, bootstrap_byte_compile_emacs(paths), envs, source)
}

fn run_preloaded_lisp_byte_compile_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    let args = preloaded_lisp_args_for_source(options.native_comp, source);
    run_captured_step(
        options,
        &options.repo_root,
        bootstrap_byte_compile_emacs(paths),
        &args,
        envs,
    )
}

fn run_final_compile_main_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    run_byte_compile_source_with(options, compile_main_emacs(paths), envs, source)
}

fn run_byte_compile_source_with(
    options: &FreshBuildOptions,
    program: &Path,
    envs: &[(OsString, OsString)],
    source: &Path,
) -> Result<()> {
    let args = compile_main_args_for_source(options.native_comp, source);
    run_captured_step(options, &options.repo_root, program, &args, envs)
}

fn run_preloaded_lisp_pending_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    pending: &compile_wave::PendingOutput,
) -> Result<()> {
    let mut args = preloaded_lisp_args_for_source(options.native_comp, pending.source());
    pending.redirect_args(&mut args)?;
    run_captured_wave_job(
        options,
        &options.repo_root,
        bootstrap_byte_compile_emacs(paths),
        &args,
        envs,
    )
}

fn run_final_compile_main_pending_source(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
    envs: &[(OsString, OsString)],
    pending: &compile_wave::PendingOutput,
) -> Result<()> {
    let mut args = compile_main_args_for_source(options.native_comp, pending.source());
    pending.redirect_args(&mut args)?;
    run_captured_wave_job(
        options,
        &options.repo_root,
        compile_main_emacs(paths),
        &args,
        envs,
    )
}

fn compile_main_emacs(paths: &PipelinePaths) -> &Path {
    &paths.final_bin
}

fn bootstrap_byte_compile_emacs(paths: &PipelinePaths) -> &Path {
    &paths.bootstrap
}

fn push_compile_main_source(
    source: PathBuf,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) -> Result<()> {
    if !source.is_file() {
        return Err(format!("compile-main source does not exist: {}", source.display()).into());
    }

    if seen.insert(source.clone()) {
        out.push(source);
    }
    Ok(())
}

fn parse_main_first_sources(makefile_in: &Path, lisp_root: &Path) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_main_first_sources_from_str(&contents, lisp_root))
}

fn parse_main_first_sources_from_str(contents: &str, lisp_root: &Path) -> Vec<PathBuf> {
    let mut capture = false;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        if let Some(rest) = strip_makefile_assignment(line, "MAIN_FIRST") {
            capture = line.ends_with('\\');
            emit_lisp_source_paths(rest, lisp_root, &mut seen, &mut out);
            continue;
        }

        if capture {
            emit_lisp_source_paths(line, lisp_root, &mut seen, &mut out);
            capture = line.ends_with('\\');
        }
    }

    out
}

fn compile_main_sources(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    collect_lisp_dirs(lisp_root, &mut dirs)?;
    dirs.sort();

    let mut sources = Vec::new();
    for dir in dirs {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut files = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_file()
                    && path.extension() == Some(OsStr::new("el"))
                    && !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with('.'))
            })
            .collect::<Vec<_>>();
        files.sort();

        for source in files {
            if compile_main_should_consider(&source)? {
                sources.push(source);
            }
        }
    }

    Ok(sources)
}

fn collect_lisp_dirs(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    out.push(current.to_path_buf());

    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            collect_lisp_dirs(&path, out)?;
        }
    }

    Ok(())
}

/// GNU `lisp/Makefile.in:369-373`, asked through the shared rule module so
/// that the build and the tree-scan guard read one predicate (ledger 207).
fn compile_main_should_consider(source: &Path) -> Result<bool> {
    Ok(compile_main_rule::BytecodeCoverage::of(source)?.compile_main_considers())
}

fn compile_main_needs_rebuild(source: &Path) -> bool {
    if !compile_main_should_consider(source).unwrap_or(true) {
        return false;
    }
    bytecode_needs_rebuild(source)
}

fn source_has_no_byte_compile_marker(source: &Path) -> Result<bool> {
    Ok(compile_main_rule::source_declares_no_byte_compile(source)?)
}

fn parse_compile_main_dependencies(
    makefile_in: &Path,
    lisp_root: &Path,
) -> Result<BTreeMap<PathBuf, BTreeSet<PathBuf>>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_compile_main_dependencies_from_str(
        &contents, lisp_root,
    ))
}

fn parse_compile_main_dependencies_from_str(
    contents: &str,
    lisp_root: &Path,
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let mut dependencies = BTreeMap::new();
    let mut logical = String::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        let continuation = line.ends_with('\\');
        let fragment = line.strip_suffix('\\').unwrap_or(line);
        logical.push_str(fragment);
        logical.push(' ');

        if continuation {
            continue;
        }

        if let Some((targets, deps)) = logical.split_once(':') {
            let targets = compile_main_dependency_paths(targets, lisp_root);
            let deps = compile_main_dependency_paths(deps, lisp_root)
                .into_iter()
                .collect::<BTreeSet<_>>();
            if !targets.is_empty() && !deps.is_empty() {
                for target in targets {
                    dependencies
                        .entry(target)
                        .or_insert_with(BTreeSet::new)
                        .extend(deps.iter().cloned());
                }
            }
        }

        logical.clear();
    }

    dependencies
}

fn compile_main_dependency_paths(fragment: &str, lisp_root: &Path) -> Vec<PathBuf> {
    let normalized = fragment.replace('\\', " ");
    normalized
        .split_whitespace()
        .filter_map(|token| {
            let stripped = token.strip_prefix("$(lisp)/")?;
            let mut path = lisp_root.join(stripped);
            if path.extension() != Some(OsStr::new("elc")) {
                return None;
            }
            path.set_extension("el");
            Some(path)
        })
        .collect()
}

fn compile_main_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
        OsString::from("--eval"),
        OsString::from("(setq org--inhibit-version-check t)"),
    ];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte+native-compile"));
    } else {
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte-compile"));
    }
    args.push(source.as_os_str().to_os_string());
    args
}

fn preloaded_lisp_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
        OsString::from("--eval"),
        OsString::from("(setq org--inhibit-version-check t)"),
    ];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("byte-compile-refresh-preloaded"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte+native-compile"));
    } else {
        args.push(OsString::from("-l"));
        args.push(OsString::from("bytecomp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("byte-compile-refresh-preloaded"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte-compile"));
    }
    args.push(source.as_os_str().to_os_string());
    args
}

fn parse_compile_first_sources(
    makefile_in: &Path,
    lisp_root: &Path,
    native_comp: bool,
) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_compile_first_sources_from_str(
        &contents,
        lisp_root,
        native_comp,
    ))
}

/// The loadup preloaded list, from the single implementation shared with the
/// oracle attestation (`neomacs-test-env`): GNU's own `src/Makefile.in` rule.
fn parse_preloaded_lisp_sources(loadup: &Path, lisp_root: &Path) -> Result<Vec<PathBuf>> {
    Ok(neomacs_test_env::fresh_build_stamp::parse_preloaded_sources(loadup, lisp_root)?)
}

#[cfg(test)]
fn parse_preloaded_lisp_sources_from_str(contents: &str, lisp_root: &Path) -> Vec<PathBuf> {
    neomacs_test_env::fresh_build_stamp::parse_preloaded_sources_from_str(contents, lisp_root)
}

fn parse_compile_first_sources_from_str(
    contents: &str,
    lisp_root: &Path,
    native_comp: bool,
) -> Vec<PathBuf> {
    let mut capture = false;
    let mut in_native_block = false;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        if line == "ifeq ($(HAVE_NATIVE_COMP),yes)" {
            in_native_block = true;
            continue;
        }
        if line == "endif" {
            in_native_block = false;
            continue;
        }

        if let Some(rest) = strip_compile_first_assignment(line) {
            if in_native_block && !native_comp {
                capture = line.ends_with('\\');
                continue;
            }
            capture = line.ends_with('\\');
            emit_compile_first_paths(rest, lisp_root, &mut seen, &mut out);
            continue;
        }

        if capture {
            emit_compile_first_paths(line, lisp_root, &mut seen, &mut out);
            capture = line.ends_with('\\');
        }
    }

    out.into_iter().filter(|path| path.is_file()).collect()
}

/// Return true if `source` (a .el file) needs to be byte-compiled because
/// its .elc sibling is missing or older.  Mirrors what GNU make would do
/// for a `%.elc: %.el` pattern rule under lisp/Makefile.in.
fn compile_first_needs_rebuild(source: &Path) -> bool {
    bytecode_needs_rebuild(source)
}

fn bytecode_needs_rebuild(source: &Path) -> bool {
    let elc = source.with_extension("elc");
    let Ok(source_meta) = fs::metadata(source) else {
        // Can't stat the source — let the compiler surface the
        // error rather than silently skipping it.
        return true;
    };
    let Ok(elc_meta) = fs::metadata(&elc) else {
        return true; // .elc missing
    };
    let source_mtime = source_meta.modified().ok();
    let elc_mtime = elc_meta.modified().ok();
    match (source_mtime, elc_mtime) {
        (Some(s), Some(e)) => s > e,
        _ => true,
    }
}

fn bytecode_needs_rebuild_with_dependencies(source: &Path, dependencies: &[PathBuf]) -> bool {
    if bytecode_needs_rebuild(source) {
        return true;
    }
    let elc = source.with_extension("elc");
    let Ok(elc_meta) = fs::metadata(&elc) else {
        return true;
    };
    let elc_mtime = elc_meta.modified().ok();
    dependencies.iter().any(|dependency| {
        bytecode_needs_rebuild(dependency)
            || fs::metadata(dependency.with_extension("elc"))
                .and_then(|metadata| metadata.modified())
                .ok()
                .zip(elc_mtime)
                .is_some_and(|(dep_mtime, target_mtime)| dep_mtime > target_mtime)
    })
}

fn preloaded_characters_dependency_sources(lisp_root: &Path) -> Vec<PathBuf> {
    // GNU src/Makefile.in:
    //   international/characters.elc: international/charscript.elc
    //                                international/emoji-zwj.elc
    // `characters.elc' loads these generated helpers while dump-mode is non-nil,
    // so they must be byte-compiled before the final pdump.
    //
    // That pair is exactly `AWK_GENERATED_UNICODE_LISP`, so it is read from the
    // recipe table rather than spelled out again (ledger 206): a third
    // awk-generated preload would otherwise be generated and silently left
    // uncompiled.
    generated_lisp::AWK_GENERATED_UNICODE_LISP
        .iter()
        .map(|recipe| lisp_root.join(recipe.output))
        .filter(|source| source.is_file())
        .filter(|source| !source_has_no_byte_compile_marker(source).unwrap_or(false))
        .collect()
}

fn compile_first_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    compile_first_args_for_sources(native_comp, std::slice::from_ref(&source.to_path_buf()))
}

fn compile_first_args_for_sources(native_comp: bool, sources: &[PathBuf]) -> Vec<OsString> {
    let mut args = vec![OsString::from("--batch")];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
    }
    args.push(OsString::from("-f"));
    args.push(OsString::from("batch-byte-compile"));
    for source in sources {
        args.push(source.as_os_str().to_os_string());
    }
    args
}

fn strip_compile_first_assignment(line: &str) -> Option<&str> {
    strip_makefile_assignment(line, "COMPILE_FIRST")
}

fn emit_compile_first_paths(
    fragment: &str,
    lisp_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    emit_lisp_source_paths(fragment, lisp_root, seen, out)
}

fn strip_makefile_assignment<'a>(line: &'a str, variable: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(variable)?;
    let rest = rest.trim_start();
    rest.strip_prefix("+=")
        .or_else(|| rest.strip_prefix('='))
        .map(str::trim_start)
}

fn emit_lisp_source_paths(
    fragment: &str,
    lisp_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let normalized = fragment.replace('\\', " ");
    for token in normalized.split_whitespace() {
        let Some(stripped) = token
            .strip_prefix("$(lisp)/")
            .or_else(|| token.strip_prefix("./"))
        else {
            continue;
        };
        let mut path = lisp_root.join(stripped);
        if path.extension() == Some(OsStr::new("elc")) {
            path.set_extension("el");
        }
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
}

fn write_ldefs_boot(loaddefs_el: &Path, ldefs_boot: &Path) -> Result<()> {
    let input = fs::read_to_string(loaddefs_el)?;
    let output = inject_no_byte_compile(&input);
    neomacs_atomic_publish::write_atomically(ldefs_boot, output.as_bytes())?;
    Ok(())
}

/// Restore the tracked `lisp/ldefs-boot.el` bytes captured before the
/// generators ran.  Returns whether the file had to be rewritten.
///
/// The restore is deliberately a saved-bytes write rather than
/// `git checkout --`: a remote lane copy can be `.git`-less (or carry the
/// seed's `.git`, whose HEAD is a different tree), and the bytes the build
/// started from ARE the checkout's tracked bytes in a clean tree.
fn restore_tracked_ldefs_boot(original: &[u8], path: &Path) -> Result<bool> {
    if fs::read(path).ok().as_deref() == Some(original) {
        return Ok(false);
    }
    neomacs_atomic_publish::write_atomically(path, original)?;
    Ok(true)
}

const LOADDEFS_END_BOUNDARY: &str = "\n\x0c\n;;; End of scraped data";
// GNU Emacs 31.0.90's `loaddefs-generate` prints the autoload docstring on its
// own line (verified against the system emacs-31.0.90 binary), not the older
// `"\<newline>...` continuation style. neomacs's synced 31.0.90 loaddefs-gen
// matches GNU exactly; the previous expected layout was the pre-31.0.90 format.
const GNU_EBROWSE_DECLARATION_AUTOLOAD: &str = concat!(
    "(autoload 'ebrowse-tags-find-declaration \"ebrowse\"\n",
    "\"Find declaration of member at point.\" t)"
);
const MISPLACED_EBROWSE_DECLARATION_DOCSTRING: &str =
    "Find declaration of member at point.\"\x0c\n;;; End of scraped data";

fn validate_primary_loaddefs(loaddefs_el: &Path) -> Result<()> {
    let contents = fs::read_to_string(loaddefs_el)
        .map_err(|err| format!("read generated {}: {err}", loaddefs_el.display()))?;
    validate_primary_loaddefs_contents(&contents).map_err(|err| -> DynError {
        format!("validate generated {}: {err}", loaddefs_el.display()).into()
    })
}

fn validate_primary_loaddefs_contents(contents: &str) -> Result<()> {
    if contents.contains(MISPLACED_EBROWSE_DECLARATION_DOCSTRING) {
        return Err("generated loaddefs.el moved an ebrowse docstring to the final page".into());
    }

    if !contents.contains(LOADDEFS_END_BOUNDARY) {
        return Err(format!(
            "generated loaddefs.el is missing GNU end boundary {:?}",
            LOADDEFS_END_BOUNDARY
        )
        .into());
    }

    if !contents.contains(GNU_EBROWSE_DECLARATION_AUTOLOAD) {
        return Err(
            "generated loaddefs.el is missing GNU ebrowse autoload docstring layout".into(),
        );
    }

    Ok(())
}

fn inject_no_byte_compile(contents: &str) -> String {
    let needle = ";; Local Variables:";
    if let Some(index) = contents.find(needle) {
        let insert_at = index + needle.len();
        let mut output = String::with_capacity(contents.len() + 24);
        output.push_str(&contents[..insert_at]);
        output.push('\n');
        output.push_str(";; no-byte-compile: t");
        output.push_str(&contents[insert_at..]);
        output
    } else {
        let mut output = contents.to_string();
        if !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(";; Local Variables:\n");
        output.push_str(";; no-byte-compile: t\n");
        output.push_str(";; End:\n");
        output
    }
}

fn print_usage() {
    print!("{}", usage_text());
}

fn usage_text() -> &'static str {
    "\
Usage: cargo xtask [fresh-build] (--release | --profile NAME | --check) [--bin-dir DIR] [--runtime-root DIR] [--dry-run] [--low-memory|--jobs N] [--native-comp|--no-native-comp] [--skip-build] [--no-byte-compile] [--bootstrap-clean|--incremental] [--aot-preload|--no-aot-preload]
       cargo xtask build-info --binary PATH [--runtime-root DIR] [--dry-run]
       cargo xtask check-dependency-coherence
       cargo xtask font-fixtures
       cargo xtask image-fixtures
       cargo xtask font-xwayland-parity
       cargo xtask treesit-grammars [LANGUAGE...]
       cargo xtask render-window-icon --out-dir DIR [--source PATH]
       cargo xtask perf list
       cargo xtask perf run SCENARIO [--editor PATH] [--iterations N] [--frontend batch|tui|gui]
       cargo xtask perf compare SCENARIO --baseline-editor PATH --candidate-editor PATH [--samples N>=3]
       cargo xtask perf profile SCENARIO [--profiler perf] [--editor PATH] [--iterations N]
       cargo xtask gc-stress [--editor PATH] [--probe-dir DIR] [--filter SUBSTR]
                             [--address-limit-kb N] [--list]

gc-stress runs crates/xtask/gc-stress/*.el against the release-fast test runtime with
NEOVM_GC_STRESS=1 (collect at every allocation-bearing safe point) and a
`ulimit -v` cap, and requires exit 0 plus each probe's `;;; expect:` line. It
is the standing detector for the missing-GC-root class: this collector is
precise, so a Lisp value riding Rust control flow is invisible to trace_roots
unless it was rooted deliberately, and such a bug is invisible to an ordinary
green suite (DIVERGENCES.md 161 and 162).

--release (or --profile NAME) is required: it selects both the Cargo profile and
the target/<dir> the runnable runtime is built in.

Build the GNU-shaped Neomacs runtime pipeline:
  1. cargo build --verbose -p neomacs with the selected product capabilities
  2. generate GNU early charset/unidata Lisp sources
  3. regenerate GNU subdirs.el files
  4. neomacs-temacs --temacs=pbootstrap
  5. bootstrap-neomacs byte-compiles the GNU COMPILE_FIRST set into .elc files
  6. bootstrap-neomacs generates GNU Unicode Lisp data
  7. bootstrap-neomacs runs GNU gen-lisp generators for leim and semantic
  8. bootstrap-neomacs generates loaddefs / ldefs-boot
  9. bootstrap-neomacs byte-compiles the GNU src/lisp.mk preloaded Lisp set
 10. neomacs-temacs --temacs=pdump (optional AOT preload production)
 11. neomacs byte-compiles the GNU compile-main Lisp set into .elc files
 12. neomacs exports the Org manuals, then makeinfo and install-info build the
     GNU Info manuals and info/dir (step 12 alone: `build-info`)

Options:
  --bin-dir DIR       Directory containing neomacs and generated role copies
                      (an INPUT: the binaries must already be there, e.g. with
                      --skip-build; it is not a cargo output directory)
  --features LIST     Comma-separated extra cargo features for stage 1, e.g.
                      vm-profile. Combine with --profile so the feature build
                      lands in its own target dir instead of replacing the
                      release binary (whose pdump would then stop matching).
  --runtime-root DIR  Runtime root containing lisp/ and etc/
  --release           Build with the shipping release profile (target/release;
                      equivalent to --profile release)
  --profile NAME      Build with Cargo profile NAME (outputs to target/<dir>).
                      Known profiles:
                        release               Shipping fat-LTO build: codegen-units=1,
                                              opt-level=3, non-incremental, no debug info
                                              (target/release)
                        release-fast          Fast optimized development/test runtime:
                                              no fat LTO, codegen-units=16, incremental,
                                              no debug info (target/release-fast)
                        profiling             Release-identical measurement codegen with
                                              function symbols (strip=none, debug=false;
                                              target/profiling). Source-line debug builds
                                              are separate diagnostic arms, not A/B gates.
                        release-pgo           Two-pass PGO shipping build
                                              (target/release-pgo; needs llvm-tools).
                                              Generation uses release-pgo in a run-owned
                                              target directory, then training and merge.
                        release-pgo-profiling PGO measurement build in its own directory
                                              (target/release-pgo-profiling), with shipping
                                              codegen and default debug=false, strip=none.
                        dev                   Debug build (target/debug; workspace crates
                                              at opt-level=2, deps at opt-level=3).
                                              Byte-compiling the Lisp tree is slower;
                                              --no-byte-compile reuses existing .elc.
                      Custom optimized Cargo.toml profiles are also accepted.
                      `debug` and `test` are rejected (use `dev`).
  --dry-run           Print planned commands without running them. No editor
                      is asked for emacs-version, so the Info stage leaves
                      emacsver.texi unchecked and reports how many manuals
                      include it.
  --check             Read-only staleness query (GNU make -q): report which
                      bytecode, generated Lisp, subdirs.el files, and
                      bootstrap-sensitive inputs a build would rebuild, and
                      build nothing. Defaults to the release profile's stamp
                      when no --release/--profile is given. Exit 0 = up to date,
                      1 = work needed (including when bootstrap-sensitive
                      inputs drifted since the last stamp or the stamp is
                      missing). Covers COMPILE_FIRST, preloaded, MAIN_FIRST
                      and compile-main (with its dependency closure),
                      subdirs.el, the leim, semantic grammar and custom/finder
                      generated sources, and the bootstrap-input fingerprint.
                      loaddefs is always scanned by its generator (which writes
                      only when the content changed) and is not evaluated
                      statically. The Info manuals are not evaluated.
  --low-memory        Bound every Cargo compile to one job; slower, but avoids
                      the release-link OOM reported on 8 GiB WSL/Nix machines
  --jobs N            Bound every Cargo compile to positive job count N
  --native-comp       Include native-comp-only COMPILE_FIRST entries
  --no-native-comp    Exclude native-comp-only COMPILE_FIRST entries
  --skip-build        Skip the initial cargo build -p neomacs stage
  --no-byte-compile   Skip byte-compilation steps (5, 9, 11); keep existing .elc
  --bootstrap-clean   GNU bootstrap-like build: remove every .elc and all
                      generated Lisp sources, then regenerate them, and compile
                      every Info manual again (GNU bootstrap-clean removes
                      both); the previous Info set stays until the new one is
                      complete. By default, fresh-build is incremental when
                      bootstrap-sensitive inputs match the last stamp and
                      auto-escalates to --bootstrap-clean when those inputs
                      drifted or the stamp is missing; an escalated build
                      compiles every Info manual again too. With
                      --no-byte-compile the Lisp bytecode is kept, and an
                      explicit --bootstrap-clean still compiles every Info
                      manual again. The default is incremental: keep existing
                      outputs and rebuild only what each stage's staleness
                      predicate selects (GNU plain make). An Info manual is
                      compiled again when one of its prerequisites changed or a
                      file published for it is missing or was altered, and
                      every manual is when the record of what the published set
                      was built from is missing or invalid.
  --incremental       Explicitly opt out of auto-escalation (warn if
                      bootstrap-sensitive inputs drifted, but keep existing
                      outputs). Cannot be combined with --bootstrap-clean or
                      --no-byte-compile.
  --no-aot-preload    Disable optional AOT preload production (the default).
  --aot-preload       Opt into preload production:
                      sets NEOVM_AOT_PRELOAD=1 on step (10), emits
                      libneomacs-preload.so + manifest beside the pdump, then
                      verifies both files. Runtime use remains opt-in with
                      NEOVM_AOT=1. Explicit --aot-preload --dry-run executes the
                      dump for real to list candidates + dedup stats without
                      linking/writing a preload; ordinary --dry-run only prints.

Environment:
  NEOMACS_NATIVE_COMP=yes
      Include the native-comp-only COMPILE_FIRST entries from lisp/Makefile.in.
"
}

#[cfg(test)]
mod tests;
