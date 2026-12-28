use std::{
    io,
    path::{Path, PathBuf},
    str,
};

#[path = "src/build_info/pgo_instrumentation.rs"]
mod pgo_instrumentation;
pub(crate) use pgo_instrumentation::PgoInstrumentation;

impl PgoInstrumentation {
    pub(crate) fn from_encoded_rustflags(encoded: Option<&str>) -> Self {
        let mut tokens = encoded.unwrap_or_default().split('\u{1f}');
        while let Some(token) = tokens.next() {
            let option = if token == "-C" {
                tokens.next()
            } else {
                token.strip_prefix("-C")
            };
            if option.is_some_and(|option| {
                option == "profile-generate" || option.starts_with("profile-generate=")
            }) {
                return Self::ProfileGenerate;
            }
        }
        Self::None
    }

    pub(crate) const fn transport_value(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::ProfileGenerate => "profile-generate",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnedGitWorktree(PathBuf);

impl OwnedGitWorktree {
    pub(crate) fn from_canonical_roots(
        workspace_root: PathBuf,
        discovered_git_root: &Path,
        workspace_manifests_are_tracked: bool,
    ) -> Option<Self> {
        (workspace_manifests_are_tracked && workspace_root == discovered_git_root)
            .then_some(Self(workspace_root))
    }

    pub(crate) fn as_path(&self) -> &Path {
        &self.0
    }

    pub(crate) fn into_path_buf(self) -> PathBuf {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CargoProfileName<'a>(&'a str);

impl<'a> CargoProfileName<'a> {
    pub(crate) fn from_build_inputs(
        out_dir: &'a Path,
        explicitly_selected_profile: Option<&'a str>,
    ) -> Option<Self> {
        let artifact_directory = artifact_directory_from_out_dir(out_dir)?;

        if let Some(profile) = explicitly_selected_profile.filter(|profile| !profile.is_empty()) {
            let expected_artifact_directory = match profile {
                "dev" | "test" => "debug",
                "release" | "bench" => "release",
                custom => custom,
            };
            return (expected_artifact_directory == artifact_directory).then_some(Self(profile));
        }

        // Cargo exposes only the shared artifact directory for its built-in
        // aliases: dev/test use `debug`, and release/bench use `release`.
        // Never guess between them. Neomacs' build driver supplies the exact
        // selection; direct Cargo invocations without that hint report the
        // honest class. Custom profiles keep their exact directory/name.
        Some(Self(match artifact_directory {
            "debug" => "dev/test",
            "release" => "release/bench",
            custom => custom,
        }))
    }

    pub(crate) const fn as_str(self) -> &'a str {
        self.0
    }
}

/// Extract Cargo's profile artifact directory from a build-script `OUT_DIR`.
///
/// Cargo <= 1.99 used `<profile>/build/<package-hash>/out`; newer Cargo also
/// uses `<profile>/build/<package>/<hash>/out`. Both place `out` at the end
/// of the same relative path shape, so match the `build` component from the
/// right instead of assuming a fixed ancestor depth.
fn artifact_directory_from_out_dir(out_dir: &Path) -> Option<&str> {
    let components: Vec<_> = out_dir.components().collect();
    let is_build = |index: usize| {
        matches!(
            components.get(index),
            Some(std::path::Component::Normal(name)) if *name == std::ffi::OsStr::new("build")
        )
    };
    let profile_index = if components.len() >= 5 && is_build(components.len() - 4) {
        components.len() - 5
    } else if components.len() >= 4 && is_build(components.len() - 3) {
        components.len() - 4
    } else {
        return None;
    };
    let std::path::Component::Normal(name) = components.get(profile_index)? else {
        return None;
    };
    name.to_str().filter(|name| !name.is_empty())
}

/// Where the commit that `HEAD` names is recorded.  This decides what Cargo
/// must watch for a new commit to regenerate the embedded provenance: on a
/// branch `HEAD` is only a symbolic pointer that a commit never touches, and
/// the file that changes depends on how git stores the ref.
///
/// A path that does not exist is never watched: Cargo reports a missing
/// `rerun-if-changed` path as changed on every invocation, so naming one would
/// rerun the build script -- and recompile the package -- until it appeared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeadTarget {
    /// A detached `HEAD` holds the commit id itself.
    Detached,
    /// The files backend with a loose ref: the file a commit rewrites.
    Loose(PathBuf),
    /// The files backend with the ref packed, or not written yet.  The next
    /// commit creates a loose ref that overrides the packed value without
    /// touching `packed-refs`, so the directory that will hold it is watched,
    /// together with `packed-refs` when that file exists.  `loose_dir` is
    /// `None` when git reported no location for the ref.
    Packed {
        loose_dir: Option<PathBuf>,
        packed_refs: Option<PathBuf>,
    },
    /// The reftable backend: no loose or packed file exists, and every ref
    /// update rewrites the tables in this directory.
    Reftable(PathBuf),
}

impl HeadTarget {
    /// `symbolic_ref` is the output of `git symbolic-ref -q HEAD`, `None` for
    /// a detached `HEAD`.  The locations are what
    /// `git rev-parse --path-format=absolute --git-path` reports for the named
    /// ref (which git cannot answer for the reftable backend), `packed-refs`
    /// and `reftable`.
    pub(crate) fn resolve(
        symbolic_ref: Option<&str>,
        loose_ref: Option<PathBuf>,
        packed_refs: Option<PathBuf>,
        reftable: Option<PathBuf>,
    ) -> Self {
        if symbolic_ref.is_none() {
            return Self::Detached;
        }
        let packed_refs = packed_refs.filter(|path| path.is_file());
        if let Some(reftable) = reftable.filter(|path| path.is_dir()) {
            return Self::Reftable(reftable);
        }
        let Some(loose_ref) = loose_ref else {
            return Self::Packed {
                loose_dir: None,
                packed_refs,
            };
        };
        if loose_ref.is_file() {
            return Self::Loose(loose_ref);
        }
        Self::Packed {
            loose_dir: nearest_existing_directory(loose_ref.parent()),
            packed_refs,
        }
    }

    /// The ref-side watches; `HEAD` and the index are added by
    /// [`git_provenance_watches`].
    fn ref_watches(&self) -> Vec<PathBuf> {
        match self {
            Self::Detached => Vec::new(),
            Self::Loose(path) => vec![path.clone()],
            Self::Packed {
                loose_dir,
                packed_refs,
            } => loose_dir.iter().chain(packed_refs).cloned().collect(),
            Self::Reftable(directory) => vec![directory.clone()],
        }
    }
}

/// The paths a change to which can alter the embedded commit identity and
/// dirty state: `HEAD` plus wherever it resolves, and the index that
/// `git status --porcelain --untracked-files=no` reads the worktree against.
/// The tracked files themselves are the remaining input; see
/// [`tracked_file_paths`].
pub(crate) fn git_provenance_watches(
    head: PathBuf,
    target: HeadTarget,
    index: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut paths = vec![head];
    paths.extend(target.ref_watches());
    paths.extend(index);
    paths
}

/// The nearest ancestor of `dir` that exists.  git prunes empty ref
/// directories, so `refs/heads/feature` can be gone while
/// `refs/heads/feature/foo` is packed -- and a missing path is never watched.
fn nearest_existing_directory(dir: Option<&Path>) -> Option<PathBuf> {
    let mut dir = dir?;
    while !dir.is_dir() {
        dir = dir.parent()?;
    }
    Some(dir.to_path_buf())
}

/// The `cargo:rerun-if-changed` line naming `path`.  Two kinds of path cannot
/// be named at all, and each is an error rather than a path silently left out
/// of the dirty state: one containing a line break, which Cargo would read as
/// another instruction, and one ending in whitespace, which Cargo trims from
/// the end of the directive so the file would be watched under another name.
/// Leading and interior whitespace is kept verbatim.
pub(crate) fn rerun_if_changed_directive(path: &Path) -> io::Result<String> {
    let path = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "path is not UTF-8 and cannot be named in a cargo directive",
        )
    })?;
    if path.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("path {path:?} contains a line break, which would split the cargo directive"),
        ));
    }
    if path.ends_with(char::is_whitespace) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("path {path:?} ends in whitespace, which Cargo trims from the directive"),
        ));
    }
    Ok(format!("cargo:rerun-if-changed={path}"))
}

/// One line of git output: strict UTF-8 with only the command's terminal line
/// ending removed, since a ref name or path may legitimately contain other
/// whitespace.
pub(crate) fn git_output_line(raw: &[u8]) -> Result<&str, str::Utf8Error> {
    let text = str::from_utf8(raw)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    Ok(text.strip_suffix('\r').unwrap_or(text))
}

/// The tracked files of a worktree as absolute paths, from `git ls-files -z`.
///
/// These are the worktree inputs of the embedded dirty state, which vergen
/// computes with `git status --porcelain --untracked-files=no`.  Naming the
/// files is what keeps that watch exact: a `rerun-if-changed` on a directory
/// compares the mtime of every entry beneath it, so watching `lisp` or
/// `crates` also watched the build outputs fresh-build writes there after
/// Cargo has finished (`lisp/**/*.elc`, the bytecode-wave staging directory,
/// the regenerated loaddefs), and every fresh-build re-armed the next one.
pub(crate) fn tracked_file_paths(
    nul_separated_paths: &[u8],
    root: &Path,
) -> Result<Vec<PathBuf>, str::Utf8Error> {
    nul_separated_paths
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| str::from_utf8(path).map(|path| root.join(path)))
        .collect()
}

/// Linker directives that embed the Per-Monitor v2 DPI awareness manifest into
/// the `neomacs` Windows executable on MSVC toolchains.
///
/// Build-time manifest hygiene: `winit` already enables Per-Monitor v2 at
/// runtime when creating the event loop, so embedding the manifest declares
/// the same mode from process launch (before any Win32 call runs) using
/// Microsoft's recommended mechanism. GNU Emacs 31.1 embeds
/// `nt/emacs-x64.manifest` with system-DPI `<dpiAware>true</dpiAware>`;
/// Neomacs intentionally declares `PerMonitorV2` to match `winit` and avoid
/// DWM bitmap scaling on mixed-DPI setups. Uses `CARGO_MANIFEST_DIR`-relative
/// paths rather than `canonicalize()`, because MSVC `link.exe`/`mt.exe` reject
/// `\\?\` extended-length prefixes in `/MANIFESTINPUT:`.
pub(crate) fn windows_manifest_link_args(
    target_os: &str,
    target_env: &str,
    manifest_path: &Path,
) -> io::Result<Vec<String>> {
    if target_os != "windows" || target_env != "msvc" {
        return Ok(Vec::new());
    }
    let path = manifest_path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows manifest path is not UTF-8",
        )
    })?;
    if path.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Windows manifest path {path:?} contains a line break"),
        ));
    }
    if path.starts_with(r"\\?\") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Windows manifest path {path:?} must not use an extended-length \\\\?\\ prefix"
            ),
        ));
    }
    Ok(vec![
        "cargo:rustc-link-arg-bin=neomacs=/MANIFEST:EMBED".to_owned(),
        format!("cargo:rustc-link-arg-bin=neomacs=/MANIFESTINPUT:{path}"),
    ])
}

/// Convert a standard Windows `.ico` file into a 32-bit Win32 `.res` resource
/// file containing `RT_ICON` entries (`1..=N`) and a `RT_GROUP_ICON` (`1`).
///
/// MSVC `link.exe` accepts `.res` files directly on the command line (invoking
/// `cvtres.exe` internally), avoiding any external `rc.exe`/`windres` tool
/// dependency while embedding the canonical Neomacs icon into `neomacs.exe`
/// and `runneomacs.exe` as icon resource index 0.
pub(crate) fn ico_to_win32_res(ico: &[u8]) -> io::Result<Vec<u8>> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    // MOVEABLE (0x0010) | PURE (0x0020) | DISCARDABLE (0x1000).
    const ICON_MEMORY_FLAGS: u16 = 0x1030;
    const LANG_NEUTRAL: u16 = 0x0000;

    if ico.len() < 6 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ICO data is shorter than the 6-byte ICONDIR header",
        ));
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let resource_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    if reserved != 0 || resource_type != 1 || count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid ICO header: reserved={reserved}, type={resource_type}, count={count}"),
        ));
    }

    let dir_end = 6usize
        .checked_add(usize::from(count) * 16)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ICO directory overflow"))?;
    if ico.len() < dir_end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ICO data truncated inside ICONDIRENTRY table",
        ));
    }

    let mut res = Vec::with_capacity(ico.len() + 256);
    // Mandatory 32-byte empty Win32 `.res` sentinel header.
    append_win32_res_record(&mut res, 0, 0, 0, 0, &[])?;

    // Build RT_GROUP_ICON payload (`GRPICONDIR` + `count` x 14-byte `GRPICONDIRENTRY`).
    let mut group_icon = Vec::with_capacity(6 + usize::from(count) * 14);
    group_icon.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group_icon.extend_from_slice(&1u16.to_le_bytes()); // idType = 1 (ICO)
    group_icon.extend_from_slice(&count.to_le_bytes()); // idCount

    for index in 0..usize::from(count) {
        let entry_start = 6 + index * 16;
        let entry = &ico[entry_start..entry_start + 16];
        let bytes_in_res = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]) as usize;
        let image_offset =
            u32::from_le_bytes([entry[12], entry[13], entry[14], entry[15]]) as usize;
        let image_end = image_offset.checked_add(bytes_in_res).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "ICO entry range overflow")
        })?;
        if bytes_in_res == 0 || image_end > ico.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("ICO entry {index} out of bounds"),
            ));
        }

        let ordinal = u16::try_from(index + 1).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "ICO ordinal exceeds u16::MAX")
        })?;
        append_win32_res_record(
            &mut res,
            RT_ICON,
            ordinal,
            ICON_MEMORY_FLAGS,
            LANG_NEUTRAL,
            &ico[image_offset..image_end],
        )?;

        // GRPICONDIRENTRY copies the first 12 bytes of ICONDIRENTRY and
        // replaces the 4-byte file offset with the 2-byte RT_ICON ordinal.
        group_icon.extend_from_slice(&entry[..12]);
        group_icon.extend_from_slice(&ordinal.to_le_bytes());
    }

    append_win32_res_record(
        &mut res,
        RT_GROUP_ICON,
        1,
        ICON_MEMORY_FLAGS,
        LANG_NEUTRAL,
        &group_icon,
    )?;

    Ok(res)
}

fn append_win32_res_record(
    out: &mut Vec<u8>,
    type_id: u16,
    name_id: u16,
    memory_flags: u16,
    language_id: u16,
    data: &[u8],
) -> io::Result<()> {
    let data_size = u32::try_from(data.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Win32 resource record exceeds u32::MAX bytes",
        )
    })?;
    // Ordinal type (4 bytes) + ordinal name (4 bytes) + fixed fields (24 bytes) = 32 bytes.
    const HEADER_SIZE: u32 = 32;

    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&language_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
    Ok(())
}

/// Linker directives that attach the compiled icon `.res` to `neomacs.exe`
/// (and `runneomacs.exe` when `windows-tools` is enabled) on Windows MSVC.
pub(crate) fn windows_icon_link_args(
    target_os: &str,
    target_env: &str,
    windows_tools_enabled: bool,
    res_path: &Path,
) -> io::Result<Vec<String>> {
    if target_os != "windows" || target_env != "msvc" {
        return Ok(Vec::new());
    }
    let path = res_path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows icon resource path is not UTF-8",
        )
    })?;
    if path.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Windows icon resource path {path:?} contains a line break"),
        ));
    }
    if path.starts_with(r"\\?\") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Windows icon resource path {path:?} must not use an extended-length \\\\?\\ prefix"
            ),
        ));
    }
    let mut directives = vec![format!("cargo:rustc-link-arg-bin=neomacs={path}")];
    if windows_tools_enabled {
        directives.push(format!("cargo:rustc-link-arg-bin=runneomacs={path}"));
    }
    Ok(directives)
}
