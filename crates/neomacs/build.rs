use std::{
    env, io,
    path::{Path, PathBuf},
    process::Command,
};
use vergen_gitcl::{Cargo, Emitter, Gitcl, Rustc};

mod build_support;

use build_support::{
    CargoProfileName, HeadTarget, OwnedGitWorktree, PgoInstrumentation, git_output_line,
    git_provenance_watches, ico_to_win32_res, rerun_if_changed_directive, tracked_file_paths,
    windows_icon_link_args, windows_manifest_link_args,
};

// The full `neovm_jit_*` runtime-shim set an AOT preload `.so` imports
// (`#[unsafe(no_mangle)] pub` in neovm-core). SINGLE SOURCE OF TRUTH (R2-C2):
// the list lives in `crates/neovm-eval/src/emacs_core/runtime/jit/shim_names.rs` and is
// `include!`-ed here (as `NEOVM_JIT_SHIM_NAMES`) so this production export set
// can never drift from neovm-core's `MIR_SHIM_NAMES` or its lib build.rs export
// set. Still MUST match the shim DEFINITIONS in jit/compile.rs + `JIT_SHIM_ANCHOR`.
// R2-B5: the PRODUCTION `neomacs` binary exports these into its DYNAMIC symbol
// table so the dump-time `libneomacs-preload.so` (R2) binds its undefined shim
// imports at `dlopen`. Under the workspace linker `wild`, plain `-rdynamic` does
// NOT promote these address-only-referenced fns — each must be named with
// `--export-dynamic-symbol` (the R1c carry-forward; without it the preload `.so`
// aborts on first shim call).
// The relative path is the ONE spelling of the shared source file: the same
// macro feeds `include!` and the `rerun-if-changed` watcher in main(), so the
// two can never disagree (a watch path that names nothing makes cargo treat
// the file as changed on every invocation and rebuild this crate forever).
macro_rules! shim_names_rel {
    () => {
        "../neovm-eval/src/emacs_core/runtime/jit/shim_names.rs"
    };
}
include!(shim_names_rel!());

/// R2-B5: export the `neovm_jit_*` shims into the `neomacs` binary's dynamic
/// symbol table (Linux + `jit` only) so the AOT preload `.so` resolves them at
/// dlopen. Targets ONLY the `neomacs` bin (`rustc-link-arg-bin=neomacs=`), not
/// any test or example.
fn export_jit_shims_for_aot(target_os: &str) {
    if target_os != "linux" || env::var_os("CARGO_FEATURE_JIT").is_none() {
        return;
    }
    println!("cargo:rustc-link-arg-bin=neomacs=-rdynamic");
    for shim in NEOVM_JIT_SHIM_NAMES {
        println!("cargo:rustc-link-arg-bin=neomacs=-Wl,--export-dynamic-symbol={shim}");
    }
}

fn emit_build_provenance() -> Result<(), Box<dyn std::error::Error>> {
    // Only source- and toolchain-derived values belong in the binary. In
    // particular, do not emit wall-clock build time: that would make two
    // builds of the same revision differ for no semantic reason.
    let owned_worktree = discover_owned_git_worktree()?;
    let cargo = Cargo::builder().target_triple(true).build();
    let rustc = Rustc::builder().semver(true).build();
    let mut emitter = Emitter::default();
    if let Some(owned_worktree) = owned_worktree.as_ref() {
        let mut git = Gitcl::builder()
            .sha(false)
            .dirty(false)
            .commit_timestamp(true)
            .build();
        git.at_path(owned_worktree.as_path().to_path_buf());
        emitter.add_instructions(&git)?;
    }
    emitter
        .add_instructions(&cargo)?
        .add_instructions(&rustc)?
        .emit()?;
    if let Some(owned_worktree) = owned_worktree {
        emit_git_worktree_rerun_inputs(owned_worktree)?;
    }

    // Cargo's PROFILE variable deliberately collapses custom profiles to their
    // `dev`/`release` ancestor. The artifact directory retains custom profile
    // names, including Neomacs' release-pgo*, so recover the selected identity
    // from OUT_DIR: <profile-dir>/build/<package-hash>/out (Cargo <= 1.99) or
    // <profile-dir>/build/<package>/<hash>/out (newer Cargo). Cargo's built-in
    // dev/test and release/bench pairs share directories; xtask provides the
    // exact selection, while a direct Cargo invocation reports the honest
    // ambiguous class rather than guessing.
    println!("cargo:rerun-if-env-changed=NEOMACS_BUILD_PROFILE");
    let out_dir =
        PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Cargo did not provide OUT_DIR")
        })?);
    let explicitly_selected_profile = env::var("NEOMACS_BUILD_PROFILE").ok();
    let profile =
        CargoProfileName::from_build_inputs(&out_dir, explicitly_selected_profile.as_deref())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "Cargo profile {:?} does not match artifact directory {}",
                        explicitly_selected_profile,
                        out_dir.display(),
                    ),
                )
            })?;
    println!("cargo:rustc-env=NEOMACS_BUILD_PROFILE={}", profile.as_str());
    // Source-owned profile semantics: release became the shipping fat-LTO
    // profile in epoch 2. Never read an inherited epoch override; an older
    // fast-release executable must not gain shipping admission from its name.
    println!("cargo:rustc-env=NEOMACS_BUILD_PROFILE_EPOCH=2");
    // The generation and consumer stages deliberately share a profile name.
    // Derive instrumentation from the actual compiler flags, never an inherited
    // metadata override or a directory/profile-name guess.
    println!("cargo:rerun-if-env-changed=CARGO_ENCODED_RUSTFLAGS");
    let encoded_flags = match env::var("CARGO_ENCODED_RUSTFLAGS") {
        Ok(flags) => Some(flags),
        Err(env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let instrumentation = PgoInstrumentation::from_encoded_rustflags(encoded_flags.as_deref());
    println!(
        "cargo:rustc-env=NEOMACS_BUILD_PGO_INSTRUMENTATION={}",
        instrumentation.transport_value()
    );
    Ok(())
}

fn git_stdout(args: &[&str], current_dir: Option<&std::path::Path>) -> io::Result<Option<Vec<u8>>> {
    let mut command = Command::new("git");
    command.args(args);
    if let Some(current_dir) = current_dir {
        command.current_dir(current_dir);
    }
    let output = match command.output() {
        Ok(output) => output,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(output.status.success().then_some(output.stdout))
}

fn discover_owned_git_worktree() -> Result<Option<OwnedGitWorktree>, Box<dyn std::error::Error>> {
    let workspace_root = PathBuf::from(env::var_os("CARGO_WORKSPACE_DIR").ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "workspace .cargo/config.toml did not provide CARGO_WORKSPACE_DIR",
        )
    })?);
    let Some(discovered_root) =
        git_stdout(&["rev-parse", "--show-toplevel"], Some(&workspace_root))?
    else {
        return Ok(None);
    };
    let workspace_root = workspace_root.canonicalize()?;
    let discovered_root =
        PathBuf::from(std::str::from_utf8(&discovered_root)?.trim()).canonicalize()?;
    if workspace_root != discovered_root {
        return Ok(None);
    }
    let manifests_are_tracked = git_stdout(
        &[
            "ls-files",
            "--error-unmatch",
            "--",
            "Cargo.toml",
            "crates/neomacs/Cargo.toml",
        ],
        Some(&workspace_root),
    )?
    .is_some();
    Ok(OwnedGitWorktree::from_canonical_roots(
        workspace_root,
        &discovered_root,
        manifests_are_tracked,
    ))
}

/// Declare the worktree inputs of the embedded provenance to Cargo.
///
/// The emitted `VERGEN_GIT_*` values depend on exactly three things: the
/// commit `HEAD` names (SHA and commit timestamp), the index, and the tracked
/// files (`git status --porcelain --untracked-files=no`).  Each is named as a
/// file that exists.  The previous design watched every tracked top-level
/// entry as a directory, which handed Cargo the mtime of every build output
/// beneath `lisp/` and `crates/`, so each fresh-build re-armed this package's
/// build script and recompiled both executables; see [`tracked_file_paths`].
///
/// vergen's own `HEAD`/ref watches never fire from a workspace member: it
/// checks `.git/HEAD` relative to the crate directory, where the path does not
/// exist.  The identity watches are therefore emitted here, absolute.
fn emit_git_worktree_rerun_inputs(
    owned_worktree: OwnedGitWorktree,
) -> Result<(), Box<dyn std::error::Error>> {
    let worktree_root = owned_worktree.into_path_buf();
    let head = git_path(&worktree_root, "HEAD")?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "git did not report the HEAD path")
    })?;
    let symbolic_ref = git_stdout(&["symbolic-ref", "-q", "HEAD"], Some(&worktree_root))?
        .map(|raw| Ok::<_, io::Error>(git_line(&raw)?.to_owned()))
        .transpose()?
        .filter(|name| !name.is_empty());
    let target = match &symbolic_ref {
        Some(ref_name) => HeadTarget::resolve(
            symbolic_ref.as_deref(),
            git_path(&worktree_root, ref_name)?,
            git_path(&worktree_root, "packed-refs")?,
            git_path(&worktree_root, "reftable")?,
        ),
        None => HeadTarget::Detached,
    };
    let index = git_path(&worktree_root, "index")?;
    for path in git_provenance_watches(head, target, index) {
        emit_rerun_if_changed(&path)?;
    }

    let tracked_paths =
        git_stdout(&["ls-files", "-z"], Some(&worktree_root))?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "verified Neomacs Git worktree became unavailable",
            )
        })?;
    for path in tracked_file_paths(&tracked_paths, &worktree_root)? {
        // An index entry whose worktree file is gone -- a deletion not yet
        // staged -- stays unwatched: Cargo reports a missing path as changed on
        // every invocation, so naming it would rerun this script, and
        // recompile both executables, until the deletion were staged.  The
        // deletion itself is still seen (present becomes missing once), and
        // `git checkout --` / `git restore` rewrite the index when the file
        // comes back.
        if path.is_file() {
            emit_rerun_if_changed(&path)?;
        }
    }
    Ok(())
}

/// A path that cannot be named fails the build: leaving it unwatched would
/// keep the embedded dirty state stale without a word.
fn emit_rerun_if_changed(path: &Path) -> io::Result<()> {
    println!("{}", rerun_if_changed_directive(path)?);
    Ok(())
}

/// One line of git output as an `io::Result`; see [`git_output_line`].
fn git_line(raw: &[u8]) -> io::Result<&str> {
    git_output_line(raw).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// An absolute path inside the repository's git directory, from
/// `git rev-parse --path-format=absolute --git-path NAME`.  Resolves per-worktree
/// files (`HEAD`, `index`) and shared ones (`packed-refs`, branch refs) alike,
/// so a linked worktree is covered.  `None` when git reports nothing for NAME.
fn git_path(worktree_root: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    let Some(raw) = git_stdout(
        &["rev-parse", "--path-format=absolute", "--git-path", name],
        Some(worktree_root),
    )?
    else {
        return Ok(None);
    };
    let path = git_line(&raw)?;
    Ok((!path.is_empty()).then(|| PathBuf::from(path)))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    emit_build_provenance()?;
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    println!("cargo:rerun-if-changed={}", shim_names_rel!());
    export_jit_shims_for_aot(&target_os);
    if target_os == "windows" {
        let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
        match target_env.as_str() {
            "msvc" => println!("cargo:rustc-link-arg-bin=neomacs=/STACK:134217728"),
            "gnu" => println!("cargo:rustc-link-arg-bin=neomacs=-Wl,--stack,134217728"),
            _ => {}
        }
        let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Cargo did not provide CARGO_MANIFEST_DIR",
            )
        })?);
        let manifest_path = manifest_dir.join("neomacs.manifest");
        println!("cargo:rerun-if-changed=neomacs.manifest");
        for directive in windows_manifest_link_args(&target_os, &target_env, &manifest_path)? {
            println!("{directive}");
        }
        let icon_path = manifest_dir.join("../../assets/neomacs.ico");
        println!("cargo:rerun-if-changed=../../assets/neomacs.ico");
        if target_env == "msvc" {
            let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "Cargo did not provide OUT_DIR")
            })?);
            let ico_bytes = std::fs::read(&icon_path)?;
            let res_bytes = ico_to_win32_res(&ico_bytes)?;
            let res_path = out_dir.join("neomacs-icon.res");
            #[expect(
                clippy::disallowed_methods,
                reason = "build script: writes generated Win32 icon .res file into Cargo OUT_DIR; not a published artifact."
            )]
            std::fs::write(&res_path, &res_bytes)?;
            let windows_tools_enabled = env::var_os("CARGO_FEATURE_WINDOWS_TOOLS").is_some();
            for directive in
                windows_icon_link_args(&target_os, &target_env, windows_tools_enabled, &res_path)?
            {
                println!("{directive}");
            }
        }
        return Ok(());
    }

    // Native linkage belongs to neomacs-terminfo. Runtime lookup remains an
    // executable packaging concern (not propagated from a dependency's rlib).
    if let Some(paths) = env::var_os("DEP_NEOMACS_TERMINFO_RUNTIME_LIBDIRS") {
        for path in env::split_paths(&paths) {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{}", path.display());
        }
    }
    Ok(())
}
