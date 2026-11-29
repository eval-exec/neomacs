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
//! that contract: [`InfoSelection::Stale`] compiles a manual again when a
//! prerequisite is not the one its published file was built from, and
//! [`InfoSelection::All`] is the bootstrap side.  Two details differ:
//!
//! * A prerequisite is compared by content digest, recorded in
//!   `.neomacs-info-inputs` beside the published set, not by timestamp.  A
//!   tree that was copied or synced with other timestamps still recompiles
//!   exactly what changed, and a checkout that only touches a file
//!   recompiles nothing.
//! * `@include` is followed the way makeinfo resolves it, not read from a
//!   hand-maintained list.  GNU's list says "FIXME Updating this list
//!   manually is unreliable" (doc/misc/Makefile.in:188): `gnus.texi` includes
//!   `emacs-mime.texi`, which the extras for `gnus.info` do not name.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::Result;

const MANIFEST: &str = ".neomacs-info-manifest";
/// Digests of the prerequisites the published manuals were built from.
const INPUTS: &str = ".neomacs-info-inputs";
const INPUTS_HEADER: &str = "NEOMACS-INFO-INPUTS v1";
/// The digest of a prerequisite that is not in the tree, such as the file of
/// a conditional `@include`.  A file that appears later differs from it.
const ABSENT: &str = "absent";
/// The generated `emacsver.texi`, named by the first directory of makeinfo's
/// search list that holds it.
const EMACSVER: &str = "generated/emacsver.texi";
const EMACSVER_TEMPLATE: &str = "emacs/emacsver.texi.in";
/// GNU's prerequisite of a Texinfo file exported from Org
/// (doc/misc/Makefile.in:250).
const ORG_EXPORTER: &str = "lisp/org/ox-texinfo.el";
/// How many recompiled manuals or stray files are listed before a count.
const MAX_LISTED: usize = 10;
// GNU INFO_COMMON plus the three principal manuals and efaq-w32.
// Packaging reads this same inventory rather than trusting a partial manifest.
const INFO_FILES: &str = include_str!("../../../docs/info-manuals.list");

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
    /// only when a prerequisite is not the one its published file was built
    /// from.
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
                binary = Some(crate::resolve_cli_path(
                    repo,
                    args.next().ok_or("--binary requires a path")?,
                ));
            }
            Some("--runtime-root") => {
                runtime = crate::resolve_cli_path(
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
    let manuals = inventory(&docs, INFO_FILES)?;
    if dry_run {
        describe_dry_run(
            &plan(&manuals, &docs, repo, &output, selection, None)?,
            binary,
        );
        return Ok(());
    }
    let version = editor_version(binary, runtime, &docs)?;
    let plan = plan(&manuals, &docs, repo, &output, selection, Some(&version))?;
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
    if plan.exports_org() {
        export_org(binary, runtime, &docs, &generated, &manuals)?;
        verify_exports(&manuals, &plan, &docs, repo, &generated)?;
    }
    let template = fs::read_to_string(docs.join(EMACSVER_TEMPLATE))?;
    fs::write(
        generated.join("emacsver.texi"),
        render_version(&template, &version),
    )?;
    compile_and_publish(
        &manuals,
        &generated,
        &docs,
        &stage.path().join("info"),
        &output,
        &plan,
        &host_tools()?,
    )?;
    println!("  INFO  published {} manuals and info/dir", manuals.len());
    Ok(())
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
        return Err(format!("read emacs-version failed: {}", output.status).into());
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
    let mut export = editor_command(binary, runtime, docs);
    export.args([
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
    checked(&mut export, "export Org manuals with Neomacs")
}

/// Everything the exported Texinfo reads must be a recorded prerequisite of
/// its manual; otherwise a later change to it would not recompile the manual.
fn verify_exports(
    manuals: &[Manual],
    plan: &InfoPlan<'_>,
    docs: &Path,
    repo: &Path,
    generated: &Path,
) -> Result<()> {
    let mut prerequisites = Prerequisites::new(docs, repo, None);
    for manual in manuals.iter().filter(|manual| manual.is_exported()) {
        let exported = manual.exported_texinfo(generated);
        let path = IncludePath::new(docs, &manual.directory());
        for input in prerequisites.texi_inputs(&exported, &path)? {
            if input != Input::File(exported.clone())
                && !plan.inputs.contains_key(&input_key(repo, &input))
            {
                return Err(format!(
                    "{} reads {}, which is not a prerequisite recorded for the Org manual {}; add it to the Org prerequisites",
                    exported.display(),
                    describe(repo, &input),
                    manual.name
                )
                .into());
            }
        }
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

/// The host tools that compile a manual and index it.
struct Texinfo {
    makeinfo: OsString,
    install_info: OsString,
}

/// Explicit host-tool paths also support Windows' native makeinfo.bat launcher.
fn host_tools() -> Result<Texinfo> {
    let invocation_dir = std::env::current_dir()?;
    let resolve = |variable, default: &str| {
        let tool = std::env::var_os(variable).unwrap_or_else(|| default.into());
        let path = Path::new(&tool);
        // Preserve PATH lookup for command names; resolve explicit relative
        // paths before each child changes to its manual's source directory.
        if path.is_relative() && path.components().count() > 1 {
            invocation_dir.join(path).into_os_string()
        } else {
            tool
        }
    };
    Ok(Texinfo {
        makeinfo: resolve("MAKEINFO", "makeinfo"),
        install_info: resolve("INSTALL_INFO", "install-info"),
    })
}

/// Give a Texinfo executable its sibling tools and DLLs without exposing that
/// directory to later compiler invocations (especially MinGW versus MSVC).
fn texinfo_command(program: &OsString) -> Result<Command> {
    let mut command = Command::new(program);
    if let Some(directory) = Path::new(program)
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
    {
        let mut paths = vec![directory.to_path_buf()];
        if let Some(inherited) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&inherited));
        }
        command.env("PATH", std::env::join_paths(paths)?);
    }
    Ok(command)
}

/// One manual's standing against the published set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Freshness {
    /// The published file was built from the prerequisites now in the tree.
    Current,
    /// No published file, or a prerequisite differs: compile again.
    Stale,
    /// Every file prerequisite matches and only `emacsver.texi` is unchecked,
    /// because no editor was asked for its version (`--dry-run`).
    Unverified,
}

/// What a build does with the published set.
#[derive(Debug)]
struct InfoPlan<'a> {
    manuals: &'a [Manual],
    /// Per manual, in inventory order.
    freshness: Vec<Freshness>,
    /// Why a manual is stale, by inventory position.
    reasons: BTreeMap<usize, String>,
    /// Digest of every prerequisite, keyed as the stamp records it.
    inputs: BTreeMap<String, String>,
    /// A published set was compared against.  Without one every manual is
    /// stale for that reason alone, which is an ordinary first build.
    compared: bool,
    /// `info/dir` is missing or empty.
    index_stale: bool,
    /// Files in the published directory that no publish writes.
    foreign: Vec<String>,
}

impl<'a> InfoPlan<'a> {
    /// Nothing would change in the published directory.
    fn is_noop(&self) -> bool {
        !self.freshness.contains(&Freshness::Stale) && !self.index_stale && self.foreign.is_empty()
    }

    fn recompiled(&self) -> impl Iterator<Item = usize> + '_ {
        self.freshness
            .iter()
            .enumerate()
            .filter_map(|(index, freshness)| (*freshness == Freshness::Stale).then_some(index))
    }

    fn unverified(&self) -> usize {
        self.freshness
            .iter()
            .filter(|freshness| **freshness == Freshness::Unverified)
            .count()
    }

    /// The Org export runs only for a manual that is compiled again.
    fn exports_org(&self) -> bool {
        self.manuals
            .iter()
            .zip(&self.freshness)
            .any(|(manual, freshness)| manual.is_exported() && *freshness == Freshness::Stale)
    }
}

/// Decide what `selection` does with the published set in `output`.  Reads the
/// tree and writes nothing.
fn plan<'a>(
    manuals: &'a [Manual],
    docs: &Path,
    repo: &Path,
    output: &Path,
    selection: InfoSelection,
    version: Option<&str>,
) -> Result<InfoPlan<'a>> {
    let published = match selection {
        InfoSelection::All => None,
        InfoSelection::Stale => published_inputs(output, &manifest(manuals)),
    };
    let mut prerequisites = Prerequisites::new(docs, repo, version);
    let mut plan = InfoPlan {
        manuals,
        freshness: Vec::with_capacity(manuals.len()),
        reasons: BTreeMap::new(),
        inputs: BTreeMap::new(),
        compared: published.is_some(),
        index_stale: false,
        foreign: Vec::new(),
    };
    for manual in manuals {
        let inputs = prerequisites.inputs(manual)?;
        let digests = inputs
            .iter()
            .map(|input| prerequisites.digest(input))
            .collect::<Result<Vec<_>>>()?;
        for (input, digest) in inputs.iter().zip(&digests) {
            if let Some(digest) = digest {
                plan.inputs.insert(input_key(repo, input), digest.clone());
            }
        }
        let index = plan.freshness.len();
        let (freshness, reason) = match &published {
            None => (Freshness::Stale, None),
            Some(published) => compare(
                published,
                &inputs,
                &digests,
                &output.join(manual.info_file()),
                repo,
            ),
        };
        plan.freshness.push(freshness);
        if let Some(reason) = reason {
            plan.reasons.insert(index, reason);
        }
    }
    if published.is_some() {
        plan.index_stale = !is_nonempty_file(&output.join("dir"));
        plan.foreign = foreign_files(output, manuals)?;
    }
    Ok(plan)
}

/// A published manual against the prerequisites in the tree.  The reason names
/// the first prerequisite that is not the recorded one.
fn compare(
    published: &BTreeMap<String, String>,
    inputs: &[Input],
    digests: &[Option<String>],
    file: &Path,
    repo: &Path,
) -> (Freshness, Option<String>) {
    if !is_nonempty_file(file) {
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        return (
            Freshness::Stale,
            Some(format!("{} is not published", name.unwrap_or_default())),
        );
    }
    let mut unverified = false;
    for (input, digest) in inputs.iter().zip(digests) {
        let Some(digest) = digest else {
            unverified = true;
            continue;
        };
        let key = input_key(repo, input);
        if published.get(&key) != Some(digest) {
            let change = if published.contains_key(&key) {
                "changed"
            } else {
                "is a new prerequisite"
            };
            return (
                Freshness::Stale,
                Some(format!("{} {change}", describe(repo, input))),
            );
        }
    }
    (
        if unverified {
            Freshness::Unverified
        } else {
            Freshness::Current
        },
        None,
    )
}

fn manifest(manuals: &[Manual]) -> String {
    let mut manifest = String::new();
    for manual in manuals {
        manifest.push_str(&manual.info_file());
        manifest.push('\n');
    }
    manifest
}

/// The digests the published set was built from, when `output` holds a
/// complete set for this inventory.  Anything else -- no directory, a manifest
/// from another inventory, a missing or unreadable stamp -- leaves nothing to
/// compare against, and every manual is compiled again.
fn published_inputs(output: &Path, expected_manifest: &str) -> Option<BTreeMap<String, String>> {
    if fs::read_to_string(output.join(MANIFEST)).ok()? != expected_manifest {
        return None;
    }
    parse_inputs(&fs::read_to_string(output.join(INPUTS)).ok()?)
}

/// `sha256sum` line format under a version header, sorted by key.
fn inputs_text(inputs: &BTreeMap<String, String>) -> String {
    let mut text = String::from(INPUTS_HEADER);
    text.push('\n');
    for (key, digest) in inputs {
        let _ = writeln!(text, "{digest}  {key}");
    }
    text
}

/// `None` for any other schema or a line that is not a digest and a key.
fn parse_inputs(text: &str) -> Option<BTreeMap<String, String>> {
    let mut lines = text.lines();
    if lines.next()? != INPUTS_HEADER {
        return None;
    }
    let mut inputs = BTreeMap::new();
    for line in lines {
        let (digest, key) = line.split_once("  ")?;
        let digest_is_valid = digest == ABSENT
            || (digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        if !digest_is_valid
            || key.is_empty()
            || inputs.insert(key.to_owned(), digest.to_owned()).is_some()
        {
            return None;
        }
    }
    Some(inputs)
}

fn is_nonempty_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

/// The published directory holds exactly the files a publish writes.
fn foreign_files(output: &Path, manuals: &[Manual]) -> Result<Vec<String>> {
    let expected: BTreeSet<String> = manuals
        .iter()
        .flat_map(|manual| {
            std::iter::once(manual.info_file()).chain(manual.assets.iter().filter_map(|asset| {
                asset
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            }))
        })
        .chain(["dir".to_owned(), MANIFEST.to_owned(), INPUTS.to_owned()])
        .collect();
    let mut foreign = Vec::new();
    for entry in fs::read_dir(output)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !expected.contains(&name) {
            foreign.push(name);
        }
    }
    foreign.sort();
    Ok(foreign)
}

/// What a real build changes when it is not a no-op.  A first build compiles
/// everything and needs no list; a partial one says what selected each manual.
fn print_rebuilds(plan: &InfoPlan<'_>) {
    let recompiled: Vec<usize> = plan.recompiled().collect();
    if plan.compared && !recompiled.is_empty() {
        println!(
            "  INFO  recompiling {} of {} manuals",
            recompiled.len(),
            plan.manuals.len()
        );
        for index in recompiled.iter().take(MAX_LISTED) {
            println!(
                "    - {}: {}",
                plan.manuals[*index].name, plan.reasons[index]
            );
        }
        if recompiled.len() > MAX_LISTED {
            println!("    ... {} more", recompiled.len() - MAX_LISTED);
        }
    }
    if plan.index_stale {
        println!("  INFO  regenerating the directory index");
    }
    for name in plan.foreign.iter().take(MAX_LISTED) {
        println!("  INFO  removing {name} from the published set");
    }
    if plan.foreign.len() > MAX_LISTED {
        println!("    ... {} more", plan.foreign.len() - MAX_LISTED);
    }
}

fn describe_dry_run(plan: &InfoPlan<'_>, binary: &Path) {
    if plan.is_noop() {
        let unverified = plan.unverified();
        let note = if unverified == 0 {
            String::new()
        } else {
            format!("; {unverified} include emacsver.texi, whose value --dry-run does not query")
        };
        println!(
            "  INFO  {} manuals and info/dir are up to date{note}",
            plan.manuals.len()
        );
        return;
    }
    let export = if plan.exports_org() {
        format!("export Org manuals with {}; ", binary.display())
    } else {
        String::new()
    };
    println!(
        "  {export}compile {} unsplit manuals with makeinfo/install-info",
        plan.recompiled().count()
    );
}

/// A prerequisite of an Info manual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Input {
    /// A file by absolute path.
    File(PathBuf),
    /// The generated `emacsver.texi`: the tracked template with the editor's
    /// version, as `doc-emacsver` writes it.
    EmacsVersion,
}

/// How the stamp names a prerequisite: its repository-relative path, so a
/// stamp stays valid when the tree is copied elsewhere.
fn input_key(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => EMACSVER.to_owned(),
        Input::File(path) => repository_relative(repo, path),
    }
}

fn describe(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => "emacsver.texi (emacs-version)".to_owned(),
        Input::File(path) => repository_relative(repo, path),
    }
}

fn repository_relative(repo: &Path, path: &Path) -> String {
    path.strip_prefix(repo)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// A file a Texinfo source reads while makeinfo turns it into Info.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reference {
    /// `@include` and `@verbatiminclude`.
    Include(String),
    /// Info output inserts FILENAME.txt verbatim for `@image{FILENAME}` when
    /// that file is on the include path (Texinfo, "Image Syntax"; texi2any's
    /// `txt_image_text`).
    ImageText(String),
}

fn texinfo_references(text: &str) -> Vec<Reference> {
    let mut references = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        for directive in ["@include", "@verbatiminclude"] {
            if let Some(rest) = line.strip_prefix(directive)
                && rest.starts_with(char::is_whitespace)
            {
                references.push(Reference::Include(first_argument(rest.trim()).to_owned()));
            }
        }
        for (at, _) in line.match_indices("@image{") {
            let argument = line[at + "@image{".len()..].trim_start();
            let name = argument.split([',', '}', '\t', ' ']).next().unwrap_or("");
            if !name.is_empty() {
                references.push(Reference::ImageText(format!("{name}.txt")));
            }
        }
    }
    references
}

/// A file an Org source reads while the editor exports it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum OrgReference {
    /// A `#+setupfile:` or `#+include:` target.
    File(String),
    /// `#+texinfo: @include`, which the export copies into the Texinfo file.
    Include(String),
}

fn org_references(text: &str) -> Vec<OrgReference> {
    let mut references = Vec::new();
    for line in text.lines() {
        let Some((keyword, rest)) = line
            .trim_start()
            .strip_prefix("#+")
            .and_then(|rest| rest.split_once(':'))
        else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() {
            continue;
        }
        match keyword.to_ascii_lowercase().as_str() {
            "setupfile" | "include" => {
                references.push(OrgReference::File(first_argument(rest).to_owned()))
            }
            "texinfo" => {
                if let Some(rest) = rest.strip_prefix("@include")
                    && rest.starts_with(char::is_whitespace)
                {
                    references.push(OrgReference::Include(
                        first_argument(rest.trim()).to_owned(),
                    ));
                }
            }
            _ => {}
        }
    }
    references
}

/// The first argument of a directive: up to the next whitespace, or a quoted
/// name.
fn first_argument(rest: &str) -> &str {
    let trimmed = rest.trim_start();
    if let Some(quoted) = trimmed.strip_prefix('"') {
        quoted.split('"').next().unwrap_or("")
    } else {
        trimmed.split(char::is_whitespace).next().unwrap_or("")
    }
}

/// makeinfo's `@include` search list for one compilation.  texi2any looks in
/// the working directory first and then in each `-I` directory in order
/// (`locate_include_file`); the first `-I` directory is the stage's private
/// `generated/`, which holds only files it writes itself.
struct IncludePath {
    working: PathBuf,
    emacs: PathBuf,
    misc: PathBuf,
}

impl IncludePath {
    fn new(docs: &Path, working: &Path) -> Self {
        Self {
            working: working.to_path_buf(),
            emacs: docs.join("emacs"),
            misc: docs.join("misc"),
        }
    }

    /// The prerequisite an include argument names.  An absolute path, or one
    /// with a `.` or `..` component, is used as it stands and not searched for.
    fn resolve(&self, name: &str) -> Input {
        let name = name.trim_matches('"');
        let local = self.working.join(name);
        let searched = !Path::new(name).is_absolute()
            && !name.split('/').any(|part| part == "." || part == "..");
        if !searched || local.exists() {
            return Input::File(local);
        }
        if name == "emacsver.texi" {
            return Input::EmacsVersion;
        }
        for directory in [&self.emacs, &self.misc] {
            let candidate = directory.join(name);
            if candidate.exists() {
                return Input::File(candidate);
            }
        }
        // A prerequisite makeinfo cannot find either.  It is recorded as
        // absent, so a file that appears later is a change.
        Input::File(local)
    }
}

/// Reads each prerequisite once per run and shares it across the manuals.
struct Prerequisites<'a> {
    docs: &'a Path,
    repo: &'a Path,
    /// `emacs-version` of the editor that compiles the manuals.  `--dry-run`
    /// asks no editor and leaves it unset.
    version: Option<&'a str>,
    template: Option<String>,
    files: BTreeMap<PathBuf, Scanned>,
}

struct Scanned {
    digest: String,
    texinfo: Vec<Reference>,
    org: Vec<OrgReference>,
}

impl<'a> Prerequisites<'a> {
    fn new(docs: &'a Path, repo: &'a Path, version: Option<&'a str>) -> Self {
        Self {
            docs,
            repo,
            version,
            template: None,
            files: BTreeMap::new(),
        }
    }

    /// Everything a manual's published file is built from: what GNU lists as
    /// the prerequisites of `foo.info`.
    fn inputs(&mut self, manual: &Manual) -> Result<Vec<Input>> {
        let path = IncludePath::new(self.docs, &manual.directory());
        let mut inputs = match &manual.source {
            ManualSource::Texi(source) => self.texi_inputs(source, &path)?,
            ManualSource::Org(org) => {
                let mut inputs = self.org_inputs(org)?;
                inputs.push(Input::File(self.repo.join(ORG_EXPORTER)));
                inputs
            }
        };
        // GNU's general doc/misc rule gives every manual there these two,
        // whatever it includes (doc/misc/Makefile.in:155).
        if manual.directory() == self.docs.join("misc") {
            inputs.push(Input::File(self.docs.join("misc/doclicense.texi")));
            inputs.push(Input::File(self.docs.join("emacs/docstyle.texi")));
        }
        inputs.extend(manual.assets.iter().cloned().map(Input::File));
        inputs.sort();
        inputs.dedup();
        Ok(inputs)
    }

    /// `source` and every file it reads, following `@include` recursively.
    fn texi_inputs(&mut self, source: &Path, path: &IncludePath) -> Result<Vec<Input>> {
        let mut inputs = vec![Input::File(source.to_owned())];
        let mut pending = vec![source.to_owned()];
        while let Some(file) = pending.pop() {
            let references = self.scan(&file)?.texinfo.clone();
            for reference in references {
                let (included_texinfo, name) = match reference {
                    Reference::Include(name) => (true, name),
                    Reference::ImageText(name) => (false, name),
                };
                let input = path.resolve(&name);
                if let Input::File(read) = &input {
                    self.scan(read)?;
                    // Only an included Texinfo file is read for more references.
                    if included_texinfo && !pending.contains(read) {
                        pending.push(read.clone());
                    }
                }
                if !inputs.contains(&input) {
                    inputs.push(input);
                }
            }
        }
        Ok(inputs)
    }

    /// The Org source, every file it reads while exporting, and the Texinfo
    /// files its `@include` directives reach.  GNU's prerequisites for these
    /// are `org_template` and the setup-file rule (doc/misc/Makefile.in:249-265).
    fn org_inputs(&mut self, org: &Path) -> Result<Vec<Input>> {
        let mut inputs = Vec::new();
        let mut pending = vec![org.to_owned()];
        while let Some(file) = pending.pop() {
            if inputs.contains(&Input::File(file.clone())) {
                continue;
            }
            let references = self.scan(&file)?.org.clone();
            inputs.push(Input::File(file.clone()));
            let Some(directory) = file.parent() else {
                continue;
            };
            let path = IncludePath::new(self.docs, directory);
            for reference in references {
                match reference {
                    OrgReference::Include(name) => match path.resolve(&name) {
                        Input::EmacsVersion => inputs.push(Input::EmacsVersion),
                        Input::File(included) => inputs.extend(self.texi_inputs(&included, &path)?),
                    },
                    OrgReference::File(name) => {
                        let target = directory.join(name);
                        // The exporter reads an included Org file itself.
                        if target
                            .extension()
                            .is_some_and(|extension| extension == "org")
                        {
                            pending.push(target);
                        } else {
                            inputs.extend(self.texi_inputs(&target, &path)?);
                        }
                    }
                }
            }
        }
        inputs.sort();
        inputs.dedup();
        Ok(inputs)
    }

    /// The digest of a prerequisite.  `None` is `emacsver.texi` with no editor
    /// asked for its version.
    fn digest(&mut self, input: &Input) -> Result<Option<String>> {
        match input {
            Input::File(path) => Ok(Some(self.scan(path)?.digest.clone())),
            Input::EmacsVersion => {
                let Some(version) = self.version else {
                    return Ok(None);
                };
                let template = match &self.template {
                    Some(template) => template.clone(),
                    None => {
                        let template = fs::read_to_string(self.docs.join(EMACSVER_TEMPLATE))?;
                        self.template = Some(template.clone());
                        template
                    }
                };
                Ok(Some(sha256_hex(
                    render_version(&template, version).as_bytes(),
                )))
            }
        }
    }

    fn scan(&mut self, path: &Path) -> Result<&Scanned> {
        if !self.files.contains_key(path) {
            let scanned = match fs::read(path) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    Scanned {
                        digest: sha256_hex(&bytes),
                        texinfo: texinfo_references(&text),
                        org: org_references(&text),
                    }
                }
                // Not in the tree: the file of a conditional `@include`, or an
                // image without a text rendering.
                Err(err) if err.kind() == io::ErrorKind::NotFound => Scanned {
                    digest: ABSENT.to_owned(),
                    texinfo: Vec::new(),
                    org: Vec::new(),
                },
                Err(err) => return Err(format!("read {}: {err}", path.display()).into()),
            };
            self.files.insert(path.to_owned(), scanned);
        }
        Ok(&self.files[path])
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Compile and index every artifact before replacing the installed tree.  A
/// manual the plan keeps is carried over from `destination` as it was published.
fn compile_and_publish(
    manuals: &[Manual],
    generated: &Path,
    docs: &Path,
    output: &Path,
    destination: &Path,
    plan: &InfoPlan<'_>,
    tools: &Texinfo,
) -> Result<()> {
    fs::create_dir(output)?;
    for (manual, freshness) in manuals.iter().zip(&plan.freshness) {
        let file = output.join(manual.info_file());
        match freshness {
            Freshness::Stale => {
                compile_manual(manual, generated, docs, &file, &tools.makeinfo)?;
                if fs::metadata(&file)?.len() == 0 {
                    return Err(
                        format!("makeinfo produced an empty manual: {}", file.display()).into(),
                    );
                }
            }
            // Only --dry-run leaves a version unchecked, and it never publishes.
            Freshness::Current | Freshness::Unverified => {
                let published = destination.join(manual.info_file());
                fs::copy(&published, &file)
                    .map_err(|error| format!("carry over {}: {error}", published.display()))?;
            }
        }
        checked(
            texinfo_command(&tools.install_info)?
                .arg("--dir-file")
                .arg(output.join("dir"))
                .arg(&file),
            &format!("index Info manual {}", manual.name),
        )?;
        for asset in &manual.assets {
            fs::copy(
                asset,
                output.join(asset.file_name().ok_or("manual asset has no basename")?),
            )?;
        }
    }
    if fs::metadata(output.join("dir"))?.len() == 0 {
        return Err("install-info produced an empty directory index".into());
    }
    fs::write(output.join(MANIFEST), manifest(manuals))?;
    fs::write(output.join(INPUTS), inputs_text(&plan.inputs))?;
    publish(output, destination)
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
        fs::rename(output, &old)?;
    }
    if let Err(error) = fs::rename(staged, output) {
        if had_old && let Err(restore_error) = fs::rename(&old, output) {
            let retained = backup.keep().join("info");
            return Err(format!("could not publish Info manuals: {error}; could not restore previous set: {restore_error}; previous manuals retained at {}", retained.display()).into());
        }
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A_TEXI: &str = "\\input texinfo\n@setfilename a.info\n@dircategory Fixture\n@direntry\n* A: (a). Manual A.\n@end direntry\n@include docstyle.texi\n@include emacsver.texi\n@include windows.texi\n@include nested.texi\n@node Top\n@top A\nVersion @value{EMACSVER}. @image{hierarchy}\n@bye\n";
    const B_TEXI: &str = "\\input texinfo\n@setfilename b.info\n@dircategory Fixture\n@direntry\n* B: (b). Manual B.\n@end direntry\n@include docstyle.texi\n@ifset standalone\n@include optional.texi\n@end ifset\n@node Top\n@top B\n@bye\n";
    const ORG: &str = "#+title: Fixture\n#+setupfile: org-setup.org\n#+texinfo: @include doclicense.texi\n* Intro\nHello.\n";
    /// What the editor writes for `ORG`.
    const EXPORTED_ORG: &str = "\\input texinfo\n@setfilename org.info\n@dircategory Fixture\n@direntry\n* Org: (org). Manual Org.\n@end direntry\n@include doclicense.texi\n@node Top\n@top Org\nHello.\n@bye\n";
    const INVENTORY: &str = "a.info\nb.info\norg.info\n";
    /// doc/misc/Makefile.in:189-190 (`need_emacsver`), plus the three
    /// principal manuals, whose source lists name `emacsver.texi`.
    const GNU_EMACSVER_MANUALS: [&str; 16] = [
        "calc",
        "cl",
        "dired-x",
        "efaq",
        "efaq-w32",
        "erc",
        "forms",
        "ido",
        "newsticker",
        "reftex",
        "remember",
        "use-package",
        "woman",
        "emacs",
        "elisp",
        "eintr",
    ];

    fn put(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// A documentation tree laid out like the repository's: two Texinfo
    /// manuals and one exported from Org.  `a` reaches a file through two
    /// includes, the version file, a file named like one in another manual's
    /// directory and an image text; `b` has a conditional include whose file
    /// is absent.
    struct Fixture(tempfile::TempDir);

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let docs = root.path().join("docs");
            put(
                &docs.join("emacs/emacsver.texi.in"),
                "@set EMACSVER @version@\n",
            );
            put(&docs.join("emacs/docstyle.texi"), "@c document style\n");
            put(
                &docs.join("emacs/windows.texi"),
                "The Emacs manual's chapter.\n",
            );
            put(&docs.join("emacs/gpl.texi"), "General Public License.\n");
            put(&docs.join("misc/doclicense.texi"), "License.\n");
            put(
                &docs.join("misc/windows.texi"),
                "The manual's own chapter.\n",
            );
            put(&docs.join("misc/deep.texi"), "Deep.\n");
            put(
                &docs.join("misc/nested.texi"),
                "@c nested\n@include deep.texi\n",
            );
            put(&docs.join("misc/hierarchy.txt"), "hierarchy as text\n");
            put(&docs.join("misc/a.texi"), A_TEXI);
            put(&docs.join("misc/b.texi"), B_TEXI);
            put(&docs.join("misc/org.org"), ORG);
            put(&docs.join("misc/org-setup.org"), "#+options: toc:nil\n");
            put(
                &root.path().join("lisp/org/ox-texinfo.el"),
                ";; ox-texinfo\n",
            );
            Self(root)
        }

        fn repo(&self) -> &Path {
            self.0.path()
        }

        fn docs(&self) -> PathBuf {
            self.repo().join("docs")
        }

        fn output(&self) -> PathBuf {
            self.repo().join("info")
        }

        fn plan<'a>(
            &self,
            manuals: &'a [Manual],
            selection: InfoSelection,
            version: Option<&str>,
        ) -> InfoPlan<'a> {
            plan(
                manuals,
                &self.docs(),
                self.repo(),
                &self.output(),
                selection,
                version,
            )
            .unwrap()
        }

        fn recompiled(&self, plan: &InfoPlan<'_>) -> Vec<String> {
            plan.recompiled()
                .map(|index| plan.manuals[index].name.clone())
                .collect()
        }

        /// A first build of every manual, with the editor's export and version
        /// file standing in for the editor.
        fn publish_all(&self, version: &str) {
            let manuals = inventory(&self.docs(), INVENTORY).unwrap();
            let plan = self.plan(&manuals, InfoSelection::All, Some(version));
            self.publish(&plan, version);
        }

        fn publish(&self, plan: &InfoPlan<'_>, version: &str) {
            let generated = self.repo().join("generated");
            put(
                &generated.join("emacsver.texi"),
                &render_version("@set EMACSVER @version@\n", version),
            );
            put(&generated.join("org.texi"), EXPORTED_ORG);
            compile_and_publish(
                plan.manuals,
                &generated,
                &self.docs(),
                &self.repo().join("stage"),
                &self.output(),
                plan,
                &host_tools().unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn info_inventory_matches_gnu_release_targets() {
        let all = inventory(Path::new("docs"), INFO_FILES).unwrap();
        assert_eq!(all.len(), 66);
        assert_eq!(
            all.iter().find(|m| m.name == "ccmode").unwrap().source,
            ManualSource::Texi(Path::new("docs/misc/cc-mode.texi").to_path_buf())
        );
        assert_eq!(
            all.iter().find(|m| m.name == "info").unwrap().source,
            ManualSource::Texi(Path::new("docs/misc/info.texi").to_path_buf())
        );
        assert_eq!(
            all.iter().find(|m| m.name == "semantic").unwrap().source,
            ManualSource::Texi(Path::new("docs/misc/semantic.texi").to_path_buf())
        );
        assert_eq!(
            all.iter().find(|m| m.name == "gnus").unwrap().source,
            ManualSource::Texi(Path::new("docs/misc/gnus.texi").to_path_buf())
        );
        let exported: Vec<&str> = all
            .iter()
            .filter(|manual| manual.is_exported())
            .map(|manual| manual.name.as_str())
            .collect();
        assert_eq!(exported, ["modus-themes", "org"]);
    }

    #[test]
    fn prerequisites_follow_includes_as_makeinfo_resolves_them() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut prerequisites = Prerequisites::new(&docs, fixture.repo(), Some("31.1"));
        let inputs = |name: &str, prerequisites: &mut Prerequisites| -> BTreeSet<Input> {
            let manual = manuals.iter().find(|manual| manual.name == name).unwrap();
            prerequisites.inputs(manual).unwrap().into_iter().collect()
        };

        let a = inputs("a", &mut prerequisites);
        for expected in [
            "docs/misc/a.texi",
            // The working directory precedes the -I directories.
            "docs/misc/windows.texi",
            "docs/misc/nested.texi",
            // Reached through nested.texi.
            "docs/misc/deep.texi",
            // GNU's general rule, whatever a manual includes.
            "docs/misc/doclicense.texi",
            "docs/emacs/docstyle.texi",
            // The text Info output inserts for the image.
            "docs/misc/hierarchy.txt",
        ] {
            assert!(
                a.contains(&Input::File(fixture.repo().join(expected))),
                "{expected} is a prerequisite of a: {a:?}"
            );
        }
        assert!(a.contains(&Input::EmacsVersion), "{a:?}");
        assert!(!a.contains(&Input::File(fixture.docs().join("emacs/windows.texi"))));

        let b = inputs("b", &mut prerequisites);
        assert!(b.contains(&Input::File(fixture.docs().join("misc/b.texi"))));
        assert!(!b.contains(&Input::EmacsVersion), "{b:?}");

        let org = inputs("org", &mut prerequisites);
        for expected in [
            "docs/misc/org.org",
            // doc/misc/Makefile.in:261-265: foo.texi depends on foo-setup.org.
            "docs/misc/org-setup.org",
            // doc/misc/Makefile.in:250.
            "lisp/org/ox-texinfo.el",
            // `#+texinfo: @include doclicense.texi` in the Org source.
            "docs/misc/doclicense.texi",
            "docs/emacs/docstyle.texi",
        ] {
            assert!(
                org.contains(&Input::File(fixture.repo().join(expected))),
                "{expected} is a prerequisite of org: {org:?}"
            );
        }
    }

    #[test]
    fn an_include_resolves_from_the_working_directory_then_the_include_path() {
        let fixture = Fixture::new();
        let path = IncludePath::new(&fixture.docs(), &fixture.docs().join("misc"));
        assert_eq!(
            path.resolve("windows.texi"),
            Input::File(fixture.docs().join("misc/windows.texi"))
        );
        assert_eq!(
            path.resolve("docstyle.texi"),
            Input::File(fixture.docs().join("emacs/docstyle.texi"))
        );
        assert_eq!(path.resolve("emacsver.texi"), Input::EmacsVersion);
        // Not in the tree: recorded where makeinfo looked for it.
        assert_eq!(
            path.resolve("optional.texi"),
            Input::File(fixture.docs().join("misc/optional.texi"))
        );
        // texi2any's locate_include_file uses such a path as it stands.
        assert_eq!(
            path.resolve("./windows.texi"),
            Input::File(fixture.docs().join("misc/./windows.texi"))
        );
    }

    #[test]
    fn texinfo_and_org_references_are_read_from_directive_lines() {
        let references = texinfo_references(
            "@include plain.texi @c trailing comment\n   @verbatiminclude quoted.txt\n@example\n@image{hierarchy, 2in, alt}\n@image{ spaced }\n@end example\n",
        );
        assert_eq!(
            references,
            [
                Reference::Include("plain.texi".to_owned()),
                Reference::Include("quoted.txt".to_owned()),
                Reference::ImageText("hierarchy.txt".to_owned()),
                Reference::ImageText("spaced.txt".to_owned()),
            ]
        );

        let references = org_references(
            "#+SETUPFILE: \"org setup.org\"\n#+include: extra.org src\n#+Texinfo: @include doclicense.texi\n#+texinfo: @noindent\n#+title: not a file\n#+include:\n",
        );
        assert_eq!(
            references,
            [
                OrgReference::File("org setup.org".to_owned()),
                OrgReference::File("extra.org".to_owned()),
                OrgReference::Include("doclicense.texi".to_owned()),
            ]
        );
        assert_eq!(
            first_argument("\"two words.org\" minlevel=1"),
            "two words.org"
        );
    }

    /// The stage must never open a frame.  An editor started without batch
    /// mode sits in the event loop, and the build never returns.
    #[test]
    fn the_editor_always_runs_in_batch_mode() {
        let args: Vec<_> = editor_command(
            Path::new("neomacs"),
            Path::new("runtime"),
            Path::new("docs"),
        )
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        assert_eq!(args, ["--batch", "-Q"]);
    }

    #[test]
    fn without_a_published_set_every_manual_is_compiled() {
        let fixture = Fixture::new();
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
        assert!(!plan.compared);
        assert!(plan.exports_org());
        for key in [
            "docs/misc/a.texi",
            "docs/misc/hierarchy.txt",
            "lisp/org/ox-texinfo.el",
            EMACSVER,
        ] {
            assert!(plan.inputs.contains_key(key), "{key} is not recorded");
        }
    }

    #[test]
    fn an_unchanged_tree_recompiles_nothing() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(plan.is_noop());
        assert_eq!(
            plan.freshness,
            [Freshness::Current, Freshness::Current, Freshness::Current]
        );
        assert!(!plan.exports_org());
    }

    #[test]
    fn bootstrap_clean_compiles_every_manual_of_a_published_set() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
        assert!(plan.exports_org());
    }

    #[test]
    fn only_the_manuals_whose_prerequisites_changed_are_recompiled() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let misc = fixture.docs().join("misc");

        put(
            &misc.join("b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        assert_eq!(plan.reasons[&1], "docs/misc/b.texi changed");
        assert!(!plan.exports_org());
        fixture.publish(&plan, "31.1");
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );

        // Reached through nested.texi.
        put(&misc.join("deep.texi"), "Deep, edited.\n");
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["a"]
        );

        // A prerequisite the export reaches from the Org source.
        put(&misc.join("doclicense.texi"), "License, edited.\n");
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["a", "b", "org"]
        );
    }

    #[test]
    fn a_new_editor_version_is_a_changed_emacsver_file() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.2"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(plan.reasons[&0], "emacsver.texi (emacs-version) changed");
    }

    #[test]
    fn without_the_editor_version_emacsver_manuals_are_left_unverified() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, None);
        assert_eq!(
            plan.freshness,
            [
                Freshness::Unverified,
                Freshness::Current,
                Freshness::Current
            ]
        );
        assert_eq!(plan.unverified(), 1);
        assert!(plan.is_noop());
        assert!(!plan.inputs.contains_key(EMACSVER));
    }

    #[test]
    fn a_manual_is_recompiled_when_its_prerequisite_or_published_file_is_missing() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();

        // `optional.texi` was absent when `b` was published.
        put(&fixture.docs().join("misc/optional.texi"), "Optional.\n");
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        assert_eq!(plan.reasons[&1], "docs/misc/optional.texi changed");
        fs::remove_file(fixture.docs().join("misc/optional.texi")).unwrap();

        fs::remove_file(fixture.output().join("a.info")).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(plan.reasons[&0], "a.info is not published");
    }

    #[test]
    fn a_stamp_beside_another_inventory_compiles_every_manual() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        fs::write(fixture.output().join(MANIFEST), "a.info\n").unwrap();
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
        assert!(!plan.compared);
    }

    #[test]
    fn a_stamp_that_is_missing_or_malformed_compiles_every_manual() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let digest = "0".repeat(64);
        for text in [
            "",
            "NEOMACS-INFO-INPUTS v2\n",
            "NEOMACS-INFO-INPUTS v1\nnot-a-digest  docs/misc/a.texi\n",
            "NEOMACS-INFO-INPUTS v1\nABSENT  docs/misc/a.texi\n",
            &format!("NEOMACS-INFO-INPUTS v1\n{digest}  \n"),
            &format!("NEOMACS-INFO-INPUTS v1\n{digest}  a\n{digest}  a\n"),
        ] {
            fs::write(fixture.output().join(INPUTS), text).unwrap();
            let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
            assert_eq!(
                fixture.recompiled(&plan),
                ["a", "b", "org"],
                "stamp {text:?} was accepted"
            );
            assert!(!plan.compared, "stamp {text:?} was accepted");
        }
        fs::remove_file(fixture.output().join(INPUTS)).unwrap();
        assert!(
            !fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .compared
        );
    }

    #[test]
    fn the_stamp_round_trips_every_prerequisite() {
        let digest = "0123456789abcdef".repeat(4);
        let inputs = BTreeMap::from([
            ("docs/misc/a.texi".to_owned(), digest.clone()),
            ("docs/misc/optional.texi".to_owned(), ABSENT.to_owned()),
            (EMACSVER.to_owned(), digest),
        ]);
        assert_eq!(parse_inputs(&inputs_text(&inputs)), Some(inputs));
        assert_eq!(
            parse_inputs(&inputs_text(&BTreeMap::new())),
            Some(BTreeMap::new())
        );
    }

    #[test]
    fn an_exported_manual_follows_its_org_sources_and_the_exporter() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();

        put(
            &fixture.docs().join("misc/org.org"),
            &ORG.replace("Hello", "Hello, edited"),
        );
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "docs/misc/org.org changed");
        assert!(plan.exports_org());
        fixture.publish(&plan, "31.1");

        put(
            &fixture.docs().join("misc/org-setup.org"),
            "#+options: toc:t\n",
        );
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "docs/misc/org-setup.org changed");
        fixture.publish(&plan, "31.1");

        // Each edit is published, so nothing else is stale: only the exporter
        // selects the manual here.
        put(
            &fixture.repo().join(ORG_EXPORTER),
            ";; ox-texinfo, edited\n",
        );
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "lisp/org/ox-texinfo.el changed");
        assert!(plan.exports_org());
    }

    #[test]
    fn a_missing_index_or_a_stray_file_republishes_without_recompiling() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();

        put(&fixture.output().join("notes.info"), "stray");
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(fixture.recompiled(&plan).is_empty());
        assert_eq!(plan.foreign, ["notes.info"]);
        assert!(!plan.is_noop());

        fs::remove_file(fixture.output().join("dir")).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(plan.index_stale);
        assert!(!plan.is_noop());

        // The plan keeps every manual, so no compiler is needed and the
        // sources are no longer read.
        fs::remove_dir_all(fixture.docs().join("misc")).unwrap();
        let mut tools = host_tools().unwrap();
        tools.makeinfo = OsString::from("no-such-makeinfo");
        compile_and_publish(
            &manuals,
            &fixture.repo().join("generated"),
            &fixture.docs(),
            &fixture.repo().join("stage"),
            &fixture.output(),
            &plan,
            &tools,
        )
        .unwrap();
        assert!(is_nonempty_file(&fixture.output().join("dir")));
        assert!(is_nonempty_file(&fixture.output().join("a.info")));
        assert!(!fixture.output().join("notes.info").exists());
    }

    #[test]
    fn a_partial_publish_carries_current_manuals_over() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let a = read(&fixture.output().join("a.info"));
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();

        put(
            &fixture.docs().join("misc/b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        fixture.publish(&plan, "31.1");

        assert_eq!(read(&fixture.output().join("a.info")), a);
        assert!(read(&fixture.output().join("b.info")).contains("B, edited"));
        assert!(read(&fixture.output().join("dir")).contains("B: (b)"));
        assert_eq!(read(&fixture.output().join(MANIFEST)), INVENTORY);
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    #[test]
    fn exported_texinfo_may_only_read_recorded_prerequisites() {
        let fixture = Fixture::new();
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let generated = fixture.repo().join("generated");

        // The export of the recorded Org source.
        put(&generated.join("org.texi"), EXPORTED_ORG);
        verify_exports(&manuals, &plan, &fixture.docs(), fixture.repo(), &generated).unwrap();

        // A source or exporter that starts including another file.
        put(
            &generated.join("org.texi"),
            &EXPORTED_ORG.replace("@include doclicense.texi", "@include gpl.texi"),
        );
        let error = verify_exports(&manuals, &plan, &fixture.docs(), fixture.repo(), &generated)
            .unwrap_err()
            .to_string();
        assert!(error.contains("docs/emacs/gpl.texi"), "{error}");
    }

    /// GNU maintains its extra dependencies by hand; the prerequisites here
    /// must cover them.  Absent ones are recorded too: `tramp.texi` guards
    /// `@include trampinst.texi` with `@ifset installchapter`, and ten images
    /// of the Lisp intro have no text rendering.  A text file appearing for one
    /// changes the Info output.
    #[test]
    fn prerequisites_cover_the_lists_gnu_maintains_by_hand() {
        let repo = crate::repository_root();
        let docs = repo.join("docs");
        let manuals = inventory(&docs, INFO_FILES).unwrap();
        let mut prerequisites = Prerequisites::new(&docs, &repo, Some("31.1"));
        let mut inputs = BTreeMap::new();
        for manual in &manuals {
            inputs.insert(manual.name.as_str(), prerequisites.inputs(manual).unwrap());
        }
        let has = |manual: &str, relative: &str| {
            assert!(
                inputs[manual].contains(&Input::File(repo.join(relative))),
                "{manual} does not read {relative}"
            );
        };

        for name in GNU_EMACSVER_MANUALS {
            assert!(
                inputs[name].contains(&Input::EmacsVersion),
                "{name} includes emacsver.texi"
            );
        }
        // doc/misc/Makefile.in:155: the general rule.
        for manual in &manuals {
            if manual.directory() == docs.join("misc") {
                has(&manual.name, "docs/misc/doclicense.texi");
                has(&manual.name, "docs/emacs/docstyle.texi");
            }
        }
        // doc/misc/Makefile.in:195-197 and 234: the extras.
        has("gnus", "docs/misc/gnus-faq.texi");
        has("semantic", "docs/misc/sem-user.texi");
        has("tramp", "docs/misc/trampver.texi");
        // doc/misc/Makefile.in:250 and 261-265: the exported manuals.
        for name in ["org", "modus-themes"] {
            has(name, &format!("docs/misc/{name}.org"));
            has(name, ORG_EXPORTER);
        }
        has("org", "docs/misc/org-setup.org");
        // What the extras for gnus.info do not name.
        has("gnus", "docs/misc/emacs-mime.texi");
        // The text Info output inserts for the image.
        has("elisp", "docs/lispref/elisp_type_hierarchy.txt");

        let mut absent = BTreeSet::new();
        for input in inputs.values().flatten() {
            // A stamp names a prerequisite by its repository path.
            let key = input_key(&repo, input);
            assert!(!key.starts_with('/'), "{} is outside the repository", key);
            if prerequisites.digest(input).unwrap().as_deref() == Some(ABSENT) {
                absent.insert(key);
            }
        }
        assert_eq!(absent.len(), 11, "{absent:?}");
        for name in [
            "cons-1", "cons-2", "cons-2a", "cons-3", "cons-4", "cons-5", "drawers", "lambda-1",
            "lambda-2", "lambda-3",
        ] {
            assert!(
                absent.remove(&format!("docs/lispintro/{name}.txt")),
                "{name}.txt is not an absent image text: {absent:?}"
            );
        }
        assert_eq!(
            absent,
            BTreeSet::from(["docs/misc/trampinst.texi".to_owned()])
        );
    }

    #[test]
    fn info_generation_handles_includes_version_encoding_and_index() {
        let tools = host_tools().unwrap();
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("fixture.texi");
        fs::write(root.path().join("emacsver.texi"), "@set EMACSVER 31.1\n").unwrap();
        fs::write(
            root.path().join("nested.texi"),
            "Version @value{EMACSVER}: café\n",
        )
        .unwrap();
        fs::write(&source, "\\input texinfo\n@setfilename fixture.info\n@documentencoding UTF-8\n@dircategory Fixture\n@direntry\n* Fixture: (fixture). Test manual.\n@end direntry\n@include emacsver.texi\n@node Top\n@top Fixture\n@include nested.texi\n@bye\n").unwrap();
        let output = root.path().join("info");
        fs::create_dir(&output).unwrap();
        fs::write(output.join("stale.info"), "old output").unwrap();
        let image = root.path().join("fixture.jpg");
        fs::write(&image, "image fixture").unwrap();
        let manuals = [Manual {
            name: "fixture".into(),
            source: ManualSource::Texi(source.clone()),
            assets: vec![image],
        }];
        let plan = plan(
            &manuals,
            root.path(),
            root.path(),
            &output,
            InfoSelection::All,
            Some("31.1"),
        )
        .unwrap();
        compile_and_publish(
            &manuals,
            root.path(),
            root.path(),
            &root.path().join("stage"),
            &output,
            &plan,
            &tools,
        )
        .unwrap();
        let text = read(&output.join("fixture.info"));
        assert!(text.contains("Node: Top"));
        assert!(!output.join("stale.info").exists());
        assert!(text.contains("Version 31.1: café"));
        assert_eq!(read(&output.join("fixture.jpg")), "image fixture");
        assert!(read(&output.join("dir")).contains("Fixture: (fixture)"));
        assert_eq!(read(&output.join(MANIFEST)), "fixture.info\n");
        // The stamp names the on-disk version file the include resolved to,
        // and the asset published beside the manual.
        assert_eq!(
            parse_inputs(&read(&output.join(INPUTS))),
            Some(BTreeMap::from([
                (
                    "emacsver.texi".to_owned(),
                    sha256_hex(b"@set EMACSVER 31.1\n")
                ),
                ("fixture.jpg".to_owned(), sha256_hex(b"image fixture")),
                (
                    "nested.texi".to_owned(),
                    sha256_hex("Version @value{EMACSVER}: café\n".as_bytes())
                ),
                (
                    "fixture.texi".to_owned(),
                    sha256_hex(&fs::read(&source).unwrap())
                ),
            ]))
        );
    }

    #[test]
    fn info_failed_compilation_does_not_replace_existing_manuals() {
        let tools = host_tools().unwrap();
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("info");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("elisp.info"), "existing manual").unwrap();
        let source = root.path().join("bad.texi");
        fs::write(&source, "\\input texinfo\n@setfilename bad.info\n@node Top\n@top Bad\n@include nonexistent-file.texi\n@bye\n").unwrap();
        let manuals = [Manual {
            name: "bad".into(),
            source: ManualSource::Texi(source),
            assets: Vec::new(),
        }];
        let plan = plan(
            &manuals,
            root.path(),
            root.path(),
            &old,
            InfoSelection::All,
            Some("31.1"),
        )
        .unwrap();
        assert!(
            compile_and_publish(
                &manuals,
                root.path(),
                root.path(),
                &root.path().join("stage"),
                &old,
                &plan,
                &tools
            )
            .is_err()
        );
        assert_eq!(read(&old.join("elisp.info")), "existing manual");
        assert!(!old.join("bad.info").exists());
        assert!(!old.join(INPUTS).exists());
    }

    #[test]
    fn info_failed_publish_restores_previous_directory() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("info");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("elisp.info"), "previous manual").unwrap();
        assert!(publish(&root.path().join("missing-stage"), &old).is_err());
        assert_eq!(read(&old.join("elisp.info")), "previous manual");
    }

    /// '@' at end of line is the Texinfo @NL command, and CRLF makes it '@\r'.
    /// macOS uses /bin/bash 3.2; the script must run there without bash 4.
    /// On Windows dev hosts the test runs `bash` from PATH, so it is Git Bash or WSL depending on PATH.
    #[test]
    fn info_manual_sources_use_lf_line_endings() {
        let repo = crate::repository_root();
        let script = repo.join("scripts/check-info-manual-eol.sh");
        let bash = manual_eol_bash();
        let listed = std::process::Command::new(&bash)
            .arg(&script)
            .arg("--list-entries")
            .current_dir(&repo)
            .output()
            .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
        assert!(
            listed.status.success(),
            "--list-entries failed: {}",
            String::from_utf8_lossy(&listed.stderr)
        );
        let expected = inventory_entry_list(&repo);
        assert_eq!(
            String::from_utf8(listed.stdout).unwrap(),
            expected,
            "check-info-manual-eol.sh --list-entries drifted from inventory()"
        );
        let sources = std::process::Command::new(&bash)
            .arg(&script)
            .arg("--list-sources")
            .current_dir(&repo)
            .output()
            .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
        assert!(
            sources.status.success(),
            "--list-sources failed: {}",
            String::from_utf8_lossy(&sources.stderr)
        );
        let source_list = String::from_utf8(sources.stdout).unwrap();
        for manual in inventory(&repo.join("docs"), INFO_FILES).unwrap() {
            for asset in &manual.assets {
                let rel = repo_rel(&repo, asset);
                assert!(
                    source_list.lines().any(|line| line == rel),
                    "walker omitted inventory asset {rel}"
                );
            }
        }
        let status = std::process::Command::new(&bash)
            .arg(&script)
            .current_dir(&repo)
            .status()
            .unwrap_or_else(|error| panic!("run {}: {error}", bash.display()));
        assert!(
            status.success(),
            "Info manual sources must have git attribute eol=lf ({})",
            script.display()
        );
    }

    fn manual_eol_bash() -> PathBuf {
        if cfg!(target_os = "macos") {
            PathBuf::from("/bin/bash")
        } else {
            PathBuf::from("bash")
        }
    }

    fn repo_rel(repo: &Path, path: &Path) -> String {
        let relative = path.strip_prefix(repo).unwrap_or(path);
        relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The paths the stage reads a manual from, as `--list-entries` prints
    /// them.  `generated` is the private directory `build` exports into.
    fn inventory_entry_list(repo: &Path) -> String {
        let mut listed = String::new();
        for manual in inventory(&repo.join("docs"), INFO_FILES).unwrap() {
            let source = match &manual.source {
                ManualSource::Texi(path) => repo_rel(repo, path),
                ManualSource::Org(_) => format!("generated/{}.texi", manual.name),
            };
            listed.push_str(&source);
            listed.push('\n');
        }
        listed
    }
}
