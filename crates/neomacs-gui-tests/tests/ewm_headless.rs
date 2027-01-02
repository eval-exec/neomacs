//! Neomacs as EWM, the Emacs Wayland Manager, without a screen (#1743).
//!
//! EWM is a Wayland compositor that Emacs loads as a module: the editor hosts
//! the compositor and is its client at the same time. Each test owns one such
//! editor, on virtual outputs, with its own runtime directory, home and
//! Wayland socket. Nothing here needs a GPU, a seat, a login session or D-Bus.
//!
//! EWM is pinned in `neomacs-infra`'s source lock, like EXWM. The suite applies
//! the patch beside its fixtures to a copy of that checkout, which is then built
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

use crate::neomacsclient_frames::{DaemonStartup, DisplaySelection, Fixture, OwnedChild};
use neomacs_infra::display::DisplaySession;
use neomacs_infra::packages::{self, CheckoutError, EWM_PIN};
use neomacs_test_env::TestScratchDir;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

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

/// The patched EWM checkout and what is built with it.
struct Ewm {
    source: PathBuf,
    /// The compositor module and the clipboard client, see `ewm.nix`.
    build: PathBuf,
    display: DisplaySession,
}

impl Ewm {
    /// `None` when this host cannot provide EWM and may skip.
    fn provision() -> Option<Self> {
        let root = neomacs_infra::workspace_root();
        match Self::prepare(&root) {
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

    fn prepare(root: &Path) -> Result<Self, Unprovisioned> {
        editor_shares_nix_libc(root)?;
        let display = DisplaySession::software_rendering_only().ok_or_else(|| {
            Unprovisioned::Unavailable(
                "no Vulkan loader variable names Mesa's software driver".to_owned(),
            )
        })?;
        let source = patched_checkout(&root.join(FIXTURES).join(PATCH))?;
        let build = build(root, &source)?;
        Ok(Self {
            source,
            build,
            display,
        })
    }

    fn module_dir(&self) -> PathBuf {
        self.build.join("share/emacs/site-lisp")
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

/// A copy of the pinned checkout with PATCH applied, kept under a name made of
/// both.
fn patched_checkout(patch: &Path) -> Result<PathBuf, Unprovisioned> {
    let pinned = packages::prepare_cached_locked_checkout(EWM_PIN, Duration::from_secs(300))
        .map_err(|error| match error {
            CheckoutError::Download(_) => Unprovisioned::Unavailable(error.to_string()),
            CheckoutError::Local(_) => Unprovisioned::Broken(error.to_string()),
        })?;
    let revision = text(&succeed(
        git(&pinned).args(["rev-parse", "HEAD"]),
        Unprovisioned::Broken,
    )?);
    let patch_id = text(&succeed(
        git(&pinned).arg("hash-object").arg(patch),
        Unprovisioned::Broken,
    )?);
    let parent = neomacs_infra::melpa_cache_root().join("ewm-patched");
    let published = parent.join(format!("{}-{}", &revision[..12], &patch_id[..12]));
    if published.is_dir() {
        return Ok(published);
    }
    // Prepared aside and renamed, so no test sees a half-made checkout. Aside
    // is beside: a rename cannot cross file systems.
    std::fs::create_dir_all(&parent).expect("create EWM cache directory");
    let scratch =
        TestScratchDir::new_in(&parent, "ewm-checkout").expect("create EWM checkout scratch");
    let source = scratch.join("source");
    succeed(
        git(&pinned).args(["clone", "--quiet", "."]).arg(&source),
        Unprovisioned::Broken,
    )?;
    // EWM's recipe builds the files git tracks, hence the index.
    succeed(
        git(&source).args(["apply", "--index"]).arg(patch),
        Unprovisioned::Broken,
    )?;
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

/// Build `ewm.nix`, or find it built; concurrent builds wait for one another.
fn build(root: &Path, source: &Path) -> Result<PathBuf, Unprovisioned> {
    let mut command = Command::new("nix-build");
    command
        .arg(root.join(FIXTURES).join("ewm.nix"))
        .arg("--argstr")
        .arg("src")
        .arg(source)
        .arg("--argstr")
        .arg("lock")
        .arg(root.join("flake.lock"))
        .arg("--out-link")
        .arg(source.with_extension("build"));
    let output = succeed(&mut command, Unprovisioned::Broken)?;
    Ok(PathBuf::from(text(&output)))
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
fn in_ewm_session(label: &str, test: impl FnOnce(&mut Fixture<'_>, &Ewm)) {
    let Some(ewm) = Ewm::provision() else {
        return;
    };
    let isolation = TestScratchDir::bounded("gui-ewm-").expect("create bounded isolation");
    let artifacts = TestScratchDir::new(label).expect("create EWM artifacts");
    let start = neomacs_infra::workspace_root()
        .join(FIXTURES)
        .join("start.el");
    let path = |path: &Path| path.to_str().expect("UTF-8 path").to_owned();
    let mut fixture = Fixture::spawn(
        &ewm.display,
        isolation.path(),
        artifacts,
        ewm.display.env().to_vec(),
        DisplaySelection::FromEnvironment,
        None,
        DaemonStartup {
            environment: &[
                ("EWM_HEADLESS", OUTPUTS.to_owned()),
                ("NEOMACS_EWM_SOURCE", path(&ewm.source)),
                ("NEOMACS_EWM_MODULE_DIR", path(&ewm.module_dir())),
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
    test(&mut fixture, &ewm);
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
    in_ewm_session("gui-ewm-outputs", |fixture, _| {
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
    in_ewm_session("gui-ewm-pairing", |fixture, _| {
        check(fixture, "(ewm-live-tests-frame-pairing)");
    });
}

#[test]
fn a_frame_follows_its_output() {
    in_ewm_session("gui-ewm-outputs-change", |fixture, _| {
        check(fixture, "(ewm-live-tests-move)");
        check(fixture, "(ewm-live-tests-rescale)");
        check(fixture, "(ewm-live-tests-reconfigure)");
    });
}

#[test]
fn focus_moves_between_outputs() {
    in_ewm_session("gui-ewm-focus", |fixture, _| {
        assert_eq!(fixture.evaluate("(ewm-headless-focus-moves)"), "(t t t t)");
    });
}

/// wl-clipboard is another client of EWM, so both directions cross it. The
/// editor alone would answer from its own copy.
#[test]
fn selections_cross_ewm_in_both_directions() {
    in_ewm_session("gui-ewm-selections", |fixture, ewm| {
        let environment: [(&str, String); 2] = ["XDG_RUNTIME_DIR", "WAYLAND_DISPLAY"].map(|name| {
            let value = fixture.evaluate(&format!("(getenv \"{name}\")"));
            (name, value.trim_matches('"').to_owned())
        });
        let client = |program: &str, selection: Selection| {
            let mut command = Command::new(ewm.build.join("bin").join(program));
            command
                .envs(environment.clone())
                // It would win over WAYLAND_DISPLAY.
                .env_remove("WAYLAND_SOCKET")
                .args(selection.option())
                .stdin(Stdio::null());
            command
        };
        let artifacts = fixture.artifacts.clone();
        let paste = |selection| {
            let output = artifacts.join("wl-paste.stdout");
            let mut child = OwnedChild(
                client("wl-paste", selection)
                    .arg("--no-newline")
                    .stdout(std::fs::File::create(&output).expect("create wl-paste output"))
                    .spawn()
                    .expect("start wl-paste"),
            );
            let status = child.wait("wl-paste", &artifacts);
            assert!(status.success(), "wl-paste {selection:?}: {status}");
            std::fs::read_to_string(output).expect("read wl-paste output")
        };

        fixture.evaluate("(ewm-headless-own-selections \"höhe 你\" \"erste 我\")");
        assert_eq!(paste(Selection::Clipboard), "höhe 你");
        assert_eq!(paste(Selection::Primary), "erste 我");

        for (selection, text) in [
            (Selection::Clipboard, "fremd 他"),
            (Selection::Primary, "zweite 她"),
        ] {
            // In the foreground it serves the text until it is dropped.
            let _owner = OwnedChild(
                client("wl-copy", selection)
                    .args(["--foreground", text])
                    .stdout(Stdio::null())
                    .spawn()
                    .expect("start wl-copy"),
            );
            fixture.wait_for("the other client's selection", |fixture| {
                fixture.evaluate(&format!(
                    "(equal (gui-get-selection '{} 'UTF8_STRING) \"{text}\")",
                    selection.symbol()
                )) == "t"
            });
        }
    });
}

#[derive(Clone, Copy, Debug)]
enum Selection {
    Clipboard,
    Primary,
}

impl Selection {
    /// The option that makes wl-clipboard use this selection.
    fn option(self) -> Option<&'static str> {
        match self {
            Self::Clipboard => None,
            Self::Primary => Some("--primary"),
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            Self::Clipboard => "CLIPBOARD",
            Self::Primary => "PRIMARY",
        }
    }
}

/// EWM tiles toplevels; a child frame must stay inside its parent's window.
#[test]
fn a_child_frame_is_not_a_toplevel_of_ewm() {
    in_ewm_session("gui-ewm-child-frame", |fixture, _| {
        assert_eq!(
            fixture.evaluate("(ewm-headless-child-frame)"),
            "(t (60 . 40) t t)"
        );
    });
}
