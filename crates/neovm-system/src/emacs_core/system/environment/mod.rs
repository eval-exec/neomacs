//! Lisp-visible and child-process environment policy.
//!
//! GNU Emacs deliberately separates the editor's mutable
//! `process-environment` from the native process environment. Missing
//! variables normally stay missing; `DISPLAY` is the exception because it is
//! associated with the selected GUI frame and falls back to the immutable
//! startup snapshot.

use neovm_eval::emacs_core::eval::Context;
use neovm_eval::emacs_core::eval::data::window_state::{Frame, FrameDisplayIdentity};
use neovm_value::display_vocab::{FrameId, FrameQueryParam};
use neovm_value::error::EvalResult;
use neovm_value::foreign_bytes::ForeignBytes;
use neovm_value::heap_types::LispString;
use neovm_value::value::Value;
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
use std::path::Path;

pub(crate) enum EnvironmentLookup {
    Value(Value),
    Negative,
    Missing,
}

/// A variable of the environment this process started with.
struct HostVariable {
    name: ForeignBytes,
    value: ForeignBytes,
}

impl HostVariable {
    #[cfg(windows)]
    fn is_named(&self, name: &str) -> bool {
        self.name.as_bytes().eq_ignore_ascii_case(name.as_bytes())
    }

    /// The `NAME=VALUE` entry of `process-environment`.
    fn into_lisp_entry(self) -> Value {
        let mut entry = self.name.into_bytes();
        entry.push(b'=');
        entry.extend_from_slice(self.value.as_bytes());
        ForeignBytes::from(entry).into_value_by_content()
    }
}

struct HostEnvironmentSnapshot {
    process_environment: Value,
    #[cfg(windows)]
    warn_legacy_c_dot_emacs: bool,
}

fn host_process_environment() -> HostEnvironmentSnapshot {
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut variables: Vec<HostVariable> = std::env::vars_os()
        .map(|(name, value)| HostVariable {
            name: ForeignBytes::from_os_str(&name),
            value: ForeignBytes::from_os_str(&value),
        })
        .collect();
    // Mirror GNU `w32.c init_environment` (`src/w32.c:2923-3152`): guarantee
    // HOME is set on Windows, checking:
    //   1. outside HOME env var
    //   2. HKCU\SOFTWARE\GNU\Emacs\HOME (REG_SZ or expanded REG_EXPAND_SZ)
    //   3. HKLM\SOFTWARE\GNU\Emacs\HOME
    //   4. "C:/" if C:\.emacs exists (emitting GNU's deprecation warning)
    //   5. SHGetFolderPathW(CSIDL_APPDATA) / %APPDATA% / %USERPROFILE%
    //   6. "C:/" fallback
    #[cfg(windows)]
    let warn_legacy_c_dot_emacs = if !variables.iter().any(|variable| variable.is_named("HOME")) {
        let resolved = neovm_value::system_vocab::w32_env::resolve_windows_home();
        let warn = resolved.should_warn_legacy_c_dot_emacs();
        variables.push(HostVariable {
            name: ForeignBytes::from("HOME"),
            value: ForeignBytes::from_os_str(&resolved.path),
        });
        warn
    } else {
        false
    };
    // Mirror GNU `w32.c init_environment` (`src/w32.c:2923-2944, 3065-3152`):
    // populate optional `dflt_envvars[]` entries from `SOFTWARE\GNU\Emacs`
    // when absent from the outside environment.
    #[cfg(windows)]
    for var in neovm_value::system_vocab::w32_env::RegistryOverrideVar::iter_all() {
        let name = var.as_str();
        if !variables.iter().any(|variable| variable.is_named(name))
            && let Some(value) = neovm_value::system_vocab::w32_env::resolve_registry_env_var(name)
        {
            variables.push(HostVariable {
                name: ForeignBytes::from(name),
                value: ForeignBytes::from_os_str(&value),
            });
        }
    }
    // GNU w32.c init_environment also guarantees SHELL before Lisp snapshots
    // the process environment: check `SOFTWARE\GNU\Emacs\SHELL` before falling
    // back to the private cmdproxy path.
    #[cfg(windows)]
    if !variables
        .iter()
        .any(|variable| variable.is_named("SHELL") && !variable.value.as_bytes().is_empty())
    {
        variables.retain(|variable| !variable.is_named("SHELL"));
        let shell_value = neovm_value::system_vocab::w32_env::resolve_registry_env_var("SHELL")
            .map(|value| ForeignBytes::from_os_str(&value))
            .unwrap_or_else(|| super::shell_file_name::resolve_current().into_lisp_name());
        variables.push(HostVariable {
            name: ForeignBytes::from("SHELL"),
            value: shell_value,
        });
    }

    // GNU `set_initial_environment` (src/callproc.c) puts each variable in
    // front of the ones before it, so the list runs backwards.
    let process_environment = Value::list(
        variables
            .into_iter()
            .rev()
            .map(HostVariable::into_lisp_entry)
            .collect::<Vec<_>>(),
    );
    HostEnvironmentSnapshot {
        process_environment,
        #[cfg(windows)]
        warn_legacy_c_dot_emacs,
    }
}

/// Install the environment inherited by this Neomacs process as the Lisp
/// startup environment.
///
/// GNU initializes `process-environment` before Lisp startup, except when
/// constructing a dump (`!will_dump_p()` in emacs.c). Runtime consumers
/// observe the same HOME, PATH, and other host variables as file expansion
/// and subprocess creation. A cached evaluator needs the same
/// operation when it is activated, because its dumped environment belongs to
/// the process that created the cache rather than the current process.
#[doc(hidden)]
pub fn install_host_environment_snapshot(eval: &mut Context) {
    let snapshot = host_process_environment();
    {
        let mut obarray = eval.obarray_mut();
        obarray.make_special("initial-environment");
        obarray.make_special("process-environment");
    }
    let initial_environment =
        neovm_eval::emacs_core::builtins::builtin_copy_sequence(&[snapshot.process_environment])
            .expect("copy the startup environment snapshot");
    eval.set_variable("initial-environment", initial_environment);
    eval.set_variable("process-environment", snapshot.process_environment);
    #[cfg(windows)]
    if snapshot.warn_legacy_c_dot_emacs {
        let existing = eval.visible_variable_value_or_nil("delayed-warnings-list");
        let warning = Value::list(vec![
            Value::symbol("initialization"),
            Value::string(neovm_value::system_vocab::w32_env::LEGACY_C_DOT_EMACS_WARNING),
        ]);
        eval.set_variable("delayed-warnings-list", Value::cons(warning, existing));
    }
}

#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ChildEnvironment {
    /// Shared so that handing the list to a command (possibly more than
    /// once, on a retry) copies no variable.
    entries: std::sync::Arc<[(OsString, OsString)]>,
}

fn environment_name_eq(left: &[u8], right: &[u8]) -> bool {
    std::cfg_select! {
        windows => {
            left.eq_ignore_ascii_case(right)
        }
        _ => {
            left == right
        }
    }
}

fn environment_value_string(string: &LispString, start: usize) -> LispString {
    let bytes = string.as_bytes()[start..].to_vec();
    if string.is_multibyte() {
        LispString::from_emacs_bytes(bytes)
    } else {
        LispString::from_unibyte(bytes)
    }
}

fn lisp_bytes_to_os_string(bytes: &[u8]) -> OsString {
    std::cfg_select! {
        unix => {
            OsString::from_vec(bytes.to_vec())
        }
        _ => {
            OsString::from(neovm_value::emacs_char::to_utf8_lossy(bytes))
        }
    }
}

fn split_environment_entry(entry: &LispString) -> (OsString, Option<OsString>) {
    let bytes = entry.as_bytes();
    if let Some(separator) = bytes.iter().position(|byte| *byte == b'=') {
        (
            lisp_bytes_to_os_string(&bytes[..separator]),
            Some(lisp_bytes_to_os_string(&bytes[separator + 1..])),
        )
    } else {
        (lisp_bytes_to_os_string(bytes), None)
    }
}

fn os_environment_name_eq(left: &OsStr, right: &OsStr) -> bool {
    std::cfg_select! {
        windows => {
            left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy())
        }
        _ => {
            left == right
        }
    }
}

/// The key an environment variable is de-duplicated by: its name, compared
/// as `os_environment_name_eq` compares (case-insensitively on Windows).
fn environment_name_key(name: &OsStr) -> Vec<u8> {
    std::cfg_select! {
        windows => {
            name.to_string_lossy().to_ascii_uppercase().into_bytes()
        }
        _ => {
            std::os::unix::ffi::OsStrExt::as_bytes(name).to_vec()
        }
    }
}

fn push_unique_environment_entry(
    entries: &mut Vec<(OsString, OsString)>,
    seen: &mut rustc_hash::FxHashSet<Vec<u8>>,
    name: OsString,
    value: Option<OsString>,
) {
    // A set, not a scan of the names so far: a child's environment is a
    // hundred-odd variables, and every spawn built it.
    if !seen.insert(environment_name_key(&name)) {
        return;
    }
    if let Some(value) = value {
        entries.push((name, value));
    }
}

fn process_environment_prefix(environment: Value) -> Vec<(OsString, Option<OsString>)> {
    let mut entries = Vec::new();
    let mut tail = environment;
    while tail.is_cons() {
        let car = tail.cons_car();
        let Some(string) = car.as_lisp_string() else {
            break;
        };
        entries.push(split_environment_entry(string));
        tail = tail.cons_cdr();
    }
    entries
}

/// The value a frame gives `DISPLAY`: GNU reads the `display` parameter,
/// except that its PGTK port ignores a display that is not an X11 one.
fn frame_environment_display_value(frame: &Frame) -> Option<Value> {
    match frame.display_identity() {
        FrameDisplayIdentity::Graphical(identity) => {
            identity.environment_display().map(Value::string)
        }
        FrameDisplayIdentity::None => frame
            .fixed_parameter(FrameQueryParam::Display)
            .filter(|value| value.as_lisp_string().is_some()),
    }
}

fn selected_frame_display_value(eval: &Context) -> Option<Value> {
    eval.frame_manager()
        .selected_frame()
        .and_then(frame_environment_display_value)
}

fn corrected_pwd(current_dir: Option<&Path>) -> Option<OsString> {
    let directory = current_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())?;
    let mut value = directory.into_os_string();

    // GNU removes trailing directory separators while preserving root.
    std::cfg_select! {
        unix => {
            use std::os::unix::ffi::OsStrExt;
            let bytes = value.as_os_str().as_bytes();
            let keep = bytes
                .iter()
                .rposition(|byte| *byte != b'/')
                .map_or(bytes.len(), |last| (last + 1).max(1));
            value = OsString::from_vec(bytes[..keep].to_vec());
        }
        _ => {}
    }

    Some(value)
}

impl ChildEnvironment {
    /// Materialize the exact environment passed to a child process.
    ///
    /// This is the sole equivalent of GNU `make_environment_block`: it
    /// corrects `PWD`, injects the selected frame's `DISPLAY` when policy does
    /// not mention it, preserves first-definition precedence, and removes bare
    /// negative entries.
    #[cfg_attr(feature = "test-support", visibility::make(pub))]
    pub(crate) fn materialize(eval: &Context, current_dir: Option<&Path>) -> Self {
        let process_environment = eval.visible_variable_value_or_nil("process-environment");
        let process_entries = process_environment_prefix(process_environment);
        let mut entries = Vec::with_capacity(process_entries.len() + 2);
        let mut seen = rustc_hash::FxHashSet::default();
        seen.reserve(process_entries.len() + 2);

        if matches!(
            lookup_environment_list(&LispString::from_utf8("PWD"), process_environment),
            EnvironmentLookup::Value(_)
        ) {
            push_unique_environment_entry(
                &mut entries,
                &mut seen,
                OsString::from("PWD"),
                corrected_pwd(current_dir),
            );
        }

        let display_name = OsString::from("DISPLAY");
        let display_is_explicit = process_entries
            .iter()
            .any(|(name, _)| os_environment_name_eq(name, &display_name));
        if !display_is_explicit {
            let display = selected_frame_display_value(eval).or_else(|| {
                let initial_environment = eval.visible_variable_value_or_nil("initial-environment");
                match lookup_environment_list(
                    &LispString::from_utf8("DISPLAY"),
                    initial_environment,
                ) {
                    EnvironmentLookup::Value(value) => Some(value),
                    EnvironmentLookup::Negative | EnvironmentLookup::Missing => None,
                }
            });
            if let Some(display) = display.and_then(|value| value.as_lisp_string().cloned()) {
                push_unique_environment_entry(
                    &mut entries,
                    &mut seen,
                    display_name,
                    Some(lisp_bytes_to_os_string(display.as_bytes())),
                );
            }
        }

        for (name, value) in process_entries {
            push_unique_environment_entry(&mut entries, &mut seen, name, value);
        }

        Self {
            entries: entries.into(),
        }
    }

    pub(crate) fn apply_to_child_command(
        &self,
        command: &mut crate::emacs_core::callproc::ChildCommand,
    ) {
        command.set_exact_env(std::sync::Arc::clone(&self.entries));
    }
}

/// Search an Emacs environment list using GNU's first-match semantics.
///
/// String entries have the form `NAME=VALUE`; a bare `NAME` is an explicit
/// negative entry that suppresses all fallback.
pub(crate) fn lookup_environment_list(
    varname: &LispString,
    environment: Value,
) -> EnvironmentLookup {
    let var_bytes = varname.as_bytes();
    let mut tail = environment;
    while tail.is_cons() {
        let entry = tail.cons_car();
        if let Some(string) = entry.as_lisp_string() {
            let bytes = string.as_bytes();
            if bytes.len() >= var_bytes.len()
                && environment_name_eq(&bytes[..var_bytes.len()], var_bytes)
            {
                if bytes.len() > var_bytes.len() && bytes[var_bytes.len()] == b'=' {
                    return EnvironmentLookup::Value(Value::heap_string(environment_value_string(
                        string,
                        var_bytes.len() + 1,
                    )));
                }
                if bytes.len() == var_bytes.len() {
                    return EnvironmentLookup::Negative;
                }
            }
        }
        tail = tail.cons_cdr();
    }
    EnvironmentLookup::Missing
}

fn selected_frame_display(eval: &mut Context, frame: Value) -> EvalResult {
    let selected = if frame.is_nil() {
        eval.frame_manager().selected_frame()
    } else {
        frame
            .as_frame_id()
            .and_then(|frame_id| eval.frame_manager().get(FrameId(frame_id)))
    };
    if let Some(frame) = selected {
        // A native Wayland display is not an X DISPLAY. GNU's PGTK path
        // deliberately ignores it and falls through to the startup
        // environment.
        return Ok(frame_environment_display_value(frame).unwrap_or(Value::NIL));
    }

    neovm_eval::emacs_core::eval::lifecycle::frame_parameter_entry(
        eval,
        frame,
        Value::symbol("display"),
    )
}

/// Resolve `getenv-internal` through GNU's environment policy.
pub(crate) fn getenv_internal(
    eval: &mut Context,
    varname: &LispString,
    environment_or_frame: Value,
) -> EvalResult {
    if environment_or_frame.is_cons() {
        return Ok(
            match lookup_environment_list(varname, environment_or_frame) {
                EnvironmentLookup::Value(value) => value,
                EnvironmentLookup::Negative => Value::T,
                EnvironmentLookup::Missing => Value::NIL,
            },
        );
    }

    let process_environment = eval.visible_variable_value_or_nil("process-environment");
    match lookup_environment_list(varname, process_environment) {
        EnvironmentLookup::Value(value) => return Ok(value),
        EnvironmentLookup::Negative => return Ok(Value::NIL),
        EnvironmentLookup::Missing => {}
    }

    std::cfg_select! {
        windows => {
            // GNU's Windows port repairs a few native variables without
            // recording those changes in `process-environment`.
            if let Some(value) = varname.as_utf8_str().and_then(std::env::var_os) {
                return Ok(ForeignBytes::from_os_str(&value).into_value_by_content());
            }
        }
        _ => {}
    }

    if varname.as_bytes() == b"DISPLAY" {
        let display = selected_frame_display(eval, environment_or_frame)?;
        if display.as_lisp_string().is_some() {
            return Ok(display);
        }

        let initial_environment = eval.visible_variable_value_or_nil("initial-environment");
        return Ok(
            match lookup_environment_list(varname, initial_environment) {
                EnvironmentLookup::Value(value) => value,
                EnvironmentLookup::Negative | EnvironmentLookup::Missing => Value::NIL,
            },
        );
    }

    Ok(Value::NIL)
}
