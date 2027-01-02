//! Neomacs as EWM, the Emacs Wayland Manager, without a screen (#1743).
//!
//! EWM is a Wayland compositor that Emacs loads as a module: the editor hosts
//! the compositor and is its client at the same time. Each test owns one such
//! editor, on virtual outputs, with its own runtime directory, home and
//! Wayland socket. Nothing here needs a GPU, a seat, a login session or D-Bus.
//!
//! EWM is pinned to one commit, with the patch beside the fixtures, and built
//! by EWM's own Nix recipe against the nixpkgs Neomacs pins. The editor loads
//! that module, so it must come from the same Nix development shell. A host
//! without such an editor, without Nix or git, or that cannot download EWM,
//! skips with a message; set
//! `NEOMACS_REQUIRE_EWM=1` to make that a failure. A patch that does not apply
//! and a build that fails are always failures.
//!
//! The headless backend draws nothing and has no keyboard. Pixels, typing and
//! the login session stay with EWM's own VM test.

#![expect(
    clippy::disallowed_methods,
    reason = "test-support harness: runs git and nix to provision the pinned EWM"
)]

use crate::neomacsclient_frames::{DaemonStartup, DisplaySelection, Fixture};
use neomacs_infra::display::DisplaySession;
use neomacs_test_env::TestScratchDir;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const REPOSITORY: &str = "https://codeberg.org/ezemtsov/ewm.git";
/// The EWM commit under test. `neomacs-headless.patch` applies to it.
const REVISION: &str = "cdc46d5a642a413cb6966c66f01965701c08c71f";
const FIXTURES: &str = "crates/neomacs-gui-tests/fixtures/ewm";
const PATCH: &str = "neomacs-headless.patch";
/// Two outputs of different size, so a frame on the wrong one is visible.
const OUTPUTS: &str = "1280x800,1024x768";

/// Why there is no EWM to test with.
enum Unprovisioned {
    /// This host cannot get it; the tests have nothing to say.
    Unavailable(String),
    /// The pin, the patch or the build is wrong.
    Broken(String),
}

/// The patched EWM checkout and the compositor module built from it.
struct Ewm {
    source: PathBuf,
    module_dir: PathBuf,
}

impl Ewm {
    /// `None` when this host cannot provide EWM and may skip.
    fn provision() -> Option<Self> {
        let root = neomacs_infra::workspace_root();
        let provisioned = editor_shares_nix_libc(&root)
            .and_then(|()| checkout(&root.join(FIXTURES).join(PATCH)))
            .and_then(|source| {
                let module_dir = build_module(&root, &source)?;
                Ok(Self { source, module_dir })
            });
        match provisioned {
            Ok(ewm) => Some(ewm),
            Err(Unprovisioned::Broken(reason)) => panic!("EWM tests: {reason}"),
            Err(Unprovisioned::Unavailable(reason)) => {
                let required =
                    std::env::var_os("NEOMACS_REQUIRE_EWM").is_some_and(|value| value == "1");
                assert!(!required, "EWM tests: {reason}");
                eprintln!("EWM tests: skipping; {reason}");
                None
            }
        }
    }
}

/// A module linked to Nix's glibc needs an editor that runs on it. The ELF
/// interpreter, whose path the linker puts in the first page, tells.
fn editor_shares_nix_libc(root: &Path) -> Result<(), Unprovisioned> {
    let binary = neomacs_test_env::neomacs_binary_path(root);
    let mut first_page = Vec::new();
    std::fs::File::open(&binary)
        .and_then(|file| file.take(4096).read_to_end(&mut first_page))
        .map_err(|error| {
            Unprovisioned::Unavailable(format!("cannot read {}: {error}", binary.display()))
        })?;
    let interpreter = first_page
        .split(|byte| *byte == 0)
        .filter_map(|field| std::str::from_utf8(field).ok())
        .find(|field| field.starts_with('/') && field.contains("/ld-"));
    if interpreter.is_some_and(|path| path.starts_with("/nix/store/")) {
        return Ok(());
    }
    Err(Unprovisioned::Unavailable(format!(
        "{} was not built in the Nix development shell (interpreter {interpreter:?})",
        binary.display()
    )))
}

/// The pinned commit with PATCH applied, kept under a name made of both.
fn checkout(patch: &Path) -> Result<PathBuf, Unprovisioned> {
    let patch_id = text(&succeed(
        git(Path::new(".")).arg("hash-object").arg(patch),
        Unprovisioned::Broken,
    )?);
    let parent = neomacs_infra::melpa_cache_root().join("ewm");
    let published = parent.join(format!("{}-{}", &REVISION[..12], &patch_id[..12]));
    if published.is_dir() {
        return Ok(published);
    }
    // Prepared aside and renamed, so no test sees a half-made checkout.
    let scratch = TestScratchDir::new("ewm-checkout").expect("create EWM checkout scratch");
    let source = scratch.join("source");
    std::fs::create_dir(&source).expect("create EWM checkout");
    succeed(
        git(&source).args(["init", "--quiet"]),
        Unprovisioned::Broken,
    )?;
    succeed(
        git(&source).args(["fetch", "--quiet", "--depth=1", REPOSITORY, REVISION]),
        Unprovisioned::Unavailable,
    )?;
    succeed(
        git(&source).args(["checkout", "--quiet", "--detach", REVISION]),
        Unprovisioned::Broken,
    )?;
    // EWM's recipe builds the files git tracks, hence the index.
    succeed(
        git(&source).args(["apply", "--index"]).arg(patch),
        Unprovisioned::Broken,
    )?;
    std::fs::create_dir_all(&parent).expect("create EWM cache directory");
    match std::fs::rename(&source, &published) {
        Ok(()) => Ok(published),
        // Another test process published the same content first.
        Err(_) if published.is_dir() => Ok(published),
        Err(error) => Err(Unprovisioned::Broken(format!(
            "publish {}: {error}",
            published.display()
        ))),
    }
}

/// Build the module, or find it built; concurrent builds wait for one another.
fn build_module(root: &Path, source: &Path) -> Result<PathBuf, Unprovisioned> {
    let mut command = Command::new("nix-build");
    command
        .arg(root.join(FIXTURES).join("core.nix"))
        .arg("--argstr")
        .arg("src")
        .arg(source)
        .arg("--argstr")
        .arg("lock")
        .arg(root.join("flake.lock"))
        .arg("--out-link")
        .arg(source.with_extension("module"));
    let output = succeed(&mut command, Unprovisioned::Broken)?;
    let module_dir = PathBuf::from(text(&output)).join("share/emacs/site-lisp");
    assert!(
        module_dir.join("ewm-core.so").is_file(),
        "no ewm-core.so in {}",
        module_dir.display()
    );
    Ok(module_dir)
}

/// git in DIRECTORY, without the user's or the host's configuration.
fn git(directory: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    command
}

/// Run COMMAND. A missing program is the host's lack; a failure is FAILURE.
fn succeed(
    command: &mut Command,
    failure: fn(String) -> Unprovisioned,
) -> Result<Output, Unprovisioned> {
    let output = command
        .output()
        .map_err(|error| Unprovisioned::Unavailable(format!("cannot run {command:?}: {error}")))?;
    if output.status.success() {
        return Ok(output);
    }
    Err(failure(format!(
        "{command:?} failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    )))
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Run TEST in an EWM session of its own, then end the session by exiting
/// Emacs, which must let go of the display before the compositor stops.
fn in_ewm_session(label: &str, test: impl FnOnce(&Fixture<'_>)) {
    let Some(ewm) = Ewm::provision() else {
        return;
    };
    let isolation = TestScratchDir::bounded("gui-ewm-").expect("create bounded isolation");
    let artifacts = TestScratchDir::new(label).expect("create EWM artifacts");
    let session = DisplaySession::software_rendering_only();
    let start = neomacs_infra::workspace_root()
        .join(FIXTURES)
        .join("start.el");
    let path = |path: &Path| path.to_str().expect("UTF-8 path").to_owned();
    let mut fixture = Fixture::spawn(
        &session,
        isolation.path(),
        artifacts,
        session.env().to_vec(),
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup {
            environment: &[
                ("EWM_HEADLESS", OUTPUTS.to_owned()),
                ("NEOMACS_EWM_SOURCE", path(&ewm.source)),
                ("NEOMACS_EWM_MODULE_DIR", path(&ewm.module_dir)),
                // Out of reach: the user's session bus.
                ("DBUS_SESSION_BUS_ADDRESS", "disabled:".to_owned()),
            ],
            arguments: &[OsString::from("-l"), start.into_os_string()],
        },
    );
    fixture.wait_for_socket();
    fixture.wait_for("the EWM session", |fixture| {
        fixture.evaluate("(and (fboundp 'ewm-headless-child-frame) ewm--compositor-ready)") == "t"
    });
    check(&fixture, "(ewm-live-tests-setup)");
    test(&fixture);
    let status = fixture.kill_emacs();
    assert!(
        status.success(),
        "Neomacs left the EWM session with {status}; artifacts: {}",
        fixture.artifacts.display()
    );
}

/// Evaluate FORM, one of EWM's live checks, which returns its "PASS" line.
/// A "SKIP" line means the session is not the one these tests set up.
fn check(fixture: &Fixture<'_>, form: &str) {
    let line = fixture.evaluate(form);
    assert!(line.starts_with("\"PASS "), "{form}: {line}");
}

#[test]
fn every_output_shows_a_neomacs_frame_of_its_size() {
    in_ewm_session("gui-ewm-outputs", |fixture| {
        check(fixture, "(ewm-live-tests-outputs)");
        assert_eq!(
            fixture.evaluate(
                "(mapcar (lambda (output) \
                   (let ((frame (ewm-output-active-frame output))) \
                     (list (framep frame) (frame-pixel-width frame) (frame-pixel-height frame)))) \
                 '(\"HEADLESS-1\" \"HEADLESS-2\"))"
            ),
            "((neo 1280 800) (neo 1024 768))"
        );
    });
}

/// EWM pairs a frame with the next toplevel it sees, so a hidden frame that
/// owned a window would shift every later pair.
#[test]
fn hidden_shown_and_deleted_frames_pair_with_their_own_surfaces() {
    in_ewm_session("gui-ewm-pairing", |fixture| {
        check(fixture, "(ewm-live-tests-frame-pairing)");
    });
}

#[test]
fn a_frame_follows_its_output() {
    in_ewm_session("gui-ewm-outputs-change", |fixture| {
        check(fixture, "(ewm-live-tests-move)");
        check(fixture, "(ewm-live-tests-rescale)");
        check(fixture, "(ewm-live-tests-reconfigure)");
    });
}

#[test]
fn focus_moves_between_outputs() {
    in_ewm_session("gui-ewm-focus", |fixture| {
        assert_eq!(fixture.evaluate("(ewm-headless-focus-moves)"), "(t t t t)");
    });
}

/// The editor serves and reads selections through a compositor that runs in
/// its own process, where waiting on the wrong side would hang both.
#[test]
fn selections_make_the_round_trip_through_ewm() {
    in_ewm_session("gui-ewm-selections", |fixture| {
        assert_eq!(
            fixture.evaluate("(ewm-headless-selections \"höhe 你\")"),
            "(\"höhe 你\" \"你 ehöh\")"
        );
    });
}

/// EWM tiles toplevels; a child frame must stay inside its parent's window.
#[test]
fn a_child_frame_is_not_a_toplevel_of_ewm() {
    in_ewm_session("gui-ewm-child-frame", |fixture| {
        assert_eq!(
            fixture.evaluate("(ewm-headless-child-frame)"),
            "(t (60 . 40) 0)"
        );
    });
}
