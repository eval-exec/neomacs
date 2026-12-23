//! Texinfo `@include` / `@image` / `@verbatiminclude` and Org `#+include` /
//! `#+setupfile` prerequisite scanner.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::Result;

use super::{
    ABSENT, EMACSVER, EMACSVER_TEMPLATE, Manual, ManualSource, ORG_EXPORTER, ORG_VERSION_SOURCE,
    Tree, UNREADABLE, generated_exports, render_version,
};

/// A prerequisite of an Info manual.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Input {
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
pub(super) fn input_key(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => EMACSVER.to_owned(),
        Input::Generated(name) => format!("generated {name}"),
        Input::Unresolved(expression) => format!("unresolved {expression}"),
        Input::File(path) => repository_relative(repo, path),
    }
}

pub(super) fn describe(repo: &Path, input: &Input) -> String {
    match input {
        Input::EmacsVersion => "emacsver.texi (emacs-version)".to_owned(),
        Input::Generated(name) => format!("{name} (an export generates it)"),
        Input::Unresolved(expression) => expression.clone(),
        Input::File(path) => repository_relative(repo, path),
    }
}

pub(super) fn repository_relative(repo: &Path, path: &Path) -> String {
    path.strip_prefix(repo)
        .unwrap_or(path)
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// A file a Texinfo source reads while makeinfo turns it into Info.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Reference {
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
    pub(super) fn stamp_line(&self) -> String {
        let (kind, name) = match self {
            Self::Include(name) => ("include", name),
            Self::VerbatimInclude(name) => ("verbatim", name),
            Self::ImageText(name) => ("image", name),
        };
        format!("export {kind} {name}")
    }

    pub(super) fn from_stamp(text: &str) -> Option<Self> {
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
pub(super) const RAW_ENVIRONMENTS: [&str; 7] = [
    "verbatim", "ignore", "tex", "html", "xml", "docbook", "latex",
];

pub(super) fn texinfo_references(text: &str) -> Vec<Reference> {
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
pub(super) struct OrgInclude {
    /// The file as written, without the `::heading` or `::*search term` that
    /// may follow its name.
    pub(super) path: String,
    /// The file is Org, and is read for more includes.  A setup file always
    /// is.  An include is unless something other than the file's name and
    /// keyword arguments follows it: `example`, `export` and `src` put the
    /// file in that block, and any other word names a block to wrap it in.
    /// The exporter inserts the file as it is then
    /// (`org-export-parse-include-value` and
    /// `org-export--blindly-expand-include`, lisp/org/ox.el).
    pub(super) org: bool,
}

/// The keyword arguments an `#+include:` may carry after its file's name.
/// Each takes one value.
pub(super) const ORG_KEYWORDS: [&str; 4] = ["coding", "lines", "minlevel", "only-contents"];

/// Whether what follows an include's file name makes the file something
/// other than Org content.
pub(super) fn org_block(after: &str) -> bool {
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
pub(super) fn org_includes(text: &str) -> Vec<OrgInclude> {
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
pub(super) fn org_expand(path: &str, directory: &Path, home: Option<&Path>) -> Input {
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
pub(super) fn lexically_normalized(path: &Path) -> PathBuf {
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
pub(super) fn first_argument(rest: &str) -> &str {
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
pub(super) struct IncludePath {
    pub(super) working: PathBuf,
    pub(super) emacs: PathBuf,
    pub(super) misc: PathBuf,
}

impl IncludePath {
    pub(super) fn new(docs: &Path, working: &Path) -> Self {
        Self {
            working: working.to_path_buf(),
            emacs: docs.join("emacs"),
            misc: docs.join("misc"),
        }
    }

    /// The prerequisite an include argument names.  An absolute path, or one
    /// with a `.` or `..` component, is used as it stands and not searched for.
    pub(super) fn resolve(&self, name: &str) -> Input {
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
pub(super) struct Prerequisites<'a> {
    pub(super) tree: Tree<'a>,
    /// `emacs-version` of the editor that compiles the manuals.  `--dry-run`
    /// asks no editor and leaves it unset.
    pub(super) version: Option<&'a str>,
    pub(super) template: Option<String>,
    pub(super) files: BTreeMap<PathBuf, Scanned>,
    /// The Texinfo files an export generates, by name.
    pub(super) generated: BTreeSet<String>,
}

pub(super) struct Scanned {
    pub(super) digest: String,
    pub(super) texinfo: Vec<Reference>,
    pub(super) org: Vec<OrgInclude>,
}

impl<'a> Prerequisites<'a> {
    pub(super) fn new(tree: Tree<'a>, version: Option<&'a str>, manuals: &[Manual]) -> Self {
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
    pub(super) fn inputs(&mut self, manual: &Manual, exports: &[Reference]) -> Result<Vec<Input>> {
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
    pub(super) fn declared_inputs(&mut self, manual: &Manual) -> Result<Vec<Input>> {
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
    pub(super) fn read_inputs(
        &mut self,
        manual: &Manual,
        exports: &[Reference],
    ) -> Result<Vec<Input>> {
        self.referenced_inputs(
            exports,
            &IncludePath::new(self.tree.docs, &manual.directory()),
        )
    }

    /// `source` and every file it reads, following `@include` recursively.
    pub(super) fn texi_inputs(&mut self, source: &Path, path: &IncludePath) -> Result<Vec<Input>> {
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
    pub(super) fn referenced_inputs(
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
    pub(super) fn reference_inputs(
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
    pub(super) fn org_inputs(&mut self, org: &Path) -> Result<Vec<Input>> {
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
    pub(super) fn digest(&mut self, input: &Input) -> Result<Option<String>> {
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

    pub(super) fn scan(&mut self, path: &Path) -> Result<&Scanned> {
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

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
