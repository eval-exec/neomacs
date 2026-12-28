//! CLI option parsing, Cargo build profiles, job budgets, and pipeline path
//! resolution for `cargo xtask fresh-build`.

use std::env;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use crate::Result;
use crate::fresh_build::production_capabilities::ProductionCapabilities;
use crate::process::resolve_cli_path;

#[derive(Debug, Clone)]
pub(crate) struct FreshBuildOptions {
    pub(crate) repo_root: PathBuf,
    pub(crate) runtime_root: PathBuf,
    pub(crate) bin_dir: PathBuf,
    /// Cargo profile to build with. Determines both the `cargo build` flag and
    /// the `target/<dir>` the binaries come from, so a non-release profile does
    /// NOT overwrite the release build.
    pub(crate) profile: BuildProfile,
    pub(crate) production_capabilities: ProductionCapabilities,
    pub(crate) cargo_jobs: CargoJobBudget,
    pub(crate) dry_run: bool,
    /// Read-only staleness query: report what a bytecode-preserving build
    /// would recompile, then exit 0 (up to date) or 1 (work needed).
    pub(crate) check: bool,
    /// How the caller asked `fresh-build` to handle existing `.elc` and
    /// generated Lisp sources: `Auto` (default: incremental when bootstrap-
    /// sensitive inputs match the stamp, auto-escalating to `Bootstrap` on
    /// drift or missing stamp), `ExplicitIncremental` (opt-out: warn on drift
    /// and stay incremental), or `ForceBootstrapClean` (`--bootstrap-clean`).
    pub(crate) bootstrap_clean_mode: BootstrapCleanMode,
    pub(crate) native_comp: bool,
    pub(crate) skip_build: bool,
    pub(crate) no_byte_compile: bool,
    pub(crate) features: Vec<RequestedCargoFeature>,
    /// Opt into the in-neomacs dump-time AOT preload producer. xtask sets
    /// `NEOVM_AOT_PRELOAD=1` on the `--temacs=pdump` step so the producer (which
    /// lives in neovm-core, runs inside `dump-emacs-portable`) emits
    /// `libneomacs-preload.so` + manifest beside the pdump, then xtask verifies
    /// they landed. Explicit `--aot-preload --dry-run` lists candidates + dedup
    /// stats (no link/write); an ordinary dry-run only prints the build plan.
    /// xtask itself does not link neovm-core.
    pub(crate) aot_preload: AotPreloadMode,
}

/// How the caller asked `fresh-build` to choose between incremental rebuild
/// and a full GNU `bootstrap-clean` sweep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BootstrapCleanMode {
    /// Default: incremental when bootstrap-sensitive inputs match the stamp,
    /// auto-escalating to a full `Bootstrap` sweep when they drifted or the
    /// stamp is missing / unreadable.
    #[default]
    Auto,
    /// Explicit `--incremental`: opt out of auto-escalation (warn on drift,
    /// keep existing bytecode and generated sources).
    ExplicitIncremental,
    /// Explicit `--bootstrap-clean`: always perform the full clean sweep.
    ForceBootstrapClean,
}

/// Preload production in an immutable, process-owned fresh-build plan.
///
/// This contains no mutator state. Only explicit opt-in enables production or
/// candidate enumeration; ordinary dry-runs only print the build plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum AotPreloadMode {
    Explicit,
    #[default]
    Disabled,
}

impl AotPreloadMode {
    pub(crate) fn enabled(self) -> bool {
        self != Self::Disabled
    }
}

/// One Cargo feature request as written at the command line.
///
/// Cargo accepts both `feature` and `package/feature`; the exact spelling is
/// preserved and handed to Cargo unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RequestedCargoFeature(String);

impl RequestedCargoFeature {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        (!raw.is_empty()).then(|| Self(raw.to_owned()))
    }

    pub(crate) fn into_raw(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CargoJobCount(NonZeroUsize);

impl CargoJobCount {
    pub(crate) fn new(value: usize) -> Result<Self> {
        NonZeroUsize::new(value)
            .map(Self)
            .ok_or_else(|| "Cargo job count must be a positive integer".into())
    }

    pub(crate) const fn get(self) -> usize {
        self.0.get()
    }
}

/// Concurrency handed to every Cargo compilation in one fresh-build.
///
/// `Inherit` preserves Cargo's normal machine-sized parallelism. `Explicit`
/// can only contain a non-zero count, so a parsed low-memory plan cannot later
/// become the invalid `--jobs 0` command through an unchecked integer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CargoJobBudget {
    #[default]
    Inherit,
    Explicit(CargoJobCount),
}

impl CargoJobBudget {
    pub(crate) fn append_to(self, args: &mut Vec<OsString>) {
        if let Self::Explicit(count) = self {
            args.push(OsString::from("--jobs"));
            args.push(OsString::from(count.get().to_string()));
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PipelinePaths {
    pub(crate) temacs: PathBuf,
    pub(crate) bootstrap: PathBuf,
    pub(crate) final_bin: PathBuf,
    pub(crate) etc_root: PathBuf,
    pub(crate) lisp_root: PathBuf,
    pub(crate) leim_root: PathBuf,
    pub(crate) admin_charsets_root: PathBuf,
    pub(crate) admin_grammars_root: PathBuf,
    pub(crate) admin_unidata_root: PathBuf,
    pub(crate) makefile_in: PathBuf,
}

/// Environment inputs of [`FreshBuildOptions::parse`].
///
/// The parser reads two environment values. Injecting them keeps tests
/// hermetic: the P2 baseline's `parse_release_uses_release_bin_dir` expected
/// `/repo/target/release` while an ambient `CARGO_TARGET_DIR` silently won.
/// Production passes [`ParseEnv::from_process`]; tests pass a clean value.
#[derive(Clone, Debug, Default)]
pub(crate) struct ParseEnv {
    pub(crate) cargo_target_dir: Option<OsString>,
    pub(crate) native_comp: bool,
}

impl ParseEnv {
    pub(crate) fn from_process() -> Self {
        Self {
            cargo_target_dir: env::var_os("CARGO_TARGET_DIR"),
            native_comp: env::var("NEOMACS_NATIVE_COMP")
                .is_ok_and(|value| value.eq_ignore_ascii_case("yes")),
        }
    }
}

impl FreshBuildOptions {
    pub(crate) fn parse(
        repo_root: PathBuf,
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<FreshBuildOptions> {
        Self::parse_with_env(repo_root, args, ParseEnv::from_process())
    }

    pub(crate) fn parse_with_env(
        repo_root: PathBuf,
        args: impl IntoIterator<Item = OsString>,
        parse_env: ParseEnv,
    ) -> Result<FreshBuildOptions> {
        let mut args = args.into_iter().peekable();

        if matches!(args.peek(), Some(arg) if arg == "help" || arg == "--help" || arg == "-h") {
            print_usage();
            std::process::exit(0);
        }

        if matches!(args.peek(), Some(arg) if arg == "fresh-build") {
            args.next();
        }

        let production_capabilities = ProductionCapabilities::for_host()?;
        let mut runtime_root = repo_root.clone();
        let mut bin_dir = None;
        let mut profile: Option<BuildProfile> = None;
        let mut cargo_jobs = CargoJobBudget::Inherit;
        let mut dry_run = false;
        let mut check = false;
        let mut bootstrap_clean = false;
        let mut incremental_explicit = false;
        let mut native_comp = parse_env.native_comp;
        let mut skip_build = false;
        let mut no_byte_compile = false;
        let mut features: Vec<RequestedCargoFeature> = Vec::new();
        let mut aot_preload = AotPreloadMode::Disabled;

        while let Some(arg) = args.next() {
            match arg.to_string_lossy().as_ref() {
                "--bin-dir" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--bin-dir requires a path".to_string())?;
                    bin_dir = Some(resolve_cli_path(&repo_root, value));
                }
                "--runtime-root" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--runtime-root requires a path".to_string())?;
                    runtime_root = resolve_cli_path(&repo_root, value);
                }
                "--release" => profile = Some(BuildProfile::Release),
                "--profile" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--profile requires a profile name".to_string())?;
                    profile = Some(BuildProfile::parse(value.to_string_lossy().trim()));
                }
                "--low-memory" => {
                    if cargo_jobs != CargoJobBudget::Inherit {
                        return Err("Cargo job budget may be selected only once".into());
                    }
                    cargo_jobs = CargoJobBudget::Explicit(CargoJobCount::new(1)?);
                }
                "--jobs" => {
                    if cargo_jobs != CargoJobBudget::Inherit {
                        return Err("Cargo job budget may be selected only once".into());
                    }
                    let raw = args
                        .next()
                        .ok_or_else(|| "--jobs requires a positive integer".to_string())?;
                    let value = raw
                        .to_string_lossy()
                        .parse::<usize>()
                        .map_err(|_| "--jobs requires a positive integer")?;
                    cargo_jobs = CargoJobBudget::Explicit(CargoJobCount::new(value)?);
                }
                "--dry-run" => dry_run = true,
                "--check" => check = true,
                "--incremental" => incremental_explicit = true,
                "--bootstrap-clean" => bootstrap_clean = true,
                "--native-comp" => native_comp = true,
                "--no-native-comp" => native_comp = false,
                "--skip-build" => skip_build = true,
                "--no-byte-compile" => no_byte_compile = true,
                "--aot-preload" => aot_preload = AotPreloadMode::Explicit,
                "--no-aot-preload" => aot_preload = AotPreloadMode::Disabled,
                "--features" => {
                    let value = args
                        .next()
                        .ok_or_else(|| "--features requires a comma-separated list".to_string())?;
                    features = value
                        .to_string_lossy()
                        .split(',')
                        .filter_map(RequestedCargoFeature::parse)
                        .collect();
                }
                "--help" | "-h" => {
                    print_usage();
                    std::process::exit(0);
                }
                other => {
                    return Err(format!("unknown option: {other}\n\n{}", usage_text()).into());
                }
            }
        }

        if check && dry_run {
            return Err(
                "--check is a read-only staleness query; it cannot be combined with --dry-run"
                    .into(),
            );
        }
        if bootstrap_clean && incremental_explicit {
            return Err("--bootstrap-clean removes bytecode and generated sources; \
                 --incremental keeps them, so the two are mutually exclusive"
                .into());
        }
        if incremental_explicit && no_byte_compile {
            return Err(
                "--incremental rebuilds stale bytecode; it cannot be combined with \
                 --no-byte-compile"
                    .into(),
            );
        }
        let bootstrap_clean_mode = if bootstrap_clean {
            BootstrapCleanMode::ForceBootstrapClean
        } else if incremental_explicit {
            BootstrapCleanMode::ExplicitIncremental
        } else {
            BootstrapCleanMode::Auto
        };
        let profile = match profile {
            Some(profile) => profile,
            // --check builds nothing; when no profile is named it defaults to
            // `release` so it inspects `target/release/neomacs.fresh-build-stamp`.
            None if check => BuildProfile::Release,
            None => {
                return Err(
                    "fresh-build must be used with --release or --profile NAME.\n\n\
                     fresh-build builds the runnable GNU-shaped runtime pipeline \
                     (cargo build, temacs bootstrap, byte-compilation, pdump). \
                     Re-run with one of:\n\
                     \n  Fast incremental optimized build for everyday development:\n    \
                     cargo xtask fresh-build --profile release-fast\n\
                     \n  Fastest debug build for development (debug assertions, slow at runtime;\n  \
                     add --no-byte-compile to reuse existing .elc files):\n    \
                     cargo xtask fresh-build --profile dev\n\
                     \n  Shipping fat-LTO release build:\n    \
                     cargo xtask fresh-build --release\n\
                     \n  Symbol-preserving profiling build (leaves target/release alone):\n    \
                     cargo xtask fresh-build --profile profiling"
                        .to_string()
                        .into(),
                );
            }
        };
        // The pipeline byte-compiles the whole Lisp tree with the binary it
        // just built, so a profile whose workspace crates compile below
        // opt-level 3 makes that work slower; dev is opt-level 2, and the
        // numbers here were measured at opt-level 0.  Measured on a 32-core
        // host (2026-11-27): the full-tree compile-main pass took 165 s at
        // opt-level 0 against 19 s at opt-level 3, and the single-process load
        // scan 191 s against 7 s; a single-core compile extrapolates to about
        // 30 minutes.
        //
        // That is minutes, not hours, on a fast machine, and it is bounded by
        // hardware the profile name cannot describe, so it is a warning rather
        // than a refusal: `--profile dev` byte-compiles when asked.  On slower
        // machines prefer `--no-byte-compile` (reuse existing .elc files) for
        // debug-assertion iteration, or `--profile release-fast` for an
        // optimized build.
        //
        // `debug` is not a valid Cargo profile name (Cargo's built-in profile
        // is `dev`, which outputs to `target/debug`).
        if matches!(profile, BuildProfile::Debug | BuildProfile::Test) {
            return Err(format!(
                "fresh-build cannot use the `{}` profile: use `--profile dev` for a \
                 debug build (workspace crates at opt-level 2; outputs to target/debug), or \
                 `--profile release-fast` for fast incremental optimized builds.",
                profile.as_name()
            )
            .into());
        }
        if !check && !profile.is_optimized() && !no_byte_compile {
            eprintln!(
                "warning: byte-compiling the Lisp tree with the `{}` profile, whose workspace\n         \
                 crates compile below opt-level 3. Measured at opt-level 0: ~5-9x slower per\n         \
                 file and ~27x slower for the load scan than an optimized build. Use\n         \
                 --no-byte-compile to reuse existing .elc files, or --profile release-fast\n         \
                 for an optimized build.",
                profile.as_name()
            );
        }

        let bin_dir = bin_dir.unwrap_or_else(|| {
            default_bin_dir_with_target(&repo_root, &profile, parse_env.cargo_target_dir.as_deref())
        });

        Ok(FreshBuildOptions {
            repo_root,
            runtime_root,
            bin_dir,
            profile,
            production_capabilities,
            cargo_jobs,
            dry_run,
            check,
            bootstrap_clean_mode,
            native_comp,
            skip_build,
            no_byte_compile,
            features,
            aot_preload,
        })
    }
}

pub(crate) fn repository_root() -> PathBuf {
    env::var_os("NEXTEST_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_WORKSPACE_DIR")))
}

pub(crate) fn default_bin_dir(repo_root: &Path, profile: &BuildProfile) -> PathBuf {
    default_bin_dir_with_target(
        repo_root,
        profile,
        env::var_os("CARGO_TARGET_DIR").as_deref(),
    )
}

pub(crate) fn default_bin_dir_with_target(
    repo_root: &Path,
    profile: &BuildProfile,
    cargo_target_dir: Option<&OsStr>,
) -> PathBuf {
    cargo_target_dir
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                repo_root.join(path)
            }
        })
        .unwrap_or_else(|| repo_root.join("target"))
        .join(profile.target_subdir())
}

/// A cargo profile `fresh-build` was asked to build with.
///
/// Cargo profiles are user-extensible, so this is deliberately NOT a closed
/// set: `Custom` carries anything defined in Cargo.toml that xtask has no
/// opinion about. What the enum buys is that the profiles xtask *does* reason
/// about are named values rather than string comparisons -- in particular the
/// PGO classification below. Instrumentation is a build role, not a profile;
/// that role enters the lower pipeline directly after building its editor.
#[derive(Clone, Debug, PartialEq, Eq, strum::IntoStaticStr, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum BuildProfile {
    /// Fat-LTO, single-codegen-unit shipping build.
    Release,
    /// Fast incremental optimized build (no fat LTO, parallel codegen, no debug info).
    ReleaseFast,
    Profiling,
    /// Profile-guided shipping build.
    ReleasePgo,
    /// Profile-guided profiling build with shipping codegen in its own directory.
    ReleasePgoProfiling,
    /// Debug build (outputs to target/debug): workspace crates at opt-level 2,
    /// dependencies at 3. Byte-compiling with it works but is slower than an
    /// optimized build.
    Dev,
    Debug,
    Test,
    #[strum(disabled)]
    Custom(String),
}

impl BuildProfile {
    pub(crate) fn parse(name: &str) -> Self {
        use std::str::FromStr;
        Self::from_str(name).unwrap_or_else(|_| Self::Custom(name.to_string()))
    }

    /// The name to hand cargo, and the `target/<dir>` it writes to.
    pub(crate) fn as_name(&self) -> &str {
        match self {
            Self::Custom(name) => name,
            other => other.into(),
        }
    }

    /// Whether this profile CONSUMES a PGO profile, so `fresh-build` must run
    /// the instrument-train-merge passes first.
    ///
    /// Generation uses an explicit build role and never re-enters this dispatcher.
    pub(crate) fn consumes_pgo(&self) -> bool {
        matches!(self, Self::ReleasePgo | Self::ReleasePgoProfiling)
    }

    /// Optimized enough to byte-compile the Lisp tree with.  `dev` compiles its
    /// workspace crates at opt-level 2, below the release profiles, so it does
    /// not count.
    pub(crate) fn is_optimized(&self) -> bool {
        !matches!(self, Self::Dev | Self::Debug | Self::Test)
    }

    /// Directory name cargo writes this profile's artifacts into.
    ///
    /// Cargo does not simply use the profile name: `dev` and `test` share
    /// `target/debug`, and `bench` shares `target/release`.
    pub(crate) fn target_subdir(&self) -> &str {
        match self {
            Self::Dev | Self::Test => "debug",
            Self::Custom(name) if name == "bench" => "release",
            other => other.as_name(),
        }
    }
}

pub(crate) fn pipeline_paths(options: &FreshBuildOptions) -> PipelinePaths {
    let lisp_root = options.runtime_root.join("lisp");
    PipelinePaths {
        temacs: options.bin_dir.join(executable_name("neomacs-temacs")),
        bootstrap: options.bin_dir.join(executable_name("bootstrap-neomacs")),
        final_bin: options.bin_dir.join(executable_name("neomacs")),
        etc_root: options.runtime_root.join("etc"),
        makefile_in: lisp_root.join("Makefile.in"),
        leim_root: options.repo_root.join("leim"),
        admin_charsets_root: options.repo_root.join("admin/charsets"),
        admin_grammars_root: options.repo_root.join("admin/grammars"),
        admin_unidata_root: options.repo_root.join("admin/unidata"),
        lisp_root,
    }
}

pub(crate) fn executable_name(stem: &str) -> String {
    format!("{stem}{}", env::consts::EXE_SUFFIX)
}

pub(crate) fn print_usage() {
    print!("{}", usage_text());
}

pub(crate) fn usage_text() -> &'static str {
    "\
Usage: cargo xtask [fresh-build] (--release | --profile NAME | --check) [--bin-dir DIR] [--runtime-root DIR] [--dry-run] [--low-memory|--jobs N] [--native-comp|--no-native-comp] [--skip-build] [--no-byte-compile] [--bootstrap-clean|--incremental] [--aot-preload|--no-aot-preload]
       cargo xtask build-info --binary PATH [--runtime-root DIR] [--dry-run]
       cargo xtask check-dependency-coherence
       cargo xtask font-fixtures
       cargo xtask image-fixtures
       cargo xtask font-xwayland-parity
       cargo xtask treesit-grammars [LANGUAGE...]
       cargo xtask render-window-icon (--out-dir DIR [--layout macos-tile|full-bleed] | --out-ico FILE) [--source PATH]
       cargo xtask perf list
       cargo xtask perf run SCENARIO [--editor PATH] [--iterations N] [--frontend batch|tui|gui]
       cargo xtask perf compare SCENARIO --baseline-editor PATH --candidate-editor PATH [--samples N>=3]
       cargo xtask perf profile SCENARIO [--profiler perf] [--editor PATH] [--iterations N]
       cargo xtask gc-stress [--editor PATH] [--probe-dir DIR] [--filter SUBSTR]
                             [--address-limit-kb N] [--list]

gc-stress runs crates/xtask/gc-stress/*.el against target/release/neomacs (or --editor) with
NEOVM_GC_STRESS=1 (collect at every allocation-bearing safe point) and a
`ulimit -v` cap, and requires exit 0 plus each probe's `;;; expect:` line. It
is the standing detector for the missing-GC-root class: this collector is
precise, so a Lisp value riding Rust control flow is invisible to trace_roots
unless it was rooted deliberately, and such a bug is invisible to an ordinary
green suite (DIVERGENCES.md 161 and 162).

--release (or --profile NAME) is required: it selects both the Cargo profile and
the target/<dir> the runnable runtime is built in.

Build the GNU-shaped Neomacs runtime pipeline:
  1. cargo build --verbose -p neomacs with the selected product capabilities
  2. generate GNU early charset/unidata Lisp sources
  3. regenerate GNU subdirs.el files
  4. neomacs-temacs --temacs=pbootstrap
  5. bootstrap-neomacs byte-compiles the GNU COMPILE_FIRST set into .elc files
  6. bootstrap-neomacs generates GNU Unicode Lisp data
  7. bootstrap-neomacs runs GNU gen-lisp generators for leim and semantic
  8. bootstrap-neomacs generates loaddefs / ldefs-boot
  9. bootstrap-neomacs byte-compiles the GNU src/lisp.mk preloaded Lisp set
 10. neomacs-temacs --temacs=pdump (optional AOT preload production)
 11. neomacs byte-compiles the GNU compile-main Lisp set into .elc files
 12. neomacs exports the Org manuals, then makeinfo and install-info build the
     GNU Info manuals and info/dir (step 12 alone: `build-info`)

Options:
  --bin-dir DIR       Directory containing neomacs and generated role copies
                      (an INPUT: the binaries must already be there, e.g. with
                      --skip-build; it is not a cargo output directory)
  --features LIST     Comma-separated extra cargo features for stage 1, e.g.
                      vm-profile. Combine with --profile so the feature build
                      lands in its own target dir instead of replacing the
                      release binary (whose pdump would then stop matching).
  --runtime-root DIR  Runtime root containing lisp/ and etc/
  --release           Build with the shipping release profile (target/release;
                      equivalent to --profile release)
  --profile NAME      Build with Cargo profile NAME (outputs to target/<dir>).
                      Known profiles:
                        release               Shipping fat-LTO build: codegen-units=1,
                                              opt-level=3, non-incremental, no debug info
                                              (target/release)
                        release-fast          Fast optimized development/test runtime:
                                              no fat LTO, codegen-units=16, incremental,
                                              no debug info (target/release-fast)
                        profiling             Release-identical measurement codegen with
                                              function symbols (strip=none, debug=false;
                                              target/profiling). Source-line debug builds
                                              are separate diagnostic arms, not A/B gates.
                        release-pgo           Two-pass PGO shipping build
                                              (target/release-pgo; needs llvm-tools).
                                              Generation uses release-pgo in a run-owned
                                              target directory, then training and merge.
                        release-pgo-profiling PGO measurement build in its own directory
                                              (target/release-pgo-profiling), with shipping
                                              codegen and default debug=false, strip=none.
                        dev                   Debug build (target/debug; workspace crates
                                              at opt-level=2, deps at opt-level=3).
                                              Byte-compiling the Lisp tree is slower;
                                              --no-byte-compile reuses existing .elc.
                      Custom optimized Cargo.toml profiles are also accepted.
                      `debug` and `test` are rejected (use `dev`).
  --dry-run           Print planned commands without running them. No editor
                      is asked for emacs-version, so the Info stage leaves
                      emacsver.texi unchecked and reports how many manuals
                      include it.
  --check             Read-only staleness query (GNU make -q): report which
                      bytecode, generated Lisp, subdirs.el files, and
                      bootstrap-sensitive inputs a build would rebuild, and
                      build nothing. Defaults to the release profile's stamp
                      when no --release/--profile is given. Exit 0 = up to date,
                      1 = work needed (including when bootstrap-sensitive
                      inputs drifted since the last stamp or the stamp is
                      missing). Covers COMPILE_FIRST, preloaded, MAIN_FIRST
                      and compile-main (with its dependency closure),
                      subdirs.el, the leim, semantic grammar and custom/finder
                      generated sources, and the bootstrap-input fingerprint.
                      loaddefs is always scanned by its generator (which writes
                      only when the content changed) and is not evaluated
                      statically. The Info manuals are not evaluated.
  --low-memory        Bound every Cargo compile to one job; slower, but avoids
                      the release-link OOM reported on 8 GiB WSL/Nix machines
  --jobs N            Bound every Cargo compile to positive job count N
  --native-comp       Include native-comp-only COMPILE_FIRST entries
  --no-native-comp    Exclude native-comp-only COMPILE_FIRST entries
  --skip-build        Skip the initial cargo build -p neomacs stage
  --no-byte-compile   Skip byte-compilation steps (5, 9, 11); keep existing .elc
  --bootstrap-clean   GNU bootstrap-like build: remove every .elc and all
                      generated Lisp sources, then regenerate them, and compile
                      every Info manual again (GNU bootstrap-clean removes
                      both); the previous Info set stays until the new one is
                      complete. By default, fresh-build is incremental when
                      bootstrap-sensitive inputs match the last stamp and
                      auto-escalates to --bootstrap-clean when those inputs
                      drifted or the stamp is missing; an escalated build
                      compiles every Info manual again too. With
                      --no-byte-compile the Lisp bytecode is kept, and an
                      explicit --bootstrap-clean still compiles every Info
                      manual again. The default is incremental: keep existing
                      outputs and rebuild only what each stage's staleness
                      predicate selects (GNU plain make). An Info manual is
                      compiled again when one of its prerequisites changed or a
                      file published for it is missing or was altered, and
                      every manual is when the record of what the published set
                      was built from is missing or invalid.
  --incremental       Explicitly opt out of auto-escalation (warn if
                      bootstrap-sensitive inputs drifted, but keep existing
                      outputs). Cannot be combined with --bootstrap-clean or
                      --no-byte-compile.
  --no-aot-preload    Disable optional AOT preload production (the default).
  --aot-preload       Opt into preload production:
                      sets NEOVM_AOT_PRELOAD=1 on step (10), emits
                      libneomacs-preload.so + manifest beside the pdump, then
                      verifies both files. Runtime use remains opt-in with
                      NEOVM_AOT=1. Explicit --aot-preload --dry-run executes the
                      dump for real to list candidates + dedup stats without
                      linking/writing a preload; ordinary --dry-run only prints.

Environment:
  NEOMACS_NATIVE_COMP=yes
      Include the native-comp-only COMPILE_FIRST entries from lisp/Makefile.in.
"
}
