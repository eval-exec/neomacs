//! GNU `lisp/Makefile.in` and `lisp/loadup.el` parsers and byte-compile
//! staleness predicates.

// SINGLE SOURCE OF TRUTH (ledger 207): GNU's `lisp/Makefile.in` `compile-main`
// rule for which `.el` must have a `.elc` -- a scan of each file's own text for
// `no-byte-compile: t`, and nothing else.
#[path = "../../../../neovm-core/build_support/compile_main_rule.rs"]
pub(crate) mod compile_main_rule;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::fresh_build::generators::generated_lisp;

pub(crate) fn parse_main_first_sources(
    makefile_in: &Path,
    lisp_root: &Path,
) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_main_first_sources_from_str(&contents, lisp_root))
}

pub(crate) fn parse_main_first_sources_from_str(contents: &str, lisp_root: &Path) -> Vec<PathBuf> {
    let mut capture = false;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        if let Some(rest) = strip_makefile_assignment(line, "MAIN_FIRST") {
            capture = line.ends_with('\\');
            emit_lisp_source_paths(rest, lisp_root, &mut seen, &mut out);
            continue;
        }

        if capture {
            emit_lisp_source_paths(line, lisp_root, &mut seen, &mut out);
            capture = line.ends_with('\\');
        }
    }

    out
}

pub(crate) fn compile_main_sources(lisp_root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    collect_lisp_dirs(lisp_root, &mut dirs)?;
    dirs.sort();

    let mut sources = Vec::new();
    for dir in dirs {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut files = entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_file()
                    && path.extension() == Some(OsStr::new("el"))
                    && !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with('.'))
            })
            .collect::<Vec<_>>();
        files.sort();

        for source in files {
            if compile_main_should_consider(&source)? {
                sources.push(source);
            }
        }
    }

    Ok(sources)
}

pub(crate) fn collect_lisp_dirs(current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    out.push(current.to_path_buf());

    let entries = match fs::read_dir(current) {
        Ok(entries) => entries,
        Err(_) => return Ok(()),
    };

    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            collect_lisp_dirs(&path, out)?;
        }
    }

    Ok(())
}

/// GNU `lisp/Makefile.in:369-373`, asked through the shared rule module so
/// that the build and the tree-scan guard read one predicate (ledger 207).
pub(crate) fn compile_main_should_consider(source: &Path) -> Result<bool> {
    Ok(compile_main_rule::BytecodeCoverage::of(source)?.compile_main_considers())
}

pub(crate) fn compile_main_needs_rebuild(source: &Path) -> bool {
    if !compile_main_should_consider(source).unwrap_or(true) {
        return false;
    }
    bytecode_needs_rebuild(source)
}

pub(crate) fn source_has_no_byte_compile_marker(source: &Path) -> Result<bool> {
    Ok(compile_main_rule::source_declares_no_byte_compile(source)?)
}

pub(crate) fn parse_compile_main_dependencies(
    makefile_in: &Path,
    lisp_root: &Path,
) -> Result<BTreeMap<PathBuf, BTreeSet<PathBuf>>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_compile_main_dependencies_from_str(
        &contents, lisp_root,
    ))
}

pub(crate) fn parse_compile_main_dependencies_from_str(
    contents: &str,
    lisp_root: &Path,
) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let mut dependencies = BTreeMap::new();
    let mut logical = String::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        let continuation = line.ends_with('\\');
        let fragment = line.strip_suffix('\\').unwrap_or(line);
        logical.push_str(fragment);
        logical.push(' ');

        if continuation {
            continue;
        }

        if let Some((targets, deps)) = logical.split_once(':') {
            let targets = compile_main_dependency_paths(targets, lisp_root);
            let deps = compile_main_dependency_paths(deps, lisp_root)
                .into_iter()
                .collect::<BTreeSet<_>>();
            if !targets.is_empty() && !deps.is_empty() {
                for target in targets {
                    dependencies
                        .entry(target)
                        .or_insert_with(BTreeSet::new)
                        .extend(deps.iter().cloned());
                }
            }
        }

        logical.clear();
    }

    dependencies
}

pub(crate) fn compile_main_dependency_paths(fragment: &str, lisp_root: &Path) -> Vec<PathBuf> {
    let normalized = fragment.replace('\\', " ");
    normalized
        .split_whitespace()
        .filter_map(|token| {
            let stripped = token.strip_prefix("$(lisp)/")?;
            let mut path = lisp_root.join(stripped);
            if path.extension() != Some(OsStr::new("elc")) {
                return None;
            }
            path.set_extension("el");
            Some(path)
        })
        .collect()
}

pub(crate) fn compile_main_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
        OsString::from("--eval"),
        OsString::from("(setq org--inhibit-version-check t)"),
    ];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte+native-compile"));
    } else {
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte-compile"));
    }
    args.push(source.as_os_str().to_os_string());
    args
}

pub(crate) fn preloaded_lisp_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("--batch"),
        OsString::from("--no-site-file"),
        OsString::from("--no-site-lisp"),
        OsString::from("--eval"),
        OsString::from("(setq load-prefer-newer t byte-compile-warnings 'all)"),
        OsString::from("--eval"),
        OsString::from("(setq org--inhibit-version-check t)"),
    ];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("byte-compile-refresh-preloaded"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte+native-compile"));
    } else {
        args.push(OsString::from("-l"));
        args.push(OsString::from("bytecomp"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("byte-compile-refresh-preloaded"));
        args.push(OsString::from("-f"));
        args.push(OsString::from("batch-byte-compile"));
    }
    args.push(source.as_os_str().to_os_string());
    args
}

pub(crate) fn parse_compile_first_sources(
    makefile_in: &Path,
    lisp_root: &Path,
    native_comp: bool,
) -> Result<Vec<PathBuf>> {
    let contents = fs::read_to_string(makefile_in)?;
    Ok(parse_compile_first_sources_from_str(
        &contents,
        lisp_root,
        native_comp,
    ))
}

/// The loadup preloaded list, from the single implementation shared with the
/// oracle attestation (`neomacs-test-env`): GNU's own `src/Makefile.in` rule.
pub(crate) fn parse_preloaded_lisp_sources(
    loadup: &Path,
    lisp_root: &Path,
) -> Result<Vec<PathBuf>> {
    Ok(neomacs_test_env::fresh_build_stamp::parse_preloaded_sources(loadup, lisp_root)?)
}

#[cfg(test)]
pub(crate) fn parse_preloaded_lisp_sources_from_str(
    contents: &str,
    lisp_root: &Path,
) -> Vec<PathBuf> {
    neomacs_test_env::fresh_build_stamp::parse_preloaded_sources_from_str(contents, lisp_root)
}

pub(crate) fn parse_compile_first_sources_from_str(
    contents: &str,
    lisp_root: &Path,
    native_comp: bool,
) -> Vec<PathBuf> {
    let mut capture = false;
    let mut in_native_block = false;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim_end();
        if line == "ifeq ($(HAVE_NATIVE_COMP),yes)" {
            in_native_block = true;
            continue;
        }
        if line == "endif" {
            in_native_block = false;
            continue;
        }

        if let Some(rest) = strip_compile_first_assignment(line) {
            if in_native_block && !native_comp {
                capture = line.ends_with('\\');
                continue;
            }
            capture = line.ends_with('\\');
            emit_compile_first_paths(rest, lisp_root, &mut seen, &mut out);
            continue;
        }

        if capture {
            emit_compile_first_paths(line, lisp_root, &mut seen, &mut out);
            capture = line.ends_with('\\');
        }
    }

    out.into_iter().filter(|path| path.is_file()).collect()
}

/// Return true if `source` (a .el file) needs to be byte-compiled because
/// its .elc sibling is missing or older.  Mirrors what GNU make would do
/// for a `%.elc: %.el` pattern rule under lisp/Makefile.in.
pub(crate) fn compile_first_needs_rebuild(source: &Path) -> bool {
    bytecode_needs_rebuild(source)
}

pub(crate) fn bytecode_needs_rebuild(source: &Path) -> bool {
    let elc = source.with_extension("elc");
    let Ok(source_meta) = fs::metadata(source) else {
        // Can't stat the source — let the compiler surface the
        // error rather than silently skipping it.
        return true;
    };
    let Ok(elc_meta) = fs::metadata(&elc) else {
        return true; // .elc missing
    };
    let source_mtime = source_meta.modified().ok();
    let elc_mtime = elc_meta.modified().ok();
    match (source_mtime, elc_mtime) {
        (Some(s), Some(e)) => s > e,
        _ => true,
    }
}

pub(crate) fn bytecode_needs_rebuild_with_dependencies(
    source: &Path,
    dependencies: &[PathBuf],
) -> bool {
    if bytecode_needs_rebuild(source) {
        return true;
    }
    let elc = source.with_extension("elc");
    let Ok(elc_meta) = fs::metadata(&elc) else {
        return true;
    };
    let elc_mtime = elc_meta.modified().ok();
    dependencies.iter().any(|dependency| {
        bytecode_needs_rebuild(dependency)
            || fs::metadata(dependency.with_extension("elc"))
                .and_then(|metadata| metadata.modified())
                .ok()
                .zip(elc_mtime)
                .is_some_and(|(dep_mtime, target_mtime)| dep_mtime > target_mtime)
    })
}

pub(crate) fn preloaded_characters_dependency_sources(lisp_root: &Path) -> Vec<PathBuf> {
    // GNU src/Makefile.in:
    //   international/characters.elc: international/charscript.elc
    //                                international/emoji-zwj.elc
    // `characters.elc' loads these generated helpers while dump-mode is non-nil,
    // so they must be byte-compiled before the final pdump.
    //
    // That pair is exactly `AWK_GENERATED_UNICODE_LISP`, so it is read from the
    // recipe table rather than spelled out again (ledger 206): a third
    // awk-generated preload would otherwise be generated and silently left
    // uncompiled.
    generated_lisp::AWK_GENERATED_UNICODE_LISP
        .iter()
        .map(|recipe| lisp_root.join(recipe.output))
        .filter(|source| source.is_file())
        .filter(|source| !source_has_no_byte_compile_marker(source).unwrap_or(false))
        .collect()
}

pub(crate) fn compile_first_args_for_source(native_comp: bool, source: &Path) -> Vec<OsString> {
    compile_first_args_for_sources(native_comp, std::slice::from_ref(&source.to_path_buf()))
}

pub(crate) fn compile_first_args_for_sources(
    native_comp: bool,
    sources: &[PathBuf],
) -> Vec<OsString> {
    let mut args = vec![OsString::from("--batch")];
    if native_comp {
        args.push(OsString::from("-l"));
        args.push(OsString::from("comp"));
    }
    args.push(OsString::from("-f"));
    args.push(OsString::from("batch-byte-compile"));
    for source in sources {
        args.push(source.as_os_str().to_os_string());
    }
    args
}

pub(crate) fn strip_compile_first_assignment(line: &str) -> Option<&str> {
    strip_makefile_assignment(line, "COMPILE_FIRST")
}

pub(crate) fn emit_compile_first_paths(
    fragment: &str,
    lisp_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    emit_lisp_source_paths(fragment, lisp_root, seen, out)
}

pub(crate) fn strip_makefile_assignment<'a>(line: &'a str, variable: &str) -> Option<&'a str> {
    let rest = line.strip_prefix(variable)?;
    let rest = rest.trim_start();
    rest.strip_prefix("+=")
        .or_else(|| rest.strip_prefix('='))
        .map(str::trim_start)
}

pub(crate) fn emit_lisp_source_paths(
    fragment: &str,
    lisp_root: &Path,
    seen: &mut BTreeSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    let normalized = fragment.replace('\\', " ");
    for token in normalized.split_whitespace() {
        let Some(stripped) = token
            .strip_prefix("$(lisp)/")
            .or_else(|| token.strip_prefix("./"))
        else {
            continue;
        };
        let mut path = lisp_root.join(stripped);
        if path.extension() == Some(OsStr::new("elc")) {
            path.set_extension("el");
        }
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
}
