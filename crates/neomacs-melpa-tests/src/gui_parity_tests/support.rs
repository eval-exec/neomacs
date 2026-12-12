use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use neomacs_gui_tests::{DisplayHarness, DisplaySession, GuiBackend};
use neomacs_test_env::{CanonicalPin, TestScratchDir};

use crate::{
    DirectEditorChild, EmacsRuntime, EvalOutcome, MelpaSandbox, PreparedPackageSet,
    direct_probe_process_error, direct_probe_script, read_direct_probe_file,
    read_direct_probe_outcome, wrap_direct_probe_logs,
};

const GUI_TIMEOUT: Duration = Duration::from_secs(180);
const GUI_LOG_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GuiPairOutcome {
    pub gnu_emacs: EvalOutcome,
    pub neomacs: EvalOutcome,
    pub gnu_behavior: EvalOutcome,
    pub neomacs_behavior: EvalOutcome,
    /// The private `fonts.conf` both editors resolved fonts through, for
    /// fontconfig-level evidence about exactly that world.
    pub fonts_config: PathBuf,
    // Callers inspect fonts_config after both editor processes have exited.
    _fonts: TestScratchDir,
}

struct GuiEditorOutcome {
    behavior: EvalOutcome,
    with_logs: EvalOutcome,
}

/// The pinned font world both editors of a pair resolve fonts in.
///
/// Every GUI parity probe pins only the default face's family; characters the
/// pinned face does not cover (the ETAF corpus is full of Han text) fall back
/// through fontconfig to whatever the host installed, so a GNU row recorded on
/// one host disagrees with live GNU on another (`ebox--row-strut` fires when
/// the Han fallback is taller than the default face, MOVE-NOTE 6059). One
/// private `FONTCONFIG_FILE` holding exactly the display-stack pinned set plus
/// one pinned CJK face makes both engines' resolution host-independent: the
/// Han fallback is this file's Noto Sans CJK on every machine, or the probe
/// work has failed, not the host.
struct PinnedPairFonts {
    config: PathBuf,
    _scratch: TestScratchDir,
}

impl PinnedPairFonts {
    /// Materialize a private fonts directory plus its `fonts.conf` under the
    /// MELPA cache root, following `font_open_gui_oracle.rs`: only the copied
    /// `<dir>` and a private `<cachedir>` are configured, so the host's
    /// system fonts and caches are invisible. Each pair owns its directory,
    /// so parallel pairs never share a fontconfig cache being written.
    fn prepare(label: &str) -> Result<Self, String> {
        let root = TestScratchDir::new_in(
            neomacs_infra::melpa_cache_root(),
            &format!("gui-fontconfig-{label}"),
        )
        .map_err(|error| format!("failed to create pinned GUI font scratch: {error}"))?;
        match Self::prepare_config(root.path()) {
            Ok(config) => Ok(Self {
                config,
                _scratch: root,
            }),
            Err(error) => {
                root.mark_failed();
                Err(error)
            }
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "MELPA test fixture or grammar-cache population; not a published artifact."
    )]
    fn prepare_config(root: &Path) -> Result<PathBuf, String> {
        let fonts = root.join("fonts");
        fs::create_dir_all(&fonts).map_err(|error| {
            format!(
                "failed to create pinned GUI font dir {}: {error}",
                fonts.display()
            )
        })?;

        // The provisioning (not cached-only) accessors: this suite already
        // installs packages over the network, so a cold runner downloads the
        // pinned faces once under their lock rather than failing, and a warm
        // one pays one hash check.
        let desktop = neomacs_test_fonts::desktop_fonts().directory();
        let faces = fs::read_dir(desktop).map_err(|error| {
            format!(
                "failed to list pinned desktop fonts {}: {error}",
                desktop.display()
            )
        })?;
        for face in faces {
            let face = face.map_err(|error| {
                format!(
                    "failed to read pinned desktop font entry in {}: {error}",
                    desktop.display()
                )
            })?;
            if !face
                .file_type()
                .map_err(|error| {
                    format!(
                        "failed to stat pinned desktop font {}: {error}",
                        face.path().display()
                    )
                })?
                .is_file()
            {
                continue;
            }
            let to = fonts.join(face.file_name());
            fs::copy(face.path(), &to).map_err(|error| {
                format!(
                    "failed to copy pinned face {} into {}: {error}",
                    face.path().display(),
                    to.display()
                )
            })?;
        }
        let cjk = neomacs_test_fonts::noto_sans_cjk_variable();
        let cjk_name = cjk
            .file_name()
            .ok_or_else(|| "pinned CJK fixture has no file name".to_string())?;
        let to = fonts.join(cjk_name);
        fs::copy(cjk, &to).map_err(|error| {
            format!(
                "failed to copy pinned CJK face {} into {}: {error}",
                cjk.display(),
                to.display()
            )
        })?;

        let cache = root.join("fc-cache");
        fs::create_dir_all(&cache).map_err(|error| {
            format!(
                "failed to create pinned fontconfig cache {}: {error}",
                cache.display()
            )
        })?;
        let config = root.join("fonts.conf");
        fs::write(
            &config,
            format!(
                "<fontconfig><dir>{}</dir><cachedir>{}</cachedir></fontconfig>",
                fonts.display(),
                cache.display()
            ),
        )
        .map_err(|error| {
            format!(
                "failed to write pinned fonts.conf {}: {error}",
                config.display()
            )
        })?;
        Ok(config)
    }
}

/// Own one real display and sequential GNU/Neomacs graphical evaluations.
///
/// Callers supply only package setup plus the behavioral probe. This adapter
/// owns every startup/probe/result/log file, validates the existing direct
/// outcome envelope to exact EOF, and reaps each editor process tree before
/// reusing the display for the other editor.
pub(super) struct PackageGuiPair;

struct LinuxCpuAffinity {
    cpus: Vec<usize>,
}

impl LinuxCpuAffinity {
    fn current_first(limit: usize) -> Result<Self, String> {
        let mut allowed = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
        let status = unsafe {
            libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &raw mut allowed)
        };
        if status != 0 {
            return Err(format!(
                "failed to inspect GUI child CPU affinity: {}",
                std::io::Error::last_os_error()
            ));
        }
        let cpus = (0..libc::CPU_SETSIZE as usize)
            .filter(|cpu| unsafe { libc::CPU_ISSET(*cpu, &allowed) })
            .take(limit)
            .collect::<Vec<_>>();
        if cpus.is_empty() {
            return Err("GUI child CPU affinity contains no allowed CPUs".into());
        }
        Ok(Self { cpus })
    }

    fn apply(&self, command: &mut neomacs_test_env::PinnedCommand) {
        command.limit_to_cpus(&self.cpus);
    }
}

impl PackageGuiPair {
    pub(super) fn run(
        label: &str,
        packages: &PreparedPackageSet,
        probe_elisp: &str,
    ) -> Result<GuiPairOutcome, String> {
        let display = DisplayHarness::for_backend(GuiBackend::LinuxX11)
            .start_session(neomacs_infra::melpa_cache_root().join("gui-display"))
            .map_err(|error| format!("failed to start owned Xvfb display: {error}"))?;
        let affinity = LinuxCpuAffinity::current_first(4)?;
        let fonts = PinnedPairFonts::prepare(label)?;

        // Sequential use avoids focus, selection, and redisplay contention on
        // the shared real display while still holding one display owner.
        let gnu_emacs = run_editor(
            &display,
            &EmacsRuntime::gnu_emacs().with_timeout(GUI_TIMEOUT),
            label,
            packages,
            probe_elisp,
            &affinity,
            &fonts,
        );
        let neomacs = run_editor(
            &display,
            &EmacsRuntime::neomacs().with_timeout(GUI_TIMEOUT),
            label,
            packages,
            probe_elisp,
            &affinity,
            &fonts,
        );
        match (gnu_emacs, neomacs) {
            (Ok(gnu_emacs), Ok(neomacs)) => Ok(GuiPairOutcome {
                gnu_emacs: gnu_emacs.with_logs,
                neomacs: neomacs.with_logs,
                gnu_behavior: gnu_emacs.behavior,
                neomacs_behavior: neomacs.behavior,
                fonts_config: fonts.config,
                _fonts: fonts._scratch,
            }),
            (gnu_emacs, neomacs) => {
                fonts._scratch.mark_failed();
                Err(paired_gui_failure(label, gnu_emacs, neomacs))
            }
        }
    }
}

fn paired_gui_failure(
    label: &str,
    gnu_emacs: Result<GuiEditorOutcome, String>,
    neomacs: Result<GuiEditorOutcome, String>,
) -> String {
    fn phase(result: Result<GuiEditorOutcome, String>) -> String {
        match result {
            Ok(outcome) => format!("OK {}", outcome.with_logs),
            Err(error) => format!("ERROR {error}"),
        }
    }

    format!(
        "paired GUI probe `{label}` failed:\nGNU Emacs: {}\nNeomacs: {}",
        phase(gnu_emacs),
        phase(neomacs),
    )
}

#[expect(
    clippy::disallowed_methods,
    reason = "GUI parity editor fixture written into the case directory."
)]
fn run_editor(
    display: &DisplaySession,
    runtime: &EmacsRuntime,
    label: &str,
    packages: &PreparedPackageSet,
    probe_elisp: &str,
    affinity: &LinuxCpuAffinity,
    fonts: &PinnedPairFonts,
) -> Result<GuiEditorOutcome, String> {
    let sandbox = MelpaSandbox::new(&format!("{label}-gui-{}", runtime.name))?;
    let startup_path = packages.write_startup_file(sandbox.root())?;
    let probe_path = sandbox.root().join("gui-probe.el");
    let outcome_path = sandbox.root().join("gui-outcome.el");
    let outcome_tmp_path = sandbox.root().join("gui-outcome.el.partial");
    let stdout_path = sandbox.root().join("gui-editor.stdout");
    let stderr_path = sandbox.root().join("gui-editor.stderr");
    let mut script = direct_probe_script(label, "", probe_elisp, &outcome_path, &outcome_tmp_path);
    script.push_str("\n(kill-emacs 0)\n");
    fs::write(&probe_path, script).map_err(|error| {
        format!(
            "failed to write {} GUI probe {}: {error}",
            runtime.name,
            probe_path.display()
        )
    })?;

    let stdout = File::create(&stdout_path).map_err(|error| {
        format!(
            "failed to create {} GUI stdout {}: {error}",
            runtime.name,
            stdout_path.display()
        )
    })?;
    let stderr = File::create(&stderr_path).map_err(|error| {
        format!(
            "failed to create {} GUI stderr {}: {error}",
            runtime.name,
            stderr_path.display()
        )
    })?;

    let mut command = sandbox.command(&runtime);
    affinity.apply(&mut command);
    command
        .envs(packages.process_environment())
        .env("RUST_LOG", "off")
        // Both editors resolve fonts through this one private fontconfig,
        // covering only the pinned faces.  Without it, every probe's Han
        // fallback follows the host's installed fonts and a GNU row recorded
        // on one host disagrees with live GNU on another (MOVE-NOTE 6059);
        // with it, a row moves only when the pinned fixtures move.
        .env("FONTCONFIG_FILE", &fonts.config)
        // GNU Emacs' GTK build emits a dbind/AT-SPI warning on stderr when
        // the desktop accessibility bus is absent.  The paired outcome
        // compares both editors' captured stderr, so that host property is
        // pinned off for BOTH engines here, the same harness-side policy as
        // `jka-compr-verbose: nil` in the prepared startup: a host without an
        // accessibility bus must not decide the result.
        .env("NO_AT_BRIDGE", "1")
        .env("WINIT_UNIX_BACKEND", "x11")
        .args(["--quick", "--geometry", "100x35"]);
    // The display session pins the locale that keeps X11 clients and the
    // editor on one message encoding (`locale_pin`, neomacs-infra's
    // display.rs:869-873).  This command already carries the sandbox's
    // canonical pins, so a display variable that is itself a canonical pin
    // is a deliberate per-case override; the typed statement is the only
    // way to apply it, and a raw `env` would silently undo the recorded
    // environment (and is refused).
    for (name, value) in display.env() {
        match CanonicalPin::from_env_name(name) {
            Some(pin) => {
                command.override_pin(pin, value);
            }
            None => {
                command.env(name, value);
            }
        }
    }
    let display_name = display
        .env()
        .iter()
        .find_map(|(name, value)| (name == "DISPLAY").then_some(value))
        .ok_or_else(|| "owned Xvfb session did not publish DISPLAY".to_string())?;
    command
        .arg("--display")
        .arg(display_name)
        .arg("--load")
        .arg(&startup_path)
        .arg("--load")
        .arg(&probe_path)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));

    let mut child = DirectEditorChild::spawn(&mut command).map_err(|error| {
        format!(
            "failed to launch {} GUI probe `{label}`: {error}",
            runtime.name
        )
    })?;
    let status = child.wait_for_exit(runtime.timeout).map_err(|error| {
        direct_probe_process_error(runtime, label, error, &stdout_path, &stderr_path)
    })?;
    if !status.success() {
        return Err(direct_probe_process_error(
            runtime,
            label,
            format!("GUI editor exited with status {status}"),
            &stdout_path,
            &stderr_path,
        ));
    }

    // Read both logs even on success so oversized/non-UTF-8 output is a
    // protocol failure rather than an unbounded diagnostic artifact.
    let stdout = read_direct_probe_file(&stdout_path, GUI_LOG_LIMIT, "GUI stdout")?;
    let stderr = normalize_gui_stderr(read_direct_probe_file(
        &stderr_path,
        GUI_LOG_LIMIT,
        "GUI stderr",
    )?)?;
    let outcome =
        read_direct_probe_outcome(label, &outcome_path, &outcome_tmp_path).map_err(|error| {
            format!(
                "{} GUI probe `{label}` emitted an invalid exact-EOF outcome: {error}",
                runtime.name
            )
        })?;
    Ok(GuiEditorOutcome {
        behavior: outcome.clone(),
        with_logs: wrap_direct_probe_logs(outcome, stdout, stderr, &sandbox),
    })
}

/// A stderr line that describes the host's graphics or desktop stack rather
/// than editor behaviour. Whether one appears depends on the runner (a
/// compiled GSettings schema source, an X server with DRI3), so the same
/// probe prints it on one machine and not on another; it is classified out
/// of the recorded stderr. Every other line stays visible byte for byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostDiagnostic {
    /// GNU's GLib `g_settings_schema_source_lookup` assertion on a host with
    /// no schema source. GLib prefixes it with the process id and a
    /// wall-clock timestamp and writes a blank line before it.
    GioSchemaSourceMissing,
    /// Mesa's EGL/Vulkan notices on an X server without DRI3 (Xvfb).
    MesaWithoutDri3,
}

enum GuiStderrLine<'a> {
    Host(HostDiagnostic),
    Editor(&'a str),
}

const MESA_WITHOUT_DRI3_LINES: [&str; 4] = [
    "libEGL warning: DRI3 error: Could not get DRI3 device",
    "libEGL warning: Ensure your X server supports DRI3 to get accelerated rendering",
    "MESA: info: vulkan: No DRI3 support detected - required for presentation",
    "Note: you can probably enable DRI3 in your Xorg config",
];

fn classify_gui_stderr_line(line: &str) -> Result<GuiStderrLine<'_>, String> {
    const MARKER: &str = "): GLib-GIO-CRITICAL **: ";
    const CONDITION: &str = "g_settings_schema_source_lookup: assertion 'source != NULL' failed";

    if MESA_WITHOUT_DRI3_LINES.contains(&line) {
        return Ok(GuiStderrLine::Host(HostDiagnostic::MesaWithoutDri3));
    }
    if !(line.contains("GLib-GIO-CRITICAL") || line.contains(CONDITION)) {
        return Ok(GuiStderrLine::Editor(line));
    }
    // A line that mentions the GIO condition but is not exactly GLib's form
    // fails closed: only the known host warning may be classified out.
    let malformed = || format!("malformed volatile GNU GIO warning: {line:?}");
    // The attested oracle is installed as `emacs-31.1`. The resolver invokes
    // the canonical binary, and GLib records that basename (normalizing the
    // dot), so the program field is not always exactly `emacs`.
    let rest = line.strip_prefix('(').ok_or_else(malformed)?;
    let (program, after_program) = rest.split_once(':').ok_or_else(malformed)?;
    let program_ok = program == "emacs"
        || (program.starts_with("emacs-")
            && program.len() > "emacs-".len()
            && program
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-'));
    if !program_ok {
        return Err(malformed());
    }
    let (pid, after_marker) = after_program.split_once(MARKER).ok_or_else(malformed)?;
    let timestamp = after_marker
        .strip_suffix(&format!(": {CONDITION}"))
        .ok_or_else(malformed)?;
    if pid.is_empty()
        || !pid.bytes().all(|byte| byte.is_ascii_digit())
        || !valid_gio_timestamp(timestamp)
    {
        return Err(malformed());
    }
    Ok(GuiStderrLine::Host(HostDiagnostic::GioSchemaSourceMissing))
}

fn normalize_gui_stderr(stderr: String) -> Result<String, String> {
    let mut normalized = String::with_capacity(stderr.len());
    // GLib writes the blank line that precedes its critical message; hold a
    // blank line until the next line shows whose it is.
    let mut held_blank_line = false;
    for segment in stderr.split_inclusive('\n') {
        let (line, newline) = segment
            .strip_suffix('\n')
            .map_or((segment, ""), |line| (line, "\n"));
        if line.is_empty() && !newline.is_empty() {
            if held_blank_line {
                normalized.push('\n');
            }
            held_blank_line = true;
            continue;
        }
        match classify_gui_stderr_line(line)? {
            GuiStderrLine::Host(HostDiagnostic::GioSchemaSourceMissing) => {
                held_blank_line = false;
            }
            GuiStderrLine::Host(HostDiagnostic::MesaWithoutDri3) => {}
            GuiStderrLine::Editor(line) => {
                if std::mem::take(&mut held_blank_line) {
                    normalized.push('\n');
                }
                normalized.push_str(line);
                normalized.push_str(newline);
            }
        }
    }
    if held_blank_line {
        normalized.push('\n');
    }
    Ok(normalized)
}

fn valid_gio_timestamp(timestamp: &str) -> bool {
    let bytes = timestamp.as_bytes();
    bytes.len() == 12
        && bytes[2] == b':'
        && bytes[5] == b':'
        && bytes[8] == b'.'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 2 | 5 | 8) || byte.is_ascii_digit())
}

#[test]
fn gui_stderr_normalization_preserves_unrelated_diagnostics() {
    let stderr = concat!(
        "before\n\n",
        "(emacs:12345): GLib-GIO-CRITICAL **: 04:23:40.175: ",
        "g_settings_schema_source_lookup: assertion 'source != NULL' failed\n",
        "after\n\n",
        "libEGL warning: DRI3 error: Could not get DRI3 device\n",
        "libEGL warning: Ensure your X server supports DRI3 to get accelerated rendering\n",
        "MESA: info: vulkan: No DRI3 support detected - required for presentation\n",
        "Note: you can probably enable DRI3 in your Xorg config\n",
        "last\n",
    );
    assert_eq!(
        normalize_gui_stderr(stderr.into()).expect("classify exact host diagnostics"),
        "before\nafter\n\nlast\n",
        "host diagnostics and GLib's own blank line are classified out; \
         the editor's blank line before the Mesa notices stays"
    );
    assert_eq!(
        normalize_gui_stderr(
            concat!(
                "\n(emacs:7): GLib-GIO-CRITICAL **: 23:59:59.999: ",
                "g_settings_schema_source_lookup: assertion 'source != NULL' failed\n",
            )
            .into()
        )
        .expect("classify a lone GIO warning"),
        "",
        "a host with no schema source and a host with one record the same stderr"
    );
    assert_eq!(
        normalize_gui_stderr("a\n\n\nb\n".into()).expect("plain blank lines"),
        "a\n\n\nb\n"
    );
    assert_eq!(
        normalize_gui_stderr(
            concat!(
                "(emacs-31-1:12345): GLib-GIO-CRITICAL **: 04:23:40.175: ",
                "g_settings_schema_source_lookup: assertion 'source != NULL' failed\n",
            )
            .into()
        )
        .expect("classify the versioned oracle program name"),
        "",
        "the attested oracle's canonical basename is emacs-31.1, not emacs"
    );
    assert!(
        normalize_gui_stderr(
            "GLib-GIO-CRITICAL: g_settings_schema_source_lookup: assertion 'source != NULL' failed\n"
                .into()
        )
        .is_err(),
        "a GIO warning that is not exactly GLib's form must fail closed"
    );
}
