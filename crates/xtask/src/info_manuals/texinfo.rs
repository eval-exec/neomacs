//! Host Texinfo (`makeinfo`, `install-info`) discovery, including Windows
//! MSYS2/Perl wrapper resolution.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;

/// The host tools that compile a manual and index it.
pub(super) struct Texinfo {
    pub(super) makeinfo: OsString,
    pub(super) install_info: OsString,
}

/// Explicit host-tool paths also support Windows' native `makeinfo.bat`
/// launcher and MSYS2's extensionless `makeinfo` Perl script.
pub(super) fn host_tools() -> Result<Texinfo> {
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

pub(super) fn windows_msys2_roots(msys2_root_env: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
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

pub(super) fn command_exists_on_path(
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

pub(super) fn detect_msys2_texinfo_tool(
    default: &str,
    msys2_roots: &[PathBuf],
) -> Option<OsString> {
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

pub(super) fn resolve_host_tool(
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
pub(super) fn windows_perl_wrapper_for(program: &Path) -> Option<PathBuf> {
    if program.extension().is_some() || !program.is_file() {
        return None;
    }
    let perl = program.parent()?.join("perl.exe");
    perl.is_file().then_some(perl)
}

/// Give a Texinfo executable its sibling tools and DLLs without exposing that
/// directory to later compiler invocations (especially MinGW versus MSVC).
pub(super) fn texinfo_command(program: &OsString) -> Result<Command> {
    texinfo_command_for(program, cfg!(windows))
}

pub(super) fn texinfo_command_for(program: &OsString, windows: bool) -> Result<Command> {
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
