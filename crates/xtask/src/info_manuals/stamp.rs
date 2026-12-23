//! Content-digest freshness planning, `.neomacs-info-manifest` /
//! `.neomacs-info-inputs` stamp persistence, and dry-run reporting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::Result;

use super::scan::{Input, Prerequisites, Reference, describe, input_key, sha256_hex};
use super::{
    ABSENT, INPUTS, INPUTS_HEADER, InfoSelection, MANIFEST, MAX_LISTED, Manual, Tree, UNREADABLE,
};

/// One manual's standing against the published set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Freshness {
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
pub(super) struct Recorded {
    /// Every prerequisite with its digest.  A digest a dry run cannot know is
    /// left out; a dry run never publishes.
    pub(super) inputs: Vec<(Input, String)>,
    /// The references of the Texinfo an export generated, kept for the plan
    /// that follows.
    pub(super) exports: Vec<Reference>,
    /// The files published for a manual the plan keeps, with the digest the
    /// plan verified.  The publish copies them, and copies what it verified.
    pub(super) kept: Vec<(String, String)>,
}

/// What a build does with the published set.
#[derive(Debug)]
pub(super) struct InfoPlan<'a> {
    pub(super) manuals: &'a [Manual],
    /// Per manual, in inventory order.
    pub(super) freshness: Vec<Freshness>,
    /// Why a manual is stale, by inventory position.
    pub(super) reasons: BTreeMap<usize, String>,
    /// Per manual, in inventory order.
    pub(super) recorded: Vec<Recorded>,
    /// A published set was compared against.  Without one every manual is
    /// stale for that reason alone, which is an ordinary first build.
    pub(super) compared: bool,
    /// `info/dir` is missing, or not the file the last publish wrote.
    pub(super) index_stale: bool,
    /// Files in the published directory that no publish writes.
    pub(super) foreign: Vec<String>,
    /// The manuals, by inventory position, that read a Texinfo file an export
    /// generates, or name a file by an expression the planner cannot follow,
    /// which may be one.
    pub(super) readers: BTreeSet<usize>,
}

impl<'a> InfoPlan<'a> {
    /// Nothing would change in the published directory.
    pub(super) fn is_noop(&self) -> bool {
        !self.freshness.contains(&Freshness::Stale) && !self.index_stale && self.foreign.is_empty()
    }

    pub(super) fn recompiled(&self) -> impl Iterator<Item = usize> + '_ {
        self.freshness
            .iter()
            .enumerate()
            .filter_map(|(index, freshness)| (*freshness == Freshness::Stale).then_some(index))
    }

    pub(super) fn unverified(&self) -> usize {
        self.freshness
            .iter()
            .filter(|freshness| **freshness == Freshness::Unverified)
            .count()
    }

    /// An exported manual is compiled again, so its Texinfo is made again.
    pub(super) fn exports_org(&self) -> bool {
        self.manuals
            .iter()
            .zip(&self.freshness)
            .any(|(manual, freshness)| manual.is_exported() && *freshness == Freshness::Stale)
    }

    /// The export has to run: for a manual of its own that is compiled again,
    /// or for another manual that is compiled again and reads what it makes,
    /// or may read it through a name the planner cannot follow.  That file
    /// exists only while a build runs.
    pub(super) fn needs_export(&self) -> bool {
        self.exports_org() || self.recompiled().any(|index| self.readers.contains(&index))
    }
}

/// Decide what `selection` does with the published set in `output`.  Reads the
/// tree and writes nothing.
pub(super) fn plan<'a>(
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
pub(super) fn kept_files(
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
pub(super) fn compare(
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

pub(super) fn manifest(manuals: &[Manual]) -> String {
    let mut manifest = String::new();
    for manual in manuals {
        manifest.push_str(&manual.info_file());
        manifest.push('\n');
    }
    manifest
}

/// What the stamp of a published set says.
#[derive(Debug)]
pub(super) struct Published {
    pub(super) manuals: BTreeMap<String, PublishedManual>,
    /// Digest of the published directory index.
    pub(super) index: String,
}

/// What one manual was built from, and as.
#[derive(Debug)]
pub(super) struct PublishedManual {
    /// Digest of the published Info file.
    pub(super) output: String,
    /// Digest of each published asset, by basename.
    pub(super) assets: BTreeMap<String, String>,
    /// Digest of each prerequisite, keyed as the stamp names it.
    pub(super) inputs: BTreeMap<String, String>,
    /// The references of the Texinfo an export generated.
    pub(super) exports: Vec<Reference>,
}

/// The stamp of a complete published set for this inventory.  Anything else --
/// no directory, a manifest from another inventory, a missing, irregular or
/// unreadable stamp -- leaves nothing to compare against, and every manual is
/// compiled again.
pub(super) fn read_published(output: &Path, manuals: &[Manual]) -> Option<Published> {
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
pub(super) fn parse_stamp(text: &str, manuals: &[Manual]) -> Option<Published> {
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

pub(super) fn parse_published_manual(lines: Vec<&str>, manual: &Manual) -> Option<PublishedManual> {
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

pub(super) fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The stamp of a staged set: one block per manual, then the index.

pub(super) fn write_stamp(output: &Path, plan: &InfoPlan<'_>, repo: &Path) -> Result<()> {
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
pub(super) fn staged_digest(path: &Path) -> Result<String> {
    let bytes =
        fs::read(path).map_err(|error| format!("read staged {}: {error}", path.display()))?;
    if bytes.is_empty() {
        return Err(format!("the staged {} has no content", path.display()).into());
    }
    Ok(sha256_hex(&bytes))
}

/// The text of a regular file.  A symbolic link is not followed: packaging
/// rejects one, so the set is published again instead of being trusted.
pub(super) fn regular_file_text(path: &Path) -> Option<String> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    fs::read_to_string(path).ok()
}

/// The digest of a published file: `None` unless it is a regular file with
/// content.  A symbolic link does not count, for the same reason.
pub(super) fn file_digest(path: &Path) -> Option<String> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() == 0 {
        return None;
    }
    Some(sha256_hex(&fs::read(path).ok()?))
}

/// The published directory holds exactly the files a publish writes.
pub(super) fn foreign_files(output: &Path, manuals: &[Manual]) -> Result<Vec<String>> {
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
pub(super) fn print_rebuilds(plan: &InfoPlan<'_>) {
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
pub(super) fn dry_run_description(plan: &InfoPlan<'_>, binary: &Path) -> Vec<String> {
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
