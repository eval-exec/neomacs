//! Content fingerprint and domain-scoped invalidation of bootstrap-sensitive
//! inputs for `cargo xtask fresh-build`.
//!
//! Incremental builds track `.el` / `.elc` and GNU Make-style generated Lisp
//! prerequisites accurately for leaf Lisp edits, but changes to generator
//! recipes (`crates/xtask/src`, `crates/neovm-core/build_support`), the
//! portable dumper (`pdump`), `*generated*.rs` tables, preloaded Lisp, or
//! generator reference inputs (`leim/`, `admin/grammars/`, `admin/unidata/`,
//! `admin/charsets/`, `lisp/cus-dep.el`, `lisp/finder.el`, `lisp/Makefile.in`,
//! `lisp/loadup.el`, `lisp/emacs-lisp/**`) can invalidate generated artifacts
//! without advancing downstream mtimes (e.g. after `git checkout` or `rsync -a`).
//!
//! Rather than escalating every input drift to a monolithic bootstrap clean of
//! every generated tree, this module classifies every watched input into a
//! strongly typed [`BootstrapInputClass`] and computes the exact minimal
//! [`DriftScope`] (set of [`InvalidationDomain`]s plus any specific preloaded
//! library sources whose bytecode must be refreshed).  That mirrors GNU Emacs's
//! own `Makefile.in` domain boundaries (`admin/unidata/Makefile.in`,
//! `leim/Makefile.in`, `admin/grammars/Makefile.in`, `lisp/Makefile.in`) while
//! keeping content-hash soundness and the `v2` fresh-build stamp format intact.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use neomacs_test_env::fresh_build_stamp::{self, BootstrapInputsFingerprint};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use strum::{EnumCount, IntoEnumIterator};

use crate::Result;
use crate::fresh_build::compile::makefile_parse::{
    parse_compile_first_sources, parse_preloaded_lisp_sources,
};
use crate::fresh_build::generators::charsets::charset_lisp_roots;
use crate::fresh_build::generators::generated_lisp;
use crate::fresh_build::generators::semantic_grammars::SEMANTIC_GRAMMAR_TARGETS;
use crate::fresh_build::options::{FreshBuildOptions, PipelinePaths};

/// Maximum number of drifted paths formatted inline in a single reason line.
const MAX_INLINE_PATHS: usize = 8;

/// Direct bootstrap/generator control files under `lisp/` outside
/// `lisp/emacs-lisp/`, classified explicitly by the domain they govern.
const BOOTSTRAP_CONTROL_LISP_FILES: &[(&str, BootstrapInputClass)] = &[
    (
        "Makefile.in",
        BootstrapInputClass::LispCompilerAndCoreMacros,
    ),
    ("loadup.el", BootstrapInputClass::LispCompilerAndCoreMacros),
    ("cus-dep.el", BootstrapInputClass::CustomFinder),
    ("finder.el", BootstrapInputClass::CustomFinder),
    ("international/titdic-cnv.el", BootstrapInputClass::Leim),
    ("international/quail.el", BootstrapInputClass::Leim),
    ("international/emoji.el", BootstrapInputClass::Unidata),
    (
        "cedet/semantic/grammar.el",
        BootstrapInputClass::SemanticGrammars,
    ),
    (
        "cedet/semantic/grm-wy-boot.el",
        BootstrapInputClass::SemanticGrammars,
    ),
];

/// Preloaded core Lisp files outside `lisp/emacs-lisp/` that are always
/// treated as core macro/compiler infrastructure even in synthetic fixtures.
const CORE_PRELOADED_MACRO_FILES: &[&str] = &["subr.el", "custom.el"];

/// Sibling Cargo profile directories searched when a profile's own fresh-build
/// stamp is missing, so switching between `--profile dev` and
/// `--profile release-fast` on an already-built `lisp/` tree reuses the
/// verified `lisp_manifest_sha256` baseline instead of nuking the shared tree.
const SIBLING_PROFILE_DIRS: &[&str] = &["debug", "release-fast", "release"];

/// Independent generated-artifact domains in the `fresh-build` pipeline.
#[repr(u8)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    strum::EnumIter,
    strum::Display,
    strum::EnumCount,
)]
pub(crate) enum InvalidationDomain {
    /// `lisp/international/{uni-*.el, charprop.el, emoji-labels.el,
    /// uni-scripts.el, uni-confusable.el, idna-mapping.el, charscript.el,
    /// emoji-zwj.el}` and `admin/unidata/{unidata.txt, unidata-gen.elc}`.
    #[strum(to_string = "unidata")]
    Unidata = 0,
    /// `lisp/international/{cp51932.el, eucjp-ms.el, ...}` (AWK charset tables).
    #[strum(to_string = "charsets")]
    Charsets = 1,
    /// `lisp/leim/{quail/*.el, ja-dic/*.el, leim-list.el}`.
    #[strum(to_string = "leim")]
    Leim = 2,
    /// `lisp/cedet/semantic/*-{by,wy}.el`.
    #[strum(to_string = "semantic-grammars")]
    SemanticGrammars = 3,
    /// `lisp/cus-load.el` and `lisp/finder-inf.el`.
    #[strum(to_string = "custom-finder")]
    CustomFinder = 4,
    /// All compiled `*.elc` bytecode plus `loaddefs.el`, `theme-loaddefs.el`,
    /// and `ldefs-boot.el`.
    #[strum(to_string = "bytecode")]
    Bytecode = 5,
    /// `info/*.info` and `info/dir`.
    #[strum(to_string = "info-manuals")]
    InfoManuals = 6,
}

const _: () = assert!(InvalidationDomain::COUNT <= 8);

impl InvalidationDomain {
    const fn bit(self) -> u8 {
        1u8 << (self as u8)
    }
}

/// Compact, `Copy` strongly-typed bitset of [`InvalidationDomain`]s.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub(crate) struct InvalidationSet(u8);

impl InvalidationSet {
    pub(crate) const EMPTY: Self = Self(0);
    pub(crate) const ALL: Self = Self((1u8 << (InvalidationDomain::COUNT as u8)) - 1);

    pub(crate) const fn singleton(domain: InvalidationDomain) -> Self {
        Self(domain.bit())
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn is_all(self) -> bool {
        self.0 == Self::ALL.0
    }

    pub(crate) const fn contains(self, domain: InvalidationDomain) -> bool {
        (self.0 & domain.bit()) != 0
    }

    pub(crate) const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub(crate) fn iter(self) -> impl Iterator<Item = InvalidationDomain> {
        InvalidationDomain::iter().filter(move |domain| self.contains(*domain))
    }
}

impl fmt::Display for InvalidationSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_all() {
            return f.write_str("all domains");
        }
        let mut first = true;
        for domain in self.iter() {
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            write!(f, "{domain}")?;
        }
        Ok(())
    }
}

/// Causal category of a watched bootstrap-sensitive input file.
#[repr(u8)]
#[derive(
    Clone,
    Copy,
    Debug,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Hash,
    strum::EnumIter,
    strum::Display,
    strum::EnumCount,
)]
pub(crate) enum BootstrapInputClass {
    /// `admin/unidata/**`, `lisp/international/emoji.el`, AWK Unicode inputs.
    Unidata = 0,
    /// `admin/charsets/**`, AWK charset inputs.
    Charsets = 1,
    /// `leim/**`, `lisp/international/{titdic-cnv,quail}.el`.
    Leim = 2,
    /// `admin/grammars/**`, `lisp/cedet/semantic/{grammar,grm-wy-boot}.el`,
    /// and grammar driver files from `SEMANTIC_GRAMMAR_TARGETS`.
    SemanticGrammars = 3,
    /// `lisp/cus-dep.el` and `lisp/finder.el`.
    CustomFinder = 4,
    /// `lisp/emacs-lisp/**`, `COMPILE_FIRST`, `lisp/Makefile.in`,
    /// `lisp/loadup.el`, `lisp/subr.el`, `lisp/custom.el`, and any preloaded
    /// Lisp file containing compile-time macro/inline definitions.
    LispCompilerAndCoreMacros = 5,
    /// Preloaded Lisp library loaded by `lisp/loadup.el` that defines no
    /// compile-time macros or inline expanders (e.g. `lisp/term/neo-preload.el`).
    /// Editing it only requires forcing byte-compilation of that specific file
    /// (plus its `compile-main` dependents) and re-dumping `neomacs.pdump`.
    PreloadedLispLibrary = 6,
    /// Portable dumper, AOT preload, and `*generated*.rs` runtime tables.
    RuntimePdumpAndSubrs = 7,
    /// `crates/xtask/**`, `crates/neovm-core/build_support/**`, `build.rs`.
    XtaskPipeline = 8,
}

const _: () = assert!(BootstrapInputClass::COUNT <= 16);

impl BootstrapInputClass {
    const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }

    /// Exact build impact of modifying or removing a file in this class.
    pub(crate) const fn impact(self) -> InputImpact {
        match self {
            Self::Unidata => {
                InputImpact::Domains(InvalidationSet::singleton(InvalidationDomain::Unidata))
            }
            Self::Charsets => {
                InputImpact::Domains(InvalidationSet::singleton(InvalidationDomain::Charsets))
            }
            Self::Leim => {
                InputImpact::Domains(InvalidationSet::singleton(InvalidationDomain::Leim))
            }
            Self::SemanticGrammars => InputImpact::Domains(InvalidationSet::singleton(
                InvalidationDomain::SemanticGrammars,
            )),
            Self::CustomFinder => {
                InputImpact::Domains(InvalidationSet::singleton(InvalidationDomain::CustomFinder))
            }
            Self::LispCompilerAndCoreMacros | Self::RuntimePdumpAndSubrs => {
                InputImpact::Domains(InvalidationSet::singleton(InvalidationDomain::Bytecode))
            }
            Self::XtaskPipeline => InputImpact::Domains(InvalidationSet::ALL),
            Self::PreloadedLispLibrary => InputImpact::PreloadedSourceOnly,
        }
    }
}

/// Bitset of [`BootstrapInputClass`]es attached to one watched path so a file
/// matched by multiple collectors preserves the union of all its impacts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct InputClassSet(u16);

impl InputClassSet {
    fn insert(&mut self, class: BootstrapInputClass) {
        self.0 |= class.bit();
    }

    fn iter(self) -> impl Iterator<Item = BootstrapInputClass> {
        BootstrapInputClass::iter().filter(move |class| (self.0 & class.bit()) != 0)
    }
}

/// How a single drifted input invalidates downstream pipeline work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputImpact {
    /// Invalidate one or more whole generated-artifact domains.
    Domains(InvalidationSet),
    /// Force-recompile only this specific preloaded `.el` file (plus downstream
    /// `compile-main` dependents and the always-run final `pdump`).
    PreloadedSourceOnly,
}

/// Resolved invalidation scope computed from drifted bootstrap-sensitive inputs.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DriftScope {
    pub(crate) domains: InvalidationSet,
    /// Repo-relative paths (e.g. `"lisp/term/neo-preload.el"`) whose `.elc`
    /// must be force-recompiled even when mtimes did not advance.
    pub(crate) forced_preloaded: BTreeSet<String>,
}

impl DriftScope {
    pub(crate) fn empty() -> Self {
        Self::default()
    }

    pub(crate) fn all() -> Self {
        Self {
            domains: InvalidationSet::ALL,
            forced_preloaded: BTreeSet::new(),
        }
    }

    pub(crate) fn is_full_bootstrap(&self) -> bool {
        self.domains.is_all()
    }

    fn record_path(&mut self, relpath: &str, classes: InputClassSet) {
        for class in classes.iter() {
            match class.impact() {
                InputImpact::Domains(set) => {
                    self.domains = self.domains.union(set);
                }
                InputImpact::PreloadedSourceOnly => {
                    self.forced_preloaded.insert(relpath.to_string());
                }
            }
        }
        // If full Bytecode invalidation is already active, every preloaded .elc
        // is already being deleted and recompiled; avoid redundant listing.
        if self.domains.contains(InvalidationDomain::Bytecode) {
            self.forced_preloaded.clear();
        }
    }

    pub(crate) fn format_label(&self) -> String {
        if self.domains.is_all() {
            return "all domains".to_string();
        }
        let mut parts = Vec::new();
        if !self.domains.is_empty() {
            parts.push(self.domains.to_string());
        }
        if !self.forced_preloaded.is_empty() {
            let files: Vec<String> = self.forced_preloaded.iter().cloned().collect();
            parts.push(format!("preloaded: {}", format_inline_paths(&files)));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join("; ")
        }
    }
}

/// Outcome of comparing the current bootstrap-sensitive input set against the
/// fresh-build stamp beside the target binary (or a verified sibling profile
/// stamp when the current profile has no stamp yet).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BootstrapInputDrift {
    /// Existing stamp matches every bootstrap-sensitive input byte-for-byte.
    Clean,
    /// No fresh-build stamp exists beside the target binary (and no sibling
    /// profile stamp matched the current `lisp/` manifest).
    StampMissing { stamp_path: PathBuf },
    /// The stamp exists, but could not be read or parsed.
    StampUnreadable { stamp_path: PathBuf, reason: String },
    /// One or more bootstrap-sensitive input paths were added, modified, or
    /// removed since the last stamp.
    InputsChanged {
        changed_paths: Vec<String>,
        scope: DriftScope,
    },
}

impl BootstrapInputDrift {
    /// Whether any bootstrap-sensitive input drifted or attestation is missing.
    pub(crate) fn needs_bootstrap(&self) -> bool {
        !matches!(self, Self::Clean)
    }

    /// The exact invalidation scope implied by this drift.
    pub(crate) fn scope(&self) -> DriftScope {
        match self {
            Self::Clean => DriftScope::empty(),
            Self::StampMissing { .. } | Self::StampUnreadable { .. } => DriftScope::all(),
            Self::InputsChanged { scope, .. } => scope.clone(),
        }
    }

    /// Changed relative paths, when drift came from modified/added/removed
    /// bootstrap-sensitive inputs.
    pub(crate) fn changed_paths(&self) -> &[String] {
        match self {
            Self::InputsChanged { changed_paths, .. } => changed_paths,
            Self::Clean | Self::StampMissing { .. } | Self::StampUnreadable { .. } => &[],
        }
    }

    /// Explicit human-readable reason printed when a default run invalidates
    /// one or more domains or preloaded files.
    pub(crate) fn escalation_reason(&self, repo_root: &Path) -> Option<String> {
        match self {
            Self::Clean => None,
            Self::StampMissing { stamp_path } => Some(format!(
                "auto-escalated to bootstrap-clean: fresh-build stamp missing ({})",
                display_relative(repo_root, stamp_path)
            )),
            Self::StampUnreadable { stamp_path, reason } => Some(format!(
                "auto-escalated to bootstrap-clean: fresh-build stamp unreadable ({}: {reason})",
                display_relative(repo_root, stamp_path)
            )),
            Self::InputsChanged {
                changed_paths,
                scope,
            } => {
                if scope.is_full_bootstrap() {
                    Some(format!(
                        "auto-escalated to bootstrap-clean: {} changed since last stamp",
                        format_inline_paths(changed_paths)
                    ))
                } else {
                    Some(format!(
                        "auto-invalidated [{}]: {} changed since last stamp",
                        scope.format_label(),
                        format_inline_paths(changed_paths)
                    ))
                }
            }
        }
    }

    /// Short description used in `--incremental` opt-out warnings and `--check`
    /// output.
    pub(crate) fn drift_summary(&self, repo_root: &Path) -> Option<String> {
        match self {
            Self::Clean => None,
            Self::StampMissing { stamp_path } => Some(format!(
                "fresh-build stamp missing ({})",
                display_relative(repo_root, stamp_path)
            )),
            Self::StampUnreadable { stamp_path, reason } => Some(format!(
                "fresh-build stamp unreadable ({}: {reason})",
                display_relative(repo_root, stamp_path)
            )),
            Self::InputsChanged {
                changed_paths,
                scope,
            } => Some(format!(
                "inputs drifted [{}] ({} changed since last stamp)",
                scope.format_label(),
                format_inline_paths(changed_paths)
            )),
        }
    }
}

/// Complete audit of the current bootstrap-sensitive inputs against any
/// previous stamp on disk.
#[derive(Clone, Debug)]
pub(crate) struct BootstrapInputAudit {
    pub(crate) current: BootstrapInputsFingerprint,
    pub(crate) previous: Option<BootstrapInputsFingerprint>,
    pub(crate) drift: BootstrapInputDrift,
}

/// Hash the current bootstrap-sensitive input set and compare it against the
/// existing stamp beside `paths.final_bin` (or a verified sibling profile stamp
/// when switching profiles on an already-built `lisp/` tree).
pub(crate) fn audit(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<BootstrapInputAudit> {
    let (current, classes) = compute_fingerprint_and_classes(options, paths)?;
    let stamp_path = fresh_build_stamp::stamp_path(&paths.final_bin);
    match fresh_build_stamp::read_stamp(&paths.final_bin) {
        Ok(None) => {
            if let Some(sibling) = try_read_verified_sibling_stamp(paths)? {
                let previous = sibling.bootstrap_inputs;
                let drift = compare_fingerprints(&current, &previous, &classes);
                return Ok(BootstrapInputAudit {
                    current,
                    previous: Some(previous),
                    drift,
                });
            }
            Ok(BootstrapInputAudit {
                current,
                previous: None,
                drift: BootstrapInputDrift::StampMissing { stamp_path },
            })
        }
        Err(reason) => Ok(BootstrapInputAudit {
            current,
            previous: None,
            drift: BootstrapInputDrift::StampUnreadable { stamp_path, reason },
        }),
        Ok(Some(stamp)) => {
            let previous = stamp.bootstrap_inputs;
            let drift = compare_fingerprints(&current, &previous, &classes);
            Ok(BootstrapInputAudit {
                current,
                previous: Some(previous),
                drift,
            })
        }
    }
}

/// Compute the deterministic content fingerprint of every bootstrap-sensitive
/// input currently on disk.
#[cfg(test)]
pub(crate) fn compute_fingerprint(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<BootstrapInputsFingerprint> {
    Ok(compute_fingerprint_and_classes(options, paths)?.0)
}

fn compare_fingerprints(
    current: &BootstrapInputsFingerprint,
    previous: &BootstrapInputsFingerprint,
    classes: &BTreeMap<String, InputClassSet>,
) -> BootstrapInputDrift {
    if current.sha256 == previous.sha256 && current.entries == previous.entries {
        return BootstrapInputDrift::Clean;
    }
    let changed_paths = current.changed_paths_since(previous);
    let mut scope = DriftScope::empty();
    for path in &changed_paths {
        let path_classes = classes
            .get(path)
            .copied()
            .unwrap_or_else(|| classify_removed_path(path));
        scope.record_path(path, path_classes);
    }
    BootstrapInputDrift::InputsChanged {
        changed_paths,
        scope,
    }
}

/// If `paths.final_bin`'s own stamp is missing, look for a sibling profile's
/// `neomacs.fresh-build-stamp` (e.g. `target/release-fast/` when running
/// `--profile dev`) whose `lisp_manifest_sha256` matches the current `lisp/`
/// tree byte-for-byte.  Because `lisp/` is shared across profiles, a verified
/// manifest match proves the sibling stamp's `bootstrap_inputs` accurately
/// describes the artifacts already on disk.
fn try_read_verified_sibling_stamp(
    paths: &PipelinePaths,
) -> Result<Option<fresh_build_stamp::Stamp>> {
    let Some(bin_name) = paths.final_bin.file_name() else {
        return Ok(None);
    };
    let Some(profile_dir) = paths.final_bin.parent() else {
        return Ok(None);
    };
    let Some(current_profile_name) = profile_dir.file_name().and_then(|n| n.to_str()) else {
        return Ok(None);
    };
    if !SIBLING_PROFILE_DIRS.contains(&current_profile_name) {
        return Ok(None);
    }
    let Some(target_dir) = profile_dir.parent() else {
        return Ok(None);
    };

    let mut candidates = Vec::new();
    for sibling_name in SIBLING_PROFILE_DIRS {
        if *sibling_name == current_profile_name {
            continue;
        }
        let sibling_bin = target_dir.join(sibling_name).join(bin_name);
        if let Ok(Some(stamp)) = fresh_build_stamp::read_stamp(&sibling_bin) {
            candidates.push(stamp);
        }
    }
    if candidates.is_empty() {
        return Ok(None);
    }

    let (current_lisp_sha, _) = fresh_build_stamp::lisp_manifest(&paths.lisp_root)
        .map_err(|err| format!("hash lisp manifest {}: {err}", paths.lisp_root.display()))?;
    Ok(candidates
        .into_iter()
        .find(|stamp| stamp.lisp_manifest_sha256 == current_lisp_sha))
}

#[derive(Clone, Debug)]
struct CollectedInput {
    path: PathBuf,
    classes: InputClassSet,
    /// When true, classify the file's bytes on the fly during hashing to
    /// distinguish macro/inline-defining preloaded files from pure library
    /// preloaded files without double-reading disk.
    inspect_preloaded_macros: bool,
}

fn compute_fingerprint_and_classes(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<(BootstrapInputsFingerprint, BTreeMap<String, InputClassSet>)> {
    let inputs = collect_bootstrap_input_paths(options, paths)?;
    let hashed: std::io::Result<Vec<(String, String, InputClassSet)>> = inputs
        .into_par_iter()
        .map(|(rel, item)| {
            let mut classes = item.classes;
            let digest = if item.inspect_preloaded_macros {
                let bytes = fs::read(&item.path)?;
                let class = if contains_compile_time_expander_definition(&bytes) {
                    BootstrapInputClass::LispCompilerAndCoreMacros
                } else {
                    BootstrapInputClass::PreloadedLispLibrary
                };
                classes.insert(class);
                sha256_hex(&bytes)
            } else {
                fresh_build_stamp::sha256_file(&item.path)?
            };
            Ok((rel, digest, classes))
        })
        .collect();
    let mut entries = BTreeMap::new();
    let mut classes = BTreeMap::new();
    for (rel, digest, class_set) in hashed? {
        entries.insert(rel.clone(), digest);
        classes.insert(rel, class_set);
    }
    Ok((BootstrapInputsFingerprint::from_entries(entries), classes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Detect top-level or indented compile-time macro/inline definers in a
/// preloaded Lisp source file so changes to macro-providing preloaded files
/// conservatively invalidate `Bytecode`, while pure function/variable preloaded
/// files (e.g. `lisp/term/neo-preload.el`) stay `PreloadedSourceOnly`.
fn contains_compile_time_expander_definition(bytes: &[u8]) -> bool {
    const EXPANDER_DEFINERS: &[&[u8]] = &[
        b"(defmacro",
        b"(defsubst",
        b"(cl-defmacro",
        b"(cl-defsubst",
        b"(define-inline",
        b"(define-compiler-macro",
        b"(gv-define-setter",
        b"(gv-define-simple-setter",
        b"(gv-define-expander",
        b"(pcase-defmacro",
        b"(def-edebug-spec",
    ];
    for line in bytes.split(|&b| b == b'\n') {
        let trimmed = trim_ascii_start(line);
        if !trimmed.starts_with(b"(") {
            continue;
        }
        for definer in EXPANDER_DEFINERS {
            if let Some(rest) = trimmed.strip_prefix(*definer)
                && matches!(rest.first(), None | Some(b' ' | b'\t' | b'\r'))
            {
                return true;
            }
        }
    }
    false
}

fn trim_ascii_start(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Fallback classification for a path present in the previous stamp but
/// deleted from the current tree.
fn classify_removed_path(rel: &str) -> InputClassSet {
    let mut set = InputClassSet::default();
    if rel.starts_with("crates/xtask/")
        || rel.starts_with("crates/neovm-core/build_support/")
        || rel == "crates/neovm-core/build.rs"
    {
        set.insert(BootstrapInputClass::XtaskPipeline);
    } else if rel.starts_with("admin/unidata/") || rel == "lisp/international/emoji.el" {
        set.insert(BootstrapInputClass::Unidata);
    } else if rel.starts_with("admin/charsets/") || rel.starts_with("etc/charsets/") {
        set.insert(BootstrapInputClass::Charsets);
    } else if rel.starts_with("leim/")
        || rel == "lisp/international/titdic-cnv.el"
        || rel == "lisp/international/quail.el"
    {
        set.insert(BootstrapInputClass::Leim);
    } else if rel.starts_with("admin/grammars/")
        || rel.starts_with("lisp/cedet/semantic/")
        || SEMANTIC_GRAMMAR_TARGETS
            .iter()
            .any(|target| rel == format!("lisp/{}", target.grammar_rel))
    {
        set.insert(BootstrapInputClass::SemanticGrammars);
    } else if rel == "lisp/cus-dep.el" || rel == "lisp/finder.el" {
        set.insert(BootstrapInputClass::CustomFinder);
    } else if rel.starts_with("crates/") {
        set.insert(BootstrapInputClass::RuntimePdumpAndSubrs);
    } else {
        set.insert(BootstrapInputClass::LispCompilerAndCoreMacros);
    }
    set
}

fn collect_bootstrap_input_paths(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<Vec<(String, CollectedInput)>> {
    let mut files: BTreeMap<String, CollectedInput> = BTreeMap::new();
    let repo_root = &options.repo_root;

    // (a) xtask generator / pipeline sources (including compile-deps.el
    // embedded via include_str! and Cargo.toml), shared build_support recipes
    // #[path]-included by xtask and neovm-core/build.rs, and
    // neovm-core/build.rs itself (which drives generated_lisp during cargo
    // build).
    collect_rs_tree(
        &repo_root.join("crates/xtask/src"),
        "crates/xtask/src",
        BootstrapInputClass::XtaskPipeline,
        &mut files,
    )?;
    for rel in ["crates/xtask/compile-deps.el", "crates/xtask/Cargo.toml"] {
        insert_file_if_present(
            &repo_root.join(rel),
            rel,
            BootstrapInputClass::XtaskPipeline,
            &mut files,
        )?;
    }
    collect_rs_tree(
        &repo_root.join("crates/neovm-core/build_support"),
        "crates/neovm-core/build_support",
        BootstrapInputClass::XtaskPipeline,
        &mut files,
    )?;
    insert_file_if_present(
        &repo_root.join("crates/neovm-core/build.rs"),
        "crates/neovm-core/build.rs",
        BootstrapInputClass::XtaskPipeline,
        &mut files,
    )?;

    // (b) Portable dumper / pdump image and outer dump-path Rust sources.
    collect_rs_tree(
        &repo_root.join("crates/neovm-eval/src/emacs_core/runtime/pdump"),
        "crates/neovm-eval/src/emacs_core/runtime/pdump",
        BootstrapInputClass::RuntimePdumpAndSubrs,
        &mut files,
    )?;
    collect_rs_tree(
        &repo_root.join("crates/neovm-core/src/emacs_core/runtime/pdump"),
        "crates/neovm-core/src/emacs_core/runtime/pdump",
        BootstrapInputClass::RuntimePdumpAndSubrs,
        &mut files,
    )?;
    for rel in [
        "crates/neovm-eval/src/emacs_core/runtime/eval/pdump_reconstruct.rs",
        "crates/neovm-value/src/tagged/pdump_image.rs",
        "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
        "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
    ] {
        insert_file_if_present(
            &repo_root.join(rel),
            rel,
            BootstrapInputClass::RuntimePdumpAndSubrs,
            &mut files,
        )?;
    }

    // (c) Any `*generated*.rs` inputs under `crates/`.
    collect_generated_rs_under_crates(
        &repo_root.join("crates"),
        BootstrapInputClass::RuntimePdumpAndSubrs,
        &mut files,
    )?;

    // (d) Generator reference inputs, each tagged with its exact domain.
    collect_reference_tree(
        &paths.leim_root,
        "leim",
        &["small-ja-dic-option"],
        BootstrapInputClass::Leim,
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_grammars_root,
        "admin/grammars",
        &[],
        BootstrapInputClass::SemanticGrammars,
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_unidata_root,
        "admin/unidata",
        &["unidata.txt"],
        BootstrapInputClass::Unidata,
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_charsets_root,
        "admin/charsets",
        &["jisx2131-filter"],
        BootstrapInputClass::Charsets,
        &mut files,
    )?;

    let roots = charset_lisp_roots(paths);
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        for dep in recipe.dependencies(&roots) {
            if let Some(rel) = relative_to_runtime_or_repo(&dep, options, paths) {
                insert_file_if_present(&dep, &rel, BootstrapInputClass::Charsets, &mut files)?;
            }
        }
    }
    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        for dep in recipe.dependencies(&roots) {
            if let Some(rel) = relative_to_runtime_or_repo(&dep, options, paths) {
                insert_file_if_present(&dep, &rel, BootstrapInputClass::Unidata, &mut files)?;
            }
        }
    }

    // Watch the entire `lisp/emacs-lisp/` compiler + macro infrastructure as
    // `LispCompilerAndCoreMacros` (excluding generated `*-loaddefs.el`,
    // `subdirs.el`, and `*.elc` so fresh-build cannot drift against itself).
    collect_emacs_lisp_compiler_tree(&paths.lisp_root.join("emacs-lisp"), &mut files)?;

    // Direct bootstrap/generator control Lisp files outside `lisp/emacs-lisp/`.
    for &(rel, class) in BOOTSTRAP_CONTROL_LISP_FILES {
        let key = format!("lisp/{rel}");
        insert_file_if_present(&paths.lisp_root.join(rel), &key, class, &mut files)?;
    }
    // Derive semantic grammar generator Lisp drivers from SEMANTIC_GRAMMAR_TARGETS.
    for target in SEMANTIC_GRAMMAR_TARGETS {
        let key = format!("lisp/{}", target.grammar_rel);
        insert_file_if_present(
            &paths.lisp_root.join(target.grammar_rel),
            &key,
            BootstrapInputClass::SemanticGrammars,
            &mut files,
        )?;
    }
    // Derive COMPILE_FIRST byte-compiler sources directly from lisp/Makefile.in.
    if paths.makefile_in.is_file() {
        for source in
            parse_compile_first_sources(&paths.makefile_in, &paths.lisp_root, options.native_comp)?
        {
            if let Ok(rel) = source.strip_prefix(&paths.lisp_root) {
                let key = format!("lisp/{}", render_relative(rel));
                insert_file_if_present(
                    &source,
                    &key,
                    BootstrapInputClass::LispCompilerAndCoreMacros,
                    &mut files,
                )?;
            }
        }
    }
    // Derive tracked column-0 `(load "...")` preloaded core Lisp files directly
    // from `lisp/loadup.el`, excluding generated outputs so fresh-build never
    // drifts against itself.  Core macro providers (`subr.el`, `custom.el`,
    // `lisp/emacs-lisp/**`, or any preloaded file containing compile-time
    // macro/inline definers) invalidate `Bytecode`; pure library preloaded
    // files (such as `lisp/term/neo-preload.el`) stay `PreloadedSourceOnly`.
    let loadup = paths.lisp_root.join("loadup.el");
    if loadup.is_file() {
        let generated_preloaded = generated_preloaded_lisp_relpaths();
        for source in parse_preloaded_lisp_sources(&loadup, &paths.lisp_root)? {
            if let Ok(rel) = source.strip_prefix(&paths.lisp_root) {
                let rel_str = render_relative(rel);
                if generated_preloaded.contains(rel_str.as_str()) {
                    continue;
                }
                let key = format!("lisp/{rel_str}");
                if CORE_PRELOADED_MACRO_FILES.contains(&rel_str.as_str()) {
                    insert_file_if_present(
                        &source,
                        &key,
                        BootstrapInputClass::LispCompilerAndCoreMacros,
                        &mut files,
                    )?;
                } else {
                    insert_preloaded_candidate_if_present(&source, &key, &mut files)?;
                }
            }
        }
    }

    Ok(files.into_iter().collect())
}

/// Walk `lisp/emacs-lisp/` (compiler and macro infrastructure), collecting
/// tracked `.el` sources while skipping generated `*-loaddefs.el`, `subdirs.el`,
/// and compiled `*.elc` files.
fn collect_emacs_lisp_compiler_tree(
    emacs_lisp_root: &Path,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    walk_tree(
        emacs_lisp_root,
        "lisp/emacs-lisp",
        BootstrapInputClass::LispCompilerAndCoreMacros,
        &|name, _| name.ends_with(".el") && !name.ends_with("-loaddefs.el") && name != "subdirs.el",
        out,
    )
}

/// Generated Lisp files that `lisp/loadup.el` loads at dump time; excluded from
/// the preloaded input set so regenerating them cannot trigger self-drift.
fn generated_preloaded_lisp_relpaths() -> BTreeSet<&'static str> {
    let mut generated =
        BTreeSet::from(["loaddefs.el", "ldefs-boot.el", "international/charprop.el"]);
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        generated.insert(recipe.output);
    }
    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        generated.insert(recipe.output);
    }
    generated
}

fn insert_file_if_present(
    full: &Path,
    key: &str,
    class: BootstrapInputClass,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    match fs::symlink_metadata(full) {
        Ok(meta) if meta.file_type().is_file() => {
            let entry = out
                .entry(key.to_string())
                .or_insert_with(|| CollectedInput {
                    path: full.to_path_buf(),
                    classes: InputClassSet::default(),
                    inspect_preloaded_macros: false,
                });
            entry.classes.insert(class);
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("stat {}: {err}", full.display()).into()),
    }
}

fn insert_preloaded_candidate_if_present(
    full: &Path,
    key: &str,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    match fs::symlink_metadata(full) {
        Ok(meta) if meta.file_type().is_file() => {
            let entry = out
                .entry(key.to_string())
                .or_insert_with(|| CollectedInput {
                    path: full.to_path_buf(),
                    classes: InputClassSet::default(),
                    inspect_preloaded_macros: true,
                });
            if entry.classes.0 == 0 {
                entry.inspect_preloaded_macros = true;
            }
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("stat {}: {err}", full.display()).into()),
    }
}

fn collect_rs_tree(
    root: &Path,
    prefix: &str,
    class: BootstrapInputClass,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    walk_tree(root, prefix, class, &|name, _| name.ends_with(".rs"), out)
}

fn collect_generated_rs_under_crates(
    crates_root: &Path,
    class: BootstrapInputClass,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    walk_tree(
        crates_root,
        "crates",
        class,
        &|name, _| name.ends_with(".rs") && name.contains("generated"),
        out,
    )
}

fn collect_reference_tree(
    root: &Path,
    prefix: &str,
    excluded_relpaths: &[&str],
    class: BootstrapInputClass,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    walk_tree(
        root,
        prefix,
        class,
        &|name, rel_under_root| {
            !name.ends_with(".elc") && !excluded_relpaths.contains(&rel_under_root)
        },
        out,
    )
}

fn walk_tree(
    root: &Path,
    prefix: &str,
    class: BootstrapInputClass,
    include_file: &dyn Fn(&str, &str) -> bool,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    walk_tree_inner(root, Path::new(""), prefix, class, include_file, out)
}

fn walk_tree_inner(
    dir: &Path,
    rel_under_root: &Path,
    prefix: &str,
    class: BootstrapInputClass,
    include_file: &dyn Fn(&str, &str) -> bool,
    out: &mut BTreeMap<String, CollectedInput>,
) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("read_dir {}: {err}", dir.display()).into()),
    };
    for entry in entries {
        let entry = entry.map_err(|err| format!("read_dir {}: {err}", dir.display()))?;
        let name_os = entry.file_name();
        let name = name_os.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|err| format!("file_type {}: {err}", entry.path().display()))?;
        let child_rel = rel_under_root.join(&name_os);
        let child_rel_str = render_relative(&child_rel);
        if file_type.is_dir() {
            if name == "target" {
                continue;
            }
            walk_tree_inner(&entry.path(), &child_rel, prefix, class, include_file, out)?;
        } else if file_type.is_file() && include_file(&name, &child_rel_str) {
            let key = format!("{prefix}/{child_rel_str}");
            let slot = out.entry(key).or_insert_with(|| CollectedInput {
                path: entry.path(),
                classes: InputClassSet::default(),
                inspect_preloaded_macros: false,
            });
            slot.classes.insert(class);
        }
    }
    Ok(())
}

fn relative_to_runtime_or_repo(
    path: &Path,
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Option<String> {
    if let Ok(rel) = path.strip_prefix(&paths.etc_root) {
        return Some(format!("etc/{}", render_relative(rel)));
    }
    if let Ok(rel) = path.strip_prefix(&paths.admin_charsets_root) {
        return Some(format!("admin/charsets/{}", render_relative(rel)));
    }
    if let Ok(rel) = path.strip_prefix(&paths.admin_unidata_root) {
        return Some(format!("admin/unidata/{}", render_relative(rel)));
    }
    path.strip_prefix(&options.repo_root)
        .ok()
        .map(render_relative)
}

fn render_relative(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn display_relative(repo_root: &Path, path: &Path) -> String {
    path.strip_prefix(repo_root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn format_inline_paths(paths: &[String]) -> String {
    if paths.len() <= MAX_INLINE_PATHS {
        return paths.join(", ");
    }
    let shown = paths[..MAX_INLINE_PATHS].join(", ");
    format!("{shown} ... and {} more", paths.len() - MAX_INLINE_PATHS)
}
