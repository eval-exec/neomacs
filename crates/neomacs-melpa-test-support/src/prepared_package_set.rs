#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness stimulus: fixtures, logs, and scratch trees this test-only crate creates; not a published artifact."
)]
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use crate::{
    EmacsRuntime, PackageEnvironmentEntry, elisp_string, os_string,
    prepare_cached_locked_melpa_package,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageActivation {
    SourceFile,
    InstalledAutoloads,
}

/// Containment check for MELPA fixtures.
///
/// `file-in-directory-p` (lisp/files.el) finishes by calling `file-equal-p`
/// on the shared root. That compares the full `file-attributes` list,
/// including mtime, so a directory shared by parallel cases (the MELPA
/// cache, `temporary-file-directory`) can change between the two stats and
/// the predicate returns nil for a path that is inside. Fixtures call this
/// function instead. A file-name handler still goes through
/// `file-in-directory-p`.
const MELPA_PATH_INSIDE_ELISP: &str = r#"(defun neomacs-melpa-path-inside-p (file dir)
  "Return non-nil if DIR is a parent directory of FILE.
DIR must exist.  A directory contains itself.  Names are compared
after `file-truename', matching `file-in-directory-p' in lisp/files.el
without the `file-equal-p' mtime check on the shared root."
  (let ((handler (or (find-file-name-handler file 'file-in-directory-p)
                     (find-file-name-handler dir 'file-in-directory-p))))
    (if handler
        (file-in-directory-p file dir)
      (when (file-directory-p dir)
        (let* ((true-file (file-truename file))
               (true-dir (file-name-as-directory (file-truename dir)))
               (true-file (if (file-directory-p true-file)
                              (file-name-as-directory true-file)
                            true-file)))
          (or (string-equal true-file true-dir)
              (string-prefix-p true-dir true-file)))))))"#;

pub fn package_activation_elisp(activation: PackageActivation) -> &'static str {
    match activation {
        PackageActivation::SourceFile => r#"(load (getenv "NEOMACS_PACKAGE_SOURCE") nil t t)"#,
        PackageActivation::InstalledAutoloads => "nil",
    }
}

/// An immutable, prepared package graph that can be observed through more
/// than one editor adapter.
#[derive(Clone, Debug)]
pub struct PreparedPackageSet {
    package_name: String,
    package_user_dir: PathBuf,
    package_directory_list: Vec<PathBuf>,
    package_load_list: Vec<(String, String)>,
    source_file: PathBuf,
    activation: PackageActivation,
    prelude: String,
    load_suffixes: LoadSuffixes,
    preload_compiled_bytecomp: bool,
}

/// Which of a package's files the startup form makes `load` prefer.
///
/// The parity tests pin `Source` deliberately: reading the `.el` is what makes
/// a MELPA package's behaviour comparable between engines without depending on
/// either engine's byte-compiler.  Performance work wants the other one --
/// a user loads the `.elc` -- and measuring the wrong one has cost this
/// project real time, so the choice is named rather than implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadSuffixes {
    /// `load-suffixes '(".el")`: read the source, ignoring any byte-code.
    ///
    /// The startup form preloads `jka-compr` before narrowing `load-suffixes`:
    /// an installed GNU ships its Lisp compressed, and the narrow suffix list
    /// would otherwise make GNU decompress `jka-compr.el.gz` with itself
    /// ("Recursive load").  Callers that run interactive TUI package scenarios
    /// (such as Magit) may additionally opt into
    /// [`PreparedPackageSet::with_preloaded_compiled_bytecomp`] to avoid
    /// load-time self-compilation in `bytecomp.el` / `byte-opt.el` without
    /// perturbing batch MELPA cases that observe whether `bytecomp` is loaded.
    Source,
    /// Emacs' own default, which prefers `.elc` over `.el`.
    EmacsDefault,
}

impl PreparedPackageSet {
    /// Prepare a revision-pinned MELPA package and select its source file.
    pub fn from_locked_melpa(
        gnu_emacs: &EmacsRuntime,
        package: (&str, &str),
        source_file_name: &str,
    ) -> Result<Self, String> {
        let package_dir = prepare_cached_locked_melpa_package(gnu_emacs, package)?;
        Self::from_package_dir(package, source_file_name, package_dir)
    }

    /// Describe an already prepared package directory.
    pub fn from_package_dir(
        package: (&str, &str),
        source_file_name: &str,
        package_dir: impl Into<PathBuf>,
    ) -> Result<Self, String> {
        validate_source_file_name(source_file_name)?;
        let package_dir = package_dir.into();
        let source_file = package_dir.join(source_file_name);
        if !source_file.is_file() {
            return Err(format!(
                "prepared {} source `{source_file_name}` is missing below {}",
                package.0,
                package_dir.display()
            ));
        }
        let package_user_dir = package_dir
            .parent()
            .ok_or_else(|| {
                format!(
                    "prepared package directory {} has no package root",
                    package_dir.display()
                )
            })?
            .to_path_buf();
        Ok(Self {
            package_name: package.0.to_string(),
            package_user_dir,
            package_directory_list: Vec::new(),
            package_load_list: vec![(package.0.to_string(), package.1.to_string())],
            source_file,
            activation: PackageActivation::SourceFile,
            prelude: String::new(),
            // The parity default: read the package's source, so neither
            // engine's byte-compiler is in the comparison.
            load_suffixes: LoadSuffixes::Source,
            preload_compiled_bytecomp: false,
        })
    }

    /// Choose which of the package's files `load` prefers.
    ///
    /// Performance measurement wants [`LoadSuffixes::EmacsDefault`], because
    /// that is what a user's session does; the parity tests want the default.
    pub fn with_load_suffixes(mut self, load_suffixes: LoadSuffixes) -> Self {
        self.load_suffixes = load_suffixes;
        self
    }

    /// Preload the editor's precompiled byte-compiler (`bytecomp`, `byte-opt`,
    /// `cconv`) before narrowing `load-suffixes` to `'(".el")`.
    ///
    /// Interactive TUI package scenarios (e.g., Magit via `cl-generic`) trigger
    /// `byte-compile` during package startup; without this preload under
    /// `LoadSuffixes::Source`, GNU loads `bytecomp.el` / `byte-opt.el`
    /// uncompiled and executes their bootstrap `(eval-when-compile ...)` blocks
    /// (`bytecomp.el:6073-6090`, `byte-opt.el:2986-3001`), self-compiling 13
    /// recursive compiler functions on the interpreted compiler and painting
    /// `"compiling byte-optimize-lapcode...done"` into the echo area.
    ///
    /// Keep this opt-in rather than default for `LoadSuffixes::Source`: MELPA
    /// batch parity suites include cases that explicitly test unloaded
    /// `bytecomp` (`apiwrap`), `describe-function` output without `bytecomp`
    /// symbol properties (`esh-help`), and packages relying on source
    /// `bytecomp.el:127`'s `(eval-when-compile (require 'compile))` side effect
    /// (`helm-git-grep`).
    pub fn with_preloaded_compiled_bytecomp(mut self) -> Self {
        self.preload_compiled_bytecomp = true;
        self
    }

    pub fn package_name(&self) -> &str {
        &self.package_name
    }

    pub fn with_prelude(mut self, prelude: impl Into<String>) -> Self {
        self.prelude = prelude.into();
        self
    }

    pub fn with_installed_autoloads(mut self) -> Self {
        self.activation = PackageActivation::InstalledAutoloads;
        self
    }

    /// Add an exact dependency that has already been prepared below an ELPA
    /// package directory.
    pub fn with_prepared_dependency(
        mut self,
        package: (&str, &str),
        package_dir: impl Into<PathBuf>,
    ) -> Result<Self, String> {
        let package_dir = package_dir.into();
        let package_directory = package_dir
            .parent()
            .ok_or_else(|| {
                format!(
                    "prepared dependency directory {} has no package root",
                    package_dir.display()
                )
            })?
            .to_path_buf();
        if !self.package_directory_list.contains(&package_directory) {
            self.package_directory_list.push(package_directory);
        }
        if let Some((_, pinned_version)) = self
            .package_load_list
            .iter()
            .find(|(pinned_name, _)| pinned_name == package.0)
        {
            if pinned_version != package.1 {
                return Err(format!(
                    "package `{}` is already pinned to version `{pinned_version}`, cannot also pin `{}`",
                    package.0, package.1
                ));
            }
        } else {
            self.package_load_list
                .push((package.0.to_string(), package.1.to_string()));
        }
        Ok(self)
    }

    /// Environment required by either a batch or PTY editor adapter.
    pub fn process_environment(&self) -> Vec<PackageEnvironmentEntry> {
        vec![
            (
                OsString::from("NEOMACS_PACKAGE_USER_DIR"),
                os_string(self.package_user_dir.as_os_str()),
            ),
            (
                OsString::from("NEOMACS_PACKAGE_SOURCE"),
                os_string(self.source_file.as_os_str()),
            ),
        ]
    }

    /// Elisp that initializes exactly this package graph.
    pub fn startup_elisp(&self) -> String {
        let package_directory_list = self
            .package_directory_list
            .iter()
            .map(|directory| elisp_string(&directory.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ");
        let package_load_list = self
            .package_load_list
            .iter()
            .map(|(name, version)| {
                format!(
                    "(list (intern {}) {})",
                    elisp_string(name),
                    elisp_string(version)
                )
            })
            .collect::<Vec<_>>()
            .join(" ");
        let activation = package_activation_elisp(self.activation);
        let path_inside = MELPA_PATH_INSIDE_ELISP;
        let (suffixes_prelude, load_suffixes_form) = match self.load_suffixes {
            // An installed GNU ships its Lisp compressed (`make install` runs
            // the sources through GZIP_PROG; `pcase.el.gz`), so decompression
            // support must be in place BEFORE `load-suffixes` is narrowed to
            // `.el`: otherwise the first `require` of an editor library reaches
            // for `jka-compr.el.gz` to decompress itself and GNU signals
            // "Recursive load".  This require loads through the default
            // suffixes -- `jka-compr.elc` when installed -- and is a no-op in a
            // build tree.
            //
            // The narrowed suffix list then forces that compressed install to
            // decompress every editor library it loads, and jka-compr's verbose
            // messages ("uncompressing rfc6068.el.gz...done") paint the echo
            // area / minibuffer while a package initializes -- the P2
            // helm-gitignore TUI capture saw exactly that text spliced into
            // Helm's "pattern:" line.  It is install-only noise, not package or
            // editor behavior: GNU itself binds `jka-compr-verbose' to nil
            // while loading compressed Info files (lisp/info.el:582), and
            // every message site is guarded by it (lisp/jka-compr.el:408,
            // :511; the option is defined in lisp/jka-cmpr-hook.el:42).
            // Silence it for the source-parity policy on both engines.
            // Optionally preload the editor's own precompiled byte-compiler
            // (`bytecomp`, `byte-opt`, `cconv`) before narrowing `load-suffixes`
            // when the caller opted in via `with_preloaded_compiled_bytecomp`.
            LoadSuffixes::Source if self.preload_compiled_bytecomp => (
                "(require 'jka-compr)\n                   \
                 (setq jka-compr-verbose nil)\n                   \
                 (require 'bytecomp)\n                   \
                 (require 'byte-opt)\n                   \
                 (require 'cconv)\n                   ",
                "\n                         load-suffixes '(\".el\")",
            ),
            LoadSuffixes::Source => (
                "(require 'jka-compr)\n                   \
                 (setq jka-compr-verbose nil)\n                   ",
                "\n                         load-suffixes '(\".el\")",
            ),
            LoadSuffixes::EmacsDefault => ("", ""),
        };
        format!(
            r##";;; -*- lexical-binding: t; -*-
(progn
                   {suffixes_prelude}(require 'package)
                   (setq package-user-dir
                         (getenv "NEOMACS_PACKAGE_USER_DIR")
                         package-directory-list
                         (list {package_directory_list})
                         package-load-list
                         (list 'all {package_load_list}){load_suffixes_form})
                   (package-initialize)
                   {path_inside}
                   {}
                   {})"##,
            self.prelude, activation
        )
    }

    /// Write the startup form to a stable file suitable for `--load` in a PTY
    /// launch, avoiding shell or command-line quoting.
    pub fn write_startup_file(&self, directory: &Path) -> Result<PathBuf, String> {
        fs::create_dir_all(directory).map_err(|error| {
            format!(
                "failed to create package startup directory {}: {error}",
                directory.display()
            )
        })?;
        let path = directory.join(format!("{}-startup.el", self.package_name));
        fs::write(&path, self.startup_elisp()).map_err(|error| {
            format!(
                "failed to write package startup file {}: {error}",
                path.display()
            )
        })?;
        Ok(path)
    }
}

fn validate_source_file_name(source_file_name: &str) -> Result<(), String> {
    let mut components = Path::new(source_file_name).components();
    if !matches!(components.next(), Some(std::path::Component::Normal(_)))
        || components.next().is_some()
    {
        return Err(format!(
            "prepared package source must be one file name, got `{source_file_name}`"
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "prepared_package_set/tests/prepared_package_set_test.rs"]
mod tests;
