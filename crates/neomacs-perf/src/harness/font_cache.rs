//! The host's per-user fontconfig cache, carried into every run's sandbox.
//!
//! Every run starts in a fresh sandbox, so its `XDG_CACHE_HOME` is empty.
//! Fontconfig keeps one cache file per font directory and checks each one
//! against the directory it describes. When the system cache
//! (`/var/cache/fontconfig`, written by `fc-cache` at package install) is
//! out of date for a directory, fontconfig rescans that directory and writes
//! the result to the per-user cache under `XDG_CACHE_HOME`. A user's session
//! pays for that rescan once; an empty sandbox pays for it on every launch,
//! inside the timed window, for both editors.
//!
//! So the harness copies the host's per-user cache into the sandbox before
//! launch, which is the state a user's session starts in, and after the run
//! checks that fontconfig wrote no cache file. A write means the run paid
//! for a rescan: the measurement is rejected rather than silently inflated.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use neomacs_atomic_publish::non_publishing::StageDir;
use neomacs_melpa_test_support::MelpaSandbox;
use serde::Serialize;

use crate::artifact_store::write_json_atomically;
use crate::{ArtifactFile, ArtifactKind};

/// The directory fontconfig's `<cachedir prefix="xdg">fontconfig</cachedir>`
/// names below `XDG_CACHE_HOME`.
const FONTCONFIG_CACHE: &str = "fontconfig";

/// The run artifact recording which cache the sandbox started with.
const SEED_RECORD_FILE: &str = "font-cache-seed.json";

/// The host's per-user fontconfig cache directory, by the XDG Base Directory
/// rule fontconfig follows: an absolute `XDG_CACHE_HOME`, else
/// `$HOME/.cache`. Relative and empty values are ignored, as the
/// specification requires.
fn host_font_cache_dir(
    xdg_cache_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let nonempty = |value: Option<OsString>| value.filter(|value| !value.is_empty());
    if let Some(cache) = nonempty(xdg_cache_home)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Some(cache.join(FONTCONFIG_CACHE));
    }
    nonempty(home).map(|home| PathBuf::from(home).join(".cache").join(FONTCONFIG_CACHE))
}

/// The cache a run's sandbox started with.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub(super) enum FontCacheSeed {
    /// The host's per-user cache was copied into the sandbox: `entries`
    /// counts the entries copied, not those the sandbox already had.
    Copied { source: PathBuf, entries: usize },
    /// The host has no per-user cache to copy: nothing at `searched`, or
    /// (`None`) neither `XDG_CACHE_HOME` nor `HOME` names one.
    HostHasNone { searched: Option<PathBuf> },
}

/// What decides whether fontconfig rewrote a cache entry.
#[derive(Clone, Debug, Eq, PartialEq)]
enum EntryStamp {
    File {
        len: u64,
        modified: Option<SystemTime>,
    },
    Link(PathBuf),
    /// Neither a file nor a link: fontconfig writes no such entry.
    Other,
}

/// One cache directory's entries by name.
#[derive(Debug, Default, Eq, PartialEq)]
struct Listing(BTreeMap<OsString, EntryStamp>);

impl Listing {
    /// The entries of `directory`; empty when it does not exist.
    fn read(directory: &Path) -> Result<Self, String> {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(read_error(directory, error)),
        };
        let mut listing = BTreeMap::new();
        for entry in entries {
            let entry = entry.map_err(|error| read_error(directory, error))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).map_err(|error| read_error(&path, error))?;
            let stamp = if metadata.is_symlink() {
                EntryStamp::Link(fs::read_link(&path).map_err(|error| read_error(&path, error))?)
            } else if metadata.is_file() {
                EntryStamp::File {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                }
            } else {
                EntryStamp::Other
            };
            listing.insert(entry.file_name(), stamp);
        }
        Ok(Self(listing))
    }

    /// Cache files in `self` that are missing from, or differ from, `before`.
    fn written_since(&self, before: &Self) -> Vec<String> {
        self.0
            .iter()
            .filter(|(name, stamp)| is_cache_file(name) && before.0.get(*name) != Some(stamp))
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect()
    }
}

fn read_error(path: &Path, error: io::Error) -> String {
    format!(
        "failed to read fontconfig cache {}: {error}",
        path.display()
    )
}

/// A per-directory cache file, `<hash>-<arch>.cache-<version>`. The
/// `CACHEDIR.TAG` marker and fontconfig's transient lock and `NEW` files are
/// not caches: writing them is no rescan.
fn is_cache_file(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.rsplit_once(".cache-"))
        .is_some_and(|(_, version)| {
            !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// A run sandbox's fontconfig cache: seeded before launch, checked after.
#[derive(Debug)]
pub(super) struct SandboxFontCache {
    directory: PathBuf,
    seeded: Listing,
    seed: FontCacheSeed,
}

impl SandboxFontCache {
    /// Seed `sandbox`'s cache from the harness process's own per-user cache
    /// and record the seed in `run_directory`.
    pub(super) fn seed(sandbox: &MelpaSandbox, run_directory: &Path) -> Result<Self, String> {
        let cache_home = sandbox
            .process_environment()
            .into_iter()
            .find_map(|(name, value)| (name == "XDG_CACHE_HOME").then(|| PathBuf::from(value)))
            .ok_or_else(|| "the run sandbox exports no XDG_CACHE_HOME".to_owned())?;
        let cache = Self::seed_from(
            &cache_home,
            host_font_cache_dir(std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("HOME")),
        )?;
        write_json_atomically(&run_directory.join(SEED_RECORD_FILE), &cache.seed)
            .map_err(|error| format!("failed to record the font cache seed: {error}"))?;
        Ok(cache)
    }

    /// The run artifact [`Self::seed`] wrote.
    pub(super) fn seed_artifact(&self) -> ArtifactFile {
        ArtifactFile {
            kind: ArtifactKind::FontCacheSeed,
            path: PathBuf::from(SEED_RECORD_FILE),
        }
    }

    /// Copy the cache at `host` (if any) into `cache_home`'s fontconfig
    /// directory, which this run owns.
    fn seed_from(cache_home: &Path, host: Option<PathBuf>) -> Result<Self, String> {
        let directory = cache_home.join(FONTCONFIG_CACHE);
        let seed = match host {
            None => FontCacheSeed::HostHasNone { searched: None },
            Some(source) => match copy_cache(&source, &directory)? {
                Some(entries) => FontCacheSeed::Copied { source, entries },
                None => FontCacheSeed::HostHasNone {
                    searched: Some(source),
                },
            },
        };
        let seeded = Listing::read(&directory)?;
        Ok(Self {
            directory,
            seeded,
            seed,
        })
    }

    #[cfg(test)]
    const fn seed_record(&self) -> &FontCacheSeed {
        &self.seed
    }

    /// Fail when fontconfig wrote a cache file since the seed: the run then
    /// rescanned a font directory inside its timed window.
    pub(super) fn verify_no_rescan(&self) -> Result<(), String> {
        let written = Listing::read(&self.directory)?.written_since(&self.seeded);
        if written.is_empty() {
            return Ok(());
        }
        const SHOWN: usize = 3;
        let mut names = written.iter().take(SHOWN).cloned().collect::<Vec<_>>();
        if written.len() > SHOWN {
            names.push(format!("and {} more", written.len() - SHOWN));
        }
        let cause = match &self.seed {
            FontCacheSeed::Copied { source, .. } => format!(
                "The host's per-user cache {} has no current entry for at least one font directory.",
                source.display()
            ),
            FontCacheSeed::HostHasNone {
                searched: Some(searched),
            } => format!(
                "The host has no per-user cache at {}, and the system cache is out of date for at \
                 least one font directory.",
                searched.display()
            ),
            FontCacheSeed::HostHasNone { searched: None } => {
                "Neither XDG_CACHE_HOME nor HOME names a per-user cache to seed from, and the \
                 system cache is out of date for at least one font directory."
                    .to_owned()
            }
        };
        Err(format!(
            "fontconfig wrote {} cache file(s) in the run's sandbox ({}), so the measurement \
             includes a font-directory rescan. {cause} Run `fc-cache` as this user to bring the \
             cache up to date, then measure again.",
            written.len(),
            names.join(", ")
        ))
    }
}

/// Copy the flat cache directory `source` into `destination`, keeping
/// fontconfig's version-alias links as links. `None` when `source` does not
/// exist.
///
/// An entry `destination` already has is kept: the scenario's untimed
/// provenance launches run in the sandbox before the seed, and a cache one
/// of them wrote is at least as current as the host's.
fn copy_cache(source: &Path, destination: &Path) -> Result<Option<usize>, String> {
    let entries = match fs::read_dir(source) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(read_error(source, error)),
    };
    let stage = StageDir::create(destination).map_err(|error| {
        format!(
            "failed to create the sandbox fontconfig cache {}: {error}",
            destination.display()
        )
    })?;
    let mut copied = 0;
    for entry in entries {
        let entry = entry.map_err(|error| read_error(source, error))?;
        let from = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| read_error(&from, error))?;
        let to = stage
            .join(entry.file_name())
            .map_err(|error| read_error(&from, error))?;
        if fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        let result = if file_type.is_symlink() {
            copy_link(&stage, &from, &entry.file_name())
        } else if file_type.is_file() {
            copy_resident(&stage, &from, &to)
        } else {
            continue;
        };
        result.map_err(|error| {
            format!(
                "failed to copy fontconfig cache entry {} into the sandbox: {error}",
                from.display()
            )
        })?;
        copied += 1;
    }
    Ok(Some(copied))
}

/// Copy the cache file at `from` to `to` by its bytes, so the copy's pages
/// are resident when the editor maps it, as the host cache's are in a
/// running session.
///
/// `fs::copy` may share the source's extents instead (`copy_file_range`
/// reflinks on xfs and btrfs), which leaves the copy with no resident page:
/// on one Linux host the editor's font catalog then took 75-85 ms to
/// discover instead of 54-58 ms, every page fault a disk read inside the
/// timed window. The copy is flushed before launch so the editor never maps
/// dirty pages.
fn copy_resident(stage: &StageDir, from: &Path, to: &Path) -> io::Result<()> {
    stage.write_at(to, &fs::read(from)?)?;
    flush(to)
}

#[cfg(unix)]
fn flush(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

/// Windows needs a writable handle to flush, and no Windows editor reads a
/// fontconfig cache.
#[cfg(not(unix))]
fn flush(_path: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn copy_link(stage: &StageDir, from: &Path, name: &std::ffi::OsStr) -> io::Result<()> {
    let target = fs::read_link(from)?;
    let link = stage.join(name)?;
    #[expect(
        clippy::disallowed_methods,
        reason = "Benchmark sandbox input: recreates a fontconfig cache alias inside the run's \
                  own sandbox directory; not a published artifact."
    )]
    let linked = std::os::unix::fs::symlink(target, link);
    linked
}

/// Without unix links, an alias becomes a copy of the cache it names.
#[cfg(not(unix))]
fn copy_link(stage: &StageDir, from: &Path, name: &std::ffi::OsStr) -> io::Result<()> {
    stage.copy_in(from, name).map(drop)
}

#[cfg(test)]
#[path = "tests/font_cache_test.rs"]
mod tests;
