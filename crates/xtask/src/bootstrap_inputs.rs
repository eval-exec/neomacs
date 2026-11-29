//! Content fingerprint of bootstrap-sensitive inputs for automatic
//! `Incremental -> Bootstrap` escalation in `cargo xtask fresh-build`.
//!
//! Incremental builds track `.el` / `.elc` and make-style generated Lisp
//! prerequisites accurately for leaf Lisp edits, but changes to generator
//! recipes (`crates/xtask/src`, `crates/neovm-core/build_support`), the
//! portable dumper (`pdump`), `*generated*.rs` tables, or generator reference
//! inputs (`leim/`, `admin/grammars/`, `admin/unidata/`, `admin/charsets/`,
//! `lisp/cus-dep.el`, `lisp/finder.el`, `lisp/Makefile.in`, `lisp/loadup.el`,
//! `lisp/emacs-lisp/loaddefs-gen.el`) can invalidate the bootstrapped dump and
//! generated Lisp tree without moving every downstream mtime.
//!
//! This module hashes those inputs directly from the filesystem — with no
//! `.git` dependency, because remote lane copies have no `.git` directory —
//! and compares the result with the `v2` fresh-build stamp beside the target
//! binary.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use neomacs_test_env::fresh_build_stamp::{self, BootstrapInputsFingerprint};
use rayon::prelude::*;

use crate::{
    FreshBuildOptions, PipelinePaths, Result, SEMANTIC_GRAMMAR_TARGETS, charset_lisp_roots,
    generated_lisp, parse_compile_first_sources, parse_preloaded_lisp_sources,
};

/// Maximum number of drifted paths formatted inline in a single reason line.
const MAX_INLINE_PATHS: usize = 8;

/// Direct bootstrap/generator control files under `lisp/` outside the
/// `lisp/emacs-lisp/` compiler/macro tree (which is watched as a whole) and
/// not already derived from `lisp/Makefile.in` (`COMPILE_FIRST`),
/// `lisp/loadup.el` (preloaded set), or `SEMANTIC_GRAMMAR_TARGETS`.
///
/// Ordinary demand-loaded leaf `lisp/**/*.el` files outside `lisp/emacs-lisp/`
/// remain excluded so leaf edits stay fast and incremental.
const BOOTSTRAP_CONTROL_LISP_FILES: &[&str] = &[
    "Makefile.in",
    "loadup.el",
    "cus-dep.el",
    "finder.el",
    "international/titdic-cnv.el",
    "international/quail.el",
    "international/emoji.el",
    "cedet/semantic/grammar.el",
    "cedet/semantic/grm-wy-boot.el",
];

/// Outcome of comparing the current bootstrap-sensitive input set against the
/// fresh-build stamp beside the target binary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum BootstrapInputDrift {
    /// Existing stamp matches every bootstrap-sensitive input byte-for-byte.
    Clean,
    /// No fresh-build stamp exists beside the target binary.
    StampMissing { stamp_path: PathBuf },
    /// The stamp exists, but could not be read or parsed.
    StampUnreadable { stamp_path: PathBuf, reason: String },
    /// The stamp predates `v2` (no recorded bootstrap-input fingerprint).
    StampMissingFingerprint { stamp_path: PathBuf },
    /// One or more bootstrap-sensitive input paths were added, modified, or
    /// removed since the last stamp.
    InputsChanged { changed_paths: Vec<String> },
}

impl BootstrapInputDrift {
    /// Whether a default `fresh-build` run must escalate to `--bootstrap-clean`.
    pub(crate) fn needs_bootstrap(&self) -> bool {
        !matches!(self, Self::Clean)
    }

    /// Changed relative paths, when drift came from modified/added/removed
    /// bootstrap-sensitive inputs.
    pub(crate) fn changed_paths(&self) -> &[String] {
        match self {
            Self::InputsChanged { changed_paths } => changed_paths,
            _ => &[],
        }
    }

    /// Explicit human-readable reason printed when a default run promotes
    /// `Incremental -> Bootstrap`.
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
            Self::StampMissingFingerprint { stamp_path } => Some(format!(
                "auto-escalated to bootstrap-clean: fresh-build stamp predates \
                 bootstrap-input fingerprint ({})",
                display_relative(repo_root, stamp_path)
            )),
            Self::InputsChanged { changed_paths } => Some(format!(
                "auto-escalated to bootstrap-clean: {} changed since last stamp",
                format_inline_paths(changed_paths)
            )),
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
            Self::StampMissingFingerprint { stamp_path } => Some(format!(
                "fresh-build stamp predates bootstrap-input fingerprint ({})",
                display_relative(repo_root, stamp_path)
            )),
            Self::InputsChanged { changed_paths } => Some(format!(
                "inputs drifted ({} changed since last stamp)",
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
/// existing stamp beside `paths.final_bin`.
pub(crate) fn audit(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<BootstrapInputAudit> {
    let current = compute_fingerprint(options, paths)?;
    let stamp_path = fresh_build_stamp::stamp_path(&paths.final_bin);
    match fresh_build_stamp::read_stamp(&paths.final_bin) {
        Ok(None) => Ok(BootstrapInputAudit {
            current,
            previous: None,
            drift: BootstrapInputDrift::StampMissing { stamp_path },
        }),
        Err(reason) => Ok(BootstrapInputAudit {
            current,
            previous: None,
            drift: BootstrapInputDrift::StampUnreadable { stamp_path, reason },
        }),
        Ok(Some(stamp)) => match stamp.bootstrap_inputs {
            None => Ok(BootstrapInputAudit {
                current,
                previous: None,
                drift: BootstrapInputDrift::StampMissingFingerprint { stamp_path },
            }),
            Some(previous) => {
                let drift =
                    if current.sha256 == previous.sha256 && current.entries == previous.entries {
                        BootstrapInputDrift::Clean
                    } else {
                        let changed_paths = current.changed_paths_since(&previous);
                        BootstrapInputDrift::InputsChanged { changed_paths }
                    };
                Ok(BootstrapInputAudit {
                    current,
                    previous: Some(previous),
                    drift,
                })
            }
        },
    }
}

/// Compute the deterministic content fingerprint of every bootstrap-sensitive
/// input currently on disk.
pub(crate) fn compute_fingerprint(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<BootstrapInputsFingerprint> {
    let inputs = collect_bootstrap_input_paths(options, paths)?;
    let hashed: std::io::Result<Vec<(String, String)>> = inputs
        .into_par_iter()
        .map(|(rel, full)| {
            let digest = fresh_build_stamp::sha256_file(&full)?;
            Ok((rel, digest))
        })
        .collect();
    let entries: BTreeMap<String, String> = hashed?.into_iter().collect();
    Ok(BootstrapInputsFingerprint::from_entries(entries))
}

fn collect_bootstrap_input_paths(
    options: &FreshBuildOptions,
    paths: &PipelinePaths,
) -> Result<Vec<(String, PathBuf)>> {
    let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
    let repo_root = &options.repo_root;

    // (a) xtask generator / pipeline sources (including compile-deps.el
    // embedded via include_str! and Cargo.toml), shared build_support recipes
    // #[path]-included by xtask and neovm-core/build.rs, and
    // neovm-core/build.rs itself (which drives generated_lisp during cargo
    // build).
    collect_rs_tree(
        &repo_root.join("crates/xtask/src"),
        "crates/xtask/src",
        &mut files,
    )?;
    for rel in ["crates/xtask/compile-deps.el", "crates/xtask/Cargo.toml"] {
        insert_file_if_present(&repo_root.join(rel), rel, &mut files)?;
    }
    collect_rs_tree(
        &repo_root.join("crates/neovm-core/build_support"),
        "crates/neovm-core/build_support",
        &mut files,
    )?;
    insert_file_if_present(
        &repo_root.join("crates/neovm-core/build.rs"),
        "crates/neovm-core/build.rs",
        &mut files,
    )?;

    // (b) Portable dumper / pdump image and outer dump-path Rust sources
    // (current layout in neovm-eval / neovm-value / neovm-core plus the legacy
    // neovm-core pdump directory if present).
    collect_rs_tree(
        &repo_root.join("crates/neovm-eval/src/emacs_core/runtime/pdump"),
        "crates/neovm-eval/src/emacs_core/runtime/pdump",
        &mut files,
    )?;
    collect_rs_tree(
        &repo_root.join("crates/neovm-core/src/emacs_core/runtime/pdump"),
        "crates/neovm-core/src/emacs_core/runtime/pdump",
        &mut files,
    )?;
    for rel in [
        "crates/neovm-eval/src/emacs_core/runtime/eval/pdump_reconstruct.rs",
        "crates/neovm-value/src/tagged/pdump_image.rs",
        "crates/neovm-core/src/emacs_core/commands/system_entries/mod.rs",
        "crates/neovm-eval/src/emacs_core/runtime/jit/aot.rs",
    ] {
        insert_file_if_present(&repo_root.join(rel), rel, &mut files)?;
    }

    // (c) Any `*generated*.rs` inputs under `crates/`.
    collect_generated_rs_under_crates(&repo_root.join("crates"), &mut files)?;

    // (d) Generator reference inputs: LEIM, semantic grammars, unidata,
    // charsets (excluding build-generated artifacts inside admin/unidata and
    // admin/charsets), generated_lisp awk dependencies, and the bootstrap /
    // compiler / generator Lisp control files.
    collect_reference_tree(
        &paths.leim_root,
        "leim",
        &["small-ja-dic-option"],
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_grammars_root,
        "admin/grammars",
        &[],
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_unidata_root,
        "admin/unidata",
        &["unidata.txt"],
        &mut files,
    )?;
    collect_reference_tree(
        &paths.admin_charsets_root,
        "admin/charsets",
        &["jisx2131-filter"],
        &mut files,
    )?;

    let roots = charset_lisp_roots(paths);
    for recipe in generated_lisp::AWK_GENERATED_CHARSET_LISP {
        for dep in recipe.dependencies(&roots) {
            if let Some(rel) = relative_to_runtime_or_repo(&dep, options, paths) {
                insert_file_if_present(&dep, &rel, &mut files)?;
            }
        }
    }
    for recipe in generated_lisp::AWK_GENERATED_UNICODE_LISP {
        for dep in recipe.dependencies(&roots) {
            if let Some(rel) = relative_to_runtime_or_repo(&dep, options, paths) {
                insert_file_if_present(&dep, &rel, &mut files)?;
            }
        }
    }

    // Watch the entire `lisp/emacs-lisp/` compiler + macro infrastructure as a
    // class (excluding generated `*-loaddefs.el`, `subdirs.el`, and `*.elc` so
    // fresh-build cannot drift against itself).  Files here define compile-time
    // macros and inlines (including `pcase.el`, `gv.el`, `subr-x.el`,
    // `cl-lib.el`, `inline.el`, `cl-macs.el`, `rx.el`, `generate-lisp-file.el`,
    // `lisp-mnt.el`, and `COMPILE_FIRST`), several of which are deliberately
    // kept out of GNU's column-0 `loadup.el` sed rule (`lisp/loadup.el:39-40,
    // 154, 195`) or loaded via `(require ...)` with zero `lisp/Makefile.in`
    // dependency edges.
    collect_emacs_lisp_compiler_tree(&paths.lisp_root.join("emacs-lisp"), &mut files)?;

    // Direct bootstrap/generator control Lisp files outside `lisp/emacs-lisp/`.
    for rel in BOOTSTRAP_CONTROL_LISP_FILES {
        let key = format!("lisp/{rel}");
        insert_file_if_present(&paths.lisp_root.join(rel), &key, &mut files)?;
    }
    // Derive semantic grammar generator Lisp drivers from SEMANTIC_GRAMMAR_TARGETS.
    for target in SEMANTIC_GRAMMAR_TARGETS {
        let key = format!("lisp/{}", target.grammar_rel);
        insert_file_if_present(&paths.lisp_root.join(target.grammar_rel), &key, &mut files)?;
    }
    // Derive COMPILE_FIRST byte-compiler sources directly from lisp/Makefile.in
    // so any compiler file (even if located outside `lisp/emacs-lisp/`) cannot
    // leave downstream .elc files compiled by an older compiler.
    if paths.makefile_in.is_file() {
        for source in
            parse_compile_first_sources(&paths.makefile_in, &paths.lisp_root, options.native_comp)?
        {
            if let Ok(rel) = source.strip_prefix(&paths.lisp_root) {
                let key = format!("lisp/{}", render_relative(rel));
                insert_file_if_present(&source, &key, &mut files)?;
            }
        }
    }
    // Derive tracked column-0 `(load "...")` preloaded core Lisp files directly
    // from `lisp/loadup.el` (covering core files outside `lisp/emacs-lisp/`
    // such as `lisp/subr.el` and `lisp/custom.el` that are baked into
    // `neomacs.pdump`), excluding generated outputs so fresh-build never drifts
    // against itself.  (`pcase.el` and `gv.el` are loaded off column 0 / via
    // `require` at `lisp/loadup.el:39-40,154,195` and are covered by the
    // `lisp/emacs-lisp/` tree watch above.)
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
                insert_file_if_present(&source, &key, &mut files)?;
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
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    walk_tree(
        emacs_lisp_root,
        "lisp/emacs-lisp",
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
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    match fs::symlink_metadata(full) {
        Ok(meta) if meta.file_type().is_file() => {
            out.insert(key.to_string(), full.to_path_buf());
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("stat {}: {err}", full.display()).into()),
    }
}

fn collect_rs_tree(root: &Path, prefix: &str, out: &mut BTreeMap<String, PathBuf>) -> Result<()> {
    walk_tree(root, prefix, &|name, _| name.ends_with(".rs"), out)
}

fn collect_generated_rs_under_crates(
    crates_root: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    walk_tree(
        crates_root,
        "crates",
        &|name, _| name.ends_with(".rs") && name.contains("generated"),
        out,
    )
}

fn collect_reference_tree(
    root: &Path,
    prefix: &str,
    excluded_relpaths: &[&str],
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    walk_tree(
        root,
        prefix,
        &|name, rel_under_root| {
            !name.ends_with(".elc") && !excluded_relpaths.contains(&rel_under_root)
        },
        out,
    )
}

fn walk_tree(
    root: &Path,
    prefix: &str,
    include_file: &dyn Fn(&str, &str) -> bool,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    walk_tree_inner(root, Path::new(""), prefix, include_file, out)
}

fn walk_tree_inner(
    dir: &Path,
    rel_under_root: &Path,
    prefix: &str,
    include_file: &dyn Fn(&str, &str) -> bool,
    out: &mut BTreeMap<String, PathBuf>,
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
            walk_tree_inner(&entry.path(), &child_rel, prefix, include_file, out)?;
        } else if file_type.is_file() && include_file(&name, &child_rel_str) {
            let key = format!("{prefix}/{child_rel_str}");
            out.insert(key, entry.path());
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
