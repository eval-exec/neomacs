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

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::Result;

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

/// The host tools that compile a manual and index it.
struct Texinfo {
    makeinfo: OsString,
    install_info: OsString,
}

/// Explicit host-tool paths also support Windows' native `makeinfo.bat`
/// launcher and MSYS2's extensionless `makeinfo` Perl script.
fn host_tools() -> Result<Texinfo> {
    let invocation_dir = std::env::current_dir()?;
    let path_env = std::env::var_os("PATH");
    let msys2_roots = windows_msys2_roots(std::env::var_os("MSYS2_ROOT").as_deref());
    Ok(Texinfo {
        makeinfo: resolve_host_tool(
            std::env::var_os("MAKEINFO"),
            "makeinfo",
            &invocation_dir,
            path_env.as_deref(),
            &msys2_roots,
            cfg!(windows),
        ),
        install_info: resolve_host_tool(
            std::env::var_os("INSTALL_INFO"),
            "install-info",
            &invocation_dir,
            path_env.as_deref(),
            &msys2_roots,
            cfg!(windows),
        ),
    })
}

fn windows_msys2_roots(msys2_root_env: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(root) = msys2_root_env
        && !root.is_empty()
    {
        roots.push(PathBuf::from(root));
    }
    let default_root = PathBuf::from(r"C:\msys64");
    if !roots.iter().any(|r| r == &default_root) {
        roots.push(default_root);
    }
    roots
}

fn command_exists_on_path(
    command: &str,
    path_env: Option<&std::ffi::OsStr>,
    windows: bool,
) -> bool {
    let Some(path_env) = path_env else {
        return false;
    };
    let suffixes: &[&str] = if windows {
        &[".exe", ".bat", ".cmd", ""]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for suffix in suffixes {
            let candidate = dir.join(format!("{command}{suffix}"));
            if candidate.is_file() {
                return true;
            }
        }
    }
    false
}

fn detect_msys2_texinfo_tool(default: &str, msys2_roots: &[PathBuf]) -> Option<OsString> {
    for root in msys2_roots {
        let candidates: Vec<PathBuf> = match default {
            "makeinfo" => vec![
                root.join("mingw64").join("bin").join("makeinfo.bat"),
                root.join("mingw64").join("bin").join("makeinfo.exe"),
                root.join("usr").join("bin").join("makeinfo"),
            ],
            "install-info" => vec![
                root.join("mingw64").join("bin").join("install-info.exe"),
                root.join("usr").join("bin").join("install-info.exe"),
            ],
            _ => Vec::new(),
        };
        for candidate in candidates {
            if !candidate.is_file() {
                continue;
            }
            // An extensionless MSYS2 `makeinfo` script needs its sibling `perl.exe`.
            if default == "makeinfo"
                && candidate.extension().is_none()
                && !candidate
                    .parent()
                    .is_some_and(|dir| dir.join("perl.exe").is_file())
            {
                continue;
            }
            return Some(candidate.into_os_string());
        }
    }
    None
}

fn resolve_host_tool(
    env_override: Option<OsString>,
    default: &str,
    invocation_dir: &Path,
    path_env: Option<&std::ffi::OsStr>,
    msys2_roots: &[PathBuf],
    windows: bool,
) -> OsString {
    if let Some(tool) = env_override
        && !tool.is_empty()
    {
        let path = Path::new(&tool);
        // Preserve PATH lookup for command names; resolve explicit relative
        // paths before each child changes to its manual's source directory.
        return if path.is_relative() && path.components().count() > 1 {
            invocation_dir.join(path).into_os_string()
        } else {
            tool
        };
    }
    if windows
        && !command_exists_on_path(default, path_env, true)
        && let Some(detected) = detect_msys2_texinfo_tool(default, msys2_roots)
    {
        return detected;
    }
    OsString::from(default)
}

/// On Windows, an extensionless Texinfo script (such as MSYS2's
/// `C:\msys64\usr\bin\makeinfo`) cannot be executed directly by `CreateProcess`;
/// if a sibling `perl.exe` exists, invoke `perl.exe <script>` instead.
fn windows_perl_wrapper_for(program: &Path) -> Option<PathBuf> {
    if program.extension().is_some() || !program.is_file() {
        return None;
    }
    let perl = program.parent()?.join("perl.exe");
    perl.is_file().then_some(perl)
}

/// Give a Texinfo executable its sibling tools and DLLs without exposing that
/// directory to later compiler invocations (especially MinGW versus MSVC).
fn texinfo_command(program: &OsString) -> Result<Command> {
    texinfo_command_for(program, cfg!(windows))
}

fn texinfo_command_for(program: &OsString, windows: bool) -> Result<Command> {
    let program_path = Path::new(program);
    let mut command = if windows && let Some(perl) = windows_perl_wrapper_for(program_path) {
        let mut cmd = Command::new(perl);
        cmd.arg(program_path);
        cmd
    } else {
        Command::new(program)
    };
    if let Some(directory) = program_path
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
    /// The published manual was built from the prerequisites now in the tree.
    Current,
    /// No published manual, or anything that is not as its record says:
    /// compile again.
    Stale,
    /// Every file prerequisite matches and only `emacsver.texi` is unchecked,
    /// because no editor was asked for its version (`--dry-run`).
    Unverified,
}

/// What the next publish records for one manual.
#[derive(Debug)]
struct Recorded {
    /// Every prerequisite with its digest.  A digest a dry run cannot know is
    /// left out; a dry run never publishes.
    inputs: Vec<(Input, String)>,
    /// The references of the Texinfo an export generated, kept for the plan
    /// that follows.
    exports: Vec<Reference>,
    /// The files published for a manual the plan keeps, with the digest the
    /// plan verified.  The publish copies them, and copies what it verified.
    kept: Vec<(String, String)>,
}

/// What a build does with the published set.
#[derive(Debug)]
struct InfoPlan<'a> {
    manuals: &'a [Manual],
    /// Per manual, in inventory order.
    freshness: Vec<Freshness>,
    /// Why a manual is stale, by inventory position.
    reasons: BTreeMap<usize, String>,
    /// Per manual, in inventory order.
    recorded: Vec<Recorded>,
    /// A published set was compared against.  Without one every manual is
    /// stale for that reason alone, which is an ordinary first build.
    compared: bool,
    /// `info/dir` is missing, or not the file the last publish wrote.
    index_stale: bool,
    /// Files in the published directory that no publish writes.
    foreign: Vec<String>,
    /// The manuals, by inventory position, that read a Texinfo file an export
    /// generates, or name a file by an expression the planner cannot follow,
    /// which may be one.
    readers: BTreeSet<usize>,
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

    /// An exported manual is compiled again, so its Texinfo is made again.
    fn exports_org(&self) -> bool {
        self.manuals
            .iter()
            .zip(&self.freshness)
            .any(|(manual, freshness)| manual.is_exported() && *freshness == Freshness::Stale)
    }

    /// The export has to run: for a manual of its own that is compiled again,
    /// or for another manual that is compiled again and reads what it makes,
    /// or may read it through a name the planner cannot follow.  That file
    /// exists only while a build runs.
    fn needs_export(&self) -> bool {
        self.exports_org() || self.recompiled().any(|index| self.readers.contains(&index))
    }
}

/// Decide what `selection` does with the published set in `output`.  Reads the
/// tree and writes nothing.
fn plan<'a>(
    manuals: &'a [Manual],
    tree: Tree<'_>,
    output: &Path,
    selection: InfoSelection,
    version: Option<&str>,
) -> Result<InfoPlan<'a>> {
    let published = match selection {
        InfoSelection::All => None,
        InfoSelection::Stale => read_published(output, manuals),
    };
    let mut prerequisites = Prerequisites::new(tree, version, manuals);
    let mut plan = InfoPlan {
        manuals,
        freshness: Vec::with_capacity(manuals.len()),
        reasons: BTreeMap::new(),
        recorded: Vec::with_capacity(manuals.len()),
        compared: published.is_some(),
        index_stale: false,
        foreign: Vec::new(),
        readers: BTreeSet::new(),
    };
    for manual in manuals {
        let recorded = published
            .as_ref()
            .and_then(|published| published.manuals.get(&manual.name));
        let exports = recorded
            .map(|recorded| recorded.exports.as_slice())
            .unwrap_or(&[]);
        let inputs = prerequisites.inputs(manual, exports)?;
        let digests = inputs
            .iter()
            .map(|input| prerequisites.digest(input))
            .collect::<Result<Vec<_>>>()?;
        let index = plan.freshness.len();
        if inputs
            .iter()
            .any(|input| matches!(input, Input::Generated(_) | Input::Unresolved(_)))
        {
            plan.readers.insert(index);
        }
        let (freshness, reason, kept) = match recorded {
            None => (Freshness::Stale, None, Vec::new()),
            Some(recorded) => {
                let (freshness, reason) =
                    compare(recorded, &inputs, &digests, manual, output, tree.repo);
                let kept = kept_files(manual, recorded, freshness);
                (freshness, reason, kept)
            }
        };
        plan.freshness.push(freshness);
        if let Some(reason) = reason {
            plan.reasons.insert(index, reason);
        }
        plan.recorded.push(Recorded {
            inputs: inputs
                .into_iter()
                .zip(digests)
                .filter_map(|(input, digest)| digest.map(|digest| (input, digest)))
                .collect(),
            exports: exports.to_vec(),
            kept,
        });
    }
    if let Some(published) = &published {
        plan.index_stale = file_digest(&output.join("dir")).as_deref() != Some(&published.index);
        plan.foreign = foreign_files(output, manuals)?;
    }
    Ok(plan)
}

/// The files published for a manual the plan keeps, with the digests the plan
/// verified.
fn kept_files(
    manual: &Manual,
    recorded: &PublishedManual,
    freshness: Freshness,
) -> Vec<(String, String)> {
    if freshness == Freshness::Stale {
        return Vec::new();
    }
    std::iter::once((manual.info_file(), recorded.output.clone()))
        .chain(
            recorded
                .assets
                .iter()
                .map(|(name, digest)| (name.clone(), digest.clone())),
        )
        .collect()
}

/// A published manual against the tree and the files published for it.  The
/// reason names the first thing that is not as its record says.
fn compare(
    recorded: &PublishedManual,
    inputs: &[Input],
    digests: &[Option<String>],
    manual: &Manual,
    output: &Path,
    repo: &Path,
) -> (Freshness, Option<String>) {
    let beyond_planning = inputs.iter().find_map(|input| match input {
        Input::Generated(name) => Some(format!("reads {name}, which an export generates")),
        Input::Unresolved(expression) => Some(format!(
            "includes {expression}, which the planner cannot resolve"
        )),
        _ => None,
    });
    if let Some(reason) = beyond_planning {
        return (Freshness::Stale, Some(reason));
    }
    let keys: BTreeSet<String> = inputs.iter().map(|input| input_key(repo, input)).collect();
    if let Some(key) = recorded.inputs.keys().find(|key| !keys.contains(*key)) {
        return (
            Freshness::Stale,
            Some(format!("{key} is no longer a prerequisite")),
        );
    }
    let mut unverified = false;
    for (input, digest) in inputs.iter().zip(digests) {
        let Some(published) = recorded.inputs.get(&input_key(repo, input)) else {
            return (
                Freshness::Stale,
                Some(format!("{} is a new prerequisite", describe(repo, input))),
            );
        };
        let Some(digest) = digest else {
            unverified = true;
            continue;
        };
        if published != digest {
            return (
                Freshness::Stale,
                Some(format!("{} changed", describe(repo, input))),
            );
        }
    }
    // The manual is published as its file and its assets.
    let mut published_files = vec![(
        output.join(manual.info_file()),
        Some(recorded.output.as_str()),
        manual.info_file(),
    )];
    for asset in &manual.assets {
        let name = asset
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        published_files.push((
            output.join(&name),
            recorded.assets.get(&name).map(String::as_str),
            name,
        ));
    }
    for (path, published, name) in published_files {
        let Some(digest) = file_digest(&path) else {
            return (Freshness::Stale, Some(format!("{name} is not published")));
        };
        if published != Some(digest.as_str()) {
            return (
                Freshness::Stale,
                Some(format!("{name} was changed after it was published")),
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

/// What the stamp of a published set says.
#[derive(Debug)]
struct Published {
    manuals: BTreeMap<String, PublishedManual>,
    /// Digest of the published directory index.
    index: String,
}

/// What one manual was built from, and as.
#[derive(Debug)]
struct PublishedManual {
    /// Digest of the published Info file.
    output: String,
    /// Digest of each published asset, by basename.
    assets: BTreeMap<String, String>,
    /// Digest of each prerequisite, keyed as the stamp names it.
    inputs: BTreeMap<String, String>,
    /// The references of the Texinfo an export generated.
    exports: Vec<Reference>,
}

/// The stamp of a complete published set for this inventory.  Anything else --
/// no directory, a manifest from another inventory, a missing, irregular or
/// unreadable stamp -- leaves nothing to compare against, and every manual is
/// compiled again.
fn read_published(output: &Path, manuals: &[Manual]) -> Option<Published> {
    // The directory itself must be one: packaging rejects a symbolic link
    // there too, so the set is published again in its place.
    if !fs::symlink_metadata(output).ok()?.is_dir() {
        return None;
    }
    if regular_file_text(&output.join(MANIFEST))? != manifest(manuals) {
        return None;
    }
    parse_stamp(&regular_file_text(&output.join(INPUTS))?, manuals)
}

/// `None` for any other schema, or a line that does not say what it should.
fn parse_stamp(text: &str, manuals: &[Manual]) -> Option<Published> {
    let mut lines = text.lines();
    if lines.next()? != INPUTS_HEADER {
        return None;
    }
    let mut blocks: Vec<(String, Vec<&str>)> = Vec::new();
    let mut index = None;
    for line in lines {
        match line.split_once(' ') {
            Some(("manual", name)) if !name.is_empty() => {
                blocks.push((name.to_owned(), Vec::new()))
            }
            Some(("index", digest)) if index.is_none() => index = Some(digest),
            _ => blocks.last_mut()?.1.push(line),
        }
    }
    let index = index?;
    if !is_digest(index) || blocks.len() != manuals.len() {
        return None;
    }
    let mut published = BTreeMap::new();
    for (manual, (name, lines)) in manuals.iter().zip(blocks) {
        if manual.name != name {
            return None;
        }
        published.insert(name, parse_published_manual(lines, manual)?);
    }
    Some(Published {
        manuals: published,
        index: index.to_owned(),
    })
}

fn parse_published_manual(lines: Vec<&str>, manual: &Manual) -> Option<PublishedManual> {
    let mut recorded = PublishedManual {
        output: String::new(),
        assets: BTreeMap::new(),
        inputs: BTreeMap::new(),
        exports: Vec::new(),
    };
    let mut has_output = false;
    for line in lines {
        let (tag, rest) = line.split_once(' ')?;
        match tag {
            "output" if !has_output && is_digest(rest) => {
                recorded.output = rest.to_owned();
                has_output = true;
            }
            "asset" => {
                let (name, digest) = rest.split_once(' ')?;
                let published = manual
                    .assets
                    .iter()
                    .any(|asset| asset.file_name().is_some_and(|base| base == name));
                if !published
                    || !is_digest(digest)
                    || recorded
                        .assets
                        .insert(name.to_owned(), digest.to_owned())
                        .is_some()
                {
                    return None;
                }
            }
            "input" => {
                let (digest, key) = rest.split_once("  ")?;
                if (!is_digest(digest) && digest != ABSENT && digest != UNREADABLE)
                    || key.is_empty()
                    || recorded
                        .inputs
                        .insert(key.to_owned(), digest.to_owned())
                        .is_some()
                {
                    return None;
                }
            }
            "export" => {
                let reference = Reference::from_stamp(rest)?;
                if recorded.exports.contains(&reference) {
                    return None;
                }
                recorded.exports.push(reference);
            }
            _ => return None,
        }
    }
    if !has_output || recorded.assets.len() != manual.assets.len() {
        return None;
    }
    Some(recorded)
}

fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The stamp of a staged set: one block per manual, then the index.

fn write_stamp(output: &Path, plan: &InfoPlan<'_>, repo: &Path) -> Result<()> {
    let mut text = String::from(INPUTS_HEADER);
    text.push('\n');
    for (manual, recorded) in plan.manuals.iter().zip(&plan.recorded) {
        let info = manual.info_file();
        let _ = writeln!(
            text,
            "manual {}\noutput {}",
            manual.name,
            staged_digest(&output.join(&info))?
        );
        let mut assets = BTreeMap::new();
        for asset in &manual.assets {
            let name = asset
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .ok_or("manual asset has no basename")?;
            let digest = staged_digest(&output.join(&name))?;
            assets.insert(name, digest);
        }
        for (name, digest) in assets {
            let _ = writeln!(text, "asset {name} {digest}");
        }
        let mut inputs: Vec<(String, &str)> = recorded
            .inputs
            .iter()
            .map(|(input, digest)| (input_key(repo, input), digest.as_str()))
            .collect();
        inputs.sort();
        for (key, digest) in inputs {
            let _ = writeln!(text, "input {digest}  {key}");
        }
        let mut exports = recorded.exports.clone();
        exports.sort();
        exports.dedup();
        for reference in &exports {
            text.push_str(&reference.stamp_line());
            text.push('\n');
        }
    }
    let _ = writeln!(text, "index {}", staged_digest(&output.join("dir"))?);
    neomacs_atomic_publish::StageDir::at(&output)?.write(INPUTS, text.as_bytes())?;
    Ok(())
}

/// The digest of a staged file, which a publish never leaves without content.
fn staged_digest(path: &Path) -> Result<String> {
    let bytes =
        fs::read(path).map_err(|error| format!("read staged {}: {error}", path.display()))?;
    if bytes.is_empty() {
        return Err(format!("the staged {} has no content", path.display()).into());
    }
    Ok(sha256_hex(&bytes))
}

/// The text of a regular file.  A symbolic link is not followed: packaging
/// rejects one, so the set is published again instead of being trusted.
fn regular_file_text(path: &Path) -> Option<String> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// The digest of a published file: `None` unless it is a regular file with
/// content.  A symbolic link does not count, for the same reason.
fn file_digest(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    Some(sha256_hex(&fs::read(path).ok()?))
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

/// What a real build would do with the plan: each repair on its own line,
/// and separately what the plan keeps without being able to verify it.
fn dry_run_description(plan: &InfoPlan<'_>, binary: &Path) -> Vec<String> {
    let unverified = plan.unverified();
    if plan.is_noop() {
        let note = if unverified == 0 {
            String::new()
        } else {
            format!("; {unverified} include emacsver.texi, whose value --dry-run does not query")
        };
        return vec![format!(
            "  INFO  {} manuals and info/dir are up to date{note}",
            plan.manuals.len()
        )];
    }
    let mut lines = Vec::new();
    let recompiled = plan.recompiled().count();
    if recompiled != 0 {
        let export = if plan.needs_export() {
            format!("export Org manuals with {}; ", binary.display())
        } else {
            String::new()
        };
        lines.push(format!(
            "  {export}compile {recompiled} unsplit manuals with makeinfo/install-info"
        ));
    }
    if plan.index_stale {
        lines.push("  INFO  regenerate the directory index".to_owned());
    }
    for name in plan.foreign.iter().take(MAX_LISTED) {
        lines.push(format!("  INFO  remove {name} from the published set"));
    }
    if plan.foreign.len() > MAX_LISTED {
        lines.push(format!("    ... {} more", plan.foreign.len() - MAX_LISTED));
    }
    if unverified != 0 {
        lines.push(format!(
            "  INFO  {unverified} of the manuals that would be kept include emacsver.texi, whose value --dry-run does not query"
        ));
    }
    lines
}

/// A prerequisite of an Info manual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Input {
    /// A file by absolute path.
    File(PathBuf),
    /// The generated `emacsver.texi`: the tracked template with the editor's
    /// version, as `doc-emacsver` writes it.
    EmacsVersion,
    /// A Texinfo file that an export generates, which exists only while a
    /// build runs.  The planner cannot know what it will hold, so the manual
    /// is never left as it was published.
    Generated(String),
    /// The name of a directive that makeinfo computes, such as
    /// `@value{chapter}` in `@include`.  The planner cannot follow it, so the
    /// manual is never left as it was published.
    Unresolved(String),
}

/// How the stamp names a prerequisite: its repository-relative path, so a
/// stamp stays valid when the tree is copied elsewhere.
fn input_key(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => EMACSVER.to_owned(),
        Input::Generated(name) => format!("generated {name}"),
        Input::Unresolved(expression) => format!("unresolved {expression}"),
        Input::File(path) => repository_relative(repo, path),
    }
}

fn describe(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => "emacsver.texi (emacs-version)".to_owned(),
        Input::Generated(name) => format!("{name} (an export generates it)"),
        Input::Unresolved(expression) => expression.clone(),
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
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reference {
    /// `@include`: the file is Texinfo, and is read for more references.
    Include(String),
    /// `@verbatiminclude`: the file is inserted as it is, whatever it says.
    VerbatimInclude(String),
    /// Info output inserts FILENAME.txt verbatim for `@image{FILENAME}` when
    /// that file is on the include path (Texinfo, "Image Syntax"; texi2any's
    /// `txt_image_text`).
    ImageText(String),
}

impl Reference {
    /// How the stamp writes the reference, and reads it back.
    fn stamp_line(&self) -> String {
        let (kind, name) = match self {
            Self::Include(name) => ("include", name),
            Self::VerbatimInclude(name) => ("verbatim", name),
            Self::ImageText(name) => ("image", name),
        };
        format!("export {kind} {name}")
    }

    fn from_stamp(text: &str) -> Option<Self> {
        let (kind, name) = text.split_once(' ')?;
        if name.is_empty() {
            return None;
        }
        match kind {
            "include" => Some(Self::Include(name.to_owned())),
            "verbatim" => Some(Self::VerbatimInclude(name.to_owned())),
            "image" => Some(Self::ImageText(name.to_owned())),
            _ => None,
        }
    }
}

/// The Texinfo environments whose content Info output does not read, so their
/// lines are not directives.  A macro's body is not among them: what it holds
/// takes effect where the macro is used.
const RAW_ENVIRONMENTS: [&str; 7] = [
    "verbatim", "ignore", "tex", "html", "xml", "docbook", "latex",
];

fn texinfo_references(text: &str) -> Vec<Reference> {
    let mut references = Vec::new();
    // The raw environment being passed over.
    let mut raw: Option<&'static str> = None;
    for line in text.lines() {
        let line = line.trim_start();
        let mut words = line.split_whitespace();
        if let Some(environment) = raw {
            if words.next() == Some("@end") && words.next() == Some(environment) {
                raw = None;
            }
            continue;
        }
        if let Some(environment) = words
            .next()
            .and_then(|word| word.strip_prefix('@'))
            .and_then(|word| RAW_ENVIRONMENTS.iter().copied().find(|name| *name == word))
        {
            raw = Some(environment);
            continue;
        }
        for (directive, verbatim) in [("@include", false), ("@verbatiminclude", true)] {
            if let Some(rest) = line.strip_prefix(directive)
                && rest.starts_with(char::is_whitespace)
            {
                let name = first_argument(rest.trim()).to_owned();
                references.push(if verbatim {
                    Reference::VerbatimInclude(name)
                } else {
                    Reference::Include(name)
                });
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

/// What an `#+include:` or `#+setupfile:` line has the exporter read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OrgInclude {
    /// The file as written, without the `::heading` or `::*search term` that
    /// may follow its name.
    path: String,
    /// The file is Org, and is read for more includes.  A setup file always
    /// is.  An include is unless something other than the file's name and
    /// keyword arguments follows it: `example`, `export` and `src` put the
    /// file in that block, and any other word names a block to wrap it in.
    /// The exporter inserts the file as it is then
    /// (`org-export-parse-include-value` and
    /// `org-export--blindly-expand-include`, lisp/org/ox.el).
    org: bool,
}

/// The keyword arguments an `#+include:` may carry after its file's name.
/// Each takes one value.
const ORG_KEYWORDS: [&str; 4] = ["coding", "lines", "minlevel", "only-contents"];

/// Whether what follows an include's file name makes the file something
/// other than Org content.
fn org_block(after: &str) -> bool {
    let mut tokens = after.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        match token.strip_prefix(':') {
            // A keyword argument and its value.
            Some(keyword) if ORG_KEYWORDS.contains(&keyword) => {
                if tokens.peek().is_some_and(|value| !value.starts_with(':')) {
                    tokens.next();
                }
            }
            Some(_) => {}
            // A block.
            None => return true,
        }
    }
    false
}

/// The files an Org source has the exporter read: the targets of
/// `#+setupfile:` and `#+include:`.
fn org_includes(text: &str) -> Vec<OrgInclude> {
    let mut includes = Vec::new();
    for line in text.lines() {
        let Some((keyword, rest)) = line
            .trim_start()
            .strip_prefix("#+")
            .and_then(|rest| rest.split_once(':'))
        else {
            continue;
        };
        let setupfile = match keyword.to_ascii_lowercase().as_str() {
            "setupfile" => true,
            "include" => false,
            _ => continue,
        };
        let rest = rest.trim();
        // The file is a quoted name, or the first run of non-whitespace.
        let (name, after) = match rest.split_once('"') {
            Some(("", quoted)) => match quoted.split_once('"') {
                Some((name, after)) => (name, after),
                None => continue,
            },
            _ => match rest.split_once(char::is_whitespace) {
                Some((name, after)) => (name, after),
                None => (rest, ""),
            },
        };
        // A `::` starts the location, which selects part of the file.
        let path = name.split_once("::").map_or(name, |(path, _)| path);
        if path.is_empty() {
            continue;
        }
        includes.push(OrgInclude {
            path: path.to_owned(),
            org: setupfile || !org_block(after),
        });
    }
    includes
}

/// The file an Org keyword names, as the exporter expands it
/// (`expand-file-name`, lisp/org/ox.el): relative to the file that names it,
/// with `.` and `..` removed without a look at the tree, and `~` for the home
/// directory.  The exporter substitutes environment variables too, which the
/// planner cannot follow.
fn org_expand(path: &str, directory: &Path, home: Option<&Path>) -> Input {
    if let Some(home) = home
        && let Some(rest) = path
            .strip_prefix("~/")
            .or_else(|| (path == "~").then_some(""))
    {
        return Input::File(lexically_normalized(&home.join(rest)));
    }
    if path.starts_with('~') || path.contains('$') {
        return Input::Unresolved(path.to_owned());
    }
    Input::File(lexically_normalized(&directory.join(path)))
}

/// A path with every `.` dropped and every `..` joined to what precedes it,
/// as `expand-file-name` does without looking at the tree: `missing/../x.org`
/// is `x.org` even when `missing` does not exist, and reading the tree
/// instead would find no file.
fn lexically_normalized(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) =>
            {
                normalized.pop();
            }
            component => normalized.push(component),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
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
    tree: Tree<'a>,
    /// `emacs-version` of the editor that compiles the manuals.  `--dry-run`
    /// asks no editor and leaves it unset.
    version: Option<&'a str>,
    template: Option<String>,
    files: BTreeMap<PathBuf, Scanned>,
    /// The Texinfo files an export generates, by name.
    generated: BTreeSet<String>,
}

struct Scanned {
    digest: String,
    texinfo: Vec<Reference>,
    org: Vec<OrgInclude>,
}

impl<'a> Prerequisites<'a> {
    fn new(tree: Tree<'a>, version: Option<&'a str>, manuals: &[Manual]) -> Self {
        Self {
            tree,
            version,
            template: None,
            files: BTreeMap::new(),
            generated: generated_exports(manuals),
        }
    }

    /// Everything a manual's published file is built from: what the tree says
    /// before anything is exported, and for an exported manual what the stamp
    /// kept of the Texinfo its last export generated.
    fn inputs(&mut self, manual: &Manual, exports: &[Reference]) -> Result<Vec<Input>> {
        let mut inputs = self.declared_inputs(manual)?;
        if manual.is_exported() {
            inputs.extend(self.read_inputs(manual, exports)?);
            inputs.sort();
            inputs.dedup();
        }
        Ok(inputs)
    }

    /// What GNU lists as the prerequisites of `foo.info`, read from the tree:
    /// the source and what it reaches, the two files of the general doc/misc
    /// rule, the assets, and for an exported manual its Org source, the
    /// exporter and the file the `version` macro reads.
    fn declared_inputs(&mut self, manual: &Manual) -> Result<Vec<Input>> {
        let mut inputs = match &manual.source {
            ManualSource::Texi(source) => self.texi_inputs(
                source,
                &IncludePath::new(self.tree.docs, &manual.directory()),
            )?,
            ManualSource::Org(org) => {
                let mut inputs = self.org_inputs(org)?;
                // doc/misc/Makefile.in:250.  The export runs on the runtime,
                // whose Lisp tree is the one the editor loads this from.
                inputs.push(Input::File(self.tree.runtime.join(ORG_EXPORTER)));
                // doc/misc/Makefile.in:261-265, and org-setup.org:44-48: the
                // macro opens it relative to the repository's docs/misc.
                if manual.name == "org" {
                    inputs.push(Input::File(self.tree.repo.join(ORG_VERSION_SOURCE)));
                }
                inputs
            }
        };
        // GNU's general doc/misc rule gives every manual there these two,
        // whatever it includes (doc/misc/Makefile.in:155).
        if manual.directory() == self.tree.docs.join("misc") {
            inputs.push(Input::File(self.tree.docs.join("misc/doclicense.texi")));
            inputs.push(Input::File(self.tree.docs.join("emacs/docstyle.texi")));
        }
        inputs.extend(manual.assets.iter().cloned().map(Input::File));
        inputs.sort();
        inputs.dedup();
        Ok(inputs)
    }

    /// What the Texinfo of an export reads, which the stamp kept.
    fn read_inputs(&mut self, manual: &Manual, exports: &[Reference]) -> Result<Vec<Input>> {
        self.referenced_inputs(
            exports,
            &IncludePath::new(self.tree.docs, &manual.directory()),
        )
    }

    /// `source` and every file it reads, following `@include` recursively.
    fn texi_inputs(&mut self, source: &Path, path: &IncludePath) -> Result<Vec<Input>> {
        let mut inputs = vec![Input::File(source.to_owned())];
        let references = self.scan(source)?.texinfo.clone();
        inputs.extend(self.referenced_inputs(&references, path)?);
        inputs.sort();
        inputs.dedup();
        Ok(inputs)
    }

    /// Every file a set of Texinfo directives reads.  Each file is expanded
    /// once, so an `@include` cycle ends here instead of never terminating.
    /// Which includes a cycle makes makeinfo read is makeinfo's to report.
    fn referenced_inputs(
        &mut self,
        references: &[Reference],
        path: &IncludePath,
    ) -> Result<Vec<Input>> {
        let mut inputs = Vec::new();
        let mut expanded = BTreeSet::new();
        let mut pending = Vec::new();
        for reference in references {
            inputs.extend(self.reference_inputs(reference, path, &mut pending)?);
        }
        while let Some(file) = pending.pop() {
            if !expanded.insert(file.clone()) {
                continue;
            }
            inputs.push(Input::File(file.clone()));
            let references = self.scan(&file)?.texinfo.clone();
            for reference in &references {
                inputs.extend(self.reference_inputs(reference, path, &mut pending)?);
            }
        }
        inputs.sort();
        inputs.dedup();
        Ok(inputs)
    }

    /// What one directive reads: the Texinfo file an `@include` reaches, which
    /// is expanded too, or the one file a verbatim include or an image text
    /// inserts.  Inserted text is not Texinfo, so it is not read for more.
    fn reference_inputs(
        &mut self,
        reference: &Reference,
        path: &IncludePath,
        pending: &mut Vec<PathBuf>,
    ) -> Result<Vec<Input>> {
        let (name, include) = match reference {
            Reference::Include(name) => (name, true),
            Reference::VerbatimInclude(name) | Reference::ImageText(name) => (name, false),
        };
        // A name makeinfo computes.  The planner cannot follow it, so the
        // manual is never left as it was published.
        if name.contains('@') {
            return Ok(vec![Input::Unresolved(name.clone())]);
        }
        let input = path.resolve(name);
        // What an export generates is found first on the include path of a
        // build, and is not in the tree when one is planned.  What it will
        // hold cannot be known, so the manual is never left as it was
        // published, and the export is made to run for it.
        if matches!(&input, Input::File(read) if !read.exists()) && self.generated.contains(name) {
            return Ok(vec![Input::Generated(name.clone())]);
        }
        if let Input::File(read) = &input {
            if include {
                pending.push(read.clone());
            } else {
                self.scan(read)?;
            }
        }
        Ok(vec![input])
    }

    /// The Org source and every Org file the exporter reads while exporting
    /// it, plus what an `#+include:` inserts as it is.  GNU's prerequisites for
    /// these are `org_template` and the setup-file rule
    /// (doc/misc/Makefile.in:249-265).
    fn org_inputs(&mut self, org: &Path) -> Result<Vec<Input>> {
        let mut inputs = Vec::new();
        // What has been read for its includes.  A file read both as Org
        // content and as a block is recorded by the first and expanded by the
        // other, so neither list can stand in for this one.
        let mut walked = BTreeSet::new();
        let mut pending = vec![org.to_owned()];
        while let Some(file) = pending.pop() {
            if !walked.insert(file.clone()) {
                continue;
            }
            inputs.push(Input::File(file.clone()));
            let Some(directory) = file.parent() else {
                continue;
            };
            for include in self.scan(&file)?.org.clone() {
                let target = match org_expand(&include.path, directory, self.tree.home) {
                    Input::File(path) => path,
                    // A name the exporter expands in a way the planner cannot
                    // follow.  The manual is never left as it was published.
                    input => {
                        inputs.push(input);
                        continue;
                    }
                };
                // Org content is read for more.
                if include.org {
                    pending.push(target);
                } else {
                    self.scan(&target)?;
                    inputs.push(Input::File(target));
                }
            }
        }
        Ok(inputs)
    }

    /// The digest of a prerequisite.  `None` for `emacsver.texi` with no editor
    /// asked for its version, and for what the planner cannot follow.
    fn digest(&mut self, input: &Input) -> Result<Option<String>> {
        match input {
            Input::File(path) => Ok(Some(self.scan(path)?.digest.clone())),
            Input::Generated(_) | Input::Unresolved(_) => Ok(None),
            Input::EmacsVersion => {
                let Some(version) = self.version else {
                    return Ok(None);
                };
                let template = match &self.template {
                    Some(template) => template.clone(),
                    None => {
                        let template = fs::read_to_string(self.tree.docs.join(EMACSVER_TEMPLATE))?;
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
                        org: org_includes(&text),
                    }
                }
                // Not in the tree: the file of a conditional `@include`, or an
                // image without a text rendering.
                Err(err) if err.kind() == io::ErrorKind::NotFound => Scanned {
                    digest: ABSENT.to_owned(),
                    texinfo: Vec::new(),
                    org: Vec::new(),
                },
                // In the tree but not readable as a file.  Planning goes on,
                // and the manual is not as it was published.  Stopping here
                // would stop it for good: the reference of an export that is
                // already obsolete is walked before the next export runs.
                Err(_) => Scanned {
                    digest: UNREADABLE.to_owned(),
                    texinfo: Vec::new(),
                    org: Vec::new(),
                },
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
#[expect(
    clippy::disallowed_methods,
    reason = "test module: scratch files under a tempdir"
)]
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
    struct Fixture {
        root: tempfile::TempDir,
        docs: PathBuf,
        home: PathBuf,
    }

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
                &root.path().join(
                    ::neomacs_test_env::RelativeTestPath::new(ORG_EXPORTER)
                        .expect("relative test fixture path"),
                ),
                ";; ox-texinfo\n",
            );
            let home = root.path().join("home");
            fs::create_dir_all(&home).unwrap();
            Self { root, docs, home }
        }

        fn repo(&self) -> &Path {
            self.root.path()
        }

        fn docs(&self) -> PathBuf {
            self.docs.clone()
        }

        fn output(&self) -> PathBuf {
            self.repo().join("info")
        }

        /// The repository is the runtime too, as in a default build.
        fn tree(&self) -> Tree<'_> {
            Tree {
                docs: &self.docs,
                repo: self.repo(),
                runtime: self.repo(),
                home: Some(&self.home),
            }
        }

        fn publication<'a>(&'a self, version: &'a str) -> Publication<'a> {
            Publication {
                tree: self.tree(),
                version,
                tools: host_tools().unwrap(),
            }
        }

        fn plan<'a>(
            &self,
            manuals: &'a [Manual],
            selection: InfoSelection,
            version: Option<&str>,
        ) -> InfoPlan<'a> {
            plan(manuals, self.tree(), &self.output(), selection, version).unwrap()
        }

        fn recompiled(&self, plan: &InfoPlan<'_>) -> Vec<String> {
            plan.recompiled()
                .map(|index| plan.manuals[index].name.clone())
                .collect()
        }

        fn stamp(&self) -> String {
            read(&self.output().join(INPUTS))
        }

        /// A first build of every manual, with the editor's export and version
        /// file standing in for the editor.
        fn publish_all(&self, version: &str) {
            let manuals = inventory(&self.docs(), INVENTORY).unwrap();
            let mut plan = self.plan(&manuals, InfoSelection::All, Some(version));
            self.publish(&mut plan, version);
        }

        fn publish(&self, plan: &mut InfoPlan<'_>, version: &str) {
            self.publish_export(plan, version, EXPORTED_ORG).unwrap();
        }

        /// What `build` does after planning, with `exported` standing in for
        /// what the editor exports.
        fn publish_export(
            &self,
            plan: &mut InfoPlan<'_>,
            version: &str,
            exported: &str,
        ) -> Result<()> {
            let generated = self.repo().join("generated");
            put(
                &generated.join("emacsver.texi"),
                &render_version("@set EMACSVER @version@\n", version),
            );
            // As in the build's private staging directory: an export is
            // there only when the plan asked for it.
            let export = generated.join("org.texi");
            let _ = fs::remove_file(&export);
            if plan.needs_export() {
                put(&export, exported);
                record_exports(plan, &generated, self.tree(), version)?;
            }
            compile_and_publish(
                plan.manuals,
                &generated,
                &self.repo().join("stage"),
                &self.output(),
                plan,
                &self.publication(version),
            )
        }
    }

    fn recorded<'a>(plan: &'a InfoPlan<'_>, name: &str) -> &'a Recorded {
        let index = plan
            .manuals
            .iter()
            .position(|manual| manual.name == name)
            .unwrap();
        &plan.recorded[index]
    }

    /// The prerequisites a plan records for a manual, as the stamp names them.
    fn keys(plan: &InfoPlan<'_>, repo: &Path, name: &str) -> BTreeSet<String> {
        recorded(plan, name)
            .inputs
            .iter()
            .map(|(input, _)| input_key(repo, input))
            .collect()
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
        let mut prerequisites = Prerequisites::new(fixture.tree(), Some("31.1"), &manuals);
        let inputs = |name: &str,
                      exports: &[Reference],
                      prerequisites: &mut Prerequisites|
         -> BTreeSet<Input> {
            let manual = manuals.iter().find(|manual| manual.name == name).unwrap();
            prerequisites
                .inputs(manual, exports)
                .unwrap()
                .into_iter()
                .collect()
        };

        let a = inputs("a", &[], &mut prerequisites);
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

        let b = inputs("b", &[], &mut prerequisites);
        assert!(b.contains(&Input::File(fixture.docs().join("misc/b.texi"))));
        assert!(!b.contains(&Input::EmacsVersion), "{b:?}");

        // Before an export, and after one whose Texinfo reads no other file.
        let org = inputs("org", &[], &mut prerequisites);
        for expected in [
            "docs/misc/org.org",
            // doc/misc/Makefile.in:261-265: foo.texi depends on foo-setup.org.
            "docs/misc/org-setup.org",
            // doc/misc/Makefile.in:250.
            ORG_EXPORTER,
            ORG_VERSION_SOURCE,
            "docs/misc/doclicense.texi",
            "docs/emacs/docstyle.texi",
        ] {
            assert!(
                org.contains(&Input::File(fixture.repo().join(expected))),
                "{expected} is a prerequisite of org: {org:?}"
            );
        }
        assert!(!org.contains(&Input::EmacsVersion), "{org:?}");

        // What the stamp kept of the export is resolved like any other
        // reference of a Texinfo file.
        let org = inputs(
            "org",
            &[
                Reference::Include("windows.texi".to_owned()),
                Reference::Include("emacsver.texi".to_owned()),
                Reference::ImageText("hierarchy.txt".to_owned()),
            ],
            &mut prerequisites,
        );
        for expected in ["docs/misc/windows.texi", "docs/misc/hierarchy.txt"] {
            assert!(
                org.contains(&Input::File(fixture.repo().join(expected))),
                "{expected} is not a prerequisite of org: {org:?}"
            );
        }
        assert!(org.contains(&Input::EmacsVersion), "{org:?}");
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

        // So an explicit path is not searched for when its target is absent,
        // even though another directory on the include path has a file of
        // that name: the absent target is the prerequisite.
        put(&fixture.docs().join("emacs/absent.texi"), "Elsewhere.\n");
        let source = fixture.docs().join("misc/explicit.texi");
        put(&source, "@include ./absent.texi\n");
        let mut prerequisites = Prerequisites::new(fixture.tree(), Some("31.1"), &[]);
        let inputs = prerequisites.texi_inputs(&source, &path).unwrap();
        let recorded: BTreeMap<String, String> = inputs
            .iter()
            .map(|input| {
                (
                    input_key(fixture.repo(), input),
                    prerequisites.digest(input).unwrap().unwrap(),
                )
            })
            .collect();
        assert_eq!(recorded["docs/misc/absent.texi"], ABSENT);
        assert!(
            !recorded.contains_key("docs/emacs/absent.texi"),
            "{recorded:?}"
        );
    }

    #[test]
    fn texinfo_and_org_directives_are_read_for_the_files_they_name() {
        let references = texinfo_references(
            "@include plain.texi @c trailing comment\n   @verbatiminclude quoted.txt\n@example\n@image{hierarchy, 2in, alt}\n@image{ spaced }\n@end example\n",
        );
        assert_eq!(
            references,
            [
                Reference::Include("plain.texi".to_owned()),
                Reference::VerbatimInclude("quoted.txt".to_owned()),
                Reference::ImageText("hierarchy.txt".to_owned()),
                Reference::ImageText("spaced.txt".to_owned()),
            ]
        );

        // The bodies of raw environments are not directives.  A macro's body
        // is read: what it holds takes effect where the macro is used.
        assert_eq!(
            texinfo_references(
                "@verbatim\n@include .\n@end verbatim\n@ignore\n@include a.texi\n@end ignore\n@include b.texi\n@macro note{x}\n@include c.texi\n@end macro\n@tex\n@image{d}\n@end tex\n@include e.texi\n"
            ),
            [
                Reference::Include("b.texi".to_owned()),
                Reference::Include("c.texi".to_owned()),
                Reference::Include("e.texi".to_owned()),
            ]
        );

        let include = |path: &str, org: bool| OrgInclude {
            path: path.to_owned(),
            org,
        };
        assert_eq!(
            org_includes(
                "#+SETUPFILE: \"org setup.org\"\n#+include: extra.org src\n#+Texinfo: @include doclicense.texi\n#+texinfo: @noindent\n#+title: not a file\n#+include:\n"
            ),
            [include("org setup.org", true), include("extra.org", false)]
        );
        // An include is Org content whatever the file is called, unless more
        // than keyword arguments follow its name: `example`, `export` and
        // `src` put the file in that block, and any other word names a block
        // to wrap it in.  A `::` location is not part of the name, and an
        // unquoted name is not mistaken for a block.
        assert_eq!(
            org_includes(
                "#+include: \"chapter.inc\"\n#+INCLUDE: chapter.inc example\n#+include: \"a.org\" :lines \"5-10\" src emacs-lisp\n#+include: \"b.org\" :minlevel 2\n#+include: \"chapter.org::*Intro\"\n#+include: chapter.org::#custom-id\n#+include: \"sample.txt\" sidebar\n#+include: example\n#+include: \"two words.org\" export texinfo\n#+include: \"c.org\" :only-contents\n#+setupfile: \"setup.inc\"\n"
            ),
            [
                include("chapter.inc", true),
                include("chapter.inc", false),
                include("a.org", false),
                include("b.org", true),
                include("chapter.org", true),
                include("chapter.org", true),
                include("sample.txt", false),
                include("example", true),
                include("two words.org", false),
                include("c.org", true),
                include("setup.inc", true),
            ]
        );
        assert_eq!(
            first_argument("\"two words.org\" minlevel=1"),
            "two words.org"
        );

        // The stamp writes a reference as the same reference reads back.
        for reference in [
            Reference::Include("a.texi".to_owned()),
            Reference::VerbatimInclude("b.txt".to_owned()),
            Reference::ImageText("c.txt".to_owned()),
        ] {
            let line = reference.stamp_line();
            assert_eq!(
                Reference::from_stamp(&line["export ".len()..]),
                Some(reference)
            );
        }
        assert_eq!(Reference::from_stamp("include "), None);
        assert_eq!(Reference::from_stamp("chapter a.texi"), None);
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

    /// GNU's rule sets `load-prefer-newer` before it loads the exporter
    /// (doc/misc/Makefile.in:243), so the editor takes the newer of its `.el`
    /// and `.elc`: the source the record of an exported manual names.
    #[test]
    fn the_export_loads_the_newer_exporter_source() {
        let fixture = Fixture::new();
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let args: Vec<_> = export_command(
            Path::new("neomacs"),
            fixture.repo(),
            &fixture.docs(),
            &fixture.repo().join("generated"),
            &manuals,
        )
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
        let position = |argument: &str| {
            args.iter()
                .position(|arg| arg == argument)
                .unwrap_or_else(|| panic!("{argument} is not passed: {args:?}"))
        };
        assert!(position("(setq load-prefer-newer t)") < position("ox-texinfo"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_editor_report_its_diagnostic() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Fixture::new();
        let editor = fixture.repo().join("failing-editor");
        put(
            &editor,
            "#!/bin/sh\nprintf 'stand-in editor: %s\\n' \"$1\" >&2\nexit 3\n",
        );
        let mut permissions = fs::metadata(&editor).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&editor, permissions).unwrap();

        let error = editor_version(&editor, fixture.repo(), &fixture.docs())
            .unwrap_err()
            .to_string();
        assert!(error.contains("stand-in editor: --batch"), "{error}");
    }

    #[test]
    fn without_a_published_set_every_manual_is_compiled() {
        let fixture = Fixture::new();
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
        assert!(!plan.compared);
        assert!(plan.exports_org());
        let repo = fixture.repo();
        for key in ["docs/misc/a.texi", "docs/misc/hierarchy.txt", EMACSVER] {
            assert!(
                keys(&plan, repo, "a").contains(key),
                "{key} is not recorded"
            );
        }
        for key in [ORG_EXPORTER, ORG_VERSION_SOURCE] {
            assert!(
                keys(&plan, repo, "org").contains(key),
                "{key} is not recorded"
            );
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
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a", "b", "org"]);
        assert!(plan.exports_org());
        fixture.publish(&mut plan, "31.1");
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    #[test]
    fn only_the_manuals_whose_prerequisites_changed_are_recompiled() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let misc = docs.join("misc");

        put(
            &misc.join("b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        assert_eq!(plan.reasons[&1], "docs/misc/b.texi changed");
        assert!(!plan.exports_org());
        fixture.publish(&mut plan, "31.1");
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

        // GNU's general rule gives it to every manual in docs/misc.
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
        assert!(
            recorded(&plan, "a")
                .inputs
                .iter()
                .all(|(input, _)| *input != Input::EmacsVersion)
        );
    }

    #[test]
    fn a_manual_is_recompiled_when_its_prerequisite_or_published_file_is_missing() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();

        // `optional.texi` was absent when `b` was published.
        put(&docs.join("misc/optional.texi"), "Optional.\n");
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        assert_eq!(plan.reasons[&1], "docs/misc/optional.texi changed");
        fs::remove_file(docs.join("misc/optional.texi")).unwrap();

        fs::remove_file(fixture.output().join("a.info")).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(plan.reasons[&0], "a.info is not published");
    }

    /// A manual is compared with its own prerequisites.  Two manuals can
    /// record the same file, and then a digest that matches for one of them
    /// says nothing about the other.
    #[test]
    fn an_include_that_now_resolves_to_another_file_recompiles_its_manual() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        put(
            &docs.join("emacs/emacs.texi"),
            "\\input texinfo\n@setfilename emacs.info\n@dircategory Fixture\n@direntry\n* Emacs: (emacs). Fixture.\n@end direntry\n@node Top\n@top Emacs\n@include deep.texi\n@bye\n",
        );
        put(
            &docs.join("emacs/deep.texi"),
            "Deep, as the Emacs manual has it.\n",
        );
        let manuals = inventory(&docs, "a.info\nemacs.info\n").unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        assert!(read(&fixture.output().join("a.info")).contains("Deep."));
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );

        // `a` reaches docs/misc/deep.texi through nested.texi.  Once that file
        // is gone, makeinfo takes the one on the include path, which the Emacs
        // manual already records with an unchanged digest.
        fs::remove_file(docs.join("misc/deep.texi")).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(
            plan.reasons[&0],
            "docs/misc/deep.texi is no longer a prerequisite"
        );
        fixture.publish(&mut plan, "31.1");
        assert!(
            read(&fixture.output().join("a.info")).contains("Deep, as the Emacs manual has it.")
        );
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    /// The export, not the Org source, decides what an exported manual reads.
    #[test]
    fn an_exported_manual_records_what_its_texinfo_reads() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        // Another manual records the same file.
        put(
            &docs.join("misc/a.texi"),
            &A_TEXI.replace("@bye", "@include gpl.texi\n@bye"),
        );
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let stale = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));

        // The export includes a file that the Org source does not announce.
        let export = EXPORTED_ORG.replace(
            "@include doclicense.texi",
            "@include doclicense.texi\n@include gpl.texi",
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish_export(&mut plan, "31.1", &export).unwrap();
        let org_keys = keys(&plan, fixture.repo(), "org");
        assert!(
            org_keys.contains("docs/emacs/gpl.texi"),
            "org does not read gpl.texi: {org_keys:?}"
        );
        assert_eq!(
            recorded(&plan, "org").exports,
            [
                Reference::Include("doclicense.texi".to_owned()),
                Reference::Include("gpl.texi".to_owned())
            ]
        );
        assert!(stale().is_noop());

        // So a change to it reaches the exported manual, and only the manuals
        // that read it.
        put(
            &docs.join("emacs/gpl.texi"),
            "General Public License, edited.\n",
        );
        let mut plan = stale();
        assert_eq!(fixture.recompiled(&plan), ["a", "org"]);
        assert!(plan.exports_org());
        fixture.publish(&mut plan, "31.1");
        assert!(stale().is_noop());
    }

    #[test]
    fn cyclic_includes_are_expanded_once() {
        let fixture = Fixture::new();
        put(
            &fixture.docs().join("misc/deep.texi"),
            "Deep.\n@include nested.texi\n@include deep.texi\n",
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        let a = keys(&plan, fixture.repo(), "a");
        for key in ["docs/misc/deep.texi", "docs/misc/nested.texi"] {
            assert!(a.contains(key), "{key} is not a prerequisite of a");
        }
        assert_eq!(
            recorded(&plan, "a").inputs.len(),
            a.len(),
            "a prerequisite is recorded twice"
        );
    }

    #[test]
    fn a_verbatim_include_is_recorded_without_being_read_for_directives() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        // Text makeinfo inserts as it is, which happens to look like a
        // directive naming a directory.
        put(&misc.join("sample.txt"), "@include examples\n");
        fs::create_dir(misc.join("examples")).unwrap();
        put(
            &misc.join("a.texi"),
            &A_TEXI.replace("@bye", "@verbatiminclude sample.txt\n@bye"),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let a = keys(&plan, fixture.repo(), "a");
        assert!(a.contains("docs/misc/sample.txt"), "{a:?}");
        // What the inserted text says is not a directive: the directory it
        // names is not a prerequisite.
        assert!(!a.contains("docs/misc/examples"), "{a:?}");
        fixture.publish(&mut plan, "31.1");
        assert!(read(&fixture.output().join("a.info")).contains("@include examples"));

        // The inserted text is still a prerequisite.
        put(&misc.join("sample.txt"), "@include examples, edited\n");
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["a"]
        );
    }

    /// makeinfo resolves `@include @value{chapter}`; the planner cannot.
    #[test]
    fn an_include_the_planner_cannot_resolve_keeps_its_manual_stale() {
        let fixture = Fixture::new();
        put(
            &fixture.docs().join("misc/a.texi"),
            &A_TEXI.replace(
                "@include nested.texi",
                "@set chapter nested.texi\n@include @value{chapter}",
            ),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");

        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(
            plan.reasons[&0],
            "includes @value{chapter}, which the planner cannot resolve"
        );
        assert!(!fixture.stamp().contains("@value"));
    }

    /// texi2any resolves `@verbatiminclude @value{sample}` too.
    #[test]
    fn a_verbatim_include_the_planner_cannot_resolve_keeps_its_manual_stale() {
        let fixture = Fixture::new();
        put(
            &fixture.docs().join("misc/a.texi"),
            &A_TEXI.replace(
                "@bye",
                "@set sample nested.texi\n@verbatiminclude @value{sample}\n@bye",
            ),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");

        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(
            plan.reasons[&0],
            "includes @value{sample}, which the planner cannot resolve"
        );
        assert!(!fixture.stamp().contains("@value"));
    }

    #[test]
    fn a_published_file_that_is_missing_or_changed_is_published_again() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        let mut manuals = inventory(&docs, INVENTORY).unwrap();
        manuals[0].assets.push(docs.join("misc/hierarchy.txt"));
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        let asset = fixture.output().join("hierarchy.txt");
        assert_eq!(read(&asset), "hierarchy as text\n");
        let plan = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        let republish = || {
            let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
            fixture.publish(&mut plan, "31.1");
            assert!(
                fixture
                    .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                    .is_noop()
            );
        };

        fs::remove_file(&asset).unwrap();
        let stale = plan();
        assert_eq!(fixture.recompiled(&stale), ["a"]);
        assert_eq!(stale.reasons[&0], "hierarchy.txt is not published");
        republish();

        let published = fixture.output().join("a.info");
        let original = read(&published);
        put(
            &published,
            &format!("{original}changed after publication\n"),
        );
        let stale = plan();
        assert_eq!(fixture.recompiled(&stale), ["a"]);
        assert_eq!(
            stale.reasons[&0],
            "a.info was changed after it was published"
        );
        republish();
        assert_eq!(read(&published), original);

        put(&published, "");
        let stale = plan();
        assert_eq!(stale.reasons[&0], "a.info is not published");
        republish();

        // The index alone, without a compilation.
        put(&fixture.output().join("dir"), "damaged index\n");
        let stale = plan();
        assert!(fixture.recompiled(&stale).is_empty());
        assert!(stale.index_stale);
        republish();
        assert!(read(&fixture.output().join("dir")).contains("A: (a)"));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_manual_is_published_again_as_a_file() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let link = fixture.output().join("b.info");
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(fixture.output().join("a.info"), &link).unwrap();

        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        assert_eq!(plan.reasons[&1], "b.info is not published");
        fixture.publish(&mut plan, "31.1");
        assert!(fs::symlink_metadata(&link).unwrap().is_file());
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    /// The stamp must describe what the published manuals were built from.
    #[test]
    fn prerequisites_changed_after_planning_are_not_published() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let before = read(&fixture.output().join("b.info"));
        let stamp = fixture.stamp();

        put(
            &docs.join("misc/b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);

        // A prerequisite of a manual the plan keeps changes before the set
        // is published.
        put(
            &docs.join("misc/deep.texi"),
            "Deep, edited during the build.\n",
        );
        let error = fixture
            .publish_export(&mut plan, "31.1", EXPORTED_ORG)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "docs/misc/deep.texi changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert_eq!(read(&fixture.output().join("b.info")), before);
        assert_eq!(fixture.stamp(), stamp);

        // The next build sees both changes.
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["a", "b"]
        );
    }

    /// The plan verifies a kept manual when it runs; the publish copies it
    /// later.
    #[test]
    fn a_kept_manual_changed_after_planning_is_not_published() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let stamp = fixture.stamp();

        put(
            &docs.join("misc/b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);

        let a = fixture.output().join("a.info");
        put(&a, &format!("{}\n", read(&a)));
        let error = fixture
            .publish_export(&mut plan, "31.1", EXPORTED_ORG)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "a.info: a.info changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert_eq!(fixture.stamp(), stamp);

        // The next build sees both.
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["a", "b"]
        );
    }

    /// The editor reads the Org source during the export, which is after the
    /// plan and before the export's references are recorded.
    #[test]
    fn an_org_source_edited_after_planning_is_not_published() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let before = read(&fixture.output().join("org.info"));
        let stamp = fixture.stamp();

        put(&docs.join("misc/org-setup.org"), "#+options: toc:t\n");
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);

        // The export stands for what the editor wrote before this edit.
        put(
            &docs.join("misc/org.org"),
            &ORG.replace("Hello", "Hello, saved during the export"),
        );
        let error = fixture
            .publish_export(&mut plan, "31.1", EXPORTED_ORG)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "org.info: docs/misc/org.org changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert_eq!(read(&fixture.output().join("org.info")), before);
        assert_eq!(fixture.stamp(), stamp);
    }

    /// Two manuals can record one file with different digests: one as planned,
    /// one from an export recorded after an edit.  Both are compared.
    #[test]
    fn every_recorded_digest_is_compared_before_publication() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        put(
            &docs.join("misc/z.texi"),
            "\\input texinfo\n@setfilename z.info\n@dircategory Fixture\n@direntry\n* Z: (z). Manual Z.\n@end direntry\n@node Top\n@top Z\n@include gpl.texi\n@bye\n",
        );
        let manuals = inventory(&docs, "org.info\nz.info\n").unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));

        put(
            &docs.join("emacs/gpl.texi"),
            "General Public License, edited during the build.\n",
        );
        let export = EXPORTED_ORG.replace(
            "@include doclicense.texi",
            "@include doclicense.texi\n@include gpl.texi",
        );
        let error = fixture
            .publish_export(&mut plan, "31.1", &export)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "z.info: docs/emacs/gpl.texi changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert!(!fixture.output().exists());
    }

    /// Which file an include resolves to depends on what is in the tree.
    #[test]
    fn an_include_that_resolves_differently_after_planning_is_not_published() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        put(
            &docs.join("emacs/extra.texi"),
            "Extra, as the Emacs directory has it.\n",
        );
        put(
            &docs.join("misc/a.texi"),
            &A_TEXI.replace("@bye", "@include extra.texi\n@bye"),
        );
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        assert!(keys(&plan, fixture.repo(), "a").contains("docs/emacs/extra.texi"));

        // A file that now comes first on the include path.
        put(
            &docs.join("misc/extra.texi"),
            "Extra, in the manual's own directory.\n",
        );
        let error = fixture
            .publish_export(&mut plan, "31.1", EXPORTED_ORG)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(
                "a.info: docs/emacs/extra.texi changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert!(!fixture.output().exists());
    }

    #[test]
    fn a_stamp_without_the_version_entry_does_not_verify_its_manual() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let version_line = fixture
            .stamp()
            .lines()
            .find(|line| line.ends_with(EMACSVER))
            .unwrap()
            .to_owned();
        let text = fixture
            .stamp()
            .lines()
            .filter(|line| *line != version_line)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(fixture.output().join(INPUTS), &text).unwrap();

        // Without a version to compare, the entry itself is still missing.
        let plan = fixture.plan(&manuals, InfoSelection::Stale, None);
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(
            plan.reasons[&0],
            "emacsver.texi (emacs-version) is a new prerequisite"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_stamp_or_manifest_is_not_trusted() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let manuals = inventory(&fixture.docs(), INVENTORY).unwrap();
        let kept = fixture.repo().join("kept");
        for name in [MANIFEST, INPUTS] {
            let path = fixture.output().join(name);
            fs::rename(&path, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, &path).unwrap();

            assert!(
                !fixture
                    .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                    .compared,
                "{name} was followed"
            );
            let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
            fixture.publish(&mut plan, "31.1");
            assert!(fs::symlink_metadata(&path).unwrap().is_file());
            fs::remove_file(&kept).unwrap();
        }
    }

    #[test]
    fn a_dry_run_reports_each_repair_and_what_it_cannot_verify() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let binary = Path::new("neomacs");
        let describe =
            |selection| dry_run_description(&fixture.plan(&manuals, selection, None), binary);
        let cannot_query = "whose value --dry-run does not query";

        assert_eq!(
            describe(InfoSelection::Stale),
            [format!(
                "  INFO  3 manuals and info/dir are up to date; 1 include emacsver.texi, {cannot_query}"
            )]
        );
        assert_eq!(
            describe(InfoSelection::All),
            [
                "  export Org manuals with neomacs; compile 3 unsplit manuals with makeinfo/install-info"
            ]
        );

        // Repairs that compile nothing.  What would be kept unverified is
        // still said.
        fs::remove_file(fixture.output().join("dir")).unwrap();
        put(&fixture.output().join("notes.info"), "stray");
        assert_eq!(
            describe(InfoSelection::Stale),
            [
                "  INFO  regenerate the directory index".to_owned(),
                "  INFO  remove notes.info from the published set".to_owned(),
                format!(
                    "  INFO  1 of the manuals that would be kept include emacsver.texi, {cannot_query}"
                ),
            ]
        );

        // What would be kept is said separately from what would be compiled.
        put(
            &docs.join("misc/b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        assert_eq!(
            describe(InfoSelection::Stale),
            [
                "  compile 1 unsplit manuals with makeinfo/install-info".to_owned(),
                "  INFO  regenerate the directory index".to_owned(),
                "  INFO  remove notes.info from the published set".to_owned(),
                format!(
                    "  INFO  1 of the manuals that would be kept include emacsver.texi, {cannot_query}"
                ),
            ]
        );
    }

    #[test]
    fn an_org_include_is_followed_by_its_mode() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        put(&misc.join("chapter.inc"), "#+include: \"details.org\"\n");
        put(&misc.join("details.org"), "Details.\n");
        put(&misc.join("literal.org"), "#+include: \"elsewhere.org\"\n");
        put(&misc.join("elsewhere.org"), "Elsewhere.\n");
        // An include is Org content whatever the file is called, unless it
        // names a block type.
        put(
            &misc.join("org.org"),
            &format!("{ORG}#+include: \"chapter.inc\"\n#+include: \"literal.org\" example\n"),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let org = keys(&plan, fixture.repo(), "org");
        for key in [
            "docs/misc/chapter.inc",
            "docs/misc/details.org",
            "docs/misc/literal.org",
        ] {
            assert!(
                org.contains(key),
                "{key} is not a prerequisite of org: {org:?}"
            );
        }
        // Inserted into the block, so not read for more.
        assert!(!org.contains("docs/misc/elsewhere.org"), "{org:?}");
    }

    #[test]
    fn an_org_include_names_its_file_without_its_selector() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        put(
            &misc.join("chapter.org"),
            "* Intro\n#+include: \"details.org\"\n",
        );
        put(&misc.join("details.org"), "Details.\n");
        put(
            &misc.join("org.org"),
            &format!("{ORG}#+include: \"chapter.org::*Intro\"\n"),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        let org = keys(&plan, fixture.repo(), "org");
        for key in ["docs/misc/chapter.org", "docs/misc/details.org"] {
            assert!(
                org.contains(key),
                "{key} is not a prerequisite of org: {org:?}"
            );
        }

        // A change inside the selected part of the file.
        put(&misc.join("details.org"), "Details, edited.\n");
        assert_eq!(
            fixture.recompiled(&fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"))),
            ["org"]
        );
    }

    #[test]
    fn an_exported_manual_follows_its_org_sources_and_the_exporter() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let stale = || fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));

        put(
            &docs.join("misc/org.org"),
            &ORG.replace("Hello", "Hello, edited"),
        );
        let mut plan = stale();
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "docs/misc/org.org changed");
        assert!(plan.exports_org());
        fixture.publish(&mut plan, "31.1");

        // doc/misc/Makefile.in:261-265.
        put(&docs.join("misc/org-setup.org"), "#+options: toc:t\n");
        let mut plan = stale();
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "docs/misc/org-setup.org changed");
        fixture.publish(&mut plan, "31.1");

        // doc/misc/Makefile.in:250.
        put(
            &fixture.repo().join(ORG_EXPORTER),
            ";; ox-texinfo, edited\n",
        );
        let mut plan = stale();
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "lisp/org/ox-texinfo.el changed");
        assert!(plan.exports_org());
        fixture.publish(&mut plan, "31.1");

        // The `version` macro of the setup file reads it at export time.
        put(
            &fixture.repo().join(ORG_VERSION_SOURCE),
            ";; Version: 9.9\n",
        );
        let plan = stale();
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(plan.reasons[&2], "lisp/org/org.el changed");
    }

    /// The template is read again to write the file makeinfo compiles from.
    #[test]
    fn a_version_file_edited_after_planning_is_not_published() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let generated = fixture.repo().join("generated");
        put(
            &generated.join("emacsver.texi"),
            "@set EMACSVER 31.1, edited during the build\n",
        );
        put(&generated.join("org.texi"), EXPORTED_ORG);
        record_exports(&mut plan, &generated, fixture.tree(), "31.1").unwrap();

        let error = compile_and_publish(
            &manuals,
            &generated,
            &fixture.repo().join("stage"),
            &fixture.output(),
            &plan,
            &fixture.publication("31.1"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(
                "emacsver.texi changed while the Info manuals were built; nothing was published"
            ),
            "{error}"
        );
        assert!(!fixture.output().exists());
    }

    /// A prerequisite that cannot be read must not stop the plan: the
    /// reference of an export that is already obsolete is walked before the
    /// next export runs, and that would never run.  What makeinfo makes of
    /// the file is makeinfo's: it reads nothing from a directory.
    #[test]
    fn an_unreadable_prerequisite_does_not_stop_planning() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        put(&misc.join("old.texi"), "Old.\n");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let export = EXPORTED_ORG.replace(
            "@include doclicense.texi",
            "@include doclicense.texi\n@include old.texi",
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish_export(&mut plan, "31.1", &export).unwrap();

        // The next export does not read the file; the last one did.
        fs::remove_file(misc.join("old.texi")).unwrap();
        fs::create_dir(misc.join("old.texi")).unwrap();
        put(
            &misc.join("org.org"),
            &ORG.replace("Hello", "Hello, edited"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        fixture.publish(&mut plan, "31.1");
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );

        // A manual that does read such a file is planned as well.  makeinfo
        // reads nothing from the directory, so the manual is published as
        // makeinfo made it, and the record says what the tree held.
        fs::remove_file(misc.join("deep.texi")).unwrap();
        fs::create_dir(misc.join("deep.texi")).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(plan.reasons[&0], "docs/misc/deep.texi changed");
        fixture.publish(&mut plan, "31.1");
        assert!(!read(&fixture.output().join("a.info")).contains("Deep."));
        assert!(
            fixture
                .stamp()
                .contains(&format!("input {UNREADABLE}  docs/misc/deep.texi"))
        );
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_info_directory_is_not_trusted() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let output = fixture.output();
        let kept = fixture.repo().join("kept");
        fs::rename(&output, &kept).unwrap();
        std::os::unix::fs::symlink(&kept, &output).unwrap();

        assert!(
            !fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .compared
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        let published = fs::symlink_metadata(&output).unwrap();
        assert!(published.is_dir());
        assert!(!published.file_type().is_symlink());
    }

    #[test]
    fn raw_texinfo_blocks_are_not_read_for_directives() {
        let fixture = Fixture::new();
        put(
            &fixture.docs().join("misc/a.texi"),
            &A_TEXI.replace(
                "@bye",
                "@verbatim\n@include .\n@end verbatim\n@ignore\n@include never-read.texi\n@end ignore\n@bye",
            ),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let a = keys(&plan, fixture.repo(), "a");
        assert!(!a.contains("docs/misc"), "a reads its own directory: {a:?}");
        assert!(!a.contains("docs/misc/never-read.texi"), "{a:?}");
        fixture.publish(&mut plan, "31.1");
        assert!(read(&fixture.output().join("a.info")).contains("@include ."));
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    /// A file an export generates exists only while a build runs, and comes
    /// first on the include path then.
    #[test]
    fn a_manual_that_reads_an_exported_texinfo_is_always_compiled() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        put(
            &docs.join("misc/a.texi"),
            &A_TEXI.replace("@bye", "@verbatiminclude org.texi\n@bye"),
        );
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");

        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["a"]);
        assert_eq!(
            plan.reasons[&0],
            "reads org.texi, which an export generates"
        );
        assert!(plan.needs_export());
        assert!(!plan.exports_org());
        // So the export runs for it, and makeinfo finds the file.
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
    }

    /// The export runs on the runtime, whose Lisp tree is the one the editor
    /// loads the exporter from.
    #[test]
    fn the_exporter_is_recorded_from_the_runtime_root() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let runtime = fixture.repo().join("runtime");
        put(
            &runtime.join(ORG_EXPORTER),
            ";; ox-texinfo, as the runtime has it\n",
        );
        let tree = Tree {
            docs: &docs,
            repo: fixture.repo(),
            runtime: &runtime,
            home: Some(&fixture.home),
        };
        let output = runtime.join("info");
        let mut first = plan(&manuals, tree, &output, InfoSelection::All, Some("31.1")).unwrap();
        let generated = fixture.repo().join("generated");
        put(&generated.join("emacsver.texi"), "@set EMACSVER 31.1\n");
        put(&generated.join("org.texi"), EXPORTED_ORG);
        record_exports(&mut first, &generated, tree, "31.1").unwrap();
        compile_and_publish(
            &manuals,
            &generated,
            &fixture.repo().join("stage"),
            &output,
            &first,
            &Publication {
                tree,
                version: "31.1",
                tools: host_tools().unwrap(),
            },
        )
        .unwrap();

        // The repository's copy is not the one this export loads.
        put(
            &fixture.repo().join(ORG_EXPORTER),
            ";; ox-texinfo, edited in the repository\n",
        );
        assert!(
            plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1"))
                .unwrap()
                .is_noop()
        );

        put(
            &runtime.join(ORG_EXPORTER),
            ";; ox-texinfo, edited in the runtime\n",
        );
        let stale = plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1")).unwrap();
        assert_eq!(fixture.recompiled(&stale), ["org"]);
        assert_eq!(stale.reasons[&2], "runtime/lisp/org/ox-texinfo.el changed");
    }

    /// A file can be included as a block and as Org content.  Recording it
    /// for the block must not keep its own includes from being read, in
    /// either order.
    #[test]
    fn an_org_file_read_both_ways_is_followed() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        put(&misc.join("chapter.org"), "#+include: \"details.org\"\n");
        put(&misc.join("details.org"), "Details.\n");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let prerequisites = |includes: &str| {
            put(&misc.join("org.org"), &format!("{ORG}{includes}"));
            let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
            keys(&plan, fixture.repo(), "org")
        };

        for includes in [
            "#+include: \"chapter.org\" example\n#+include: \"chapter.org\"\n",
            "#+include: \"chapter.org\"\n#+include: \"chapter.org\" example\n",
        ] {
            let org = prerequisites(includes);
            assert!(
                org.contains("docs/misc/details.org"),
                "{includes:?}: {org:?}"
            );
        }

        // Included only as a block, it is hashed and not expanded.
        let org = prerequisites("#+include: \"chapter.org\" example\n");
        assert!(org.contains("docs/misc/chapter.org"), "{org:?}");
        assert!(!org.contains("docs/misc/details.org"), "{org:?}");
    }

    #[test]
    fn a_home_relative_org_include_is_read_from_the_home_directory() {
        let fixture = Fixture::new();
        put(&fixture.home.join("chapter.org"), "* Chapter\n");
        put(
            &fixture.docs().join("misc/org.org"),
            &format!("{ORG}#+include: \"~/chapter.org\"\n"),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let org = keys(&plan, fixture.repo(), "org");
        assert!(org.contains("home/chapter.org"), "{org:?}");

        // The exporter substitutes environment variables in a name, which
        // the planner cannot follow.
        put(
            &fixture.docs().join("misc/org.org"),
            &format!("{ORG}#+include: \"$MANUAL/chapter.org\"\n"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["org"]);
        assert_eq!(
            plan.reasons[&2],
            "includes $MANUAL/chapter.org, which the planner cannot resolve"
        );
    }

    /// `expand-file-name` removes `missing/..` although `missing` is not in
    /// the tree, under `~` as elsewhere.  A path read as it is written would
    /// be found absent.
    #[test]
    fn an_org_include_path_is_simplified_without_looking_at_the_tree() {
        let fixture = Fixture::new();
        let misc = fixture.docs().join("misc");
        put(&misc.join("chapter.org"), "* Chapter\n");
        put(&misc.join("again.org"), "Again.\n");
        put(&fixture.home.join("second.org"), "* Second\n");
        put(
            &misc.join("org.org"),
            &format!(
                "{ORG}#+include: \"missing/../chapter.org\"\n#+include: \"././again.org\"\n#+include: \"~/missing/../second.org\"\n"
            ),
        );
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        let org = keys(&plan, fixture.repo(), "org");
        for key in [
            "docs/misc/chapter.org",
            "docs/misc/again.org",
            "home/second.org",
        ] {
            assert!(
                org.contains(key),
                "{key} is not a prerequisite of org: {org:?}"
            );
        }
        assert!(!org.iter().any(|key| key.contains("missing")), "{org:?}");
    }

    /// A computed name can stand for a file an export generates.  The planner
    /// cannot know which, so the export is made to run for that manual.
    #[test]
    fn a_computed_name_requests_the_export_it_may_read() {
        let fixture = Fixture::new();
        let docs = fixture.docs();
        put(
            &docs.join("misc/a.texi"),
            &A_TEXI.replace(
                "@bye",
                "@set sample org.texi\n@verbatiminclude @value{sample}\n@bye",
            ),
        );
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let mut plan = fixture.plan(&manuals, InfoSelection::All, Some("31.1"));
        fixture.publish(&mut plan, "31.1");

        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(plan.needs_export());
        assert!(!plan.exports_org());
        // The fixture stages an export only when the plan asks for one, as
        // the build does: makeinfo finds the file because the plan did.
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        fixture.publish(&mut plan, "31.1");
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
        let valid = fixture.stamp();
        let digest = "0".repeat(64);
        let rest = valid.lines().skip(1).collect::<Vec<_>>().join("\n");
        let without = |prefix: &str| {
            valid
                .lines()
                .filter(|line| !line.starts_with(prefix))
                .map(String::from)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n"
        };
        let first_input = valid
            .lines()
            .find(|line| line.starts_with("input "))
            .unwrap()
            .to_owned();
        let first_input = first_input.as_str();
        for text in [
            String::new(),
            format!("NEOMACS-INFO-INPUTS v2\n{rest}"),
            // The stamp is per manual; a bare list of digests is not one.
            format!("{INPUTS_HEADER}\n{digest}  docs/misc/a.texi\nindex {digest}\n"),
            without("index "),
            without("output "),
            without("manual org"),
            valid.replace("manual b", "manual a"),
            format!("{INPUTS_HEADER}\nmystery x\n{rest}"),
            valid.replacen(
                first_input,
                &format!("input not-a-digest{}", &first_input["input ".len() + 64..]),
                1,
            ),
            format!("{valid}{first_input}\n"),
            format!("{valid}index {digest}\n"),
        ] {
            fs::write(fixture.output().join(INPUTS), &text).unwrap();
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
    fn the_stamp_round_trips_what_each_manual_was_built_from() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();
        let repo = fixture.repo();
        let text = fixture.stamp();
        let published = parse_stamp(&text, &manuals).unwrap();
        assert_eq!(published.manuals.len(), manuals.len());

        // Each block names the file published for its manual, and exactly the
        // prerequisites a plan of the same tree records for it.
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        for (index, manual) in manuals.iter().enumerate() {
            let block = &published.manuals[&manual.name];
            assert_eq!(
                block.output,
                sha256_hex(&fs::read(fixture.output().join(manual.info_file())).unwrap()),
                "{}",
                manual.name
            );
            let planned: BTreeMap<String, String> = plan.recorded[index]
                .inputs
                .iter()
                .map(|(input, digest)| (input_key(repo, input), digest.clone()))
                .collect();
            assert_eq!(block.inputs, planned, "{}", manual.name);
        }
        assert_eq!(
            published.index,
            sha256_hex(&fs::read(fixture.output().join("dir")).unwrap())
        );
        assert_eq!(
            published.manuals["org"].exports,
            [Reference::Include("doclicense.texi".to_owned())]
        );

        // Fixed order, so a set can be compared by its stamp.
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], INPUTS_HEADER);
        assert_eq!(lines[1], "manual a");
        assert_eq!(
            lines[lines.len() - 1],
            &format!("index {}", published.index)
        );
        assert!(lines.iter().all(|line| !line.is_empty()));
        let mut previous = String::new();
        for line in lines {
            if let Some((_, key)) = line.split_once("input ") {
                let key = key.split_once("  ").unwrap().1;
                assert!(previous.as_str() < key, "{key} follows {previous}");
                previous = key.to_owned();
            }
            if line.starts_with("manual ") {
                previous = String::new();
            }
        }
    }

    #[test]
    fn a_missing_index_or_a_stray_file_republishes_without_recompiling() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();

        put(&fixture.output().join("notes.info"), "stray");
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(fixture.recompiled(&plan).is_empty());
        assert_eq!(plan.foreign, ["notes.info"]);
        assert!(!plan.is_noop());

        fs::remove_file(fixture.output().join("dir")).unwrap();
        let plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert!(plan.index_stale);
        assert!(!plan.is_noop());

        // The plan keeps every manual, so no compiler is run.
        let mut publication = fixture.publication("31.1");
        publication.tools.makeinfo = OsString::from("no-such-makeinfo");
        compile_and_publish(
            &manuals,
            &fixture.repo().join("generated"),
            &fixture.repo().join("stage"),
            &fixture.output(),
            &plan,
            &publication,
        )
        .unwrap();
        assert!(file_digest(&fixture.output().join("dir")).is_some());
        assert!(file_digest(&fixture.output().join("a.info")).is_some());
        assert!(!fixture.output().join("notes.info").exists());
        assert!(
            fixture
                .plan(&manuals, InfoSelection::Stale, Some("31.1"))
                .is_noop()
        );
    }

    #[test]
    fn a_partial_publish_carries_current_manuals_over() {
        let fixture = Fixture::new();
        fixture.publish_all("31.1");
        let a = read(&fixture.output().join("a.info"));
        let docs = fixture.docs();
        let manuals = inventory(&docs, INVENTORY).unwrap();

        put(
            &docs.join("misc/b.texi"),
            &B_TEXI.replace("@top B", "@top B, edited"),
        );
        let mut plan = fixture.plan(&manuals, InfoSelection::Stale, Some("31.1"));
        assert_eq!(fixture.recompiled(&plan), ["b"]);
        fixture.publish(&mut plan, "31.1");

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

    /// GNU maintains its extra dependencies by hand; the prerequisites here
    /// must cover them.  Absent ones are recorded too: `tramp.texi` guards
    /// `@include trampinst.texi` with `@ifset installchapter`.  A file appearing
    /// for one changes the Info output.  What a raw block only shows is not read.
    #[test]
    fn prerequisites_cover_the_lists_gnu_maintains_by_hand() {
        let repo = crate::repository_root();
        let docs = repo.join("docs");
        let manuals = inventory(&docs, INFO_FILES).unwrap();
        let mut prerequisites = Prerequisites::new(
            Tree {
                docs: &docs,
                repo: &repo,
                runtime: &repo,
                home: None,
            },
            Some("31.1"),
            &manuals,
        );
        let mut inputs = BTreeMap::new();
        for manual in &manuals {
            inputs.insert(
                manual.name.as_str(),
                prerequisites.inputs(manual, &[]).unwrap(),
            );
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
        // Read at export time by org-setup.org's `version` macro, and by that
        // manual only: modus-themes.org defines its versions itself.
        has("org", ORG_VERSION_SOURCE);
        assert!(
            !inputs["modus-themes"].contains(&Input::File(repo.join(ORG_VERSION_SOURCE))),
            "modus-themes reads {}",
            ORG_VERSION_SOURCE
        );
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
        assert_eq!(
            absent,
            BTreeSet::from(["docs/misc/trampinst.texi".to_owned()])
        );
        // The Lisp intro's images sit in `@tex` blocks for the printed
        // figures (emacs-lisp-intro.texi:9581-9584); Info output prints the
        // text figures beside them, so their files are not read.
        assert!(
            !inputs["eintr"].contains(&Input::File(repo.join("docs/lispintro/cons-1.txt"))),
            "eintr does not read cons-1.txt for Info output"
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
        let tree = Tree {
            docs: root.path(),
            repo: root.path(),
            runtime: root.path(),
            home: None,
        };
        let publication = Publication {
            tree,
            version: "31.1",
            tools,
        };
        let first = plan(&manuals, tree, &output, InfoSelection::All, Some("31.1")).unwrap();
        compile_and_publish(
            &manuals,
            root.path(),
            &root.path().join("stage"),
            &output,
            &first,
            &publication,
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
        // the asset published beside the manual, and the files published.
        let published = parse_stamp(&read(&output.join(INPUTS)), &manuals).unwrap();
        let fixture = &published.manuals["fixture"];
        assert_eq!(
            fixture.output,
            sha256_hex(&fs::read(output.join("fixture.info")).unwrap())
        );
        assert_eq!(
            fixture.assets,
            BTreeMap::from([("fixture.jpg".to_owned(), sha256_hex(b"image fixture"))])
        );
        assert_eq!(
            fixture.inputs,
            BTreeMap::from([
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
            ])
        );
        assert_eq!(
            published.index,
            sha256_hex(&fs::read(output.join("dir")).unwrap())
        );
        // What was published is what the stamp says it is.
        assert!(
            plan(&manuals, tree, &output, InfoSelection::Stale, Some("31.1"))
                .unwrap()
                .is_noop()
        );
    }

    #[test]
    fn info_failed_compilation_does_not_replace_existing_manuals() {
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
        let tree = Tree {
            docs: root.path(),
            repo: root.path(),
            runtime: root.path(),
            home: None,
        };
        let plan = plan(&manuals, tree, &old, InfoSelection::All, Some("31.1")).unwrap();
        let publication = Publication {
            tree,
            version: "31.1",
            tools: host_tools().unwrap(),
        };
        assert!(
            compile_and_publish(
                &manuals,
                root.path(),
                &root.path().join("stage"),
                &old,
                &plan,
                &publication,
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

    #[test]
    fn windows_msys2_auto_detects_usr_bin_makeinfo_via_sibling_perl() {
        let scratch = tempfile::tempdir().unwrap();
        let msys = scratch.path().join("msys64");
        let usr_bin = msys.join("usr").join("bin");
        fs::create_dir_all(&usr_bin).unwrap();
        let makeinfo = usr_bin.join("makeinfo");
        let perl = usr_bin.join("perl.exe");
        let install_info = usr_bin.join("install-info.exe");
        fs::write(&makeinfo, b"#!/usr/bin/perl\n").unwrap();
        fs::write(&perl, b"").unwrap();
        fs::write(&install_info, b"").unwrap();

        let empty_path = scratch.path().join("empty-path");
        fs::create_dir_all(&empty_path).unwrap();

        let resolved_makeinfo = resolve_host_tool(
            None,
            "makeinfo",
            scratch.path(),
            Some(empty_path.as_os_str()),
            std::slice::from_ref(&msys),
            true,
        );
        assert_eq!(resolved_makeinfo, makeinfo.as_os_str());

        let resolved_install = resolve_host_tool(
            None,
            "install-info",
            scratch.path(),
            Some(empty_path.as_os_str()),
            std::slice::from_ref(&msys),
            true,
        );
        assert_eq!(resolved_install, install_info.as_os_str());

        let cmd = texinfo_command_for(&resolved_makeinfo, true).unwrap();
        assert_eq!(cmd.get_program(), perl.as_os_str());
        let args: Vec<&std::ffi::OsStr> = cmd.get_args().collect();
        assert_eq!(args, vec![makeinfo.as_os_str()]);
    }

    #[test]
    fn windows_msys2_prefers_mingw64_bat_and_honors_env_and_path() {
        let scratch = tempfile::tempdir().unwrap();
        let msys = scratch.path().join("msys64");
        let mingw_bin = msys.join("mingw64").join("bin");
        let usr_bin = msys.join("usr").join("bin");
        fs::create_dir_all(&mingw_bin).unwrap();
        fs::create_dir_all(&usr_bin).unwrap();
        let bat = mingw_bin.join("makeinfo.bat");
        let usr_makeinfo = usr_bin.join("makeinfo");
        let usr_perl = usr_bin.join("perl.exe");
        fs::write(&bat, b"@echo off\n").unwrap();
        fs::write(&usr_makeinfo, b"#!/usr/bin/perl\n").unwrap();
        fs::write(&usr_perl, b"").unwrap();

        // mingw64/bin/makeinfo.bat wins over usr/bin/makeinfo and runs directly.
        let empty_path = scratch.path().join("empty-path");
        fs::create_dir_all(&empty_path).unwrap();
        let resolved = resolve_host_tool(
            None,
            "makeinfo",
            scratch.path(),
            Some(empty_path.as_os_str()),
            std::slice::from_ref(&msys),
            true,
        );
        assert_eq!(resolved, bat.as_os_str());
        let cmd = texinfo_command_for(&resolved, true).unwrap();
        assert_eq!(cmd.get_program(), bat.as_os_str());
        assert_eq!(cmd.get_args().count(), 0);

        // Explicit MAKEINFO env var always wins over auto-detection.
        let explicit = resolve_host_tool(
            Some(usr_makeinfo.clone().into_os_string()),
            "makeinfo",
            scratch.path(),
            Some(empty_path.as_os_str()),
            std::slice::from_ref(&msys),
            true,
        );
        assert_eq!(explicit, usr_makeinfo.as_os_str());

        // Existing makeinfo on PATH wins over MSYS2 auto-detection.
        let path_dir = scratch.path().join("on-path");
        fs::create_dir_all(&path_dir).unwrap();
        fs::write(path_dir.join("makeinfo.exe"), b"").unwrap();
        let on_path = resolve_host_tool(
            None,
            "makeinfo",
            scratch.path(),
            Some(path_dir.as_os_str()),
            std::slice::from_ref(&msys),
            true,
        );
        assert_eq!(on_path, OsString::from("makeinfo"));
    }
}
