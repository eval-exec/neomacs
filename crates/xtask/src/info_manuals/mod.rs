//! GNU-shaped Info production shared by fresh-build and release packaging.
//! The inventory follows GNU Emacs 31.1 doc/misc/Makefile.in; Org sources are
//! exported by the newly built editor before makeinfo compiles the manuals.
//!
//! GNU decides what `make` recompiles with file prerequisites: `foo.info`
//! depends on `foo.texi`, `doclicense.texi` and `docstyle.texi`, plus
//! hand-maintained extras (doc/misc/Makefile.in:155, 189-234), and `org.texi`
//! is exported only when `org.org` or `ox-texinfo.el` is newer
//! (doc/misc/Makefile.in:250).  `make bootstrap` deletes the Info files first
//! (doc/misc/Makefile.in:297), so it compiles them all.  This module keeps
//! that contract: [`InfoSelection::Stale`] compiles a manual again when it was
//! not built from what is in the tree now, and [`InfoSelection::All`] is the
//! bootstrap side.  Three details differ:
//!
//! * A manual is compared by content digest, not by timestamp, and the
//!   comparison is the manual's own.  `.neomacs-info-inputs` beside the
//!   published set records, for each manual, its prerequisites and the files
//!   published for it.  A tree that was copied or synced with other
//!   timestamps still recompiles exactly what changed, a checkout that only
//!   touches a file recompiles nothing, and a prerequisite that changed, or a
//!   published file that was removed or altered, is built again.
//! * `@include` is followed the way makeinfo resolves it, not read from a
//!   hand-maintained list.  GNU's list says "FIXME Updating this list
//!   manually is unreliable" (doc/misc/Makefile.in:188): `gnus.texi` includes
//!   `emacs-mime.texi`, which the extras for `gnus.info` do not name.
//! * An exported manual records what the Texinfo of its export reads.  The
//!   Org source does not show everything the exporter copies into that file,
//!   so the file itself is read, and the stamp keeps its references.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;

mod scan;
mod stamp;
mod texinfo;

use scan::*;
use stamp::*;
use texinfo::*;

const MANIFEST: &str = ".neomacs-info-manifest";
/// What the published manuals were built from, and as.  Under a version
/// header: one block per manual, naming its published files and prerequisites
/// by digest and the references of the Texinfo an export generated; then the
/// digest of the directory index.
const INPUTS: &str = ".neomacs-info-inputs";
const INPUTS_HEADER: &str = "NEOMACS-INFO-INPUTS v1";
/// The digest of a prerequisite that is not in the tree, such as the file of
/// a conditional `@include`.  A file that appears later differs from it.
const ABSENT: &str = "absent";
/// The digest of a prerequisite that is in the tree but cannot be read as a
/// file, such as a directory where an `@include` names one.  makeinfo reads
/// nothing from it: texi2any 7.3 skips a directory without a word, and stops
/// on a file it may not read.
const UNREADABLE: &str = "unreadable";
/// The generated `emacsver.texi`, named by the first directory of makeinfo's
/// search list that holds it.
const EMACSVER: &str = "generated/emacsver.texi";
const EMACSVER_TEMPLATE: &str = "emacs/emacsver.texi.in";
/// GNU's prerequisite of a Texinfo file exported from Org
/// (doc/misc/Makefile.in:250).
const ORG_EXPORTER: &str = "lisp/org/ox-texinfo.el";
/// Read at export time by the `version` macro of `org-setup.org`, which
/// `org.org` puts in its subtitle.  GNU's rule does not name it.
const ORG_VERSION_SOURCE: &str = "lisp/org/org.el";
/// How many recompiled manuals or stray files are listed before a count.
const MAX_LISTED: usize = 10;
// GNU INFO_COMMON plus the three principal manuals and efaq-w32.
// Packaging reads this same inventory rather than trusting a partial manifest.
const INFO_FILES: &str = include_str!("../../../../docs/info-manuals.list");

/// Where makeinfo reads a manual from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ManualSource {
    /// A tracked Texinfo file.
    Texi(PathBuf),
    /// An Org file the editor exports to `generated/<name>.texi` first.
    Org(PathBuf),
}

#[derive(Debug)]
struct Manual {
    name: String,
    source: ManualSource,
    assets: Vec<PathBuf>,
}

impl Manual {
    fn info_file(&self) -> String {
        format!("{}.info", self.name)
    }

    fn is_exported(&self) -> bool {
        matches!(self.source, ManualSource::Org(_))
    }

    /// The directory makeinfo runs in.  GNU's rule for a manual lives in the
    /// directory of its source and changes no directory
    /// (doc/misc/Makefile.in:155-157), and texi2any looks there first for an
    /// `@include` target.
    fn directory(&self) -> PathBuf {
        let source = match &self.source {
            ManualSource::Texi(path) | ManualSource::Org(path) => path,
        };
        source.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    fn exported_texinfo(&self, generated: &Path) -> PathBuf {
        generated.join(format!("{}.texi", self.name))
    }
}

/// The manuals GNU's `make info` builds, in inventory order.
fn inventory(docs: &Path, files: &str) -> Result<Vec<Manual>> {
    let mut seen = BTreeSet::new();
    files
        .lines()
        .map(|filename| {
            let name = filename
                .strip_suffix(".info")
                .filter(|name| {
                    name.bytes()
                        .next()
                        .is_some_and(|byte| byte.is_ascii_alphanumeric())
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
                })
                .ok_or_else(|| format!("invalid canonical Info filename: {filename}"))?;
            if !seen.insert(filename) {
                return Err(format!("duplicate canonical Info filename: {filename}").into());
            }
            let texi = |relative: &str| ManualSource::Texi(docs.join(relative));
            let source = match name {
                "emacs" => texi("emacs/emacs.texi"),
                "elisp" => texi("lispref/elisp.texi"),
                "eintr" => texi("lispintro/emacs-lisp-intro.texi"),
                "ccmode" => texi("misc/cc-mode.texi"),
                // GNU discourages .org sources; its inventory holds these two.
                "org" | "modus-themes" => {
                    ManualSource::Org(docs.join("misc").join(format!("{name}.org")))
                }
                _ => texi(&format!("misc/{name}.texi")),
            };
            let assets = if name == "elisp" {
                vec![
                    docs.join("lispref/elisp_type_hierarchy.jpg"),
                    docs.join("lispref/elisp_type_hierarchy.txt"),
                ]
            } else {
                Vec::new()
            };
            Ok(Manual {
                name: name.into(),
                source,
                assets,
            })
        })
        .collect()
}

/// Which manuals the stage compiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InfoSelection {
    /// GNU's plain `make`: keep the published set and compile a manual again
    /// only when it was not built from what is in the tree now.
    Stale,
    /// GNU's `make bootstrap`, whose `bootstrap-clean` removed the Info files:
    /// compile the whole inventory.  `--bootstrap-clean` and the explicit
    /// `build-info` command select it.
    All,
}

/// Build just the manuals using an existing runnable editor.
pub(crate) fn run(repo: &Path, args: impl IntoIterator<Item = OsString>) -> Result<()> {
    let mut args = args.into_iter();
    let mut binary = None;
    let mut runtime = repo.to_owned();
    let mut dry_run = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--binary") => {
                binary = Some(crate::process::resolve_cli_path(
                    repo,
                    args.next().ok_or("--binary requires a path")?,
                ));
            }
            Some("--runtime-root") => {
                runtime = crate::process::resolve_cli_path(
                    repo,
                    args.next().ok_or("--runtime-root requires a path")?,
                );
            }
            Some("--dry-run") => dry_run = true,
            _ => {
                return Err(
                    format!("unknown build-info argument: {}", arg.to_string_lossy()).into(),
                );
            }
        }
    }
    build(
        repo,
        &runtime,
        &binary.ok_or("build-info requires --binary PATH")?,
        dry_run,
        InfoSelection::All,
    )
}

/// Compile the GNU Info manuals into `runtime/info`.
///
/// The set is generated in a private staging directory and published only when
/// it is complete.  That also holds for [`InfoSelection::All`]: GNU's
/// `bootstrap-clean` deletes the Info files before building, so a failed build
/// then has none; this stage keeps the previous set until the new one replaces
/// it.

pub(crate) fn build(
    repo: &Path,
    runtime: &Path,
    binary: &Path,
    dry_run: bool,
    selection: InfoSelection,
) -> Result<()> {
    let output = runtime.join("info");
    println!(
        "+ build GNU Info manuals and directory index: {}",
        output.display()
    );
    let docs = repo.join("docs");
    let home = std::env::home_dir();
    let tree = Tree {
        docs: &docs,
        repo,
        runtime,
        home: home.as_deref(),
    };
    let manuals = inventory(&docs, INFO_FILES)?;
    if dry_run {
        let plan = plan(&manuals, tree, &output, selection, None)?;
        for line in dry_run_description(&plan, binary) {
            println!("{line}");
        }
        return Ok(());
    }
    let version = editor_version(binary, runtime, &docs)?;
    let mut plan = plan(&manuals, tree, &output, selection, Some(&version))?;
    if plan.is_noop() {
        println!(
            "  INFO  {} manuals and info/dir are up to date",
            manuals.len()
        );
        return Ok(());
    }
    print_rebuilds(&plan);

    fs::create_dir_all(runtime)?;
    let stage = tempfile::Builder::new()
        .prefix(".neomacs-info-")
        .tempdir_in(runtime)?;
    let generated = stage.path().join("generated");
    fs::create_dir(&generated)?;
    if plan.needs_export() {
        export_org(binary, runtime, &docs, &generated, &manuals)?;
        record_exports(&mut plan, &generated, tree, &version)?;
    }
    let template = fs::read_to_string(docs.join(EMACSVER_TEMPLATE))?;
    neomacs_atomic_publish::StageDir::at(&generated)?.write(
        "emacsver.texi",
        render_version(&template, &version).as_bytes(),
    )?;
    compile_and_publish(
        &manuals,
        &generated,
        &stage.path().join("info"),
        &output,
        &plan,
        &Publication {
            tree,
            version: &version,
            tools: host_tools()?,
        },
    )?;
    println!("  INFO  published {} manuals and info/dir", manuals.len());
    Ok(())
}

/// Where a build reads from.
#[derive(Clone, Copy)]
struct Tree<'a> {
    docs: &'a Path,
    repo: &'a Path,
    /// The runtime the export runs on.  Its Lisp tree is the one the editor
    /// loads the exporter from.
    runtime: &'a Path,
    /// The user's home directory, which the exporter expands a `~` in an Org
    /// include to.
    home: Option<&'a Path>,
}

/// The Texinfo files the export generates, by name.  They exist only while a
/// build runs.
fn generated_exports(manuals: &[Manual]) -> BTreeSet<String> {
    manuals
        .iter()
        .filter(|manual| manual.is_exported())
        .map(|manual| format!("{}.texi", manual.name))
        .collect()
}

/// The editor as the export and the version query run it: in batch mode with
/// no frame, on the runtime under test, with no inherited Emacs search path.
fn editor_command(binary: &Path, runtime: &Path, docs: &Path) -> Command {
    let mut command = Command::new(binary);
    command
        .args(["--batch", "-Q"])
        .current_dir(docs.join("misc"))
        .env("NEOMACS_RUNTIME_ROOT", runtime)
        .env_remove("EMACSLOADPATH")
        .env_remove("EMACSDATA")
        .env_remove("EMACSDOC")
        .env_remove("EMACSPATH");
    command
}

/// `emacs-version` of the editor that compiles the manuals.  GNU's configure
/// takes the same value from configure.ac into `emacsver.texi`.
fn editor_version(binary: &Path, runtime: &Path, docs: &Path) -> Result<String> {
    let output = editor_command(binary, runtime, docs)
        .arg("--eval")
        .arg("(princ emacs-version)")
        .output()
        .map_err(|error| {
            format!(
                "read emacs-version: could not run {}: {error}",
                binary.display()
            )
        })?;
    if !output.status.success() {
        // The editor says on stderr why it failed; that is the useful part.
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        let diagnostic = diagnostic.trim();
        return Err(if diagnostic.is_empty() {
            format!("read emacs-version failed: {}", output.status)
        } else {
            format!("read emacs-version failed: {}: {diagnostic}", output.status)
        }
        .into());
    }
    let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if version.is_empty() || version.contains(['\n', '\r', '@']) {
        return Err("editor returned an invalid Emacs manual version".into());
    }
    Ok(version)
}

/// `emacsver.texi` as GNU's `doc-emacsver` rule writes it (doc/emacs/Makefile.in:198).
fn render_version(template: &str, version: &str) -> String {
    template.replace("@version@", version)
}

/// Export the Org manuals with the editor that ships beside them, as GNU's
/// `org_template` rule runs the just-built Emacs (doc/misc/Makefile.in:249-256).
fn export_org(
    binary: &Path,
    runtime: &Path,
    docs: &Path,
    generated: &Path,
    manuals: &[Manual],
) -> Result<()> {
    let mut export = export_command(binary, runtime, docs, generated, manuals);
    checked(&mut export, "export Org manuals with Neomacs")
}

/// The command GNU's rule runs (doc/misc/Makefile.in:243, 251).  With
/// `load-prefer-newer` the editor loads the newer of an `.el` and its `.elc`,
/// which is the source the record of an exported manual names.
fn export_command(
    binary: &Path,
    runtime: &Path,
    docs: &Path,
    generated: &Path,
    manuals: &[Manual],
) -> Command {
    let mut export = editor_command(binary, runtime, docs);
    export.args([
        "--eval",
        "(setq load-prefer-newer t)",
        "-l",
        "ox-texinfo",
        "--eval",
        "(setq gc-cons-threshold 50000000 org-confirm-babel-evaluate nil org-id-track-globally nil)",
    ]);
    for manual in manuals {
        if let ManualSource::Org(org) = &manual.source {
            export
                .args(["-f", "org-texinfo-export-to-texinfo-batch"])
                .arg(org)
                .arg(manual.exported_texinfo(generated));
        }
    }
    export
}

/// Record what the Texinfo of each manual exported again reads.  The
/// generated file decides what the compiled manual reads: the Org source does
/// not announce every `@include` the exporter copies into it, a header
/// keyword or the exporter itself can add one.  The stamp keeps the file's
/// references, and the next plan resolves them like those of a Texinfo
/// manual.
///
/// What the file reads is recorded from it, because the plan's record of that
/// came from the previous export.  What the tree said before the export keeps
/// the digest planned then: the editor may have read a file before an edit
/// made while it was exporting.
fn record_exports(
    plan: &mut InfoPlan<'_>,
    generated: &Path,
    tree: Tree<'_>,
    version: &str,
) -> Result<()> {
    let mut prerequisites = Prerequisites::new(tree, Some(version), plan.manuals);
    for index in plan.recompiled().collect::<Vec<_>>() {
        let manual = &plan.manuals[index];
        if !manual.is_exported() {
            continue;
        }
        let exported = manual.exported_texinfo(generated);
        if !exported.is_file() {
            return Err(format!("the export wrote no {}", exported.display()).into());
        }
        let mut references = prerequisites.scan(&exported)?.texinfo.clone();
        references.sort();
        references.dedup();
        let declared: BTreeSet<Input> =
            prerequisites.declared_inputs(manual)?.into_iter().collect();
        let read = prerequisites.read_inputs(manual, &references)?;
        let recorded = &mut plan.recorded[index];
        recorded
            .inputs
            .retain(|(input, _)| declared.contains(input));
        for input in read {
            if let Some(digest) = prerequisites.digest(&input)? {
                recorded.inputs.push((input, digest));
            }
        }
        recorded.inputs.sort();
        recorded.inputs.dedup();
        recorded.exports = references;
    }
    Ok(())
}

/// Report failed tools instead of publishing partial compiler output.
fn checked(command: &mut Command, operation: &str) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|e| format!("{operation}: could not run {program}: {e}"))?;
    if !status.success() {
        return Err(format!("{operation} failed: {status}").into());
    }
    Ok(())
}

/// What a publish needs besides its plan.
struct Publication<'a> {
    tree: Tree<'a>,
    version: &'a str,
    tools: Texinfo,
}

/// Compile and index every artifact before replacing the installed tree.  A
/// manual the plan keeps is carried over from `destination` as it was published.
fn compile_and_publish(
    manuals: &[Manual],
    generated: &Path,
    output: &Path,
    destination: &Path,
    plan: &InfoPlan<'_>,
    publication: &Publication<'_>,
) -> Result<()> {
    fs::create_dir(output)?;
    // The published directory is read first, and once: a build that overlaps
    // another has as little time as possible to find it moved away.
    for (manual, freshness) in manuals.iter().zip(&plan.freshness) {
        if *freshness != Freshness::Stale {
            let published = destination.join(manual.info_file());
            neomacs_atomic_publish::copy_atomically(&published, &output.join(manual.info_file()))
                .map_err(|error| format!("carry over {}: {error}", published.display()))?;
        }
    }
    for (manual, freshness) in manuals.iter().zip(&plan.freshness) {
        let file = output.join(manual.info_file());
        if *freshness == Freshness::Stale {
            compile_manual(
                manual,
                generated,
                publication.tree.docs,
                &file,
                &publication.tools.makeinfo,
            )?;
        }
        checked(
            texinfo_command(&publication.tools.install_info)?
                .arg("--dir-file")
                .arg(output.join("dir"))
                .arg(&file),
            &format!("index Info manual {}", manual.name),
        )?;
        for asset in &manual.assets {
            neomacs_atomic_publish::copy_atomically(
                asset,
                &output.join(asset.file_name().ok_or("manual asset has no basename")?),
            )?;
        }
    }
    if fs::metadata(output.join("dir"))?.len() == 0 {
        return Err("install-info produced an empty directory index".into());
    }
    neomacs_atomic_publish::write_atomically(&output.join(MANIFEST), manifest(manuals).as_bytes())?;
    unchanged_since(plan, publication, output, generated)?;
    write_stamp(output, plan, publication.tree.repo)?;
    publish(output, destination)
}

/// Nothing may differ between the plan and the publish.  A manual's
/// prerequisites must still be the ones planned, resolving to the same files
/// with the same content; the version file must be the one planned; and a
/// manual the plan keeps must still be the file it verified.  Otherwise the
/// stamp would describe a set that was not built from it.  Nothing is
/// published then; the next build plans against the tree as it is.
fn unchanged_since(
    plan: &InfoPlan<'_>,
    publication: &Publication<'_>,
    staged: &Path,
    generated: &Path,
) -> Result<()> {
    // The template is read once to plan and once more to write the file
    // makeinfo compiles from.  It is the file that was compiled from.
    if let Some(planned) = plan
        .recorded
        .iter()
        .flat_map(|recorded| &recorded.inputs)
        .find_map(|(input, digest)| matches!(input, Input::EmacsVersion).then_some(digest))
        && let Ok(bytes) = fs::read(generated.join("emacsver.texi"))
        && sha256_hex(&bytes) != *planned
    {
        return Err(
            "emacsver.texi changed while the Info manuals were built; nothing was published. Run the build again."
                .into(),
        );
    }
    for (manual, recorded) in plan.manuals.iter().zip(&plan.recorded) {
        // Nothing scanned for an earlier manual is reused, so a change made
        // while this check runs is seen.
        let mut prerequisites =
            Prerequisites::new(publication.tree, Some(publication.version), plan.manuals);
        let mut now = Vec::new();
        for input in prerequisites.inputs(manual, &recorded.exports)? {
            if let Some(digest) = prerequisites.digest(&input)? {
                now.push((input, digest));
            }
        }
        let changed = recorded
            .inputs
            .iter()
            .find(|entry| !now.contains(entry))
            .or_else(|| now.iter().find(|entry| !recorded.inputs.contains(entry)));
        if let Some((input, _)) = changed {
            return Err(format!(
                "{}: {} changed while the Info manuals were built; nothing was published. Run the build again.",
                manual.info_file(),
                describe(publication.tree.repo, input)
            )
            .into());
        }
        for (name, digest) in &recorded.kept {
            if staged_digest(&staged.join(name))? != *digest {
                return Err(format!(
                    "{}: {name} changed while the Info manuals were built; nothing was published. Run the build again.",
                    manual.info_file()
                )
                .into());
            }
        }
    }
    Ok(())
}

/// GNU's `${buildinfodir}/%.info` rule (doc/misc/Makefile.in:155-157), run from
/// the manual's own directory.
fn compile_manual(
    manual: &Manual,
    generated: &Path,
    docs: &Path,
    file: &Path,
    makeinfo: &OsString,
) -> Result<()> {
    let directory = manual.directory();
    let mut command = texinfo_command(makeinfo)?;
    command
        .current_dir(&directory)
        .arg("--no-split")
        .arg("-I")
        .arg(generated)
        .arg("-I")
        .arg(docs.join("emacs"))
        .arg("-I")
        .arg(docs.join("misc"))
        .arg("-I")
        .arg(&directory);
    if manual.name == "emacs-mime" {
        command.arg("--enable-encoding");
    }
    let source = match &manual.source {
        ManualSource::Texi(path) => path.clone(),
        ManualSource::Org(_) => manual.exported_texinfo(generated),
    };
    command.arg("-o").arg(file).arg(source);
    checked(
        &mut command,
        &format!("compile Info manual {}", manual.name),
    )
}

/// Replace an old generated set only after successful compilation and indexing.

fn publish(staged: &Path, output: &Path) -> Result<()> {
    let backup = tempfile::Builder::new()
        .prefix(".neomacs-info-old-")
        .tempdir_in(output.parent().ok_or("Info output has no parent")?)?;
    let old = backup.path().join("info");
    let had_old = output.try_exists()?;
    if had_old {
        #[expect(
            clippy::disallowed_methods,
            reason = "Directory backup and restore around `publish_staged_path`. The publication itself uses the seam; these renames move the previous tree aside and back."
        )]
        fs::rename(output, &old)?;
    }
    if let Err(error) = neomacs_atomic_publish::publish_staged_path(staged, output) {
        #[expect(
            clippy::disallowed_methods,
            reason = "Directory backup and restore around `publish_staged_path`. The publication itself uses the seam; these renames move the previous tree aside and back."
        )]
        if had_old && let Err(restore_error) = fs::rename(&old, output) {
            let retained = backup.keep().join("info");
            return Err(format!("could not publish Info manuals: {error}; could not restore previous set: {restore_error}; previous manuals retained at {}", retained.display()).into());
        }
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/info_manuals_test.rs"]
mod tests;
